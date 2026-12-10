//! The reads that answer at once, and the checks a write passes before it becomes a job (ADR 0016, section 6.2).

use std::io;
use std::net::IpAddr;

use coolify_dbhost::capacity;
use coolify_dbhost::config::{Config, HostFacts, Module, Placement, Problem};
use coolify_dbhost::protocol::{Action, AgentError, ErrorCode, Request};
use coolify_dbhost::settings::{Mode, Proposal, propose};
use coolify_dbhost::{access, paths};
use serde_json::{Value, json};

use coolify_dbhost::config::valid_project_name;
use coolify_dbhost::projects::{self as rules, Engine};
use coolify_dbhost::restore::{Part, Spec};

use crate::backup::Backup;
use crate::host::Host;
use crate::log::Quiet;
use crate::log::Sink;
use crate::{docker, firewall, lockout, mysql, pg_projects, postgresql, projects, redis, settings};

/// The setup components this agent carries. The others are skipped by enrollment and refused as a module.
pub const AVAILABLE: &[Module] = &[
    Module::Preflight,
    Module::Harden,
    Module::Mysql,
    Module::Postgresql,
    Module::Redis,
    Module::Backups,
    Module::Monitoring,
];

pub fn available(m: Module) -> bool {
    AVAILABLE.contains(&m)
}

/// Written when enrollment completed: the server is a database host.
pub fn enrolled_marker() -> String {
    format!("{}/enrolled", paths::STATE_DIR)
}

pub fn enrolled(host: &dyn Host) -> bool {
    host.exists(&enrolled_marker())
}

/// Created under the setup lock after checking the data directories. A failed setup may then resume.
pub const ENROLLING: &str = "/var/lib/coolify-dbhost/enroll-in-progress";

pub fn check_enrollment(host: &dyn Host) -> Result<(), AgentError> {
    if enrolled(host) {
        return Err(AgentError::new(
            ErrorCode::Conflict,
            "This server is already a database host. A host removed from coolify-rs is not added again: recover its backups onto a new server instead.",
        ));
    }
    if crate::recover::in_progress(host) {
        return Err(AgentError::new(
            ErrorCode::Conflict,
            "A database host recovery is in progress on this server.",
        ));
    }
    if !host.exists(ENROLLING) {
        check_data_directories(host)?;
    }
    Ok(())
}

/// Whether coolify-rs runs on this server: it has a container named `coolify`, running or not.
pub fn runs_coolify(host: &dyn Host) -> bool {
    host.run(
        "docker",
        &[
            "ps",
            "--all",
            "--filter",
            "name=^coolify$",
            "--format",
            "{{.Names}}",
        ],
        None,
    )
    .is_ok_and(|o| o.ok() && o.stdout.lines().any(|l| l.trim() == "coolify"))
}

/// Why a host of this placement cannot be set up on this server (ADR 0021): a shared host lives beside coolify-rs, and
/// a dedicated host's hardening would take over coolify-rs's server.
pub fn placement_refusal(host: &dyn Host, placement: Placement) -> Option<Problem> {
    let message = match (placement, runs_coolify(host)) {
        (Placement::Shared, false) => {
            "Coolify does not run on this server, so a database host cannot share the server with it."
        }
        (Placement::Dedicated, true) => {
            "Coolify runs on this server. Its database host shares the server and cannot be a dedicated one."
        }
        _ => return None,
    };
    Some(Problem::at("HOST_PLACEMENT", message.to_owned()))
}

pub fn check_data_directories(host: &dyn Host) -> Result<(), AgentError> {
    for dir in [
        mysql::HOME,
        postgresql::HOME,
        coolify_dbhost::redis::REDIS_HOME,
    ] {
        if host.exists(dir) {
            return Err(AgentError::new(
                ErrorCode::Refused,
                format!("The database directory {dir} already exists. Use a fresh server."),
            ));
        }
    }
    Ok(())
}

fn failed(e: impl std::fmt::Display) -> AgentError {
    AgentError::failed(e.to_string())
}

fn problems_json(problems: &[Problem]) -> Value {
    json!(problems)
}

fn first_problem(problems: &[Problem]) -> AgentError {
    match problems.first() {
        Some(Problem {
            key: Some(k),
            message,
        }) => AgentError::invalid(k, message.clone()),
        Some(p) => AgentError::new(ErrorCode::Invalid, p.message.clone()),
        None => AgentError::new(ErrorCode::Invalid, "The settings are not valid."),
    }
}

/// An engine this agent cannot set up is refused while it is on.
fn engine_problems(c: &Config) -> Vec<Problem> {
    let mut out = Vec::new();
    for (on, module, key) in [
        (c.mysql_enabled(), Module::Mysql, "MANAGED_MYSQL_ENABLED"),
        (
            c.postgres_enabled(),
            Module::Postgresql,
            "MANAGED_POSTGRES_ENABLED",
        ),
    ] {
        if on && !available(module) {
            out.push(Problem::at(
                key,
                format!(
                    "this agent cannot set up {}; turn {key} off",
                    module.title()
                ),
            ));
        }
    }
    out
}

fn mode(r: &Request) -> Result<Mode, AgentError> {
    match r.args.get("mode").and_then(Value::as_str) {
        None | Some("settings") => Ok(Mode::Settings),
        Some("enroll") => Ok(Mode::Enroll),
        Some(_) => Err(AgentError::invalid("mode", "mode is enroll or settings.")),
    }
}

