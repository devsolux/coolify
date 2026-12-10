//! Recovery onto a new server: `coolify-dbhost recover`.
//!
//! The server is new: it holds no MySQL or PostgreSQL data. coolify-rs sends the S3 settings and the backup key once;
//! the key is written to the server and never logged. The server check and the hardening run first with those
//! settings, so that Docker and the firewall are in place. Then the `files` part of the backup brings back the lost
//! server's keys, certificates, registries and `host.env`, and every component runs again with them: PostgreSQL from
//! its physical backups and the WAL archive, MySQL and Redis from the backup's dumps and files. A marker keeps the
//! chosen backup, so an interrupted recovery continues with the same one.
//!
//! On the command line the settings and the key are in place already, and the backups may also come from a copy of the
//! lost server's backup directory (`--from server`).

use std::io;
use std::net::IpAddr;

use coolify_dbhost::access;
use coolify_dbhost::backup::{self as rules, BACKUP_KEY, Repository, RunStatus, Snapshot};
use coolify_dbhost::config::{
    Config, HostEnv, HostFacts, KEYS, Module, Placement, Problem, summary, validate,
};
use coolify_dbhost::paths::{ETC_DIR, STATE_DIR};
use coolify_dbhost::protocol::{AgentError, ErrorCode, Request};
use coolify_dbhost::restore::{Part, Spec};
use serde_json::{Map, Value, json};

use crate::backup::{DOCKER_CONFIG, file_paths};
use crate::host::Host;
use crate::log::Sink;
use crate::postgresql::FromBackup;
use crate::restic::{MISSING, Restic, WRONG_KEY, clip, last_line};
use crate::{mysql, ops, postgresql, settings};

pub const COMPONENT: &str = "recover";

/// The S3 settings a recovery is given: where the backups are. The secret travels with the secrets.
pub const S3_KEYS: [&str; 5] = [
    "BACKUP_S3_ENDPOINT",
    "BACKUP_S3_REGION",
    "BACKUP_S3_BUCKET",
    "BACKUP_S3_PREFIX",
    "BACKUP_S3_ACCESS_KEY_ID",
];
pub const S3_SECRET: &str = "BACKUP_S3_SECRET_ACCESS_KEY";
/// The secret that carries the backup key.
pub const KEY_SECRET: &str = "BACKUP_KEY";

/// The backup an interrupted recovery continues with: its run, and `files` once the files part is back.
pub fn marker() -> String {
    format!("{STATE_DIR}/recover-in-progress")
}

/// A recovery that started and has not finished.
pub fn in_progress(h: &dyn Host) -> bool {
    h.exists(&marker())
}

/// Why this server cannot be recovered onto, if it cannot.
pub fn refusal(h: &dyn Host) -> Option<AgentError> {
    if ops::enrolled(h) && !in_progress(h) {
        return Some(AgentError::new(
            ErrorCode::Conflict,
            "This server is already a database host. Recover onto a new server.",
        ));
    }
    if h.exists(ops::ENROLLING) {
        return Some(AgentError::new(
            ErrorCode::Conflict,
            "Database host setup is in progress on this server.",
        ));
    }
    if in_progress(h) {
        return None;
    }
    ops::check_data_directories(h).err()
}

/// A backup key as the user pasted it: one line, as it is in `backup.key`. Never logged.
pub fn check_key(key: &str) -> Result<String, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Paste the backup key.".into());
    }
    if key.len() > 1024 || key.contains(['\n', '\r', '\0']) {
        return Err("The backup key is one line, as it is in backup.key.".into());
    }
    Ok(key.to_owned())
}

/// `from`: S3 by default; `server` is a copy of the lost server's backup directory on this one.
pub fn from_arg(r: &Request) -> Result<Repository, AgentError> {
    match r.args.get("from") {
        None | Some(Value::Null) => Ok(Repository::S3),
        Some(Value::String(s)) => Repository::parse(s)
            .ok_or_else(|| AgentError::invalid("from", "The backups are in S3 or on this server.")),
        Some(_) => Err(AgentError::invalid(
            "from",
            "The backups are in S3 or on this server.",
        )),
    }
}

