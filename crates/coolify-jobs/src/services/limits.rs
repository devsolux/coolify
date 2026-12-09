//! Default resource limits and capacity warnings for services (ADR 0019).
//!
//! Off unless `COOLIFY_RS_SERVICE_LIMITS=on`; while it is off nothing here runs and a service starts as
//! upstream's does. When it is on, each start of a service:
//!
//! - gives every container of the Compose file written to the server a memory, process and (when
//!   configured) CPU cap for each dimension it declares nothing for ([`cap`]); the stored Compose file
//!   keeps upstream's bytes;
//! - adds up the memory the running resources of the server claim and reports it ([`capacity`]);
//! - warns when the template is for another CPU architecture ([`arch_warning`]).
//!
//! The functions here are pure: the start paths in `services/mod.rs` load what they need.

use coolify_compat::yaml::{self, PhpValue};
use coolify_remote::shell::quote;
use serde_json::Value;

use crate::compose_parser::{php, validate};

/// The switch.
pub const SWITCH_ENV: &str = "COOLIFY_RS_SERVICE_LIMITS";
/// Memory cap of one container, in percent of the server's memory.
pub const MEMORY_CAP_ENV: &str = "COOLIFY_RS_SERVICE_MEMORY_CAP";
/// Process cap of one container.
pub const PIDS_CAP_ENV: &str = "COOLIFY_RS_SERVICE_PIDS_CAP";
/// CPU cap of one container, in percent of the server's CPUs; unset means none.
pub const CPU_CAP_ENV: &str = "COOLIFY_RS_SERVICE_CPU_CAP";

const MIB: u64 = 1024 * 1024;
/// What a resource that declares no memory counts for in the capacity total.
pub const MEMORY_FLOOR: u64 = 256 * MIB;
/// The share of the server's memory above which the capacity line is a warning.
pub const WARN_PERCENT: u64 = 90;
/// The smallest CPU cap written.
const MIN_CPUS: f64 = 0.5;

/// The keys that make a dimension declared: top-level keys of a container, then paths under
/// `deploy.resources`.
const MEMORY_KEYS: (&[&str], &[&str]) = (
    &["mem_limit", "memswap_limit", "mem_reservation"],
    &["limits.memory", "reservations.memory"],
);
const PIDS_KEYS: (&[&str], &[&str]) = (&["pids_limit"], &["limits.pids"]);
const CPU_KEYS: (&[&str], &[&str]) = (
    &[
        "cpus",
        "cpu_quota",
        "cpu_period",
        "cpu_count",
        "cpu_percent",
        "cpuset",
    ],
    &["limits.cpus"],
);

/// What the environment configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub memory_cap_percent: u32,
    pub pids_cap: u32,
    pub cpu_cap_percent: Option<u32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            memory_cap_percent: 75,
            pids_cap: 4096,
            cpu_cap_percent: None,
        }
    }
}

impl Settings {
    /// The settings from the environment, `None` while the switch is off. The caps are read only
    /// when it is on; an invalid value is an error that names its variable.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        let get = |key: &str| {
            get(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        match get(SWITCH_ENV).map(|v| v.to_ascii_lowercase()).as_deref() {
            None | Some("off") => return Ok(None),
            Some("on") => {}
            Some(other) => return Err(format!("{SWITCH_ENV} must be on or off, not {other:?}")),
        }
        let percent = |key: &str| -> Result<Option<u32>, String> {
            get(key)
                .map(|v| {
                    v.parse::<u32>()
                        .ok()
                        .filter(|p| (1..=100).contains(p))
                        .ok_or_else(|| {
                            format!("{key} must be a whole percentage from 1 to 100, not {v:?}")
                        })
                })
                .transpose()
        };
        let defaults = Self::default();
        let pids_cap = get(PIDS_CAP_ENV)
            .map(|v| {
                v.parse::<u32>().ok().filter(|n| *n >= 1).ok_or_else(|| {
                    format!("{PIDS_CAP_ENV} must be a whole number of at least 1, not {v:?}")
                })
            })
            .transpose()?
            .unwrap_or(defaults.pids_cap);
        Ok(Some(Self {
            memory_cap_percent: percent(MEMORY_CAP_ENV)?.unwrap_or(defaults.memory_cap_percent),
            pids_cap,
            cpu_cap_percent: percent(CPU_CAP_ENV)?,
        }))
    }
}

/// A server's size and architecture from `servers.server_metadata` (`gatherServerMetadata()`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerFacts {
    pub memory_bytes: Option<u64>,
    pub cpus: Option<u32>,
    pub arch: Option<String>,
}

