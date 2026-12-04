//! What a Docker image deployment writes: the container name, the Compose file
//! (`generate_compose_file`) and the runtime env file (`generate_runtime_environment_variables`).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use coolify_compat::yaml::{self, PhpValue};
use coolify_db::applications::ApplicationRow;
use serde_json::Value;

use super::domains::{UrlParts, is_valid_domain_url};
use crate::databases::env::Var;

/// The env file name in the working directory and the configuration directory.
pub const ENV_FILE: &str = concat!(".", "env");

/// `generateApplicationContainerName($application, $pull_request_id)` for a preview.
pub fn preview_container_name(a: &ApplicationRow, pull_request_id: i64) -> String {
    let name = if a.setting_bool("is_consistent_container_name_enabled") {
        a.setting_str("custom_internal_name")
            .filter(|n| !n.is_empty())
            .unwrap_or(&a.uuid)
    } else {
        &a.uuid
    };
    format!("{name}-pr-{pull_request_id}")
}

/// `generateApplicationContainerName($application, 0)`.
pub fn container_name(a: &ApplicationRow, now: chrono::NaiveDateTime) -> String {
    if a.setting_bool("is_consistent_container_name_enabled") {
        return a
            .setting_str("custom_internal_name")
            .filter(|n| !n.is_empty())
            .unwrap_or(&a.uuid)
            .to_owned();
    }
    let prefix = a
        .setting_str("custom_container_name_prefix")
        .filter(|n| !n.is_empty())
        .unwrap_or(&a.uuid);
    format!("{prefix}-{}", now.format("%Y%m%dT%H%M%S"))
}

/// `main_port()`: `[80]` for static sites, else `explode(',', ports_exposes)` (`['']` when unset).
pub fn main_ports(a: &ApplicationRow) -> Vec<String> {
    if a.setting_bool("is_static") {
        return vec!["80".into()];
    }
    a.str("ports_exposes")
        .unwrap_or_default()
        .split(',')
        .map(str::to_owned)
        .collect()
}

/// `isBase64Encoded`.
fn is_base64(v: &str) -> bool {
    B64.decode(v).is_ok_and(|b| B64.encode(b) == v)
}

/// `decodeBase64EncodedLabels`: peels nested base64 layers that decode to label lines.
pub(crate) fn decode_base64_labels(v: &str) -> Option<String> {
    if !is_base64(v) {
        return None;
    }
    let mut decoded = B64.decode(v).ok()?;
    let mut labels = decoded.clone();
    while !decoded.is_empty() {
        let Ok(text) = std::str::from_utf8(&decoded) else {
            break;
        };
        if !is_base64(text) {
            break;
        }
        let Ok(next) = B64.decode(text) else { break };
        decoded = next;
        if let Ok(t) = std::str::from_utf8(&decoded) {
            let only_labels = t
                .split(['\n', '\r'])
                .filter(|l| !l.is_empty())
                .all(|l| l.contains('=') && !l.starts_with('='));
            if only_labels {
                labels = decoded.clone();
            }
        }
    }
    String::from_utf8(labels).ok()
}

/// `parseContainerLabels()`: the label text of the stored `custom_labels` (`None` when unset),
/// or `Err` when the stored base64 is unreadable and the labels have to be regenerated.
pub fn stored_labels(stored: Option<&str>) -> Option<Result<String, ()>> {
    let s = stored.filter(|s| !s.is_empty())?;
    Some(match decode_base64_labels(s) {
        Some(text) => Ok(text),
        None if !is_base64(s) => Ok(s.to_owned()),
        None => Err(()),
    })
}

/// `Application::previewCustomLabels()` (v4.7.9, e69e7521c): the custom container labels that a
/// preview container also gets. Proxy labels are left out, because they route the domains of the
/// main application; previews get their own proxy labels.
pub fn preview_custom_labels(stored: Option<&str>) -> Vec<String> {
    const PHP_TRIM: [char; 6] = [' ', '\t', '\n', '\r', '\0', '\x0B'];
    let Some(raw) = stored.filter(|s| !s.trim_matches(PHP_TRIM).is_empty()) else {
        return Vec::new();
    };
    let text = match stored_labels(Some(raw)) {
        Some(Ok(text)) => text,
        _ => raw.to_owned(),
    };
    text.split("\r\n")
        .flat_map(|l| l.split(['\n', '\r']))
        .map(|l| l.trim_matches(PHP_TRIM).to_owned())
        .filter(|label| {
            let key = label
                .split('=')
                .next()
                .unwrap_or_default()
                .trim_matches(PHP_TRIM)
                .to_lowercase();
            !key.is_empty()
                && !key.starts_with("traefik.")
                && !key.starts_with("caddy")
                && !key.starts_with("coolify.")
        })
        .collect()
}

