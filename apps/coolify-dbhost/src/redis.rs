//! The Redis component and the Redis of the projects.
//!
//! Each project has a Redis of its own, in its own container. The rules (the registry, `redis.conf`, the compose
//! files, `connection.env`, the 60% rule) are in `coolify_dbhost::redis`; what runs here writes the files, starts the
//! containers, and proves what the application may and may not do. Passwords go to Redis through standard input and
//! to clients through env files, never through the arguments of a process.

use std::io;

use coolify_dbhost::config::{Config, valid_project_name};
use coolify_dbhost::paths::{CA_HOST_PATH, NETWORK};
use coolify_dbhost::projects::{
    AnyDatabase, DatabaseRow, Engine, Kind, connection_values, valid_password,
};
use coolify_dbhost::redis::{
    REDIS_HOME, REDIS_PORT, REDIS_TLS_PORT, RedisProject, container, dir, fits, next_port,
    used_bytes, used_mb,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::host::{Host, Output};
use crate::log::Sink;
use crate::projects::Secret;
use crate::{docker, firewall, mysql, tls};

pub const COMPONENT: &str = "redis";

fn image(c: &Config) -> &str {
    c.get("REDIS_IMAGE")
}

/// The names of the projects with a Redis, sorted.
pub fn names(h: &dyn Host) -> Vec<String> {
    let out = h
        .run(
            "find",
            &[
                REDIS_HOME,
                "-mindepth",
                "2",
                "-maxdepth",
                "2",
                "-name",
                "project.conf",
                "-printf",
                "%h\n",
            ],
            None,
        )
        .ok()
        .filter(Output::ok)
        .map(|o| o.stdout)
        .unwrap_or_default();
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|l| l.rsplit('/').next())
        .filter(|n| valid_project_name(n))
        .map(str::to_owned)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Whether the project of that name has a Redis.
pub fn exists(h: &dyn Host, name: &str) -> bool {
    valid_project_name(name) && h.exists(&format!("{}/project.conf", dir(name)))
}

/// The passwords of a project's Redis. Their `Debug` shows neither.
pub struct Passwords {
    pub app: Secret,
    pub admin: Secret,
}

impl std::fmt::Debug for Passwords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Passwords(..)")
    }
}

/// A Redis's registry entry and its passwords.
pub fn load(h: &dyn Host, name: &str) -> io::Result<(RedisProject, Passwords)> {
    if !exists(h, name) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("project '{name}' has no Redis"),
        ));
    }
    let d = dir(name);
    let project = RedisProject::parse(name, &h.read_file(&format!("{d}/project.conf"))?)
        .map_err(io::Error::other)?;
    let read = |file: &str| {
        h.read_file(&format!("{d}/{file}"))
            .map(|p| p.trim().to_owned())
            .unwrap_or_default()
    };
    let (app, admin) = (read("password"), read("admin_password"));
    if !valid_password(&app) || !valid_password(&admin) {
        return Err(io::Error::other(format!(
            "the registry entry of Redis '{name}' is damaged"
        )));
    }
    Ok((
        project,
        Passwords {
            app: Secret(app),
            admin: Secret(admin),
        },
    ))
}

fn save(h: &dyn Host, p: &RedisProject) -> io::Result<()> {
    h.write_if_changed(
        &format!("{}/project.conf", dir(&p.name)),
        0o600,
        &p.render(),
    )?;
    Ok(())
}

fn sha256(v: &str) -> String {
    hex::encode(Sha256::digest(v.as_bytes()))
}

