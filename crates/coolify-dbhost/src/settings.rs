//! A change of `host.env`, as enrollment and the settings page send it: checked the same way by coolify-rs and the
//! agent (ADR 0016).
//!
//! Enrollment may set every key. The settings page may set only the allowlist of [`crate::config::SETTINGS`]; the
//! other keys are fixed after setup. Secrets travel in the request's `secrets`, never in `args`.

use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::access;
use crate::config::{
    Config, HostEnv, HostFacts, KEYS, Module, Placement, Problem, find, modules_for, safe_text,
    setting_allowed, validate,
};
use crate::protocol::Secrets;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// A new host: every key, starting from nothing.
    Enroll,
    /// An enrolled host: the allowlist, starting from its `host.env`.
    Settings,
}

/// The new settings and what changed.
#[derive(Debug, Clone)]
pub struct Proposal {
    pub env: HostEnv,
    pub config: Config,
    /// The keys whose value changed, in [`KEYS`] order.
    pub changed: Vec<String>,
    /// The components that run again for them.
    pub modules: Vec<Module>,
}

fn strings(args: &Map<String, Value>, key: &str) -> Result<Vec<(String, String)>, Problem> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(m)) => m
            .iter()
            .map(|(k, v)| match v {
                Value::String(s) => Ok((k.clone(), s.clone())),
                Value::Bool(b) => Ok((k.clone(), b.to_string())),
                Value::Number(n) => Ok((k.clone(), n.to_string())),
                _ => Err(Problem::at(k, format!("{k} must be text"))),
            })
            .collect(),
        Some(_) => Err(Problem {
            key: None,
            message: format!("{key} must be an object"),
        }),
    }
}

fn names(args: &Map<String, Value>, key: &str) -> Result<Vec<String>, Problem> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str().map(str::to_owned).ok_or_else(|| Problem {
                    key: None,
                    message: format!("{key} must list setting names"),
                })
            })
            .collect(),
        Some(_) => Err(Problem {
            key: None,
            message: format!("{key} must list setting names"),
        }),
    }
}

/// What a request sets and removes, once its shape is checked.
struct Change {
    sets: BTreeMap<String, String>,
    remove: Vec<String>,
}

fn change(
    mode: Mode,
    args: &Map<String, Value>,
    secrets: &Secrets,
) -> Result<Change, Vec<Problem>> {
    let mut problems = Vec::new();
    let values = strings(args, "values").unwrap_or_else(|p| {
        problems.push(p);
        Vec::new()
    });
    let remove = names(args, "remove").unwrap_or_else(|p| {
        problems.push(p);
        Vec::new()
    });
    let mut sets: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in values {
        match find(&k) {
            None => problems.push(Problem::at(
                &k,
                format!("{k} is not a setting of coolify-dbhost"),
            )),
            Some(key) if key.secret => problems.push(Problem::at(
                &k,
                format!("{k} is a secret and is sent apart from the other settings"),
            )),
            Some(_) => {
                sets.insert(k, v);
            }
        }
    }
    for k in secrets.keys() {
        match find(k) {
            Some(key) if key.secret => {
                sets.insert(k.to_owned(), secrets.get(k).unwrap_or_default().to_owned());
            }
            _ => problems.push(Problem::at(k, format!("{k} is not a secret setting"))),
        }
    }
    for k in &remove {
        if find(k).is_none() {
            problems.push(Problem::at(
                k,
                format!("{k} is not a setting of coolify-dbhost"),
            ));
        } else if sets.contains_key(k) {
            problems.push(Problem::at(
                k,
                format!("{k} cannot be set and removed at once"),
            ));
        }
    }
    for (k, v) in &sets {
        let allowed = match mode {
            Mode::Settings => setting_allowed(k, v),
            Mode::Enroll if safe_text(v) => Ok(()),
            Mode::Enroll => Err(format!("invalid value for {k}")),
        };
        if let Err(m) = allowed {
            problems.push(Problem::at(k, m));
        }
    }
    if mode == Mode::Settings {
        for k in &remove {
            if find(k).is_some() && crate::config::setting(k).is_none() {
                problems.push(Problem::at(k, format!("{k} is fixed after setup")));
            }
        }
    }
    if problems.is_empty() {
        Ok(Change { sets, remove })
    } else {
        Err(problems)
    }
}