/// `escapeComposeEnvFileValue`.
pub fn escape_env_file_value(value: Option<&str>, allow_interpolation: bool) -> String {
    let mut v = value
        .unwrap_or_default()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    if !allow_interpolation {
        v = v.replace('$', "\\$");
    }
    format!("\"{v}\"")
}

/// Inputs of the env file besides the application.
#[derive(Debug)]
pub struct EnvContext<'a> {
    pub commit: &'a str,
    /// `$this->branch`: only set by a git import.
    pub branch: Option<&'a str>,
    /// Docker Compose build pack: the `SERVICE_URL_*` / `SERVICE_FQDN_*` / `SERVICE_NAME_*` lines,
    /// and the variables left out of the file (generated `SERVICE_*` keys, unset blanks).
    pub compose: Option<ComposeEnv>,
    pub container_name: &'a str,
    pub project_name: Option<&'a str>,
    pub environment_name: Option<&'a str>,
    pub server_ip: Option<&'a str>,
    /// A preview deployment: `$this->preview->fqdn`, and `variables` holds the deployed preview
    /// variables.
    pub preview: Option<Option<&'a str>>,
    /// A preview that gets the production runtime variables without a preview variable
    /// (`previewGetsProductionRuntimeFallback()`): the production variables.
    pub production_values: Vec<Var>,
    /// `$this->application->environment_variables_preview()->pluck('key')`: the keys of all
    /// preview variables; `production_values` with one of these keys are not added.
    pub preview_keys: Vec<String>,
}

/// What a Docker Compose deployment adds to the runtime env file.
#[derive(Debug, Default)]
pub struct ComposeEnv {
    pub service_lines: Vec<String>,
    pub excluded_ids: Vec<i64>,
}

/// `hostsFromFqdn`.
fn hosts_from_fqdn(fqdn: Option<&str>) -> String {
    fqdn.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|d| !d.is_empty() && is_valid_domain_url(d))
        .filter_map(|d| UrlParts::parse(d).map(|p| p.host))
        .collect::<Vec<_>>()
        .join(",")
}

/// The NIXPACKS_ / RAILPACK_ variables `runtime_environment_variables` leaves out.
pub(crate) fn excluded_runtime_key(key: &str) -> bool {
    const KEEP: [&str; 4] = [
        "NIXPACKS_PHP_ROOT_DIR",
        "NIXPACKS_PHP_FALLBACK_PATH",
        "NIXPACKS_SPA_OUTPUT_DIR",
        "RAILPACK_SKIP_MIGRATIONS",
    ];
    (key.starts_with("NIXPACKS_") || key.starts_with("RAILPACK_")) && !KEEP.contains(&key)
}

