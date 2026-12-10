//! The maintenance window, weekly from a timer at `MAINTENANCE_ONCALENDAR`.
//!
//! In order: the server certificates, MySQL (integrity, logs, patch release, restart), PostgreSQL (the WAL archive,
//! patch release, restart), every Redis (patch release, restart), the root CA, and the cleanup of what can be made
//! again. A restart happens only when one is waiting (a changed configuration, a new patch release), when it is asked
//! for, or weekly with `MAINTENANCE_RESTART=always`; and only when nothing went wrong before it, a fresh backup exists,
//! and no transaction has run for 30 s or longer (waited for up to 15 minutes). Problems do not stop the window: they
//! are collected, sent in one alert at the end, and fail the run.

use std::cell::RefCell;
use std::io;
use std::time::Duration;

use chrono::Utc;
use coolify_dbhost::alert::Severity;
use coolify_dbhost::backup::BACKUP_CACHE;
use coolify_dbhost::config::Config;
use coolify_dbhost::paths::{CA_DIR, STATE_DIR};
use coolify_dbhost::redis::{container as redis_container, dir as redis_dir};
use coolify_dbhost::restore::{EXPORT_DAYS, EXPORTS_DIR, IMPORTS_DIR};

use crate::host::Host;
use crate::log::Sink;
use crate::watchdog::WINDOW_FLAG;
use crate::{alert, docker, mysql, pgbackrest, postgresql, redis, tls};

pub const COMPONENT: &str = "maintenance";
/// The weekly window.
pub const UNIT: &str = "coolify-dbhost-maintenance";
/// One cleanup at a time: the watchdog starts one on a full disk.
pub const CLEANUP_LOCK: &str = "/run/lock/coolify-dbhost-cleanup.lock";
/// When the window ran last, under the state directory.
pub const LAST_RUN_FILE: &str = "maintenance-last-run";
/// How long a restart waits for long transactions to end.
const QUIET_LIMIT_S: u64 = 900;
/// The data directories a recovery kept are removed after a week, task logs after two.
const BEFORE_DAYS: i64 = 7;
const JOB_DAYS: u32 = 14;
/// An upload that never became an import.
const IMPORT_DAYS: u32 = 1;

/// What a run does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The whole window.
    Window,
    /// `--certificates`: renew the server certificates that end within 45 days.
    Certificates,
    /// `--cleanup-only`: caches, unused images and old logs (the watchdog uses it on a full disk).
    Cleanup,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Window => "window",
            Mode::Certificates => "certificates",
            Mode::Cleanup => "cleanup",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "window" => Some(Mode::Window),
            "certificates" => Some(Mode::Certificates),
            "cleanup" => Some(Mode::Cleanup),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    /// `--skip-check`: no `mysqlcheck`.
    pub skip_check: bool,
    /// `--restart`: restart even when no restart is waiting (the guards still apply).
    pub force_restart: bool,
}

/// The options of `coolify-dbhost maintenance [--skip-check] [--restart] [--certificates] [--cleanup-only]`.
pub fn parse_args(args: &[&str]) -> Result<Options, String> {
    let mut o = Options {
        mode: Mode::Window,
        skip_check: false,
        force_restart: false,
    };
    for a in args {
        match *a {
            "--skip-check" => o.skip_check = true,
            "--restart" => o.force_restart = true,
            "--certificates" => o.mode = Mode::Certificates,
            "--cleanup-only" => o.mode = Mode::Cleanup,
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(o)
}

/// The time in a name like `data.before-20261201T020000Z`, in seconds since the epoch.
pub fn stamp_time(name: &str) -> Option<i64> {
    let stamp = name.rsplit('-').next()?;
    chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%SZ")
        .ok()
        .map(|t| t.and_utc().timestamp())
}

/// A line of `mysqlcheck` that is not "database.table   OK" and is worth reporting.
pub fn mysqlcheck_problems(report: &str) -> Vec<String> {
    report
        .lines()
        .filter(|l| {
            let lead = l.split(':').next().unwrap_or("").trim_end();
            matches!(lead, "error" | "warning" | "Error" | "Warning")
                || l.starts_with("mysqlcheck: ")
                || l.contains("Corrupt")
                || l.contains("corrupt")
                || l.contains("crashed")
        })
        .take(20)
        .map(str::to_owned)
        .collect()
}

pub struct Maintenance<'a> {
    h: &'a dyn Host,
    log: &'a dyn Sink,
    c: &'a Config,
    o: Options,
    now: i64,
    problems: RefCell<Vec<String>>,
}

impl std::fmt::Debug for Maintenance<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Maintenance")
            .field("options", &self.o)
            .finish_non_exhaustive()
    }
}

/// The window's flag is removed however the window ends.
struct WindowFlag<'a>(&'a dyn Host);

impl Drop for WindowFlag<'_> {
    fn drop(&mut self) {
        let _ = self.0.remove_file(WINDOW_FLAG);
    }
}

impl<'a> Maintenance<'a> {
    pub fn new(h: &'a dyn Host, log: &'a dyn Sink, c: &'a Config, o: Options) -> Self {
        Maintenance {
            h,
            log,
            c,
            o,
            now: Utc::now().timestamp(),
            problems: RefCell::new(Vec::new()),
        }
    }

    #[cfg(test)]
    fn at(mut self, now: i64) -> Self {
        self.now = now;
        self
    }

    pub fn problems(&self) -> Vec<String> {
        self.problems.borrow().clone()
    }

