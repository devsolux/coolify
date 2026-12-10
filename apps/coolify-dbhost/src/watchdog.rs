//! The health checks, every five minutes from a timer.
//!
//! Each check raises an alert or resolves it. An alert goes out once a problem was found the number of times in a row
//! that the check asks for, again after `ALERT_REMIND_HOURS` (or the check's own interval), and a recovery message
//! closes it. The state of each open problem is a file under the alerts directory, "count sent title". A failing check
//! never hides the ones after it. During the maintenance window the containers and the engines are not checked: the
//! window restarts them on purpose. On a full disk the watchdog cleans up and frees space first.

use std::cell::Cell;
use std::io;

use chrono::{TimeZone as _, Utc};
use coolify_dbhost::alert::{self as state, Severity, State};
use coolify_dbhost::backup::{BACKUP_KEY, BACKUP_KEY_SAVED, PAUSED_FILE, archive_queue_max_gb};
use coolify_dbhost::config::Config;
use coolify_dbhost::paths::{AGENT, ALERTS_DIR, DATA_LOCK, STATE_DIR};
use coolify_dbhost::redis::{REDIS_HOME, container as redis_container, dir as redis_dir};
use serde_json::{Value, json};

use crate::backups::{BACKUP_UNIT, VERIFY_UNIT};
use crate::host::Host;
use crate::log::{Quiet, Sink};
use crate::{alert, docker, firewall, mysql, pgbackrest, postgresql, redis};

pub const COMPONENT: &str = "watchdog";
/// The five-minute check.
pub const UNIT: &str = "coolify-dbhost-watchdog";
/// One watchdog at a time; a second one leaves at once.
pub const LOCK: &str = "/run/lock/coolify-dbhost-watchdog.lock";
/// Present while the maintenance window runs.
pub const WINDOW_FLAG: &str = "/run/coolify-dbhost-maintenance";
/// When the watchdog ran last, under the state directory.
pub const LAST_RUN_FILE: &str = "watchdog-last-run";
/// The killed processes reported last, so each is reported once.
const LAST_OOM: &str = ".last-oom";
const REBOOT_REQUIRED: &str = "/var/run/reboot-required";
const MAINTENANCE_UNIT: &str = "coolify-dbhost-maintenance";

pub struct Watchdog<'a> {
    h: &'a dyn Host,
    log: &'a dyn Sink,
    c: &'a Config,
    now: i64,
    open: Cell<u32>,
}

impl std::fmt::Debug for Watchdog<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watchdog").finish_non_exhaustive()
    }
}

/// The seconds since the epoch that `stat -c %Y` reports for `path`.
fn mtime(h: &dyn Host, path: &str) -> Option<i64> {
    h.run("stat", &["-c", "%Y", path], None)
        .ok()
        .filter(|o| o.ok())
        .and_then(|o| o.stdout.trim().parse().ok())
}