/// `generate_runtime_environment_variables()` for a production Docker image deployment, and
/// the warning upstream logs when the user's `PORT` does not match the exposed ports.
pub fn runtime_env(
    a: &ApplicationRow,
    variables: &[Var],
    ctx: &EnvContext<'_>,
) -> (Vec<String>, Option<String>) {
    let production: Vec<&Var> = variables
        .iter()
        .filter(|v| ctx.preview.is_some() || !v.is_preview)
        .collect();
    let defined = |key: &str| production.iter().any(|v| v.key == key);
    let mut coolify: Vec<(&str, Option<String>)> = Vec::new();
    if !defined("SOURCE_COMMIT") {
        coolify.push(("SOURCE_COMMIT", Some(ctx.commit.to_owned())));
    }
    let parsing = a
        .str("compose_parsing_version")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(1);
    let fqdn = ctx.preview.unwrap_or(a.str("fqdn"));
    if !defined("COOLIFY_FQDN") {
        let key = if parsing >= 3 {
            "COOLIFY_URL"
        } else {
            "COOLIFY_FQDN"
        };
        coolify.push((key, fqdn.map(str::to_owned)));
    }
    if !defined("COOLIFY_URL") {
        let key = if parsing >= 3 {
            "COOLIFY_FQDN"
        } else {
            "COOLIFY_URL"
        };
        coolify.push((key, Some(hosts_from_fqdn(fqdn))));
    }
    let compose_v3 =
        ctx.compose.is_some() && !matches!(a.str("compose_parsing_version"), Some("1" | "2"));
    if !compose_v3 {
        // `$this->branch` is only set by a git import.
        if !defined("COOLIFY_BRANCH") {
            coolify.push(("COOLIFY_BRANCH", ctx.branch.map(str::to_owned)));
        }
        if !defined("COOLIFY_RESOURCE_UUID") {
            coolify.push(("COOLIFY_RESOURCE_UUID", Some(a.uuid.clone())));
        }
        if !defined("COOLIFY_CONTAINER_NAME") {
            coolify.push((
                "COOLIFY_CONTAINER_NAME",
                Some(ctx.container_name.to_owned()),
            ));
        }
    }
    // coolifyDefaultEnvironmentVariables
    if a.settings
        .get("include_coolify_default_variables")
        .and_then(Value::as_bool)
        != Some(false)
    {
        for (k, v) in [
            ("COOLIFY_APP_NAME", a.str("name")),
            ("COOLIFY_PROJECT_NAME", ctx.project_name),
            ("COOLIFY_ENVIRONMENT_NAME", ctx.environment_name),
            ("COOLIFY_SERVER_IP", ctx.server_ip),
        ] {
            if let Some(v) = v
                && !defined(k)
            {
                // `merge` replaces an earlier entry of the same key in place.
                match coolify.iter_mut().find(|(key, _)| *key == k) {
                    Some(slot) => slot.1 = Some(v.to_owned()),
                    None => coolify.push((k, Some(v.to_owned()))),
                }
            }
        }
    }
    let mut envs: Vec<String> = coolify
        .iter()
        .map(|(k, v)| format!("{k}={}", escape_env_file_value(v.as_deref(), false)))
        .collect();
    if let Some(c) = &ctx.compose {
        envs.extend(c.service_lines.iter().cloned());
    }

    let excluded: &[i64] = ctx
        .compose
        .as_ref()
        .map_or(&[], |c| c.excluded_ids.as_slice());
    /// The runtime variables of `vars`, sorted by key or id.
    fn runtime_of<'v>(vars: Vec<&'v Var>, excluded: &[i64], sort_by_key: bool) -> Vec<&'v Var> {
        let mut vars: Vec<&Var> = vars
            .into_iter()
            .filter(|v| !excluded_runtime_key(&v.key) && !excluded.contains(&v.id))
            .collect();
        // `orderEnvironmentVariables()` (v4.7.9).
        crate::databases::env::order_environment_variables(&mut vars, sort_by_key);
        vars.into_iter().filter(|v| v.is_runtime).collect()
    }
    let sort_by_key = a.setting_bool("is_env_sorting_enabled");
    let runtime = runtime_of(production.clone(), excluded, sort_by_key);
    let line_of = |v: &Var| {
        let line = if v.remote && v.uses_legacy_escaping {
            // `format_remote_secret_value()`
            crate::integrations::secret_managers::dotenv(v.resolved.as_deref().unwrap_or_default())
        } else if v.uses_legacy_escaping {
            v.container_value().unwrap_or_default()
        } else {
            let resolved = v.resolved.clone().unwrap_or_default();
            escape_env_file_value(Some(&resolved), v.allows_interpolation(&resolved))
        };
        format!("{}={line}", v.key)
    };
    // The production runtime variables that have no preview variable.
    let kept: Vec<&Var> = if ctx.preview.is_some() {
        runtime_of(
            ctx.production_values.iter().collect(),
            excluded,
            sort_by_key,
        )
        .into_iter()
        .filter(|v| !ctx.preview_keys.contains(&v.key))
        .collect()
    } else {
        Vec::new()
    };
    let service_ref = |v: &&Var| {
        let value = v.value.as_deref().unwrap_or_default();
        value.starts_with("$SERVICE_") || value.contains("${SERVICE_")
    };
    let (late, early): (Vec<&Var>, Vec<&Var>) = runtime.into_iter().partition(service_ref);
    for v in early.into_iter().chain(late).chain(kept) {
        envs.push(line_of(v));
    }

    let ports = main_ports(a);
    let mut warning = None;
    if ctx.compose.is_none()
        && ctx.preview.is_none()
        && a.setting_bool("is_container_label_readonly_enabled")
        && let Some(port) = production
            .iter()
            .find(|v| v.key == "PORT")
            .and_then(|v| v.value.clone())
        && port.trim().parse::<i64>().is_ok()
        && !ports.contains(&port)
    {
        warning = Some(format!(
            "Warning: PORT environment variable ({port}) does not match configured ports_exposes: {}. It could case \"bad gateway\" or \"no server\" errors. Check the \"General\" page to fix it.",
            ports.join(",")
        ));
    }
    // A preview can get PORT and HOST from the production variables without a preview variable.
    let has_line = |envs: &[String], prefix: &str| {
        ctx.preview.is_some() && envs.iter().any(|e| e.starts_with(prefix))
    };
    if ctx.compose.is_none() && !defined("PORT") && !ports.is_empty() && !has_line(&envs, "PORT=") {
        envs.push(format!("PORT={}", ports[0]));
    }
    if !defined("HOST") && !has_line(&envs, "HOST=") {
        envs.push("HOST=0.0.0.0".into());
    }
    (envs, warning)
}

