//! pgBackRest: physical backups of the managed PostgreSQL, its WAL archive, and recovery to a point in time. The rules
//! are in `coolify_dbhost::backup`.
//!
//! pgBackRest runs in the server container, or in a one-off container of the same image when the server does not run.
//! A recovery to a point in time for a check or an export runs in a scratch container that never archives WAL.

use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

use chrono::{Datelike as _, NaiveDateTime, Utc};
use coolify_dbhost::backup::{self as rules, BACKUP_KEY, PG_TIME_FORMAT, Window};
use coolify_dbhost::config::Config;
use coolify_dbhost::paths::NETWORK;
use coolify_dbhost::pgconf::STANZA;
use serde_json::{Value, json};

use crate::host::{Host, Output};
use crate::log::Sink;
use crate::postgresql::{CONTAINER, HOME, image, repo_dir};
use crate::restic::{Command, clip, last_line};
use crate::{docker, postgresql, settings};

/// `pgbackrest.conf` of the server, in the configuration mount.
pub fn conf_path() -> String {
    format!("{HOME}/pgbackrest/pgbackrest.conf")
}

/// The data directory inside the container.
pub fn data_dir(c: &Config) -> String {
    format!("/var/lib/postgresql/{}/docker", c.get("POSTGRES_VERSION"))
}

/// The backup key while backups are on: pgBackRest encrypts both repositories with it.
fn key(h: &dyn Host, c: &Config) -> io::Result<Option<String>> {
    if !c.backups_enabled() {
        return Ok(None);
    }
    let key = h
        .read_file(BACKUP_KEY)
        .map_err(|_| io::Error::other(format!("the backup key {BACKUP_KEY} is missing")))?;
    let key = key.trim_end_matches('\n');
    if !rules::valid_key(key) {
        return Err(io::Error::other(format!(
            "the backup key {BACKUP_KEY} is not usable"
        )));
    }
    Ok(Some(key.to_owned()))
}

/// The server's `pgbackrest.conf` for the backup targets, with `pg1_path` as the data directory.
pub fn render_conf(h: &dyn Host, c: &Config, pg1_path: &str) -> io::Result<String> {
    let key = key(h, c)?;
    Ok(rules::pgbackrest_conf(
        c,
        key.as_deref(),
        settings::facts(h).disk_gb,
        pg1_path,
    ))
}

/// Writes the server's `pgbackrest.conf` (mode 0400, owner 999). Returns whether it changed.
pub fn write_conf(h: &dyn Host, c: &Config) -> io::Result<bool> {
    let path = conf_path();
    let changed = h.write_if_changed(&path, 0o400, &render_conf(h, c, &data_dir(c))?)?;
    h.must("chown", &["999:999", &path])?;
    Ok(changed)
}

fn running(h: &dyn Host) -> bool {
    !matches!(docker::health(h, CONTAINER).as_str(), "stopped" | "missing")
}

fn healthy(h: &dyn Host) -> bool {
    docker::health(h, CONTAINER) == "healthy"
}

/// Runs pgBackRest as user postgres in a container of the server image with the data directory, the pgBackRest
/// configuration and the repository, for when the server itself does not run.
fn oneoff(h: &dyn Host, c: &Config, network: &str, args: &[&str]) -> io::Result<Output> {
    oneoff_with(h, c, network, "pgbackrest", args)
}

/// [`oneoff`] with another entrypoint of the image.
fn oneoff_with(
    h: &dyn Host,
    c: &Config,
    network: &str,
    entrypoint: &str,
    args: &[&str],
) -> io::Result<Output> {
    let mounts = [
        format!("{HOME}/data:/var/lib/postgresql"),
        format!("{HOME}/pgbackrest:/etc/pgbackrest:ro"),
        format!("{HOME}/spool:/var/spool/pgbackrest"),
        format!("{HOME}/logs/pgbackrest:/var/log/pgbackrest"),
        format!("{}:/var/lib/pgbackrest", repo_dir(c)),
    ];
    let image = image(c);
    let mut argv: Vec<&str> = vec![
        "run",
        "--rm",
        "--network",
        network,
        "--user",
        "999:999",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--log-driver",
        "none",
    ];
    for m in &mounts {
        argv.push("-v");
        argv.push(m);
    }
    argv.extend(["--entrypoint", entrypoint, &image]);
    argv.extend_from_slice(args);
    h.run("docker", &argv, None)
}

/// Runs `pgbackrest --stanza=main` with these arguments, in the server container or, when it does not run, in a one-off
/// one.
pub fn pgbr(h: &dyn Host, c: &Config, args: &[&str]) -> io::Result<Output> {
    let stanza = format!("--stanza={STANZA}");
    let mut full = vec![stanza.as_str()];
    full.extend_from_slice(args);
    if running(h) {
        let mut argv = vec!["exec", "-u", "postgres", CONTAINER, "pgbackrest"];
        argv.extend_from_slice(&full);
        h.run("docker", &argv, None)
    } else {
        oneoff(h, c, if c.s3_enabled() { NETWORK } else { "none" }, &full)
    }
}