/// `df --output=FIELD PATH`: the number in its last line.
fn df_number(h: &dyn Host, field: &str, path: &str) -> Option<i64> {
    let out = h
        .run("df", &[&format!("--output={field}"), path], None)
        .ok()?;
    if !out.ok() {
        return None;
    }
    let digits: String = out
        .stdout
        .lines()
        .last()?
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// The non-empty lines of a command's output, joined by a space.
fn joined(h: &dyn Host, program: &str, args: &[&str]) -> String {
    h.run(program, args, None)
        .map(|o| {
            o.stdout
                .lines()
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

/// The processes the kernel or systemd-oomd stopped, as the journal names them, sorted, without duplicates, at most
/// five.
pub fn killed_processes(journal: &str) -> Vec<String> {
    // "... Killed process PID (NAME)", or a signal and the rest of the line.
    const KILLED: [&str; 2] = [
        "Memory cgroup out of memory: Killed process ",
        "Out of memory: Killed process ",
    ];
    const SIGNALS: [&str; 2] = ["sending SIGTERM to process ", "sending SIGKILL to process "];
    let mut found = Vec::new();
    for line in journal.lines() {
        let mut at = 0;
        while at < line.len() {
            // The leftmost match from here; at the same place, the longer pattern.
            let next = KILLED
                .iter()
                .chain(SIGNALS.iter())
                .filter_map(|p| line[at..].find(p).map(|i| (at + i, *p)))
                .min_by_key(|(i, p)| (*i, std::cmp::Reverse(p.len())));
            let Some((start, prefix)) = next else { break };
            let after = &line[start + prefix.len()..];
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            let rest = &after[digits..];
            let len = if digits == 0 {
                None
            } else if SIGNALS.contains(&prefix) {
                rest.starts_with(' ').then_some(line.len() - start)
            } else {
                rest.strip_prefix(" (")
                    .and_then(|r| r.find(')').filter(|j| *j > 0))
                    .map(|j| prefix.len() + digits + 2 + j + 1)
            };
            match len {
                Some(n) => {
                    found.push(line[start..start + n].to_owned());
                    at = start + n;
                }
                // The patterns start with an ASCII letter, so the next byte starts a character.
                None => at = start + 1,
            }
        }
    }
    found.sort();
    found.dedup();
    found.truncate(5);
    found
}

/// `docker stats` lines, `12.5MiB / 1GiB name`, as "N MB name", largest first, at most five.
pub fn largest_containers(stats: &str) -> String {
    let mut rows: Vec<(i64, String)> = stats
        .lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let usage = words.next()?;
            let name = l.split_whitespace().last()?;
            let unit: String = usage
                .chars()
                .filter(|c| !c.is_ascii_digit() && *c != '.')
                .collect();
            let number: String = usage
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            let mut v: f64 = number.parse().unwrap_or(0.0);
            if unit == "GiB" {
                v *= 1024.0;
            } else if unit == "KiB" {
                v /= 1024.0;
            }
            #[allow(clippy::cast_possible_truncation)]
            Some((v as i64, name.to_owned()))
        })
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    rows.iter()
        .take(5)
        .map(|(mb, name)| format!("{mb} MB {name}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The open problems: `key` and the state in its file.
pub fn open_problems(h: &dyn Host) -> Vec<(String, State)> {
    let names = h
        .run(
            "find",
            &[
                ALERTS_DIR,
                "-mindepth",
                "1",
                "-maxdepth",
                "1",
                "-type",
                "f",
                "-printf",
                "%f\n",
            ],
            None,
        )
        .map(|o| o.stdout)
        .unwrap_or_default();
    let mut keys: Vec<&str> = names.lines().filter(|k| state::valid_key(k)).collect();
    keys.sort_unstable();
    keys.into_iter()
        .map(|k| {
            let s = h
                .read_file(&format!("{ALERTS_DIR}/{k}"))
                .map(|t| State::parse(&t))
                .unwrap_or(State {
                    count: 0,
                    sent: 0,
                    title: String::new(),
                    severity: None,
                });
            (k.to_owned(), s)
        })
        .collect()
}

/// How serious an open problem is when its file does not say: from its key, as an older file keeps only the
/// title.
pub fn severity_of(key: &str) -> Severity {
    let critical = [
        "docker",
        "mysql-query",
        "postgresql-query",
        "wal-archive",
        "wal-queue",
        "backup-age",
        "firewall",
        "ufw",
        "timers",
    ];
    if critical.contains(&key)
        || key.starts_with("container-")
        || key.starts_with("redis-registry-")
    {
        Severity::Critical
    } else {
        Severity::Warning
    }
}

/// `coolify-dbhost watchdog status`: the open problems and when the checks ran last.
pub fn status_text(h: &dyn Host) -> String {
    let open = open_problems(h);
    let mut out = format!("open problems: {}\n", open.len());
    for (k, s) in open {
        out.push_str(&format!("  {k}: {}\n", s.title));
    }
    out
}

/// The health checks for coolify-rs: the open problems and when the checks ran last.
pub fn report(h: &dyn Host) -> Value {
    let last = h
        .read_file(&format!("{STATE_DIR}/{LAST_RUN_FILE}"))
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok());
    let open: Vec<Value> = open_problems(h)
        .into_iter()
        .map(|(key, s)| {
            json!({
                "key": key,
                "title": s.title,
                "severity": s.severity.unwrap_or_else(|| severity_of(&key)).as_str(),
                "count": s.count,
                "alerted": (s.sent > 0).then(|| Utc.timestamp_opt(s.sent, 0).single().map(|t| t.to_rfc3339())).flatten(),
            })
        })
        .collect();
    json!({
        "open": open,
        "last_run": last.and_then(|t| Utc.timestamp_opt(t, 0).single()).map(|t| t.to_rfc3339()),
        "maintenance": h.exists(WINDOW_FLAG),
    })
}

impl<'a> Watchdog<'a> {
    pub fn new(h: &'a dyn Host, log: &'a dyn Sink, c: &'a Config) -> Self {
        Watchdog {
            h,
            log,
            c,
            now: Utc::now().timestamp(),
            open: Cell::new(0),
        }
    }

    /// For the tests: a fixed clock.
    #[cfg(test)]
    fn at(mut self, now: i64) -> Self {
        self.now = now;
        self
    }

    fn remind_hours(&self) -> i64 {
        self.c.int("ALERT_REMIND_HOURS")
    }

    /// Records a problem under `key` and logs it. The alert goes out once the problem was seen `need` times in a row,
    /// and again every `remind_hours` (`ALERT_REMIND_HOURS` by default).
    pub fn raise(
        &self,
        key: &str,
        severity: Severity,
        title: &str,
        body: &str,
        need: u64,
        remind_hours: Option<i64>,
    ) -> io::Result<()> {
        let file = format!("{ALERTS_DIR}/{key}");
        let mut s = self
            .h
            .read_file(&file)
            .ok()
            .filter(|t| !t.is_empty())
            .map(|t| State::parse(&t))
            .unwrap_or(State {
                count: 0,
                sent: 0,
                title: String::new(),
                severity: None,
            });
        s.count += 1;
        s.title = title.to_owned();
        s.severity = Some(severity);
        self.open.set(self.open.get() + 1);
        self.log
            .warn(&format!("{title}: {}", body.replace('\n', " ")))?;
        if state::due(
            &s,
            need,
            remind_hours.unwrap_or_else(|| self.remind_hours()),
            self.now,
        ) && alert::send(self.h, self.log, self.c, severity, title, body)?
        {
            s.sent = self.now;
        }
        self.h.write_file(&file, s.render().as_bytes(), 0o600)
    }

    /// Closes a problem: a recovery message for an alert that went out, then the problem is closed. When the message
    /// does not go out, the problem stays open and the next check tries again.
    pub fn resolve(&self, key: &str) -> io::Result<()> {
        let file = format!("{ALERTS_DIR}/{key}");
        if !self.h.exists(&file) {
            return Ok(());
        }
        let s = State::parse(&self.h.read_file(&file).unwrap_or_default());
        if s.sent != 0
            && !alert::send(
                self.h,
                self.log,
                self.c,
                Severity::Recovered,
                &s.title,
                "The check is healthy again.",
            )?
        {
            return Ok(());
        }
        self.h.remove_file(&file)
    }

    /// The window restarts the servers on purpose; its flag counts for an hour at most.
    fn in_maintenance(&self) -> bool {
        self.h.exists(WINDOW_FLAG)
            && mtime(self.h, WINDOW_FLAG).is_some_and(|t| self.now - t < 3600)
    }

    fn check_docker(&self) -> io::Result<bool> {
        if self.h.succeeds("timeout", &["20", "docker", "info"]) {
            self.resolve("docker")?;
            return Ok(true);
        }
        self.raise(
            "docker",
            Severity::Critical,
            "Docker is not responding",
            "systemctl status docker",
            1,
            None,
        )?;
        Ok(false)
    }

    fn expected_containers(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.c.mysql_enabled() {
            out.push(mysql::CONTAINER.to_owned());
        }
        if self.c.postgres_enabled() {
            out.push(postgresql::CONTAINER.to_owned());
        }
        out.extend(redis::names(self.h).iter().map(|n| redis_container(n)));
        out
    }

    fn check_containers(&self) -> io::Result<()> {
        let maintenance = self.in_maintenance();
        for name in self.expected_containers() {
            if maintenance {
                continue;
            }
            let mut st = docker::health(self.h, &name);
            if st == "none" {
                st = "healthy".to_owned();
            }
            match st.as_str() {
                "healthy" => self.resolve(&format!("container-{name}"))?,
                "starting" => {}
                _ => {
                    let details = self
                        .h
                        .run(
                            "docker",
                            &[
                                "container",
                                "inspect",
                                "-f",
                                "status {{.State.Status}}, exit code {{.State.ExitCode}}, OOM killed {{.State.OOMKilled}}, restarts {{.RestartCount}}",
                                &name,
                            ],
                            None,
                        )
                        .ok()
                        .filter(|o| o.ok())
                        .map(|o| o.stdout.trim().to_owned())
                        .unwrap_or_else(|| "The container does not exist.".to_owned());
                    self.raise(
                        &format!("container-{name}"),
                        Severity::Critical,
                        &format!("container {name} is {st}"),
                        &details,
                        2,
                        None,
                    )?;
                }
            }
        }
        let looping = if self.c.shared() {
            docker::own_with_status(self.h, "restarting").join(" ")
        } else {
            joined(
                self.h,
                "docker",
                &[
                    "ps",
                    "--filter",
                    "status=restarting",
                    "--format",
                    "{{.Names}}",
                ],
            )
        };
        if looping.is_empty() {
            self.resolve("restarting")
        } else {
            self.raise(
                "restarting",
                Severity::Warning,
                "containers restart again and again",
                &looping,
                2,
                None,
            )
        }
    }

    fn check_memory(&self) -> io::Result<()> {
        let meminfo = self.h.read_file("/proc/meminfo").unwrap_or_default();
        let kb = |field: &str| {
            meminfo
                .lines()
                .find(|l| l.starts_with(field))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0)
        };
        let (total, available) = (kb("MemTotal:") / 1024, kb("MemAvailable:") / 1024);
        if total > 0 {
            let used = (total - available) * 100 / total;
            if used >= self.c.int("WATCHDOG_MEMORY_PERCENT") {
                let stats = self
                    .h
                    .run(
                        "docker",
                        &[
                            "stats",
                            "--no-stream",
                            "--format",
                            "{{.MemUsage}} {{.Name}}",
                        ],
                        None,
                    )
                    .map(|o| o.stdout)
                    .unwrap_or_default();
                self.raise(
                    "memory",
                    Severity::Warning,
                    &format!("memory at {used}%"),
                    &format!(
                        "{available} MB of {total} MB available. Largest containers:\n{}",
                        largest_containers(&stats)
                    ),
                    2,
                    None,
                )?;
            } else {
                self.resolve("memory")?;
            }
        }
        // A process that was killed for memory is an event, not a state: it is reported once.
        let journal = self
            .h
            .run(
                "journalctl",
                &["--since", "-6min", "--no-pager", "-o", "cat"],
                None,
            )
            .map(|o| o.stdout)
            .unwrap_or_default();
        let killed = killed_processes(&journal).join("\n");
        let last_file = format!("{ALERTS_DIR}/{LAST_OOM}");
        let last = self.h.read_file(&last_file).unwrap_or_default();
        if !killed.is_empty() && last.trim_end_matches('\n') != killed {
            self.h
                .write_file(&last_file, format!("{killed}\n").as_bytes(), 0o600)?;
            self.log
                .warn(&format!("memory: {}", killed.replace('\n', "; ")))?;
            alert::send(
                self.h,
                self.log,
                self.c,
                Severity::Warning,
                "a process was stopped because memory ran out",
                &format!(
                    "{killed}\nRaise the limit of the Redis (coolify-dbhost project), lower a buffer pool, or use a larger server."
                ),
            )?;
        }
        Ok(())
    }

    fn check_mysql(&self) -> io::Result<()> {
        if !self.c.mysql_enabled()
            || self.in_maintenance()
            || docker::health(self.h, mysql::CONTAINER) != "healthy"
        {
            return Ok(());
        }
        let out = self.h.run(
            "timeout",
            &[
                "20",
                "docker",
                "exec",
                mysql::CONTAINER,
                "mysql",
                "--defaults-extra-file=/run/mysql-clients/monitor.cnf",
                "-N",
                "-B",
                "-e",
                "SHOW GLOBAL STATUS LIKE 'Threads_connected'; SHOW GLOBAL VARIABLES LIKE 'max_connections'",
            ],
            None,
        )?;
        let values: Vec<i64> = out
            .stdout
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1).and_then(|v| v.parse().ok()))
            .collect();
        let (Some(&threads), Some(&max), true) = (values.first(), values.get(1), out.ok()) else {
            return self.raise(
                "mysql-query",
                Severity::Critical,
                "MySQL does not answer queries",
                "The monitoring account could not run a query within 20 seconds.",
                2,
                None,
            );
        };
        if max <= 0 {
            return Ok(());
        }
        self.resolve("mysql-query")?;
        let percent = threads * 100 / max;
        if percent >= self.c.int("WATCHDOG_CONNECTION_PERCENT") {
            self.raise(
                "mysql-connections",
                Severity::Warning,
                &format!("MySQL connections at {percent}%"),
                &format!(
                    "Threads_connected {threads} of max_connections {max}. Look for idle connections, or raise MYSQL_MAX_CONNECTIONS."
                ),
                2,
                None,
            )
        } else {
            self.resolve("mysql-connections")
        }
    }

    fn check_postgresql(&self) -> io::Result<()> {
        if !self.c.postgres_enabled()
            || self.in_maintenance()
            || docker::health(self.h, postgresql::CONTAINER) != "healthy"
        {
            return Ok(());
        }
        // coreutils timeout cannot run a function, so the query goes straight to psql in the container.
        let sql = "SELECT (SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend'), current_setting('max_connections'), \
                   COALESCE(last_failed_time > COALESCE(last_archived_time, 'epoch'), false), COALESCE(extract(epoch FROM last_archived_time)::bigint, 0), failed_count, \
                   extract(epoch FROM pg_postmaster_start_time())::bigint FROM pg_stat_archiver";
        let out = self.h.run(
            "timeout",
            &[
                "20",
                "docker",
                "exec",
                "-u",
                "postgres",
                postgresql::CONTAINER,
                "psql",
                "-X",
                "-q",
                "-A",
                "-t",
                "-F",
                " ",
                "-v",
                "ON_ERROR_STOP=1",
                "-d",
                "postgres",
                "-c",
                sql,
            ],
            None,
        )?;
        let words: Vec<&str> = out.stdout.split_whitespace().collect();
        let num = |i: usize| words.get(i).and_then(|v| v.parse::<i64>().ok());
        let (
            Some(connections),
            Some(max),
            Some(failing),
            Some(archived),
            Some(failed),
            Some(started),
        ) = (
            num(0),
            num(1),
            words.get(2).copied(),
            num(3),
            num(4),
            num(5),
        )
        else {
            return self.raise(
                "postgresql-query",
                Severity::Critical,
                "PostgreSQL does not answer queries",
                "A query on the local socket did not finish within 20 seconds.",
                2,
                None,
            );
        };
        if !out.ok() || max <= 0 {
            return self.raise(
                "postgresql-query",
                Severity::Critical,
                "PostgreSQL does not answer queries",
                "A query on the local socket did not finish within 20 seconds.",
                2,
                None,
            );
        }
        self.resolve("postgresql-query")?;
        let percent = connections * 100 / max;
        if percent >= self.c.int("WATCHDOG_CONNECTION_PERCENT") {
            self.raise(
                "postgresql-connections",
                Severity::Warning,
                &format!("PostgreSQL connections at {percent}%"),
                &format!(
                    "{connections} of max_connections {max}. Look for idle connections, use a pool, or raise POSTGRES_MAX_CONNECTIONS."
                ),
                2,
                None,
            )?;
        } else {
            self.resolve("postgresql-connections")?;
        }
        // The WAL archive is what a recovery to a point in time replays. A failing archive_command keeps the WAL on
        // this server, so the server keeps running, but the recovery window stops growing.
        if self.c.backups_enabled() && failing == "t" {
            let age = (self.now - archived.max(started)) / 60;
            if age >= self.c.int("WATCHDOG_WAL_ARCHIVE_MAX_AGE_MINUTES") {
                self.raise(
                    "wal-archive",
                    Severity::Critical,
                    &format!("PostgreSQL cannot archive its WAL for {age} minutes"),
                    &format!(
                        "failed_count {failed}. A recovery to a point in time has a gap from here on. Check: docker exec -u postgres {} pgbackrest --stanza=main check; logs in {}/logs/pgbackrest",
                        postgresql::CONTAINER,
                        postgresql::HOME
                    ),
                    1,
                    None,
                )?;
            }
        } else {
            self.resolve("wal-archive")?;
        }
        // pgBackRest drops WAL silently when its queue is full (S3 unreachable for long); pg_stat_archiver does not
        // show it.
        match self.archive_health() {
            Some(reason) if self.c.backups_enabled() => self.raise(
                "wal-queue",
                Severity::Critical,
                "the WAL archive of PostgreSQL has a gap or is about to get one",
                &format!("{reason}. Fix the connection to the backup target, then run: coolify-dbhost backup run"),
                1,
                None,
            ),
            _ => self.resolve("wal-queue"),
        }
    }

    /// Why the WAL archive has a gap or is about to get one, or nothing.
    fn archive_health(&self) -> Option<String> {
        if !self.c.postgres_enabled() || !self.c.backups_enabled() {
            return None;
        }
        let conf = self
            .h
            .read_file(&pgbackrest::conf_path())
            .unwrap_or_default();
        let max = conf
            .lines()
            .find_map(|l| {
                l.strip_prefix("archive-push-queue-max=")?
                    .strip_suffix("GB")?
                    .parse::<i64>()
                    .ok()
            })
            .unwrap_or_else(|| {
                archive_queue_max_gb(
                    df_number(self.h, "size", "/").map_or(0, |b| b / (1024 * 1024 * 1024)),
                )
            });
        let status = format!(
            "{}/data/{}/docker/pg_wal/archive_status",
            postgresql::HOME,
            self.c.get("POSTGRES_VERSION")
        );
        let ready = self
            .h
            .run(
                "find",
                &[&status, "-maxdepth", "1", "-name", "*.ready"],
                None,
            )
            .map(|o| o.stdout.lines().filter(|l| !l.is_empty()).count())
            .unwrap_or(0);
        let queue = i64::try_from(ready).unwrap_or(i64::MAX).saturating_mul(16);
        if max > 0 && queue * 100 >= max * 1024 * 80 {
            return Some(format!(
                "the WAL archive queue holds {queue} MB, {}% of archive-push-queue-max ({max} GB): WAL does not reach the backup target, and pgBackRest drops it when the queue is full",
                queue * 100 / (max * 1024)
            ));
        }
        let since = Utc
            .timestamp_opt(self.now - 24 * 3600, 0)
            .single()
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default();
        let logs = self
            .h
            .run(
                "find",
                &[
                    &format!("{}/logs/pgbackrest", postgresql::HOME),
                    "-maxdepth",
                    "1",
                    "-name",
                    "*.log",
                    "-mmin",
                    "-1440",
                    "-exec",
                    "cat",
                    "{}",
                    "+",
                ],
                None,
            )
            .map(|o| o.stdout)
            .unwrap_or_default();
        let drop = logs.lines().rfind(|l| {
            l.get(..19).is_some_and(|ts| ts >= since.as_str())
                && (l.contains("dropped WAL file") || l.contains("archive queue exceeded"))
        })?;
        Some(format!(
            "pgBackRest dropped WAL in the last 24 hours, the point-in-time window has a gap; take a full backup: {}",
            drop.chars().take(160).collect::<String>()
        ))
    }

    /// A durable Redis refuses writes at its limit (noeviction): the application must hear about it before.
    fn check_redis(&self) -> io::Result<()> {
        for name in redis::names(self.h) {
            let loaded = redis::load(self.h, &name);
            let Ok((p, pw)) = loaded else {
                self.raise(
                    &format!("redis-registry-{name}"),
                    Severity::Critical,
                    &format!("the registry entry of the Redis of {name} is damaged"),
                    &format!(
                        "Restore {}/project.conf from a backup (item files): coolify-dbhost backup show",
                        redis_dir(&name)
                    ),
                    1,
                    None,
                )?;
                continue;
            };
            self.resolve(&format!("redis-registry-{name}"))?;
            if p.cache
                || docker::health(self.h, &p.container()) != "healthy"
                || self.in_maintenance()
            {
                continue;
            }
            let info = redis::admin(self.h, &p, &pw, "INFO memory").unwrap_or_default();
            let field = |k: &str| {
                info.lines().find_map(|l| {
                    l.trim_end_matches('\r')
                        .strip_prefix(&format!("{k}:"))?
                        .parse::<i64>()
                        .ok()
                })
            };
            match (field("used_memory"), field("maxmemory")) {
                (Some(used), Some(max)) if max > 0 && used * 100 / max >= 85 => self.raise(
                    &format!("redis-memory-{name}"),
                    Severity::Warning,
                    &format!("Redis of {name} is {}% full", used * 100 / max),
                    &format!("At 100% it refuses writes. Raise its limit: coolify-dbhost project resize {name} redis MB"),
                    2,
                    None,
                )?,
                _ => self.resolve(&format!("redis-memory-{name}"))?,
            }
        }
        Ok(())
    }

    fn backup_age_hours(&self) -> i64 {
        let (last, _) = crate::backup::last_times(self.h);
        (self.now - last) / 3600
    }

    fn check_backup(&self) -> io::Result<()> {
        let age = self.backup_age_hours();
        let max = self.c.int("WATCHDOG_BACKUP_MAX_AGE_HOURS");
        if !self.c.backups_enabled() {
            self.resolve("backup-age")?;
            self.raise(
                "backups-off",
                Severity::Warning,
                "backups are off",
                "Set BACKUP_LOCAL_ENABLED=true or BACKUP_S3_ENABLED=true. A lost server or a deleted database cannot be restored, and PostgreSQL has no recovery to a point in time.",
                1,
                Some(168),
            )?;
        } else if age >= max {
            self.resolve("backups-off")?;
            self.raise(
                "backup-age",
                Severity::Critical,
                &format!("no complete backup for {age} hours"),
                &format!(
                    "Target: {}. Limit: {max} hours. Check: journalctl -u {BACKUP_UNIT}",
                    self.c.backup_targets()
                ),
                1,
                None,
            )?;
        } else {
            self.resolve("backups-off")?;
            self.resolve("backup-age")?;
        }
        // A Redis that is frozen although no backup is running.
        let paused = if self.c.shared() {
            docker::own_with_status(self.h, "paused").join(" ")
        } else {
            joined(
                self.h,
                "docker",
                &["ps", "--filter", "status=paused", "--format", "{{.Names}}"],
            )
        };
        let idle = !paused.is_empty() && self.h.succeeds("flock", &["-n", DATA_LOCK, "true"]);
        if idle {
            if self.h.read_file(PAUSED_FILE).is_ok_and(|t| !t.is_empty()) {
                let _ = self.h.run(AGENT, &["backup", "unpause"], None);
            }
            self.raise(
                "paused",
                Severity::Warning,
                "frozen containers",
                &paused,
                2,
                None,
            )
        } else {
            self.resolve("paused")
        }
    }

    fn check_disk(&self) -> io::Result<()> {
        let prune = self.c.int("WATCHDOG_DISK_PRUNE_PERCENT");
        let critical = self.c.int("WATCHDOG_DISK_CRITICAL_PERCENT");
        let mut percent = df_number(self.h, "pcent", "/").unwrap_or(0);
        let mut freed = String::new();
        if percent >= prune {
            self.log
                .warn(&format!("root filesystem at {percent}%: cleaning up"))?;
            if self
                .h
                .succeeds("timeout", &["900", AGENT, "maintenance", "--cleanup-only"])
            {
                freed = "caches, unused images, old logs".to_owned();
            }
            // Old backups on this server give way; the newest one and the copies in S3 stay.
            let _ = self
                .h
                .run("timeout", &["1800", AGENT, "backup", "free-space"], None);
            percent = df_number(self.h, "pcent", "/").unwrap_or(percent);
        }
        let freed = if freed.is_empty() {
            "nothing"
        } else {
            freed.as_str()
        };
        if percent >= critical {
            // Binary logs older than a day are expendable only while a fresh backup exists.
            let (last, _) = crate::backup::last_times(self.h);
            if last > 0
                && self.now - last < 26 * 3600
                && self.c.mysql_enabled()
                && docker::health(self.h, mysql::CONTAINER) == "healthy"
            {
                let _ = mysql::root(
                    self.h,
                    "PURGE BINARY LOGS BEFORE (NOW() - INTERVAL 24 HOUR)",
                );
                percent = df_number(self.h, "pcent", "/").unwrap_or(percent);
            }
            self.raise(
                "disk",
                Severity::Critical,
                &format!("root filesystem at {percent}%"),
                &format!(
                    "Cleanup: {freed}. MySQL binary logs older than 24 hours were purged if a fresh backup exists. Free space now: a full disk stops MySQL and PostgreSQL."
                ),
                1,
                Some(1),
            )?;
        } else if percent >= prune {
            self.raise(
                "disk",
                Severity::Warning,
                &format!("root filesystem at {percent}%"),
                &format!("Cleanup: {freed}."),
                1,
                None,
            )?;
        } else {
            self.resolve("disk")?;
        }
        let targets = self
            .h
            .run(
                "df",
                &[
                    "--output=target",
                    "/data",
                    "/var/lib/docker",
                    self.c.get("BACKUP_DIR"),
                ],
                None,
            )
            .map(|o| o.stdout)
            .unwrap_or_default();
        let mut mounts: Vec<&str> = targets
            .lines()
            .skip(1)
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .collect();
        mounts.sort_unstable();
        mounts.dedup();
        for mount in mounts {
            if mount == "/" {
                continue;
            }
            let key = format!("disk{}", mount.replace('/', "-"));
            if !state::valid_key(&key) {
                continue;
            }
            match df_number(self.h, "pcent", mount) {
                Some(p) if p >= prune => self.raise(
                    &key,
                    Severity::Warning,
                    &format!("filesystem {mount} at {p}%"),
                    "Free space or enlarge it.",
                    1,
                    None,
                )?,
                _ => self.resolve(&key)?,
            }
        }
        match df_number(self.h, "ipcent", "/") {
            Some(i) if i >= 90 => self.raise(
                "inodes",
                Severity::Warning,
                &format!("root filesystem inodes at {i}%"),
                "df -i /",
                1,
                None,
            ),
            _ => self.resolve("inodes"),
        }
    }

    /// The server certificates are renewed in the maintenance window from 45 days before their end; 21 days means
    /// that failed.
    fn check_certificates(&self) -> io::Result<()> {
        let mut certs = vec![
            format!("{}/tls/server/server-cert.pem", mysql::HOME),
            format!("{}/tls/server-cert.pem", postgresql::HOME),
        ];
        certs.extend(
            redis::names(self.h)
                .iter()
                .map(|n| format!("{REDIS_HOME}/{n}/tls/server-cert.pem")),
        );
        let expiring: String = certs
            .iter()
            .filter(|cert| {
                self.h.read_file(cert).is_ok_and(|t| !t.is_empty())
                    && !self.h.succeeds(
                        "openssl",
                        &["x509", "-in", cert, "-noout", "-checkend", "1814400"],
                    )
            })
            .map(|cert| format!("{cert}\n"))
            .collect();
        if expiring.is_empty() {
            self.resolve("server-certificates")
        } else {
            self.raise(
                "server-certificates",
                Severity::Warning,
                "server certificates expire within 21 days",
                &format!("{expiring}Run: coolify-dbhost maintenance --certificates"),
                1,
                Some(24),
            )
        }
    }

    fn check_firewall(&self) -> io::Result<()> {
        if firewall::status(self.h, &Quiet, self.c).unwrap_or(false) {
            self.resolve("firewall")?;
        } else {
            let _ = firewall::apply(self.h, &Quiet, self.c);
            let now = if firewall::status(self.h, &Quiet, self.c).unwrap_or(false) {
                "active"
            } else {
                "FAILED"
            };
            self.raise(
                "firewall",
                Severity::Critical,
                "the container port guard was missing",
                &format!("It was applied again: {now}."),
                1,
                None,
            )?;
        }
        // A shared host leaves the server's firewall to its owner (ADR 0021).
        if self.c.shared() {
            return self.resolve("ufw");
        }
        let ufw = self
            .h
            .run("ufw", &["status"], None)
            .map(|o| o.stdout)
            .unwrap_or_default();
        if ufw.lines().any(|l| l.starts_with("Status: active")) {
            self.resolve("ufw")
        } else {
            self.raise(
                "ufw",
                Severity::Critical,
                "ufw is inactive",
                "Run: ufw enable",
                1,
                None,
            )
        }
    }

    fn check_timers(&self) -> io::Result<()> {
        let mut units = vec![format!("{MAINTENANCE_UNIT}.timer")];
        if self.c.backups_enabled() {
            units.push(format!("{BACKUP_UNIT}.timer"));
            units.push(format!("{VERIFY_UNIT}.timer"));
        }
        let missing: Vec<String> = units
            .into_iter()
            .filter(|u| !self.h.succeeds("systemctl", &["is-active", "--quiet", u]))
            .collect();
        if missing.is_empty() {
            self.resolve("timers")
        } else {
            self.raise(
                "timers",
                Severity::Critical,
                "scheduled jobs are not active",
                &missing.join(" "),
                1,
                None,
            )
        }
    }

    fn check_escrow(&self) -> io::Result<()> {
        if self.c.backups_enabled()
            && self.h.read_file(BACKUP_KEY).is_ok_and(|k| !k.is_empty())
            && !self.h.exists(BACKUP_KEY_SAVED)
        {
            self.raise(
                "escrow",
                Severity::Warning,
                "the backup key has no confirmed copy outside this server",
                &format!("Copy {BACKUP_KEY} to a safe place, then choose I Have Saved It on the Backups page."),
                1,
                Some(24),
            )
        } else {
            self.resolve("escrow")
        }
    }

    /// Security updates of the kernel and of libraries are installed unattended, but work only after a restart.
    fn check_reboot(&self) -> io::Result<()> {
        match mtime(self.h, REBOOT_REQUIRED).filter(|_| self.h.exists(REBOOT_REQUIRED)) {
            Some(since) if self.now - since > 7 * 86400 => {
                let day = Utc
                    .timestamp_opt(since, 0)
                    .single()
                    .map(|t| t.format("%Y-%m-%d").to_string())
                    .unwrap_or_default();
                self.raise(
                    "reboot",
                    Severity::Warning,
                    "the server needs a restart for security updates",
                    &format!("Waiting since {day}. Restart it in a quiet hour: reboot"),
                    1,
                    Some(168),
                )
            }
            _ => self.resolve("reboot"),
        }
    }

    /// Runs every check, in a fixed order. Answers the number of open problems.
    pub fn run(&self) -> io::Result<u32> {
        self.h.create_dir(ALERTS_DIR, 0o700)?;
        // A failing check must not hide the ones after it.
        self.guard("firewall", self.check_firewall())?;
        if self.check_docker().unwrap_or(false) {
            self.guard("containers", self.check_containers())?;
            self.guard("MySQL", self.check_mysql())?;
            self.guard("PostgreSQL", self.check_postgresql())?;
            self.guard("Redis", self.check_redis())?;
        }
        self.guard("memory", self.check_memory())?;
        self.guard("disk", self.check_disk())?;
        self.guard("backups", self.check_backup())?;
        self.guard("certificates", self.check_certificates())?;
        self.guard("timers", self.check_timers())?;
        self.guard("backup key", self.check_escrow())?;
        self.guard("reboot", self.check_reboot())?;
        self.h.write_file(
            &format!("{STATE_DIR}/{LAST_RUN_FILE}"),
            format!("{}\n", self.now).as_bytes(),
            0o644,
        )?;
        let open = self.open.get();
        if open == 0 {
            self.log.ok("all checks passed")?;
        } else {
            self.log.warn(&format!("{open} open problem(s)"))?;
        }
        Ok(open)
    }

    /// A check that failed is logged; the others still run.
    fn guard(&self, what: &str, result: io::Result<()>) -> io::Result<()> {
        if let Err(e) = result {
            self.log.error(&format!("the {what} check failed: {e}"))?;
        }
        Ok(())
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

    const NOW: i64 = 1_800_000_000;
    const HEALTH: &str = "docker container inspect -f {{if not .State.Running}}stopped";

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    fn hooked(extra: &str) -> Config {
        config(&format!(
            "ALERT_WEBHOOK_URL=https://alerts.example.com/hook\nALERT_HOST_LABEL=db\n{extra}"
        ))
    }

    #[test]
    fn a_problem_alerts_after_its_count_reminds_and_recovers() {
        let h = Fake::default();
        let log = Lines::default();
        let c = hooked("");
        let key = "container-managed-mysql";
        let file = format!("{ALERTS_DIR}/{key}");
        let w = Watchdog::new(&h, &log, &c).at(NOW);
        // Some problems must be seen twice in a row before anyone is woken.
        w.raise(
            key,
            Severity::Critical,
            "container managed-mysql is unhealthy",
            "d",
            2,
            None,
        )
        .unwrap();
        assert_eq!(h.count("curl"), 0);
        assert_eq!(
            h.content(&file).unwrap(),
            "1 0 container managed-mysql is unhealthy\ncritical\n"
        );
        w.raise(
            key,
            Severity::Critical,
            "container managed-mysql is unhealthy",
            "d",
            2,
            None,
        )
        .unwrap();
        assert_eq!(h.count("curl"), 1);
        assert!(
            h.stdin_of("curl")
                .unwrap()
                .contains("\\\"severity\\\":\\\"critical\\\"")
        );
        assert_eq!(
            h.content(&file).unwrap(),
            format!("2 {NOW} container managed-mysql is unhealthy\ncritical\n")
        );
        // Within ALERT_REMIND_HOURS nothing more goes out; after it, a reminder.
        Watchdog::new(&h, &log, &c)
            .at(NOW + 3600)
            .raise(key, Severity::Critical, "t", "d", 2, None)
            .unwrap();
        assert_eq!(h.count("curl"), 1);
        Watchdog::new(&h, &log, &c)
            .at(NOW + 6 * 3600)
            .raise(key, Severity::Critical, "t", "d", 2, None)
            .unwrap();
        assert_eq!(h.count("curl"), 2);
        // Healthy again: a recovery message, and the problem is closed.
        w.resolve(key).unwrap();
        assert_eq!(h.count("curl"), 3);
        assert!(h.content(&file).is_none());
        let sent: Vec<String> = h
            .stdin
            .lock()
            .unwrap()
            .iter()
            .map(|(_, s)| s.clone())
            .collect();
        assert!(
            sent[2].contains("\\\"severity\\\":\\\"recovered\\\""),
            "{}",
            sent[2]
        );
        // A problem that never alerted closes quietly.
        w.raise("restarting", Severity::Warning, "t", "d", 2, None)
            .unwrap();
        w.resolve("restarting").unwrap();
        assert_eq!(h.count("curl"), 3);
        assert!(h.content(&format!("{ALERTS_DIR}/restarting")).is_none());
    }

    #[test]
    fn a_recovery_that_cannot_be_sent_keeps_the_problem_open() {
        let h = Fake::default();
        let log = Lines::default();
        let c = hooked("");
        h.file(
            &format!("{ALERTS_DIR}/disk"),
            &format!("3 {NOW} root filesystem at 95%\n"),
        );
        h.answer("curl", 22, "");
        Watchdog::new(&h, &log, &c).at(NOW).resolve("disk").unwrap();
        assert!(h.content(&format!("{ALERTS_DIR}/disk")).is_some());
    }

    #[test]
    fn a_shared_host_watches_only_its_own_containers_and_not_ufw() {
        let h = Fake::default();
        h.answer(
            "docker ps --all --filter status=restarting",
            0,
            "my-app-abc123\t\nredis-shop\ttrue\nmanaged-mysql\t\n",
        );
        h.answer("ufw status", 0, "Status: inactive\n");
        let log = Lines::default();
        let c = config("HOST_PLACEMENT=shared\n");
        let w = Watchdog::new(&h, &log, &c).at(NOW);
        w.check_containers().unwrap();
        assert!(h.content(&format!("{ALERTS_DIR}/restarting")).is_some());
        let text = log.text();
        assert!(
            text.contains("containers restart again and again: redis-shop managed-mysql"),
            "{text}"
        );
        assert!(!text.contains("my-app"), "{text}");
        assert_eq!(h.count("docker ps --filter status=restarting"), 0);
        w.check_firewall().unwrap();
        assert!(h.content(&format!("{ALERTS_DIR}/ufw")).is_none());
        assert_eq!(h.count("ufw status"), 0);

        let dedicated = config("");
        Watchdog::new(&h, &log, &dedicated)
            .at(NOW)
            .check_firewall()
            .unwrap();
        assert!(h.content(&format!("{ALERTS_DIR}/ufw")).is_some());
    }

    #[test]
    fn without_docker_the_engine_checks_wait_and_backups_off_is_reported() {
        let h = Fake::default();
        h.answer("timeout 20 docker info", 1, "");
        let log = Lines::default();
        let c = config("");
        let open = Watchdog::new(&h, &log, &c).at(NOW).run().unwrap();
        assert!(
            h.content(&format!("{ALERTS_DIR}/docker"))
                .unwrap()
                .contains("Docker is not responding")
        );
        assert!(
            h.content(&format!("{ALERTS_DIR}/backups-off"))
                .unwrap()
                .contains("backups are off")
        );
        assert_eq!(h.count("docker ps --filter status=restarting"), 0);
        assert!(open >= 2);
        assert_eq!(
            h.content(&format!("{STATE_DIR}/{LAST_RUN_FILE}")).unwrap(),
            format!("{NOW}\n")
        );
        assert!(log.text().contains("open problem(s)"));
    }

    #[test]
    fn containers_are_left_alone_in_the_maintenance_window() {
        let h = Fake::default();
        h.answer(HEALTH, 0, "unhealthy\n");
        let log = Lines::default();
        let c = config("MANAGED_POSTGRES_ENABLED=false\n");
        h.file(WINDOW_FLAG, "");
        h.answer(
            &format!("stat -c %Y {WINDOW_FLAG}"),
            0,
            &format!("{}\n", NOW - 60),
        );
        Watchdog::new(&h, &log, &c)
            .at(NOW)
            .check_containers()
            .unwrap();
        assert!(
            h.content(&format!("{ALERTS_DIR}/container-managed-mysql"))
                .is_none()
        );
        // A flag older than an hour is a window that died: the checks count again.
        h.answer(
            &format!("stat -c %Y {WINDOW_FLAG}"),
            0,
            &format!("{}\n", NOW - 7200),
        );
        Watchdog::new(&h, &log, &c)
            .at(NOW)
            .check_containers()
            .unwrap();
        assert!(
            h.content(&format!("{ALERTS_DIR}/container-managed-mysql"))
                .unwrap()
                .starts_with("1 0 container managed-mysql is unhealthy")
        );
    }

    #[test]
    fn a_full_disk_is_cleaned_and_binary_logs_go_only_with_a_fresh_backup() {
        let h = Fake::default();
        h.answer("df --output=pcent /", 0, "Use%\n 95%\n");
        h.answer(HEALTH, 0, "healthy\n");
        h.file(
            &format!("{STATE_DIR}/{LAST_SUCCESS_FILE}"),
            &format!("{}\n", NOW - 3600),
        );
        let log = Lines::default();
        let c = config("MANAGED_POSTGRES_ENABLED=false\nBACKUP_LOCAL_ENABLED=true\n");
        Watchdog::new(&h, &log, &c).at(NOW).check_disk().unwrap();
        assert!(h.ran(
            "timeout 900 /usr/local/lib/coolify-dbhost/coolify-dbhost maintenance --cleanup-only"
        ));
        assert!(
            h.ran("timeout 1800 /usr/local/lib/coolify-dbhost/coolify-dbhost backup free-space")
        );
        let purged = |h: &Fake| {
            h.stdin
                .lock()
                .unwrap()
                .iter()
                .any(|(_, s)| s.contains("PURGE BINARY LOGS BEFORE (NOW() - INTERVAL 24 HOUR)"))
        };
        assert!(purged(&h));
        let disk = h.content(&format!("{ALERTS_DIR}/disk")).unwrap();
        // The file says how serious it is: the same key is a warning at 80%.
        assert_eq!(disk, format!("1 {NOW} root filesystem at 95%\ncritical\n"));
        assert!(log.text().contains("root filesystem at 95%: cleaning up"));

        // The last backup is two days old: the binary logs are what a restore would need.
        let h = Fake::default();
        h.answer("df --output=pcent /", 0, "Use%\n 95%\n");
        h.answer(HEALTH, 0, "healthy\n");
        h.file(
            &format!("{STATE_DIR}/{LAST_SUCCESS_FILE}"),
            &format!("{}\n", NOW - 2 * 86400),
        );
        Watchdog::new(&h, &log, &c).at(NOW).check_disk().unwrap();
        assert!(!purged(&h));

        // At 85% it is a warning after the cleanup; at 50% the problem closes.
        let h = Fake::default();
        h.answer("df --output=pcent /", 0, "Use%\n 85%\n");
        Watchdog::new(&h, &log, &c).at(NOW).check_disk().unwrap();
        assert!(
            h.content(&format!("{ALERTS_DIR}/disk"))
                .unwrap()
                .ends_with("root filesystem at 85%\nwarning\n")
        );
        h.answer("df --output=pcent /", 0, "Use%\n 50%\n");
        Watchdog::new(&h, &log, &c).at(NOW).check_disk().unwrap();
        assert!(h.content(&format!("{ALERTS_DIR}/disk")).is_none());
        assert_eq!(h.count("timeout 900"), 1);
    }

    #[test]
    fn the_report_lists_the_open_problems_with_their_severity() {
        let h = Fake::default();
        h.answer(
            "find /var/lib/coolify-dbhost/alerts",
            0,
            "disk\ncontainer-managed-mysql\n.last-oom\n",
        );
        h.file(
            &format!("{ALERTS_DIR}/disk"),
            "1 0 root filesystem at 95%\ncritical\n",
        );
        h.file(
            &format!("{ALERTS_DIR}/container-managed-mysql"),
            &format!("2 {NOW} container managed-mysql is unhealthy\n"),
        );
        h.file(&format!("{STATE_DIR}/{LAST_RUN_FILE}"), &format!("{NOW}\n"));
        let r = report(&h);
        assert_eq!(r["open"].as_array().unwrap().len(), 2);
        assert_eq!(r["open"][0]["key"], "container-managed-mysql");
        assert_eq!(r["open"][0]["severity"], "critical");
        assert_eq!(r["open"][0]["alerted"], "2027-01-15T08:00:00+00:00");
        // The severity the problem was raised with; a file without one falls back to its key.
        assert_eq!(r["open"][1]["severity"], "critical");
        assert_eq!(r["open"][1]["alerted"], Value::Null);
        assert_eq!(r["last_run"], "2027-01-15T08:00:00+00:00");
        assert_eq!(r["maintenance"], false);
        assert_eq!(
            status_text(&h),
            "open problems: 2\n  container-managed-mysql: container managed-mysql is unhealthy\n  disk: root filesystem at 95%\n"
        );
    }

    #[test]
    fn killed_processes_and_the_largest_containers() {
        let journal = "kernel: Memory cgroup out of memory: Killed process 4242 (redis-server) total-vm:1kB\n\
            kernel: Out of memory: Killed process 77 (mysqld) total-vm:2kB\n\
            systemd-oomd[9]: Killed /system.slice/x.scope due to memory pressure\n\
            kernel: Memory cgroup out of memory: Killed process 4242 (redis-server) total-vm:1kB\n";
        assert_eq!(
            killed_processes(journal),
            vec![
                "Memory cgroup out of memory: Killed process 4242 (redis-server)".to_owned(),
                "Out of memory: Killed process 77 (mysqld)".to_owned(),
            ]
        );
        assert!(killed_processes("Out of memory: Killed process x (y)").is_empty());
        assert_eq!(
            largest_containers(
                "512MiB / 1GiB redis-shop\n1.5GiB / 4GiB managed-mysql\n900KiB / 1GiB tiny\n"
            ),
            "1536 MB managed-mysql\n512 MB redis-shop\n0 MB tiny"
        );
    }
}