/// `generate_healthcheck_commands()`: `(command, full_healthcheck_url)`.
pub fn healthcheck_command(a: &ApplicationRow) -> Option<(String, String)> {
    healthcheck_command_with_warnings(a).map(|(command, full, _)| (command, full))
}

/// `expectedHealthCheckErrorCode()` (v4.7.9): a 2xx or 3xx response always passes the HTTP
/// healthcheck. An expected code of 400-599 also passes, for example a 401 from an endpoint
/// behind authentication.
fn expected_health_check_error_code(a: &ApplicationRow) -> Option<i64> {
    let code = a.int("health_check_return_code").or_else(|| {
        a.str("health_check_return_code")
            .and_then(|c| c.trim().parse::<f64>().ok())
            .map(|f| f as i64)
    })?;
    (400..=599).contains(&code).then_some(code)
}

/// `expectedHealthCheckResponseText($method)` (v4.7.9): the text and the warning to log. A HEAD
/// response has no body, so the text is not checked for HEAD.
fn expected_health_check_response_text(
    a: &ApplicationRow,
    method: &str,
) -> (Option<String>, Option<&'static str>) {
    let Some(text) = a
        .str("health_check_response_text")
        .filter(|t| !t.is_empty())
    else {
        return (None, None);
    };
    if method == "HEAD" {
        return (
            None,
            Some(
                "Warning: A HEAD response has no body, so the healthcheck does not check the expected response text.",
            ),
        );
    }
    if text.bytes().any(|b| b <= 0x1F || b == 0x7F) || text.len() > 255 {
        return (
            None,
            Some(
                "Warning: The expected response text of the healthcheck contains control characters or is longer than 255 characters, so the healthcheck does not check it.",
            ),
        );
    }
    (Some(text.to_owned()), None)
}

