//! Helpers every database start action uses (upstream helpers in
//! bootstrap/helpers/docker.php and shared.php).

use chrono::{NaiveDateTime, Utc};

use crate::Jobs;
use crate::image_scan::update::image_start_pin::{self, Pins};
use crate::server::ServerInfo;

/// `database_configuration_dir()` with upstream's default base path.
pub(crate) const CONFIGURATION_DIR: &str = "/data/coolify/databases";

pub(crate) fn now() -> NaiveDateTime {
    Jobs::now()
}

/// `hrtime(true)` stands in as a monotonic nanosecond counter for log ordering.
pub(crate) fn hrtime() -> i64 {
    Utc::now().timestamp_nanos_opt().unwrap_or_default()
}

/// `Str::slug($title)` for the label values (ASCII transliteration is not ported:
/// non-ASCII letters are kept, lowercased).
pub fn slug(title: &str) -> String {
    let mut s = title.replace('_', "-");
    s = s.replace('@', "-at-");
    let lowered = s.to_lowercase();
    let kept: String = lowered
        .chars()
        .filter(|c| *c == '-' || c.is_alphanumeric() || c.is_whitespace())
        .collect();
    let mut out = String::new();
    let mut sep = false;
    for c in kept.chars() {
        if c == '-' || c.is_whitespace() {
            sep = true;
        } else {
            if sep && !out.is_empty() {
                out.push('-');
            }
            sep = false;
            out.push(c);
        }
    }
    out
}

/// `coolifyHelperImage():getHelperVersion()` (`config/constants.php`).
pub(crate) fn helper_image(_jobs: &Jobs) -> String {
    format!("docker.io/coollabsio/coolify-helper:{HELPER_VERSION}")
}

/// `config('constants.coolify.helper_version')`.
pub(crate) const HELPER_VERSION: &str = "1.0.19";

/// The bind mount of the CA certificate into a database with SSL.
pub(crate) fn ca_mount(target: &str) -> coolify_compat::yaml::PhpValue {
    use coolify_compat::yaml::PhpValue;
    PhpValue::map([
        ("type", PhpValue::from("bind")),
        ("source", PhpValue::from("/data/coolify/ssl/coolify-ca.crt")),
        ("target", PhpValue::from(target)),
        ("read_only", PhpValue::Bool(true)),
    ])
}

/// `dockerStopCommand($timeout, $containers, $server)`.
pub(crate) fn docker_stop_command(
    timeout: u32,
    container: &str,
    docker_version: Option<&str>,
) -> String {
    let normalized = crate::checks::parse_docker_engine_version(docker_version);
    let new_flag = normalized.as_deref().is_some_and(|v| {
        let mut p = v.split('.').map(|x| x.parse::<u64>().unwrap_or(0));
        (
            p.next().unwrap_or(0),
            p.next().unwrap_or(0),
            p.next().unwrap_or(0),
        ) >= (28, 0, 0)
    });
    let flag = if new_flag {
        format!("--timeout={timeout}")
    } else {
        format!("--time={timeout}")
    };
    format!("docker stop {flag} {container}")
}

/// `ExecutesDatabaseStartCommands::pullImageCommands($composeFile)`: the image pull of the start:
/// the scanned build of a "Pull latest" security update when one waits for this database (the
/// compose file keeps the tag), else a pull of the configured image. `pins` are
/// `ImageStartPin::for(ImageStartPin::take($database), [$database->image])`
/// ([`StartContext::start_pins`](super::StartContext::start_pins)).
pub(crate) fn pull_image_commands(
    compose_file: &str,
    server: &ServerInfo,
    pins: &Pins,
) -> Vec<String> {
    let prefix = server_docker_config_prefix(server);
    if pins.is_empty() {
        vec![format!("{prefix}docker compose -f {compose_file} pull")]
    } else {
        image_start_pin::commands(pins, prefix)
    }
}

/// `serverDockerConfigPrefix`.
pub(crate) fn server_docker_config_prefix(server: &ServerInfo) -> &'static str {
    if server.is_non_root() {
        r#"DOCKER_CONTEXT=default DOCKER_CONFIG="$(find "$HOME/.docker/config.json" -maxdepth 0 -exec dirname {} \; 2>/dev/null)" "#
    } else {
        ""
    }
}

/// `dockerReadOnlyFileMountOption($source, $target)` (v4.7.9): a read-only bind mount of one host
/// file. `-v` creates a missing host path as an empty directory, so a missing backup file would
/// be uploaded as a folder; `--mount` fails instead.
pub(crate) fn docker_read_only_file_mount_option(source: &str, target: &str) -> String {
    format!(
        "--mount {}",
        coolify_remote::shell::quote(&format!(
            "type=bind,source={source},target={target},readonly"
        ))
    )
}

