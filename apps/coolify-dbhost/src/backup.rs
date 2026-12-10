//! `coolify-dbhost backup`: a backup run, and the safety copy before a project is deleted.
//!
//! A run backs up everything a new server cannot get from anywhere else: every database, every Redis, the keys and the
//! configuration. `BACKUP_LOCAL_ENABLED` and `BACKUP_S3_ENABLED` decide where to; with both, a backup counts only when
//! it has arrived in S3. The rules are in `coolify_dbhost::backup`, restic in [`crate::restic`], pgBackRest in
//! [`crate::pgbackrest`]. Callers take the data lock.

use std::io;
use std::time::{Duration, Instant};

use chrono::{Datelike as _, Utc};
use coolify_dbhost::backup::{
    self as rules, BACKUP_KEY, Item, LAST_SUCCESS_FILE, LAST_VERIFIED_FILE, MIN_FREE_MB,
    MYSQL_DUMP_OPTIONS, PG_TIME_FORMAT, Repository, RunStatus,
};
use coolify_dbhost::config::Config;
use coolify_dbhost::paths::{AGENT, CLIENT_DIR, ETC_DIR, STATE_DIR};
use coolify_dbhost::postgres::PG_PROJECTS;
use coolify_dbhost::projects::{Engine, MYSQL_PROJECTS, MYSQL_SYSTEM_ACCOUNTS, sql_quote};
use coolify_dbhost::redis::{REDIS_HOME, dir as redis_dir};
use coolify_dbhost::restore::Sections;
use serde_json::{Map, Value, json};

use crate::host::Host;
use crate::log::Sink;
use crate::restic::{Restic, State, StreamCheck, Writing, clip, last_line, pause, unpause_all};
use crate::{docker, mysql, pg_projects, pgbackrest, postgresql, projects, redis};

pub const COMPONENT: &str = "backup";

/// Why a copy to S3 has nothing to do.
const NOTHING_TO_COPY: &str = "there is no backup on this server to copy to S3";

/// What `pg_dump` and `pg_dumpall` run as.
const PG_EXEC: [&str; 4] = ["exec", "-u", "postgres", postgresql::CONTAINER];

fn other(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

fn meta(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// Lets every frozen Redis go when a run ends, however it ends.
struct Unpause<'a>(&'a dyn Host);

impl Drop for Unpause<'_> {
    fn drop(&mut self) {
        let _ = unpause_all(self.0);
    }
}

/// Removes a test container, however the test ends.
struct Scratch<'a> {
    h: &'a dyn Host,
    name: String,
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        let _ = self
            .h
            .run("docker", &["rm", "--force", "--volumes", &self.name], None);
    }
}

/// One part of a run: it stores what it can and records what failed in the run.
type Part<'a> = fn(&Backup<'a>, &mut Writing) -> io::Result<()>;

/// What the manifest says a full MySQL dump holds, as the restore reads it: the databases in the order of their
/// sections, and the count of views.
pub(crate) fn full_dump_manifest(meta: &Map<String, Value>) -> (Vec<String>, u64) {
    let databases = meta
        .get("databases")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let views = meta
        .get("views")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        .unwrap_or(0);
    (databases, views)
}

/// The restore's check of a full MySQL dump (`check_full`), made while the backup stores it, so a dump every restore
/// would refuse is not kept and the operator learns why that night instead of during a restore.
struct DumpCheck {
    sections: Sections,
    databases: Vec<String>,
    views: u64,
}

impl DumpCheck {
    fn new(meta: &Map<String, Value>) -> Self {
        let (databases, views) = full_dump_manifest(meta);
        Self {
            sections: Sections::default(),
            databases,
            views,
        }
    }
}

impl StreamCheck for DumpCheck {
    fn feed(&mut self, line: &[u8]) {
        self.sections.feed(line);
    }

    fn verdict(&self) -> Result<(), String> {
        self.sections.backup_verdict(&self.databases, self.views)
    }
}

/// The paths the `files` part may hold, those of them that exist. A recovery restores no other path.
pub fn file_paths() -> [String; 12] {
    [
        ETC_DIR.to_owned(),
        CLIENT_DIR.to_owned(),
        format!("{}/secrets", mysql::HOME),
        format!("{}/tls", mysql::HOME),
        format!("{}/conf", mysql::HOME),
        MYSQL_PROJECTS.to_owned(),
        format!("{}/secrets", postgresql::HOME),
        format!("{}/tls", postgresql::HOME),
        format!("{}/conf", postgresql::HOME),
        PG_PROJECTS.to_owned(),
        REDIS_HOME.to_owned(),
        DOCKER_CONFIG.to_owned(),
    ]
}

/// The registry logins of the server's Docker: a file, where every other path of the `files` part is a directory.
pub const DOCKER_CONFIG: &str = "/root/.docker/config.json";

pub struct Backup<'a> {
    h: &'a dyn Host,
    c: &'a Config,
    log: &'a dyn Sink,
    r: Restic<'a>,
}

impl std::fmt::Debug for Backup<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backup").finish_non_exhaustive()
    }
}

impl<'a> Backup<'a> {
    pub fn new(h: &'a dyn Host, c: &'a Config, log: &'a dyn Sink) -> Self {
        Self {
            h,
            c,
            log,
            r: Restic::new(h, c, log),
        }
    }