/// The proposal of a settings write or check, with this agent's own limits.
pub fn proposal(
    host: &dyn Host,
    r: &Request,
    mode: Mode,
    client: Option<IpAddr>,
) -> Result<(Proposal, HostFacts), Result<Vec<Problem>, AgentError>> {
    let base = settings::read(host).map_err(|e| Err(failed(e)))?;
    let facts = settings::facts(host);
    let p = propose(&base, mode, &r.args, &r.secrets, &facts, client).map_err(Ok)?;
    if mode == Mode::Enroll
        && let Some(problem) = placement_refusal(host, p.config.placement())
    {
        return Err(Ok(vec![problem]));
    }
    let engines = engine_problems(&p.config);
    if !engines.is_empty() {
        return Err(Ok(engines));
    }
    if let Err(e) = capacity::plan(&p.config, &facts) {
        return Err(Ok(vec![Problem::at("MYSQL_BUFFER_POOL_MB", e.to_string())]));
    }
    Ok((p, facts))
}

fn plan_json(c: &Config, facts: &HostFacts) -> Value {
    match capacity::plan(c, facts) {
        Ok(p) => json!({"plan": p, "text": p.text(), "warning": p.warning()}),
        Err(e) => json!({"plan": null, "error": e.to_string()}),
    }
}

fn modules_json(modules: &[Module], placement: Placement) -> Value {
    Value::Array(
        modules
            .iter()
            .map(|m| {
                json!({
                    "module": m,
                    "title": m.title(),
                    "description": m.description_for(placement),
                    "available": available(*m),
                })
            })
            .collect(),
    )
}

/// `settings`.
pub fn read_settings(host: &dyn Host) -> Result<Value, AgentError> {
    let (env, config, facts) = settings::load(host).map_err(failed)?;
    let values: serde_json::Map<String, Value> = coolify_dbhost::config::KEYS
        .iter()
        .map(|k| {
            let v = env.get(k.name);
            let shown = if k.secret {
                json!({"set": v.is_some_and(|v| !v.is_empty())})
            } else {
                v.map_or(Value::Null, |v| Value::String(v.to_owned()))
            };
            (k.name.to_owned(), shown)
        })
        .collect();
    Ok(json!({
        "enrolled": enrolled(host),
        "values": values,
        "resolved": config.redacted(),
        "problems": problems_json(&coolify_dbhost::config::validate(&config)),
        "facts": facts,
        "capacity": plan_json(&config, &facts),
        "available": AVAILABLE,
    }))
}

/// `settings_check`.
pub fn check_settings(
    host: &dyn Host,
    r: &Request,
    client: Option<IpAddr>,
) -> Result<Value, AgentError> {
    let mode = mode(r)?;
    if mode == Mode::Enroll {
        check_enrollment(host)?;
    }
    Ok(match proposal(host, r, mode, client) {
        Ok((p, facts)) => json!({
            "ok": true,
            "problems": [],
            "changed": p.changed,
            "modules": modules_json(&p.modules, p.config.placement()),
            "resolved": p.config.redacted(),
            "backups": {"local": p.config.local_enabled(), "s3": p.config.s3_enabled()},
            "capacity": plan_json(&p.config, &facts),
        }),
        Err(Ok(problems)) => json!({"ok": false, "problems": problems_json(&problems)}),
        Err(Err(e)) => return Err(e),
    })
}

/// `capacity`.
pub fn read_capacity(host: &dyn Host) -> Result<Value, AgentError> {
    let (_, config, facts) = settings::load(host).map_err(failed)?;
    Ok(plan_json(&config, &facts))
}

/// `firewall`.
pub fn read_firewall(host: &dyn Host) -> Result<Value, AgentError> {
    let (_, c, _) = settings::load(host).map_err(failed)?;
    let engine = |name: &str, on: bool, port: &str, sources: &str| {
        json!({
            "engine": name,
            "enabled": on,
            "port": port.parse::<u16>().ok(),
            "sources": sources.split_whitespace().collect::<Vec<_>>(),
        })
    };
    let installed = host.exists(&format!(
        "/etc/systemd/system/{}",
        crate::harden::FIREWALL_UNIT
    ));
    Ok(json!({
        "installed": installed,
        "guard": if installed { json!(firewall::state(host, &c)) } else { json!([]) },
        "engines": [
            engine("mysql", c.mysql_enabled(), c.get("MYSQL_PUBLIC_PORT"), c.get("MYSQL_TRUSTED_SOURCES")),
            engine("postgresql", c.postgres_enabled(), c.get("POSTGRES_PUBLIC_PORT"), c.get("POSTGRES_TRUSTED_SOURCES")),
        ],
        "rules": firewall::custom(host).iter().cloned().collect::<Vec<_>>(),
        "published": if installed { json!(firewall::list(host, &c)) } else { json!([]) },
        "trusted_interfaces": c.words("FIREWALL_TRUSTED_INTERFACES"),
    }))
}