/// `generate_healthcheck_commands()` (v4.7.9): `(command, full_healthcheck_url, warnings)`.
/// curl -X HEAD waits for a response body that never comes, so HEAD uses -I; the check accepts a
/// self-signed certificate over HTTPS, an expected error code and an expected response text.
#[allow(clippy::too_many_lines)]
pub fn healthcheck_command_with_warnings(
    a: &ApplicationRow,
) -> Option<(String, String, Vec<String>)> {
    if a.str("health_check_type") == Some("cmd")
        && let Some(cmd) = a
            .str("health_check_command")
            .filter(|c| !c.trim().is_empty())
    {
        let cmd = cmd.replace("\r\n", " ").replace(['\r', '\n'], " ");
        let ok = cmd.len() <= 1000
            && cmd
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || " -_./:=@,+".contains(c));
        if ok {
            return Some((cmd.clone(), cmd, Vec::new()));
        }
    }
    let port = match a.str("health_check_port").filter(|p| !p.is_empty()) {
        Some(p) => p.to_owned(),
        None if a.setting_bool("is_static") => "80".into(),
        None => {
            let first = a
                .str("ports_exposes")
                .unwrap_or_default()
                .split(',')
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned();
            if first.is_empty() {
                return None;
            }
            // `(int) $ports_exposes_array[0]`
            let n: i64 = first
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .unwrap_or(0);
            n.to_string()
        }
    };
    let method = a
        .str("health_check_method")
        .filter(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_uppercase()))
        .unwrap_or("GET");
    let scheme = a
        .str("health_check_scheme")
        .filter(|s| *s == "http" || *s == "https")
        .unwrap_or("http");
    let host = a
        .str("health_check_host")
        .filter(|h| {
            !h.is_empty()
                && (h
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
                    || h.parse::<std::net::IpAddr>().is_ok())
        })
        .map_or_else(
            || "localhost".to_owned(),
            |h| {
                if h.parse::<std::net::Ipv6Addr>().is_ok() {
                    format!("[{h}]")
                } else {
                    h.to_owned()
                }
            },
        );
    let path = a
        .str("health_check_path")
        .filter(|p| !p.is_empty())
        .map(|p| {
            if p.chars()
                .all(|c| c.is_ascii_alphanumeric() || "/-_.~%,;".contains(c))
            {
                p.to_owned()
            } else {
                "/".into()
            }
        })
        .unwrap_or_default();
    let shown_path = if path.is_empty() { "/" } else { path.as_str() };
    let url = crate::compose_parser::php::escapeshellarg(&format!(
        "{scheme}://{host}:{port}{shown_path}"
    ));
    let mut curl_options = if method == "HEAD" {
        " -I".to_owned()
    } else {
        format!(" -X '{method}'")
    };
    // The wget fallback always sends GET. Existing apps whose endpoint rejects the configured
    // method pass only through this GET, and BusyBox wget cannot send most other methods.
    let mut wget_options = String::new();
    // The check runs inside the container, where apps often serve HTTPS with a self-signed
    // certificate.
    if scheme == "https" {
        curl_options.push_str(" -k");
        wget_options.push_str(" --no-check-certificate");
    }
    let mut full = format!("{method}: {scheme}://{host}:{port}{shown_path}");
    let mut warnings = Vec::new();
    let mut status_check = format!(
        "curl -s{curl_options} -f {url} > /dev/null || wget -q{wget_options} -O- {url} > /dev/null"
    );
    let expected_code = expected_health_check_error_code(a);
    if let Some(code) = expected_code {
        full.push_str(&format!(" (or HTTP {code})"));
        // curl does not follow redirects, so its code is the final one. wget follows redirects, so
        // the code must be in the last response: a 3xx response is never the last one.
        status_check = format!(
            "curl -s -o /dev/null -w '%{{http_code}}'{curl_options} {url} | grep -qxE '[23][0-9][0-9]|{code}' || wget -S{wget_options} -O /dev/null {url} 2>&1 | grep -qE 'HTTP/[0-9.]+ (2[0-9][0-9]|{code})'"
        );
    }
    let (expected_text, warning) = expected_health_check_response_text(a, method);
    if let Some(w) = warning {
        warnings.push(w.to_owned());
    }
    let Some(expected_text) = expected_text else {
        return Some((format!("{status_check} || exit 1"), full, warnings));
    };
    // The text can contain credentials, so the deployment log does not show it.
    full.push_str(", and the response must contain the expected text");
    // Docker Compose interpolates $ in the healthcheck, so $$ keeps a literal $.
    let grep_text = crate::compose_parser::php::escapeshellarg(&expected_text).replace('$', "$$");
    let mut text_check = format!(
        "curl -s{curl_options} {url} | grep -qF -- {grep_text} || wget -q{wget_options} -O- {url} 2>/dev/null | grep -qF -- {grep_text}"
    );
    if expected_code.is_some() {
        // wget writes the body of a 4xx or 5xx response only with --content-on-error. BusyBox
        // wget rejects that option, so it is a separate fallback after the plain wget.
        text_check.push_str(&format!(
            " || wget -q{wget_options} --content-on-error -O- {url} 2>/dev/null | grep -qF -- {grep_text}"
        ));
    }
    Some((
        format!("{{ {status_check}; }} && {{ {text_check}; }} || exit 1"),
        full,
        warnings,
    ))
}

/// The inputs of the Compose file of a Docker image deployment.
#[derive(Debug)]
pub struct ComposeInput<'a> {
    pub a: &'a ApplicationRow,
    pub container_name: &'a str,
    pub image: &'a str,
    pub network: &'a str,
    pub labels: Vec<String>,
    /// `(name, mount_path, host_path)` of the persistent volumes.
    pub volumes: &'a [(String, String, Option<String>)],
    /// `"$fs_path:$mount_path"` of the file storages.
    pub file_volumes: &'a [String],
    /// `convertDockerRunToCompose($application->custom_docker_run_options)`, without the `--gpus`
    /// devices when the GPU settings apply.
    pub custom: PhpValue,
    /// `$this->mainServer->isSwarm()`.
    pub swarm: bool,
    /// `$this->pull_request_id !== 0`.
    pub preview: bool,
}