/// The settings a recovery starts with: the defaults and where the backups are, with backups to that place only, and
/// coolify-rs's address kept clear of fail2ban, as at enrollment.
pub fn bootstrap(
    from: Repository,
    values: &Map<String, Value>,
    s3_secret: Option<&str>,
    client: Option<IpAddr>,
    facts: &HostFacts,
    placement: Placement,
) -> Result<HostEnv, Vec<Problem>> {
    let mut env = HostEnv::default();
    env.set("HOST_PLACEMENT", placement.as_str());
    let mut problems = Vec::new();
    for (key, value) in values {
        if from != Repository::S3 || !S3_KEYS.contains(&key.as_str()) {
            problems.push(Problem::at(
                key,
                format!("{key} comes from the backup in a recovery"),
            ));
            continue;
        }
        match value {
            Value::String(v) if !v.trim().is_empty() => env.set(key, v.trim()),
            Value::String(_) | Value::Null => {}
            _ => problems.push(Problem::at(key, format!("{key} must be text"))),
        }
    }
    match from {
        Repository::S3 => {
            env.set("BACKUP_S3_ENABLED", "true");
            env.set("BACKUP_LOCAL_ENABLED", "false");
            match s3_secret.map(str::trim).filter(|s| !s.is_empty()) {
                Some(secret) => env.set(S3_SECRET, secret),
                None => problems.push(Problem::at(S3_SECRET, format!("{S3_SECRET} is required"))),
            }
            for key in ["BACKUP_S3_BUCKET", "BACKUP_S3_ACCESS_KEY_ID"] {
                if env.get(key).is_none() {
                    problems.push(Problem::at(key, format!("{key} is required")));
                }
            }
        }
        Repository::Server => {
            env.set("BACKUP_LOCAL_ENABLED", "true");
            env.set("BACKUP_S3_ENABLED", "false");
        }
    }
    // A shared host leaves fail2ban alone (ADR 0021).
    if let (Some(ip), Placement::Dedicated) = (client, placement) {
        env.set("FAIL2BAN_IGNORE_IPS", ip.to_string());
    }
    if problems.is_empty() {
        problems = validate(&Config::resolve(&env, facts));
    }
    if problems.is_empty() {
        Ok(env)
    } else {
        Err(problems)
    }
}

/// The lost server's settings as the backup brought them back, with what made this recovery work: the S3 settings it
/// read the backups with, or the backup directory it found them in, this server's placement (ADR 0021) without the
/// settings it does not use, and on a dedicated server coolify-rs's address kept, in `SSH_ALLOWED_CIDRS` when that list
/// is not empty, and clear of fail2ban.
pub fn adopt(
    restored: &HostEnv,
    bootstrap: &HostEnv,
    from: Repository,
    client: Option<IpAddr>,
) -> (HostEnv, Vec<String>) {
    let mut env = restored.clone();
    let mut notes = Vec::new();
    match from {
        Repository::S3 => {
            for key in S3_KEYS.iter().chain(std::iter::once(&S3_SECRET)) {
                if let Some(v) = bootstrap.get(key)
                    && env.get(key) != Some(v)
                {
                    env.set(key, v);
                    if *key != S3_SECRET {
                        notes.push(format!(
                            "{key} is the one this recovery read the backups from"
                        ));
                    }
                }
            }
            if env.get("BACKUP_S3_ENABLED") != Some("true") {
                env.set("BACKUP_S3_ENABLED", "true");
                notes.push("BACKUP_S3_ENABLED is on: the backups came from S3".into());
            }
        }
        Repository::Server => {
            if env.get("BACKUP_LOCAL_ENABLED") != Some("true") {
                env.set("BACKUP_LOCAL_ENABLED", "true");
                notes.push("BACKUP_LOCAL_ENABLED is on: the backups came from this server".into());
            }
            let dir = bootstrap.get("BACKUP_DIR");
            if env.get("BACKUP_DIR") != dir {
                match dir {
                    Some(d) => env.set("BACKUP_DIR", d),
                    None => env.remove("BACKUP_DIR"),
                }
                notes.push("BACKUP_DIR is where this recovery found the backups".into());
            }
        }
    }
    let placement = bootstrap.get("HOST_PLACEMENT").unwrap_or("dedicated");
    if env.get("HOST_PLACEMENT").unwrap_or("dedicated") != placement {
        env.set("HOST_PLACEMENT", placement);
        notes.push(match placement {
            "shared" => "HOST_PLACEMENT is shared: this server runs Coolify".to_owned(),
            other => format!("HOST_PLACEMENT is {other}: this server is a server of its own"),
        });
    }
    let target = Placement::parse(placement).unwrap_or(Placement::Shared);
    for k in KEYS {
        if !target.offers(k.name) && env.get(k.name).is_some() {
            env.remove(k.name);
            notes.push(format!("{} is not used on this server", k.name));
        }
    }
    if let (Some(ip), Placement::Dedicated) = (client, target) {
        let cidrs = env.get("SSH_ALLOWED_CIDRS").unwrap_or_default().to_owned();
        if !access::allows(&cidrs, ip) {
            env.set("SSH_ALLOWED_CIDRS", access::with_ignored(&cidrs, ip));
            notes.push(format!(
                "SSH_ALLOWED_CIDRS includes {ip}, the address coolify-rs connects from"
            ));
        }
        let ignored = env
            .get("FAIL2BAN_IGNORE_IPS")
            .unwrap_or_default()
            .to_owned();
        env.set("FAIL2BAN_IGNORE_IPS", access::with_ignored(&ignored, ip));
    }
    (env, notes)
}