impl ServerFacts {
    /// Zero, missing and `Unknown` values are unknown.
    pub fn from_metadata(metadata: Option<&Value>) -> Self {
        let get = |key: &str| metadata.and_then(|m| m.get(key));
        Self {
            memory_bytes: get("memory_bytes")
                .and_then(Value::as_u64)
                .filter(|b| *b > 0),
            cpus: get("cpus")
                .and_then(Value::as_u64)
                .and_then(|c| u32::try_from(c).ok())
                .filter(|c| *c > 0),
            arch: get("arch")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("unknown"))
                .map(str::to_owned),
        }
    }
}

/// Lines for the start log: information, and warnings (printed with `Warning: `).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Notes {
    pub info: Vec<String>,
    pub warnings: Vec<String>,
}

impl Notes {
    pub fn extend(&mut self, other: Notes) {
        self.info.extend(other.info);
        self.warnings.extend(other.warnings);
    }

    /// The `echo` commands that print the notes, each line quoted for the shell.
    pub fn commands(&self) -> Vec<String> {
        self.info
            .iter()
            .map(|l| format!("echo {}", quote(l)))
            .chain(
                self.warnings
                    .iter()
                    .map(|w| format!("echo {}", quote(&format!("Warning: {w}")))),
            )
            .collect()
    }
}

/// [`cap`]'s result: the Compose file to write when a cap was added, and the notes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Capped {
    /// `None`: the file is written as stored.
    pub compose: Option<String>,
    pub notes: Notes,
}

fn present(v: Option<&PhpValue>) -> bool {
    v.is_some_and(|v| *v != PhpValue::Null)
}

fn declares(config: &PhpValue, (keys, deploy): (&[&str], &[&str])) -> bool {
    keys.iter().any(|k| present(php::get(config, k)))
        || deploy
            .iter()
            .any(|path| present(php::data_get(config, &format!("deploy.resources.{path}"))))
}

/// Writes one cap and says what it wrote. A container with a `deploy.resources.limits` section gets
/// it there: Docker Compose refuses a top-level `mem_limit`, `cpus` or `pids_limit` beside that
/// section ("can't set distinct values"), even for a dimension the section leaves out.
fn put(config: &mut PhpValue, top: &str, nested: &str, value: PhpValue) -> String {
    let written = shown(&value);
    let limits = config
        .get_mut("deploy")
        .and_then(|d| d.get_mut("resources"))
        .and_then(|r| r.get_mut("limits"))
        .filter(|l| matches!(l, PhpValue::Array(_)));
    if let Some(limits) = limits {
        limits.set(nested, value);
        return format!("deploy.resources.limits.{nested} {written}");
    }
    config.set(top, value);
    format!("{top} {written}")
}

/// The caps of section 2 of ADR 0019 for a Compose file as the service parser stored it. A file that
/// does not parse, or where every container declares every dimension, is left as it is.
pub fn cap(compose: &str, facts: &ServerFacts, settings: &Settings) -> Capped {
    let mut out = Capped::default();
    let Ok(mut parsed) = validate::parse_docker_compose_yaml(compose) else {
        return out;
    };
    let memory = facts
        .memory_bytes
        .map(|b| u128::from(b) * u128::from(settings.memory_cap_percent) / 100 / u128::from(MIB))
        .and_then(|mib| u64::try_from(mib).ok())
        .filter(|mib| *mib > 0);
    let cpus = settings.cpu_cap_percent.and_then(|percent| {
        facts.cpus.map(|cpus| {
            let raw = f64::from(cpus) * f64::from(percent) / 100.0;
            ((raw * 100.0).round() / 100.0).max(MIN_CPUS)
        })
    });
    let (mut memory_unknown, mut cpus_unknown) = (false, false);
    let Some(PhpValue::Array(services)) = parsed.get_mut("services") else {
        return out;
    };
    for (name, config) in services.iter_mut() {
        if !matches!(config, PhpValue::Array(_)) {
            continue;
        }
        let mut added: Vec<String> = Vec::new();
        if !declares(config, MEMORY_KEYS) {
            match memory {
                Some(mib) => added.push(put(
                    config,
                    "mem_limit",
                    "memory",
                    PhpValue::Str(format!("{mib}m")),
                )),
                None => memory_unknown = true,
            }
        }
        if !declares(config, PIDS_KEYS) {
            added.push(put(
                config,
                "pids_limit",
                "pids",
                PhpValue::Int(i64::from(settings.pids_cap)),
            ));
        }
        if settings.cpu_cap_percent.is_some() && !declares(config, CPU_KEYS) {
            match cpus {
                Some(c) => added.push(put(config, "cpus", "cpus", PhpValue::Float(c))),
                None => cpus_unknown = true,
            }
        }
        if !added.is_empty() {
            out.notes.info.push(format!(
                "Default limits for {}: {}.",
                name.as_string(),
                added.join(", ")
            ));
        }
    }
    let unknown = match (memory_unknown, cpus_unknown) {
        (true, true) => Some("memory and CPU count are"),
        (true, false) => Some("memory is"),
        (false, true) => Some("CPU count is"),
        (false, false) => None,
    };
    if let Some(what) = unknown {
        out.notes.warnings.push(format!(
            "The server's {what} unknown, so no cap was added for it. Refresh the server's details on its page."
        ));
    }
    if !out.notes.info.is_empty() {
        out.compose = Some(yaml::dump_with_indent(&parsed, 10, 2));
    }
    out
}

