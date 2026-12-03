//! `coolify-dbhost restore`: database-deployer's `bin/db-restore.sh`, and the export and import of `bin/db-project.sh`.
//!
//! Before anything is replaced, its present state is stored as a run `…-safety`, and a restore that fails puts it back;
//! a whole PostgreSQL server is moved aside instead. A backup of the host loads into MySQL as `deployer_restore`, which
//! holds rights on the target database only while the load runs. An imported file loads as the project's own account,
//! so a damaged or hostile dump reaches nothing the project could not reach itself. PostgreSQL loads into a new database
//! as the role of the project and takes the name only when everything succeeded. Redis is restored beside
//! its data and swapped in. The rules (what a restore may ask for, the filters, the roles) are in
//! `coolify_dbhost::restore`. Callers check the confirmation and take the data lock.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io;

use chrono::Utc;
use coolify_dbhost::backup::{
    self as rules, Item, MANIFEST_FORMAT, MYSQL_DUMP_OPTIONS, Manifest, Repository, RunStatus,
    is_plain_run, run_time,
};
use coolify_dbhost::config::Config;
use coolify_dbhost::paths::{CA_HOST_PATH, NETWORK};
use coolify_dbhost::postgres::PG_PORT;
use coolify_dbhost::projects::{Engine, grant_escape, sql_ident, sql_quote};
use coolify_dbhost::redis::{RedisProject, dir as redis_dir};
use coolify_dbhost::restore::{
    BinlogPosition, EXPORTS_DIR, FileFormat, GlobalsPlan, ImportFilter, Part, SectionFilter,
    Sections, Spec, Undo, Until, UseCount, binlogs_from, export_file, file_format,
    valid_mysql_database, valid_mysql_options, valid_pg_database, valid_pg_options,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::backup::Backup;
use crate::docker::{self, EnvFile};
use crate::host::{Host, Output};
use crate::log::Sink;
use crate::restic::{Command, Restic, State, Writing, clip, last_line};
use crate::{mysql, pg_projects, pgbackrest, postgresql, projects, redis};

pub const COMPONENT: &str = "restore";

/// What `deployer_restore` loads the host's own backups and binary logs with: binary mode also turns off the client's
/// shell escapes inside a dump. An imported file never loads with it.
const IMPORT: [&str; 9] = [
    "exec",
    "-i",
    mysql::CONTAINER,
    "mysql",
    "--defaults-extra-file=/run/mysql-clients/restore.cnf",
    "--default-character-set=utf8mb4",
    "--binary-mode",
    "--max-allowed-packet=1G",
    "--init-command=SET SESSION sql_require_primary_key = OFF",
];

/// A whole MySQL server, or an undo, loads as root.
const ROOT_IMPORT: [&str; 7] = [
    "exec",
    "-i",
    mysql::CONTAINER,
    "mysql",
    "--defaults-extra-file=/run/mysql-clients/root.cnf",
    "--binary-mode",
    "--max-allowed-packet=1G",
];

/// Runs in a container of the PostgreSQL image as the project's role: the dump is spooled, its comments on extensions,
/// which only an extension's owner may set, are left out, and it loads with the role's own password over verified TLS.
/// `$1` is the connection string, built from checked names.
pub const RESTORE_AS_SCRIPT: &str = r#"set -euo pipefail
cat >/work/dump
pg_restore --list /work/dump | grep -v " COMMENT - EXTENSION " >/work/list
exec pg_restore --exit-on-error --no-owner --use-list=/work/list --dbname="$1" /work/dump"#;

fn other(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// A double-quoted identifier of PostgreSQL.
fn pg_ident(v: &str) -> String {
    format!("\"{}\"", v.replace('"', "\"\""))
}

/// The reason two piped commands failed, for the log.
fn failure(made: &Output, taken: &Output) -> Option<String> {
    if made.ok() && taken.ok() {
        return None;
    }
    let text = format!("{}\n{}", made.stderr, taken.stderr);
    let reason = clip(&last_line(&text), 300);
    Some(if reason.is_empty() {
        "the command failed".to_owned()
    } else {
        reason
    })
}

/// What a restore leaves for the person who started it: the safety copies it took, which "Restore Safety Copy" brings
/// back, the data directory a whole PostgreSQL server was moved to, and the parts of "everything" that failed.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub undo: Vec<Undo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aside: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<String>,
}

/// The backup a restore reads: the repository, the run and its manifest.
struct Selected {
    repo: Repository,
    run: String,
    manifest: Manifest,
}

impl Selected {
    fn item(&self, name: &str) -> Option<&Item> {
        self.manifest.items.iter().find(|i| i.item == name)
    }

    fn require(&self, name: &str) -> io::Result<&Item> {
        self.item(name).ok_or_else(|| {
            other(format!(
                "'{name}' is not part of the backup {}; see its parts on the Backups page",
                self.run
            ))
        })
    }
}

/// Takes the rights of `deployer_restore` back, however the load ends.
struct Grant<'a> {
    h: &'a dyn Host,
    on: String,
}

impl Drop for Grant<'_> {
    fn drop(&mut self) {
        let _ = mysql::root(
            self.h,
            &format!(
                "REVOKE ALL PRIVILEGES ON {}.* FROM 'deployer_restore'@'127.0.0.1'",
                self.on
            ),
        );
    }
}

/// Starts a stopped container again, however the restore ends.
struct Started<'a> {
    h: &'a dyn Host,
    container: String,
    done: bool,
}

impl Drop for Started<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.h.run("docker", &["start", &self.container], None);
        }
    }
}

/// Removes a loading container and its spool directory.
struct Spool<'a> {
    h: &'a dyn Host,
    name: String,
    dir: String,
}

impl Drop for Spool<'_> {
    fn drop(&mut self) {
        let _ = self.h.run("docker", &["rm", "-f", &self.name], None);
        if self
            .dir
            .starts_with(&format!("{}/scratch/", postgresql::HOME))
        {
            let _ = self.h.run("rm", &["-rf", "--", &self.dir], None);
        }
    }
}

/// Removes an uploaded file, however the import ends: it holds every row of a database.
struct Upload<'a> {
    h: &'a dyn Host,
    path: String,
}

impl Drop for Upload<'_> {
    fn drop(&mut self) {
        let _ = self.h.remove_file(&self.path);
    }
}

/// Where a PostgreSQL load reads its dump from.
enum Source<'s> {
    Item(&'s Selected, String),
    Pitr {
        database: &'s str,
        until: &'s str,
        from: Option<Repository>,
    },
    File {
        path: &'s str,
        gzip: bool,
    },
}

/// `dump_database ENGINE DATABASE`, as arguments of `docker`: a dump that loads into any database. MySQL without CREATE
/// DATABASE and USE (compress it); PostgreSQL in the custom format, without owners and grants, which the target's
/// project brings.
pub fn dump_argv(engine: Engine, db: &str) -> io::Result<Vec<String>> {
    let valid = match engine {
        Engine::Mysql => valid_mysql_database(db),
        Engine::Postgresql => valid_pg_database(db),
        Engine::Redis => false,
    };
    if !valid {
        return Err(other(format!(
            "{db} is not a database that can be exported"
        )));
    }
    let v: Vec<&str> = match engine {
        Engine::Mysql => {
            let mut v = vec![
                "exec",
                mysql::CONTAINER,
                "mysqldump",
                "--defaults-extra-file=/run/mysql-clients/backup.cnf",
            ];
            v.extend_from_slice(MYSQL_DUMP_OPTIONS);
            v.push(db);
            v
        }
        _ => vec![
            "exec",
            "-u",
            "postgres",
            postgresql::CONTAINER,
            "pg_dump",
            "--format=custom",
            "--no-owner",
            "--no-acl",
            "-d",
            db,
        ],
    };
    Ok(v.into_iter().map(str::to_owned).collect())
}

/// A file read as it is, or unpacked.
fn reader(path: &str, gzip: bool) -> (&'static str, Vec<&str>) {
    if gzip {
        ("gzip", vec!["-dc", "--", path])
    } else {
        ("cat", vec!["--", path])
    }
}

pub struct Restore<'a> {
    h: &'a dyn Host,
    c: &'a Config,
    log: &'a dyn Sink,
    r: Restic<'a>,
    b: Backup<'a>,
    outcome: RefCell<Outcome>,
}

impl std::fmt::Debug for Restore<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Restore").finish_non_exhaustive()
    }
}

impl<'a> Restore<'a> {
    pub fn new(h: &'a dyn Host, c: &'a Config, log: &'a dyn Sink) -> Self {
        Self {
            h,
            c,
            log,
            r: Restic::new(h, c, log),
            b: Backup::new(h, c, log),
            outcome: RefCell::new(Outcome::default()),
        }
    }

    /// The safety copies and the rest, also after a failure.
    pub fn outcome(&self) -> Outcome {
        self.outcome.borrow().clone()
    }

    /// Restores what `spec` asks for. The caller checked the spec and the confirmation.
    pub fn run(&self, spec: &Spec) -> io::Result<()> {
        if !matches!(spec.part, Part::PostgresqlServer) && !self.h.exists(rules::BACKUP_KEY) {
            return Err(other(format!(
                "the backup key is missing: {}",
                rules::BACKUP_KEY
            )));
        }
        match &spec.part {
            Part::MysqlServer => self.mysql_server(spec),
            Part::MysqlDatabase(db) => self.mysql_database(spec, db),
            Part::PostgresqlServer => self.pg_server(spec),
            Part::PostgresqlDatabase(db) => self.pg_database(spec, db),
            Part::Redis(name) => self.redis(spec, name),
            Part::Everything => self.everything(spec),
        }
    }

    // ---------------------------------------------------------------------------------------------------------------
    // The backup