/// The last three lines of a pgBackRest failure, on one line.
fn tail3(out: &Output) -> String {
    let text = format!("{}\n{}", out.stdout, out.stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines[lines.len().saturating_sub(3)..].join(" ")
}

/// A repository of another cluster: pgBackRest refuses it, and so does this agent.
fn other_cluster(out: &Output) -> bool {
    let text = format!("{}{}", out.stdout, out.stderr).to_lowercase();
    ["system-id", "do not match", "does not match"]
        .iter()
        .any(|p| text.contains(p))
}

/// The `archive_command` the server must have taken over.
pub fn archive_command(c: &Config) -> String {
    if c.backups_enabled() {
        format!("pgbackrest --stanza={STANZA} archive-push %p")
    } else {
        "/bin/true".to_owned()
    }
}

/// Sets up the WAL archive: `postgresql.conf` and `pgbackrest.conf` for the backup targets, a reload, the stanza in
/// every new repository, and `pgbackrest check` as the proof that WAL arrives. Idempotent. A repository of another
/// cluster is never overwritten.
pub fn configure_archiving(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<()> {
    if !c.postgres_enabled() {
        return Ok(());
    }
    if c.backups_enabled() {
        if c.local_enabled() {
            h.create_dir(&repo_dir(c), 0o750)?;
            h.must("chown", &["999:999", &repo_dir(c)])?;
        }
        crate::restic::Restic::new(h, c, log).ensure_key()?;
    }
    let changed = postgresql::write_server_configs(h, c, &settings::facts(h))?;
    if !running(h) {
        return Err(io::Error::other(format!("{CONTAINER} is not running")));
    }
    if changed {
        postgresql::reload(h, log)?;
    }
    let now = postgresql::query(h, "postgres", "SHOW archive_command")?;
    if now.trim() != archive_command(c) {
        return Err(io::Error::other(
            "the server did not take over the new archive_command",
        ));
    }
    if !c.backups_enabled() {
        log.info("no backup target: WAL is not archived, there is no point-in-time recovery")?;
        return Ok(());
    }
    let out = pgbr(h, c, &["--log-level-console=warn", "stanza-create"])?;
    if !out.ok() {
        if other_cluster(&out) {
            return Err(io::Error::other(format!(
                "the backup repository holds another PostgreSQL cluster (different system identifier). Restore it or move the repository aside; it is never overwritten. {}",
                tail3(&out)
            )));
        }
        return Err(io::Error::other(format!(
            "pgBackRest stanza-create failed: {}",
            tail3(&out)
        )));
    }
    let out = pgbr(h, c, &["--log-level-console=warn", "check"])?;
    if !out.ok() {
        if other_cluster(&out) {
            return Err(io::Error::other(format!(
                "the backup repository holds another PostgreSQL cluster (different system identifier): {}",
                tail3(&out)
            )));
        }
        return Err(io::Error::other(format!(
            "pgBackRest check failed, WAL does not reach the backup target: {}",
            tail3(&out)
        )));
    }
    log.ok(&format!(
        "WAL archive: {}, pgBackRest check passed",
        c.backup_targets()
    ))
}

/// The physical backup: in every repository a full backup on `POSTGRES_FULL_BACKUP_WEEKDAY` or when it holds none yet,
/// a differential one otherwise. False when one failed.
pub fn backup_physical(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<bool> {
    if !c.backups_enabled() {
        return Ok(true);
    }
    let weekday = Utc::now().weekday().number_from_monday().to_string();
    let mut passed = true;
    for repo in rules::pgbackrest_repos(c) {
        let flag = format!("--repo={repo}");
        let kind = if weekday == c.get("POSTGRES_FULL_BACKUP_WEEKDAY") {
            "full"
        } else {
            let info = pgbr(h, c, &[&flag, "info", "--output=json"])?;
            let parsed = serde_json::from_str::<Value>(info.stdout.trim()).ok();
            match parsed {
                Some(v) if info.ok() => {
                    if rules::full_backups(&v) == 0 {
                        "full"
                    } else {
                        "diff"
                    }
                }
                _ => {
                    log.error(&format!("pgBackRest repo{repo}: info failed"))?;
                    passed = false;
                    continue;
                }
            }
        };
        let kind_flag = format!("--type={kind}");
        let out = pgbr(h, c, &[&flag, &kind_flag, "backup"])?;
        if out.ok() {
            log.ok(&format!("pgBackRest repo{repo}: {kind} backup"))?;
        } else {
            log.error(&format!(
                "pgBackRest repo{repo}: {kind} backup failed: {}",
                tail3(&out)
            ))?;
            passed = false;
        }
    }
    Ok(passed)
}

fn repo_ls(h: &dyn Host, c: &Config, repo: u8, path: &str) -> Option<Value> {
    let flag = format!("--repo={repo}");
    let out = pgbr(h, c, &[&flag, "--output=json", "repo-ls", path]).ok()?;
    if !out.ok() {
        return None;
    }
    serde_json::from_str(out.stdout.trim()).ok()
}

/// The end of a repository's WAL archive: the upload of the newest WAL segment, less a second; none when the archive is
/// empty. Needs no running server (disaster recovery).
fn archive_end(h: &dyn Host, c: &Config, repo: u8) -> Option<String> {
    let base = format!("archive/{STANZA}");
    let id = rules::archive_id(&repo_ls(h, c, repo, &base)?)?;
    let dir = rules::timeline_dir(&repo_ls(h, c, repo, &format!("{base}/{id}"))?)?;
    rules::segment_end(&repo_ls(h, c, repo, &format!("{base}/{id}/{dir}"))?)
}

/// The window of a recovery to a point in time of each repository that holds a backup, UTC.
pub fn window(h: &dyn Host, c: &Config) -> Vec<Window> {
    let repos = rules::pgbackrest_repos(c);
    if repos.is_empty() {
        return Vec::new();
    }
    let info = pgbr(h, c, &["--output=json", "info"])
        .ok()
        .filter(Output::ok)
        .and_then(|o| serde_json::from_str::<Value>(o.stdout.trim()).ok())
        .filter(Value::is_array)
        .unwrap_or_else(|| json!([]));
    let (mut wal, mut at) = (String::new(), String::new());
    if healthy(h) {
        let row = postgresql::query(
            h,
            "postgres",
            "SELECT coalesce(last_archived_wal, ''), coalesce(to_char((last_archived_time - interval '1 second') AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS'), '') FROM pg_stat_archiver",
        )
        .unwrap_or_default();
        let mut cols = row.split('\t');
        wal = cols.next().unwrap_or_default().trim().to_owned();
        at = cols.next().unwrap_or_default().trim().to_owned();
        if !rules::valid_wal(&wal) {
            wal.clear();
        }
    }
    let mut ends = BTreeMap::new();
    if wal.is_empty() {
        for &repo in &repos {
            if let Some(end) = archive_end(h, c, repo) {
                ends.insert(repo, end);
            }
        }
    }
    rules::pg_window(&info, &repos, &wal, &at, &ends)
}

/// The repository number of `server` or `s3`; none chooses S3 when it is on, else this server.
pub fn repo_number(c: &Config, name: Option<&str>) -> io::Result<u8> {
    let name = name.unwrap_or(if c.s3_enabled() { "s3" } else { "server" });
    match name {
        "server" if c.local_enabled() => Ok(1),
        "server" => Err(io::Error::other(
            "there are no backups on this server (BACKUP_LOCAL_ENABLED=false)",
        )),
        "s3" if c.s3_enabled() => Ok(2),
        "s3" => Err(io::Error::other(
            "S3 backups are off (BACKUP_S3_ENABLED=false)",
        )),
        other => Err(io::Error::other(format!(
            "unknown backup target '{other}': server or s3"
        ))),
    }
}

fn repo_name(repo: u8) -> &'static str {
    if repo == 1 { "server" } else { "s3" }
}

/// Seals the WAL archive: a commit, a WAL switch, and a wait until the archiver reports that segment archived, so a
/// recovery to any earlier time finds a commit after its target. Returns the seal time, if any.
pub fn seal_archive(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<Option<String>> {
    if !c.backups_enabled() || !healthy(h) {
        return Ok(None);
    }
    let sealed = Utc::now().format(PG_TIME_FORMAT).to_string();
    let segment = postgresql::query(h, "postgres", "SELECT pg_current_xact_id()")
        .and_then(|_| postgresql::query(h, "postgres", "SELECT pg_walfile_name(pg_switch_wal())"));
    let Ok(segment) = segment.map(|s| s.trim().to_owned()) else {
        log.warn("the newest WAL could not be switched; the recovery window may end earlier")?;
        return Ok(Some(sealed));
    };
    for _ in 0..300 {
        let last = postgresql::query(
            h,
            "postgres",
            "SELECT coalesce(last_archived_wal, '') FROM pg_stat_archiver",
        )
        .unwrap_or_default();
        let last = last.trim();
        // Segment names sort by timeline and position; a history file name is shorter and never counts.
        if last.len() == 24 && last >= segment.as_str() {
            return Ok(Some(sealed));
        }
        h.sleep(Duration::from_secs(1));
    }
    log.warn(&format!(
        "the WAL segment {segment} was not archived within 5 minutes; the recovery window may end earlier"
    ))?;
    Ok(Some(sealed))
}

/// Checks that `target` is inside the recovery window of the repository, and before the seal time.
pub fn check_window(
    h: &dyn Host,
    c: &Config,
    repo: u8,
    target: &str,
    sealed: Option<&str>,
) -> io::Result<()> {
    let name = repo_name(repo);
    let w = window(h, c)
        .into_iter()
        .find(|w| w.repo.as_str() == name)
        .ok_or_else(|| {
            io::Error::other(format!(
                "there is no physical backup of PostgreSQL in the backup target {name}"
            ))
        })?;
    if target < w.from.as_str() || target > w.to.as_str() {
        return Err(io::Error::other(format!(
            "{target} UTC is outside the recovery window of {name}: {} to {} UTC",
            w.from, w.to
        )));
    }
    if sealed.is_some_and(|s| target >= s) {
        return Err(io::Error::other(format!("{target} UTC is not in the past")));
    }
    Ok(())
}

/// The scratch server: socket only, no archiving, a small memory footprint. It must never push WAL to the archive.
pub const SCRATCH_CONF: &str = "listen_addresses = ''
unix_socket_directories = '/scratch/run'
hba_file = '/scratch/pg_hba.conf'
archive_mode = off
archive_command = ''
hot_standby = off
max_connections = 10
max_wal_senders = 0
shared_buffers = 128MB
maintenance_work_mem = 64MB
ssl = off
fsync = off
synchronous_commit = off
jit = off
logging_collector = off
log_destination = 'stderr'
timezone = 'UTC'";

/// Runs in the scratch container as postgres: restore one database, recover, wait for the promotion, dump to stdout.
/// Its arguments are the database, the target time and the repository, all checked before.
pub const SCRATCH_SCRIPT: &str = r#"set -euo pipefail
db=$1 target=$2 repo=$3
cfg=/scratch/pgbackrest.conf
mkdir -m 0700 /scratch/data /scratch/run
restore=(pgbackrest --config="$cfg" --stanza=main --repo="$repo" --pg1-path=/scratch/data --type=time --target="${target}+00"
  --target-action=promote --archive-mode=off --log-level-console=warn)
rc=0
"${restore[@]}" --db-include="$db" restore >&2 || rc=$?
# 80: the backup does not know the database. It was created after the backup, so the WAL brings it, and the rest of the
# server is needed as well.
if [ "$rc" = 80 ]; then
  echo "$db is younger than the backup: the whole server is restored beside it" >&2
  rm -rf /scratch/data && mkdir -m 0700 /scratch/data
  "${restore[@]}" restore >&2
elif [ "$rc" != 0 ]; then
  exit "$rc"
fi
postgres -D /scratch/data -c config_file=/scratch/postgresql.conf \
  -c "restore_command=pgbackrest --config=$cfg --stanza=main --repo=$repo --pg1-path=/scratch/data archive-get %f \"%p\"" >/scratch/postgres.log 2>&1 &
pid=$!
until pg_isready -q -h /scratch/run; do
  if ! kill -0 "$pid" 2>/dev/null; then
    echo "the recovery failed:" >&2
    grep -E "FATAL|ERROR|recovery" /scratch/postgres.log | tail -n 8 >&2
    exit 3
  fi
  sleep 1
done
[ "$(psql -X -A -t -h /scratch/run -U postgres -d postgres -c "SELECT pg_is_in_recovery()")" = f ] || { echo "the recovered server was not promoted" >&2; exit 4; }
pg_dump -h /scratch/run -U postgres --format=custom --compress=0 -d "$db"
pg_ctl -D /scratch/data -m immediate stop >/dev/null"#;

/// A database name a point-in-time dump takes.
pub fn valid_database(db: &str) -> bool {
    (1..=63).contains(&db.len())
        && db
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_$-".contains(&b))
}

/// Removes the scratch container and its directory, however the dump ended.
struct Scratch<'a> {
    h: &'a dyn Host,
    name: String,
    dir: String,
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        let _ = self.h.run("docker", &["rm", "-f", &self.name], None);
        if self.dir.starts_with(&format!("{HOME}/scratch/")) {
            let _ = self.h.run("rm", &["-rf", "--", &self.dir], None);
        }
    }
}

/// A dump (`pg_dump -Fc`) of the database as it was at the UTC time `target`, from `repo` or the preferred repository,
/// streamed into `consumer`. Returns the outputs of the scratch container and of the consumer.
pub fn pitr_dump(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    db: &str,
    target: &str,
    repo: Option<&str>,
    consumer: Command<'_>,
) -> io::Result<(Output, Output)> {
    if !valid_database(db) {
        return Err(io::Error::other(format!("'{db}' is not a database name")));
    }
    if !rules::valid_pg_time(target) {
        return Err(io::Error::other(
            "the time must be 'YYYY-MM-DD HH:MM:SS' (UTC)",
        ));
    }
    let repo = repo_number(c, repo)?;
    let sealed = seal_archive(h, log, c)?;
    check_window(h, c, repo, target, sealed.as_deref())?;
    let name = format!("coolify-dbhost-pitr-{}", crate::mysql::random_hex(h, 4)?);
    h.create_dir(&format!("{HOME}/scratch"), 0o700)?;
    let dir = format!("{HOME}/scratch/{name}");
    let _scratch = Scratch {
        h,
        name: name.clone(),
        dir: dir.clone(),
    };
    h.create_dir(&dir, 0o700)?;
    h.must("chown", &["999:999", &dir])?;
    let files = [
        (
            "pgbackrest.conf",
            render_conf(h, c, "/scratch/data")?,
            0o400,
        ),
        ("postgresql.conf", SCRATCH_CONF.to_owned(), 0o444),
        ("pg_hba.conf", "local all postgres trust".to_owned(), 0o444),
    ];
    for (file, content, mode) in &files {
        let path = format!("{dir}/{file}");
        h.write_if_changed(&path, *mode, content)?;
        h.must("chown", &["999:999", &path])?;
    }
    log.info(&format!(
        "recovering {db} to {target} UTC from {}",
        if repo == 1 { "this server" } else { "S3" }
    ))?;
    let network = if repo == 2 { NETWORK } else { "none" };
    let scratch_mount = format!("{dir}:/scratch");
    let repo_mount = format!("{}:/var/lib/pgbackrest:ro", repo_dir(c));
    let image = image(c);
    let repo_arg = repo.to_string();
    let mut argv: Vec<&str> = vec![
        "run",
        "--rm",
        "--name",
        &name,
        "--network",
        network,
        "--user",
        "999:999",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--log-driver",
        "none",
        "--shm-size",
        "256m",
        "--cpu-shares",
        "256",
        "--oom-score-adj",
        "500",
        "-v",
        &scratch_mount,
    ];
    if repo == 1 {
        argv.extend(["-v", &repo_mount]);
    }
    argv.extend([
        "--entrypoint",
        "bash",
        &image,
        "-c",
        SCRATCH_SCRIPT,
        "scratch",
        db,
        target,
        &repo_arg,
    ]);
    h.pipe(("docker", &argv), consumer)
}

/// Tests a recovery to a point in time: a real recovery of one database to ten minutes ago, in a scratch container.
/// Soon after the first backup the window is shorter, and a database younger than the target is left out.
pub fn test_pitr(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<()> {
    let preferred = rules::preferred(c);
    let from = window(h, c)
        .into_iter()
        .find(|w| w.repo == preferred)
        .map(|w| w.from);
    let now = Utc::now();
    let mut target = (now - chrono::Duration::minutes(10))
        .format(PG_TIME_FORMAT)
        .to_string();
    if let Some(from) = &from
        && target.as_str() < from.as_str()
        && let Ok(t) = NaiveDateTime::parse_from_str(from, PG_TIME_FORMAT)
    {
        target = (t + chrono::Duration::seconds(5))
            .format(PG_TIME_FORMAT)
            .to_string();
    }
    let latest = (now - chrono::Duration::seconds(5))
        .format(PG_TIME_FORMAT)
        .to_string();
    if from.is_none() || target >= latest {
        return log.info("PostgreSQL has no recovery window to test yet");
    }
    let names = postgresql::query(
        h,
        "postgres",
        &format!(
            "SELECT datname FROM pg_database WHERE NOT datistemplate AND datallowconn AND datname <> 'postgres' AND (pg_stat_file('base/' || oid || '/PG_VERSION')).modification < '{target}+00'"
        ),
    )?;
    let names: Vec<&str> = names
        .lines()
        .map(str::trim)
        .filter(|l| valid_database(l))
        .collect();
    let Some(db) = pick(h, &names) else {
        return log.info(&format!(
            "PostgreSQL has no database that is older than {target} UTC"
        ));
    };
    let image = image(c);
    let (made, listed) = pitr_dump(
        h,
        log,
        c,
        db,
        &target,
        None,
        (
            "docker",
            &[
                "run",
                "--rm",
                "-i",
                "--network",
                "none",
                "--entrypoint",
                "pg_restore",
                &image,
                "--list",
            ],
        ),
    )?;
    if !made.ok() || !listed.ok() {
        let why = if made.ok() {
            last_line(&listed.stderr)
        } else {
            last_line(&made.stderr)
        };
        return Err(io::Error::other(format!(
            "the recovery of {db} to {target} UTC failed: {}",
            clip(&why, 200)
        )));
    }
    let tables = listed
        .stdout
        .lines()
        .filter(|l| l.contains(" TABLE "))
        .count();
    log.ok(&format!(
        "PostgreSQL {db} recovered to {target} UTC: {tables} table(s)"
    ))
}

/// Whether the archive ends before `target`, so its end is the state at that time.
fn after_archive(h: &dyn Host, c: &Config, repo: u8, target: &str) -> bool {
    archive_end(h, c, repo).is_some_and(|end| end.as_str() < target)
}

/// Waits up to `limit` seconds until the server recovers and leaves recovery; a crash or a restart ends the wait at
/// once.
fn wait_promoted(h: &dyn Host, log: &dyn Sink, limit: u64) -> io::Result<bool> {
    let inspect = |f: &str| {
        h.run(
            "docker",
            &["container", "inspect", "-f", f, CONTAINER],
            None,
        )
        .ok()
        .filter(Output::ok)
        .map(|o| o.stdout.trim().to_owned())
    };
    let restarts = inspect("{{.RestartCount}}").unwrap_or_default();
    let mut waited = 0;
    while waited < limit {
        let state =
            inspect("{{.State.Status}} {{.RestartCount}}").unwrap_or_else(|| "missing 0".into());
        if state != format!("running {restarts}") {
            log.error("PostgreSQL stopped during the recovery:")?;
            let tail = h
                .run("docker", &["logs", "--tail", "15", CONTAINER], None)
                .map(|o| format!("{}{}", o.stdout, o.stderr))
                .unwrap_or_default();
            for line in tail.lines().filter(|l| {
                ["FATAL", "PANIC", "ERROR", "recovery"]
                    .iter()
                    .any(|w| l.contains(w))
            }) {
                log.error(line)?;
            }
            return Ok(false);
        }
        // hot_standby is off: the server accepts no connection before the recovery has ended.
        if postgresql::query(h, "postgres", "SELECT pg_is_in_recovery()")
            .is_ok_and(|v| v.trim() == "f")
        {
            return Ok(true);
        }
        if waited > 0 && waited % 60 == 0 {
            log.info(&format!("replaying WAL ({} min)", waited / 60))?;
        }
        h.sleep(Duration::from_secs(2));
        waited += 2;
    }
    log.error(&format!("the recovery did not finish within {limit}s"))?;
    Ok(false)
}

/// The data directory of the server on the host.
fn host_data() -> String {
    format!("{HOME}/data")
}

/// What a whole-cluster recovery moved aside, and how far it got: [`pitr_cluster`] puts it back when it fails.
struct Aside<'a> {
    h: &'a dyn Host,
    log: &'a dyn Sink,
    c: &'a Config,
    aside: String,
    failed: String,
    moved: bool,
    done: bool,
}

impl Aside<'_> {
    /// Undoes a failed recovery, once: the failed data directory goes, and the previous one comes back and starts
    /// again; without a previous one, an empty data directory remains.
    fn rollback(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        let h = self.h;
        let _ = self
            .log
            .error("the recovery failed; the previous data directory is put back");
        let _ = h.run("docker", &["stop", "--timeout", "120", CONTAINER], None);
        let data = host_data();
        if h.exists(&data) {
            let _ = h.run("mv", &["--", &data, &self.failed], None);
        }
        if self.moved {
            let _ = h.run("mv", &["--", &self.aside, &data], None);
        } else {
            let _ = h.run(
                "install",
                &["-d", "-m", "0700", "-o", "999", "-g", "999", &data],
                None,
            );
        }
        if self.failed.starts_with(&format!("{HOME}/data.failed-")) {
            let _ = h.run("rm", &["-rf", "--", &self.failed], None);
        }
        if self.moved {
            let started = if docker::exists(h, CONTAINER) {
                h.succeeds("docker", &["start", CONTAINER])
            } else {
                postgresql::up(h, self.c).is_ok()
            };
            if !started || docker::wait_healthy(h, self.log, CONTAINER, 900).is_err() {
                let _ = self.log.error(&format!(
                    "the previous server did not become healthy either; see docker logs {CONTAINER}"
                ));
            }
        }
    }
}