/// The resolved and checked settings of `env` on this server.
pub fn resolve(h: &dyn Host, env: &HostEnv) -> io::Result<Config> {
    let config = Config::resolve(env, &settings::facts(h));
    let problems = validate(&config);
    if problems.is_empty() {
        Ok(config)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            summary(&problems),
        ))
    }
}

/// What coolify-rs asks for: where the backups are, the settings to read them with, the key and maybe a backup.
pub struct Input {
    pub from: Repository,
    pub env: HostEnv,
    pub key: String,
    pub run: Option<String>,
}

impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Input")
            .field("from", &self.from)
            .field("run", &self.run)
            .finish_non_exhaustive()
    }
}

/// `recover_runs` and `recover`: the request's settings, key and backup, checked.
pub fn input(h: &dyn Host, r: &Request, client: Option<IpAddr>) -> Result<Input, AgentError> {
    let from = from_arg(r)?;
    let key = check_key(r.secrets.get(KEY_SECRET).unwrap_or_default())
        .map_err(|m| AgentError::invalid(KEY_SECRET, m))?;
    let values = match r.args.get("values") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(AgentError::invalid("values", "values must be an object.")),
    };
    let placement = r
        .args
        .get("placement")
        .and_then(Value::as_str)
        .and_then(Placement::parse)
        .ok_or_else(|| AgentError::invalid("placement", "placement is dedicated or shared."))?;
    if let Some(p) = ops::placement_refusal(h, placement) {
        return Err(AgentError::new(ErrorCode::Refused, p.message));
    }
    let env = bootstrap(
        from,
        &values,
        r.secrets.get(S3_SECRET),
        client,
        &settings::facts(h),
        placement,
    )
    .map_err(|problems| {
        let first = problems.first().cloned().unwrap_or(Problem {
            key: None,
            message: "The settings are not valid.".into(),
        });
        match first.key {
            Some(key) => AgentError::invalid(&key, first.message),
            None => AgentError::new(ErrorCode::Invalid, first.message),
        }
    })?;
    Ok(Input {
        from,
        env,
        key,
        run: ops::run_arg(r)?,
    })
}

/// A copy of the backup key for a read: in `/run`, mode 0600, removed when dropped.
struct TempKey<'a> {
    h: &'a dyn Host,
    path: String,
}

impl<'a> TempKey<'a> {
    fn new(h: &'a dyn Host, key: &str) -> io::Result<Self> {
        let dir = "/run/coolify-dbhost";
        h.create_dir(dir, 0o700)?;
        let path = h
            .must("mktemp", &[&format!("{dir}/key.XXXXXXXX")])?
            .stdout
            .trim()
            .to_owned();
        if !path.starts_with(&format!("{dir}/key.")) {
            return Err(io::Error::other("mktemp gave no file"));
        }
        let me = Self { h, path };
        me.h.write_file(&me.path, format!("{key}\n").as_bytes(), 0o600)?;
        Ok(me)
    }
}

impl Drop for TempKey<'_> {
    fn drop(&mut self) {
        let _ = self.h.remove_file(&self.path);
    }
}