/// `escapeDollarSign`.
pub(crate) fn escape_dollar(v: &str) -> String {
    v.replace('$', "$$")
}

/// `base64_encode`.
pub(crate) fn b64(s: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
}

/// `generate_readme_file($name, now())`: `sanitize_string` keeps the plain text.
pub(crate) fn readme(name: &str, at: NaiveDateTime) -> String {
    format!(
        "Resource name: {name}\nLatest Deployment Date: {}",
        at.format("%Y-%m-%d %H:%M:%S")
    )
}
/// `generate_local_persistent_volumes` and `..._only_volume_names` of the start actions:
/// the service `volumes` entries and the top-level named volumes.
pub(crate) fn volume_entries(
    volumes: &[(String, String, Option<String>)],
) -> (
    Vec<coolify_compat::yaml::PhpValue>,
    coolify_compat::yaml::PhpValue,
) {
    use coolify_compat::yaml::PhpValue;
    let mut entries = Vec::new();
    let mut names = PhpValue::list([]);
    for (name, mount, host) in volumes {
        match host.as_deref().filter(|h| !h.is_empty()) {
            Some(h) => entries.push(PhpValue::from(format!("{h}:{mount}"))),
            None => {
                entries.push(PhpValue::from(format!("{name}:{mount}")));
                names.set(
                    name,
                    PhpValue::map([
                        ("name", PhpValue::from(name.as_str())),
                        ("external", PhpValue::Bool(false)),
                    ]),
                );
            }
        }
    }
    (entries, names)
}

/// `healthCheckConfiguration($test)` (HasDatabaseHealthCheck).
pub(crate) fn healthcheck(
    d: &coolify_db::databases::DatabaseRow,
    test: &[&str],
) -> coolify_compat::yaml::PhpValue {
    use coolify_compat::yaml::PhpValue;
    let int = |k: &str, default: i64| d.int(k).unwrap_or(default);
    PhpValue::map([
        ("test", PhpValue::strings(test.iter().copied())),
        (
            "interval",
            PhpValue::from(format!("{}s", int("health_check_interval", 15))),
        ),
        (
            "timeout",
            PhpValue::from(format!("{}s", int("health_check_timeout", 5))),
        ),
        ("retries", PhpValue::Int(int("health_check_retries", 5))),
        (
            "start_period",
            PhpValue::from(format!("{}s", int("health_check_start_period", 5))),
        ),
    ])
}

/// `healthCheckPortArguments($configuration, $option)` (HasDatabaseHealthCheck, v4.7.9): the
/// last `port` line of a custom configuration (`port 6380`, `port = 5433`, `port: 27018`), as
/// `[$option, port]` for the healthcheck client, or nothing.
pub(crate) fn health_check_port_arguments(
    configuration: Option<&str>,
    option: &str,
) -> Vec<String> {
    static PORT: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?mi)^[ \t\n\x0B\x0C\r]*port[ \t\n\x0B\x0C\r]*[=: \t\n\x0B\x0C\r][ \t\n\x0B\x0C\r]*["']?([0-9]+)"#).ok()
    });
    let Some(re) = PORT.as_ref() else {
        return Vec::new();
    };
    match re
        .captures_iter(configuration.unwrap_or_default())
        .filter_map(|c| c.get(1))
        .last()
    {
        Some(port) => vec![option.to_owned(), port.as_str().to_owned()],
        None => Vec::new(),
    }
}

/// `defaultDatabaseLabels($database)`.
pub(crate) fn database_labels(
    d: &coolify_db::databases::DatabaseRow,
) -> coolify_compat::yaml::PhpValue {
    use serde_json::Value;
    let name = d.str("name").unwrap_or_default();
    let project = d
        .project
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let environment = d
        .environment
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    coolify_compat::yaml::PhpValue::strings([
        "coolify.managed=true".to_owned(),
        "coolify.type=database".to_owned(),
        format!("coolify.databaseUuid={}", d.uuid),
        format!("coolify.resourceName={}", slug(name)),
        format!("coolify.serviceName={}", slug(name)),
        format!("coolify.projectName={}", slug(project)),
        format!("coolify.environmentName={}", slug(environment)),
        format!("coolify.database.subType={}", d.kind.type_name()),
    ])
}

/// The resource limit keys every database service gets, after `labels` and `healthcheck`.
pub(crate) fn limits(
    d: &coolify_db::databases::DatabaseRow,
) -> Vec<(&'static str, coolify_compat::yaml::PhpValue)> {
    use coolify_compat::yaml::PhpValue;
    let s = |k: &str| d.str(k).unwrap_or_default().to_owned();
    vec![
        ("mem_limit", PhpValue::from(s("limits_memory"))),
        ("memswap_limit", PhpValue::from(s("limits_memory_swap"))),
        (
            "mem_swappiness",
            PhpValue::Int(d.int("limits_memory_swappiness").unwrap_or(60)),
        ),
        (
            "mem_reservation",
            PhpValue::from(s("limits_memory_reservation")),
        ),
        (
            "cpus",
            PhpValue::Float(s("limits_cpus").trim().parse().unwrap_or(0.0)),
        ),
        (
            "cpu_shares",
            PhpValue::Int(d.int("limits_cpu_shares").unwrap_or(1024)),
        ),
    ]
}

