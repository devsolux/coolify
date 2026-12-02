//! `StartRedis::handle`.

use coolify_compat::yaml::{self, PhpValue};
use coolify_remote::shell::quote;
use serde_json::Value;

use super::StartContext;
use super::common::{
    CONFIGURATION_DIR, b64, ca_mount, database_labels, finish_commands,
    health_check_port_arguments, healthcheck, limits, networks, php_filled, volume_entries,
};
use super::env::add_coolify_variables;

/// The `redis_username` accessor: the first REDIS_USERNAME value when filled, else `default`;
/// with its resolved form.
fn username(ctx: &StartContext<'_>) -> (String, String) {
    match ctx.variables.iter().find(|v| v.key == "REDIS_USERNAME") {
        Some(v) if v.value.as_deref().is_some_and(|x| !x.is_empty()) => (
            v.value.clone().unwrap_or_default(),
            v.resolved.clone().unwrap_or_default(),
        ),
        _ => ("default".into(), "default".into()),
    }
}

/// `$env->update(['value' => $this->database->redis_username])` for each non-shared
/// REDIS_USERNAME: written only when the value changes (the `encrypted` cast's dirty check).
pub(crate) fn username_updates(ctx: &StartContext<'_>) -> Vec<(i64, String)> {
    let (name, _) = username(ctx);
    ctx.variables
        .iter()
        .filter(|v| {
            v.key == "REDIS_USERNAME" && !v.is_shared && v.value.as_deref() != Some(name.as_str())
        })
        .map(|v| (v.id, name.clone()))
        .collect()
}

/// `StartRedis::healthCheckCommand()` (v4.7.9: an exec test, no shell): the ping carries the
/// server password, and `-e` makes `redis-cli` exit non-zero on error replies (NOAUTH, LOADING);
/// Redis before 6.2 has no `-e`. A custom `redis.conf` with its own `requirepass` has a password
/// Coolify does not know, so that check only requires that the server replies. The port of a
/// custom configuration is `healthCheckPortArguments($this->database->redis_conf)`.
fn health_check_command(redis_conf: Option<&str>, password: &str, image: &str) -> Vec<String> {
    let mut test = vec!["CMD".to_owned(), "redis-cli".to_owned()];
    test.extend(health_check_port_arguments(redis_conf, "-p"));
    if redis_conf.is_some_and(|c| c.contains("requirepass")) {
        test.push("ping".to_owned());
        return test;
    }
    test.extend([
        "-a".to_owned(),
        password.to_owned(),
        "--no-auth-warning".to_owned(),
    ]);
    if !redis_without_exit_on_error(image) {
        test.push("-e".to_owned());
    }
    test.push("ping".to_owned());
    test
}

/// `preg_match('~(^|/)redis:([0-5]|6\.[01])\b~', $image)`: Redis before 6.2.
fn redis_without_exit_on_error(image: &str) -> bool {
    static OLD_REDIS: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(^|/)redis:([0-5]|6\.[01])(?-u:\b)").ok());
    OLD_REDIS.as_ref().is_some_and(|re| re.is_match(image))
}