/// Runs one command as the user `dbhost`. The password goes through standard input.
pub fn admin(h: &dyn Host, p: &RedisProject, pw: &Passwords, command: &str) -> io::Result<String> {
    let input = format!("AUTH dbhost {}\n{command}\n", pw.admin.0);
    let out = h.run(
        "docker",
        &["exec", "-i", &p.container(), "redis-cli", "-p", "6379"],
        Some(input.as_bytes()),
    )?;
    if !out.ok() {
        return Err(io::Error::other(format!(
            "{}: {}",
            p.container(),
            out.reason()
        )));
    }
    let mut lines = out.stdout.lines();
    if lines.next().map(str::trim) != Some("OK") {
        return Err(io::Error::other(format!(
            "{}: the agent could not sign in",
            p.container()
        )));
    }
    let rest: Vec<&str> = lines.collect();
    let answer = rest.join("\n");
    for refusal in [
        "ERR",
        "NOPERM",
        "WRONGPASS",
        "NOAUTH",
        "LOADING",
        "BUSY",
        "MISCONF",
    ] {
        if answer.starts_with(refusal) {
            return Err(io::Error::other(format!(
                "{}: {}",
                p.container(),
                rest.first().copied().unwrap_or_default()
            )));
        }
    }
    Ok(answer)
}

fn compose(h: &dyn Host, p: &RedisProject, args: &[&str]) -> io::Result<()> {
    let d = dir(&p.name);
    let main = format!("{d}/compose.yaml");
    let public = format!("{d}/compose.public.yaml");
    let mut argv = vec!["compose", "-f", main.as_str()];
    if p.port.is_some() {
        argv.extend(["-f", public.as_str()]);
    }
    argv.extend_from_slice(args);
    h.must("docker", &argv)?;
    Ok(())
}