/// How much memory a resource claims for the capacity total.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Memory {
    Bytes(u64),
    /// It declares nothing: [`MEMORY_FLOOR`].
    Floor,
    /// It declares a value that could not be read (shown as written): [`MEMORY_FLOOR`].
    Unreadable(String),
}

impl Memory {
    fn bytes(&self) -> u64 {
        match self {
            Memory::Bytes(b) => *b,
            Memory::Floor | Memory::Unreadable(_) => MEMORY_FLOOR,
        }
    }
}

/// What one resource or container claims on its server.
#[derive(Debug, Clone, PartialEq)]
pub struct Claim {
    /// How the warnings name it.
    pub owner: String,
    pub memory: Memory,
    /// Its declared CPU limit; 0 when none or unreadable.
    pub cpus: f64,
}

/// The text of a scalar, with Compose's variables resolved from `vars`; `None` when a variable
/// cannot be resolved.
fn scalar_text(value: &PhpValue, vars: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    match value {
        PhpValue::Int(i) => Some(i.to_string()),
        PhpValue::Float(f) => Some(f.to_string()),
        PhpValue::Str(s) => interpolate(s, vars),
        _ => None,
    }
}

/// The first value of `paths` that is set and not zero, as written.
fn first_set<'a>(config: &'a PhpValue, paths: &[&str]) -> Option<&'a PhpValue> {
    paths
        .iter()
        .filter_map(|p| php::data_get(config, p))
        .find(|v| match v {
            PhpValue::Null => false,
            PhpValue::Int(0) => false,
            PhpValue::Str(s) => !s.trim().is_empty() && s.trim() != "0",
            _ => true,
        })
}

fn shown(value: &PhpValue) -> String {
    match value {
        PhpValue::Str(s) => s.clone(),
        PhpValue::Int(i) => i.to_string(),
        PhpValue::Float(f) => f.to_string(),
        other => format!("{other:?}"),
    }
}

/// What a container of a Compose file claims: its memory reservation, else its memory limit, else
/// the floor; and its CPU limit.
pub fn compose_claim(
    owner: String,
    config: &PhpValue,
    vars: &dyn Fn(&str) -> Option<String>,
) -> Claim {
    let memory = match first_set(
        config,
        &[
            "mem_reservation",
            "deploy.resources.reservations.memory",
            "mem_limit",
            "deploy.resources.limits.memory",
        ],
    ) {
        None => Memory::Floor,
        Some(v) => match scalar_text(v, vars).as_deref().and_then(parse_bytes) {
            Some(0) => Memory::Floor,
            Some(b) => Memory::Bytes(b),
            None => Memory::Unreadable(shown(v)),
        },
    };
    let cpus = first_set(config, &["cpus", "deploy.resources.limits.cpus"])
        .and_then(|v| scalar_text(v, vars))
        .and_then(|t| t.trim().parse::<f64>().ok())
        .filter(|c| c.is_finite() && *c > 0.0)
        .unwrap_or(0.0);
    Claim {
        owner,
        memory,
        cpus,
    }
}

/// What an application or standalone database claims, from its `limits_*` columns (`0` is none).
pub fn column_claim(owner: String, reservation: &str, limit: &str, cpus: &str) -> Claim {
    let set = |v: &str| {
        let v = v.trim();
        (!v.is_empty() && v != "0").then(|| v.to_owned())
    };
    let memory = match set(reservation).or_else(|| set(limit)) {
        None => Memory::Floor,
        Some(v) => match parse_bytes(&v) {
            Some(0) => Memory::Floor,
            Some(b) => Memory::Bytes(b),
            None => Memory::Unreadable(v),
        },
    };
    Claim {
        owner,
        memory,
        cpus: cpus
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|c| c.is_finite() && *c > 0.0)
            .unwrap_or(0.0),
    }
}

/// The claims of every container of a Compose file, named `{service}: {container}`; `only` keeps the
/// containers of that list.
pub fn compose_claims(
    service: &str,
    compose: &str,
    only: Option<&[String]>,
    vars: &dyn Fn(&str) -> Option<String>,
) -> Vec<Claim> {
    let Ok(parsed) = validate::parse_docker_compose_yaml(compose) else {
        return Vec::new();
    };
    let Some(PhpValue::Array(services)) = php::get(&parsed, "services") else {
        return Vec::new();
    };
    services
        .iter()
        .filter(|(name, _)| only.is_none_or(|o| o.contains(&name.as_string())))
        .map(|(name, config)| {
            compose_claim(format!("{service}: {}", name.as_string()), config, vars)
        })
        .collect()
}