pub(super) fn start_commands(ctx: &StartContext<'_>) -> (Vec<String>, String) {
    let d = ctx.db;
    let name = d.uuid.as_str();
    let dir = format!("{CONFIGURATION_DIR}/{name}");
    let mut commands: Vec<String> = vec![
        "echo 'Starting database.'".into(),
        "echo 'Creating directories.'".into(),
        format!("mkdir -p {dir}"),
        "echo 'Directories created successfully.'".into(),
    ];
    commands.extend(ctx.ssl_commands.iter().cloned());
    commands.extend(ctx.ensure_commands.iter().cloned());
    let (mut volume_list, volume_names) = volume_entries(&ctx.volumes);
    volume_list.extend(ctx.file_mounts.iter().map(|m| PhpValue::from(m.as_str())));

    // generate_environment_variables
    let legacy_quoting = d.bool("legacy_password_quoting");
    let password_var = ctx.variables.iter().find(|v| v.key == "REDIS_PASSWORD");
    // The `redis_password` accessor: the stored REDIS_PASSWORD value, unresolved.
    let mut password = password_var
        .and_then(|v| v.value.clone())
        .unwrap_or_default();
    // serverPasswordEnvironmentVariable(): legacy databases keep the stored value.
    let server_password_var = password_var.filter(|_| !legacy_quoting);
    let mut env: Vec<String> = Vec::new();
    for v in &ctx.variables {
        if server_password_var.is_some_and(|p| p.id == v.id) {
            let raw = v.resolved.clone().unwrap_or_default();
            if !raw.is_empty() {
                password = v.compose_file_value(&raw, true);
            }
        }
        let line_value = if v.key == "REDIS_USERNAME" && !v.is_shared {
            // The variable now holds `redis_username` (see `username_updates`).
            let mut synced = v.clone();
            synced.resolved = Some(username(ctx).1);
            synced.container_value()
        } else {
            v.container_value()
        };
        env.push(format!("{}={}", v.key, line_value.unwrap_or_default()));
    }
    add_coolify_variables(&mut env, ctx);

    // add_custom_redis
    let conf = php_filled(d.str("redis_conf")).map(str::to_owned);
    if let Some(c) = &conf {
        commands.push(format!(
            "echo '{}' | base64 -d | tee {dir}/redis.conf > /dev/null",
            b64(c)
        ));
    }

    // buildStartCommand / requirePassArgument
    let keeps_unquoted = legacy_quoting
        && password.contains([
            '\\', '\'', '"', ';', '&', '|', '<', '>', ' ', '\t', '\r', '\n',
        ]);
    let password_arg = if keeps_unquoted {
        password.clone()
    } else {
        quote(&password)
    };
    let conf_path = "/usr/local/etc/redis/redis.conf";
    let mut command = match &conf {
        Some(c) if c.contains("requirepass") => format!("redis-server {conf_path}"),
        Some(_) => format!("redis-server {conf_path} --requirepass {password_arg}"),
        None => format!("redis-server --requirepass {password_arg} --appendonly yes"),
    };
    if d.bool("enable_ssl") {
        command.push_str(" --tls-port 6380 --tls-cert-file /etc/redis/certs/server.crt --tls-key-file /etc/redis/certs/server.key --tls-ca-cert-file /etc/redis/certs/coolify-ca.crt --tls-auth-clients optional");
    }

    let mut service = PhpValue::map([
        ("image", PhpValue::from(d.str("image").unwrap_or_default())),
        ("command", PhpValue::from(command)),
        ("container_name", PhpValue::from(name)),
        ("environment", PhpValue::strings(env)),
        ("restart", PhpValue::from("unless-stopped")),
        ("networks", PhpValue::strings([ctx.network.clone()])),
        ("labels", database_labels(d)),
        ("healthcheck", {
            let test = health_check_command(
                d.str("redis_conf"),
                &password,
                d.str("image").unwrap_or_default(),
            );
            healthcheck(d, &test.iter().map(String::as_str).collect::<Vec<_>>())
        }),
    ]);
    for (k, v) in limits(d) {
        service.set(k, v);
    }
    // `! is_null($this->database->limits_cpuset)` (an empty string is kept).
    if let Some(Value::String(cpuset)) = d.raw.get("limits_cpuset") {
        service.set("cpuset", PhpValue::from(cpuset.as_str()));
    }
    if let Some(ports) = d.str("ports_mappings") {
        service.set(
            "ports",
            PhpValue::strings(ports.split(',').map(str::to_owned)),
        );
    }
    ctx.apply_logging(&mut service);
    let mut volumes = PhpValue::list(volume_list);
    if d.bool("enable_ssl") {
        volumes.push(ca_mount("/etc/redis/certs/coolify-ca.crt"));
    }
    if conf.is_some() {
        volumes.push(PhpValue::map([
            ("type", PhpValue::from("bind")),
            ("source", PhpValue::from(format!("{dir}/redis.conf"))),
            ("target", PhpValue::from(conf_path)),
            ("read_only", PhpValue::Bool(true)),
        ]));
    }
    service.set("volumes", volumes);
    ctx.apply_docker_options(&mut service);
    if d.raw.get("health_check_enabled").and_then(Value::as_bool) == Some(false) {
        service.remove("healthcheck");
    }
    let mut compose = PhpValue::map([
        ("services", PhpValue::map([(name, service)])),
        ("networks", networks(&ctx.network)),
    ]);
    if !matches!(&volume_names, PhpValue::Array(v) if v.is_empty()) {
        compose.set("volumes", volume_names);
    }
    let compose_yaml = yaml::dump(&compose, 10);
    let mut extra: Vec<String> = Vec::new();
    if d.bool("enable_ssl") {
        extra.push(format!(
            "chown -R 999:999 {dir}/ssl/server.key {dir}/ssl/server.crt"
        ));
    }
    if conf.is_some() {
        extra.push(format!("chown 999:999 {dir}/redis.conf"));
    }
    finish_commands(
        &mut commands,
        d,
        ctx.server,
        &compose_yaml,
        ctx.now,
        &extra,
        &ctx.start_pins,
    );
    (commands, compose_yaml)
}

#[cfg(test)]
mod tests {
    use super::health_check_command;

    fn test(conf: Option<&str>, password: &str, image: &str) -> Vec<String> {
        health_check_command(conf, password, image)
    }

    /// The ping authenticates with the server password, as an exec argument.
    #[test]
    fn health_check_pings_with_the_password() {
        assert_eq!(
            test(None, "p w", "valkey/valkey:9-alpine"),
            [
                "CMD",
                "redis-cli",
                "-a",
                "p w",
                "--no-auth-warning",
                "-e",
                "ping"
            ]
        );
        // A configuration without its own `requirepass` still uses Coolify's password, and its
        // last `port` line is the port of the ping.
        assert_eq!(
            test(
                Some("port 6380\nmaxmemory 256mb\nport 6381"),
                "a;b",
                "redis:8"
            ),
            [
                "CMD",
                "redis-cli",
                "-p",
                "6381",
                "-a",
                "a;b",
                "--no-auth-warning",
                "-e",
                "ping"
            ]
        );
        // Redis before 6.2 has no `-e`.
        for image in [
            "redis:6.0",
            "redis:5-alpine",
            "docker.io/library/redis:6.1.2",
        ] {
            assert_eq!(
                test(None, "x", image),
                ["CMD", "redis-cli", "-a", "x", "--no-auth-warning", "ping"],
                "{image}"
            );
        }
        for image in ["redis:6.2", "redis:7.2", "redis:50", "myredis:5"] {
            assert!(test(None, "x", image).contains(&"-e".to_owned()), "{image}");
        }
    }

    #[test]
    fn health_check_of_a_custom_requirepass_only_needs_a_reply() {
        assert_eq!(
            test(
                Some("requirepass other\nmaxmemory 1gb"),
                "secret",
                "redis:8"
            ),
            ["CMD", "redis-cli", "ping"]
        );
    }
}