    /// `select_run`: S3 first when backups go there, then this server. A run named in `run` must be in the repository
    /// searched; a point in time without one starts from the newest complete backup before it.
    fn select(
        &self,
        from: Option<Repository>,
        run: Option<&str>,
        until: Option<i64>,
    ) -> io::Result<Selected> {
        let order = if self.c.s3_enabled() {
            [Repository::S3, Repository::Server]
        } else {
            [Repository::Server, Repository::S3]
        };
        for repo in order {
            if from.is_some_and(|f| f != repo)
                || (repo == Repository::S3 && !self.c.s3_configured())
            {
                continue;
            }
            let state = self.r.state(repo)?;
            if state != State::Ready {
                if state != State::Missing {
                    self.log
                        .warn(&format!("{}: {}", repo.as_str(), state.text()))?;
                }
                continue;
            }
            let runs = self.r.runs(repo)?;
            let Some(found) = coolify_dbhost::restore::select_run(&runs, run, until) else {
                continue;
            };
            let manifest = self.r.manifest(repo, &found)?;
            if manifest.format != MANIFEST_FORMAT {
                return Err(other(format!(
                    "the manifest of {found} has an unsupported format"
                )));
            }
            self.log.info(&format!(
                "backup {found} ({}, {}): {} items",
                manifest.status.as_str(),
                repo.as_str(),
                manifest.items.len()
            ))?;
            return Ok(Selected {
                repo,
                run: found,
                manifest,
            });
        }
        Err(other(format!(
            "no backup found{}{}",
            run.map(|r| format!(" named {r}")).unwrap_or_default(),
            until
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                .map(|t| format!(" before {} UTC", t.format(rules::PG_TIME_FORMAT)))
                .unwrap_or_default()
        )))
    }

    /// The snapshot of a part, and its path inside.
    fn snapshot(&self, sel: &Selected, item: &str) -> io::Result<(String, String)> {
        let id = self
            .r
            .snapshot_of(sel.repo, &sel.run, item)?
            .ok_or_else(|| {
                other(format!(
                    "{item} is not in the repository ({})",
                    sel.repo.as_str()
                ))
            })?;
        Ok((id, format!("/{item}")))
    }

    // ---------------------------------------------------------------------------------------------------------------
    // Safety copies

    fn begin_safety(&self) -> io::Result<Writing> {
        self.r.ensure_key()?;
        self.r.ensure_repository(rules::primary(self.c))?;
        self.r.begin("-safety")
    }

    fn end_safety(&self, w: &Writing, undo_item: &str) -> io::Result<()> {
        self.r
            .store_manifest(w, RunStatus::Safety)
            .map_err(|_| other("the safety copy could not be completed; nothing was changed"))?;
        let from = rules::primary(self.c);
        self.log.ok(&format!(
            "present state stored; undo with: coolify-dbhost restore {undo_item} --run {} --from {}",
            w.run,
            from.as_str()
        ))?;
        self.outcome.borrow_mut().undo.push(Undo {
            item: undo_item.to_owned(),
            run: w.run.clone(),
            from,
        });
        Ok(())
    }

    fn safety_stream(
        &self,
        item: &str,
        meta: Map<String, Value>,
        producer: Command<'_>,
        undo_item: &str,
    ) -> io::Result<()> {
        let mut w = self.begin_safety()?;
        if !self.r.store_stream(&mut w, item, meta, producer)? {
            return Err(other("no safety copy could be made; nothing was changed"));
        }
        self.end_safety(&w, undo_item)
    }

    /// The newest safety copy of this restore.
    fn last_safety(&self) -> Option<Undo> {
        self.outcome.borrow().undo.last().cloned()
    }

    // ---------------------------------------------------------------------------------------------------------------
    // MySQL

    fn require_mysql(&self) -> io::Result<()> {
        if docker::health(self.h, mysql::CONTAINER) == "healthy" {
            Ok(())
        } else {
            Err(other(format!("{} is not healthy", mysql::CONTAINER)))
        }
    }

    fn mysql_exists(&self, db: &str) -> io::Result<bool> {
        Ok(!mysql::root(
            self.h,
            &format!(
                "SELECT 1 FROM information_schema.schemata WHERE schema_name = {}",
                sql_quote(db)
            ),
        )?
        .trim()
        .is_empty())
    }

    fn mysql_tables(&self, db: &str) -> String {
        mysql::root(
            self.h,
            &format!(
                "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = {}",
                sql_quote(db)
            ),
        )
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
    }