/// Whether a Compose file has a memory or CPU value that needs variables to be read.
pub fn needs_variables(compose: &str) -> bool {
    let Ok(parsed) = validate::parse_docker_compose_yaml(compose) else {
        return false;
    };
    let Some(PhpValue::Array(services)) = php::get(&parsed, "services") else {
        return false;
    };
    services.iter().any(|(_, config)| {
        [
            "mem_reservation",
            "deploy.resources.reservations.memory",
            "mem_limit",
            "deploy.resources.limits.memory",
            "cpus",
            "deploy.resources.limits.cpus",
        ]
        .iter()
        .any(|p| matches!(php::data_get(config, p), Some(PhpValue::Str(s)) if s.contains('$')))
    })
}

fn mib(bytes: u64) -> u64 {
    bytes / MIB
}

/// The capacity line of section 3 of ADR 0019: a note, or a warning above [`WARN_PERCENT`], and a
/// warning for each value that could not be read. Nothing when the server's memory is unknown.
pub fn capacity(claims: &[Claim], facts: &ServerFacts) -> Notes {
    let mut notes = Notes::default();
    let Some(memory) = facts.memory_bytes else {
        return notes;
    };
    let total: u64 = claims.iter().map(|c| c.memory.bytes()).sum();
    let percent = total.saturating_mul(100) / memory;
    let cpus: f64 = claims.iter().map(|c| c.cpus).sum();
    let cpu_part = facts.cpus.map_or_else(String::new, |n| {
        format!(" CPU limits declared: {cpus:.2} of {n} CPUs.")
    });
    let line = format!(
        "Memory claimed on this server: {} MiB of {} MiB ({percent}%).{cpu_part}",
        mib(total),
        mib(memory),
    );
    if total.saturating_mul(100) > memory.saturating_mul(WARN_PERCENT) {
        notes.warnings.push(format!(
            "{line} That is over {WARN_PERCENT}%, so the server may run out of memory."
        ));
    } else {
        notes.info.push(line);
    }
    for claim in claims {
        if let Memory::Unreadable(raw) = &claim.memory {
            notes.warnings.push(format!(
                "Could not read the memory value {raw:?} of {}; it counts as {} MiB.",
                claim.owner,
                mib(MEMORY_FLOOR)
            ));
        }
    }
    notes
}

/// Section 4 of ADR 0019: a template marked `amd_only` or `arm_only` on a server of another
/// architecture. Nothing when the architecture is unknown.
pub fn arch_warning(template: Option<&Value>, arch: Option<&str>) -> Option<String> {
    let (template, arch) = (template?, arch?);
    let flag = |key: &str| template.get(key) == Some(&Value::Bool(true));
    let lower = arch.to_ascii_lowercase();
    if flag("amd_only") && !matches!(lower.as_str(), "x86_64" | "amd64") {
        return Some(format!(
            "This service's template is for x86-64 (amd64) servers, and this server is {arch}. Its images may not run here."
        ));
    }
    if flag("arm_only") && !matches!(lower.as_str(), "aarch64" | "arm64") {
        return Some(format!(
            "This service's template is for ARM64 servers, and this server is {arch}. Its images may not run here."
        ));
    }
    None
}

/// Docker's byte sizes (`RAMInBytes` of go-units): a number, an optional space, and an optional
/// `k`, `m`, `g`, `t` or `p` with an optional `i` and `b`, in powers of 1024.
pub fn parse_bytes(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    if number.is_empty() || number.starts_with('.') || number.ends_with('.') {
        return None;
    }
    let number: f64 = number.parse().ok()?;
    let unit = unit.strip_prefix(' ').unwrap_or(unit).to_ascii_lowercase();
    let mut chars = unit.chars().peekable();
    let power = match chars.peek() {
        Some('k') => 1,
        Some('m') => 2,
        Some('g') => 3,
        Some('t') => 4,
        Some('p') => 5,
        _ => 0,
    };
    if power > 0 {
        chars.next();
        if chars.peek() == Some(&'i') {
            chars.next();
        }
    }
    if chars.peek() == Some(&'b') {
        chars.next();
    }
    if chars.next().is_some() {
        return None;
    }
    let bytes = number * 1024f64.powi(power);
    // Saturates at the bounds of u64.
    (bytes.is_finite() && bytes >= 0.0).then_some(bytes as u64)
}