/// `recover_runs`: the backups a recovery can start from, newest first. Changes nothing on the server but a copy of
/// the key in `/run`, removed again.
pub fn runs(h: &dyn Host, log: &dyn Sink, input: &Input) -> Result<Value, AgentError> {
    if let Some(e) = refusal(h) {
        return Err(e);
    }
    if !h.succeeds("docker", &["info", "--format", "{{.ServerVersion}}"]) {
        return Err(AgentError::new(
            ErrorCode::Refused,
            "Docker is not running on this server. Validate the server in coolify-rs first: that installs Docker.",
        ));
    }
    let failed = |e: io::Error| AgentError::failed(e.to_string());
    let config = Config::resolve(&input.env, &settings::facts(h));
    let temp = TempKey::new(h, &input.key).map_err(failed)?;
    let r = Restic::new(h, &config, log).with_key(&temp.path);
    r.ensure_image().map_err(failed)?;
    if input.from == Repository::Server
        && !h.exists(&format!("{}/config", rules::local_dir(&config)))
    {
        return Err(AgentError::new(
            ErrorCode::Refused,
            format!(
                "There are no backups in {}. Copy the lost server's backup directory there first.",
                config.get("BACKUP_DIR")
            ),
        ));
    }
    if input.from == Repository::S3 && !r.s3_reachable() {
        return Err(AgentError::invalid(
            "BACKUP_S3_ENDPOINT",
            format!(
                "{} is not reachable from this server.",
                config.get("BACKUP_S3_ENDPOINT")
            ),
        ));
    }
    let out = r.run(input.from, &["cat", "config"]).map_err(failed)?;
    match out.code {
        Some(0) => {}
        Some(MISSING) => {
            return Err(AgentError::invalid(
                if input.from == Repository::S3 {
                    "BACKUP_S3_PREFIX"
                } else {
                    "from"
                },
                "There are no backups at this place.",
            ));
        }
        Some(WRONG_KEY) => {
            return Err(AgentError::invalid(
                KEY_SECRET,
                "This backup key does not open these backups.",
            ));
        }
        _ => {
            let why = clip(&last_line(&format!("{}\n{}", out.stdout, out.stderr)), 200);
            return Err(AgentError::invalid(
                if input.from == Repository::S3 {
                    "BACKUP_S3_ENDPOINT"
                } else {
                    "from"
                },
                format!("The backups cannot be read: {why}"),
            ));
        }
    }
    let snapshots = r.snapshots(input.from, &[]).map_err(failed)?;
    Ok(json!({ "runs": listing(&snapshots) }))
}

/// The regular backups of a listing, newest first: when each was made, whether it is complete, and whether it holds the
/// files part a recovery needs.
pub fn listing(snapshots: &[Snapshot]) -> Vec<Value> {
    let runs = rules::list_runs(snapshots);
    let latest = rules::latest_run(&runs).map(str::to_owned);
    runs.iter()
        .rev()
        .filter(|run| run.status != Some(RunStatus::Safety))
        .map(|run| {
            let manifest = snapshots
                .iter()
                .find(|s| s.is_manifest() && s.run() == Some(run.run.as_str()));
            let server = manifest.and_then(|s| {
                s.tags
                    .iter()
                    .find_map(|t| t.strip_prefix("server:"))
                    .map(str::to_owned)
            });
            json!({
                "run": run.run,
                "status": run.status.map(RunStatus::as_str),
                "started": rules::run_time(&run.run).map(|t| t.to_rfc3339()),
                "completed": manifest.map(|s| s.time.clone()),
                "server": server,
                "files": rules::snapshot_of(snapshots, &run.run, "files").is_some(),
                "latest": latest.as_deref() == Some(run.run.as_str()),
            })
        })
        .collect()
}

/// Writes the backup key, mode 0400. A key that is there already must be the same one.
pub fn write_key(h: &dyn Host, key: &str) -> io::Result<()> {
    if let Ok(present) = h.read_file(BACKUP_KEY)
        && !present.trim().is_empty()
    {
        if present.trim() == key {
            return h.set_mode(BACKUP_KEY, 0o400);
        }
        return Err(io::Error::other(format!(
            "{BACKUP_KEY} holds another key; remove it only if it belongs to no backup"
        )));
    }
    h.create_dir(ETC_DIR, 0o750)?;
    h.write_file(BACKUP_KEY, format!("{key}\n").as_bytes(), 0o400)
}

/// The paths of a `files` part that a recovery restores: only those the backup takes.
fn restorable(paths: &[String]) -> Result<Vec<String>, String> {
    let known = file_paths();
    paths
        .iter()
        .map(|p| {
            if known.contains(p) {
                Ok(p.clone())
            } else {
                Err(format!(
                    "the backup names an unexpected path: {}",
                    clip(p, 120)
                ))
            }
        })
        .collect()
}