impl Drop for Aside<'_> {
    fn drop(&mut self) {
        self.rollback();
    }
}

/// Recovers the whole server to the UTC time `target`, or to the latest, in place. The previous data directory stays as
/// `data.before-STAMP` (returned) for an instant undo; a failure puts it back. Without a server and data (a new server)
/// this is the disaster recovery.
///
/// The server continues on a new timeline. A later recovery to a time between the target of this one and the moment
/// it ran may pick a backup of the abandoned branch; PostgreSQL then stops with "not a child of this server's
/// history" and the previous data is put back. A physical backup right after this (the restore takes one) avoids it.
pub fn pitr_cluster(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    target: &str,
    repo: Option<&str>,
) -> io::Result<Option<String>> {
    let latest = target == "latest";
    if !latest && !rules::valid_pg_time(target) {
        return Err(io::Error::other(
            "the time must be 'YYYY-MM-DD HH:MM:SS' (UTC) or latest",
        ));
    }
    let repo = repo_number(c, repo)?;
    let network = if repo == 2 { NETWORK } else { "none" };
    if !h.exists(&format!("{HOME}/compose.yaml")) || !h.exists(&conf_path()) {
        return Err(io::Error::other(
            "PostgreSQL is not set up here: run the PostgreSQL component first",
        ));
    }
    if !h.succeeds("docker", &["image", "inspect", &image(c)]) {
        return Err(io::Error::other(format!(
            "the image {} is missing: run the PostgreSQL component first",
            image(c)
        )));
    }
    // Commits in the segment that is being written exist only in the running server: they are archived before it stops.
    let sealed = seal_archive(h, log, c)?;
    let target_arg = format!("--target={target}+00");
    let args: Vec<&str> = if latest {
        if !window(h, c)
            .iter()
            .any(|w| w.repo.as_str() == repo_name(repo))
        {
            return Err(io::Error::other(
                "there is no physical backup of PostgreSQL in that backup target",
            ));
        }
        vec!["--type=default"]
    } else if !running(h) && after_archive(h, c, repo, target) {
        // Without a server (disaster recovery) nothing is newer than the archive: its end is the state at that time.
        log.info(&format!(
            "the archive ends before {target} UTC; its newest state is the state at that time"
        ))?;
        vec!["--type=default"]
    } else {
        check_window(h, c, repo, target, sealed.as_deref())?;
        vec!["--type=time", &target_arg, "--target-action=promote"]
    };
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let data = host_data();
    let mut aside = Aside {
        h,
        log,
        c,
        aside: format!("{HOME}/data.before-{stamp}"),
        failed: format!("{HOME}/data.failed-{stamp}"),
        moved: false,
        done: false,
    };
    if docker::exists(h, CONTAINER) {
        log.info("stopping PostgreSQL")?;
        if !h.succeeds("docker", &["stop", "--timeout", "300", CONTAINER]) {
            aside.done = true;
            return Err(io::Error::other(format!(
                "PostgreSQL could not be stopped; nothing was changed: docker start {CONTAINER}"
            )));
        }
    }
    let has_files = h
        .run("ls", &["-A", &data], None)
        .is_ok_and(|o| o.ok() && !o.stdout.trim().is_empty());
    if has_files {
        if !h.succeeds("mv", &["--", &data, &aside.aside]) {
            aside.done = true;
            let _ = h.run("docker", &["start", CONTAINER], None);
            return Err(io::Error::other(
                "the data directory could not be moved aside; nothing was changed",
            ));
        }
        // mv keeps the old time stamp; the maintenance window removes copies by age, counted from now.
        let _ = h.run("touch", &["--", &aside.aside], None);
        aside.moved = true;
        log.ok(&format!(
            "the previous data directory is kept as {}",
            aside.aside
        ))?;
    } else {
        let _ = h.run("rm", &["-rf", "--", &data], None);
    }
    h.must(
        "install",
        &["-d", "-m", "0700", "-o", "999", "-g", "999", &data],
    )?;
    log.info(&format!(
        "restoring the physical backup ({}) up to {}",
        if repo == 1 { "this server" } else { "S3" },
        if latest {
            "the end of the archive".to_owned()
        } else {
            format!("{target} UTC")
        }
    ))?;
    let repo_arg = format!("--repo={repo}");
    let pg_data = data_dir(c);
    let mut script: Vec<&str> = vec![
        "bash",
        "-c",
        "mkdir -p -m 0700 \"$1\" && exec pgbackrest --stanza=main --log-level-console=warn \"${@:2}\" restore",
        "restore",
        &pg_data,
        &repo_arg,
    ];
    script.extend(args.iter().copied());
    let out = oneoff_with(h, c, network, "bash", &script[1..])?;
    if !out.ok() {
        log.error(&format!("pgBackRest: {}", clip(&tail3(&out), 300)))?;
        return Err(io::Error::other(
            "the physical backup could not be restored",
        ));
    }
    let started = if docker::exists(h, CONTAINER) {
        h.succeeds("docker", &["start", CONTAINER])
    } else {
        postgresql::up(h, c).is_ok()
    };
    if !started || !wait_promoted(h, log, 43_200)? {
        return Err(io::Error::other("PostgreSQL did not recover"));
    }
    docker::wait_healthy(h, log, CONTAINER, 900)?;
    aside.done = true;
    // The server continues on a new timeline; check proves that its WAL reaches the archive.
    if !pgbr(h, c, &["--log-level-console=error", "check"]).is_ok_and(|o| o.ok()) {
        log.warn("pgBackRest check failed after the recovery; check the backups")?;
    }
    log.ok(&format!(
        "PostgreSQL recovered to {}",
        if latest {
            "the end of the archive".to_owned()
        } else {
            format!("{target} UTC")
        }
    ))?;
    if aside.moved {
        log.info(&format!(
            "undo: stop {CONTAINER}, replace {data} by {}, start it; delete {} when no longer needed",
            aside.aside, aside.aside
        ))?;
        return Ok(Some(aside.aside.clone()));
    }
    Ok(None)
}