/// The Swarm part of `generate_compose_file()`.
fn swarm_service(a: &ApplicationRow, c: &ComposeInput<'_>, service: &mut PhpValue) {
    for key in [
        "container_name",
        "expose",
        "restart",
        "mem_limit",
        "memswap_limit",
        "mem_swappiness",
        "mem_reservation",
        "cpus",
        "cpuset",
        "cpu_shares",
    ] {
        service.remove(key);
    }
    let s = |k: &str| PhpValue::from(a.str(k).unwrap_or_default());
    let limits = || PhpValue::map([("cpus", s("limits_cpus")), ("memory", s("limits_memory"))]);
    let mut deploy = PhpValue::map([
        ("mode", PhpValue::from("replicated")),
        (
            "replicas",
            PhpValue::Int(a.int("swarm_replicas").unwrap_or(1)),
        ),
        (
            "update_config",
            PhpValue::map([("order", PhpValue::from("start-first"))]),
        ),
        (
            "rollback_config",
            PhpValue::map([("order", PhpValue::from("start-first"))]),
        ),
        ("labels", PhpValue::strings(c.labels.clone())),
        (
            "resources",
            PhpValue::map([("limits", limits()), ("reservations", limits())]),
        ),
    ]);
    // `Yaml::parse(base64_decode(...))` merged over the deploy section.
    if let Some(constraints) = a
        .str("swarm_placement_constraints")
        .filter(|t| !t.is_empty())
        .and_then(|t| base64::engine::general_purpose::STANDARD.decode(t).ok())
        .and_then(|t| String::from_utf8(t).ok())
        .and_then(|t| coolify_compat::yaml_parse::parse(&t, 50).ok())
        && let PhpValue::Array(items) = constraints
    {
        for (k, v) in items {
            if let coolify_compat::yaml::Key::Str(k) = k {
                deploy.set(&k, v);
            }
        }
    }
    if a.setting_bool("is_swarm_only_worker_nodes") {
        let worker = PhpValue::from("node.role == worker");
        if deploy.get_mut("placement").is_none() {
            deploy.set("placement", PhpValue::list([]));
        }
        if let Some(placement) = deploy.get_mut("placement") {
            if placement.get_mut("constraints").is_none() {
                placement.set("constraints", PhpValue::list([]));
            }
            if let Some(PhpValue::Array(list)) = placement.get_mut("constraints") {
                let next = i64::try_from(list.len()).unwrap_or_default();
                list.push((coolify_compat::yaml::Key::Int(next), worker));
            }
        }
    }
    if c.preview {
        deploy.set("replicas", PhpValue::Int(1));
    }
    service.set("deploy", deploy);
}