/// Restores the keys, certificates, registries and configuration of the backup `run`, onto a server that has none of
/// its own yet. The backup key is never part of a backup.
pub fn restore_files(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    from: Repository,
    run: &str,
) -> io::Result<()> {
    log.step("Keys, certificates and configuration")?;
    let r = Restic::new(h, c, log);
    let manifest = r.manifest(from, run)?;
    let Some(item) = manifest.items.iter().find(|i| i.item == "files") else {
        return Err(io::Error::other(format!(
            "the backup {run} holds no keys, certificates and configuration"
        )));
    };
    let listed: Vec<String> = item
        .meta
        .get("paths")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let paths = restorable(&listed).map_err(io::Error::other)?;
    let Some(id) = r.snapshot_of(from, run, "files")? else {
        return Err(io::Error::other(format!(
            "the backup {run} has no snapshot of its files"
        )));
    };
    // On a shared host `/data` holds coolify-rs's data too, and keeps its mode (ADR 0021).
    if !(c.shared() && h.exists("/data")) {
        h.must(
            "install",
            &["-d", "-m", "0711", "-o", "root", "-g", "root", "/data"],
        )?;
    }
    for dir in [mysql::HOME, postgresql::HOME] {
        h.must(
            "install",
            &["-d", "-m", "0751", "-o", "root", "-g", "root", dir],
        )?;
    }
    for path in &paths {
        // The registry logins of a shared host's Docker are coolify-rs's: they stay as they are.
        if path == DOCKER_CONFIG && c.shared() {
            log.info(&format!("{path} stays as it is on this server"))?;
            continue;
        }
        if path == DOCKER_CONFIG {
            let out = r.run(from, &["dump", "--quiet", &id, &format!("/files{path}")])?;
            if !out.ok() {
                return Err(io::Error::other(format!(
                    "the restore of {path} failed: {}",
                    clip(&last_line(&out.stderr), 200)
                )));
            }
            h.create_dir("/root/.docker", 0o700)?;
            h.write_file(path, out.stdout.as_bytes(), 0o600)?;
            continue;
        }
        if !h.exists(path) {
            h.must("install", &["-d", "-m", "0700", path])?;
        }
        let out = r.run_with(
            from,
            &[format!("{path}:/target")],
            &[
                "restore",
                "--quiet",
                "--target",
                "/target",
                &format!("{id}:/files{path}"),
            ],
        )?;
        if !out.ok() {
            return Err(io::Error::other(format!(
                "the restore of {path} failed: {}",
                clip(&last_line(&out.stderr), 200)
            )));
        }
    }
    log.ok(&format!(
        "{} restored from {run}: keys, certificates, registries and configuration",
        paths.len()
    ))
}

/// Where PostgreSQL recovers to: the end of the archive from the newest backup, otherwise the end of the chosen one, so
/// that every engine shows the same moment.
fn pg_target(r: &Restic, from: Repository, run: &str, latest: Option<&str>) -> io::Result<String> {
    if latest == Some(run) {
        return Ok("latest".into());
    }
    let m = r.manifest(from, run)?;
    chrono::DateTime::from_timestamp(m.completed, 0)
        .map(|t| t.format(rules::PG_TIME_FORMAT).to_string())
        .ok_or_else(|| io::Error::other(format!("the backup {run} has no completion time")))
}

/// Runs one component with the settings at hand: the job's or the terminal's way of running it.
pub type RunModule<'a> = dyn Fn(Module, &Config, Option<&FromBackup>) -> io::Result<bool> + 'a;

/// A recovery.
pub struct Recovery<'a> {
    pub h: &'a dyn Host,
    pub log: &'a dyn Sink,
    pub from: Repository,
    /// From coolify-rs: the settings to start with and the key. `None` on the command line, where `host.env` and the
    /// key are in place.
    pub input: Option<&'a Input>,
    /// A backup to recover; the marker's or the newest otherwise.
    pub run: Option<String>,
    pub client: Option<IpAddr>,
    /// The server check and the hardening, which a recovery started by coolify-rs always runs.
    pub platform: bool,
}

impl std::fmt::Debug for Recovery<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recovery")
            .field("from", &self.from)
            .field("run", &self.run)
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

/// The marker's content: the run, then `files` once the files part is back.
fn read_marker(h: &dyn Host) -> (Option<String>, bool) {
    let text = h.read_file(&marker()).unwrap_or_default();
    let mut lines = text.lines().map(str::trim);
    let run = lines
        .next()
        .filter(|r| rules::valid_run(r))
        .map(str::to_owned);
    (run, lines.any(|l| l == "files"))
}

fn write_marker(h: &dyn Host, run: &str, files: bool) -> io::Result<()> {
    h.create_dir(STATE_DIR, 0o700)?;
    let text = if files {
        format!("{run}\nfiles\n")
    } else {
        format!("{run}\n")
    };
    h.write_file(&marker(), text.as_bytes(), 0o600)
}