/// Brings a Redis to its declared state. A changed configuration, port or image needs a new container; that happens
/// with `recreate` or when there is none yet, otherwise in the maintenance window. Returns whether a change waits for
/// it.
pub fn apply(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    name: &str,
    recreate: bool,
) -> io::Result<bool> {
    let (p, pw) = load(h, name)?;
    let d = dir(name);
    let cn = p.container();
    h.must(
        "install",
        &[
            "-d",
            "-m",
            "0750",
            "-o",
            "999",
            "-g",
            "999",
            &format!("{d}/data"),
        ],
    )?;
    h.must(
        "install",
        &[
            "-d",
            "-m",
            "0750",
            "-o",
            "root",
            "-g",
            "999",
            &format!("{d}/conf"),
        ],
    )?;
    let cert_changed = tls::ensure_server_cert(
        h,
        log,
        &format!("{d}/tls"),
        &cn,
        "999:999",
        c.get("PUBLIC_HOST"),
    )?;
    let conf = p.conf(&sha256(&pw.app.0), &sha256(&pw.admin.0));
    let conf_file = format!("{d}/conf/redis.conf");
    // A new password alone needs no restart: the running server takes it with ACL SETUSER below.
    let without_users = |text: &str| {
        text.lines()
            .filter(|l| !l.starts_with("user "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let previous = h.read_file(&conf_file).unwrap_or_default();
    let mut changed = without_users(&previous) != without_users(&conf);
    h.write_if_changed(&conf_file, 0o440, &conf)?;
    h.must("chown", &["root:999", &conf_file])?;
    changed |= h.write_if_changed(&format!("{d}/compose.yaml"), 0o640, &p.compose(image(c)))?;
    let public = format!("{d}/compose.public.yaml");
    match p.compose_public() {
        Some(text) => changed |= h.write_if_changed(&public, 0o640, &text)?,
        None if h.exists(&public) => {
            h.remove_file(&public)?;
            changed = true;
        }
        None => {}
    }
    let image_there = h.succeeds("docker", &["image", "inspect", image(c)]);
    if image_there && docker::exists(h, &cn) {
        let running = h
            .must(
                "docker",
                &["container", "inspect", "-f", "{{.Config.Image}}", &cn],
            )?
            .stdout;
        if running.trim() != image(c) {
            changed = true;
        }
    }
    let flag = format!("{d}/.restart-required");
    if changed {
        h.write_file(&flag, b"", 0o600)?;
    }
    if !image_there {
        docker::pull(h, log, image(c))
            .map_err(|_| io::Error::other(format!("the image {} could not be pulled", image(c))))?;
    }
    let mut pending = false;
    if !docker::exists(h, &cn) {
        compose(h, &p, &["up", "-d", "--quiet-pull", "redis"])?;
        h.remove_file(&flag)?;
    } else if h.exists(&flag) && recreate {
        compose(h, &p, &["up", "-d", "--force-recreate", "redis"])?;
        h.remove_file(&flag)?;
    } else {
        compose(h, &p, &["up", "-d", "--no-recreate", "redis"])?;
        if h.exists(&flag) {
            pending = true;
            log.warn(&format!("{cn}: a changed configuration is applied in the next maintenance window (or with Apply Now)"))?;
        }
    }
    docker::wait_healthy(h, log, &cn, 300)?;
    // Redis reads its certificate again when a TLS setting is set, so a renewal needs no restart.
    if cert_changed && admin(h, &p, &pw, "CONFIG SET tls-cert-file /tls/server-cert.pem").is_err() {
        log.warn(&format!(
            "{cn}: the new certificate is used after the next restart"
        ))?;
    }
    // The running server follows the password files at once, whatever the configuration file says.
    admin(
        h,
        &p,
        &pw,
        &format!("ACL SETUSER default resetpass #{}", sha256(&pw.app.0)),
    )
    .map_err(|e| io::Error::other(format!("{cn}: the password could not be set: {e}")))?;
    h.write_if_changed(
        &format!("{d}/connection.env"),
        0o600,
        &p.connection_env(&pw.app.0, c.get("PUBLIC_HOST")),
    )?;
    Ok(pending)
}

/// Creates a project's Redis as `wanted` declares it: its memory limit, and whether it is a cache.
pub fn create(h: &dyn Host, log: &dyn Sink, c: &Config, wanted: &RedisProject) -> io::Result<()> {
    let name = &wanted.name;
    if exists(h, name) {
        log.info(&format!("{name}: the Redis exists already"))?;
        apply(h, log, c, name, false)?;
        return Ok(());
    }
    let cn = container(name);
    if docker::exists(h, &cn) {
        return Err(io::Error::other(format!(
            "a container {cn} exists already and belongs to no project"
        )));
    }
    let d = dir(name);
    h.must(
        "install",
        &["-d", "-m", "0711", "-o", "root", "-g", "root", REDIS_HOME],
    )?;
    h.must(
        "install",
        &["-d", "-m", "0711", "-o", "root", "-g", "root", &d],
    )?;
    mysql::ensure_secret(h, log, &format!("{d}/password"), 24, 0o400, "root:root")?;
    mysql::ensure_secret(
        h,
        log,
        &format!("{d}/admin_password"),
        24,
        0o400,
        "root:root",
    )?;
    let mut fresh = wanted.clone();
    fresh.port = None;
    fresh.sources.clear();
    save(h, &fresh)?;
    apply(h, log, c, name, false)?;
    log.ok(&format!(
        "{name}: Redis {cn}, limit {} MB{}",
        fresh.memory_mb,
        if fresh.cache { ", cache" } else { "" }
    ))
}

/// Gives a Redis a new memory limit. A new limit needs a new container; the data stays. A durable Redis that would not
/// load its data again is refused, and a Redis that does not run with the new limit gets the previous one back.
pub fn resize(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    name: &str,
    memory_mb: u32,
) -> io::Result<()> {
    let (mut p, pw) = load(h, name)?;
    let previous = p.memory_mb;
    let probe = RedisProject::new(name, memory_mb, p.cache).map_err(io::Error::other)?;
    if !p.cache && docker::health(h, &p.container()) == "healthy" {
        let used = admin(h, &p, &pw, "INFO memory")
            .ok()
            .and_then(|i| used_mb(&i))
            .ok_or_else(|| {
                io::Error::other(format!(
                    "{name}: the used memory of the Redis could not be read; nothing was changed"
                ))
            })?;
        fits(used, memory_mb).map_err(|m| io::Error::other(format!("{name}: {m}")))?;
    }
    p.memory_mb = probe.memory_mb;
    save(h, &p)?;
    if let Err(e) = apply(h, log, c, name, true) {
        log.error(&format!(
            "{name}: the Redis does not run with {memory_mb} MB ({e}); the previous limit is set again"
        ))?;
        p.memory_mb = previous;
        save(h, &p)?;
        apply(h, log, c, name, true)?;
        return Err(io::Error::other(format!(
            "{name}: the Redis keeps its limit of {previous} MB"
        )));
    }
    log.ok(&format!("{name}: Redis has a limit of {memory_mb} MB"))
}

/// Gives a Redis a new password: signed-in connections stay; new ones need the new password.
pub fn rotate(h: &dyn Host, log: &dyn Sink, c: &Config, name: &str) -> io::Result<()> {
    load(h, name)?;
    let fresh = mysql::random_hex(h, 24)?;
    h.write_file(&format!("{}/password", dir(name)), fresh.as_bytes(), 0o400)?;
    apply(h, log, c, name, false)?;
    log.ok(&format!(
        "{name}: redis has a new password; update the application with the new connection settings"
    ))
}

/// The ports every Redis, engine and the port guard's own rules already use.
fn taken_ports(h: &dyn Host, c: &Config) -> Vec<u16> {
    let mut taken: Vec<u16> = ["MYSQL_PUBLIC_PORT", "POSTGRES_PUBLIC_PORT"]
        .iter()
        .filter_map(|k| c.get(k).parse().ok())
        .collect();
    for n in names(h) {
        if let Ok((p, _)) = load(h, &n)
            && let Some(port) = p.port
        {
            taken.push(port);
        }
    }
    taken
}

/// Makes a Redis reachable from these addresses, with TLS, on a published port.
pub fn allow(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    name: &str,
    port: Option<u16>,
    sources: &[String],
) -> io::Result<()> {
    let (mut p, _) = load(h, name)?;
    if c.get("PUBLIC_HOST").is_empty() {
        return Err(io::Error::other(
            "set PUBLIC_HOST first: clients outside this server verify it against the certificate",
        ));
    }
    if let (Some(current), Some(asked)) = (p.port, port)
        && current != asked
    {
        return Err(io::Error::other(format!(
            "{name}: Redis already uses port {current}; close it first"
        )));
    }
    let port = match p.port.or(port) {
        Some(port) => port,
        None => {
            let base: u16 = c.get("REDIS_PUBLIC_PORT_BASE").parse().unwrap_or(26379);
            let busy = |port: u16| {
                h.run("ss", &["-tlnH", &format!("sport = :{port}")], None)
                    .is_ok_and(|o| !o.stdout.trim().is_empty())
            };
            next_port(base, &taken_ports(h, c), &busy).map_err(io::Error::other)?
        }
    };
    // The port guard knows the sources before the port is published.
    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
    firewall::allow(h, log, c, &port.to_string(), &refs)?;
    p.port = Some(port);
    p.sources = sources.to_vec();
    save(h, &p)?;
    apply(h, log, c, name, true)?;
    log.ok(&format!(
        "{name}: Redis is reachable on {}:{port} from {}, with TLS",
        c.get("PUBLIC_HOST"),
        sources.join(" ")
    ))
}

/// Makes a Redis reachable on this server only.
pub fn deny(h: &dyn Host, log: &dyn Sink, c: &Config, name: &str) -> io::Result<()> {
    let (mut p, _) = load(h, name)?;
    if let Some(port) = p.port.take() {
        p.sources.clear();
        save(h, &p)?;
        apply(h, log, c, name, true)?;
        firewall::deny(h, log, c, &port.to_string())?;
    }
    log.ok(&format!("{name}: Redis is reachable on this server only"))
}

/// Runs `redis-cli` with these arguments as an application connects, in a container of its own.
fn client(
    h: &dyn Host,
    c: &Config,
    target: &str,
    password: &str,
    port: u16,
    args: &[&str],
) -> io::Result<String> {
    let env = docker::EnvFile::new(h, &[("REDISCLI_AUTH", password)])?;
    let ca = format!("{CA_HOST_PATH}:/ca.pem:ro");
    let port_text = port.to_string();
    let mut argv = vec![
        "run",
        "--rm",
        "-i",
        "--network",
        NETWORK,
        "-v",
        &ca,
        "--env-file",
        env.path(),
        image(c),
        "redis-cli",
        "-h",
        target,
        "-p",
        &port_text,
    ];
    if port == REDIS_TLS_PORT {
        argv.extend(["--tls", "--cacert", "/ca.pem", "--sni", target]);
    }
    argv.push("--no-auth-warning");
    argv.extend_from_slice(args);
    let out = h.run("docker", &argv, None)?;
    Ok(format!("{}{}", out.stdout, out.stderr).trim().to_owned())
}

/// The self-test of a Redis: proves what the application may and may not do.
pub fn test(h: &dyn Host, log: &dyn Sink, c: &Config, name: &str) -> io::Result<()> {
    let (p, pw) = load(h, name)?;
    let cn = p.container();
    if docker::health(h, &cn) != "healthy" {
        return Err(io::Error::other(format!("{cn} is not healthy")));
    }
    let id = mysql::random_hex(h, 4)?;
    let key = format!("selftest:{id}");
    let app = pw.app.0.as_str();
    let set = client(
        h,
        c,
        &cn,
        app,
        REDIS_TLS_PORT,
        &["SET", &key, "ok", "EX", "60"],
    )?;
    let get = client(h, c, &cn, app, REDIS_TLS_PORT, &["GET", &key])?;
    if set != "OK" || get != "ok" {
        return Err(io::Error::other(
            "the application cannot use its Redis over verified TLS",
        ));
    }
    log.ok("read and write over verified TLS")?;
    if client(h, c, &cn, app, REDIS_PORT, &["DEL", &key])? != "1" {
        return Err(io::Error::other(
            "the application cannot use its Redis on port 6379",
        ));
    }
    log.ok("read and write on the internal port")?;
    let denied = |what: &str, out: String, expected: &[&str]| -> io::Result<()> {
        if expected.iter().any(|e| out.contains(e)) {
            log.ok(&format!("denied: {what}"))
        } else {
            Err(io::Error::other(format!("{what} was not refused: {out}")))
        }
    };
    let wrong = format!("wrong-{id}");
    denied(
        "wrong password",
        client(h, c, &cn, &wrong, REDIS_TLS_PORT, &["PING"])?,
        &["WRONGPASS", "NOAUTH"],
    )?;
    denied(
        "CONFIG SET",
        client(
            h,
            c,
            &cn,
            app,
            REDIS_TLS_PORT,
            &["CONFIG", "SET", "maxmemory", "1gb"],
        )?,
        &["NOPERM"],
    )?;
    denied(
        "SHUTDOWN",
        client(h, c, &cn, app, REDIS_TLS_PORT, &["SHUTDOWN"])?,
        &["NOPERM"],
    )?;
    denied(
        "no password",
        client(h, c, &cn, "", REDIS_TLS_PORT, &["GET", &key])?,
        &["NOAUTH"],
    )?;
    // The Redis of other projects have their own passwords.
    for other in names(h).into_iter().filter(|o| o != name) {
        denied(
            &format!("Redis of project {other}"),
            client(h, c, &container(&other), app, REDIS_TLS_PORT, &["PING"])?,
            &["WRONGPASS"],
        )?;
    }
    let policy = admin(h, &p, &pw, "CONFIG GET maxmemory-policy")?;
    let max = admin(h, &p, &pw, "CONFIG GET maxmemory")?;
    let max_mb = max
        .lines()
        .last()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0)
        / 1_048_576;
    log.ok(&format!(
        "{name}: redis passed ({}, {max_mb} MB)",
        policy.lines().last().unwrap_or_default().trim()
    ))
}

/// Writes the present content of a Redis to disk, so its files are complete. Nothing to do for a cache.
pub fn save_now(h: &dyn Host, name: &str) -> io::Result<()> {
    let (p, pw) = load(h, name)?;
    if p.cache {
        return Ok(());
    }
    let before = admin(h, &p, &pw, "LASTSAVE")?;
    admin(h, &p, &pw, "BGSAVE")?;
    for _ in 0..300 {
        if admin(h, &p, &pw, "LASTSAVE")? != before {
            return Ok(());
        }
        h.sleep(std::time::Duration::from_secs(1));
    }
    Err(io::Error::other(format!(
        "{} did not finish its snapshot within 5 minutes",
        p.container()
    )))
}

/// Removes a Redis: the container and every file; the caller made a safety copy first.
pub fn drop(h: &dyn Host, log: &dyn Sink, c: &Config, name: &str) -> io::Result<()> {
    let (p, _) = load(h, name)?;
    if let Some(port) = p.port {
        firewall::deny(h, log, c, &port.to_string())?;
    }
    let d = dir(name);
    if h.exists(&format!("{d}/compose.yaml")) {
        let _ = compose(h, &p, &["down", "--volumes", "--remove-orphans"]);
    }
    let _ = h.run("docker", &["rm", "--force", &p.container()], None);
    if !d.starts_with(&format!("{REDIS_HOME}/")) || d.len() <= REDIS_HOME.len() + 1 {
        return Err(io::Error::other(format!("refusing to remove {d}")));
    }
    h.must("rm", &["-rf", "--", &d])?;
    Ok(())
}

/// One row per Redis.
pub fn rows(h: &dyn Host) -> io::Result<Vec<DatabaseRow>> {
    let mut out = Vec::new();
    for name in names(h) {
        let (p, pw) = load(h, &name)?;
        let state = docker::health(h, &p.container());
        let bytes = if state == "healthy" {
            admin(h, &p, &pw, "INFO memory")
                .ok()
                .and_then(|i| used_bytes(&i))
        } else {
            None
        };
        out.push(DatabaseRow {
            project: name.clone(),
            engine: Engine::Redis,
            name: p.container(),
            prefix: String::new(),
            user: "default".into(),
            databases: 1,
            bytes,
            state,
            memory_mb: Some(u64::from(p.memory_mb)),
            cache: p.cache,
            port: p.port,
            sources: p.sources.clone(),
        });
    }
    Ok(out)
}

/// Each Redis with its project, and a container of this agent without a registry entry.
pub fn all(h: &dyn Host) -> io::Result<Vec<AnyDatabase>> {
    let mut out = Vec::new();
    for row in rows(h)? {
        out.push(AnyDatabase {
            engine: Engine::Redis,
            database: row.name,
            project: row.project,
            kind: Kind::Project,
            bytes: row.bytes.unwrap_or(0),
        });
    }
    let listed = h
        .run(
            "docker",
            &[
                "ps",
                "--all",
                "--filter",
                "label=coolify-dbhost.engine=redis",
                "--format",
                "{{.Names}}",
            ],
            None,
        )
        .map(|o| o.stdout)
        .unwrap_or_default();
    for cn in listed.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let known = cn.strip_prefix("redis-").is_some_and(|n| exists(h, n));
        if !known {
            out.push(AnyDatabase {
                engine: Engine::Redis,
                database: cn.to_owned(),
                project: String::new(),
                kind: Kind::None,
                bytes: 0,
            });
        }
    }
    Ok(out)
}

/// The connection settings of a Redis. They hold the password.
pub fn show(h: &dyn Host, name: &str) -> io::Result<Value> {
    let (p, _) = load(h, name)?;
    let env = h.read_file(&format!("{}/connection.env", dir(name)))?;
    let values: Vec<Value> = connection_values(&env)
        .into_iter()
        .map(|(k, v)| json!({"key": k, "value": v}))
        .collect();
    Ok(json!({
        "project": p.name,
        "engine": Engine::Redis,
        "database": p.container(),
        "user": "default",
        "memory_mb": p.memory_mb,
        "cache": p.cache,
        "port": p.port,
        "sources": p.sources,
        "env": env,
        "values": values,
        "ca": h.read_file(CA_HOST_PATH).unwrap_or_default(),
    }))
}

/// The memory the Redis uses now, for the Memory Limit sheet; `None` while it cannot be read.
pub fn used(h: &dyn Host, name: &str) -> Option<u64> {
    let (p, pw) = load(h, name).ok()?;
    (docker::health(h, &p.container()) == "healthy")
        .then(|| {
            admin(h, &p, &pw, "INFO memory")
                .ok()
                .and_then(|i| used_mb(&i))
        })
        .flatten()
}

/// The Redis component: every Redis of the projects to its declared state, then their tests.
pub fn run(h: &dyn Host, log: &dyn Sink, c: &Config, apply_now: bool) -> io::Result<bool> {
    if !h.exists(&format!(
        "/etc/systemd/system/{}",
        crate::harden::FIREWALL_UNIT
    )) {
        log.error("the port guard is missing: run Server Hardening first")?;
        return Ok(false);
    }
    firewall::apply(h, log, c)?;
    docker::ensure_network(h, log)?;
    tls::ensure_ca(h, log)?;
    h.must(
        "install",
        &["-d", "-m", "0711", "-o", "root", "-g", "root", REDIS_HOME],
    )?;
    log.step("Image")?;
    if docker::pull(h, log, image(c)).is_err() {
        log.warn(&format!(
            "{} could not be pulled; the present image is used",
            image(c)
        ))?;
    }
    log.ok(image(c))?;
    log.step("Projects")?;
    let all = names(h);
    if all.is_empty() {
        log.info("none yet; add Redis to a project on the Databases page")?;
    } else {
        for name in &all {
            apply(h, log, c, name, apply_now)?;
        }
        // The tests come last: they check that projects cannot reach each other's Redis.
        for name in &all {
            if let Err(e) = test(h, log, c, name) {
                log.error(&e.to_string())?;
                log.error(&format!("the self-test of the Redis of {name} failed"))?;
                return Ok(false);
            }
        }
        log.ok(&format!("{} Redis applied and tested", all.len()))?;
    }
    log.step("Result")?;
    log.ok(
        "Redis per project: add it on the Databases page; the Connection sheet has its settings",
    )?;
    Ok(true)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::config::{HostEnv, HostFacts};

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    const HEALTH: &str = "docker container inspect -f";

    fn registered(h: &Fake, conf: &str) {
        let d = dir("shop");
        h.file(&format!("{d}/project.conf"), conf)
            .file(&format!("{d}/password"), &"a1".repeat(24))
            .file(&format!("{d}/admin_password"), &"b2".repeat(24))
            .answer(&format!("find {REDIS_HOME}"), 0, &format!("{d}\n"));
    }

    #[test]
    fn creating_a_redis_writes_the_registry_and_sets_the_password_through_stdin() {
        let h = Fake::default();
        h.answer(HEALTH, 0, "healthy\n")
            .answer("docker container inspect redis-shop", 1, "")
            .answer("mktemp -d", 0, "/tmp/tls.1\n")
            .answer("openssl rand -hex 24", 0, &format!("{}\n", "cd".repeat(24)))
            .answer("docker exec -i redis-shop redis-cli", 0, "OK\nOK\n");
        let wanted = RedisProject::new("shop", 256, false).unwrap();
        create(&h, &Lines::default(), &config(""), &wanted).unwrap();
        let d = dir("shop");
        assert_eq!(
            h.content(&format!("{d}/project.conf")).unwrap(),
            "MEMORY_MB=256\nCACHE=false\nPORT=\nSOURCES=\n"
        );
        let conf = h.content(&format!("{d}/conf/redis.conf")).unwrap();
        assert!(conf.contains(&format!("user default on #{} ", sha256(&"cd".repeat(24)))));
        assert!(!conf.contains(&"cd".repeat(24)));
        assert!(
            h.content(&format!("{d}/compose.yaml"))
                .unwrap()
                .contains("mem_limit: 256m")
        );
        let stdin = h.stdin.lock().unwrap().clone();
        assert!(stdin.iter().any(
            |(c, s)| c.starts_with("docker exec -i redis-shop redis-cli")
                && s.starts_with("AUTH dbhost ")
                && s.contains("ACL SETUSER default resetpass #")
        ));
        assert!(
            h.calls
                .lock()
                .unwrap()
                .iter()
                .all(|c| !c.contains(&"cd".repeat(24)))
        );
    }

    #[test]
    fn a_limit_below_the_data_is_refused_and_nothing_changes() {
        let h = Fake::default();
        registered(&h, "MEMORY_MB=192\nCACHE=false\nPORT=\nSOURCES=\n");
        h.answer(HEALTH, 0, "healthy\n").answer(
            "docker exec -i redis-shop redis-cli",
            0,
            "OK\n# Memory\r\nused_memory:42991616\r\n",
        );
        let err = resize(&h, &Lines::default(), &config(""), "shop", 48).unwrap_err();
        assert!(err.to_string().contains("needs a limit of at least 71 MB"));
        assert!(
            h.content(&format!("{}/project.conf", dir("shop")))
                .unwrap()
                .starts_with("MEMORY_MB=192")
        );
    }

    #[test]
    fn opening_takes_the_first_free_port_and_closing_gives_it_back() {
        let h = Fake::default();
        registered(&h, "MEMORY_MB=192\nCACHE=false\nPORT=\nSOURCES=\n");
        h.answer(HEALTH, 0, "healthy\n")
            .answer("docker exec -i redis-shop redis-cli", 0, "OK\nOK\n")
            .answer("mktemp -d", 0, "/tmp/tls.1\n")
            .answer("ss -tlnH sport = :26379", 0, "LISTEN 0 1 0.0.0.0:26379\n");
        let c = config("PUBLIC_HOST=db.example.com\n");
        allow(
            &h,
            &Lines::default(),
            &c,
            "shop",
            None,
            &["198.51.100.0/24".into()],
        )
        .unwrap();
        let d = dir("shop");
        assert_eq!(
            h.content(&format!("{d}/project.conf")).unwrap(),
            "MEMORY_MB=192\nCACHE=false\nPORT=26380\nSOURCES=198.51.100.0/24\n"
        );
        assert!(
            h.content(&format!("{d}/compose.public.yaml"))
                .unwrap()
                .contains("\"26380:6380\"")
        );
        assert!(
            h.content(&format!("{d}/connection.env"))
                .unwrap()
                .contains("@db.example.com:26380/0")
        );
        deny(&h, &Lines::default(), &c, "shop").unwrap();
        assert_eq!(
            h.content(&format!("{d}/project.conf")).unwrap(),
            "MEMORY_MB=192\nCACHE=false\nPORT=\nSOURCES=\n"
        );
        assert!(h.content(&format!("{d}/compose.public.yaml")).is_none());
        let no_host = allow(
            &h,
            &Lines::default(),
            &config(""),
            "shop",
            None,
            &["198.51.100.0/24".into()],
        );
        assert!(
            no_host
                .unwrap_err()
                .to_string()
                .contains("set PUBLIC_HOST first")
        );
    }

    #[test]
    fn rows_show_the_limit_and_the_use() {
        let h = Fake::default();
        registered(&h, "MEMORY_MB=128\nCACHE=true\nPORT=\nSOURCES=\n");
        h.answer(HEALTH, 0, "healthy\n").answer(
            "docker exec -i redis-shop redis-cli",
            0,
            "OK\nused_memory:1048576\n",
        );
        let rows = rows(&h).unwrap();
        assert_eq!(rows[0].memory_mb, Some(128));
        assert!(rows[0].cache);
        assert_eq!(rows[0].bytes, Some(1_048_576));
        assert_eq!(rows[0].name, "redis-shop");
    }
}