/// `generate_compose_file()` → `Yaml::dump($docker_compose, 10)`.
pub fn compose(c: &ComposeInput<'_>) -> String {
    let a = c.a;
    let s = |k: &str| a.str(k).unwrap_or_default().to_owned();
    let i = |k: &str, d: i64| a.int(k).unwrap_or(d);
    let ports = main_ports(a);
    let aliases: Vec<String> = std::iter::once(c.container_name.to_owned())
        .chain(
            a.str("custom_network_aliases")
                .and_then(|t| serde_json::from_str::<Vec<String>>(t).ok())
                .unwrap_or_default(),
        )
        .collect();
    let mut service = PhpValue::map([
        ("image", PhpValue::from(c.image)),
        ("container_name", PhpValue::from(c.container_name)),
        ("restart", PhpValue::from("unless-stopped")),
    ]);
    if !ports.is_empty() {
        service.set("expose", PhpValue::strings(ports.clone()));
    }
    service.set(
        "networks",
        PhpValue::map([(
            c.network.to_owned(),
            PhpValue::map([("aliases", PhpValue::strings(aliases))]),
        )]),
    );
    service.set("mem_limit", PhpValue::from(s("limits_memory")));
    service.set("memswap_limit", PhpValue::from(s("limits_memory_swap")));
    service.set(
        "mem_swappiness",
        PhpValue::Int(i("limits_memory_swappiness", 60)),
    );
    service.set(
        "mem_reservation",
        PhpValue::from(s("limits_memory_reservation")),
    );
    service.set(
        "cpus",
        PhpValue::Float(s("limits_cpus").trim().parse().unwrap_or(0.0)),
    );
    service.set("cpu_shares", PhpValue::Int(i("limits_cpu_shares", 1024)));
    service.set("env_file", PhpValue::strings([ENV_FILE]));
    if let Some(grace) = a.setting_int("stop_grace_period") {
        let g = if (1..=3600).contains(&grace) {
            grace
        } else {
            30
        };
        service.set("stop_grace_period", PhpValue::from(format!("{g}s")));
    }
    if a.raw.get("health_check_enabled").and_then(Value::as_bool) != Some(false)
        && let Some((cmd, _)) = healthcheck_command(a)
    {
        service.set(
            "healthcheck",
            PhpValue::map([
                ("test", PhpValue::strings(["CMD-SHELL".to_owned(), cmd])),
                (
                    "interval",
                    PhpValue::from(format!("{}s", i("health_check_interval", 5))),
                ),
                (
                    "timeout",
                    PhpValue::from(format!("{}s", i("health_check_timeout", 5))),
                ),
                ("retries", PhpValue::Int(i("health_check_retries", 10))),
                (
                    "start_period",
                    PhpValue::from(format!("{}s", i("health_check_start_period", 5))),
                ),
            ]),
        );
    }
    if let Some(Value::String(cpuset)) = a.raw.get("limits_cpuset") {
        service.set("cpuset", PhpValue::from(cpuset.as_str()));
    }
    if c.swarm {
        swarm_service(a, c, &mut service);
    } else {
        service.set("labels", PhpValue::strings(c.labels.clone()));
    }
    if a.setting_bool("is_gpu_enabled") {
        let devices = PhpValue::list([super::docker_run::gpu_device_reservation(&a.settings)]);
        // `$docker_compose['services'][...]['deploy']['resources']['reservations']['devices']`.
        let reservations = c
            .swarm
            .then(|| service.get_mut("deploy"))
            .flatten()
            .and_then(|d| d.get_mut("resources"))
            .and_then(|r| r.get_mut("reservations"));
        if let Some(reservations) = reservations {
            reservations.set("devices", devices);
        } else {
            service.set(
                "deploy",
                PhpValue::map([(
                    "resources",
                    PhpValue::map([("reservations", PhpValue::map([("devices", devices)]))]),
                )]),
            );
        }
    }
    if let Some(p) = a.str("ports_mappings").filter(|p| !p.is_empty()) {
        service.set("ports", PhpValue::strings(p.split(',').map(str::to_owned)));
    }
    let mut volume_entries: Vec<PhpValue> = Vec::new();
    let mut names = PhpValue::list([]);
    for (name, mount, host) in c.volumes {
        let source = host.as_deref().filter(|h| !h.is_empty()).unwrap_or(name);
        volume_entries.push(PhpValue::from(format!("{source}:{mount}")));
        if host.as_deref().is_none_or(str::is_empty) {
            names.set(
                name,
                PhpValue::map([
                    ("name", PhpValue::from(name.as_str())),
                    ("external", PhpValue::Bool(false)),
                ]),
            );
        }
    }
    volume_entries.extend(c.file_volumes.iter().map(|v| PhpValue::from(v.as_str())));
    if !volume_entries.is_empty() {
        service.set("volumes", PhpValue::list(volume_entries));
    }
    let consistent = a.setting_bool("is_consistent_container_name_enabled");
    let mut custom = c.custom.clone();
    if !matches!(&custom, PhpValue::Array(items) if items.is_empty()) {
        let mut first = |key: &str| {
            let value = custom.get_mut(key).and_then(|v| match v {
                PhpValue::Array(items) => items.first().map(|(_, v)| v.clone()),
                _ => None,
            });
            match value {
                Some(PhpValue::Str(s)) if !s.is_empty() && s != "0" => Some(s),
                _ => None,
            }
        };
        let (ipv4, ipv6) = (first("ip"), first("ip6"));
        custom.remove("ip");
        custom.remove("ip6");
        if !consistent && (ipv4.is_some() || ipv6.is_some()) {
            service.remove("networks");
        }
        for (key, ip) in [("ipv4_address", ipv4), ("ipv6_address", ipv6)] {
            let Some(ip) = ip else { continue };
            if service.get_mut("networks").is_none() {
                service.set("networks", PhpValue::list([]));
            }
            if let Some(networks) = service.get_mut("networks") {
                if networks.get_mut(c.network).is_none() {
                    networks.set(c.network, PhpValue::list([]));
                }
                if let Some(network) = networks.get_mut(c.network) {
                    network.set(key, PhpValue::Str(ip));
                }
            }
        }
        super::docker_run::array_merge_recursive(&mut service, custom);
    }
    // `$docker_compose['services'][$this->application->uuid]` with a consistent container name.
    let service_key = if consistent {
        a.uuid.clone()
    } else {
        c.container_name.to_owned()
    };
    let mut compose = PhpValue::map([
        ("services", PhpValue::map([(service_key, service)])),
        (
            "networks",
            PhpValue::map([(
                c.network.to_owned(),
                PhpValue::map([
                    ("external", PhpValue::Bool(true)),
                    ("name", PhpValue::from(c.network)),
                    ("attachable", PhpValue::Bool(true)),
                ]),
            )]),
        ),
    ]);
    if !matches!(&names, PhpValue::Array(v) if v.is_empty()) {
        compose.set("volumes", names);
    }
    yaml::dump(&compose, 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `previewCustomLabels()` (v4.7.9): previews keep the custom labels that do not route.
    #[test]
    fn previews_keep_the_custom_labels_that_are_not_proxy_labels() {
        let text = "traefik.enable=true\ncom.example.team=web\n  caddy_0=example.com\ncoolify.managed=true\n\nlogging=json ";
        assert_eq!(
            preview_custom_labels(Some(text)),
            vec!["com.example.team=web".to_owned(), "logging=json".to_owned()]
        );
        assert!(preview_custom_labels(None).is_empty());
        assert!(preview_custom_labels(Some("  ")).is_empty());
    }

    fn var(id: i64, key: &str, value: &str, is_preview: bool) -> Var {
        Var {
            id,
            key: key.into(),
            value: Some(value.into()),
            resolved: Some(value.into()),
            is_literal: false,
            is_multiline: false,
            is_shared: false,
            is_shown_once: false,
            is_runtime: true,
            is_buildtime: true,
            is_preview,
            uses_legacy_escaping: false,
            remote: false,
            preserve_compose_null: false,
            cipher: None,
            order: None,
        }
    }

    fn app() -> ApplicationRow {
        let mut raw = coolify_db::records::Record::new();
        raw.insert("ports_exposes".into(), "3000".into());
        let mut settings = coolify_db::records::Record::new();
        settings.insert("include_coolify_default_variables".into(), false.into());
        ApplicationRow {
            id: 1,
            uuid: "app".into(),
            team_id: 1,
            raw,
            settings,
            environment: Default::default(),
            project: Default::default(),
            team: Default::default(),
            destination: None,
        }
    }

    fn lines(production_values: Vec<Var>, preview: &[Var]) -> Vec<String> {
        let preview_keys = preview.iter().map(|v| v.key.clone()).collect();
        let ctx = EnvContext {
            commit: "abc",
            branch: None,
            compose: None,
            container_name: "app-pr-7",
            project_name: None,
            environment_name: None,
            server_ip: None,
            preview: Some(Some("https://pr-7.example.com")),
            production_values,
            preview_keys,
        };
        runtime_env(&app(), preview, &ctx).0
    }

    /// The production `PORT` and `HOST` that a preview gets as a fallback are not added twice.
    #[test]
    fn previews_do_not_repeat_port_and_host_of_the_production_fallback() {
        let preview = [var(11, "DATABASE_URL", "postgres://preview", true)];
        let production = vec![
            var(1, "PORT", "8080", false),
            var(2, "HOST", "127.0.0.1", false),
        ];
        let got = lines(production, &preview);
        assert_eq!(
            got.iter().filter(|l| l.starts_with("PORT=")).count(),
            1,
            "{got:?}"
        );
        assert_eq!(
            got.iter().filter(|l| l.starts_with("HOST=")).count(),
            1,
            "{got:?}"
        );
        assert!(!got.contains(&"HOST=0.0.0.0".to_owned()));
    }

    /// `generate_runtime_environment_variables()` of a preview: one from an older Coolify release
    /// (`keeps_production_values`) also gets the production variables without a preview copy.
    #[test]
    fn previews_from_before_the_upgrade_keep_production_values() {
        let preview = [var(11, "DATABASE_URL", "postgres://preview", true)];
        let production = vec![
            var(1, "DATABASE_URL", "postgres://production", false),
            var(2, "SECRET_KEY", "s3cret", false),
        ];
        let new = lines(Vec::new(), &preview);
        assert!(
            new.contains(&r#"DATABASE_URL="postgres://preview""#.to_owned()),
            "{new:?}"
        );
        assert!(!new.iter().any(|l| l.starts_with("SECRET_KEY=")));
        let kept = lines(production.clone(), &preview);
        assert!(kept.contains(&r#"DATABASE_URL="postgres://preview""#.to_owned()));
        assert!(!kept.contains(&r#"DATABASE_URL="postgres://production""#.to_owned()));
        let position = |l: &str| kept.iter().position(|x| x == l);
        assert!(
            position(r#"SECRET_KEY="s3cret""#) > position(r#"DATABASE_URL="postgres://preview""#)
        );
        // The caller passes no production values when the preview has no runtime preview
        // variable (`previewGetsProductionRuntimeFallback()`), so nothing is added then.
        assert!(
            !lines(Vec::new(), &[])
                .iter()
                .any(|l| l.starts_with("SECRET_KEY="))
        );
    }
}