impl Recovery<'_> {
    /// The recovery of a lost database host from its backups, for `coolify-dbhost recover` and the `recover` request.
    /// False when a component reported a problem or not everything came back; the marker stays then, and the recovery
    /// can run again.
    pub fn run(&self, module: &RunModule) -> io::Result<bool> {
        let (h, log) = (self.h, self.log);
        if let Some(e) = refusal(h) {
            return Err(io::Error::other(e.message));
        }
        let (marked, files_back) = read_marker(h);
        log.step("Backups")?;
        if let Some(input) = self.input {
            if !files_back {
                settings::write(h, &input.env)?;
            }
            write_key(h, &input.key)?;
        } else if !settings::exists(h) {
            return Err(io::Error::other(
                "put host.env in place first: the settings to read the backups with",
            ));
        } else if !h.read_file(BACKUP_KEY).is_ok_and(|k| !k.trim().is_empty()) {
            return Err(io::Error::other(format!(
                "put the backup key in {BACKUP_KEY} first"
            )));
        }
        let start = settings::read(h)?;
        let config = resolve(h, &start)?;
        let r = Restic::new(h, &config, log);
        let latest = r.latest(self.from)?;
        let run = match marked
            .or_else(|| self.run.clone())
            .or_else(|| latest.clone())
        {
            Some(run) => run,
            None => return Err(io::Error::other("there is no backup to recover from")),
        };
        if !r.runs(self.from)?.iter().any(|x| x.run == run) {
            return Err(io::Error::other(format!(
                "the backup {run} is not in the backups ({})",
                self.from.as_str()
            )));
        }
        write_marker(h, &run, files_back)?;
        log.ok(&format!(
            "recovering the backup {run} ({})",
            self.from.as_str()
        ))?;
        let target = pg_target(&r, self.from, &run, latest.as_deref())?;

        let mut steps: Vec<Module> = Vec::new();
        if self.platform {
            steps.extend([Module::Preflight, Module::Harden]);
        }
        // The files, MySQL, PostgreSQL, Redis, the databases, the projects of both engines, backups and monitoring; and
        // the hardening again with the restored settings.
        let total = u32::try_from(steps.len() + 9 + usize::from(self.platform)).unwrap_or(u32::MAX);
        let done = std::cell::Cell::new(0u32);
        let progress = |title: &str| {
            let n = done.get();
            done.set(n + 1);
            log.progress(&format!("Step {} of {total} · {title}", n + 1), n, total)
        };
        for m in &steps {
            progress(m.title())?;
            if !module(*m, &config, None)? {
                return Ok(false);
            }
        }

        progress("Keys, certificates and configuration")?;
        let config = if files_back {
            log.ok("they were restored before this run")?;
            resolve(h, &settings::read(h)?)?
        } else {
            restore_files(h, log, &config, self.from, &run)?;
            let restored = settings::read(h)?;
            let (env, notes) = adopt(&restored, &start, self.from, self.client);
            for note in &notes {
                log.info(note)?;
            }
            let config = resolve(h, &env)?;
            settings::write(h, &env)?;
            write_marker(h, &run, true)?;
            log.ok("the lost server's settings are this server's now")?;
            config
        };
        if self.platform {
            progress("Server Hardening with the restored settings")?;
            if !module(Module::Harden, &config, None)? {
                return Ok(false);
            }
        }
        let from_backup = FromBackup {
            target,
            repo: self.from,
        };
        for (m, title) in [
            (Module::Mysql, "MySQL"),
            (Module::Postgresql, "PostgreSQL from the physical backups"),
            (Module::Redis, "Redis"),
        ] {
            progress(title)?;
            if !module(
                m,
                &config,
                (m == Module::Postgresql).then_some(&from_backup),
            )? {
                return Ok(false);
            }
        }

        progress("The databases from the backup")?;
        let spec = Spec {
            part: Part::Everything,
            run: Some(run.clone()),
            from: Some(self.from),
            target: None,
            until: None,
            with_accounts: false,
        };
        let restored = crate::restore::Restore::new(h, &config, log).run(&spec);
        if let Err(e) = &restored {
            log.error(&e.to_string())?;
        }

        for (m, title) in [
            (Module::Mysql, "MySQL projects"),
            (Module::Postgresql, "PostgreSQL projects"),
        ] {
            progress(title)?;
            if !module(m, &config, None)? {
                return Ok(false);
            }
        }
        progress("Backups")?;
        if !module(Module::Backups, &config, None)? {
            return Ok(false);
        }
        progress("Monitoring")?;
        if !module(Module::Monitoring, &config, None)? {
            return Ok(false);
        }
        if restored.is_err() {
            log.error("not everything came back: run the recovery again to retry what is missing")?;
            return Ok(false);
        }
        h.remove_file(&marker())?;
        h.create_dir(STATE_DIR, 0o700)?;
        h.write_file(
            &ops::enrolled_marker(),
            chrono::Utc::now().to_rfc3339().as_bytes(),
            0o600,
        )?;
        log.step("Result")?;
        log.ok(&format!("the database host is recovered from {run}"))?;
        Ok(true)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn facts() -> HostFacts {
        HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        }
    }

    fn values(pairs: &[(&str, &str)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::String((*v).to_owned())))
            .collect()
    }

    #[test]
    fn a_key_is_one_line() {
        assert_eq!(check_key("  abc \n").unwrap(), "abc");
        assert!(check_key("").is_err());
        assert!(check_key("a\nb").is_err());
        assert!(check_key(&"a".repeat(1025)).is_err());
    }

    #[test]
    fn the_start_reads_s3_and_writes_nowhere_else() {
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let env = bootstrap(
            Repository::S3,
            &values(&[
                ("BACKUP_S3_BUCKET", "backups"),
                ("BACKUP_S3_ACCESS_KEY_ID", "AKIA1"),
                ("BACKUP_S3_PREFIX", "db"),
            ]),
            Some("s3cret-value"),
            Some(ip),
            &facts(),
            Placement::Dedicated,
        )
        .unwrap();
        assert_eq!(env.get("BACKUP_S3_ENABLED"), Some("true"));
        assert_eq!(env.get("BACKUP_LOCAL_ENABLED"), Some("false"));
        assert_eq!(env.get(S3_SECRET), Some("s3cret-value"));
        assert_eq!(env.get("FAIL2BAN_IGNORE_IPS"), Some("203.0.113.9"));
    }

    #[test]
    fn the_start_refuses_other_settings_and_missing_s3_keys() {
        let problems = bootstrap(
            Repository::S3,
            &values(&[("PUBLIC_HOST", "db.example.com")]),
            None,
            None,
            &facts(),
            Placement::Dedicated,
        )
        .unwrap_err();
        let keys: Vec<_> = problems.iter().filter_map(|p| p.key.clone()).collect();
        assert!(keys.contains(&"PUBLIC_HOST".to_owned()));
        assert!(keys.contains(&S3_SECRET.to_owned()));
        assert!(keys.contains(&"BACKUP_S3_BUCKET".to_owned()));
        // A wrong endpoint is the settings' own check.
        let problems = bootstrap(
            Repository::S3,
            &values(&[
                ("BACKUP_S3_BUCKET", "b"),
                ("BACKUP_S3_ACCESS_KEY_ID", "a"),
                ("BACKUP_S3_ENDPOINT", "ftp://x"),
            ]),
            Some("s"),
            None,
            &facts(),
            Placement::Dedicated,
        )
        .unwrap_err();
        assert_eq!(problems[0].key.as_deref(), Some("BACKUP_S3_ENDPOINT"));
        // From this server: no S3 setting is taken.
        assert!(
            bootstrap(
                Repository::Server,
                &values(&[("BACKUP_S3_BUCKET", "b")]),
                None,
                None,
                &facts(),
                Placement::Dedicated
            )
            .is_err()
        );
        let env = bootstrap(
            Repository::Server,
            &Map::new(),
            None,
            None,
            &facts(),
            Placement::Dedicated,
        )
        .unwrap();
        assert_eq!(env.get("BACKUP_LOCAL_ENABLED"), Some("true"));
    }

    #[test]
    fn the_restored_settings_keep_what_made_the_recovery_work() {
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let restored = HostEnv::parse(
            "PUBLIC_HOST=db.example.com\nBACKUP_S3_ENABLED=true\nBACKUP_S3_BUCKET=old\nBACKUP_S3_ACCESS_KEY_ID=AKIA0\nBACKUP_S3_SECRET_ACCESS_KEY=old-secret\nSSH_ALLOWED_CIDRS=198.51.100.0/24\nFAIL2BAN_IGNORE_IPS=198.51.100.1\n",
        )
        .unwrap();
        let start = HostEnv::parse(
            "BACKUP_S3_ENABLED=true\nBACKUP_LOCAL_ENABLED=false\nBACKUP_S3_BUCKET=new\nBACKUP_S3_ACCESS_KEY_ID=AKIA0\nBACKUP_S3_SECRET_ACCESS_KEY=new-secret\n",
        )
        .unwrap();
        let (env, notes) = adopt(&restored, &start, Repository::S3, Some(ip));
        assert_eq!(env.get("PUBLIC_HOST"), Some("db.example.com"));
        assert_eq!(env.get("BACKUP_S3_BUCKET"), Some("new"));
        assert_eq!(env.get(S3_SECRET), Some("new-secret"));
        assert_eq!(
            env.get("SSH_ALLOWED_CIDRS"),
            Some("198.51.100.0/24 203.0.113.9")
        );
        assert_eq!(
            env.get("FAIL2BAN_IGNORE_IPS"),
            Some("198.51.100.1 203.0.113.9")
        );
        // The lost server's choice to back up locally too stays.
        assert_eq!(env.get("BACKUP_LOCAL_ENABLED"), None);
        assert!(notes.iter().any(|n| n.starts_with("BACKUP_S3_BUCKET")));
        assert!(
            !notes
                .iter()
                .any(|n| n.contains("new-secret") || n.contains(S3_SECRET))
        );
        // From a copied backup directory: backups on this server stay on, in the directory they were found in.
        let restored =
            HostEnv::parse("BACKUP_DIR=/srv/backups\nBACKUP_LOCAL_ENABLED=false\n").unwrap();
        let (env, _) = adopt(&restored, &HostEnv::default(), Repository::Server, None);
        assert_eq!(env.get("BACKUP_DIR"), None);
        assert_eq!(env.get("BACKUP_LOCAL_ENABLED"), Some("true"));
    }

    #[test]
    fn a_recovery_onto_the_coolify_rs_server_makes_a_shared_host() {
        let ip: IpAddr = "10.0.1.5".parse().unwrap();
        let start = bootstrap(
            Repository::Server,
            &Map::new(),
            None,
            Some(ip),
            &facts(),
            Placement::Shared,
        )
        .unwrap();
        assert_eq!(start.get("HOST_PLACEMENT"), Some("shared"));
        assert_eq!(start.get("FAIL2BAN_IGNORE_IPS"), None);
        // The lost host was a dedicated one, with its own SSH and fail2ban settings.
        let restored = HostEnv::parse(
            "PUBLIC_HOST=db.example.com\nSSH_ALLOWED_CIDRS=198.51.100.0/24\nFAIL2BAN_IGNORE_IPS=198.51.100.1\nSWAP_SIZE_MB=2048\n",
        )
        .unwrap();
        let (env, notes) = adopt(&restored, &start, Repository::Server, Some(ip));
        assert_eq!(env.get("HOST_PLACEMENT"), Some("shared"));
        assert_eq!(env.get("PUBLIC_HOST"), Some("db.example.com"));
        for gone in ["SSH_ALLOWED_CIDRS", "FAIL2BAN_IGNORE_IPS", "SWAP_SIZE_MB"] {
            assert_eq!(env.get(gone), None, "{gone}");
            assert!(notes.iter().any(|n| n.starts_with(gone)), "{notes:?}");
        }
        assert!(notes.iter().any(|n| n.contains("this server runs Coolify")));

        // And back: a shared host recovered onto a server of its own loses its memory share.
        let restored = HostEnv::parse("HOST_PLACEMENT=shared\nSHARED_MEMORY_PERCENT=40\n").unwrap();
        let start = bootstrap(
            Repository::Server,
            &Map::new(),
            None,
            None,
            &facts(),
            Placement::Dedicated,
        )
        .unwrap();
        let (env, _) = adopt(&restored, &start, Repository::Server, None);
        assert_eq!(env.get("HOST_PLACEMENT"), Some("dedicated"));
        assert_eq!(env.get("SHARED_MEMORY_PERCENT"), None);
    }

    #[test]
    fn only_the_paths_a_backup_takes_are_restored() {
        assert!(restorable(&["/etc/coolify-dbhost".into(), DOCKER_CONFIG.into()]).is_ok());
        assert!(restorable(&["/etc/shadow".into()]).is_err());
        assert!(restorable(&["/etc/coolify-dbhost/../shadow".into()]).is_err());
    }

    fn snap(id: &str, time: &str, path: &str, tags: &[&str]) -> Snapshot {
        Snapshot {
            id: id.into(),
            time: time.into(),
            paths: vec![path.into()],
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
        }
    }

    #[test]
    fn the_listing_is_newest_first_without_safety_copies() {
        let s = vec![
            snap(
                "a1",
                "2026-12-01T02:10:00Z",
                "/files",
                &["run:20261201T020000Z", "server:ab12"],
            ),
            snap(
                "a2",
                "2026-12-01T02:11:00Z",
                "/manifest.json",
                &[
                    "run:20261201T020000Z",
                    "manifest",
                    "complete",
                    "server:ab12",
                ],
            ),
            snap(
                "b2",
                "2026-12-02T02:11:00Z",
                "/manifest.json",
                &["run:20261202T020000Z", "manifest", "partial", "server:ab12"],
            ),
            snap(
                "c2",
                "2026-12-02T09:00:00Z",
                "/manifest.json",
                &[
                    "run:20261202T090000Z-safety",
                    "manifest",
                    "safety",
                    "server:ab12",
                ],
            ),
        ];
        let l = listing(&s);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0]["run"], "20261202T020000Z");
        assert_eq!(l[0]["files"], false);
        assert_eq!(l[0]["latest"], false);
        assert_eq!(l[1]["run"], "20261201T020000Z");
        assert_eq!(l[1]["status"], "complete");
        assert_eq!(l[1]["files"], true);
        assert_eq!(l[1]["latest"], true);
        assert_eq!(l[1]["server"], "ab12");
        assert_eq!(l[1]["completed"], "2026-12-01T02:11:00Z");
    }
}