fn meminfo(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|rest| {
            rest.trim_start_matches(':')
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
        .map(|kb| kb / 1024)
}

/// `overview`: the figures, the capacity plan and the notices that exist so far.
pub fn read_overview(host: &dyn Host) -> Result<Value, AgentError> {
    let (_, config, facts) = settings::load(host).map_err(failed)?;
    let mem = host.read_file("/proc/meminfo").unwrap_or_default();
    let load: Vec<f64> = host
        .read_file("/proc/loadavg")
        .unwrap_or_default()
        .split_whitespace()
        .take(3)
        .filter_map(|v| v.parse().ok())
        .collect();
    let uptime = host
        .read_file("/proc/uptime")
        .ok()
        .and_then(|u| u.split_whitespace().next()?.parse::<f64>().ok())
        .map(|s| s as u64);
    let disk = host
        .run("df", &["-BG", "--output=size,used,avail", "/"], None)
        .map(|o| {
            o.stdout
                .lines()
                .nth(1)
                .map(|l| {
                    l.split_whitespace()
                        .map(|v| v.trim_end_matches('G').parse::<u64>().unwrap_or(0))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let installed = host.exists(&format!(
        "/etc/systemd/system/{}",
        crate::harden::FIREWALL_UNIT
    ));
    let containers = crate::status::container_list(host);
    Ok(json!({
        "enrolled": enrolled(host),
        "facts": facts,
        "memory": {"total_mb": meminfo(&mem, "MemTotal"), "available_mb": meminfo(&mem, "MemAvailable")},
        "disk": {"size_gb": disk.first(), "used_gb": disk.get(1), "available_gb": disk.get(2)},
        "load": load,
        "uptime_seconds": uptime,
        "capacity": plan_json(&config, &facts),
        "guard": if installed { json!(firewall::state(host, &config)) } else { json!([]) },
        "backups": backup_status(host, &config),
        "reboot_required": host.exists("/var/run/reboot-required"),
        "restarts": waiting_restarts(host),
        "monitoring": monitoring_status(host, &config),
        "lockout_rollback": lockout::last_rollback(host),
        "available": AVAILABLE,
        "engines": crate::status::engine_list(host, &config, containers.as_ref()),
        "timers": crate::status::timer_list(host),
        "containers": containers,
    }))
}

/// `ca`: the certificate of the host's CA, which clients verify the database servers with. It is public: the same file
/// every project's connection details point to.
pub fn read_ca(host: &dyn Host) -> Result<Value, AgentError> {
    match host.read_file(coolify_dbhost::paths::CA_HOST_PATH) {
        Ok(pem) if pem.contains("-----BEGIN CERTIFICATE-----") => Ok(json!({ "pem": pem })),
        Ok(_) => Err(AgentError::failed(
            "The CA certificate on this server is not valid.",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(AgentError::new(
            ErrorCode::NotFound,
            "This server has no CA yet: setting up MySQL, PostgreSQL or a Redis makes it.",
        )),
        Err(e) => Err(failed(e)),
    }
}

/// Where backups go, when the last one and the last check passed (Unix seconds, 0 for never), and whether a copy of
/// the key outside the server is confirmed.
fn backup_status(host: &dyn Host, c: &Config) -> Value {
    let (last, verified) = crate::backup::last_times(host);
    let on = c.backups_enabled();
    json!({
        "local": c.local_enabled(),
        "s3": c.s3_enabled(),
        "last": last,
        "last_verified": verified,
        "key": host.exists(coolify_dbhost::backup::BACKUP_KEY),
        "key_saved": host.exists(coolify_dbhost::backup::BACKUP_KEY_SAVED),
        "schedule": c.get("BACKUP_ONCALENDAR"),
        "next": if on { next_elapse(host, crate::backups::BACKUP_UNIT) } else { 0 },
        "next_check": if on { next_elapse(host, crate::backups::VERIFY_UNIT) } else { 0 },
    })
}

/// When a timer fires next, as systemd computed it: Unix seconds, 0 when it is not scheduled.
fn next_elapse(host: &dyn Host, unit: &str) -> i64 {
    host.run(
        "systemctl",
        &[
            "show",
            &format!("{unit}.timer"),
            "--property=NextElapseUSecRealtime",
            "--value",
            "--timestamp=unix",
        ],
        None,
    )
    .ok()
    .filter(|o| o.ok())
    .and_then(|o| o.stdout.trim().trim_start_matches('@').parse::<i64>().ok())
    .unwrap_or(0)
}

/// `backups`: each repository in use, its state and its backups, newest first.
pub fn read_backups(host: &dyn Host) -> Result<Value, AgentError> {
    let (_, c, _) = settings::load(host).map_err(failed)?;
    let repositories = Backup::new(host, &c, &Quiet).list().map_err(failed)?;
    Ok(json!({"repositories": repositories, "status": backup_status(host, &c)}))
}

/// The optional `run` of a backup read or write: a backup's name, or none for the newest.
pub fn run_arg(r: &Request) -> Result<Option<String>, AgentError> {
    match r.args.get("run") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(run)) if run == "latest" => Ok(None),
        Some(Value::String(run)) if coolify_dbhost::backup::valid_run(run) => Ok(Some(run.clone())),
        Some(_) => Err(AgentError::invalid("run", "That is not a backup.")),
    }
}

/// `backup_show`: a backup's parts and errors, and where it is stored.
pub fn read_backup_show(host: &dyn Host, r: &Request) -> Result<Value, AgentError> {
    let (_, c, _) = settings::load(host).map_err(failed)?;
    let run = run_arg(r)?;
    Backup::new(host, &c, &Quiet)
        .show(run.as_deref())
        .map_err(|e| {
            if e.to_string() == "no backup found" {
                AgentError::new(ErrorCode::NotFound, "No backup found.")
            } else {
                failed(e)
            }
        })
}

/// `pitr`: the restorable period of each engine and repository.
pub fn read_pitr(host: &dyn Host) -> Result<Value, AgentError> {
    let (_, c, _) = settings::load(host).map_err(failed)?;
    Backup::new(host, &c, &Quiet).pitr().map_err(failed)
}

fn port_arg(r: &Request) -> Result<&str, AgentError> {
    let port = r.str_arg("port")?;
    coolify_dbhost::firewall::parse_port(port).map_err(|m| AgentError::invalid("port", m))?;
    Ok(port)
}

/// The sources of `firewall_allow`.
pub fn sources_arg(r: &Request) -> Result<Vec<String>, AgentError> {
    let list = match r.args.get("sources") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| AgentError::invalid("sources", "sources must list addresses."))?,
        _ => {
            return Err(AgentError::invalid(
                "sources",
                "sources must list addresses.",
            ));
        }
    };
    let mut probe = coolify_dbhost::firewall::CustomRules::default();
    let refs: Vec<&str> = list.iter().map(String::as_str).collect();
    probe
        .allow(port_arg(r)?, &refs)
        .map_err(|m| AgentError::invalid("sources", m))?;
    Ok(list)
}

/// The engines a project can use on this host: on in the settings, and set up by this agent.
pub fn engines(c: &Config) -> Vec<Engine> {
    let mut out = Vec::new();
    if c.mysql_enabled() && available(Module::Mysql) {
        out.push(Engine::Mysql);
    }
    if c.postgres_enabled() && available(Module::Postgresql) {
        out.push(Engine::Postgresql);
    }
    // Each Redis is a container of its own, so there is no server to turn on.
    if available(Module::Redis) {
        out.push(Engine::Redis);
    }
    out
}

/// The engines this agent can set up at all, on or off.
pub fn supported() -> Vec<Engine> {
    Engine::ALL
        .into_iter()
        .filter(|e| {
            available(match e {
                Engine::Mysql => Module::Mysql,
                Engine::Postgresql => Module::Postgresql,
                Engine::Redis => Module::Redis,
            })
        })
        .collect()
}

/// The `project` and `engine` arguments of a project action: a valid name and an engine this host has.
pub fn project_args(r: &Request, c: &Config) -> Result<(String, Engine), AgentError> {
    let name = r.str_arg("project")?;
    if !valid_project_name(name) {
        return Err(AgentError::invalid(
            "project",
            "That is not a project name.",
        ));
    }
    let engine = Engine::parse(r.str_arg("engine")?).ok_or_else(|| {
        AgentError::invalid("engine", "The engine is mysql, postgresql or redis.")
    })?;
    if !engines(c).contains(&engine) {
        return Err(AgentError::new(
            ErrorCode::Refused,
            format!("{} is not set up on this server.", engine.title()),
        ));
    }
    Ok((name.to_owned(), engine))
}

/// Whether the project has a database on the engine.
fn project_exists(host: &dyn Host, name: &str, engine: Engine) -> bool {
    match engine {
        Engine::Mysql => projects::mysql_exists(host, name),
        Engine::Postgresql => pg_projects::exists(host, name),
        Engine::Redis => redis::exists(host, name),
    }
}

fn no_project() -> AgentError {
    AgentError::new(
        ErrorCode::NotFound,
        "This project has no database on that engine.",
    )
}

/// `databases`: one row per project and engine, the state of each engine, and with `all` every database.
pub fn read_databases(host: &dyn Host, r: &Request) -> Result<Value, AgentError> {
    let (_, c, facts) = settings::load(host).map_err(failed)?;
    let on = engines(&c);
    let rows = project_rows(host, &c).map_err(failed)?;
    let state = |on: bool, container: &str| {
        if on {
            docker::health(host, container)
        } else {
            "off".to_owned()
        }
    };
    let mysql_on = on.contains(&Engine::Mysql);
    let postgres_on = on.contains(&Engine::Postgresql);
    let mut out = json!({
        "rows": rows,
        "engines": [
            {"engine": Engine::Mysql, "enabled": mysql_on, "state": state(mysql_on, mysql::CONTAINER)},
            {"engine": Engine::Postgresql, "enabled": postgres_on, "state": state(postgres_on, postgresql::CONTAINER)},
        ],
        "available": on,
        "supported": supported(),
        "redis_memory_mb": c.int("REDIS_MEMORY_MB"),
        "postgres_connections": coolify_dbhost::pgconf::sizing(&c, &facts).connections,
        "public_host": c.get("PUBLIC_HOST"),
        "extensions": coolify_dbhost::postgres::PG_EXTENSIONS,
        // The memory the capacity plan leaves for Redis, for "N more fit".
        "redis_budget_mb": capacity::plan(&c, &facts).ok().map(|p| p.left),
    });
    if r.bool_arg("all")? {
        out["all"] = json!(all_databases(host, &c).map_err(failed)?);
    }
    Ok(out)
}

/// `database_show`: the connection details. They hold the password.
pub fn read_database_show(host: &dyn Host, r: &Request) -> Result<Value, AgentError> {
    let (_, c, _) = settings::load(host).map_err(failed)?;
    let (name, engine) = project_args(r, &c)?;
    if !project_exists(host, &name, engine) {
        return Err(no_project());
    }
    show(host, &name, engine).map_err(failed)
}

/// Every project's row on each engine this host has, by project and engine.
pub fn project_rows(host: &dyn Host, c: &Config) -> io::Result<Vec<rules::DatabaseRow>> {
    let on = engines(c);
    let mut rows = Vec::new();
    if on.contains(&Engine::Mysql) {
        rows.extend(projects::mysql_rows(host, c)?);
    }
    if on.contains(&Engine::Postgresql) {
        rows.extend(pg_projects::rows(host, c)?);
    }
    if on.contains(&Engine::Redis) {
        rows.extend(redis::rows(host)?);
    }
    rows.sort_by(|a, b| (a.project.as_str(), a.engine).cmp(&(b.project.as_str(), b.engine)));
    Ok(rows)
}

/// Every database on each engine this host has, with the project it belongs to.
pub fn all_databases(host: &dyn Host, c: &Config) -> io::Result<Vec<rules::AnyDatabase>> {
    let on = engines(c);
    let mut all = Vec::new();
    if on.contains(&Engine::Mysql) {
        all.extend(projects::mysql_all(host, c)?);
    }
    if on.contains(&Engine::Postgresql) {
        all.extend(pg_projects::all(host, c)?);
    }
    if on.contains(&Engine::Redis) {
        all.extend(redis::all(host)?);
    }
    Ok(all)
}

/// The connection settings of a project's database. They hold the password.
pub fn show(host: &dyn Host, name: &str, engine: Engine) -> io::Result<Value> {
    match engine {
        Engine::Mysql => projects::mysql_show(host, name),
        Engine::Postgresql => pg_projects::show(host, name),
        Engine::Redis => redis::show(host, name),
    }
}

/// Creates the project's database on one engine of the proposal.
pub fn create(
    host: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    p: &rules::Proposal,
    engine: Engine,
) -> io::Result<()> {
    let missing = || io::Error::other("the project has no options for this engine");
    match engine {
        Engine::Mysql => {
            let prefix = p.mysql.as_ref().map_or("", |m| m.prefix.as_str());
            projects::create_mysql(host, log, c, &p.name, prefix)
        }
        Engine::Postgresql => {
            pg_projects::create(host, log, c, p.postgresql.as_ref().ok_or_else(missing)?)
        }
        Engine::Redis => redis::create(host, log, c, p.redis.as_ref().ok_or_else(missing)?),
    }
}

/// The self-test of a project's database on one engine.
pub fn test(
    host: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    name: &str,
    engine: Engine,
) -> io::Result<()> {
    match engine {
        Engine::Mysql => projects::test_mysql(host, log, c, name),
        Engine::Postgresql => pg_projects::test(host, log, c, name),
        Engine::Redis => redis::test(host, log, c, name),
    }
}

/// A new password for a project's database on one engine, set at once.
pub fn rotate(
    host: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    name: &str,
    engine: Engine,
) -> io::Result<()> {
    match engine {
        Engine::Mysql => projects::rotate_mysql(host, log, c, name),
        Engine::Postgresql => pg_projects::rotate(host, log, c, name),
        Engine::Redis => redis::rotate(host, log, c, name),
    }
}

/// An optional number argument: absent or null is `None`.
fn number_arg(r: &Request, key: &str, what: &str) -> Result<Option<u32>, AgentError> {
    match r.args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| AgentError::invalid(key, format!("{what} must be a whole number."))),
    }
}

/// The options of `database_create`, each at its own argument.
pub fn options_arg(r: &Request) -> Result<rules::Options, AgentError> {
    Ok(rules::Options {
        prefix: match r.args.get("prefix") {
            None | Some(Value::Null) => String::new(),
            Some(_) => r.str_arg("prefix")?.to_owned(),
        },
        extensions: r.strings_arg("extensions")?,
        connections: number_arg(r, "connections", "The connection limit")?,
        memory_mb: number_arg(r, "memory_mb", "The memory limit")?,
        cache: r.bool_arg("cache")?,
    })
}

/// The Redis limit of the settings, for a project that names none.
pub fn default_memory_mb(c: &Config) -> u32 {
    // The settings hold 10 to 999999 MB; the fallback is never reached.
    u32::try_from(c.int("REDIS_MEMORY_MB")).unwrap_or(coolify_dbhost::redis::MIN_MEMORY_MB)
}

/// The checked arguments of `database_create`: the name, its engines and their options.
pub fn create_args(
    r: &Request,
    c: &Config,
    facts: &HostFacts,
) -> Result<rules::Proposal, AgentError> {
    let name = r.str_arg("name")?;
    let mut wanted = Vec::new();
    for e in r.strings_arg("engines")? {
        wanted.push(
            Engine::parse(&e)
                .ok_or_else(|| AgentError::invalid("engines", format!("{e} is not an engine.")))?,
        );
    }
    let options = options_arg(r)?;
    let proposal = rules::propose(name, &wanted, &options, &engines(c), default_memory_mb(c))
        .map_err(|problems| {
            problems.into_iter().next().map_or_else(
                || AgentError::new(ErrorCode::Invalid, "The project is not valid."),
                |p| AgentError::invalid(p.field, p.message),
            )
        })?;
    // A role may not hold more connections than the server takes.
    let server = coolify_dbhost::pgconf::sizing(c, facts).connections;
    if let Some(n) = proposal.postgresql.as_ref().and_then(|p| p.connections)
        && i64::from(n) > server
    {
        return Err(AgentError::invalid(
            "connections",
            format!("PostgreSQL takes {server} connections in all; choose at most {server}."),
        ));
    }
    Ok(proposal)
}

/// The project of a Redis action: a valid name with a Redis on this host.
fn redis_project(host: &dyn Host, r: &Request) -> Result<String, AgentError> {
    let name = r.str_arg("project")?;
    if !valid_project_name(name) {
        return Err(AgentError::invalid(
            "project",
            "That is not a project name.",
        ));
    }
    if !redis::exists(host, name) {
        return Err(no_project());
    }
    Ok(name.to_owned())
}

/// The arguments of `database_allow`: the project's Redis, an optional port, and the sources.
pub fn allow_args(
    host: &dyn Host,
    r: &Request,
    c: &Config,
) -> Result<(String, Option<u16>, Vec<String>), AgentError> {
    let name = redis_project(host, r)?;
    let port = match r.args.get("port") {
        None | Some(Value::Null) => None,
        Some(_) => Some(
            coolify_dbhost::firewall::parse_port(port_arg(r)?)
                .map_err(|m| AgentError::invalid("port", m))?
                .0,
        ),
    };
    let sources = match r.args.get("sources") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| AgentError::invalid("sources", "sources must list addresses."))?,
        _ => {
            return Err(AgentError::invalid(
                "sources",
                "sources must list addresses.",
            ));
        }
    };
    // The port guard's own check, on any port, before anything changes.
    let mut probe = coolify_dbhost::firewall::CustomRules::default();
    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
    probe
        .allow(
            &port.map_or_else(
                || c.get("REDIS_PUBLIC_PORT_BASE").to_owned(),
                |p| p.to_string(),
            ),
            &refs,
        )
        .map_err(|m| AgentError::invalid("sources", m))?;
    Ok((name, port, sources))
}