    /// `grant_restore DATABASE`: the rights on this database only, and only until the returned guard goes.
    fn grant_restore(&self, db: &str) -> io::Result<Grant<'a>> {
        // Leftovers of an interrupted run.
        let stale = mysql::root_raw(
            self.h,
            "SELECT Db FROM mysql.db WHERE User = 'deployer_restore'",
        )?;
        for s in stale.lines().filter(|l| !l.is_empty()) {
            mysql::root(
                self.h,
                &format!(
                    "REVOKE ALL PRIVILEGES ON {}.* FROM 'deployer_restore'@'127.0.0.1'",
                    sql_ident(s)
                ),
            )?;
        }
        let on = sql_ident(&grant_escape(&db.replace('\\', "\\\\")));
        mysql::root(
            self.h,
            &format!("GRANT ALL PRIVILEGES ON {on}.* TO 'deployer_restore'@'127.0.0.1'"),
        )?;
        Ok(Grant { h: self.h, on })
    }

    fn import_argv(db: &str) -> Vec<String> {
        let mut v: Vec<String> = IMPORT.iter().map(|s| (*s).to_owned()).collect();
        v.push(format!("--database={db}"));
        v
    }

    /// `check_full`: the dump is complete, and its sections are exactly the databases of its manifest.
    fn check_full(&self, sel: &Selected) -> io::Result<()> {
        let full = sel.require("managed-mysql/full")?;
        let databases: Vec<String> = full
            .meta
            .get("databases")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let views = full
            .meta
            .get("views")
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
            .unwrap_or(0);
        let (id, path) = self.snapshot(sel, "managed-mysql/full")?;
        let mut sections = Sections::default();
        let (dumped, _) = self.r.through(
            sel.repo,
            &["dump", "--quiet", &id, &path],
            &mut |line, _| sections.feed(line),
            None,
        )?;
        if !dumped.ok() {
            return Err(other("the dump cannot be read"));
        }
        sections.verdict(&databases, views).map_err(other)?;
        self.log.ok("the dump is complete")
    }

    /// `check_until`: a point in time after a regular backup and not in the future, and the tools to replay it.
    fn check_until(&self, sel: &Selected, until: &Until) -> io::Result<()> {
        let Some(epoch) = until.epoch() else {
            return Err(other(
                "the newest state is for the whole PostgreSQL server; give a time",
            ));
        };
        if !is_plain_run(&sel.run) {
            return Err(other("a point in time needs a regular backup"));
        }
        if epoch > Utc::now().timestamp() {
            return Err(other("the point in time is in the future"));
        }
        if run_time(&sel.run).is_some_and(|t| t.timestamp() >= epoch) {
            return Err(other(format!(
                "the point in time is before the backup {}; choose an older one",
                sel.run
            )));
        }
        if epoch < sel.manifest.completed {
            self.log.info(
                "the point in time lies inside the backup run; the position of the dump is used",
            )?;
        }
        mysql::ensure_tools(self.h, self.log, false)
    }

    /// `replay_binlogs SOURCE TARGET`: the binary logs of this server from the dump's position to the point in time, only
    /// the statements of SOURCE, renamed to TARGET.
    fn replay_binlogs(
        &self,
        sel: &Selected,
        src: &str,
        target: &str,
        until: &str,
    ) -> io::Result<()> {
        let (id, path) = self.snapshot(sel, "managed-mysql/full")?;
        let mut position = BinlogPosition::default();
        self.r.through(
            sel.repo,
            &["dump", "--quiet", &id, &path],
            &mut |line, _| position.feed(line),
            None,
        )?;
        let (start, at) = position
            .get()
            .map(|(f, p)| (f.to_owned(), p))
            .ok_or_else(|| other("the dump has no binary log position"))?;
        let files = binlogs_from(&mysql::root(self.h, "SHOW BINARY LOGS")?, &start);
        if files.is_empty() {
            return Err(other(format!(
                "the binary log {start} no longer exists on this server; a recovery to a point in time is not possible from this backup"
            )));
        }
        self.log.info(&format!(
            "replaying {} binary log file(s) from {start}:{at} until {until} UTC",
            files.len()
        ))?;
        let home = mysql::HOME;
        let mut argv: Vec<String> = [
            "run",
            "--rm",
            "-i",
            "--network",
            "none",
            "--log-driver",
            "none",
            "--env",
            "TZ=UTC",
            "--security-opt",
            "no-new-privileges",
            "-v",
            &format!("{home}/run:/var/run/mysqld"),
            "-v",
            &format!("{home}/data:/var/lib/mysql:ro"),
            "-v",
            &format!("{home}/secrets/host-root.cnf:/etc/mysql-root.cnf:ro"),
            mysql::TOOLS_IMAGE,
            "mysqlbinlog",
            &format!("--start-position={at}"),
            &format!("--stop-datetime={until}"),
            "--skip-gtids",
            &format!("--database={target}"),
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        if src != target {
            argv.push(format!("--rewrite-db={src}->{target}"));
        }
        argv.extend(files.iter().map(|f| format!("/var/lib/mysql/{f}")));
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let import = Self::import_argv(target);
        let import: Vec<&str> = import.iter().map(String::as_str).collect();
        let (made, loaded) = self.h.pipe(("docker", &refs), ("docker", &import))?;
        if let Some(why) = failure(&made, &loaded) {
            self.log.error(&format!(
                "replaying the binary logs failed: {why}; when {src} was restored or dropped after this backup, choose a backup made after that"
            ))?;
            return Err(other("replaying the binary logs failed"));
        }
        self.log.ok(&format!("replayed until {until} UTC"))
    }

    /// `load_managed_database`: a new database with the options of the backup, its section of the dump, and the
    /// binary logs up to the point in time.
    fn load_mysql(
        &self,
        sel: &Selected,
        db: &str,
        target: &str,
        options: &str,
        until: Option<&Until>,
    ) -> io::Result<()> {
        let t = sql_ident(target);
        mysql::root(
            self.h,
            &format!("DROP DATABASE IF EXISTS {t}; CREATE DATABASE {t} {options}"),
        )?;
        let (id, path) = self.snapshot(sel, "managed-mysql/full")?;
        let mut filter = SectionFilter::new(db);
        let import = Self::import_argv(target);
        let import: Vec<&str> = import.iter().map(String::as_str).collect();
        let (dumped, loaded) = self.r.through(
            sel.repo,
            &["dump", "--quiet", &id, &path],
            &mut |line, out| filter.feed(line, out),
            Some(("docker", &import)),
        )?;
        if let Some(why) = failure(&dumped, &loaded) {
            return Err(other(format!("the load failed: {why}")));
        }
        if let Some(Until::Time(t)) = until {
            self.replay_binlogs(sel, db, target, t)?;
        }
        Ok(())
    }

    /// `undo_managed_database`: the safety copy of this restore loads again, after a failed load.
    fn undo_mysql(&self) -> io::Result<()> {
        self.log
            .error("the load failed; restoring the previous state")?;
        let Some(undo) = self.last_safety() else {
            return Err(other("no safety copy to restore"));
        };
        let failed = || {
            other(format!(
                "the rollback failed as well; the previous state is in the backup {}",
                undo.run
            ))
        };
        let id = self
            .r
            .snapshot_of(undo.from, &undo.run, "managed-mysql/full")?
            .ok_or_else(failed)?;
        let mut root: Vec<&str> = ROOT_IMPORT.to_vec();
        root.push("--init-command=SET SESSION sql_require_primary_key = OFF");
        let (dumped, loaded) = self.r.into_stream(
            undo.from,
            &["dump", "--quiet", &id, "/managed-mysql/full"],
            ("docker", &root),
        )?;
        if failure(&dumped, &loaded).is_some() {
            return Err(failed());
        }
        Ok(())
    }

    /// Stores the present state of one MySQL database as a safety copy.
    fn mysql_safety(&self, db: &str) -> io::Result<()> {
        let meta = self.b.mysql_meta(&[db.to_owned()])?;
        let argv = Backup::mysqldump(&["--add-drop-database"], &[db.to_owned()]);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        self.safety_stream(
            "managed-mysql/full",
            meta,
            ("docker", &refs),
            &format!("managed-mysql/{db}"),
        )
    }

    /// `restore_managed_database DATABASE`: into its own name or a new one, optionally rolled forward.
    fn mysql_database(&self, spec: &Spec, db: &str) -> io::Result<()> {
        let log = self.log;
        self.require_mysql()?;
        let sel = self.select(
            spec.from,
            spec.run.as_deref(),
            spec.until.as_ref().and_then(Until::epoch),
        )?;
        let full = sel.require("managed-mysql/full")?;
        // The default collation belongs to the database and is not part of its dump; tables created later depend on it.
        let options = full
            .meta
            .get("databases")
            .and_then(|d| d.get(db))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| other(format!("{db} is not part of the backup {}", sel.run)))?;
        if !valid_mysql_options(&options) {
            return Err(other("the manifest is damaged"));
        }
        let target = spec.written().unwrap_or(db).to_owned();
        if !valid_mysql_database(&target) {
            return Err(other(format!(
                "{target} is not a database a restore can write"
            )));
        }
        if target != db && self.mysql_exists(&target)? {
            return Err(other(format!(
                "{target} already exists; choose another name for the copy"
            )));
        }
        if let Some(until) = &spec.until {
            self.check_until(&sel, until)?;
        }
        self.check_full(&sel)?;
        let replace = self.mysql_exists(&target)?;
        if replace {
            self.mysql_safety(&target)?;
        }
        let grant = self.grant_restore(&target)?;
        let loaded = self.load_mysql(&sel, db, &target, &options, spec.until.as_ref());
        drop(grant);
        if let Err(e) = loaded {
            log.error(&e.to_string())?;
            mysql::root(
                self.h,
                &format!("DROP DATABASE IF EXISTS {}", sql_ident(&target)),
            )?;
            if !replace {
                return Err(other("the restore failed; the new database was removed"));
            }
            self.undo_mysql()?;
            return Err(other(format!(
                "the restore failed; {target} is back in its previous state"
            )));
        }
        log.ok(&format!(
            "{target} restored: {} table(s) and view(s)",
            self.mysql_tables(&target)
        ))?;
        if replace {
            log.warn(&format!(
                "older backups are no longer a starting point for a recovery of {target} to a point in time; run Back Up Now"
            ))?;
        }
        Ok(())
    }

    /// `restore_managed_full`: every database of the backup; the others stay. Not written to the binary log, which would
    /// otherwise double the disk usage for days.
    fn mysql_server(&self, spec: &Spec) -> io::Result<()> {
        let (h, log) = (self.h, self.log);
        self.require_mysql()?;
        let sel = self.select(spec.from, spec.run.as_deref(), None)?;
        if sel.item("managed-mysql/full").is_none() {
            log.info("the backup contains no database of the managed MySQL")?;
        } else {
            self.check_full(&sel)?;
            let databases = mysql::user_databases(h)?;
            if !databases.is_empty() {
                let meta = self.b.mysql_meta(&databases)?;
                let argv = Backup::mysqldump(&["--add-drop-database"], &databases);
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                self.safety_stream(
                    "managed-mysql/full",
                    meta,
                    ("docker", &refs),
                    "managed-mysql",
                )?;
            }
            let (id, path) = self.snapshot(&sel, "managed-mysql/full")?;
            let mut root: Vec<&str> = ROOT_IMPORT.to_vec();
            root.push(
                "--init-command=SET SESSION sql_log_bin = 0, SESSION sql_require_primary_key = OFF",
            );
            let (dumped, loaded) = self.r.into_stream(
                sel.repo,
                &["dump", "--quiet", &id, &path],
                ("docker", &root),
            )?;
            if let Some(why) = failure(&dumped, &loaded) {
                log.error(&why)?;
                return Err(other(format!(
                    "the import failed; the previous state is in the backup {}",
                    self.last_safety()
                        .map_or_else(|| "none, the server was empty".to_owned(), |u| u.run)
                )));
            }
            log.ok(&format!(
                "managed MySQL restored: {} database(s)",
                mysql::user_databases(h)?.len()
            ))?;
        }
        if spec.with_accounts && sel.item("managed-mysql/accounts").is_some() {
            let (id, path) = self.snapshot(&sel, "managed-mysql/accounts")?;
            let (dumped, loaded) = self.r.into_stream(
                sel.repo,
                &["dump", "--quiet", &id, &path],
                ("docker", &ROOT_IMPORT[..6]),
            )?;
            if let Some(why) = failure(&dumped, &loaded) {
                return Err(other(format!("the accounts could not be restored: {why}")));
            }
            log.ok("accounts of the projects restored")?;
        }
        log.warn("older backups are no longer a starting point for a recovery to a point in time; run Back Up Now")
    }

    // ---------------------------------------------------------------------------------------------------------------
    // PostgreSQL

    fn require_pg(&self) -> io::Result<()> {
        if docker::health(self.h, postgresql::CONTAINER) == "healthy" {
            Ok(())
        } else {
            Err(other(format!("{} is not healthy", postgresql::CONTAINER)))
        }
    }

    /// Names are checked before they get here: no quote can reach the query.
    fn pg_exists(&self, db: &str) -> io::Result<bool> {
        Ok(!postgresql::query(
            self.h,
            "postgres",
            &format!(
                "SELECT 1 FROM pg_database WHERE datname = '{}'",
                db.replace('\'', "''")
            ),
        )?
        .trim()
        .is_empty())
    }

    /// `pg_owner_project DATABASE`: the project whose database this is.
    fn pg_owner(&self, db: &str) -> io::Result<Option<String>> {
        for name in pg_projects::names(self.h) {
            let (p, _) = pg_projects::load(self.h, &name)?;
            if p.database == db {
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    fn pg_safety(&self, db: &str) -> io::Result<()> {
        let mut w = self.begin_safety()?;
        if !self.b.store_pg_database(&mut w, db, None)? {
            return Err(other("no safety copy could be made; nothing was changed"));
        }
        self.end_safety(&w, &format!("managed-postgresql/{db}"))
    }

    /// `pg_restore_as DATABASE ROLE`: the dump loads as the project's role itself, over verified TLS, as an application
    /// would sign in. Code of the tenant (functions in CHECK constraints, defaults, indexes) therefore never runs as the
    /// superuser; every object belongs to the role.
    fn pg_restore_as(
        &self,
        db: &str,
        project: &coolify_dbhost::postgres::PgProject,
        password: &projects::Secret,
        source: &Source<'_>,
    ) -> io::Result<()> {
        let h = self.h;
        let role = &project.username;
        postgresql::query(
            h,
            "postgres",
            &format!(
                "ALTER DATABASE {} OWNER TO {}",
                pg_ident(db),
                pg_ident(role)
            ),
        )?;
        for ext in &project.extensions {
            postgresql::query(
                h,
                db,
                &format!(
                    "CREATE EXTENSION IF NOT EXISTS {} SCHEMA public",
                    pg_ident(ext)
                ),
            )?;
        }
        let name = format!("coolify-dbhost-load-{}", mysql::random_hex(h, 4)?);
        h.create_dir(&format!("{}/scratch", postgresql::HOME), 0o700)?;
        let dir = format!("{}/scratch/{name}", postgresql::HOME);
        let _spool = Spool {
            h,
            name: name.clone(),
            dir: dir.clone(),
        };
        h.create_dir(&dir, 0o700)?;
        h.must("chown", &["999:999", &dir])?;
        let env = EnvFile::new(h, &[("PGPASSWORD", &password.0)])?;
        let conninfo = format!(
            "host={} port={PG_PORT} user={role} dbname={db} sslmode=verify-full sslrootcert=/ca.pem connect_timeout=10",
            postgresql::CONTAINER
        );
        let work = format!("{dir}:/work");
        let ca = format!("{CA_HOST_PATH}:/ca.pem:ro");
        let image = postgresql::image(self.c);
        let argv = [
            "run",
            "--rm",
            "-i",
            "--name",
            &name,
            "--network",
            NETWORK,
            "--user",
            "999:999",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--log-driver",
            "none",
            "--env-file",
            env.path(),
            "-v",
            &work,
            "-v",
            &ca,
            "--entrypoint",
            "bash",
            &image,
            "-c",
            RESTORE_AS_SCRIPT,
            "restore",
            &conninfo,
        ];
        let (made, loaded) = match source {
            Source::Item(sel, item) => {
                let (id, path) = self.snapshot(sel, item)?;
                self.r.into_stream(
                    sel.repo,
                    &["dump", "--quiet", &id, &path],
                    ("docker", &argv),
                )?
            }
            Source::Pitr {
                database,
                until,
                from,
            } => pgbackrest::pitr_dump(
                h,
                self.log,
                self.c,
                database,
                until,
                from.map(Repository::as_str),
                ("docker", &argv),
            )?,
            Source::File { path, gzip } => {
                let (program, args) = reader(path, *gzip);
                h.pipe((program, &args), ("docker", &argv))?
            }
        };
        match failure(&made, &loaded) {
            None => Ok(()),
            Some(why) => Err(other(why)),
        }
    }

    /// `pg_load DATABASE TARGET OPTIONS SOURCE`: the dump loads into a new database, which takes the name TARGET only
    /// when everything succeeded; a failure leaves TARGET untouched.
    fn pg_load(&self, db: &str, target: &str, options: &str, source: Source<'_>) -> io::Result<()> {
        let (h, log) = (self.h, self.log);
        let project = self.pg_owner(db)?.ok_or_else(|| {
            other(format!(
                "{db} belongs to no project; only the databases of projects are restored"
            ))
        })?;
        let (p, password) = pg_projects::load(h, &project)?;
        let fresh = format!("dd_restore_{}", mysql::random_hex(h, 4)?);
        let options = if valid_pg_options(options) {
            options
        } else {
            ""
        };
        let ident = pg_ident(&fresh);
        if postgresql::query(
            h,
            "postgres",
            &format!("CREATE DATABASE {ident} TEMPLATE template0 {options}"),
        )
        .is_err()
        {
            postgresql::query(
                h,
                "postgres",
                &format!("CREATE DATABASE {ident} TEMPLATE template0"),
            )?;
        }
        postgresql::query(
            h,
            "postgres",
            &format!("REVOKE ALL ON DATABASE {ident} FROM PUBLIC"),
        )?;
        if let Err(e) = self.pg_restore_as(&fresh, &p, &password, &source) {
            log.error(&e.to_string())?;
            let _ = postgresql::query(
                h,
                "postgres",
                &format!("DROP DATABASE IF EXISTS {ident} WITH (FORCE)"),
            );
            return Err(other(format!(
                "the restore failed; {target} was not touched"
            )));
        }
        if self.pg_exists(target)? {
            postgresql::query(
                h,
                "postgres",
                &format!("DROP DATABASE {} WITH (FORCE)", pg_ident(target)),
            )?;
        }
        postgresql::query(
            h,
            "postgres",
            &format!("ALTER DATABASE {ident} RENAME TO {}", pg_ident(target)),
        )?;
        // Owner, privileges and extensions of the database itself come from the registry, not from the dump.
        if target == db {
            pg_projects::apply_one(h, log, self.c, &project)?;
        } else {
            log.info(&format!(
                "{target} belongs to the role {} of project {project}",
                p.username
            ))?;
        }
        let tables = postgresql::query(
            h,
            target,
            "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r','p') AND n.nspname NOT IN ('pg_catalog','information_schema')",
        )
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
        log.ok(&format!(
            "{target} restored: {tables} table(s), every object belongs to {}",
            p.username
        ))
    }

    /// `pg_restore_roles`: the roles of the backup that do not exist any more, such as those a deleted project created.
    fn pg_restore_roles(&self, sel: &Selected) -> io::Result<()> {
        let (h, log) = (self.h, self.log);
        if sel.item("managed-postgresql/globals").is_none() {
            return Ok(());
        }
        let (id, path) = self.snapshot(sel, "managed-postgresql/globals")?;
        let dump = self.r.run(sel.repo, &["dump", "--quiet", &id, &path])?;
        if !dump.ok() {
            return log.warn("the roles of the backup could not be read");
        }
        let existing: BTreeSet<String> =
            postgresql::query(h, "postgres", "SELECT rolname FROM pg_roles")?
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect();
        let plan = GlobalsPlan::new(&dump.stdout, &existing);
        for name in &plan.refused {
            log.warn(&format!(
                "role {name}: refused, the backup gives it SUPERUSER, REPLICATION or BYPASSRLS"
            ))?;
        }
        if plan.created.is_empty() {
            return log.info("every role of the backup exists already");
        }
        let out = h.run(
            "docker",
            &[
                "exec",
                "-i",
                "-u",
                "postgres",
                postgresql::CONTAINER,
                "psql",
                "-X",
                "-q",
                "-v",
                "ON_ERROR_STOP=0",
                "-d",
                "postgres",
            ],
            Some(plan.sql.as_bytes()),
        )?;
        let errors: Vec<String> = out
            .stderr
            .lines()
            .filter(|l| l.contains("ERROR"))
            .map(|l| match l.find("PASSWORD ") {
                Some(i) => format!("{}PASSWORD ...", &l[..i]),
                None => l.to_owned(),
            })
            .collect();
        if !errors.is_empty() {
            return log.warn(&format!(
                "roles of the backup: {} statement(s) failed: {}",
                errors.len(),
                errors.iter().take(3).cloned().collect::<Vec<_>>().join(" ")
            ));
        }
        log.ok(&format!(
            "{} role(s) of the backup created: {}",
            plan.created.len(),
            plan.created.join(" ")
        ))
    }

    /// `restore_postgresql_database DATABASE`: from a daily dump, or to any second of the WAL archive.
    fn pg_database(&self, spec: &Spec, db: &str) -> io::Result<()> {
        self.require_pg()?;
        let target = spec.written().unwrap_or(db).to_owned();
        if !valid_pg_database(&target) {
            return Err(other(format!(
                "{target} is not a database a restore can write"
            )));
        }
        if target != db && self.pg_exists(&target)? {
            return Err(other(format!(
                "{target} already exists; choose another name for the copy"
            )));
        }
        if let Some(until) = &spec.until {
            let (Until::Time(t), Some(epoch)) = (until, until.epoch()) else {
                return Err(other(
                    "give a time for one database; the newest state is for the whole server",
                ));
            };
            if epoch > Utc::now().timestamp() {
                return Err(other("the point in time is in the future"));
            }
            let options = self.b.pg_options(db).unwrap_or_default();
            if target == db && self.pg_exists(&target)? {
                self.pg_safety(&target)?;
            }
            self.log.info(&format!(
                "recovering {db} to {t} UTC from the WAL archive; this restores a copy of the database first"
            ))?;
            return self.pg_load(
                db,
                &target,
                &options,
                Source::Pitr {
                    database: db,
                    until: t,
                    from: spec.from,
                },
            );
        }
        let sel = self.select(spec.from, spec.run.as_deref(), None)?;
        let item = format!("managed-postgresql/{db}");
        let options = sel
            .require(&item)?
            .meta
            .get("options")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if self.pg_exists(&target)? {
            self.pg_safety(&target)?;
        }
        self.pg_restore_roles(&sel)?;
        self.pg_load(db, &target, &options, Source::Item(&sel, item))
    }

    /// `restore_postgresql_server`: the whole server in place, to a point in time or the newest state, then a physical
    /// backup on its new timeline.
    fn pg_server(&self, spec: &Spec) -> io::Result<()> {
        let (h, log, c) = (self.h, self.log, self.c);
        let until = spec.until.as_ref().ok_or_else(|| {
            other("the whole PostgreSQL server restores to a point in time or to the newest state")
        })?;
        let aside =
            pgbackrest::pitr_cluster(h, log, c, until.as_str(), spec.from.map(Repository::as_str))?;
        self.outcome.borrow_mut().aside = aside;
        pg_projects::apply_all(h, log, c)?;
        if c.backups_enabled() {
            if pgbackrest::backup_physical(h, log, c)? {
                log.ok("a physical backup of the new timeline exists")?;
            } else {
                log.warn("the physical backup of the new timeline failed; run Back Up Now")?;
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------------------------------------------------------
    // Redis

    fn has_files(&self, dir: &str) -> bool {
        self.h
            .run("ls", &["-A", dir], None)
            .is_ok_and(|o| o.ok() && !o.stdout.trim().is_empty())
    }

    /// `restore_redis NAME`: into a directory beside the data first, so a failure leaves the present data untouched.
    fn redis(&self, spec: &Spec, name: &str) -> io::Result<()> {
        let (h, log, c) = (self.h, self.log, self.c);
        let sel = self.select(spec.from, spec.run.as_deref(), None)?;
        let item_name = format!("redis/{name}");
        let item = sel.require(&item_name)?.clone();
        if !redis::exists(h, name) {
            log.info(&format!(
                "the Redis of {name} does not exist; it is created first"
            ))?;
            let mb = item
                .meta
                .get("memory_mb")
                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or_else(|| u32::try_from(c.int("REDIS_MEMORY_MB")).unwrap_or(256));
            let p = RedisProject::new(name, mb, false).map_err(other)?;
            redis::create(h, log, c, &p)?;
        }
        let (p, _) = redis::load(h, name)?;
        let container = p.container();
        let dir = redis_dir(name);
        let data = format!("{dir}/data");
        let has_data = self.has_files(&data);
        if has_data && redis::save_now(h, name).is_err() {
            log.warn(&format!(
                "{container} did not write its memory to disk; its files are kept as they are"
            ))?;
        }
        h.must("docker", &["stop", "--timeout", "60", &container])?;
        let mut started = Started {
            h,
            container: container.clone(),
            done: false,
        };
        if has_data {
            let meta: Map<String, Value> = item
                .meta
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let mut w = self.begin_safety()?;
            if !self.r.store_directory(&mut w, &item_name, meta, &data)? {
                return Err(other("no safety copy could be made; nothing was changed"));
            }
            self.end_safety(&w, &item_name)?;
        }
        let (id, _) = self.snapshot(&sel, &item_name)?;
        let restore = format!("{dir}/data.restore");
        h.must("rm", &["-rf", "--", &restore])?;
        h.must(
            "install",
            &["-d", "-m", "0750", "-o", "999", "-g", "999", &restore],
        )?;
        let src = format!("{id}:/redis/{name}");
        let out = self.r.run_with(
            sel.repo,
            &[format!("{restore}:/target")],
            &["restore", "--quiet", "--target", "/target", &src],
        )?;
        if !out.ok() {
            let _ = h.run("rm", &["-rf", "--", &restore], None);
            return Err(other(format!(
                "the restore of redis/{name} failed; the present data is unchanged"
            )));
        }
        h.must("chown", &["-R", "999:999", &restore])?;
        let replaced = format!("{dir}/data.replaced");
        h.must("rm", &["-rf", "--", &replaced])?;
        if h.exists(&data) || has_data {
            h.must("mv", &["-T", "--", &data, &replaced])?;
        }
        h.must("mv", &["-T", "--", &restore, &data])?;
        h.must("rm", &["-rf", "--", &replaced])?;
        started.done = true;
        h.must("docker", &["start", &container])?;
        docker::wait_healthy(h, log, &container, 300)?;
        log.ok(&format!("Redis of {name} restored"))
    }

    // ---------------------------------------------------------------------------------------------------------------
    // Everything

    /// `restore_everything`: after a lost server, every database and every Redis of one backup. A part that fails does
    /// not stop the others.
    fn everything(&self, spec: &Spec) -> io::Result<()> {
        let (c, log) = (self.c, self.log);
        let sel = self.select(spec.from, spec.run.as_deref(), None)?;
        let pinned = |part: Part| Spec {
            with_accounts: part == Part::MysqlServer,
            part,
            run: Some(sel.run.clone()),
            from: Some(sel.repo),
            target: None,
            until: None,
        };
        let mut failed = Vec::new();
        let mut attempt = |item: String, result: io::Result<()>| -> io::Result<()> {
            if let Err(e) = result {
                log.error(&format!("{item}: {e}"))?;
                failed.push(item);
            }
            Ok(())
        };
        if c.mysql_enabled() && sel.item("managed-mysql/full").is_some() {
            log.step("MySQL")?;
            attempt(
                "managed-mysql".into(),
                self.mysql_server(&pinned(Part::MysqlServer)),
            )?;
        }
        if c.postgres_enabled() {
            log.step("PostgreSQL")?;
            self.require_pg()?;
            // The PostgreSQL component restores the physical backup and the WAL archive on a new server; the daily dumps
            // fill in what that did not bring back.
            for item in sel
                .manifest
                .items
                .iter()
                .filter(|i| i.kind() == "managed-postgresql")
            {
                let Some(db) = item.item.strip_prefix("managed-postgresql/") else {
                    continue;
                };
                if !valid_pg_database(db) {
                    continue;
                }
                if self.pg_exists(db)? {
                    log.ok(&format!("{db} is there already, from the physical backup"))?;
                } else {
                    attempt(
                        item.item.clone(),
                        self.pg_database(&pinned(Part::PostgresqlDatabase(db.to_owned())), db),
                    )?;
                }
            }
        }
        log.step("Redis")?;
        for item in sel.manifest.items.iter().filter(|i| i.kind() == "redis") {
            let Some(name) = item.item.strip_prefix("redis/") else {
                continue;
            };
            attempt(
                item.item.clone(),
                Part::parse(&item.item)
                    .map_err(other)
                    .and_then(|part| self.redis(&pinned(part), name)),
            )?;
        }
        if !failed.is_empty() {
            log.warn(&format!("not restored: {}", failed.join(" ")))?;
            self.outcome.borrow_mut().failed = failed;
            return Err(other("not everything was restored"));
        }
        log.ok("everything restored")
    }

    // ---------------------------------------------------------------------------------------------------------------
    // Export and import

    /// `export_database NAME`: a dump that loads into any database, written beside and renamed at the end, so a file of
    /// this name is always complete. MySQL without CREATE DATABASE and USE, compressed; PostgreSQL in the custom format,
    /// without owners and grants, which the target's project brings. Returns the file's name, size and checksum.
    pub fn export(&self, engine: Engine, db: &str, bytes: u64) -> io::Result<Value> {
        let h = self.h;
        let name = export_file(db, engine.as_str(), Utc::now());
        let file = format!("{EXPORTS_DIR}/{name}");
        if h.exists(&file) {
            return Err(other(format!("{name} exists already")));
        }
        h.create_dir(EXPORTS_DIR, 0o700)?;
        // The dump is smaller than the data; the data itself is the safe estimate, with 1 GB to spare.
        let free = h
            .run("df", &["-PB1", EXPORTS_DIR], None)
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
            .unwrap_or(0);
        if free <= bytes + (1 << 30) {
            return Err(other(format!(
                "{} are free for exports, the database holds {}",
                rules::iec(free),
                rules::iec(bytes)
            )));
        }
        let partial = format!("{file}.partial");
        let producer = dump_argv(engine, db)?;
        let producer: Vec<&str> = producer.iter().map(String::as_str).collect();
        // It holds every row: root only. The path is an argument of the script, never part of it.
        let script = if engine == Engine::Mysql {
            "umask 077 && exec gzip -6 >\"$1\""
        } else {
            "umask 077 && exec cat >\"$1\""
        };
        let (made, written) = h.pipe(
            ("docker", &producer),
            ("sh", &["-c", script, "sh", &partial]),
        )?;
        if let Some(why) = failure(&made, &written) {
            let _ = h.run("rm", &["-f", "--", &partial], None);
            return Err(other(format!("the export of {db} failed: {why}")));
        }
        h.must("mv", &["-T", "--", &partial, &file])?;
        let size = h
            .must("stat", &["-c", "%s", &file])?
            .stdout
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        let sha = h
            .must("sha256sum", &["--", &file])?
            .stdout
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_owned();
        self.log.ok(&format!(
            "exported {} database {db}: {name} ({}, sha256 {}…)",
            engine.as_str(),
            rules::iec(size),
            sha.get(..16).unwrap_or(&sha)
        ))?;
        self.log.info(
            "the maintenance window removes exports after 7 days; download it from the result",
        )?;
        Ok(json!({
            "file": name,
            "engine": engine.as_str(),
            "database": db,
            "size": size,
            "sha256": sha,
        }))
    }

    /// `prepare_file`: gzip or not, and SQL or PostgreSQL's custom format, before anything changes.
    fn prepare_file(&self, path: &str) -> io::Result<(bool, FileFormat)> {
        let h = self.h;
        if !h.exists(path) {
            return Err(other("the uploaded file is not on the server"));
        }
        let size = h
            .must("stat", &["-c", "%s", path])?
            .stdout
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        if size == 0 {
            return Err(other("the uploaded file is empty"));
        }
        let magic: String = h
            .must("od", &["-An", "-tx1", "-N2", "--", path])?
            .stdout
            .split_whitespace()
            .collect();
        let gzip = magic == "1f8b";
        if gzip && !h.succeeds("gzip", &["-t", "--", path]) {
            return Err(other("the uploaded file is a damaged gzip file"));
        }
        let head = if gzip {
            h.run(
                "sh",
                &["-c", "gzip -dc -- \"$1\" | head -c 5", "sh", path],
                None,
            )?
        } else {
            h.run("head", &["-c", "5", "--", path], None)?
        };
        let format = file_format(head.stdout.as_bytes());
        let sha = h
            .must("sha256sum", &["--", path])?
            .stdout
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_owned();
        self.log.info(&format!(
            "the upload: {}{}, {}, sha256 {}…",
            rules::iec(size),
            if gzip { ", gzip" } else { "" },
            if format == FileFormat::PgDump {
                "PostgreSQL custom format"
            } else {
                "SQL"
            },
            sha.get(..16).unwrap_or(&sha)
        ))?;
        Ok((gzip, format))
    }

    /// `db-project import`: the same safety copy and the same restricted loading as a restore, a file instead of a
    /// backup. The file is removed however the import ends.
    pub fn import(&self, engine: Engine, db: &str, path: &str) -> io::Result<()> {
        let _upload = Upload {
            h: self.h,
            path: path.to_owned(),
        };
        let (gzip, format) = self.prepare_file(path)?;
        match engine {
            Engine::Mysql => self.import_mysql(db, path, gzip, format),
            Engine::Postgresql => self.import_pg(db, path, gzip, format),
            Engine::Redis => Err(other("a Redis is restored from the backups")),
        }
    }

    /// `mysql_database_project DATABASE`: the project whose database it is, its own or a tenant's.
    fn mysql_owner(&self, db: &str) -> io::Result<Option<String>> {
        for name in projects::mysql_names(self.h) {
            let (p, _) = projects::load(self.h, &name)?;
            if p.owns(db) {
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    /// `import_managed_database DATABASE`.
    fn import_mysql(&self, db: &str, path: &str, gzip: bool, format: FileFormat) -> io::Result<()> {
        let (h, log) = (self.h, self.log);
        self.require_mysql()?;
        if !valid_mysql_database(db) {
            return Err(other(format!("{db} is not a database an import can write")));
        }
        if format != FileFormat::Sql {
            return Err(other(
                "the file is a dump of PostgreSQL (pg_dump --format=custom), not of MySQL",
            ));
        }
        let project = self.mysql_owner(db)?.ok_or_else(|| {
            other(format!(
                "{db} belongs to no project: import into the database of a project or a tenant database under its prefix"
            ))
        })?;
        let (program, args) = reader(path, gzip);
        let mut uses = UseCount::default();
        let (read, _) = h.stream((program, &args), &mut |line, _| uses.feed(line), None)?;
        if !read.ok() {
            return Err(other("the uploaded file cannot be read"));
        }
        if uses.count() > 1 {
            return Err(other(format!(
                "the file holds {} databases; export one database at a time",
                uses.count()
            )));
        }
        let replace = self.mysql_exists(db)?;
        let options = if replace {
            let o = mysql::root(
                h,
                &format!(
                    "SELECT CONCAT('CHARACTER SET ', default_character_set_name, ' COLLATE ', default_collation_name) FROM information_schema.schemata WHERE schema_name = {}",
                    sql_quote(db)
                ),
            )?
            .trim()
            .to_owned();
            if !valid_mysql_options(&o) {
                return Err(other(format!("the character set of {db} cannot be read")));
            }
            self.mysql_safety(db)?;
            o
        } else {
            "CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci".to_owned()
        };
        // The file is not the host's own: it loads as the project's account, over verified TLS, as the application
        // signs in. A DEFINER of another account, a BINLOG statement or another project's database is refused by the
        // server, as the account holds no right to them.
        let (account, password) = projects::load(h, &project)?;
        let loaded = (|| {
            let t = sql_ident(db);
            mysql::root(
                h,
                &format!("DROP DATABASE IF EXISTS {t}; CREATE DATABASE {t} {options}"),
            )?;
            let env = EnvFile::new(h, &[("MYSQL_PWD", &password.0)])?;
            let mut import =
                projects::client_argv(env.path(), &account.username, "VERIFY_IDENTITY");
            import.extend(
                [
                    "--default-character-set=utf8mb4",
                    "--binary-mode",
                    "--max-allowed-packet=1G",
                    &format!("--database={db}"),
                ]
                .map(str::to_owned),
            );
            let import: Vec<&str> = import.iter().map(String::as_str).collect();
            let mut filter = ImportFilter::default();
            let (read, loaded) = h.stream(
                (program, &args),
                &mut |line, out| filter.feed(line, out),
                Some(("docker", &import)),
            )?;
            drop(env);
            match failure(&read, &loaded) {
                None => Ok(()),
                Some(why) => Err(other(format!("the load failed: {why}"))),
            }
        })();
        if let Err(e) = loaded {
            log.error(&e.to_string())?;
            mysql::root(h, &format!("DROP DATABASE IF EXISTS {}", sql_ident(db)))?;
            if !replace {
                return Err(other("the import failed; the new database was removed"));
            }
            self.undo_mysql()?;
            return Err(other(format!(
                "the import failed; {db} is back in its previous state"
            )));
        }
        log.ok(&format!(
            "{db} (project {project}) imported: {} table(s) and view(s)",
            self.mysql_tables(db)
        ))?;
        if replace {
            log.warn(&format!(
                "older backups are no longer a starting point for a recovery of {db} to a point in time; run Back Up Now"
            ))?;
        }
        Ok(())
    }

    /// `import_postgresql_database DATABASE`: into a new database first, as the role of the project.
    fn import_pg(&self, db: &str, path: &str, gzip: bool, format: FileFormat) -> io::Result<()> {
        self.require_pg()?;
        if !valid_pg_database(db) {
            return Err(other(format!("{db} is not a database an import can write")));
        }
        if format != FileFormat::PgDump {
            return Err(other(
                "PostgreSQL imports a dump in the custom format (pg_dump --format=custom, as Export writes it); this file is not one",
            ));
        }
        if self.pg_owner(db)?.is_none() {
            return Err(other(format!(
                "{db} belongs to no project: import into the database of a PostgreSQL project"
            )));
        }
        let options = self.b.pg_options(db).unwrap_or_default();
        if self.pg_exists(db)? {
            self.pg_safety(db)?;
        }
        self.pg_load(db, db, &options, Source::File { path, gzip })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::backup::{BACKUP_KEY, SERVER_ID_FILE};
    use coolify_dbhost::config::{HostEnv, HostFacts};
    use coolify_dbhost::projects::MYSQL_PROJECTS;
    use serde_json::json;

    const RESTIC: &str = "docker run --rm --interactive --name coolify-dbhost-restic-";
    const MYSQL_HEALTH: &str = "docker container inspect -f {{if not .State.Running}}stopped{{else if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}} managed-mysql";
    const PG_HEALTH: &str = "docker container inspect -f {{if not .State.Running}}stopped{{else if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}} managed-postgresql";
    const ROOT: &str = "docker exec -i managed-mysql mysql --defaults-extra-file=/run/mysql-clients/root.cnf --default-character-set=utf8mb4 -N -B";
    const RUN: &str = "20261202T020000Z";
    const SUMMARY: &str = r#"{"message_type":"summary","snapshot_id":"s9","total_bytes_processed":2048,"data_added":1024}"#;

    const DUMP: &str = "-- MySQL dump\n\
/*!40101 SET NAMES utf8mb4 */;\n\
-- CHANGE REPLICATION SOURCE TO SOURCE_LOG_FILE='mysql-bin.000007', SOURCE_LOG_POS=157;\n\
\n\
--\n\
-- Current Database: `shop`\n\
--\n\
\n\
/*!40000 DROP DATABASE IF EXISTS `shop`*/;\n\
CREATE DATABASE `shop`;\n\
USE `shop`;\n\
CREATE TABLE orders (id int primary key);\n\
INSERT INTO orders VALUES (1);\n\
\n\
--\n\
-- Current Database: `crm`\n\
--\n\
\n\
USE `crm`;\n\
CREATE TABLE leads (id int);\n\
-- Dump completed on 2026-12-02\n";

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    fn snapshots(items: &[(&str, &str)]) -> String {
        let list: Vec<Value> = items
            .iter()
            .map(|(id, path)| {
                let mut tags = vec![format!("run:{RUN}"), "server:abc".to_owned()];
                if *path == "/manifest.json" {
                    tags.extend(["manifest".to_owned(), "complete".to_owned()]);
                }
                json!({"id": id, "time": "2026-12-02T02:00:00Z", "paths": [path], "tags": tags})
            })
            .collect();
        Value::Array(list).to_string()
    }

    fn manifest(items: Value) -> String {
        json!({"format": 3, "run": RUN, "status": "complete", "host": "db", "completed": 1_764_640_900, "items": items, "errors": []})
            .to_string()
    }

    /// A server with backups on itself, MySQL healthy, and one backup of `shop` and `crm`.
    fn mysql_host() -> Fake {
        let h = Fake::default();
        h.file(BACKUP_KEY, &"ab".repeat(32))
            .file(SERVER_ID_FILE, "abc\n")
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .answer(MYSQL_HEALTH, 0, "healthy\n")
            .answer(RESTIC, 0, SUMMARY)
            .answer_inner(
                " snapshots --json",
                0,
                &snapshots(&[("m1", "/manifest.json"), ("f1", "/managed-mysql/full")]),
            )
            .answer_inner(
                " dump --quiet m1 /manifest.json",
                0,
                &manifest(json!([{"item": "managed-mysql/full", "size": 4096, "added": 10, "kind": "managed-mysql",
                    "views": 0, "databases": {"shop": "CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci",
                    "crm": "CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci"}}])),
            )
            .answer_inner(" dump --quiet f1 /managed-mysql/full", 0, DUMP)
            .answer(ROOT, 0, "");
        h
    }

    fn spec(args: Value) -> Spec {
        Spec::from_args(args.as_object().unwrap(), Utc::now()).unwrap()
    }

    fn sql(h: &Fake) -> String {
        h.stdin
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| c.starts_with(ROOT))
            .map(|(_, s)| format!("{s}\n"))
            .collect()
    }

    #[test]
    fn a_copy_of_a_mysql_database_loads_its_section_as_the_restore_account_and_replaces_nothing() {
        let h = mysql_host();
        let c = config("BACKUP_LOCAL_ENABLED=true\nMANAGED_MYSQL_ENABLED=true\n");
        let log = Lines::default();
        let r = Restore::new(&h, &c, &log);
        r.run(&spec(
            json!({"item": "managed-mysql/shop", "as": "shop_copy"}),
        ))
        .unwrap();
        let statements = sql(&h);
        let grant = statements
            .find("GRANT ALL PRIVILEGES ON `shop\\_copy`.* TO 'deployer_restore'@'127.0.0.1'")
            .unwrap();
        let create = statements
            .find("CREATE DATABASE `shop_copy` CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci")
            .unwrap();
        let revoke = statements
            .find("REVOKE ALL PRIVILEGES ON `shop\\_copy`.* FROM 'deployer_restore'@'127.0.0.1'")
            .unwrap();
        assert!(grant < create && create < revoke, "{statements}");
        let loaded = h
            .stdin_of("docker exec -i managed-mysql mysql --defaults-extra-file=/run/mysql-clients/restore.cnf")
            .unwrap();
        assert!(loaded.contains("CREATE TABLE orders"));
        assert!(loaded.contains("/*!40101 SET NAMES utf8mb4 */;"));
        assert!(!loaded.contains("USE `shop`"), "{loaded}");
        assert!(!loaded.contains("leads"), "only the section of shop");
        assert!(h.ran("docker exec -i managed-mysql mysql --defaults-extra-file=/run/mysql-clients/restore.cnf --default-character-set=utf8mb4 --binary-mode --max-allowed-packet=1G --init-command=SET SESSION sql_require_primary_key = OFF --database=shop_copy"));
        assert!(r.outcome().undo.is_empty(), "nothing was replaced");
        assert!(log.text().contains("ok the dump is complete"));
    }

    #[test]
    fn a_dump_whose_sections_do_not_match_its_manifest_is_refused_before_anything_changes() {
        let h = mysql_host();
        h.answer_inner(
            " dump --quiet m1 /manifest.json",
            0,
            &manifest(
                json!([{"item": "managed-mysql/full", "kind": "managed-mysql", "views": 0,
                "databases": {"shop": "CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci"}}]),
            ),
        );
        let c = config("BACKUP_LOCAL_ENABLED=true\nMANAGED_MYSQL_ENABLED=true\n");
        let log = Lines::default();
        let err = Restore::new(&h, &c, &log)
            .run(&spec(
                json!({"item": "managed-mysql/shop", "as": "shop_copy"}),
            ))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "the sections of the dump do not match its manifest; the restore is refused"
        );
        assert!(!sql(&h).contains("CREATE DATABASE"));
        assert!(!sql(&h).contains("GRANT"));
    }

    #[test]
    fn replacing_a_mysql_database_stores_it_first_and_offers_the_safety_copy() {
        let h = mysql_host();
        h.answer(ROOT, 0, "1\n");
        let c = config("BACKUP_LOCAL_ENABLED=true\nMANAGED_MYSQL_ENABLED=true\n");
        let log = Lines::default();
        let r = Restore::new(&h, &c, &log);
        r.run(&spec(json!({"item": "managed-mysql/shop"}))).unwrap();
        let safety = h
            .position("docker exec managed-mysql mysqldump --defaults-extra-file=/run/mysql-clients/backup.cnf")
            .unwrap();
        let calls = h.calls.lock().unwrap().clone();
        let drop_at = calls
            .iter()
            .enumerate()
            .filter(|(_, c)| c.starts_with(ROOT))
            .map(|(i, _)| i)
            .find(|i| {
                h.stdin.lock().unwrap().iter().any(|(c, s)| {
                    c == &calls[*i] && s.starts_with("DROP DATABASE IF EXISTS `shop`; CREATE")
                })
            });
        assert!(drop_at.is_some());
        assert!(calls[safety].ends_with("--add-drop-database --databases shop"));
        let undo = r.outcome().undo;
        assert_eq!(undo.len(), 1);
        assert_eq!(undo[0].item, "managed-mysql/shop");
        assert!(undo[0].run.ends_with("-safety"));
        assert_eq!(undo[0].from, Repository::Server);
        assert!(log.text().contains(
            "present state stored; undo with: coolify-dbhost restore managed-mysql/shop --run"
        ));
        assert!(
            calls
                .iter()
                .any(|c| c.ends_with("--tag manifest --tag safety"))
        );
    }

    #[test]
    fn a_failed_load_drops_the_new_copy() {
        let h = mysql_host();
        h.fail(
            "docker exec -i managed-mysql mysql --defaults-extra-file=/run/mysql-clients/restore.cnf",
            "ERROR 1044 (42000): Access denied for user 'deployer_restore'@'127.0.0.1' to database 'crm'",
        );
        let c = config("BACKUP_LOCAL_ENABLED=true\nMANAGED_MYSQL_ENABLED=true\n");
        let log = Lines::default();
        let err = Restore::new(&h, &c, &log)
            .run(&spec(
                json!({"item": "managed-mysql/shop", "as": "shop_copy"}),
            ))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "the restore failed; the new database was removed"
        );
        assert!(sql(&h).contains("DROP DATABASE IF EXISTS `shop_copy`\n"));
        assert!(sql(&h).contains("REVOKE ALL PRIVILEGES ON `shop\\_copy`.*"));
        assert!(log.text().contains("Access denied"));
    }

    #[test]
    fn a_point_in_time_whose_binary_logs_are_gone_is_refused_and_the_copy_goes() {
        let h = mysql_host();
        let c = config("BACKUP_LOCAL_ENABLED=true\nMANAGED_MYSQL_ENABLED=true\n");
        let log = Lines::default();
        let s = Spec {
            part: Part::MysqlDatabase("shop".into()),
            run: Some(RUN.into()),
            from: Some(Repository::Server),
            target: Some("shop_pitr".into()),
            until: Some(Until::Time("2026-12-02 10:00:00".into())),
            with_accounts: false,
        };
        let err = Restore::new(&h, &c, &log).run(&s).unwrap_err();
        assert_eq!(
            err.to_string(),
            "the restore failed; the new database was removed"
        );
        assert!(
            log.text()
                .contains("the binary log mysql-bin.000007 no longer exists on this server")
        );
        assert!(sql(&h).contains("SHOW BINARY LOGS"));
        assert!(sql(&h).contains("DROP DATABASE IF EXISTS `shop_pitr`\n"));
        assert!(h.ran("docker image inspect coolify-dbhost/mysql-tools:8.4"));
    }

    #[test]
    fn a_postgresql_database_loads_beside_as_its_role_and_takes_the_name_at_the_end() {
        let h = Fake::default();
        let psql = "docker exec -e PGOPTIONS=-c search_path=pg_catalog,pg_temp -u postgres managed-postgresql psql -X -q -A -t -F \t -v ON_ERROR_STOP=1";
        h.file(BACKUP_KEY, &"ab".repeat(32))
            .file(SERVER_ID_FILE, "abc\n")
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .file(
                "/data/managed-postgresql/projects/shop/project.conf",
                "DATABASE=shop\nUSERNAME=shop\nEXTENSIONS=pgcrypto\nCONNECTIONS=\n",
            )
            .file("/data/managed-postgresql/projects/shop/password", &"d".repeat(48))
            .answer(PG_HEALTH, 0, "healthy\n")
            .answer("find /data/managed-postgresql/projects", 0, "/data/managed-postgresql/projects/shop\n")
            .answer("openssl rand -hex 4", 0, "a1b2c3d4\n")
            .answer("mktemp", 0, "/run/coolify-dbhost/env.Xy12\n")
            .answer(&format!("{psql} -d postgres -c SELECT 1 FROM pg_database WHERE datname = 'shop'"), 0, "1")
            .answer(RESTIC, 0, SUMMARY)
            .answer_inner(
                " snapshots --json",
                0,
                &snapshots(&[("m1", "/manifest.json"), ("p1", "/managed-postgresql/shop"), ("g1", "/managed-postgresql/globals")]),
            )
            .answer_inner(
                " dump --quiet m1 /manifest.json",
                0,
                &manifest(json!([
                    {"item": "managed-postgresql/shop", "kind": "managed-postgresql", "database": "shop",
                     "options": "ENCODING 'UTF8' LOCALE_PROVIDER 'libc' LC_COLLATE 'C.UTF-8' LC_CTYPE 'C.UTF-8'"},
                    {"item": "managed-postgresql/globals", "kind": "managed-postgresql-globals"}])),
            )
            .answer_inner(
                " dump --quiet g1 /managed-postgresql/globals",
                0,
                "CREATE ROLE gone;\nALTER ROLE gone WITH NOSUPERUSER INHERIT LOGIN PASSWORD 'SCRAM-SHA-256$x';\nCREATE ROLE evil;\nALTER ROLE evil WITH SUPERUSER LOGIN;\n",
            );
        let c = config("BACKUP_LOCAL_ENABLED=true\nMANAGED_POSTGRES_ENABLED=true\n");
        let log = Lines::default();
        let r = Restore::new(&h, &c, &log);
        r.run(&spec(json!({"item": "managed-postgresql/shop"})))
            .unwrap();
        let calls = h.calls.lock().unwrap().clone();
        let at = |part: &str| {
            calls
                .iter()
                .position(|c| c.contains(part))
                .unwrap_or_else(|| panic!("{part} was not run: {calls:#?}"))
        };
        let safety = at("pg_dump --format=custom --compress=0 -d shop");
        let create = at(
            "CREATE DATABASE \"dd_restore_a1b2c3d4\" TEMPLATE template0 ENCODING 'UTF8' LOCALE_PROVIDER 'libc'",
        );
        let owner = at("ALTER DATABASE \"dd_restore_a1b2c3d4\" OWNER TO \"shop\"");
        let load = at(
            "--network databases --user 999:999 --cap-drop ALL --security-opt no-new-privileges",
        );
        let gone = at("DROP DATABASE \"shop\" WITH (FORCE)");
        let rename = at("ALTER DATABASE \"dd_restore_a1b2c3d4\" RENAME TO \"shop\"");
        assert!(safety < create && create < owner && owner < load && load < gone && gone < rename);
        assert!(calls[load].contains("--env-file /run/coolify-dbhost/env.Xy12"));
        assert!(calls[load].ends_with(
            "restore host=managed-postgresql port=5432 user=shop dbname=dd_restore_a1b2c3d4 sslmode=verify-full sslrootcert=/ca.pem connect_timeout=10"
        ));
        assert!(
            calls[load - 1].contains(" dump --quiet p1 /managed-postgresql/shop"),
            "the dump is piped into the load"
        );
        assert!(
            !calls.iter().any(|c| c.contains(&"d".repeat(48))),
            "the password is never an argument"
        );
        let roles = h
            .stdin_of("docker exec -i -u postgres managed-postgresql psql -X -q -v ON_ERROR_STOP=0")
            .unwrap();
        assert!(roles.starts_with("SET log_statement = 'none';"));
        assert!(roles.contains("CREATE ROLE gone;"));
        assert!(!roles.contains("evil"));
        assert!(log.has(coolify_dbhost::jobs::Level::Warn, "role evil: refused"));
        assert_eq!(r.outcome().undo[0].item, "managed-postgresql/shop");
    }

    #[test]
    fn a_redis_restore_stores_the_present_data_restores_beside_it_and_swaps() {
        let h = Fake::default();
        let d = redis_dir("shop");
        h.file(BACKUP_KEY, &"ab".repeat(32))
            .file(SERVER_ID_FILE, "abc\n")
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .file(&format!("{d}/project.conf"), "MEMORY_MB=128\nCACHE=false\n")
            .file(&format!("{d}/password"), &"a".repeat(48))
            .file(&format!("{d}/admin_password"), &"b".repeat(48))
            .file(&format!("{d}/data"), "")
            .answer(RESTIC, 0, SUMMARY)
            .answer(&format!("ls -A {d}/data"), 0, "appendonlydir\n")
            .answer_inner(
                " snapshots --json",
                0,
                &snapshots(&[("m1", "/manifest.json"), ("r1", "/redis/shop")]),
            )
            .answer_inner(
                " dump --quiet m1 /manifest.json",
                0,
                &manifest(json!([{"item": "redis/shop", "kind": "redis", "project": "shop", "memory_mb": "128"}])),
            )
            .answer(
                "docker container inspect -f {{if not .State.Running}}stopped{{else if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}} redis-shop",
                0,
                "healthy\n",
            );
        let c = config("BACKUP_LOCAL_ENABLED=true\n");
        let log = Lines::default();
        let r = Restore::new(&h, &c, &log);
        r.run(&spec(json!({"item": "redis/shop"}))).unwrap();
        let stop = h.position("docker stop --timeout 60 redis-shop").unwrap();
        let calls = h.calls.lock().unwrap().clone();
        let safety = calls
            .iter()
            .position(|c| c.contains(&format!("--volume {d}/data:/redis/shop:ro")))
            .unwrap();
        let restore = calls
            .iter()
            .position(|c| c.contains("restore --quiet --target /target r1:/redis/shop"))
            .unwrap();
        let swap = h
            .position(&format!("mv -T -- {d}/data.restore {d}/data"))
            .unwrap();
        let start = h.position("docker start redis-shop").unwrap();
        assert!(stop < safety && safety < restore && restore < swap && swap < start);
        assert!(calls[restore].contains(&format!("--volume {d}/data.restore:/target")));
        assert_eq!(r.outcome().undo[0].item, "redis/shop");
        assert!(log.text().contains("ok Redis of shop restored"));
    }

    #[test]
    fn a_failed_redis_restore_keeps_the_data_and_starts_it_again() {
        let h = Fake::default();
        let d = redis_dir("shop");
        h.file(BACKUP_KEY, &"ab".repeat(32))
            .file(SERVER_ID_FILE, "abc\n")
            .file("/var/backups/coolify-dbhost/restic/config", "x")
            .file(&format!("{d}/project.conf"), "MEMORY_MB=128\nCACHE=false\n")
            .file(&format!("{d}/password"), &"a".repeat(48))
            .file(&format!("{d}/admin_password"), &"b".repeat(48))
            .answer(RESTIC, 0, SUMMARY)
            .answer_inner(
                " snapshots --json",
                0,
                &snapshots(&[("m1", "/manifest.json"), ("r1", "/redis/shop")]),
            )
            .answer_inner(
                " dump --quiet m1 /manifest.json",
                0,
                &manifest(json!([{"item": "redis/shop", "kind": "redis", "project": "shop"}])),
            )
            .answer_inner("restore --quiet --target /target", 1, "");
        let c = config("BACKUP_LOCAL_ENABLED=true\n");
        let log = Lines::default();
        let err = Restore::new(&h, &c, &log)
            .run(&spec(json!({"item": "redis/shop"})))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "the restore of redis/shop failed; the present data is unchanged"
        );
        assert!(!h.ran(&format!("mv -T -- {d}/data")));
        assert!(h.ran("docker start redis-shop"));
    }

    #[test]
    fn an_import_refuses_a_file_with_two_databases_and_removes_the_upload() {
        let h = mysql_host();
        let path = "/var/lib/coolify-dbhost/imports/0b4e0b1e-8d5c-4a39-9f44-3f1c6a2d7e10.upload";
        h.file(path, DUMP)
            .file(
                &format!("{MYSQL_PROJECTS}/shop/project.conf"),
                "TYPE=single\nDATABASE=shop\nUSERNAME=shop\nPREFIX=\n",
            )
            .file(&format!("{MYSQL_PROJECTS}/shop/password"), &"c".repeat(48))
            .answer("stat -c %s", 0, "512\n")
            .answer("od -An -tx1 -N2", 0, " 2d 2d\n")
            .answer("head -c 5", 0, "-- My")
            .answer(&format!("cat -- {path}"), 0, DUMP)
            .answer(
                "find /data/managed-mysql/projects",
                0,
                "/data/managed-mysql/projects/shop\n",
            );
        let c = config("BACKUP_LOCAL_ENABLED=true\nMANAGED_MYSQL_ENABLED=true\n");
        let log = Lines::default();
        let err = Restore::new(&h, &c, &log)
            .import(Engine::Mysql, "shop", path)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "the file holds 2 databases; export one database at a time"
        );
        assert!(h.content(path).is_none(), "the upload stayed");
        assert!(!sql(&h).contains("CREATE DATABASE"));
    }

    #[test]
    fn an_import_drops_the_gtid_set_and_the_statements_that_name_a_database() {
        let h = mysql_host();
        let path = "/var/lib/coolify-dbhost/imports/0b4e0b1e-8d5c-4a39-9f44-3f1c6a2d7e10.upload";
        let dump = "SET @@GLOBAL.GTID_PURGED=/*!80000 '+'*/ 'a:1-5,\nb:1-9';\nCREATE DATABASE `other`;\nUSE `other`;\nCREATE TABLE t (id int);\n";
        h.file(path, dump)
            .file(
                &format!("{MYSQL_PROJECTS}/shop/project.conf"),
                "TYPE=tenants\nDATABASE=shop\nUSERNAME=shop_admin\nPREFIX=shop_t_\n",
            )
            .file(&format!("{MYSQL_PROJECTS}/shop/password"), &"c".repeat(48))
            .answer("stat -c %s", 0, "512\n")
            .answer("od -An -tx1 -N2", 0, " 53 45\n")
            .answer("head -c 5", 0, "SET @")
            .answer(&format!("cat -- {path}"), 0, dump)
            .answer(
                "find /data/managed-mysql/projects",
                0,
                "/data/managed-mysql/projects/shop\n",
            )
            .answer("mktemp", 0, "/run/coolify-dbhost/env.Ab12Cd34\n");
        let c = config("BACKUP_LOCAL_ENABLED=true\nMANAGED_MYSQL_ENABLED=true\n");
        let log = Lines::default();
        Restore::new(&h, &c, &log)
            .import(Engine::Mysql, "shop_t_acme", path)
            .unwrap();
        // The file loads as the project's account over verified TLS, never as deployer_restore or root.
        let account = "docker run --rm -i --log-driver none --network databases -v /data/client/ca.pem:/ca.pem:ro --env-file /run/coolify-dbhost/env.Ab12Cd34 mysql:8.4 mysql --host=managed-mysql --user=shop_admin --ssl-mode=VERIFY_IDENTITY --ssl-ca=/ca.pem --default-character-set=utf8mb4 --binary-mode --max-allowed-packet=1G --database=shop_t_acme";
        let loaded = h.stdin_of(account).unwrap();
        assert_eq!(loaded, "CREATE TABLE t (id int);\n");
        assert!(!h.ran("docker exec -i managed-mysql mysql --defaults-extra-file=/run/mysql-clients/restore.cnf"));
        assert!(!sql(&h).contains("deployer_restore"));
        assert!(sql(&h).contains(
            "CREATE DATABASE `shop_t_acme` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
        ));
        assert!(
            log.text()
                .contains("ok shop_t_acme (project shop) imported")
        );
        assert!(h.content(path).is_none(), "the upload stayed");
    }

    #[test]
    fn an_import_into_postgresql_refuses_sql() {
        let h = Fake::default();
        let path = "/var/lib/coolify-dbhost/imports/0b4e0b1e-8d5c-4a39-9f44-3f1c6a2d7e10.upload";
        h.file(path, "CREATE TABLE t;\n")
            .answer(PG_HEALTH, 0, "healthy\n")
            .answer("stat -c %s", 0, "16\n")
            .answer("od -An -tx1 -N2", 0, " 43 52\n")
            .answer("head -c 5", 0, "CREAT");
        let c = config("MANAGED_POSTGRES_ENABLED=true\n");
        let log = Lines::default();
        let err = Restore::new(&h, &c, &log)
            .import(Engine::Postgresql, "shop", path)
            .unwrap_err();
        assert!(
            err.to_string()
                .starts_with("PostgreSQL imports a dump in the custom format")
        );
        assert!(h.content(path).is_none(), "the upload stayed");
    }

    #[test]
    fn an_export_writes_beside_and_renames_at_the_end() {
        let h = Fake::default();
        h.answer("df -PB1", 0, "F\n/dev/sda 1 1 99000000000 1% /\n")
            .answer("stat -c %s", 0, "2048\n")
            .answer("sha256sum", 0, "abcdef0123456789abcdef  /x\n");
        let c = config("MANAGED_MYSQL_ENABLED=true\n");
        let log = Lines::default();
        let v = Restore::new(&h, &c, &log)
            .export(Engine::Mysql, "shop", 4096)
            .unwrap();
        let file = v["file"].as_str().unwrap().to_owned();
        assert!(coolify_dbhost::restore::valid_export_file(&file), "{file}");
        assert_eq!(v["size"], 2048);
        let dump = h.position("docker exec managed-mysql mysqldump").unwrap();
        let calls = h.calls.lock().unwrap().clone();
        assert!(calls[dump].ends_with(" shop"));
        assert!(!calls[dump].contains("--databases"));
        assert!(calls[dump + 1].starts_with(
            "sh -c umask 077 && exec gzip -6 >\"$1\" sh /var/lib/coolify-dbhost/exports/shop-mysql-"
        ));
        assert!(h.ran(&format!(
            "mv -T -- {EXPORTS_DIR}/{file}.partial {EXPORTS_DIR}/{file}"
        )));
        assert!(log.text().contains("sha256 abcdef0123456789…"));
    }

    #[test]
    fn an_export_needs_room_for_the_database_and_a_gigabyte() {
        let h = Fake::default();
        h.answer("df -PB1", 0, "F\n/dev/sda 1 1 1073741824 1% /\n");
        let c = config("");
        let log = Lines::default();
        let err = Restore::new(&h, &c, &log)
            .export(Engine::Postgresql, "shop", 10)
            .unwrap_err();
        assert!(
            err.to_string()
                .ends_with("are free for exports, the database holds 10"),
            "{err}"
        );
        assert!(!h.ran("docker exec"));
    }

    #[test]
    fn a_restore_without_the_backup_key_is_refused() {
        let h = Fake::default();
        let c = config("BACKUP_LOCAL_ENABLED=true\n");
        let log = Lines::default();
        let err = Restore::new(&h, &c, &log)
            .run(&spec(json!({"item": "redis/shop"})))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "the backup key is missing: /etc/coolify-dbhost/backup.key"
        );
    }
}