/// Compose's interpolation of `$$`, `$NAME`, `${NAME}`, `${NAME:-default}` and `${NAME-default}`.
/// `None` for a variable that is unset without a default, or any other form.
pub fn interpolate(text: &str, vars: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('$') {
            out.push('$');
            rest = after;
        } else if let Some(braced) = rest.strip_prefix('{') {
            let end = braced.find('}')?;
            let inner = &braced[..end];
            rest = &braced[end + 1..];
            let name_end = inner.find(|c: char| !is_name(c)).unwrap_or(inner.len());
            let (name, modifier) = inner.split_at(name_end);
            if name.is_empty() {
                return None;
            }
            let value = vars(name);
            let resolved = if let Some(default) = modifier.strip_prefix(":-") {
                value
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| default.to_owned())
            } else if let Some(default) = modifier.strip_prefix('-') {
                value.unwrap_or_else(|| default.to_owned())
            } else if modifier.is_empty() {
                value?
            } else {
                return None;
            };
            out.push_str(&resolved);
        } else {
            let end = rest.find(|c: char| !is_name(c)).unwrap_or(rest.len());
            if end == 0 {
                return None;
            }
            out.push_str(&vars(&rest[..end])?);
            rest = &rest[end..];
        }
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    const GIB: u64 = 1024 * MIB;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    fn no_vars(_: &str) -> Option<String> {
        None
    }

    fn facts(memory_gib: u64, cpus: u32) -> ServerFacts {
        ServerFacts {
            memory_bytes: Some(memory_gib * GIB),
            cpus: Some(cpus),
            arch: Some("x86_64".into()),
        }
    }

    #[test]
    fn the_switch_is_off_unless_on_and_bad_values_name_their_variable() {
        assert_eq!(Settings::from_env(env(&[])), Ok(None));
        assert_eq!(Settings::from_env(env(&[(SWITCH_ENV, "off")])), Ok(None));
        // While it is off the caps are not read.
        assert_eq!(
            Settings::from_env(env(&[(SWITCH_ENV, "off"), (MEMORY_CAP_ENV, "x")])),
            Ok(None)
        );
        assert_eq!(
            Settings::from_env(env(&[(SWITCH_ENV, " ON ")])),
            Ok(Some(Settings::default()))
        );
        assert_eq!(
            Settings::from_env(env(&[
                (SWITCH_ENV, "on"),
                (MEMORY_CAP_ENV, "50"),
                (PIDS_CAP_ENV, "512"),
                (CPU_CAP_ENV, "80"),
            ])),
            Ok(Some(Settings {
                memory_cap_percent: 50,
                pids_cap: 512,
                cpu_cap_percent: Some(80),
            }))
        );
        for (key, value) in [
            (SWITCH_ENV, "yes"),
            (MEMORY_CAP_ENV, "0"),
            (MEMORY_CAP_ENV, "101"),
            (MEMORY_CAP_ENV, "75%"),
            (PIDS_CAP_ENV, "0"),
            (PIDS_CAP_ENV, "-1"),
            (CPU_CAP_ENV, "1.5"),
        ] {
            let pairs = [(SWITCH_ENV, "on"), (key, value)];
            let pairs = if key == SWITCH_ENV {
                &pairs[1..]
            } else {
                &pairs[..]
            };
            let err = Settings::from_env(env(pairs)).unwrap_err();
            assert!(err.starts_with(key), "{key}={value}: {err}");
        }
    }

    #[test]
    fn server_facts_treat_zero_missing_and_unknown_as_unknown() {
        assert_eq!(
            ServerFacts::from_metadata(Some(
                &json!({"memory_bytes": 4294967296u64, "cpus": 2, "arch": "aarch64"})
            )),
            ServerFacts {
                memory_bytes: Some(4 * GIB),
                cpus: Some(2),
                arch: Some("aarch64".into())
            }
        );
        let unknown = ServerFacts::default();
        assert_eq!(ServerFacts::from_metadata(None), unknown);
        assert_eq!(
            ServerFacts::from_metadata(Some(
                &json!({"memory_bytes": 0, "cpus": 0, "arch": "Unknown"})
            )),
            unknown
        );
    }

    #[test]
    fn containers_without_limits_get_the_caps() {
        let compose = "services:\n  web:\n    image: nginx\n  db:\n    image: postgres\n";
        let out = cap(compose, &facts(4, 2), &Settings::default());
        assert_eq!(
            out.compose.as_deref(),
            Some(
                "services:\n  web:\n    image: nginx\n    mem_limit: 3072m\n    pids_limit: 4096\n  db:\n    image: postgres\n    mem_limit: 3072m\n    pids_limit: 4096\n"
            )
        );
        assert_eq!(
            out.notes.info,
            vec![
                "Default limits for web: mem_limit 3072m, pids_limit 4096.",
                "Default limits for db: mem_limit 3072m, pids_limit 4096."
            ]
        );
        assert!(out.notes.warnings.is_empty());
    }

    #[test]
    fn every_declared_key_keeps_its_dimension_untouched() {
        let cases: Vec<(&str, &str)> = vec![
            ("mem_limit: 1g", "memory"),
            ("memswap_limit: 1g", "memory"),
            ("mem_reservation: 1g", "memory"),
            ("mem_limit: '${MEM:-2g}'", "memory"),
            (
                "deploy:\n      resources:\n        limits:\n          memory: 1g",
                "memory",
            ),
            (
                "deploy:\n      resources:\n        reservations:\n          memory: 1g",
                "memory",
            ),
            ("pids_limit: 100", "pids"),
            (
                "deploy:\n      resources:\n        limits:\n          pids: 100",
                "pids",
            ),
            ("cpus: 1", "cpu"),
            ("cpu_quota: 50000", "cpu"),
            ("cpu_period: 100000", "cpu"),
            ("cpu_count: 1", "cpu"),
            ("cpu_percent: 50", "cpu"),
            ("cpuset: '0'", "cpu"),
            (
                "deploy:\n      resources:\n        limits:\n          cpus: '1'",
                "cpu",
            ),
        ];
        let settings = Settings {
            cpu_cap_percent: Some(50),
            ..Settings::default()
        };
        for (line, dimension) in cases {
            let compose = format!("services:\n  web:\n    image: nginx\n    {line}\n");
            let out = cap(&compose, &facts(4, 4), &settings);
            let info = out.notes.info.join(" ");
            // The values, whether written at the top level or inside `deploy.resources.limits`.
            let expected = [("memory", " 3072m"), ("pids", " 4096"), ("cpu", "cpus 2")];
            for (dim, added) in expected {
                assert_eq!(info.contains(added), dim != dimension, "{line}: {info}");
            }
            // The declared value is written back as it was.
            let written = out.compose.unwrap();
            let key = line.split(':').next().unwrap();
            assert!(written.contains(key), "{written}");
        }
    }

    #[test]
    fn a_container_with_a_limits_section_gets_its_caps_there() {
        let settings = Settings {
            cpu_cap_percent: Some(50),
            ..Settings::default()
        };
        let compose = "services:\n  web:\n    image: nginx\n    deploy:\n      resources:\n        limits:\n          memory: 768M\n";
        let out = cap(compose, &facts(4, 2), &settings);
        assert_eq!(
            out.compose.as_deref(),
            Some(
                "services:\n  web:\n    image: nginx\n    deploy:\n      resources:\n        limits:\n          memory: 768M\n          pids: 4096\n          cpus: 1.0\n"
            )
        );
        assert_eq!(
            out.notes.info,
            vec![
                "Default limits for web: deploy.resources.limits.pids 4096, deploy.resources.limits.cpus 1."
            ]
        );
        // Reservations alone, or `replicas`, leave the top-level keys usable.
        for deploy in [
            "deploy:\n      resources:\n        reservations:\n          memory: 128M",
            "deploy:\n      replicas: 1",
        ] {
            let compose = format!("services:\n  web:\n    image: nginx\n    {deploy}\n");
            let written = cap(&compose, &facts(4, 2), &settings).compose.unwrap();
            assert!(written.contains("\n    pids_limit: 4096\n"), "{written}");
            assert!(written.contains("\n    cpus: 1.0\n"), "{written}");
        }
    }

    #[test]
    fn a_fully_declared_file_is_written_as_stored() {
        let compose =
            "services:\n  web:\n    image: nginx\n    mem_limit: 1g\n    pids_limit: 10\n";
        assert_eq!(
            cap(compose, &facts(4, 2), &Settings::default()),
            Capped::default()
        );
        // A file that does not parse is left to the start to report.
        assert_eq!(
            cap("services: [", &facts(4, 2), &Settings::default()),
            Capped::default()
        );
    }

    #[test]
    fn the_cpu_cap_is_off_by_default_rounded_and_at_least_half_a_cpu() {
        let compose = "services:\n  web:\n    image: nginx\n";
        let info = |cpus: u32, percent: Option<u32>| {
            let s = Settings {
                cpu_cap_percent: percent,
                ..Settings::default()
            };
            cap(compose, &facts(4, cpus), &s).notes.info.join(" ")
        };
        assert!(!info(4, None).contains("cpus"));
        assert!(info(4, Some(75)).contains("cpus 3"));
        assert!(info(3, Some(33)).contains("cpus 0.99"));
        assert!(info(1, Some(10)).contains("cpus 0.5"));
        let written = cap(
            compose,
            &facts(4, 3),
            &Settings {
                cpu_cap_percent: Some(50),
                ..Settings::default()
            },
        )
        .compose
        .unwrap();
        assert!(written.contains("    cpus: 1.5\n"), "{written}");
    }

    #[test]
    fn an_unknown_server_size_adds_only_the_process_cap_and_says_so() {
        let compose = "services:\n  web:\n    image: nginx\n";
        let out = cap(
            compose,
            &ServerFacts::default(),
            &Settings {
                cpu_cap_percent: Some(50),
                ..Settings::default()
            },
        );
        assert_eq!(
            out.notes.info,
            vec!["Default limits for web: pids_limit 4096."]
        );
        assert_eq!(
            out.notes.warnings,
            vec![
                "The server's memory and CPU count are unknown, so no cap was added for it. Refresh the server's details on its page."
            ]
        );
    }

    #[test]
    fn the_memory_cap_is_rounded_down_to_whole_mib() {
        let compose = "services:\n  web:\n    image: nginx\n";
        let server = ServerFacts {
            memory_bytes: Some(1_000_000_000),
            ..ServerFacts::default()
        };
        // 75% of 1e9 bytes is 715.25 MiB.
        assert!(
            cap(compose, &server, &Settings::default()).notes.info[0].contains("mem_limit 715m")
        );
    }

    /// Writing a capped file parses and dumps the stored one again; for every Compose file the
    /// service parser fixtures recorded from upstream, that changes nothing but the caps.
    #[test]
    fn capping_keeps_every_other_byte_of_the_recorded_compose_files() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/service_parser/expected");
        let mut checked = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let fixture: Value =
                serde_json::from_str(&std::fs::read_to_string(entry.unwrap().path()).unwrap())
                    .unwrap();
            for step in fixture["steps"].as_array().unwrap() {
                let Some(stored) = step["docker_compose"].as_str() else {
                    continue;
                };
                let Ok(parsed) = validate::parse_docker_compose_yaml(stored) else {
                    continue;
                };
                assert_eq!(
                    yaml::dump_with_indent(&parsed, 10, 2),
                    stored,
                    "{}",
                    fixture["name"]
                );
                checked += 1;
            }
        }
        assert!(checked > 20, "only {checked} files");
    }

    #[test]
    fn claims_take_the_reservation_then_the_limit_then_the_floor() {
        let parse = |yaml: &str| validate::parse_docker_compose_yaml(yaml).unwrap();
        let claim = |yaml: &str| compose_claim("s: web".into(), &parse(yaml), &no_vars);
        assert_eq!(
            claim("mem_limit: 2g\nmem_reservation: 512m").memory,
            Memory::Bytes(512 * MIB)
        );
        assert_eq!(
            claim("deploy:\n  resources:\n    limits:\n      memory: 1G\n    reservations:\n      memory: 128M").memory,
            Memory::Bytes(128 * MIB)
        );
        assert_eq!(
            claim("mem_limit: 2147483648").memory,
            Memory::Bytes(2 * GIB)
        );
        assert_eq!(claim("image: nginx").memory, Memory::Floor);
        assert_eq!(claim("mem_limit: 0").memory, Memory::Floor);
        assert_eq!(
            claim("mem_limit: lots").memory,
            Memory::Unreadable("lots".into())
        );
        assert_eq!(claim("cpus: 0.5").cpus, 0.5);
        assert_eq!(
            claim("deploy:\n  resources:\n    limits:\n      cpus: '1.5'").cpus,
            1.5
        );
        assert_eq!(claim("image: nginx").cpus, 0.0);
    }

    #[test]
    fn claims_resolve_variables_like_compose() {
        let config =
            validate::parse_docker_compose_yaml("mem_limit: '${OPENWA_MEM_LIMIT:-2g}'").unwrap();
        let with = env(&[("OPENWA_MEM_LIMIT", "1g")]);
        assert_eq!(
            compose_claim("s".into(), &config, &with).memory,
            Memory::Bytes(GIB)
        );
        assert_eq!(
            compose_claim("s".into(), &config, &no_vars).memory,
            Memory::Bytes(2 * GIB)
        );
        let unset = validate::parse_docker_compose_yaml("mem_limit: '${MEM}'").unwrap();
        assert_eq!(
            compose_claim("s".into(), &unset, &no_vars).memory,
            Memory::Unreadable("${MEM}".into())
        );
    }

    #[test]
    fn column_claims_follow_the_limits_columns() {
        let c = column_claim("app".into(), "0", "1g", "1.5");
        assert_eq!((c.memory, c.cpus), (Memory::Bytes(GIB), 1.5));
        let c = column_claim("app".into(), "256m", "1g", "0");
        assert_eq!((c.memory, c.cpus), (Memory::Bytes(256 * MIB), 0.0));
        assert_eq!(
            column_claim("db".into(), "0", "0", "0").memory,
            Memory::Floor
        );
        assert_eq!(
            column_claim("db".into(), "0", "big", "0").memory,
            Memory::Unreadable("big".into())
        );
    }

    #[test]
    fn the_capacity_line_warns_above_ninety_percent() {
        let claim = |gib: u64| Claim {
            owner: "x".into(),
            memory: Memory::Bytes(gib * GIB),
            cpus: 0.5,
        };
        let notes = capacity(&[claim(1), claim(2)], &facts(4, 2));
        assert_eq!(
            notes.info,
            vec![
                "Memory claimed on this server: 3072 MiB of 4096 MiB (75%). CPU limits declared: 1.00 of 2 CPUs."
            ]
        );
        assert!(notes.warnings.is_empty());
        let notes = capacity(&[claim(2), claim(2)], &facts(4, 2));
        assert!(notes.info.is_empty());
        assert_eq!(
            notes.warnings,
            vec![
                "Memory claimed on this server: 4096 MiB of 4096 MiB (100%). CPU limits declared: 1.00 of 2 CPUs. That is over 90%, so the server may run out of memory."
            ]
        );
        // Unknown size: nothing to compare with.
        assert_eq!(
            capacity(&[claim(1)], &ServerFacts::default()),
            Notes::default()
        );
    }

    #[test]
    fn unreadable_and_undeclared_memory_count_as_the_floor() {
        let claims = [
            Claim {
                owner: "svc: web".into(),
                memory: Memory::Unreadable("${MEM}".into()),
                cpus: 0.0,
            },
            Claim {
                owner: "app".into(),
                memory: Memory::Floor,
                cpus: 0.0,
            },
        ];
        let notes = capacity(&claims, &facts(1, 1));
        assert_eq!(
            notes.info,
            vec![
                "Memory claimed on this server: 512 MiB of 1024 MiB (50%). CPU limits declared: 0.00 of 1 CPUs."
            ]
        );
        assert_eq!(
            notes.warnings,
            vec!["Could not read the memory value \"${MEM}\" of svc: web; it counts as 256 MiB."]
        );
    }

    #[test]
    fn architecture_warnings_only_for_a_known_mismatch() {
        let amd = json!({"amd_only": true});
        let arm = json!({"arm_only": true});
        assert!(arch_warning(Some(&amd), Some("x86_64")).is_none());
        assert!(arch_warning(Some(&amd), Some("amd64")).is_none());
        assert_eq!(
            arch_warning(Some(&amd), Some("aarch64")).as_deref(),
            Some(
                "This service's template is for x86-64 (amd64) servers, and this server is aarch64. Its images may not run here."
            )
        );
        assert!(arch_warning(Some(&arm), Some("aarch64")).is_none());
        assert!(arch_warning(Some(&arm), Some("x86_64")).is_some());
        assert!(arch_warning(Some(&amd), None).is_none());
        assert!(arch_warning(None, Some("aarch64")).is_none());
        assert!(arch_warning(Some(&json!({})), Some("aarch64")).is_none());
    }

    #[test]
    fn byte_sizes_follow_docker() {
        for (text, bytes) in [
            ("512", 512),
            ("1k", 1024),
            ("1kb", 1024),
            ("1KiB", 1024),
            ("768M", 768 * MIB),
            ("1.5g", 1536 * MIB),
            ("2 GB", 2 * GIB),
            ("1t", 1024 * GIB),
        ] {
            assert_eq!(parse_bytes(text), Some(bytes), "{text}");
        }
        for text in ["", "g", "1x", "1gg", "1.g", ".5g", "-1g", "1 g b"] {
            assert_eq!(parse_bytes(text), None, "{text}");
        }
    }

    #[test]
    fn interpolation_covers_the_forms_compose_files_use() {
        let vars = env(&[("A", "1g"), ("EMPTY", "")]);
        assert_eq!(interpolate("$A", &vars).as_deref(), Some("1g"));
        assert_eq!(interpolate("${A}", &vars).as_deref(), Some("1g"));
        assert_eq!(interpolate("${B:-2g}", &vars).as_deref(), Some("2g"));
        assert_eq!(interpolate("${EMPTY:-2g}", &vars).as_deref(), Some("2g"));
        assert_eq!(interpolate("${EMPTY-2g}", &vars).as_deref(), Some(""));
        assert_eq!(interpolate("$$A", &vars).as_deref(), Some("$A"));
        assert_eq!(interpolate("${B}", &vars), None);
        assert_eq!(interpolate("${A:?missing}", &vars), None);
        assert_eq!(interpolate("${A", &vars), None);
    }

    #[test]
    fn notes_become_quoted_echo_commands() {
        let notes = Notes {
            info: vec!["Default limits for web: mem_limit 3072m.".into()],
            warnings: vec!["it's full".into()],
        };
        assert_eq!(
            notes.commands(),
            vec![
                format!("echo {}", quote("Default limits for web: mem_limit 3072m.")),
                format!("echo {}", quote("Warning: it's full")),
            ]
        );
    }
}