/// One of the items, picked at random; `None` when there are none.
pub fn pick<'a>(h: &dyn Host, items: &[&'a str]) -> Option<&'a str> {
    if items.is_empty() {
        return None;
    }
    let n = crate::mysql::random_hex(h, 4)
        .ok()
        .and_then(|v| usize::from_str_radix(&v, 16).ok())
        .unwrap_or(0);
    items.get(n % items.len()).copied()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::config::{HostEnv, HostFacts};

    const HEALTH: &str = "docker container inspect -f {{if not .State.Running}}stopped{{else if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}} managed-postgresql";
    const EXEC: &str = "docker exec -u postgres managed-postgresql pgbackrest --stanza=main";

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(
            &HostEnv::parse(&format!("MANAGED_POSTGRES_ENABLED=true\n{text}")).unwrap(),
            &facts,
        )
    }

    #[test]
    fn pgbackrest_runs_in_the_server_or_in_a_one_off_container() {
        let c = config("BACKUP_LOCAL_ENABLED=true\n");
        let up = Fake::default();
        up.answer(HEALTH, 0, "healthy\n");
        pgbr(&up, &c, &["check"]).unwrap();
        assert!(up.ran(&format!("{EXEC} check")));
        let down = Fake::default();
        down.answer(HEALTH, 0, "stopped\n");
        pgbr(&down, &c, &["info"]).unwrap();
        assert!(down.ran("docker run --rm --network none --user 999:999 --cap-drop ALL"));
        assert!(down.ran("docker run --rm --network none --user 999:999 --cap-drop ALL --security-opt no-new-privileges --log-driver none -v /data/managed-postgresql/data:/var/lib/postgresql"));
        let s3 = config("BACKUP_S3_ENABLED=true\n");
        pgbr(&down, &s3, &["info"]).unwrap();
        assert!(down.ran("docker run --rm --network databases "));
    }

    #[test]
    fn a_repository_of_another_cluster_is_never_overwritten() {
        let c = config("BACKUP_LOCAL_ENABLED=true\n");
        let h = Fake::default();
        let psql = "docker exec -e PGOPTIONS=-c search_path=pg_catalog,pg_temp -u postgres managed-postgresql psql -X -q -A -t -F \t -v ON_ERROR_STOP=1 -d postgres -c ";
        h.file(BACKUP_KEY, &"ab".repeat(32))
            .answer(HEALTH, 0, "healthy\n")
            .answer(&format!("{psql}SELECT count(*)"), 0, "0\n")
            .answer(
                "docker exec -e PGOPTIONS=-c search_path=pg_catalog,pg_temp -u postgres managed-postgresql psql -X -q -A -t -F \t -v ON_ERROR_STOP=1 -d postgres -c SHOW archive_command",
                0,
                "pgbackrest --stanza=main archive-push %p\n",
            )
            .fail(
                &format!("{EXEC} --log-level-console=warn stanza-create"),
                "ERROR: [028]: backup and archive info files exist but do not match the database\nHINT: is this the correct stanza?",
            );
        let log = Lines::default();
        let err = configure_archiving(&h, &log, &c).unwrap_err().to_string();
        assert!(
            err.starts_with("the backup repository holds another PostgreSQL cluster"),
            "{err}"
        );
        assert!(!h.ran(&format!("{EXEC} --log-level-console=warn check")));
        assert_eq!(h.mode(&conf_path()), Some(0o400));
        assert!(
            h.content(&conf_path())
                .unwrap()
                .contains(&format!("repo1-cipher-pass={}", "ab".repeat(32)))
        );
    }

    #[test]
    fn a_full_backup_comes_first_then_differential_ones() {
        // Never the full-backup day: 8 is no weekday.
        let c = config(
            "BACKUP_LOCAL_ENABLED=true\nBACKUP_S3_ENABLED=true\nPOSTGRES_FULL_BACKUP_WEEKDAY=8\n",
        );
        let h = Fake::default();
        h.answer(HEALTH, 0, "healthy\n")
            .answer(&format!("{EXEC} --repo=1 info"), 0, r#"[{"backup":[]}]"#)
            .answer(
                &format!("{EXEC} --repo=2 info"),
                0,
                r#"[{"backup":[{"type":"full"}]}]"#,
            )
            .fail(
                &format!("{EXEC} --repo=2 --type=diff backup"),
                "ERROR: [039]: S3 unreachable",
            );
        let log = Lines::default();
        assert!(!backup_physical(&h, &log, &c).unwrap());
        assert!(h.ran(&format!("{EXEC} --repo=1 --type=full backup")));
        assert!(log.text().contains("ok pgBackRest repo1: full backup"));
        assert!(
            log.text().contains(
                "error pgBackRest repo2: diff backup failed: ERROR: [039]: S3 unreachable"
            )
        );
    }

    #[test]
    fn a_point_in_time_dump_checks_its_arguments_and_the_window() {
        let c = config("BACKUP_LOCAL_ENABLED=true\n");
        let log = Lines::default();
        let h = Fake::default();
        let cat: Command<'_> = ("cat", &[]);
        assert!(pitr_dump(&h, &log, &c, "a b", "2026-12-03 02:00:00", None, cat).is_err());
        assert!(pitr_dump(&h, &log, &c, "shop", "yesterday", None, cat).is_err());
        let err =
            pitr_dump(&h, &log, &c, "shop", "2026-12-03 02:00:00", Some("s3"), cat).unwrap_err();
        assert_eq!(
            err.to_string(),
            "S3 backups are off (BACKUP_S3_ENABLED=false)"
        );
        h.answer(HEALTH, 0, "stopped\n").answer(
            "docker run --rm --network none --user 999:999",
            0,
            r#"[{"backup":[{"database":{"repo-key":1},"timestamp":{"stop":1764727200}}],"archive":[]}]"#,
        );
        let err = pitr_dump(&h, &log, &c, "shop", "2020-01-01 00:00:00", None, cat).unwrap_err();
        assert!(err.to_string().starts_with("2020-01-01 00:00:00 UTC is outside the recovery window of server: 2025-12-03 02:00:00 to"));
    }

    #[test]
    fn repositories_follow_the_backup_targets() {
        let both = config("BACKUP_LOCAL_ENABLED=true\nBACKUP_S3_ENABLED=true\n");
        assert_eq!(repo_number(&both, None).unwrap(), 2);
        assert_eq!(repo_number(&both, Some("server")).unwrap(), 1);
        assert!(repo_number(&both, Some("nas")).is_err());
        assert_eq!(
            repo_number(&config("BACKUP_LOCAL_ENABLED=true\n"), None).unwrap(),
            1
        );
        assert_eq!(
            archive_command(&both),
            "pgbackrest --stanza=main archive-push %p"
        );
        assert_eq!(archive_command(&config("")), "/bin/true");
        assert!(valid_database("shop_eu-1$") && !valid_database("") && !valid_database("a;b"));
        assert!(!SCRATCH_CONF.contains("archive_mode = on"));
    }
}