/// The arguments of `database_resize`: the project's Redis and its new limit.
pub fn resize_args(host: &dyn Host, r: &Request) -> Result<(String, u32), AgentError> {
    let name = redis_project(host, r)?;
    let mb = number_arg(r, "memory_mb", "The memory limit")?
        .ok_or_else(|| AgentError::invalid("memory_mb", "Give the memory limit in MB."))?;
    coolify_dbhost::redis::RedisProject::new(&name, mb, false)
        .map_err(|m| AgentError::invalid("memory_mb", m))?;
    Ok((name, mb))
}

/// What a write must satisfy before it becomes a job. The job checks again when it runs.
pub fn precheck(host: &dyn Host, r: &Request, client: Option<IpAddr>) -> Result<(), AgentError> {
    let needs_host = |host: &dyn Host| {
        if settings::exists(host) {
            Ok(())
        } else {
            Err(AgentError::new(
                ErrorCode::Refused,
                "This server is not a database host yet.",
            ))
        }
    };
    match r.action {
        Action::Recover => {
            if let Some(e) = crate::recover::refusal(host) {
                return Err(e);
            }
            crate::recover::input(host, r, client).map(|_| ())
        }
        Action::AgentUpdate => needs_host(host),
        Action::Remove => {
            needs_host(host)?;
            crate::remove::options(r).map(|_| ())
        }
        Action::Preflight => {
            if r.args.contains_key("values") {
                proposal(host, r, Mode::Enroll, client)
                    .map_err(|e| e.map_or_else(|e| e, |p| first_problem(&p)))?;
            }
            Ok(())
        }
        Action::Enroll => {
            check_enrollment(host)?;
            proposal(host, r, Mode::Enroll, client)
                .map(|_| ())
                .map_err(|e| e.map_or_else(|e| e, |p| first_problem(&p)))
        }
        Action::SettingsSet => {
            needs_host(host)?;
            proposal(host, r, Mode::Settings, client)
                .map(|_| ())
                .map_err(|e| e.map_or_else(|e| e, |p| first_problem(&p)))
        }
        Action::Module => {
            let name = r.str_arg("module")?;
            let module = Module::parse(name).ok_or_else(|| {
                AgentError::invalid("module", format!("{name} is not a component."))
            })?;
            if !available(module) {
                return Err(AgentError::new(
                    ErrorCode::Refused,
                    format!("This agent cannot set up {}.", module.title()),
                ));
            }
            if module != Module::Preflight {
                needs_host(host)?;
            }
            Ok(())
        }
        Action::FirewallAllow => {
            needs_host(host)?;
            sources_arg(r).map(|_| ())
        }
        Action::FirewallDeny => {
            needs_host(host)?;
            port_arg(r).map(|_| ())
        }
        Action::DatabaseCreate => {
            needs_host(host)?;
            let (_, c, facts) = settings::load(host).map_err(failed)?;
            create_args(r, &c, &facts).map(|_| ())
        }
        Action::DatabaseAllow => {
            needs_host(host)?;
            let (_, c, _) = settings::load(host).map_err(failed)?;
            if c.get("PUBLIC_HOST").is_empty() {
                return Err(AgentError::new(
                    ErrorCode::Refused,
                    "Set the public host name first: clients outside this server verify it against the certificate.",
                ));
            }
            allow_args(host, r, &c).map(|_| ())
        }
        Action::DatabaseDeny => {
            needs_host(host)?;
            redis_project(host, r).map(|_| ())
        }
        Action::DatabaseResize => {
            needs_host(host)?;
            resize_args(host, r).map(|_| ())
        }
        Action::DatabaseTest | Action::DatabaseRotate | Action::DatabaseDelete => {
            needs_host(host)?;
            let (_, c, _) = settings::load(host).map_err(failed)?;
            let (name, engine) = project_args(r, &c)?;
            if !project_exists(host, &name, engine) {
                return Err(no_project());
            }
            if r.action == Action::DatabaseDelete {
                r.bool_arg("drop")?;
            }
            if matches!(r.action, Action::DatabaseRotate | Action::DatabaseDelete)
                && !r.confirmed(&name)
            {
                return Err(AgentError::invalid(
                    "confirm",
                    "Type the project name to confirm.",
                ));
            }
            Ok(())
        }
        Action::BackupRun | Action::BackupVerify | Action::BackupFreeSpace | Action::BackupSync => {
            needs_host(host)?;
            let (_, c, _) = settings::load(host).map_err(failed)?;
            if !c.backups_enabled() {
                return Err(AgentError::new(
                    ErrorCode::Refused,
                    "Backups are off. Turn on backups on this server or in S3 first.",
                ));
            }
            if r.action == Action::BackupSync && !(c.local_enabled() && c.s3_enabled()) {
                return Err(AgentError::new(
                    ErrorCode::Refused,
                    "A copy to S3 needs backups on this server and in S3.",
                ));
            }
            if r.action == Action::BackupVerify {
                run_arg(r)?;
            }
            Ok(())
        }
        Action::BackupUnpause => needs_host(host),
        Action::Restore => {
            needs_host(host)?;
            let spec = restore_args(host, r)?;
            // A request names its backup and where it is; the command line does not.
            spec.check_request()
                .map_err(|e| AgentError::invalid(e.field, e.message))?;
            let expected = spec.confirmation();
            if !r.confirmed(&expected) {
                return Err(AgentError::invalid(
                    "confirm",
                    format!("Type {expected} to confirm."),
                ));
            }
            Ok(())
        }
        Action::DatabaseExport => {
            needs_host(host)?;
            export_args(host, r).map(|_| ())
        }
        Action::DatabaseImport => {
            // A refused import leaves nothing behind: the uploaded file goes too.
            let refused = |e: AgentError| {
                if let Some(path) = r
                    .args
                    .get("upload")
                    .and_then(Value::as_str)
                    .and_then(coolify_dbhost::restore::import_path)
                {
                    let _ = host.remove_file(&path);
                }
                e
            };
            needs_host(host).map_err(refused)?;
            let (_, db, _) = import_args(host, r).map_err(refused)?;
            if !r.confirmed(&db) {
                return Err(refused(AgentError::invalid(
                    "confirm",
                    "Type the database name to confirm.",
                )));
            }
            Ok(())
        }
        Action::MaintenanceRun => {
            needs_host(host)?;
            maintenance_args(r).map(|_| ())
        }
        Action::AlertTest => {
            needs_host(host)?;
            let (_, c, _) = settings::load(host).map_err(failed)?;
            if c.get("ALERT_WEBHOOK_URL").is_empty() {
                return Err(AgentError::new(
                    ErrorCode::Refused,
                    "Set ALERT_WEBHOOK_URL first: without it, alerts are only written to the journal.",
                ));
            }
            Ok(())
        }
        Action::KeySaved => {
            needs_host(host)?;
            if !host.exists(coolify_dbhost::backup::BACKUP_KEY) {
                return Err(AgentError::new(
                    ErrorCode::Refused,
                    "This server has no backup key yet. Turn on backups first.",
                ));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// `maintenance_run`: `mode` (window, certificates or cleanup; the window by default), `restart` and `skip_check`.
pub fn maintenance_args(r: &Request) -> Result<crate::maintenance::Options, AgentError> {
    use crate::maintenance::{Mode as Window, Options};
    let mode = match r.args.get("mode") {
        None | Some(Value::Null) => Window::Window,
        Some(Value::String(m)) => Window::parse(m).ok_or_else(|| {
            AgentError::invalid("mode", "mode is window, certificates or cleanup.")
        })?,
        Some(_) => {
            return Err(AgentError::invalid(
                "mode",
                "mode is window, certificates or cleanup.",
            ));
        }
    };
    let force_restart = r.bool_arg("restart")?;
    let skip_check = r.bool_arg("skip_check")?;
    if mode != Window::Window && (force_restart || skip_check) {
        return Err(AgentError::invalid(
            "mode",
            "restart and skip_check are options of the whole window.",
        ));
    }
    Ok(Options {
        mode,
        skip_check,
        force_restart,
    })
}

/// The restarts that wait for the maintenance window or for "Apply Now": the module to run again with `apply_now`, and
/// for a Redis its project.
pub fn waiting_restarts(host: &dyn Host) -> Vec<Value> {
    let mut out = Vec::new();
    if host.exists(&mysql::restart_flag()) {
        out.push(json!({"module": "mysql", "title": "MySQL"}));
    }
    if host.exists(&postgresql::restart_flag()) {
        out.push(json!({"module": "postgresql", "title": "PostgreSQL"}));
    }
    // The Redis component applies every waiting restart at once, so they are one entry that names them all.
    let waiting: Vec<String> = redis::names(host)
        .into_iter()
        .filter(|name| {
            host.exists(&format!(
                "{}/.restart-required",
                coolify_dbhost::redis::dir(name)
            ))
        })
        .collect();
    if !waiting.is_empty() {
        let title = match waiting.as_slice() {
            [one] => format!("Redis of {one}"),
            [rest @ .., last] => format!("Redis of {} and {last}", rest.join(", ")),
            [] => String::new(),
        };
        out.push(json!({"module": "redis", "projects": waiting, "title": title}));
    }
    out
}

/// The health checks and the maintenance window: whether they are set up, when they run next, when the window ran last.
fn monitoring_status(host: &dyn Host, c: &Config) -> Value {
    let installed = host.exists(&format!(
        "/etc/systemd/system/{}.timer",
        crate::watchdog::UNIT
    ));
    let last_window = host
        .read_file(&format!(
            "{}/{}",
            paths::STATE_DIR,
            crate::maintenance::LAST_RUN_FILE
        ))
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(0);
    json!({
        "installed": installed,
        "alerts": !c.get("ALERT_WEBHOOK_URL").is_empty(),
        "schedule": c.get("MAINTENANCE_ONCALENDAR"),
        "restart_policy": c.get("MAINTENANCE_RESTART"),
        "next_window": if installed { next_elapse(host, crate::maintenance::UNIT) } else { 0 },
        "last_window": last_window,
        "next_check": if installed { next_elapse(host, crate::watchdog::UNIT) } else { 0 },
        "open": crate::watchdog::open_problems(host).len(),
    })
}

/// A restore's spec, from the request's arguments: every rule between them, and the engine it needs set up here.
pub fn restore_args(host: &dyn Host, r: &Request) -> Result<Spec, AgentError> {
    let (_, c, _) = settings::load(host).map_err(failed)?;
    let spec = Spec::from_args(&r.args, chrono::Utc::now())
        .map_err(|e| AgentError::invalid(e.field, e.message))?;
    let needed = match spec.part {
        Part::MysqlServer | Part::MysqlDatabase(_) => Some(Engine::Mysql),
        Part::PostgresqlServer | Part::PostgresqlDatabase(_) => Some(Engine::Postgresql),
        Part::Redis(_) => Some(Engine::Redis),
        Part::Everything => None,
    };
    if let Some(engine) = needed.filter(|e| !engines(&c).contains(e)) {
        return Err(AgentError::new(
            ErrorCode::Refused,
            format!("{} is not set up on this server.", engine.title()),
        ));
    }
    if spec.part != Part::PostgresqlServer && !host.exists(coolify_dbhost::backup::BACKUP_KEY) {
        return Err(AgentError::new(
            ErrorCode::Refused,
            "This server has no backup key. Put the saved key back first.",
        ));
    }
    if spec.from == Some(coolify_dbhost::backup::Repository::S3) && !c.s3_configured() {
        return Err(AgentError::invalid(
            "from",
            "S3 is not configured on this server.",
        ));
    }
    Ok(spec)
}

/// The engine and database of an export or an import: MySQL or PostgreSQL, a name a restore could write, and, when
/// the request names a project, one of its databases.
fn dump_target(host: &dyn Host, r: &Request, c: &Config) -> Result<(Engine, String), AgentError> {
    let engine = match Engine::parse(r.str_arg("engine")?) {
        Some(e @ (Engine::Mysql | Engine::Postgresql)) => e,
        _ => {
            return Err(AgentError::invalid(
                "engine",
                "Export and import work with MySQL and PostgreSQL; a Redis is in the backups.",
            ));
        }
    };
    if !engines(c).contains(&engine) {
        return Err(AgentError::new(
            ErrorCode::Refused,
            format!("{} is not set up on this server.", engine.title()),
        ));
    }
    let db = r.str_arg("database")?;
    let valid = match engine {
        Engine::Mysql => coolify_dbhost::restore::valid_mysql_database(db),
        _ => coolify_dbhost::restore::valid_pg_database(db),
    };
    if !valid {
        return Err(AgentError::invalid(
            "database",
            "That is not a database name.",
        ));
    }
    if let Some(project) = r.args.get("project").and_then(Value::as_str) {
        let owns = match engine {
            Engine::Mysql => projects::load(host, project).is_ok_and(|(p, _)| p.owns(db)),
            _ => pg_projects::load(host, project).is_ok_and(|(p, _)| p.database == db),
        };
        if !owns {
            return Err(AgentError::invalid(
                "database",
                "That database does not belong to the project.",
            ));
        }
    }
    Ok((engine, db.to_owned()))
}

/// An export: the database must exist; returns its size, for the free-space check.
pub fn export_args(host: &dyn Host, r: &Request) -> Result<(Engine, String, u64), AgentError> {
    let (_, c, _) = settings::load(host).map_err(failed)?;
    let (engine, db) = dump_target(host, r, &c)?;
    let found = all_databases(host, &c)
        .map_err(failed)?
        .into_iter()
        .find(|d| d.engine == engine && d.database == db)
        .ok_or_else(|| AgentError::new(ErrorCode::NotFound, "There is no such database."))?;
    Ok((engine, db, found.bytes))
}

/// An import: the uploaded file must be on the server, and the database name typed.
pub fn import_args(host: &dyn Host, r: &Request) -> Result<(Engine, String, String), AgentError> {
    let (_, c, _) = settings::load(host).map_err(failed)?;
    let (engine, db) = dump_target(host, r, &c)?;
    let path = coolify_dbhost::restore::import_path(r.str_arg("upload")?)
        .ok_or_else(|| AgentError::invalid("upload", "That is not an upload."))?;
    if !host.exists(&path) {
        return Err(AgentError::invalid(
            "upload",
            "The uploaded file is not on the server; upload it again.",
        ));
    }
    Ok((engine, db, path))
}

/// The client address of the request's connection, if any.
pub fn client(ssh_connection: Option<&str>) -> Option<IpAddr> {
    ssh_connection.and_then(access::ssh_client)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::testing::Fake;
    use coolify_dbhost::config::{HostEnv, HostFacts};

    #[test]
    fn the_placement_must_fit_the_server() {
        let plain = Fake::default();
        assert!(!runs_coolify(&plain));
        assert_eq!(placement_refusal(&plain, Placement::Dedicated), None);
        let p = placement_refusal(&plain, Placement::Shared).unwrap();
        assert_eq!(p.key.as_deref(), Some("HOST_PLACEMENT"));
        assert!(p.message.contains("does not run on this server"));

        let coolify = Fake::default();
        coolify.answer("docker ps --all --filter name=^coolify$", 0, "coolify\n");
        assert!(runs_coolify(&coolify));
        assert_eq!(placement_refusal(&coolify, Placement::Shared), None);
        let p = placement_refusal(&coolify, Placement::Dedicated).unwrap();
        assert!(p.message.contains("Coolify runs on this server"));
    }

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    #[test]
    fn the_ca_is_read_from_the_clients_copy_and_only_when_it_is_a_certificate() {
        let h = Fake::default();
        let missing = read_ca(&h).unwrap_err();
        assert_eq!(missing.code, ErrorCode::NotFound);
        h.file(paths::CA_HOST_PATH, "not a certificate");
        assert_eq!(read_ca(&h).unwrap_err().code, ErrorCode::Failed);
        let pem = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
        h.file(paths::CA_HOST_PATH, pem);
        assert_eq!(read_ca(&h).unwrap(), json!({ "pem": pem }));
    }

    #[test]
    fn the_backup_status_says_when_the_timers_fire_next_as_systemd_computed_it() {
        let h = Fake::default();
        h.answer(
            "systemctl show coolify-dbhost-backup.timer --property=NextElapseUSecRealtime",
            0,
            "@1796349607\n",
        )
        .answer(
            "systemctl show coolify-dbhost-backup-verify.timer --property=NextElapseUSecRealtime",
            0,
            "\n",
        );
        let s = backup_status(&h, &config("BACKUP_LOCAL_ENABLED=true\n"));
        assert_eq!(s["next"], 1_796_349_607);
        // Not scheduled (yet): no time rather than a guess.
        assert_eq!(s["next_check"], 0);
        assert_eq!(s["schedule"], "*-*-* 02:00:00 UTC");
        // Off, the timers are not asked.
        let h = Fake::default();
        let s = backup_status(&h, &config(""));
        assert_eq!(
            (s["next"].clone(), s["next_check"].clone()),
            (json!(0), json!(0))
        );
        assert!(!h.ran("systemctl show"));
    }

    #[test]
    fn waiting_redis_restarts_are_one_entry_that_names_them_all() {
        let h = Fake::default();
        assert!(waiting_restarts(&h).is_empty());
        h.file(&mysql::restart_flag(), "");
        h.answer(
            "find /data/redis",
            0,
            "/data/redis/crm\n/data/redis/shop\n/data/redis/blog\n",
        );
        for name in ["crm", "shop"] {
            h.file(
                &format!("{}/.restart-required", coolify_dbhost::redis::dir(name)),
                "",
            );
        }
        assert_eq!(
            waiting_restarts(&h),
            vec![
                json!({"module": "mysql", "title": "MySQL"}),
                json!({"module": "redis", "projects": ["crm", "shop"], "title": "Redis of crm and shop"}),
            ]
        );
    }
}
