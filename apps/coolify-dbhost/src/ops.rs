//! The reads that answer at once, and the checks a write passes before it becomes a job (ADR 0016, section 6.2).

use std::net::IpAddr;

use coolify_dbhost::capacity;
use coolify_dbhost::config::{Config, HostFacts, Module, Problem};
use coolify_dbhost::protocol::{Action, AgentError, ErrorCode, Request};
use coolify_dbhost::settings::{Mode, Proposal, propose};
use coolify_dbhost::{access, paths};
use serde_json::{Value, json};

use crate::host::Host;
use crate::{firewall, lockout, settings};

/// The setup components this agent carries. The others are skipped by enrollment and refused as a module.
pub const AVAILABLE: &[Module] = &[Module::Preflight, Module::Harden];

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

fn modules_json(modules: &[Module]) -> Value {
    Value::Array(
        modules
            .iter()
            .map(|m| {
                json!({
                    "module": m,
                    "title": m.title(),
                    "description": m.description(),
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
    Ok(match proposal(host, r, mode, client) {
        Ok((p, facts)) => json!({
            "ok": true,
            "problems": [],
            "changed": p.changed,
            "modules": modules_json(&p.modules),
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
    Ok(json!({
        "enrolled": enrolled(host),
        "facts": facts,
        "memory": {"total_mb": meminfo(&mem, "MemTotal"), "available_mb": meminfo(&mem, "MemAvailable")},
        "disk": {"size_gb": disk.first(), "used_gb": disk.get(1), "available_gb": disk.get(2)},
        "load": load,
        "uptime_seconds": uptime,
        "capacity": plan_json(&config, &facts),
        "guard": if installed { json!(firewall::state(host, &config)) } else { json!([]) },
        "backups": {
            "local": config.get("BACKUP_LOCAL_ENABLED") == "true",
            "s3": config.get("BACKUP_S3_ENABLED") == "true",
        },
        "reboot_required": host.exists("/var/run/reboot-required"),
        "lockout_rollback": lockout::last_rollback(host),
        "available": AVAILABLE,
    }))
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
        Action::Preflight => {
            if r.args.contains_key("values") {
                proposal(host, r, Mode::Enroll, client)
                    .map_err(|e| e.map_or_else(|e| e, |p| first_problem(&p)))?;
            }
            Ok(())
        }
        Action::Enroll => {
            if enrolled(host) {
                return Err(AgentError::new(
                    ErrorCode::Conflict,
                    "This server is already a database host; change its settings instead.",
                ));
            }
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
        _ => Ok(()),
    }
}

/// The client address of the request's connection, if any.
pub fn client(ssh_connection: Option<&str>) -> Option<IpAddr> {
    ssh_connection.and_then(access::ssh_client)
}