/// The checks that need neither the server's `host.env` nor its hardware: known keys, secrets only in `secrets`,
/// and the settings page's allowlist. coolify-rs runs them before it reaches the server; [`propose`] runs them too.
pub fn shape(mode: Mode, args: &Map<String, Value>, secrets: &Secrets) -> Vec<Problem> {
    change(mode, args, secrets).err().unwrap_or_default()
}

/// Applies `args` (`values` and `remove`) and `secrets` to `base`, and checks the result.
///
/// `client` is the address coolify-rs connects from, when the side that checks knows it: the lockout guard
/// refuses an `SSH_ALLOWED_CIDRS` that leaves it out, and adds it to `FAIL2BAN_IGNORE_IPS` at enrollment.
pub fn propose(
    base: &HostEnv,
    mode: Mode,
    args: &Map<String, Value>,
    secrets: &Secrets,
    facts: &HostFacts,
    client: Option<IpAddr>,
) -> Result<Proposal, Vec<Problem>> {
    let Change { sets, remove } = change(mode, args, secrets)?;

    let mut env = match mode {
        Mode::Enroll => HostEnv::default(),
        Mode::Settings => base.clone(),
    };
    for (k, v) in &sets {
        env.set(k, v.clone());
    }
    for k in &remove {
        env.remove(k);
    }
    // A shared host leaves fail2ban alone (ADR 0021).
    if mode == Mode::Enroll
        && !Config::resolve(&env, facts).shared()
        && let Some(ip) = client
    {
        let ignored = access::with_ignored(env.get("FAIL2BAN_IGNORE_IPS").unwrap_or_default(), ip);
        env.set("FAIL2BAN_IGNORE_IPS", ignored);
    }
    let config = Config::resolve(&env, facts);
    let mut problems = validate(&config);
    problems.extend(placement_problems(&env, config.placement()));
    if let Some(p) = access::lockout_problem(&config, client) {
        problems.push(p);
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    let before = Config::resolve(base, facts);
    let changed: Vec<String> = KEYS
        .iter()
        .map(|k| k.name)
        .filter(|k| {
            mode == Mode::Enroll || before.get(k) != config.get(k) || base.get(k) != env.get(k)
        })
        .filter(|k| mode == Mode::Settings || env.get(k).is_some())
        .map(str::to_owned)
        .collect();
    let modules = match mode {
        Mode::Enroll => Module::ALL.to_vec(),
        Mode::Settings => modules_for(changed.iter().map(String::as_str)),
    };
    Ok(Proposal {
        env,
        config,
        changed,
        modules,
    })
}

/// The settings a host of this placement does not use, set away from their defaults (ADR 0021): a shared host leaves
/// the server's own configuration alone, and only a shared host has a memory share.
pub fn placement_problems(env: &HostEnv, placement: Placement) -> Vec<Problem> {
    KEYS.iter()
        .filter(|k| !placement.offers(k.name))
        .filter(|k| env.get(k.name).is_some_and(|v| !v.is_empty() && v != k.default))
        .map(|k| {
            let why = match placement {
                Placement::Shared => {
                    "configures the server itself, which a database host on the server Coolify runs on leaves unchanged"
                }
                Placement::Dedicated => "applies only to a database host on the server Coolify runs on",
            };
            Problem::at(k.name, format!("{} {why}", k.name))
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    const FACTS: HostFacts = HostFacts {
        ram_mb: 7923,
        cpus: 4,
        disk_gb: 150,
    };

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn keys(problems: &[Problem]) -> Vec<String> {
        problems
            .iter()
            .map(|p| p.key.clone().unwrap_or_default())
            .collect()
    }

    #[test]
    fn enrollment_sets_any_key_and_ignores_coolify_rs_in_fail2ban() {
        let mut secrets = Secrets::default();
        secrets.insert(
            "ALERT_WEBHOOK_URL",
            "https://hooks.example.test/x".to_owned(),
        );
        let p = propose(
            &HostEnv::default(),
            Mode::Enroll,
            &args(json!({"values": {"PUBLIC_HOST": "db.example.com", "SWAP_SIZE_MB": 2048, "MANAGED_MYSQL_ENABLED": false}})),
            &secrets,
            &FACTS,
            "203.0.113.5".parse().ok(),
        )
        .unwrap();
        assert_eq!(p.env.get("PUBLIC_HOST"), Some("db.example.com"));
        assert_eq!(p.env.get("SWAP_SIZE_MB"), Some("2048"));
        assert_eq!(p.env.get("FAIL2BAN_IGNORE_IPS"), Some("203.0.113.5"));
        assert_eq!(
            p.env.get("ALERT_WEBHOOK_URL"),
            Some("https://hooks.example.test/x")
        );
        assert!(!p.config.mysql_enabled());
        assert_eq!(p.modules, Module::ALL.to_vec());
    }

    #[test]
    fn a_shared_host_keeps_coolify_rs_out_of_fail2ban_and_refuses_the_servers_own_settings() {
        let p = propose(
            &HostEnv::default(),
            Mode::Enroll,
            &args(json!({"values": {"HOST_PLACEMENT": "shared", "SHARED_MEMORY_PERCENT": "40", "SERVER_TIMEZONE": "UTC"}})),
            &Secrets::default(),
            &FACTS,
            "10.0.1.5".parse().ok(),
        )
        .unwrap();
        assert!(p.config.shared());
        assert_eq!(p.env.get("FAIL2BAN_IGNORE_IPS"), None);
        assert_eq!(p.config.memory_mb(&FACTS), 7923 * 40 / 100);

        let e = propose(
            &HostEnv::default(),
            Mode::Enroll,
            &args(json!({"values": {"HOST_PLACEMENT": "shared", "SSH_HARDENING": "force", "APT_UPGRADE": "true", "SWAP_SIZE_MB": "1024"}})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap_err();
        assert_eq!(keys(&e), ["SWAP_SIZE_MB", "SSH_HARDENING"]);
        assert!(
            e[0].message.contains("leaves unchanged"),
            "{}",
            e[0].message
        );
    }

    #[test]
    fn a_dedicated_host_has_no_memory_share() {
        let e = propose(
            &HostEnv::default(),
            Mode::Enroll,
            &args(json!({"values": {"SHARED_MEMORY_PERCENT": "40"}})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap_err();
        assert_eq!(keys(&e), ["SHARED_MEMORY_PERCENT"]);
        let base = HostEnv::parse("HOST_PLACEMENT=dedicated\n").unwrap();
        let e = propose(
            &base,
            Mode::Settings,
            &args(json!({"values": {"SHARED_MEMORY_PERCENT": "60"}})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap_err();
        assert_eq!(keys(&e), ["SHARED_MEMORY_PERCENT"]);
    }

    #[test]
    fn the_placement_is_fixed_after_setup_and_the_share_is_not() {
        let base = HostEnv::parse("HOST_PLACEMENT=shared\n").unwrap();
        let e = propose(
            &base,
            Mode::Settings,
            &args(json!({"values": {"HOST_PLACEMENT": "dedicated"}})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap_err();
        assert_eq!(keys(&e), ["HOST_PLACEMENT"]);
        // Nor reset to the default by removing it: a shared host would be hardened as a dedicated one.
        let e = propose(
            &base,
            Mode::Settings,
            &args(json!({"remove": ["HOST_PLACEMENT"]})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap_err();
        assert_eq!(keys(&e), ["HOST_PLACEMENT"]);
        let p = propose(
            &base,
            Mode::Settings,
            &args(json!({"values": {"SHARED_MEMORY_PERCENT": "60"}})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap();
        assert!(p.changed.contains(&"SHARED_MEMORY_PERCENT".to_owned()));
        assert_eq!(p.modules, [Module::Mysql, Module::Postgresql]);
    }

    #[test]
    fn secrets_never_travel_in_args() {
        let e = propose(
            &HostEnv::default(),
            Mode::Enroll,
            &args(json!({"values": {"BACKUP_S3_SECRET_ACCESS_KEY": "x", "NOPE": "1"}})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap_err();
        assert_eq!(keys(&e), ["BACKUP_S3_SECRET_ACCESS_KEY", "NOPE"]);
        let mut secrets = Secrets::default();
        secrets.insert("PUBLIC_HOST", "x".to_owned());
        let e = propose(
            &HostEnv::default(),
            Mode::Enroll,
            &Map::new(),
            &secrets,
            &FACTS,
            None,
        )
        .unwrap_err();
        assert_eq!(e[0].message, "PUBLIC_HOST is not a secret setting");
    }

    #[test]
    fn the_settings_page_changes_only_the_allowlist() {
        let base =
            HostEnv::parse("PUBLIC_HOST=db.example.com\nBACKUP_LOCAL_ENABLED=true\n").unwrap();
        let e = propose(
            &base,
            Mode::Settings,
            &args(json!({"values": {"MANAGED_MYSQL_ENABLED": "false", "MYSQL_TRUSTED_SOURCES": "0.0.0.0/0"}})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap_err();
        assert_eq!(
            e.iter().map(|p| p.message.as_str()).collect::<Vec<_>>(),
            [
                "invalid value for MANAGED_MYSQL_ENABLED",
                "'0.0.0.0/0' is not an IP address or network (a /0 network is refused)"
            ]
        );
        let p = propose(
            &base,
            Mode::Settings,
            &args(json!({"values": {"MYSQL_TRUSTED_SOURCES": "203.0.113.0/24", "BACKUP_LOCAL_ENABLED": "true"}})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap();
        assert_eq!(p.changed, ["MYSQL_TRUSTED_SOURCES"]);
        assert_eq!(p.modules, [Module::Mysql]);
        assert_eq!(p.env.get("PUBLIC_HOST"), Some("db.example.com"));
    }

    #[test]
    fn removing_a_secret_and_the_cross_checks() {
        let base = HostEnv::parse(
            "BACKUP_S3_ENABLED=true\nBACKUP_S3_BUCKET=example-backups\nBACKUP_S3_ACCESS_KEY_ID=ID\nBACKUP_S3_SECRET_ACCESS_KEY=secret\n",
        )
        .unwrap();
        let e = propose(
            &base,
            Mode::Settings,
            &args(json!({"remove": ["BACKUP_S3_SECRET_ACCESS_KEY"]})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap_err();
        assert!(
            e.iter().any(|p| p.message.contains("belong together")),
            "{e:?}"
        );
        let e = propose(
            &base,
            Mode::Settings,
            &args(json!({"remove": ["SWAP_SIZE_MB"]})),
            &Secrets::default(),
            &FACTS,
            None,
        )
        .unwrap_err();
        assert_eq!(e[0].message, "SWAP_SIZE_MB is fixed after setup");
    }

    #[test]
    fn the_lockout_guard_refuses_a_list_without_coolify_rs() {
        let e = propose(
            &HostEnv::default(),
            Mode::Enroll,
            &args(json!({"values": {"SSH_ALLOWED_CIDRS": "198.51.100.0/24"}})),
            &Secrets::default(),
            &FACTS,
            "203.0.113.5".parse().ok(),
        )
        .unwrap_err();
        assert_eq!(keys(&e), ["SSH_ALLOWED_CIDRS"]);
    }

    #[test]
    fn the_shape_check_needs_no_server() {
        let mut secrets = Secrets::default();
        secrets.insert("PUBLIC_HOST", "x".to_owned());
        let p = shape(
            Mode::Settings,
            &args(
                json!({"values": {"SWAP_SIZE_MB": "2048", "MYSQL_TRUSTED_SOURCES": "203.0.113.0/24"}, "remove": ["NOPE"]}),
            ),
            &secrets,
        );
        assert_eq!(keys(&p), ["PUBLIC_HOST", "NOPE", "SWAP_SIZE_MB"]);
        assert!(
            shape(
                Mode::Enroll,
                &args(json!({"values": {"SWAP_SIZE_MB": "2048"}})),
                &Secrets::default()
            )
            .is_empty()
        );
    }
}