/// The external network block of a database compose file.
pub(crate) fn networks(network: &str) -> coolify_compat::yaml::PhpValue {
    use coolify_compat::yaml::PhpValue;
    PhpValue::map([(
        network.to_owned(),
        PhpValue::map([
            ("external", PhpValue::Bool(true)),
            ("name", PhpValue::from(network)),
            ("attachable", PhpValue::Bool(true)),
        ]),
    )])
}

/// The commands after the compose file is built: write it and the README, pull,
/// replace the old container and start (`$extra` runs after the pull, e.g. `chown`).
pub(crate) fn finish_commands(
    commands: &mut Vec<String>,
    d: &coolify_db::databases::DatabaseRow,
    server: &ServerInfo,
    compose_yaml: &str,
    now: NaiveDateTime,
    extra: &[String],
    pins: &Pins,
) {
    let name = d.uuid.as_str();
    let dir = format!("{CONFIGURATION_DIR}/{name}");
    commands.push(format!(
        "echo '{}' | base64 -d | tee {dir}/docker-compose.yml > /dev/null",
        b64(compose_yaml)
    ));
    commands.push(format!(
        "echo '{}' | tee {dir}/README.md > /dev/null",
        readme(d.str("name").unwrap_or_default(), now)
    ));
    commands.push(format!(
        "echo {}",
        coolify_remote::shell::quote(&format!(
            "Pulling {} image.",
            d.str("image").unwrap_or_default()
        ))
    ));
    commands.extend(pull_image_commands(
        &format!("{dir}/docker-compose.yml"),
        server,
        pins,
    ));
    commands.extend(extra.iter().cloned());
    // v4.7.9: 30 seconds for the database to shut down cleanly.
    commands.push(format!(
        "{} 2>/dev/null || true",
        docker_stop_command(30, name, server.docker_version())
    ));
    commands.push(format!("docker rm -f {name} 2>/dev/null || true"));
    commands.push(format!("docker compose -f {dir}/docker-compose.yml up -d"));
    commands.push("echo 'Database started.'".into());
}

/// PHP `! is_null($v) && ! empty($v)` for a string attribute (`"0"` is empty).
pub(crate) fn php_filled(v: Option<&str>) -> Option<&str> {
    v.filter(|s| !s.is_empty() && *s != "0")
}

/// The `ports` entries (`ports_mappings_array`).
pub(crate) fn ports(
    d: &coolify_db::databases::DatabaseRow,
) -> Option<coolify_compat::yaml::PhpValue> {
    d.str("ports_mappings")
        .map(|p| coolify_compat::yaml::PhpValue::strings(p.split(',').map(str::to_owned)))
}

/// `! is_null($this->database->limits_cpuset)`: an empty string is kept.
pub(crate) fn cpuset(
    d: &coolify_db::databases::DatabaseRow,
) -> Option<coolify_compat::yaml::PhpValue> {
    match d.raw.get("limits_cpuset") {
        Some(serde_json::Value::String(c)) => {
            Some(coolify_compat::yaml::PhpValue::from(c.as_str()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::health_check_port_arguments as port;

    #[test]
    fn read_only_file_mounts_use_mount() {
        assert_eq!(
            super::docker_read_only_file_mount_option("/data/a b.dmp", "/data/a b.dmp"),
            "--mount 'type=bind,source=/data/a b.dmp,target=/data/a b.dmp,readonly'"
        );
    }

    #[test]
    fn the_last_port_line_of_a_configuration() {
        assert_eq!(port(None, "-p"), Vec::<String>::new());
        assert_eq!(port(Some("maxmemory 1gb"), "-p"), Vec::<String>::new());
        assert_eq!(port(Some("port 6380"), "-p"), ["-p", "6380"]);
        assert_eq!(
            port(Some("listen_addresses = '*'\nport = 5433\n"), "-p"),
            ["-p", "5433"]
        );
        assert_eq!(
            port(Some("net:\n  port: 27018\n  bindIp: 0.0.0.0"), "--port"),
            ["--port", "27018"]
        );
        assert_eq!(port(Some("PORT=\"7000\"\nport 7001"), "-p"), ["-p", "7001"]);
        // Not a `port` line.
        assert_eq!(port(Some("tls-port 6380"), "-p"), Vec::<String>::new());
        assert_eq!(port(Some("# port 6380"), "-p"), Vec::<String>::new());
    }
}