    fn problem(&self, p: impl Into<String>) {
        self.problems.borrow_mut().push(p.into());
    }

    fn has_problems(&self) -> bool {
        !self.problems.borrow().is_empty()
    }

    /// Whether the last successful backup is younger than `WATCHDOG_BACKUP_MAX_AGE_HOURS`. Without backups there is
    /// nothing to wait for.
    fn backup_is_fresh(&self) -> bool {
        if !self.c.backups_enabled() {
            return true;
        }
        let (last, _) = crate::backup::last_times(self.h);
        last > 0 && self.now - last < self.c.int("WATCHDOG_BACKUP_MAX_AGE_HOURS") * 3600
    }

    /// Why a server should restart now, from its restart flag and `MAINTENANCE_RESTART`, or nothing.
    fn restart_reason(&self, flag: &str) -> io::Result<Option<&'static str>> {
        let policy = self.c.get("MAINTENANCE_RESTART");
        Ok(if self.o.force_restart {
            Some("requested")
        } else if policy == "never" {
            if self.h.exists(flag) {
                self.log
                    .warn("a restart is pending, but MAINTENANCE_RESTART=never")?;
            }
            None
        } else if self.h.exists(flag) {
            Some("changed configuration or new patch image")
        } else if policy == "always" {
            Some("weekly restart")
        } else {
            None
        })
    }

    /// Whether a server may restart: the guards every restart shares.
    fn may_restart(&self, name: &str) -> bool {
        if self.has_problems() {
            self.problem(format!(
                "{name}: restart skipped because of the problems above"
            ));
            return false;
        }
        if !self.backup_is_fresh() {
            self.problem(format!(
                "{name}: restart skipped, no successful backup in the last {} hours",
                self.c.get("WATCHDOG_BACKUP_MAX_AGE_HOURS")
            ));
            return false;
        }
        true
    }

    /// Pulls an image, with five tries; false when it failed.
    fn pull(&self, image: &str) -> bool {
        docker::pull(self.h, self.log, image).is_ok()
    }

    fn image_id(&self, image: &str) -> String {
        self.h
            .run(
                "docker",
                &["image", "inspect", "-f", "{{.Id}}", image],
                None,
            )
            .ok()
            .filter(|o| o.ok())
            .map(|o| o.stdout.trim().to_owned())
            .unwrap_or_default()
    }

    fn container_image(&self, name: &str) -> String {
        self.h
            .run(
                "docker",
                &["container", "inspect", "-f", "{{.Image}}", name],
                None,
            )
            .ok()
            .filter(|o| o.ok())
            .map(|o| o.stdout.trim().to_owned())
            .unwrap_or_default()
    }

    // -------------------------------------------------------------------------------------------------------------
    // MySQL
    // -------------------------------------------------------------------------------------------------------------

    fn mysql_check_tables(&self) -> io::Result<()> {
        if mysql::ensure_tools(self.h, self.log, false).is_err() {
            self.problem("the image with mysqlcheck could not be built");
        }
        let argv = mysql::tools_argv(&[
            "mysqlcheck",
            "--defaults-extra-file=/etc/mysql-root.cnf",
            "--check",
            "--medium-check",
            "--all-databases",
            "--skip-write-binlog",
        ]);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let out = self.h.run("docker", &refs, None)?;
        let report = format!("{}{}", out.stdout, out.stderr);
        let bad = mysqlcheck_problems(&report);
        let code = out.code.unwrap_or(-1);
        if !bad.is_empty() || code != 0 {
            let details = if bad.is_empty() {
                "no details".to_owned()
            } else {
                bad.join("\n")
            };
            self.problem(format!("mysqlcheck (exit {code}): {details}"));
            self.log.error(&format!(
                "mysqlcheck reported problems: {}",
                if bad.is_empty() {
                    format!("exit code {code}")
                } else {
                    bad.join("\n")
                }
            ))?;
        } else {
            let healthy = report
                .lines()
                .filter(|l| l.trim_end().ends_with(" OK"))
                .count();
            self.log.ok(&format!("{healthy} tables are healthy"))?;
        }
        Ok(())
    }

    fn mysql_rotate_logs(&self) -> io::Result<()> {
        mysql::root(
            self.h,
            &format!(
                "PURGE BINARY LOGS BEFORE (UTC_TIMESTAMP() - INTERVAL {} SECOND)",
                self.c.int("MYSQL_BINLOG_EXPIRE_SECONDS")
            ),
        )?;
        let logs = format!("{}/logs", mysql::HOME);
        let slow = format!("{logs}/slow.log");
        if self.h.read_file(&slow).is_ok_and(|t| !t.is_empty()) {
            let rotated = format!("{logs}/slow-{}.log", Utc::now().format("%Y%m%dT%H%M%SZ"));
            self.h.must("mv", &[&slow, &rotated])?;
            mysql::root(self.h, "FLUSH NO_WRITE_TO_BINLOG SLOW LOGS")?;
            self.h.must("gzip", &["-f", &rotated])?;
        }
        let keep = format!("+{}", self.c.int("MAINTENANCE_SLOWLOG_KEEP_DAYS"));
        let _ = self.h.run(
            "find",
            &[
                &logs,
                "-maxdepth",
                "1",
                "-type",
                "f",
                "-name",
                "slow-*.log*",
                "-mtime",
                &keep,
                "-delete",
            ],
            None,
        );
        self.log.ok("binary logs purged, slow log rotated")
    }

    fn mysql_pull_patch(&self) -> io::Result<()> {
        if !self.c.is_true("MAINTENANCE_PULL_PATCHES") {
            return Ok(());
        }
        if !self.c.backups_enabled() {
            return self
                .log
                .warn("MySQL: a new patch release is installed only when backups are on");
        }
        if !self.pull(mysql::IMAGE) {
            self.problem(format!("pulling {} failed", mysql::IMAGE));
            return Ok(());
        }
        if self.container_image(mysql::CONTAINER) != self.image_id(mysql::IMAGE) {
            self.h.create_dir(STATE_DIR, 0o700)?;
            self.h.write_file(&mysql::restart_flag(), b"", 0o600)?;
            self.log
                .info(&format!("a newer {} image is available", mysql::IMAGE))?;
            if mysql::ensure_tools(self.h, self.log, true).is_err() {
                self.problem("the image with mysqlbinlog and mysqlcheck could not be rebuilt");
            }
        } else {
            let version = mysql::root(self.h, "SELECT VERSION()").unwrap_or_default();
            self.log.ok(&format!(
                "MySQL {} is the newest {} image",
                version.trim(),
                mysql::IMAGE
            ))?;
        }
        Ok(())
    }

    /// Waits up to `limit` seconds until no transaction is older than 30 s; false when one still is.
    fn wait_for_quiet(&self, limit: u64) -> io::Result<bool> {
        let mut waited = 0;
        while waited < limit {
            let long = mysql::root(
                self.h,
                "SELECT COUNT(*) FROM information_schema.innodb_trx WHERE trx_started < NOW() - INTERVAL 30 SECOND",
            )?;
            if long.trim() == "0" {
                return Ok(true);
            }
            self.h.sleep(Duration::from_secs(10));
            waited += 10;
        }
        Ok(false)
    }

    fn mysql_restart(&self) -> io::Result<()> {
        let Some(reason) = self.restart_reason(&mysql::restart_flag())? else {
            return self.log.ok("MySQL: no restart needed");
        };
        if !self.may_restart("MySQL") {
            return Ok(());
        }
        if !self.wait_for_quiet(QUIET_LIMIT_S)? {
            self.problem(
                "MySQL: restart skipped, transactions were still running after 15 minutes",
            );
            return Ok(());
        }
        let before = mysql::root(self.h, "SELECT VERSION()").unwrap_or_default();
        self.log.info(&format!("restarting MySQL ({reason})"))?;
        mysql::root(
            self.h,
            "SET GLOBAL innodb_fast_shutdown = 1; FLUSH NO_WRITE_TO_BINLOG ENGINE LOGS",
        )?;
        mysql::compose(
            self.h,
            self.c,
            &["up", "-d", "--force-recreate", "--no-deps", "mysql"],
        )?;
        if docker::wait_healthy(self.h, self.log, mysql::CONTAINER, 900).is_err() {
            alert::send(
                self.h,
                self.log,
                self.c,
                Severity::Critical,
                "MySQL did not become healthy after maintenance",
                &format!(
                    "Reason for the restart: {reason}. Check: docker logs {}",
                    mysql::CONTAINER
                ),
            )?;
            return Err(io::Error::other("MySQL is not healthy after the restart"));
        }
        let after = mysql::root(self.h, "SELECT VERSION()").unwrap_or_default();
        self.h.remove_file(&mysql::restart_flag())?;
        self.log.ok(&format!(
            "MySQL is healthy again: {} -> {}",
            before.trim(),
            after.trim()
        ))
    }

    fn maintain_mysql(&self) -> io::Result<()> {
        if !self.c.mysql_enabled() {
            return Ok(());
        }
        self.log.step("MySQL")?;
        if docker::health(self.h, mysql::CONTAINER) != "healthy" {
            self.problem(format!("{} is not healthy", mysql::CONTAINER));
            return Ok(());
        }
        if !self.o.skip_check {
            self.mysql_check_tables()?;
        }
        self.mysql_rotate_logs()?;
        self.mysql_pull_patch()?;
        self.mysql_restart()
    }

    // -------------------------------------------------------------------------------------------------------------
    // PostgreSQL: autovacuum keeps the tables in shape; the window installs patch releases and checks the archive.
    // -------------------------------------------------------------------------------------------------------------

    fn pg_long_transactions(&self) -> io::Result<i64> {
        let n = postgresql::query(
            self.h,
            "postgres",
            "SELECT count(*) FROM pg_stat_activity WHERE xact_start < now() - interval '30 seconds' AND backend_type = 'client backend'",
        )?;
        Ok(n.trim().parse().unwrap_or(0))
    }

    fn maintain_postgresql(&self) -> io::Result<()> {
        if !self.c.postgres_enabled() {
            return Ok(());
        }
        self.log.step("PostgreSQL")?;
        if docker::health(self.h, postgresql::CONTAINER) != "healthy" {
            self.problem(format!("{} is not healthy", postgresql::CONTAINER));
            return Ok(());
        }
        if self.c.backups_enabled() {
            if pgbackrest::pgbr(self.h, self.c, &["check"]).is_ok_and(|o| o.ok()) {
                self.log.ok("the WAL archive works")?;
            } else {
                self.problem("PostgreSQL: pgbackrest check failed; the WAL archive does not work");
            }
        }
        if self.c.is_true("MAINTENANCE_PULL_PATCHES") {
            if !self.c.backups_enabled() {
                self.log.warn(
                    "PostgreSQL: a new patch release is installed only when backups are on",
                )?;
            } else {
                let base = format!("postgres:{}", self.c.get("POSTGRES_VERSION"));
                if !self.pull(&base) {
                    self.problem(format!("pulling {base} failed"));
                }
                let tag = postgresql::image(self.c);
                let before = self.image_id(&tag);
                match postgresql::build_image(self.h, self.log, self.c) {
                    Ok(()) if self.image_id(&tag) != before => {
                        self.h.create_dir(STATE_DIR, 0o700)?;
                        self.h.write_file(&postgresql::restart_flag(), b"", 0o600)?;
                        self.log.info(&format!(
                            "a new patch release of PostgreSQL {} is available",
                            self.c.get("POSTGRES_VERSION")
                        ))?;
                    }
                    Ok(()) => {
                        let v = postgresql::query(self.h, "postgres", "SHOW server_version")
                            .unwrap_or_default();
                        self.log.ok(&format!(
                            "PostgreSQL {} is the newest {} release",
                            v.trim(),
                            self.c.get("POSTGRES_VERSION")
                        ))?;
                    }
                    Err(_) => self.problem("PostgreSQL: the image could not be built"),
                }
            }
        }
        let Some(reason) = self.restart_reason(&postgresql::restart_flag())? else {
            return self.log.ok("PostgreSQL: no restart needed");
        };
        if !self.may_restart("PostgreSQL") {
            return Ok(());
        }
        let mut waited = 0;
        while self.pg_long_transactions()? > 0 {
            if waited >= QUIET_LIMIT_S {
                self.problem(
                    "PostgreSQL: restart skipped, transactions were still running after 15 minutes",
                );
                return Ok(());
            }
            self.h.sleep(Duration::from_secs(10));
            waited += 10;
        }
        let before =
            postgresql::query(self.h, "postgres", "SHOW server_version").unwrap_or_default();
        self.log
            .info(&format!("restarting PostgreSQL ({reason})"))?;
        // A checkpoint before the shutdown makes the shutdown checkpoint, and with it the downtime, short.
        postgresql::query(self.h, "postgres", "CHECKPOINT")?;
        if postgresql::apply_restart(self.h, self.log, self.c).is_err() {
            alert::send(
                self.h,
                self.log,
                self.c,
                Severity::Critical,
                "PostgreSQL did not become healthy after maintenance",
                &format!(
                    "Reason for the restart: {reason}. Check: docker logs {}",
                    postgresql::CONTAINER
                ),
            )?;
            return Err(io::Error::other(
                "PostgreSQL is not healthy after the restart",
            ));
        }
        let after =
            postgresql::query(self.h, "postgres", "SHOW server_version").unwrap_or_default();
        self.log.ok(&format!(
            "PostgreSQL is healthy again: {} -> {}",
            before.trim(),
            after.trim()
        ))
    }

    // -------------------------------------------------------------------------------------------------------------
    // Redis
    // -------------------------------------------------------------------------------------------------------------

    fn maintain_redis(&self) -> io::Result<()> {
        let names = redis::names(self.h);
        if names.is_empty() {
            return Ok(());
        }
        self.log.step("Redis")?;
        let image = self.c.get("REDIS_IMAGE");
        if self.c.is_true("MAINTENANCE_PULL_PATCHES") {
            if self.pull(image) {
                self.log.ok(image)?;
            } else {
                self.problem(format!("pulling {image} failed"));
            }
        }
        let mut image_changed = false;
        for name in names {
            let Ok((p, _)) = redis::load(self.h, &name) else {
                self.problem(format!(
                    "the registry entry of the Redis of {name} is damaged"
                ));
                continue;
            };
            let cn = redis_container(&name);
            let flag = format!("{}/.restart-required", redis_dir(&name));
            if docker::exists(self.h, &cn) && self.container_image(&cn) != self.image_id(image) {
                image_changed = true;
                self.h.write_file(&flag, b"", 0o600)?;
            }
            let Some(reason) = self.restart_reason(&flag)? else {
                continue;
            };
            // A durable Redis writes its data first; a cache starts empty anyway.
            if !p.cache && !self.backup_is_fresh() {
                self.problem(format!(
                    "{cn}: restart skipped, no successful backup in the last {} hours",
                    self.c.get("WATCHDOG_BACKUP_MAX_AGE_HOURS")
                ));
                continue;
            }
            self.log.info(&format!("restarting {cn} ({reason})"))?;
            // One Redis that does not start leaves the others their turn.
            if redis::apply(self.h, self.log, self.c, &name, true).is_err() {
                self.problem(format!("{cn} could not be restarted"));
            }
        }
        if !image_changed {
            self.log
                .ok(&format!("every Redis runs the newest {image}"))?;
        }
        Ok(())
    }

    // -------------------------------------------------------------------------------------------------------------
    // Server certificates: renewed from 45 days before their end, without a restart.
    // -------------------------------------------------------------------------------------------------------------

    fn renew_certificates(&self) -> io::Result<()> {
        self.log.step("Certificates")?;
        tls::ensure_ca(self.h, self.log)?;
        let public = self.c.get("PUBLIC_HOST");
        if self.c.mysql_enabled()
            && docker::health(self.h, mysql::CONTAINER) != "stopped"
            && docker::exists(self.h, mysql::CONTAINER)
        {
            let dir = format!("{}/tls/server", mysql::HOME);
            if tls::ensure_server_cert(self.h, self.log, &dir, mysql::CONTAINER, "999:999", public)?
            {
                mysql::root(self.h, "ALTER INSTANCE RELOAD TLS")?;
            }
        }
        if self.c.postgres_enabled()
            && docker::exists(self.h, postgresql::CONTAINER)
            && docker::health(self.h, postgresql::CONTAINER) != "stopped"
        {
            let dir = format!("{}/tls", postgresql::HOME);
            if tls::ensure_server_cert(
                self.h,
                self.log,
                &dir,
                postgresql::CONTAINER,
                "999:999",
                public,
            )? {
                postgresql::query(self.h, "postgres", "SELECT pg_reload_conf()")?;
            }
        }
        for name in redis::names(self.h) {
            let Ok((p, pw)) = redis::load(self.h, &name) else {
                continue;
            };
            let cn = p.container();
            let dir = format!("{}/tls", redis_dir(&name));
            if tls::ensure_server_cert(self.h, self.log, &dir, &cn, "999:999", public)?
                && docker::health(self.h, &cn) != "stopped"
                && docker::exists(self.h, &cn)
                && redis::admin(
                    self.h,
                    &p,
                    &pw,
                    "CONFIG SET tls-cert-file /tls/server-cert.pem",
                )
                .is_err()
            {
                self.problem(format!(
                    "{cn}: the new certificate is used after the next restart"
                ));
            }
        }
        self.log.ok("valid for at least 45 days")
    }

    /// Reported at the end of the window: a problem that lasts for months must not hold back the restarts.
    fn check_ca(&self) {
        let ca = format!("{CA_DIR}/ca.pem");
        if !self.h.succeeds(
            "openssl",
            &["x509", "-in", &ca, "-noout", "-checkend", "31536000"],
        ) {
            self.problem("the root CA ends within a year; plan a new CA and distribute its ca.pem to the clients");
        }
    }

    // -------------------------------------------------------------------------------------------------------------
    // What can be made again: replaced images, package and log caches. Never volumes, data, backups or images in use.
    // -------------------------------------------------------------------------------------------------------------

    fn free_mb(&self) -> Option<i64> {
        let out = self.h.run("df", &["-Pm", "/"], None).ok()?;
        out.stdout
            .lines()
            .nth(1)?
            .split_whitespace()
            .nth(3)?
            .parse()
            .ok()
    }

    pub fn cleanup(&self) -> io::Result<()> {
        self.log.step("Cleanup")?;
        let before = self.free_mb();
        let quiet = |program: &str, args: &[&str]| {
            let _ = self.h.run(program, args, None);
        };
        // A shared host (ADR 0021) prunes only its own containers: the others, the build cache, the journal and the logs
        // are coolify-rs's and the server owner's.
        let shared = self.c.shared();
        let containers = if shared {
            "label=coolify-dbhost.managed=true"
        } else {
            "label!=coolify-dbhost.managed=true"
        };
        quiet(
            "docker",
            &[
                "container",
                "prune",
                "--force",
                "--filter",
                "until=24h",
                "--filter",
                containers,
            ],
        );
        // Only images without a name: a newer patch release leaves the old one behind this way. Named images stay,
        // including the base of the PostgreSQL image, without which the next module run would build a newer one.
        quiet("docker", &["image", "prune", "--force"]);
        if !shared {
            quiet(
                "docker",
                &[
                    "builder",
                    "prune",
                    "--force",
                    "--all",
                    "--filter",
                    "until=168h",
                ],
            );
            quiet("apt-get", &["clean", "-qq"]);
            quiet(
                "journalctl",
                &["--quiet", "--vacuum-time=30d", "--vacuum-size=1G"],
            );
            quiet(
                "find",
                &[
                    "/var/log", "-xdev", "-type", "f", "(", "-name", "*.gz", "-o", "-name",
                    "*.[0-9]", ")", "-mtime", "+30", "-delete",
                ],
            );
            quiet(
                "find",
                &[
                    "/var/crash",
                    "-xdev",
                    "-type",
                    "f",
                    "-mtime",
                    "+7",
                    "-delete",
                ],
            );
        }
        // Exports hold every row of a database; they are for copying away, not for keeping here.
        if self.h.exists(EXPORTS_DIR) {
            let days = format!("+{EXPORT_DAYS}");
            quiet(
                "find",
                &[
                    EXPORTS_DIR,
                    "-xdev",
                    "-type",
                    "f",
                    "-mtime",
                    &days,
                    "-delete",
                ],
            );
        }
        // An upload that was never imported (the browser went away) is removed after a day.
        if self.h.exists(IMPORTS_DIR) {
            let days = format!("+{IMPORT_DAYS}");
            quiet(
                "find",
                &[
                    IMPORTS_DIR,
                    "-xdev",
                    "-type",
                    "f",
                    "-mtime",
                    &days,
                    "-delete",
                ],
            );
        }
        if self.h.exists(BACKUP_CACHE) {
            quiet(
                "find",
                &[
                    BACKUP_CACHE,
                    "-xdev",
                    "-type",
                    "f",
                    "-atime",
                    "+30",
                    "-mtime",
                    "+30",
                    "-delete",
                ],
            );
        }
        // The task logs are kept for two weeks.
        let jobs = format!("{STATE_DIR}/{}", coolify_dbhost::paths::JOBS_DIR);
        if self.h.exists(&jobs) {
            let days = format!("+{JOB_DAYS}");
            quiet(
                "find",
                &[
                    &jobs,
                    "-mindepth",
                    "1",
                    "-maxdepth",
                    "1",
                    "-type",
                    "d",
                    "-regextype",
                    "posix-extended",
                    "-regex",
                    ".*/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
                    "-mtime",
                    &days,
                    "-exec",
                    "rm",
                    "-rf",
                    "--",
                    "{}",
                    "+",
                ],
            );
        }
        self.remove_old_data_dirs()?;
        quiet("fstrim", &["--quiet-unsupported", "/"]);
        let after = self.free_mb();
        let used = self
            .h
            .run("df", &["--output=pcent", "/"], None)
            .ok()
            .and_then(|o| o.stdout.lines().last().map(|l| l.trim().to_owned()))
            .unwrap_or_default();
        match (before, after) {
            (Some(b), Some(a)) => self
                .log
                .ok(&format!("freed {} MB, {used} of the disk is used", a - b)),
            _ => self.log.ok("cleaned up"),
        }
    }

    /// The data directory that a recovery of the whole PostgreSQL server moved aside is the way back for a week. Its age
    /// comes from the time in its name: moving a directory keeps its old modification time.
    fn remove_old_data_dirs(&self) -> io::Result<()> {
        let listing = self
            .h
            .run(
                "find",
                &[
                    postgresql::HOME,
                    "-mindepth",
                    "1",
                    "-maxdepth",
                    "1",
                    "-type",
                    "d",
                    "(",
                    "-name",
                    "data.before-*",
                    "-o",
                    "-name",
                    "data.failed-*",
                    ")",
                ],
                None,
            )
            .map(|o| o.stdout)
            .unwrap_or_default();
        for dir in listing.lines().filter(|d| !d.is_empty()) {
            let inside = dir
                .strip_prefix(postgresql::HOME)
                .and_then(|r| r.strip_prefix('/'))
                .is_some_and(|n| {
                    !n.contains('/')
                        && (n.starts_with("data.before-") || n.starts_with("data.failed-"))
                });
            let Some(t) = stamp_time(dir).filter(|_| inside) else {
                continue;
            };
            if self.now - t > BEFORE_DAYS * 86400 {
                self.h.must("rm", &["-rf", "--", dir])?;
                self.log.info(&format!(
                    "removed {dir}, the state around a recovery more than a week ago"
                ))?;
            }
        }
        Ok(())
    }

    /// The window, the certificates or the cleanup. The caller holds the locks. With problems, one alert names them all
    /// and the run fails.
    pub fn run(&self) -> io::Result<()> {
        match self.o.mode {
            Mode::Cleanup => return self.cleanup(),
            Mode::Certificates => {
                self.renew_certificates()?;
                self.check_ca();
            }
            Mode::Window => {
                self.h.write_file(WINDOW_FLAG, b"", 0o644)?;
                let _flag = WindowFlag(self.h);
                self.renew_certificates()?;
                self.maintain_mysql()?;
                self.maintain_postgresql()?;
                self.maintain_redis()?;
                self.check_ca();
                self.cleanup()?;
                self.h.create_dir(STATE_DIR, 0o700)?;
                self.h.write_file(
                    &format!("{STATE_DIR}/{LAST_RUN_FILE}"),
                    format!("{}\n", Utc::now().timestamp()).as_bytes(),
                    0o644,
                )?;
            }
        }
        let problems = self.problems();
        if !problems.is_empty() {
            for p in &problems {
                self.log.warn(p)?;
            }
            let body: String = problems.iter().map(|p| format!("- {p}\n")).collect();
            alert::send(
                self.h,
                self.log,
                self.c,
                Severity::Warning,
                "maintenance finished with problems",
                &body,
            )?;
            return Err(io::Error::other(format!(
                "maintenance finished with {} problem(s)",
                problems.len()
            )));
        }
        self.log.ok("maintenance finished")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::backup::LAST_SUCCESS_FILE;
    use coolify_dbhost::config::{HostEnv, HostFacts};

    const HEALTH: &str = "docker container inspect -f {{if not .State.Running}}stopped";
    const MYSQL: &str = "docker exec -i managed-mysql mysql";

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    fn window(restart: bool) -> Options {
        Options {
            mode: Mode::Window,
            skip_check: true,
            force_restart: restart,
        }
    }

    /// A healthy MySQL without long transactions, and a backup an hour ago.
    fn mysql_host() -> Fake {
        let h = Fake::default();
        h.answer(HEALTH, 0, "healthy\n");
        h.answer(MYSQL, 0, "0\n");
        h.file(
            &format!("{STATE_DIR}/{LAST_SUCCESS_FILE}"),
            &format!("{}\n", Utc::now().timestamp() - 3600),
        );
        h
    }

    fn sql(h: &Fake) -> Vec<String> {
        h.stdin
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| c.starts_with(MYSQL))
            .map(|(_, s)| s.clone())
            .collect()
    }

    #[test]
    fn options_and_names() {
        assert_eq!(
            parse_args(&[]).unwrap(),
            Options {
                mode: Mode::Window,
                skip_check: false,
                force_restart: false
            }
        );
        let o = parse_args(&["--skip-check", "--restart"]).unwrap();
        assert!(o.skip_check && o.force_restart && o.mode == Mode::Window);
        assert_eq!(parse_args(&["--cleanup-only"]).unwrap().mode, Mode::Cleanup);
        assert_eq!(
            parse_args(&["--certificates"]).unwrap().mode,
            Mode::Certificates
        );
        assert_eq!(parse_args(&["--now"]).unwrap_err(), "unknown option --now");
        assert_eq!(Mode::parse("cleanup"), Some(Mode::Cleanup));
        assert_eq!(Mode::parse("x"), None);

        assert_eq!(
            stamp_time("/data/managed-postgresql/data.before-20261201T020000Z"),
            Some(1_796_090_400)
        );
        assert_eq!(
            stamp_time("data.failed-20261201T020000Z"),
            Some(1_796_090_400)
        );
        assert_eq!(stamp_time("data.before-yesterday"), None);

        let report = "shop.orders                                        OK\n\
            shop.items\n\
            warning  : Table is marked as crashed\n\
            error    : Corrupt\n\
            mysqlcheck: Got error: 1045\n";
        assert_eq!(
            mysqlcheck_problems(report),
            vec![
                "warning  : Table is marked as crashed",
                "error    : Corrupt",
                "mysqlcheck: Got error: 1045"
            ]
        );
        assert!(mysqlcheck_problems("a.b   OK\n").is_empty());
    }

    #[test]
    fn a_waiting_restart_happens_with_a_fresh_backup_and_quiet_transactions() {
        let h = mysql_host();
        h.file(&mysql::restart_flag(), "");
        let log = Lines::default();
        let c = config(
            "MANAGED_POSTGRES_ENABLED=false\nBACKUP_LOCAL_ENABLED=true\nMAINTENANCE_PULL_PATCHES=false\n",
        );
        let m = Maintenance::new(&h, &log, &c, window(false));
        m.maintain_mysql().unwrap();
        assert!(m.problems().is_empty(), "{:?}", m.problems());
        let up = "docker compose --env-file /data/managed-mysql/.env -f /data/managed-mysql/compose.yaml";
        assert!(h.calls.lock().unwrap().iter().any(|c| c.starts_with(up) && c.ends_with("up -d --force-recreate --no-deps mysql")));
        assert!(!h.exists(&mysql::restart_flag()));
        let statements = sql(&h);
        assert!(statements.iter().any(|s| {
            s.starts_with("PURGE BINARY LOGS BEFORE (UTC_TIMESTAMP() - INTERVAL 259200 SECOND)")
        }));
        assert!(
            statements
                .iter()
                .any(|s| s.contains("innodb_fast_shutdown = 1"))
        );
        assert!(
            log.text()
                .contains("restarting MySQL (changed configuration or new patch image)")
        );
    }

    #[test]
    fn no_restart_without_a_fresh_backup_and_the_window_reports_it() {
        let h = mysql_host();
        h.files
            .lock()
            .unwrap()
            .remove(&format!("{STATE_DIR}/{LAST_SUCCESS_FILE}"));
        h.file(&mysql::restart_flag(), "");
        h.answer("find /data/managed-postgresql", 0, "");
        // Certificates that are valid for long enough.
        h.file("/data/managed-mysql/tls/server/server-cert.pem", "cert");
        h.file("/data/managed-mysql/tls/server/server-key.pem", "key");
        let log = Lines::default();
        let c = config(
            "MANAGED_POSTGRES_ENABLED=false\nBACKUP_LOCAL_ENABLED=true\nMAINTENANCE_PULL_PATCHES=false\nALERT_WEBHOOK_URL=https://alerts.example.com/h\nALERT_HOST_LABEL=db\n",
        );
        let m = Maintenance::new(&h, &log, &c, window(false));
        let err = m.run().unwrap_err();
        assert_eq!(err.to_string(), "maintenance finished with 1 problem(s)");
        assert_eq!(
            m.problems(),
            vec!["MySQL: restart skipped, no successful backup in the last 26 hours"]
        );
        assert!(!h.ran("docker compose"));
        assert!(h.exists(&mysql::restart_flag()), "the restart still waits");
        let alert = h.stdin_of("curl").unwrap();
        assert!(
            alert.contains("maintenance finished with problems"),
            "{alert}"
        );
        // The window's flag is gone, however it ended.
        assert!(!h.exists(WINDOW_FLAG));
    }

    #[test]
    fn earlier_problems_long_transactions_and_never_hold_restarts_back() {
        let c = config(
            "MANAGED_POSTGRES_ENABLED=false\nBACKUP_LOCAL_ENABLED=true\nMAINTENANCE_PULL_PATCHES=false\n",
        );
        // A problem before the restart.
        let h = mysql_host();
        h.file(&mysql::restart_flag(), "");
        let log = Lines::default();
        let m = Maintenance::new(&h, &log, &c, window(false));
        m.problem("mysqlcheck (exit 2): no details");
        m.mysql_restart().unwrap();
        assert!(!h.ran("docker compose"));
        assert_eq!(
            m.problems()[1],
            "MySQL: restart skipped because of the problems above"
        );

        // A transaction that runs for longer than the 15 minutes the window waits.
        let h = mysql_host();
        h.answer(MYSQL, 0, "1\n");
        let m = Maintenance::new(&h, &log, &c, window(true));
        m.mysql_restart().unwrap();
        assert!(!h.ran("docker compose"));
        assert_eq!(
            m.problems(),
            vec!["MySQL: restart skipped, transactions were still running after 15 minutes"]
        );
        assert_eq!(*h.slept.lock().unwrap(), Duration::from_secs(900));

        // MAINTENANCE_RESTART=never: a waiting restart stays waiting, with a warning.
        let h = mysql_host();
        h.file(&mysql::restart_flag(), "");
        let never = config(
            "MANAGED_POSTGRES_ENABLED=false\nBACKUP_LOCAL_ENABLED=true\nMAINTENANCE_RESTART=never\n",
        );
        let log = Lines::default();
        let m = Maintenance::new(&h, &log, &never, window(false));
        m.mysql_restart().unwrap();
        assert!(!h.ran("docker compose"));
        assert!(
            log.text()
                .contains("a restart is pending, but MAINTENANCE_RESTART=never")
        );

        // Nothing waits and the policy is auto: no restart at all.
        let h = mysql_host();
        let log = Lines::default();
        let m = Maintenance::new(&h, &log, &c, window(false));
        m.mysql_restart().unwrap();
        assert!(!h.ran("docker compose"));
        assert!(log.text().contains("MySQL: no restart needed"));
    }

    #[test]
    fn a_restart_that_does_not_come_back_alerts() {
        let h = mysql_host();
        h.file(&mysql::restart_flag(), "");
        // Healthy before, never again after the restart.
        let log = Lines::default();
        let c = config(
            "MANAGED_POSTGRES_ENABLED=false\nBACKUP_LOCAL_ENABLED=true\nALERT_WEBHOOK_URL=https://alerts.example.com/h\nALERT_HOST_LABEL=db\n",
        );
        let m = Maintenance::new(&h, &log, &c, window(false));
        h.answer(HEALTH, 0, "unhealthy\n");
        let err = m.mysql_restart().unwrap_err();
        assert_eq!(err.to_string(), "MySQL is not healthy after the restart");
        let alert = h.stdin_of("curl").unwrap();
        assert!(
            alert.contains("MySQL did not become healthy after maintenance"),
            "{alert}"
        );
        assert!(h.exists(&mysql::restart_flag()));
    }

    #[test]
    fn cleanup_removes_what_can_be_made_again_and_old_recovery_leftovers() {
        let h = Fake::default();
        h.file(EXPORTS_DIR, "");
        h.file(IMPORTS_DIR, "");
        h.file(&format!("{STATE_DIR}/jobs"), "");
        let old = "/data/managed-postgresql/data.before-20261101T020000Z";
        let young = "/data/managed-postgresql/data.failed-20261201T020000Z";
        h.answer(
            "find /data/managed-postgresql",
            0,
            &format!("{old}\n{young}\n/data/managed-postgresql/data.before-x/y\n"),
        );
        let log = Lines::default();
        let c = config("");
        // 2026-12-03: the first is a month old, the second two days.
        let m = Maintenance::new(
            &h,
            &log,
            &c,
            Options {
                mode: Mode::Cleanup,
                skip_check: false,
                force_restart: false,
            },
        )
        .at(1_796_256_000);
        m.run().unwrap();
        assert!(h.ran(&format!("rm -rf -- {old}")));
        assert!(!h.ran(&format!("rm -rf -- {young}")));
        assert!(h.ran("docker container prune --force --filter until=24h --filter label!=coolify-dbhost.managed=true"));
        assert!(h.ran("docker image prune --force"));
        assert!(
            !h.ran("docker image prune --force --all"),
            "named images stay"
        );
        assert!(h.ran(&format!(
            "find {EXPORTS_DIR} -xdev -type f -mtime +7 -delete"
        )));
        assert!(h.ran(&format!(
            "find {IMPORTS_DIR} -xdev -type f -mtime +1 -delete"
        )));
        assert!(h.calls.lock().unwrap().iter().any(|c| {
            c.starts_with("find /var/lib/coolify-dbhost/jobs -mindepth 1 -maxdepth 1 -type d")
                && c.contains("-mtime +14")
        }));
        assert!(h.ran("journalctl --quiet --vacuum-time=30d --vacuum-size=1G"));
        assert!(!h.exists(WINDOW_FLAG));
        assert!(
            h.content(&format!("{STATE_DIR}/{LAST_RUN_FILE}")).is_none(),
            "a cleanup is not the window"
        );
    }

    #[test]
    fn a_shared_host_cleans_up_only_what_is_its_own() {
        let h = Fake::default();
        let log = Lines::default();
        let c = config("HOST_PLACEMENT=shared\n");
        Maintenance::new(
            &h,
            &log,
            &c,
            Options {
                mode: Mode::Cleanup,
                skip_check: false,
                force_restart: false,
            },
        )
        .run()
        .unwrap();
        assert!(h.ran("docker container prune --force --filter until=24h --filter label=coolify-dbhost.managed=true"));
        assert!(!h.ran("docker container prune --force --filter until=24h --filter label!="));
        for other in [
            "docker builder prune",
            "apt-get clean",
            "journalctl --quiet --vacuum",
            "find /var/log",
            "find /var/crash",
        ] {
            assert!(!h.ran(other), "{other}");
        }
        assert!(h.ran("docker image prune --force"));
    }

    #[test]
    fn the_window_marks_itself_and_records_its_run() {
        let h = Fake::default();
        let log = Lines::default();
        let c = config("MANAGED_MYSQL_ENABLED=false\nMANAGED_POSTGRES_ENABLED=false\n");
        Maintenance::new(&h, &log, &c, window(false)).run().unwrap();
        let calls = h.calls.lock().unwrap().clone();
        assert!(calls.iter().any(|c| c.starts_with(
            "openssl x509 -in /etc/coolify-dbhost/ca/ca.pem -noout -checkend 31536000"
        )));
        assert!(h.content(&format!("{STATE_DIR}/{LAST_RUN_FILE}")).is_some());
        assert!(!h.exists(WINDOW_FLAG));
        assert!(log.text().contains("maintenance finished"));
    }
}