    pub fn restic(&self) -> &Restic<'a> {
        &self.r
    }

    // ---------------------------------------------------------------------------------------------------------------
    // A run

    /// A backup run: the keys and configuration, MySQL, PostgreSQL and every Redis; then the copy to S3 and, after a
    /// run without errors, the retention.
    pub fn run(&self) -> io::Result<()> {
        let (h, c, log, r) = (self.h, self.c, self.log, &self.r);
        if !c.backups_enabled() {
            return Err(other(
                "backups are off; set BACKUP_LOCAL_ENABLED=true or BACKUP_S3_ENABLED=true",
            ));
        }
        let started = Instant::now();
        let primary = rules::primary(c);
        r.ensure_key()?;
        r.ensure_repository(primary)?;
        r.check_owner(primary)?;
        if primary == Repository::Server
            && c.s3_enabled()
            && r.state(Repository::S3)? == State::Ready
        {
            r.check_owner(Repository::S3)?;
        }
        let _ = r.run(primary, &["unlock", "--quiet"]);
        if c.local_enabled() {
            let _ = r.free_space();
            if r.space_mb()?.0 < MIN_FREE_MB {
                return Err(other(format!(
                    "less than 2 GB are free in {}; no backup was made",
                    c.get("BACKUP_DIR")
                )));
            }
        }

        let mut w = r.begin("")?;
        let _unpause = Unpause(h);
        unpause_all(h)?;
        let parts: [(&str, Part<'a>); 4] = [
            ("Keys, certificates and configuration", Self::files),
            ("MySQL", Self::managed_mysql),
            ("PostgreSQL", Self::managed_postgresql),
            ("Redis", Self::all_redis),
        ];
        let total = u32::try_from(parts.len()).unwrap_or(u32::MAX);
        for (i, (title, part)) in parts.iter().enumerate() {
            let done = u32::try_from(i).unwrap_or(0);
            log.progress(
                &format!("Part {} of {total} · {title}", done + 1),
                done,
                total,
            )?;
            part(self, &mut w)?;
        }
        let status = if w.errors.is_empty() {
            RunStatus::Complete
        } else {
            RunStatus::Partial
        };
        log.step("Result")?;
        r.store_manifest(&w, status)
            .map_err(|_| other("the manifest could not be written"))?;
        let size: u64 = w.items.iter().map(|i| i.size).sum();
        let added: u64 = w.items.iter().map(|i| i.added).sum();
        log.ok(&format!(
            "backup {}: {} items, {} of data, {} new, in {} s",
            w.run,
            w.items.len(),
            rules::iec(size),
            rules::iec(added),
            started.elapsed().as_secs()
        ))?;

        let synced = self.sync_s3()?;
        let complete = status == RunStatus::Complete;
        if complete && synced {
            h.create_dir(STATE_DIR, 0o700)?;
            h.write_file(
                &format!("{STATE_DIR}/{LAST_SUCCESS_FILE}"),
                format!("{}\n", Utc::now().timestamp()).as_bytes(),
                0o644,
            )?;
            // Old backups are removed only after a backup without errors.
            if !self.retention()? {
                return Err(other(
                    "the backup is complete, but old backups could not be removed",
                ));
            }
        }
        if synced {
            log.ok(&format!("stored: {}", c.backup_targets()))?;
        }
        if !r.free_space()? {
            let text = format!(
                "little free disk space: {}% of the disk is free. Old backups were removed as far as possible",
                r.free_percent()?
            );
            log.warn(&text)?;
            crate::alert::send(
                h,
                log,
                c,
                coolify_dbhost::alert::Severity::Warning,
                "little free disk space",
                &text,
            )?;
        }
        if complete && synced && c.is_true("BACKUP_NOTIFY_SUCCESS") {
            crate::alert::send(
                h,
                log,
                c,
                coolify_dbhost::alert::Severity::Info,
                "backup completed",
                &format!("{}: {} items, {}", w.run, w.items.len(), rules::iec(size)),
            )?;
        }
        if !complete {
            return Err(other(format!("not backed up: {}", w.errors.join(" "))));
        }
        if !synced {
            return Err(other(
                "the backup is complete on this server, but not in S3",
            ));
        }
        Ok(())
    }

    /// Backs up the secrets, certificates, registries and configuration. The backup key is never part of a backup: it
    /// opens them. The data of each Redis is an item of its own.
    fn files(&self, w: &mut Writing) -> io::Result<()> {
        // A shared host's registry logins are coolify-rs's, not the database host's (ADR 0021).
        let paths: Vec<String> = file_paths()
            .into_iter()
            .filter(|p| !(self.c.shared() && p == DOCKER_CONFIG))
            .filter(|p| self.h.exists(p))
            .collect();
        let excludes = [
            format!("/files{BACKUP_KEY}"),
            format!("/files{REDIS_HOME}/*/data"),
        ];
        if !self.r.store_files(w, &paths, &excludes)? {
            w.failed("files");
        }
        self.log
            .ok("keys, certificates, registries and configuration")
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

    /// What a dump of these databases holds, in the order of its sections.
    pub(crate) fn mysql_meta(&self, databases: &[String]) -> io::Result<Map<String, Value>> {
        let mut options = Map::new();
        let mut views: u64 = 0;
        for db in databases {
            let o = mysql::root(
                self.h,
                &format!(
                    "SELECT CONCAT('CHARACTER SET ', default_character_set_name, ' COLLATE ', default_collation_name) FROM information_schema.schemata WHERE schema_name = {}",
                    sql_quote(db)
                ),
            )?;
            options.insert(db.clone(), json!(o.trim()));
            // mysqldump repeats the list of sections for the final view definitions, but only when a view exists.
            views += mysql::root(
                self.h,
                &format!(
                    "SELECT COUNT(*) FROM information_schema.views WHERE table_schema = {}",
                    sql_quote(db)
                ),
            )?
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        }
        let version = mysql::root(self.h, "SELECT VERSION()")?;
        Ok(meta(json!({
            "kind": "managed-mysql",
            "version": version.trim(),
            "views": views,
            "databases": options,
        })))
    }

    /// CREATE USER and GRANT of every account that projects created. System and project accounts are left out: the
    /// MySQL component recreates them from the registry.
    fn dump_accounts(&self) -> io::Result<String> {
        let mut managed: Vec<String> = MYSQL_SYSTEM_ACCOUNTS
            .iter()
            .map(|a| (*a).to_owned())
            .collect();
        managed.extend(projects::mysql_accounts(self.h)?);
        let list: Vec<String> = managed.iter().map(|a| sql_quote(a)).collect();
        let accounts = mysql::root_raw(
            self.h,
            &format!(
                "SELECT CONCAT(QUOTE(User), '@', QUOTE(Host)) FROM mysql.user WHERE User NOT IN ({}) ORDER BY User, Host",
                list.join(",")
            ),
        )?;
        let mut out = String::from(
            "-- Application accounts, generated by coolify-dbhost\nSET NAMES utf8mb4;\n",
        );
        for account in accounts.lines().filter(|l| !l.is_empty()) {
            let create = mysql::root_raw(
                self.h,
                &format!(
                    "SET SESSION print_identified_with_as_hex = ON; SHOW CREATE USER {account}"
                ),
            )?;
            let grants = mysql::root_raw(self.h, &format!("SHOW GRANTS FOR {account}"))?;
            out.push_str(&format!(
                "DROP USER IF EXISTS {account};\n{};\n",
                create.trim_end_matches('\n')
            ));
            for g in grants.lines().filter(|l| !l.is_empty()) {
                out.push_str(g);
                out.push_str(";\n");
            }
        }
        out.push_str("-- Dump completed\n");
        Ok(out)
    }

    /// The `mysqldump` of the backup account, as a command line for `docker`.
    pub(crate) fn mysqldump(extra: &[&str], databases: &[String]) -> Vec<String> {
        let mut argv: Vec<String> = [
            "exec",
            mysql::CONTAINER,
            "mysqldump",
            "--defaults-extra-file=/run/mysql-clients/backup.cnf",
        ]
        .iter()
        .chain(MYSQL_DUMP_OPTIONS)
        .chain(extra)
        .map(|s| (*s).to_owned())
        .collect();
        argv.push("--databases".into());
        argv.extend(databases.iter().cloned());
        argv
    }

    /// Backs up the managed MySQL in one transaction over all databases. The binary log position in its header is where
    /// a recovery to a point in time starts.
    fn managed_mysql(&self, w: &mut Writing) -> io::Result<()> {
        let (h, c, log) = (self.h, self.c, self.log);
        if !c.mysql_enabled() {
            return Ok(());
        }
        if docker::health(h, mysql::CONTAINER) != "healthy" {
            log.error(&format!("{} is not healthy", mysql::CONTAINER))?;
            w.failed("managed-mysql/full");
            return Ok(());
        }
        let version = mysql::root(h, "SELECT VERSION()")?;
        let exclude = c.get("BACKUP_EXCLUDE");
        let databases: Vec<String> = mysql::dump_databases(h, log)?
            .into_iter()
            .filter(|db| !rules::excluded(db, exclude))
            .collect();
        if !databases.is_empty() {
            if !self.wait_for_quiet(600)? {
                log.warn("long transactions are still running; the snapshot may wait up to lock_wait_timeout")?;
            }
            let stored = match self.mysql_meta(&databases) {
                Ok(m) => {
                    let mut check = DumpCheck::new(&m);
                    let argv =
                        Self::mysqldump(&["--source-data=2", "--add-drop-database"], &databases);
                    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                    self.r.store_checked_stream(
                        w,
                        "managed-mysql/full",
                        m,
                        ("docker", &refs),
                        &mut check,
                    )?
                }
                Err(e) => {
                    log.error(&format!("managed-mysql/full: {e}"))?;
                    false
                }
            };
            if !stored {
                w.failed("managed-mysql/full");
            }
        }
        let accounts = match self.dump_accounts() {
            Ok(text) => self.r.store_bytes(
                w,
                "managed-mysql/accounts",
                meta(json!({"kind": "managed-mysql-accounts"})),
                text.as_bytes(),
            )?,
            Err(e) => {
                log.error(&format!("managed-mysql/accounts: {e}"))?;
                false
            }
        };
        if !accounts {
            w.failed("managed-mysql/accounts");
        }
        log.ok(&format!(
            "managed MySQL {}: {} database(s)",
            version.trim(),
            databases.len()
        ))
    }

    /// A database's encoding and locale as a CREATE DATABASE clause.
    pub(crate) fn pg_options(&self, db: &str) -> io::Result<String> {
        if !pgbackrest::valid_database(db) {
            return Err(other(format!("'{db}' is not a database name")));
        }
        postgresql::query(
            self.h,
            "postgres",
            &format!(
                "SELECT format('ENCODING %L LOCALE_PROVIDER %L LC_COLLATE %L LC_CTYPE %L', pg_encoding_to_char(d.encoding), \
                 CASE d.datlocprovider WHEN 'i' THEN 'icu' WHEN 'b' THEN 'builtin' ELSE 'libc' END, d.datcollate, d.datctype) \
                 || CASE d.datlocprovider \
                 WHEN 'i' THEN format(' ICU_LOCALE %L', coalesce(to_jsonb(d) ->> 'datlocale', to_jsonb(d) ->> 'daticulocale')) \
                 WHEN 'b' THEN format(' BUILTIN_LOCALE %L', to_jsonb(d) ->> 'datlocale') \
                 ELSE '' END FROM pg_database d WHERE d.datname = '{db}'"
            ),
        )
        .map(|s| s.trim().to_owned())
    }

    /// The databases of the managed PostgreSQL that accept connections, without the templates and `postgres`.
    fn pg_databases(&self) -> io::Result<Vec<String>> {
        Ok(postgresql::query(
            self.h,
            "postgres",
            "SELECT datname FROM pg_database WHERE NOT datistemplate AND datallowconn AND datname <> 'postgres' ORDER BY 1",
        )?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
    }

    /// One database as `pg_dump -Fc`, uncompressed so restic deduplicates it.
    pub(crate) fn store_pg_database(
        &self,
        w: &mut Writing,
        db: &str,
        project: Option<&str>,
    ) -> io::Result<bool> {
        // A name pg_dump could read as a connection string never reaches it.
        let options = match self.pg_options(db) {
            Ok(o) => o,
            Err(e) => {
                self.log.error(&format!("managed-postgresql/{db}: {e}"))?;
                return Ok(false);
            }
        };
        let mut m = json!({"kind": "managed-postgresql", "database": db, "options": options});
        if let Some(p) = project {
            m["project"] = json!(p);
        }
        let mut argv: Vec<&str> = PG_EXEC.to_vec();
        argv.extend(["pg_dump", "--format=custom", "--compress=0", "-d", db]);
        self.r.store_stream(
            w,
            &format!("managed-postgresql/{db}"),
            meta(m),
            ("docker", &argv),
        )
    }

    fn store_pg_globals(&self, w: &mut Writing) -> io::Result<bool> {
        let mut argv: Vec<&str> = PG_EXEC.to_vec();
        argv.extend(["pg_dumpall", "--globals-only"]);
        self.r.store_stream(
            w,
            "managed-postgresql/globals",
            meta(json!({"kind": "managed-postgresql-globals"})),
            ("docker", &argv),
        )
    }

    /// Backs up the managed PostgreSQL physically with its WAL archive (recovery to a point in time, the whole cluster)
    /// and logically per database (one database, another major version, a copy beside the original).
    fn managed_postgresql(&self, w: &mut Writing) -> io::Result<()> {
        let (h, c, log) = (self.h, self.c, self.log);
        if !c.postgres_enabled() {
            return Ok(());
        }
        if docker::health(h, postgresql::CONTAINER) != "healthy" {
            log.error(&format!("{} is not healthy", postgresql::CONTAINER))?;
            w.failed("managed-postgresql");
            return Ok(());
        }
        if pgbackrest::backup_physical(h, log, c)? {
            log.ok("PostgreSQL: physical backup with pgBackRest")?;
        } else {
            w.failed("managed-postgresql/physical");
        }
        let mut count = 0;
        let exclude = c.get("BACKUP_EXCLUDE");
        for db in self.pg_databases()? {
            if rules::excluded(&db, exclude) {
                continue;
            }
            if self.store_pg_database(w, &db, None)? {
                count += 1;
            } else {
                w.failed(&format!("managed-postgresql/{db}"));
            }
        }
        if !self.store_pg_globals(w)? {
            w.failed("managed-postgresql/globals");
        }
        log.ok(&format!("PostgreSQL: {count} database(s) dumped"))
    }

    fn has_files(&self, dir: &str) -> bool {
        self.h
            .run("ls", &["-A", dir], None)
            .is_ok_and(|o| o.ok() && !o.stdout.trim().is_empty())
    }

    /// Backs up every Redis: each writes a snapshot, then is frozen while its files are copied, so the copy is
    /// consistent. A timer lets it go after `PAUSE_LIMIT_SECONDS` in any case, even if this process dies.
    fn all_redis(&self, w: &mut Writing) -> io::Result<()> {
        let (h, c, log) = (self.h, self.c, self.log);
        let mut count = 0;
        for (i, name) in redis::names(h).into_iter().enumerate() {
            let p = match redis::load(h, &name) {
                Ok((p, _)) => p,
                Err(e) => {
                    log.error(&format!("redis/{name}: {e}"))?;
                    w.failed(&format!("redis/{name}"));
                    continue;
                }
            };
            let data = format!("{}/data", redis_dir(&name));
            if p.cache || rules::excluded(&name, c.get("BACKUP_EXCLUDE")) || !self.has_files(&data)
            {
                continue;
            }
            let container = p.container();
            let running = !matches!(
                docker::health(h, &container).as_str(),
                "stopped" | "missing"
            );
            let timer = format!("coolify-dbhost-unpause-{}-{i}", w.run.to_lowercase());
            if running {
                if redis::save_now(h, &name).is_err() {
                    log.warn(&format!(
                        "{container} did not write a snapshot; its append-only file is copied as it is"
                    ))?;
                }
                pause(h, &container)?;
                let _ = h.run(
                    "systemd-run",
                    &[
                        &format!("--unit={timer}"),
                        &format!("--on-active={}", rules::PAUSE_LIMIT_SECONDS),
                        "--collect",
                        "--quiet",
                        AGENT,
                        "backup",
                        "unpause",
                    ],
                    None,
                );
            }
            let stored = self.r.store_directory(
                w,
                &format!("redis/{name}"),
                meta(json!({"kind": "redis", "project": name, "name": name, "memory_mb": p.memory_mb.to_string()})),
                &data,
            );
            if running {
                let _ = h.run("systemctl", &["stop", &format!("{timer}.timer")], None);
                unpause_all(h)?;
            }
            if stored? {
                count += 1;
            } else {
                w.failed(&format!("redis/{name}"));
            }
        }
        log.ok(&format!("{count} Redis with data"))
    }

    /// Copies this server's backups to S3. A problem with S3 must not end the run, which still has to look after this
    /// server.
    fn sync_s3(&self) -> io::Result<bool> {
        let (c, log, r) = (self.c, self.log, &self.r);
        if !c.s3_enabled() || !c.local_enabled() {
            return Ok(true);
        }
        let started = Instant::now();
        let Some(latest) = r.latest(Repository::Server)? else {
            log.error(NOTHING_TO_COPY)?;
            return Ok(false);
        };
        // The copy takes every snapshot of this host name: the S3 repository must hold no other server's backups.
        if let Err(e) = r
            .ensure_repository(Repository::S3)
            .and_then(|()| r.check_owner(Repository::S3))
        {
            log.error(&e.to_string())?;
            return Ok(false);
        }
        let _ = r.run(Repository::S3, &["unlock", "--quiet"]);
        let out = r.run(
            Repository::S3,
            &[
                "copy",
                "--quiet",
                "--from-repo",
                "/repository",
                "--host",
                rules::BACKUP_HOST,
            ],
        )?;
        if !out.ok() {
            log.error(&format!(
                "copying to S3 failed: {}",
                clip(&last_line(&out.stderr), 200)
            ))?;
            return Ok(false);
        }
        if r.latest(Repository::S3)?.as_deref() != Some(latest.as_str()) {
            log.error("the newest backup did not arrive in S3")?;
            return Ok(false);
        }
        log.ok(&format!(
            "copied to S3 in {} s; the backup stays on this server",
            started.elapsed().as_secs()
        ))?;
        Ok(true)
    }

    /// Removes the backups older than `BACKUP_SERVER_DAYS` on this server and `BACKUP_S3_DAYS` in S3; false when that
    /// failed.
    fn retention(&self) -> io::Result<bool> {
        let (h, c, log, r) = (self.h, self.c, self.log, &self.r);
        if c.local_enabled() {
            let days = c.int("BACKUP_SERVER_DAYS");
            if let Err(e) = r.apply_retention(Repository::Server, days, &[]) {
                log.error(&format!("the retention on this server failed: {e}"))?;
                return Ok(false);
            }
            let size = h
                .run("du", &["-sh", &rules::local_dir(c)], None)
                .ok()
                .and_then(|o| o.stdout.split_whitespace().next().map(str::to_owned))
                .unwrap_or_default();
            log.ok(&format!(
                "server: backups of the last {days} days, {size}, {}% of the disk is free",
                r.free_percent()?
            ))?;
        }
        if !c.s3_enabled() {
            return Ok(true);
        }
        // Blocks that are only partly used are rewritten once a week; that costs traffic.
        let unused = rules::s3_max_unused(Utc::now().weekday().number_from_monday());
        let days = c.int("BACKUP_S3_DAYS");
        if let Err(e) = r.apply_retention(Repository::S3, days, &["--max-unused", unused]) {
            log.error(&format!("the retention in S3 failed: {e}"))?;
            return Ok(false);
        }
        log.ok(&format!("S3: backups of the last {days} days"))?;
        Ok(true)
    }

    /// `coolify-dbhost backup sync`: copy to S3 only.
    pub fn sync(&self) -> io::Result<()> {
        if !(self.c.local_enabled() && self.c.s3_enabled()) {
            return Err(other(
                "a copy needs BACKUP_LOCAL_ENABLED=true and BACKUP_S3_ENABLED=true",
            ));
        }
        // Checked before S3 is touched: a copy needs this server's own backups to copy.
        let r = &self.r;
        if !self
            .h
            .exists(&format!("{}/config", rules::local_dir(self.c)))
        {
            return Err(other(NOTHING_TO_COPY));
        }
        r.check_owner(Repository::Server)?;
        if r.latest(Repository::Server)?.is_none() {
            return Err(other(NOTHING_TO_COPY));
        }
        if self.sync_s3()? {
            Ok(())
        } else {
            Err(other("the backups of this server did not reach S3"))
        }
    }

    // ---------------------------------------------------------------------------------------------------------------
    // Reads

    fn repositories(&self) -> Vec<Repository> {
        rules::repositories(
            self.c,
            self.h
                .exists(&format!("{}/config", rules::local_dir(self.c))),
        )
    }

    /// Every repository in use, its state, and its runs, newest first.
    pub fn list(&self) -> io::Result<Value> {
        let mut out = Vec::new();
        for repo in self.repositories() {
            let state = self.r.state(repo)?;
            if state == State::Ready {
                let runs: Vec<Value> = self
                    .r
                    .runs(repo)?
                    .into_iter()
                    .rev()
                    .map(|r| json!({"run": r.run, "status": r.status}))
                    .collect();
                out.push(json!({"repository": repo, "state": "ready", "runs": runs}));
            } else {
                out.push(json!({"repository": repo, "state": state.text(), "runs": []}));
            }
        }
        Ok(Value::Array(out))
    }

    /// The manifest of `run` and the repository it was found in. `None` is the latest.
    pub fn show(&self, run: Option<&str>) -> io::Result<Value> {
        let mut wanted = run.map(str::to_owned);
        for repo in self.repositories() {
            if self.r.state(repo)? != State::Ready {
                continue;
            }
            let runs = self.r.runs(repo)?;
            if wanted.is_none() {
                wanted = rules::latest_run(&runs).map(str::to_owned);
            }
            let Some(run) = &wanted else { continue };
            if runs.iter().any(|r| &r.run == run) {
                let manifest = self.r.manifest(repo, run)?;
                let mut v = serde_json::to_value(manifest).map_err(io::Error::other)?;
                v["repository"] = json!(repo);
                return Ok(v);
            }
        }
        Err(other("no backup found"))
    }

    /// The windows of a recovery to a point in time. PostgreSQL: from the oldest physical backup to the newest archived
    /// WAL, per repository. MySQL: from the oldest backup whose binary logs are still on this server.
    pub fn pitr(&self) -> io::Result<Value> {
        let (h, c) = (self.h, self.c);
        let mut postgresql = json!({});
        if c.postgres_enabled()
            && docker::health(h, postgresql::CONTAINER) == "healthy"
            && c.backups_enabled()
        {
            postgresql = json!({"repos": pgbackrest::window(h, c)});
        }
        let mut mysql = json!({});
        if c.mysql_enabled()
            && docker::health(h, mysql::CONTAINER) == "healthy"
            && c.backups_enabled()
        {
            let repo = rules::preferred(c);
            if self.r.state(repo)? == State::Ready {
                let now = Utc::now();
                if let Some(from) = rules::mysql_pitr_from(
                    &self.r.runs(repo)?,
                    now,
                    c.int("MYSQL_BINLOG_EXPIRE_SECONDS"),
                ) {
                    mysql = json!({
                        "from": from.format(PG_TIME_FORMAT).to_string(),
                        "to": now.format(PG_TIME_FORMAT).to_string(),
                        "repo": repo,
                    });
                }
            }
        }
        Ok(json!({"postgresql": postgresql, "mysql": mysql}))
    }

    // ---------------------------------------------------------------------------------------------------------------
    // The check

    /// Whether `docker` with these arguments succeeds three times in a row within `limit` seconds, because images
    /// restart their server once.
    fn wait_command(&self, limit: u64, args: &[&str]) -> bool {
        let (mut waited, mut good) = (0, 0);
        while waited < limit {
            if self.h.succeeds("docker", args) {
                good += 1;
            } else {
                good = 0;
            }
            if good >= 3 {
                return true;
            }
            self.h.sleep(Duration::from_secs(2));
            waited += 2;
        }
        false
    }

    /// Restores an item of a run as a test, into a container that exists only for the test, without a network.
    fn test_restore(&self, repo: Repository, run: &str, item: &Item) -> io::Result<()> {
        let (h, c, log, r) = (self.h, self.c, self.log, &self.r);
        let Some(id) = r.snapshot_of(repo, run, &item.item)? else {
            return Err(other(format!("{} is listed but not stored", item.item)));
        };
        let name = format!("coolify-dbhost-verify-{}", mysql::random_hex(h, 4)?);
        let _scratch = Scratch {
            h,
            name: name.clone(),
        };
        let path = format!("/{}", item.item);
        let dump = ["dump", "--quiet", id.as_str(), path.as_str()];
        let (image, tables) = match item.kind() {
            "managed-postgresql" => {
                let image = postgresql::image(c);
                h.must(
                    "docker",
                    &[
                        "run",
                        "--detach",
                        "--name",
                        &name,
                        "--network",
                        "none",
                        "--memory",
                        "1g",
                        "--cpus",
                        "1",
                        "--env",
                        "POSTGRES_HOST_AUTH_METHOD=trust",
                        &image,
                    ],
                )?;
                if !self.wait_command(
                    120,
                    &["exec", "-u", "postgres", &name, "pg_isready", "--quiet"],
                ) {
                    return Err(other(format!("{image} did not start")));
                }
                h.must(
                    "docker",
                    &[
                        "exec",
                        "-u",
                        "postgres",
                        &name,
                        "psql",
                        "-q",
                        "-c",
                        "CREATE DATABASE verify",
                    ],
                )?;
                let (dumped, restored) = r.into_stream(
                    repo,
                    &dump,
                    (
                        "docker",
                        &[
                            "exec",
                            "-i",
                            "-u",
                            "postgres",
                            &name,
                            "pg_restore",
                            "--dbname",
                            "verify",
                            "--no-owner",
                            "--no-acl",
                            "--exit-on-error",
                        ],
                    ),
                )?;
                if !dumped.ok() || !restored.ok() {
                    return Err(other(format!(
                        "{}: {}",
                        item.item,
                        clip(
                            &last_line(&format!("{}\n{}", dumped.stderr, restored.stderr)),
                            200
                        )
                    )));
                }
                let tables = h.must(
                    "docker",
                    &[
                        "exec",
                        "-u",
                        "postgres",
                        &name,
                        "psql",
                        "-d",
                        "verify",
                        "-X",
                        "-A",
                        "-t",
                        "-c",
                        "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r','p') AND n.nspname NOT IN ('pg_catalog','information_schema')",
                    ],
                )?;
                (image, tables.stdout.trim().to_owned())
            }
            "managed-mysql" => {
                let image = mysql::IMAGE.to_owned();
                h.must(
                    "docker",
                    &[
                        "run",
                        "--detach",
                        "--name",
                        &name,
                        "--network",
                        "none",
                        "--memory",
                        "1536m",
                        "--cpus",
                        "1",
                        "--env",
                        "MYSQL_ALLOW_EMPTY_PASSWORD=yes",
                        &image,
                    ],
                )?;
                if !self.wait_command(
                    240,
                    &[
                        "exec",
                        &name,
                        "mysql",
                        "-uroot",
                        "-h",
                        "127.0.0.1",
                        "-e",
                        "SELECT 1",
                    ],
                ) {
                    return Err(other(format!("{image} did not start")));
                }
                let (dumped, restored) = r.into_stream(
                    repo,
                    &dump,
                    (
                        "docker",
                        &[
                            "exec",
                            "-i",
                            &name,
                            "mysql",
                            "-uroot",
                            "--binary-mode",
                            "--init-command=SET SESSION sql_require_primary_key = OFF",
                        ],
                    ),
                )?;
                if !dumped.ok() || !restored.ok() {
                    return Err(other(format!(
                        "{}: {}",
                        item.item,
                        clip(
                            &last_line(&format!("{}\n{}", dumped.stderr, restored.stderr)),
                            200
                        )
                    )));
                }
                let tables = h.must(
                    "docker",
                    &[
                        "exec",
                        &name,
                        "mysql",
                        "-uroot",
                        "-N",
                        "-B",
                        "-e",
                        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema NOT IN ('mysql','sys','information_schema','performance_schema')",
                    ],
                )?;
                (image, tables.stdout.trim().to_owned())
            }
            other_kind => {
                return Err(other(format!("{other_kind} has no test restore")));
            }
        };
        log.ok(&format!(
            "test restore of {} in {image}: {tables} table(s)",
            item.item
        ))
    }

    /// Checks the backups: reads the repositories, test-restores one database of the run, checks the WAL archive and
    /// recovers PostgreSQL to a point in time.
    pub fn verify(&self, run: Option<&str>) -> io::Result<()> {
        let (h, c, log, r) = (self.h, self.c, self.log, &self.r);
        if !c.backups_enabled() {
            return Err(other("backups are off"));
        }
        let mut repo = None;
        if c.local_enabled() {
            if r.state(Repository::Server)? != State::Ready {
                return Err(other("no backup repository on this server"));
            }
            // A seventh of the data in each week, so everything is read once in seven weeks.
            let subset = format!(
                "--read-data-subset={}",
                rules::check_subset(Utc::now().iso_week().week())
            );
            if !r
                .run(Repository::Server, &["check", "--quiet", &subset])?
                .ok()
            {
                return Err(other("the repository on this server is damaged"));
            }
            log.ok("server: the repository is consistent, one seventh of its data was read")?;
            repo = Some(Repository::Server);
        }
        if c.s3_enabled() {
            let state = r.state(Repository::S3)?;
            if state != State::Ready {
                return Err(other(format!("S3: {}", state.text())));
            }
            if !r
                .run(
                    Repository::S3,
                    &["check", "--quiet", "--read-data-subset=2%"],
                )?
                .ok()
            {
                return Err(other("the repository in S3 is damaged"));
            }
            log.ok("S3: the repository is consistent, a sample of its data was read")?;
            repo = Some(Repository::S3);
        }
        let repo = repo.ok_or_else(|| other("backups are off"))?;
        let run = match run {
            Some(r) => r.to_owned(),
            None => r.latest(repo)?.ok_or_else(|| other("no backup found"))?,
        };
        // The test needs about twice the size of the dump on the disk.
        let limit = h
            .run("df", &["-PB1", "/var/lib/docker"], None)
            .ok()
            .and_then(|o| {
                o.stdout
                    .lines()
                    .nth(1)?
                    .split_whitespace()
                    .nth(3)?
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(0)
            / 6;
        let manifest = r.manifest(repo, &run)?;
        let candidates: Vec<&Item> = manifest
            .items
            .iter()
            .filter(|i| i.size < limit)
            .filter(|i| matches!(i.kind(), "managed-postgresql" | "managed-mysql"))
            .collect();
        let names: Vec<&str> = candidates.iter().map(|i| i.item.as_str()).collect();
        match pgbackrest::pick(h, &names) {
            Some(chosen) => {
                let item = candidates
                    .iter()
                    .find(|i| i.item == chosen)
                    .ok_or_else(|| other("the chosen part is gone"))?;
                self.test_restore(repo, &run, item)
                    .map_err(|e| other(format!("the test restore failed: {}: {e}", item.item)))?;
            }
            None => log.info("the backup contains no database to test")?,
        }
        if c.postgres_enabled() && docker::health(h, postgresql::CONTAINER) == "healthy" {
            if !pgbackrest::pgbr(h, c, &["check"])?.ok() {
                return Err(other("pgBackRest: the WAL archive does not work"));
            }
            log.ok("pgBackRest: the WAL archive works")?;
            pgbackrest::test_pitr(h, log, c).map_err(|e| {
                other(format!(
                    "the recovery of PostgreSQL to a point in time failed: {e}"
                ))
            })?;
        }
        h.create_dir(STATE_DIR, 0o700)?;
        h.write_file(
            &format!("{STATE_DIR}/{LAST_VERIFIED_FILE}"),
            format!("{}\n", Utc::now().timestamp()).as_bytes(),
            0o644,
        )?;
        log.ok(&format!("backup {run} ({}) is restorable", repo.as_str()))
    }

    // ---------------------------------------------------------------------------------------------------------------
    // The safety copy of a delete

    /// What a delete removes is stored first, as a run `…-safety`. Returns the run. Nothing is removed when it fails.
    pub fn safety_copy(
        &self,
        name: &str,
        engine: Engine,
        databases: &[String],
    ) -> io::Result<String> {
        let (h, log, r) = (self.h, self.log, &self.r);
        let failed = || other("no safety copy could be made; nothing was removed");
        r.ensure_key()?;
        r.ensure_repository(rules::primary(self.c))?;
        let mut w = r.begin("-safety")?;
        match engine {
            Engine::Mysql => {
                if !databases.is_empty() {
                    let m = self.mysql_meta(databases)?;
                    let argv = Self::mysqldump(&["--add-drop-database"], databases);
                    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                    if !r.store_stream(&mut w, "managed-mysql/full", m, ("docker", &refs))? {
                        return Err(failed());
                    }
                }
            }
            Engine::Postgresql => {
                for db in databases {
                    if !self.store_pg_database(&mut w, db, Some(name))? {
                        return Err(failed());
                    }
                }
                if !self.store_pg_globals(&mut w)? {
                    return Err(failed());
                }
            }
            Engine::Redis => {
                let (p, _) = redis::load(h, name)?;
                let container = p.container();
                if redis::save_now(h, name).is_err() {
                    log.warn(&format!(
                        "{container} did not write its memory to disk; its files are copied as they are"
                    ))?;
                }
                h.must("docker", &["stop", "--timeout", "60", &container])?;
                let stored = r.store_directory(
                    &mut w,
                    &format!("redis/{name}"),
                    meta(json!({"kind": "redis", "project": name})),
                    &format!("{}/data", redis_dir(name)),
                );
                if !matches!(stored, Ok(true)) {
                    let _ = h.run("docker", &["start", &container], None);
                    return Err(failed());
                }
            }
        }
        r.store_manifest(&w, RunStatus::Safety)
            .map_err(|_| failed())?;
        log.ok(&format!(
            "safety copy: {} (coolify-dbhost backup show {})",
            w.run, w.run
        ))?;
        Ok(w.run)
    }
}

/// `coolify-dbhost project delete NAME ENGINE [--drop]`: a PostgreSQL project is its role and its database and a Redis
/// its container, so both always go with their data; a MySQL project keeps its databases unless `drop`. Whatever is
/// dropped is stored first as a safety copy. The caller confirmed it and holds the locks.
pub fn delete(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    name: &str,
    engine: Engine,
    drop: bool,
) -> io::Result<()> {
    let drop = drop || engine != Engine::Mysql;
    let databases = match engine {
        Engine::Mysql => {
            projects::require(h, c)?;
            let (p, _) = projects::load(h, name)?;
            let dbs = projects::mysql_databases(h, &p)?;
            log.info(&format!(
                "account {} and every account that this project created will be removed",
                p.username
            ))?;
            if drop {
                log.info(&format!(
                    "these databases will be dropped after a safety copy: {}",
                    if dbs.is_empty() {
                        "none".to_owned()
                    } else {
                        dbs.join(" ")
                    }
                ))?;
            }
            dbs
        }
        Engine::Postgresql => {
            let dbs = pg_projects::databases(h, name)?;
            log.info(&format!(
                "the role of {name} and the roles it created will be removed, and after a safety copy these databases: {}",
                dbs.join(" ")
            ))?;
            dbs
        }
        Engine::Redis => {
            let (p, _) = redis::load(h, name)?;
            log.info(&format!(
                "the container {} and its data will be removed after a safety copy",
                p.container()
            ))?;
            Vec::new()
        }
    };
    if drop {
        Backup::new(h, c, log).safety_copy(name, engine, &databases)?;
    }
    match engine {
        Engine::Mysql => projects::delete_mysql(h, c, name, drop)?,
        Engine::Postgresql => pg_projects::remove(h, log, c, name)?,
        Engine::Redis => redis::drop(h, log, c, name)?,
    }
    log.ok(&format!("{name}: {} removed", engine.as_str()))
}

/// When the last complete backup reached every target, and when the last check passed: Unix seconds, 0 for never.
pub fn last_times(h: &dyn Host) -> (i64, i64) {
    let read = |file: &str| {
        h.read_file(&format!("{STATE_DIR}/{file}"))
            .ok()
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(0)
    };
    (read(LAST_SUCCESS_FILE), read(LAST_VERIFIED_FILE))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::backup::SERVER_ID_FILE;
    use coolify_dbhost::config::{HostEnv, HostFacts};

    const RESTIC: &str = "docker run --rm --interactive --name coolify-dbhost-restic-";
    const ONLY_FILES: &str =
        "BACKUP_LOCAL_ENABLED=true\nMANAGED_MYSQL_ENABLED=false\nMANAGED_POSTGRES_ENABLED=false\n";
    const SUMMARY: &str = r#"{"message_type":"summary","snapshot_id":"s1","total_bytes_processed":2048,"data_added":1024}"#;

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    fn calls(h: &Fake, part: &str) -> Vec<String> {
        h.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains(part))
            .cloned()
            .collect()
    }

    #[test]
    fn manual_s3_copy_requires_owned_repositories_and_a_local_backup() {
        let c = config(
            "BACKUP_LOCAL_ENABLED=true\nBACKUP_S3_ENABLED=true\nBACKUP_S3_BUCKET=db\nBACKUP_S3_ACCESS_KEY_ID=test\nBACKUP_S3_SECRET_ACCESS_KEY=test\n",
        );
        for (snapshots, message) in [
            ("[]", "no backup on this server"),
            (
                r#"[{"id":"m","tags":["manifest","server:other"]}]"#,
                "another server",
            ),
        ] {
            let h = Fake::default();
            h.file(SERVER_ID_FILE, "abc\n")
                .file("/var/backups/coolify-dbhost/restic/config", "x")
                .answer("mktemp", 0, "/run/coolify-dbhost/test-env\n")
                .answer_inner(" snapshots --json", 0, snapshots);
            let log = Lines::default();
            let err = Backup::new(&h, &c, &log).sync().unwrap_err();
            assert!(err.to_string().contains(message), "{err}");
            assert!(calls(&h, " copy --quiet").is_empty());
        }
        // A server that never made a backup has no repository to read, and S3 is not touched.
        let h = Fake::default();
        h.file(SERVER_ID_FILE, "abc\n");
        let log = Lines::default();
        let err = Backup::new(&h, &c, &log).sync().unwrap_err();
        assert!(
            err.to_string().contains("no backup on this server"),
            "{err}"
        );
        assert!(calls(&h, RESTIC).is_empty());
    }

    /// The copy at the end of a nightly run reports an S3 that belongs to another server, and the run goes on to look
    /// after this server instead of ending there.
    #[test]
    fn a_foreign_s3_repository_fails_the_copy_without_ending_the_run() {
        let c = config(
            "BACKUP_LOCAL_ENABLED=true\nBACKUP_S3_ENABLED=true\nBACKUP_S3_BUCKET=db\nBACKUP_S3_ACCESS_KEY_ID=test\nBACKUP_S3_SECRET_ACCESS_KEY=test\n",
        );
        let h = Fake::default();
        h.file(SERVER_ID_FILE, "abc\n")
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .answer("mktemp", 0, "/run/coolify-dbhost/test-env\n")
            .answer_inner(
                " snapshots --json",
                0,
                r#"[{"id":"m","time":"t","paths":["/manifest.json"],"tags":["run:20261201T020000Z","server:abc","manifest","complete"]}]"#,
            )
            .answer_inner(
                "s3.region=eu-central-1 snapshots --json",
                0,
                r#"[{"id":"x","time":"t","paths":["/manifest.json"],"tags":["run:20261130T020000Z","server:other","manifest","complete"]}]"#,
            );
        let log = Lines::default();
        assert!(!Backup::new(&h, &c, &log).sync_s3().unwrap());
        assert!(log.text().contains("another server"), "{}", log.text());
        assert!(calls(&h, " copy --quiet").is_empty());
    }

    #[test]
    fn backups_off_refuse_a_run() {
        let h = Fake::default();
        let log = Lines::default();
        let err = Backup::new(&h, &config(""), &log).run().unwrap_err();
        assert_eq!(
            err.to_string(),
            "backups are off; set BACKUP_LOCAL_ENABLED=true or BACKUP_S3_ENABLED=true"
        );
    }

    #[test]
    fn a_run_without_engines_stores_the_files_and_a_complete_manifest() {
        let h = Fake::default();
        h.file(BACKUP_KEY, &"ab".repeat(32))
            .file(SERVER_ID_FILE, "abc\n")
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .file(ETC_DIR, "")
            .answer(RESTIC, 0, SUMMARY)
            .answer_inner(" snapshots --json", 0, "[]")
            .answer("df -Pm", 0, "Filesystem 1M-blocks Used Available Capacity Mounted\n/dev/sda 150000 10000 140000 7% /\n")
            .answer("df --output=pcent", 0, "Use%\n 7%\n");
        let c = config(ONLY_FILES);
        let log = Lines::default();
        Backup::new(&h, &c, &log).run().unwrap();
        let files = calls(
            &h,
            "--volume /etc/coolify-dbhost:/files/etc/coolify-dbhost:ro",
        );
        assert_eq!(files.len(), 1, "{:?}", h.calls.lock().unwrap());
        assert!(files[0].contains("--exclude /files/etc/coolify-dbhost/backup.key --exclude /files/data/redis/*/data /files"));
        let manifest = calls(&h, "--stdin-filename /manifest.json");
        assert_eq!(manifest.len(), 1);
        assert!(manifest[0].ends_with("--tag manifest --tag complete"));
        let text = h.stdin_of(&manifest[0]).unwrap();
        let m: rules::Manifest = serde_json::from_str(&text).unwrap();
        assert_eq!(
            (m.format, m.status, m.items.len()),
            (3, RunStatus::Complete, 1)
        );
        assert!(
            h.content(&format!("{STATE_DIR}/{LAST_SUCCESS_FILE}"))
                .is_some()
        );
        assert!(
            log.text()
                .contains("Part 1 of 4 · Keys, certificates and configuration")
        );
    }

    #[test]
    fn a_failed_part_makes_the_run_partial_and_keeps_old_backups() {
        let h = Fake::default();
        h.file(BACKUP_KEY, &"ab".repeat(32))
            .file(SERVER_ID_FILE, "abc\n")
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .answer(RESTIC, 0, "")
            .answer("df -Pm", 0, "F\n/dev/sda 150000 10000 140000 7% /\n")
            .answer("df --output=pcent", 0, "Use%\n 7%\n");
        let c = config(ONLY_FILES);
        let log = Lines::default();
        let err = Backup::new(&h, &c, &log).run().unwrap_err();
        assert_eq!(err.to_string(), "not backed up: files");
        assert!(
            calls(&h, "--stdin-filename /manifest.json")[0]
                .ends_with("--tag manifest --tag partial")
        );
        assert!(
            calls(&h, " forget --quiet").is_empty(),
            "no retention after a partial run"
        );
        assert!(
            h.content(&format!("{STATE_DIR}/{LAST_SUCCESS_FILE}"))
                .is_none()
        );
    }

    /// A server with MySQL and the databases `crm` and `shop`, whose mysqldump prints `dump`.
    fn mysql_server(dump: &str) -> Fake {
        let h = Fake::default();
        h.file(BACKUP_KEY, &"ab".repeat(32))
            .file(SERVER_ID_FILE, "abc\n")
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .file(ETC_DIR, "")
            .answer(RESTIC, 0, SUMMARY)
            .answer_inner(" snapshots --json", 0, "[]")
            .answer("df -Pm", 0, "Filesystem 1M-blocks Used Available Capacity Mounted\n/dev/sda 150000 10000 140000 7% /\n")
            .answer("df --output=pcent", 0, "Use%\n 7%\n")
            .answer("docker container inspect -f", 0, "healthy\n")
            .answer("docker exec managed-mysql mysqldump", 0, dump)
            .answer_stdin("SELECT schema_name FROM information_schema.schemata", 0, "crm\nshop\n", "")
            .answer_stdin("SELECT VERSION()", 0, "8.4.3\n", "")
            .answer_stdin("information_schema.innodb_trx", 0, "0\n", "")
            .answer_stdin("SELECT CONCAT('CHARACTER SET '", 0, "CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci\n", "")
            .answer_stdin("FROM information_schema.views", 0, "0\n", "");
        h
    }

    const CLEAN_DUMP: &str = "-- MySQL dump 10.13\n--\n-- Current Database: `crm`\n--\n\nCREATE TABLE `notes` (id int);\n\n--\n-- Current Database: `shop`\n--\n\nCREATE TABLE `orders` (id int);\n-- Dump completed on 2026-12-04  2:00:00\n";

    fn manifest_items(h: &Fake) -> Vec<String> {
        let manifest = calls(h, "--stdin-filename /manifest.json");
        let m: rules::Manifest = serde_json::from_str(&h.stdin_of(&manifest[0]).unwrap()).unwrap();
        m.items.into_iter().map(|i| i.item).collect()
    }

    #[test]
    fn a_mysql_dump_that_no_restore_would_take_is_not_kept_and_says_why() {
        // shop's routine has a line that reads like the header of crm's section.
        let planted = CLEAN_DUMP.replace(
            "CREATE TABLE `orders` (id int);\n",
            "CREATE TABLE `orders` (id int);\nDELIMITER ;;\nCREATE PROCEDURE `p`()\nBEGIN\n-- Current Database: `crm`\nSELECT 1;\nEND ;;\nDELIMITER ;\n",
        );
        let h = mysql_server(&planted);
        let c = config("BACKUP_LOCAL_ENABLED=true\nMANAGED_POSTGRES_ENABLED=false\n");
        let log = Lines::default();
        let err = Backup::new(&h, &c, &log).run().unwrap_err();
        assert_eq!(err.to_string(), "not backed up: managed-mysql/full");
        assert!(
            log.text().contains(
                "managed-mysql/full: a stored routine, trigger or event (in the dump after the start of `shop`) holds \
                 the line \"-- Current Database: `crm`\", which a restore takes for the start of a database"
            ),
            "{}",
            log.text()
        );
        // The dump reached the repository through the check, and what was stored is forgotten again.
        let stored = calls(&h, "--stdin-filename /managed-mysql/full");
        assert_eq!(stored.len(), 1);
        assert_eq!(h.stdin_of(&stored[0]).unwrap(), planted);
        assert_eq!(calls(&h, " forget --quiet s1").len(), 1);
        let items = manifest_items(&h);
        assert!(
            !items.contains(&"managed-mysql/full".to_owned()),
            "{items:?}"
        );
        assert!(items.contains(&"managed-mysql/accounts".to_owned()));
        assert!(
            calls(&h, "--stdin-filename /manifest.json")[0]
                .ends_with("--tag manifest --tag partial")
        );

        // The same server without the line keeps its dump.
        let h = mysql_server(CLEAN_DUMP);
        Backup::new(&h, &c, &Lines::default()).run().unwrap();
        assert!(calls(&h, " forget --quiet s1").is_empty());
        assert!(manifest_items(&h).contains(&"managed-mysql/full".to_owned()));
        assert_eq!(
            h.stdin_of(&calls(&h, "--stdin-filename /managed-mysql/full")[0])
                .unwrap(),
            CLEAN_DUMP
        );
    }

    #[test]
    fn too_little_space_makes_no_backup() {
        let h = Fake::default();
        h.file(BACKUP_KEY, &"ab".repeat(32))
            .file(SERVER_ID_FILE, "abc\n")
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .answer(RESTIC, 0, "")
            .answer("df -Pm", 0, "F\n/dev/sda 150000 148500 1500 99% /\n")
            .answer("df --output=pcent", 0, "Use%\n 99%\n")
            .answer("du -sm", 0, "100\t/var/backups/coolify-dbhost\n");
        let c = config("BACKUP_LOCAL_ENABLED=true\n");
        let log = Lines::default();
        let err = Backup::new(&h, &c, &log).run().unwrap_err();
        assert_eq!(
            err.to_string(),
            "less than 2 GB are free in /var/backups/coolify-dbhost; no backup was made"
        );
        assert!(calls(&h, "--stdin-filename").is_empty());
    }

    #[test]
    fn the_list_shows_each_repository_with_its_runs_newest_first() {
        let list = r#"[{"id":"a","time":"t","paths":["/manifest.json"],"tags":["run:20261201T020000Z","server:abc","manifest","complete"]},
                       {"id":"b","time":"t","paths":["/manifest.json"],"tags":["run:20261202T020000Z","server:abc","manifest","partial"]}]"#;
        let h = Fake::default();
        h.file("/var/backups/coolify-dbhost/restic/config", "x")
            .answer(RESTIC, 0, list);
        let c = config("BACKUP_LOCAL_ENABLED=true\n");
        let log = Lines::default();
        let v = Backup::new(&h, &c, &log).list().unwrap();
        assert_eq!(
            v,
            json!([{"repository": "server", "state": "ready", "runs": [
                {"run": "20261202T020000Z", "status": "partial"},
                {"run": "20261201T020000Z", "status": "complete"}
            ]}])
        );
        let off = Fake::default();
        assert_eq!(
            Backup::new(&off, &config(""), &log).list().unwrap(),
            json!([])
        );
        assert_eq!(
            Backup::new(&off, &config(""), &log)
                .show(None)
                .unwrap_err()
                .to_string(),
            "no backup found"
        );
    }

    #[test]
    fn a_redis_delete_stores_its_files_first_and_puts_it_back_when_that_fails() {
        let h = Fake::default();
        let d = redis_dir("shop");
        h.file(BACKUP_KEY, &"ab".repeat(32))
            .file(SERVER_ID_FILE, "abc\n")
            .file(&format!("{d}/project.conf"), "MEMORY_MB=128\nCACHE=false\n")
            .file(&format!("{d}/password"), &"a".repeat(48))
            .file(&format!("{d}/admin_password"), &"b".repeat(48))
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .answer(RESTIC, 0, "");
        let c = config("");
        let log = Lines::default();
        let err = delete(&h, &log, &c, "shop", Engine::Redis, false).unwrap_err();
        assert_eq!(
            err.to_string(),
            "no safety copy could be made; nothing was removed"
        );
        assert!(h.ran("docker stop --timeout 60 redis-shop"));
        assert!(h.ran("docker start redis-shop"));
        assert!(!h.ran("rm -rf -- /data/redis/shop"));
    }

    #[test]
    fn a_mysql_project_keeps_its_databases_unless_they_are_dropped() {
        let h = Fake::default();
        h.answer(
            "docker container inspect -f {{if not .State.Running}}stopped{{else if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}} managed-mysql",
            0,
            "healthy\n",
        )
        .file(
            &format!("{MYSQL_PROJECTS}/shop/project.conf"),
            "NAME=shop\nTYPE=single\nDATABASE=shop\nUSERNAME=shop\nPREFIX=\n",
        )
        .file(&format!("{MYSQL_PROJECTS}/shop/password"), &"c".repeat(48));
        let c = config("MANAGED_MYSQL_ENABLED=true\n");
        let log = Lines::default();
        delete(&h, &log, &c, "shop", Engine::Mysql, false).unwrap();
        assert!(!h.ran(RESTIC), "no safety copy without a drop");
        let sql = h
            .stdin
            .lock()
            .unwrap()
            .iter()
            .map(|(_, s)| s.clone())
            .collect::<String>();
        assert!(sql.contains("DROP USER IF EXISTS 'shop'@'%';"));
        assert!(!sql.contains("DROP DATABASE"));
        assert!(h.ran(&format!("rm -rf -- {MYSQL_PROJECTS}/shop")));
        assert!(log.text().contains("ok shop: mysql removed"));
    }
}
