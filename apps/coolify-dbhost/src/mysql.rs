//! Module 02, the managed MySQL 8.4: database-deployer's `scripts/02-managed-mysql.sh` and `lib/mysql.sh`.
//!
//! TLS, the system accounts, the account procedures of the `managed` schema, every registered project, the trusted
//! sources and the exposure check, in the deployer's order. The `/data/managed-mysql` layout, the container, the
//! `databases` network, the `managed` schema and the internal accounts keep the deployer's names
//! (`compat/dbhost/name-map.toml`), so a host's data and its clients look the same.

use std::io;

use coolify_dbhost::config::{Config, HostFacts};
use coolify_dbhost::paths::{CA_HOST_PATH, CLUSTER_ID_FILE, NETWORK, STATE_DIR};

use sha2::{Digest as _, Sha256};

use crate::host::Host;
use crate::log::Sink;
use crate::{docker, firewall, projects, tls};

pub const COMPONENT: &str = "mysql";

pub const HOME: &str = "/data/managed-mysql";
pub const CONTAINER: &str = "managed-mysql";
pub const IMAGE: &str = "mysql:8.4";
/// mysqlbinlog (recovery to a point in time) and mysqlcheck (maintenance) of the server's own release. The official
/// image has neither, and the packages of Ubuntu 24.04 are MySQL 8.0, which must not read the binary logs of 8.4.
pub const TOOLS_IMAGE: &str = "coolify-dbhost/mysql-tools:8.4";
/// The accounts the agent recreates by itself; never a project's.
pub const SYSTEM_ACCOUNTS: &[&str] = &[
    "root",
    "deployer_accounts",
    "deployer_backup",
    "deployer_restore",
    "deployer_monitor",
    "deployer_health",
    "mysql.sys",
    "mysql.session",
    "mysql.infoschema",
];

const COMPOSE: &str = include_str!("../assets/mysql/compose.yaml");
const COMPOSE_LOOPBACK: &str = include_str!("../assets/mysql/compose.loopback.yaml");
const COMPOSE_PUBLIC: &str = include_str!("../assets/mysql/compose.public.yaml");
const PROVISION: &str = include_str!("../assets/mysql/provision.sql.tmpl");
pub const PROCEDURES: &str = include_str!("../assets/mysql/procedures.sql");

fn secrets() -> String {
    format!("{HOME}/secrets")
}

fn tls_dir() -> String {
    format!("{HOME}/tls")
}

pub fn restart_flag() -> String {
    format!("{STATE_DIR}/mysql-restart-required")
}

/// What the module reads besides the server.
pub struct Ctx<'a> {
    pub host: &'a dyn Host,
    pub log: &'a dyn Sink,
    pub config: &'a Config,
    pub facts: &'a HostFacts,
    /// `--apply-now`: a changed configuration restarts MySQL at once instead of in the maintenance window.
    pub apply_now: bool,
}

impl std::fmt::Debug for Ctx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ctx")
            .field("apply_now", &self.apply_now)
            .finish()
    }
}

/// `docker exec … mysql` as root over the administrative interface: credentials only in root-owned option files. With
/// `sql`, the statements go to standard input.
pub fn root(h: &dyn Host, sql: &str) -> io::Result<String> {
    let out = h.must_with(
        "docker",
        &[
            "exec",
            "-i",
            CONTAINER,
            "mysql",
            "--defaults-extra-file=/run/mysql-clients/root.cnf",
            "--default-character-set=utf8mb4",
            "-N",
            "-B",
        ],
        Some(sql.as_bytes()),
    )?;
    Ok(out.stdout)
}

/// [`root`] with `--raw`: values exactly as stored, without the escaping of batch mode.
pub fn root_raw(h: &dyn Host, sql: &str) -> io::Result<String> {
    let out = h.must_with(
        "docker",
        &[
            "exec",
            "-i",
            CONTAINER,
            "mysql",
            "--defaults-extra-file=/run/mysql-clients/root.cnf",
            "--default-character-set=utf8mb4",
            "-N",
            "-B",
            "--raw",
        ],
        Some(sql.as_bytes()),
    )?;
    Ok(out.stdout)
}

fn socket(h: &dyn Host, sql: &str) -> io::Result<String> {
    let out = h.must_with(
        "docker",
        &[
            "exec",
            "-i",
            CONTAINER,
            "mysql",
            "--defaults-extra-file=/run/mysql-clients/socket.cnf",
            "--default-character-set=utf8mb4",
            "-N",
            "-B",
        ],
        Some(sql.as_bytes()),
    )?;
    Ok(out.stdout)
}

/// Matches a character beyond letters, digits, `_`, `$` and `-`: a name made of those alone reads as it is, since
/// batch mode escapes none of them and none is [`HEX_MARK`].
const PLAIN_NAME: &str = "[^A-Za-z0-9_$-]";
/// Starts the line of a name that [`user_databases`] reads as hexadecimal.
const HEX_MARK: char = '#';

/// `mysql_user_databases`: every database a project could own, by its exact name. Batch mode escapes a tab, a line
/// break and a backslash, and without it a line break would split a name over two lines; so a name with any character
/// beyond letters, digits, `_`, `$` and `-` comes back as hexadecimal after [`HEX_MARK`] and is decoded.
pub fn user_databases(h: &dyn Host) -> io::Result<Vec<String>> {
    let out = root(
        h,
        &format!(
            "SELECT IF(REGEXP_LIKE(CONVERT(schema_name USING utf8mb4), '{PLAIN_NAME}', 'c'), CONCAT('{HEX_MARK}', HEX(schema_name)), CONVERT(schema_name USING utf8mb4)) \
             FROM (SELECT schema_name FROM information_schema.schemata WHERE schema_name NOT IN ('information_schema','performance_schema','sys','mysql','managed')) AS s \
             ORDER BY schema_name"
        ),
    )?;
    database_names(&out)
}

/// The names of [`user_databases`]'s answer.
fn database_names(out: &str) -> io::Result<Vec<String>> {
    out.lines()
        .filter(|l| !l.is_empty())
        .map(|l| match l.strip_prefix(HEX_MARK) {
            Some(hex) => hex::decode(hex)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .ok_or_else(|| {
                    io::Error::other("MySQL listed a database name that cannot be read")
                }),
            None => Ok(l.to_owned()),
        })
        .collect()
}

/// Whether a full dump can carry the database. mysqldump splits a name with a line break over two lines of the dump,
/// so the dump's check would find no section for it and refuse every backup of the server; a name that starts with a
/// dash would reach mysqldump as an option. A tenant database has such a name only when its project chose one.
pub fn dumpable(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && !name.contains('\n')
}

/// A database name for a message: control characters escaped, at most 64 characters.
pub fn shown_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().take(64) {
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// [`user_databases`] that a full dump takes: one that [`dumpable`] refuses is left out with a warning, so the dump
/// of every other database still runs.
pub fn dump_databases(h: &dyn Host, log: &dyn Sink) -> io::Result<Vec<String>> {
    let (keep, skip): (Vec<String>, Vec<String>) =
        user_databases(h)?.into_iter().partition(|db| dumpable(db));
    for db in &skip {
        log.warn(&format!(
            "the database `{}` is left out of the dump: its name has a line break or starts with a dash; copy it to a database with a plain name to back it up",
            shown_name(db)
        ))?;
    }
    Ok(keep)
}

/// `mysql_compose`: the compose files the settings enable.
pub(crate) fn compose(h: &dyn Host, c: &Config, args: &[&str]) -> io::Result<()> {
    // The public file reads the port from the environment of compose; an env file beside it carries it.
    let env = format!("{HOME}/.env");
    h.write_if_changed(
        &env,
        0o600,
        &format!("MYSQL_PUBLIC_PORT={}", c.get("MYSQL_PUBLIC_PORT")),
    )?;
    let main = format!("{HOME}/compose.yaml");
    let loopback = format!("{HOME}/compose.loopback.yaml");
    let public = format!("{HOME}/compose.public.yaml");
    let mut argv: Vec<&str> = vec!["compose", "--env-file", &env, "-f", &main];
    if c.is_true("MYSQL_BIND_LOOPBACK") {
        argv.extend(["-f", &loopback]);
    }
    if !c.get("MYSQL_TRUSTED_SOURCES").is_empty() {
        argv.extend(["-f", &public]);
    }
    argv.extend_from_slice(args);
    h.must("docker", &argv)?;
    Ok(())
}

/// Runs the module. `false` when a check failed and the log says why.
pub fn run(c: &Ctx) -> io::Result<bool> {
    let h = c.host;
    if !c.config.mysql_enabled() {
        disable(c)?;
        return Ok(true);
    }
    if !h.exists(&format!(
        "/etc/systemd/system/{}",
        crate::harden::FIREWALL_UNIT
    )) {
        c.log
            .error("the port guard is missing: run Server Hardening first")?;
        return Ok(false);
    }
    // The rules for the trusted sources are active before the port is published.
    firewall::apply(h, c.log, c.config)?;
    docker::ensure_network(h, c.log)?;
    create_directories(c)?;
    create_secrets(c)?;
    let tls_changed = create_tls(c)?;
    let config_changed = write_config(c)?;
    start(c, config_changed)?;
    if tls_changed {
        socket(h, "ALTER INSTANCE RELOAD TLS")?;
    }
    c.log.ok(&format!(
        "{} is healthy",
        socket(h, "SELECT VERSION()")?.trim()
    ))?;
    provision_accounts(c)?;
    if !provision_projects(c)? {
        return Ok(false);
    }
    if !check_exposure(c)? {
        return Ok(false);
    }
    c.log.step("Result")?;
    c.log.ok(&format!(
        "managed-mysql:3306 is ready; projects: coolify-dbhost project list, CA: {CA_HOST_PATH}"
    ))?;
    Ok(true)
}

fn create_directories(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Directories")?;
    h.must(
        "install",
        &["-d", "-m", "0751", "-o", "root", "-g", "root", HOME],
    )?;
    let data = format!("{HOME}/data");
    let logs = format!("{HOME}/logs");
    let run = format!("{HOME}/run");
    h.must(
        "install",
        &[
            "-d", "-m", "0750", "-o", "999", "-g", "999", &data, &logs, &run,
        ],
    )?;
    h.must(
        "install",
        &[
            "-d",
            "-m",
            "0755",
            "-o",
            "root",
            "-g",
            "root",
            &format!("{HOME}/conf"),
        ],
    )?;
    h.must(
        "install",
        &["-d", "-m", "0750", "-o", "root", "-g", "root", &tls_dir()],
    )?;
    let s = secrets();
    let clients = format!("{s}/clients");
    h.must(
        "install",
        &[
            "-d",
            "-m",
            "0700",
            "-o",
            "root",
            "-g",
            "root",
            &s,
            &clients,
            &projects::mysql_dir(),
        ],
    )?;
    c.log.ok(HOME)?;
    Ok(())
}

/// `ensure_secret_file FILE BYTES MODE OWNER:GROUP`: generated once, never overwritten. `bytes` random bytes, as hex.
pub fn ensure_secret(
    h: &dyn Host,
    log: &dyn Sink,
    file: &str,
    bytes: u32,
    mode: u32,
    owner: &str,
) -> io::Result<()> {
    if !h.read_file(file).is_ok_and(|s| !s.is_empty()) {
        let value = random_hex(h, bytes)?;
        h.write_file(file, value.as_bytes(), mode)?;
        let name = file.rsplit('/').next().unwrap_or(file);
        log.info(&format!("generated {name}"))?;
    }
    h.set_mode(file, mode)?;
    h.must("chown", &[owner, file])?;
    Ok(())
}

/// `gen_hex`: `openssl rand -hex N`.
pub fn random_hex(h: &dyn Host, bytes: u32) -> io::Result<String> {
    let n = bytes.to_string();
    let v = h.must("openssl", &["rand", "-hex", &n])?.stdout;
    let v = v.trim().to_owned();
    if v.len() != 2 * bytes as usize || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("openssl rand gave no random value"));
    }
    Ok(v)
}

fn read_secret(h: &dyn Host, name: &str) -> io::Result<String> {
    let v = h.read_file(&format!("{}/{name}", secrets()))?;
    Ok(v.trim().to_owned())
}

/// An option file for a client: `[client]`, the account, its password, and how it connects.
pub fn client_cnf(user: &str, password: &str, extra: &str) -> String {
    format!("[client]\nuser={user}\npassword=\"{password}\"\n{extra}")
}

const ADMIN: &str =
    "host=127.0.0.1\nport=33062\nprotocol=TCP\nssl-mode=VERIFY_CA\nssl-ca=/etc/mysql/tls/ca.pem";

fn create_secrets(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Secrets")?;
    let s = secrets();
    let root_file = format!("{s}/mysql_root_password");
    if h.exists(&format!("{HOME}/data/mysql"))
        && !h.read_file(&root_file).is_ok_and(|v| !v.is_empty())
    {
        return Err(io::Error::other(format!(
            "{HOME}/data already contains a server, but {root_file} is missing; restore it from the backup first"
        )));
    }
    ensure_secret(h, c.log, &root_file, 32, 0o400, "999:999")?;
    for name in ["backup", "restore", "monitor", "health"] {
        ensure_secret(
            h,
            c.log,
            &format!("{s}/{name}_password"),
            24,
            0o400,
            "root:root",
        )?;
    }
    if !h
        .read_file(CLUSTER_ID_FILE)
        .is_ok_and(|v| !v.trim().is_empty())
    {
        let id = h.read_file("/proc/sys/kernel/random/uuid")?;
        h.write_file(
            CLUSTER_ID_FILE,
            format!("{}\n", id.trim()).as_bytes(),
            0o644,
        )?;
    }
    let root_pw = read_secret(h, "mysql_root_password")?;
    let clients = format!("{s}/clients");
    let files = [
        (
            "socket",
            client_cnf("root", &root_pw, "socket=/var/run/mysqld/mysqld.sock"),
        ),
        ("root", client_cnf("root", &root_pw, ADMIN)),
        (
            "backup",
            client_cnf(
                "deployer_backup",
                &read_secret(h, "backup_password")?,
                ADMIN,
            ),
        ),
        (
            "restore",
            client_cnf(
                "deployer_restore",
                &read_secret(h, "restore_password")?,
                ADMIN,
            ),
        ),
        (
            "monitor",
            client_cnf(
                "deployer_monitor",
                &read_secret(h, "monitor_password")?,
                ADMIN,
            ),
        ),
        (
            "health",
            client_cnf(
                "deployer_health",
                &read_secret(h, "health_password")?,
                ADMIN,
            ),
        ),
    ];
    for (name, content) in files {
        h.write_if_changed(&format!("{clients}/{name}.cnf"), 0o400, &content)?;
    }
    // For the tools container (mysqlcheck), which reaches the server through the shared socket directory.
    h.write_if_changed(
        &format!("{s}/host-root.cnf"),
        0o400,
        &client_cnf("root", &root_pw, "socket=/var/run/mysqld/mysqld.sock"),
    )?;
    c.log.ok("complete; existing values were kept")?;
    Ok(())
}

fn create_tls(c: &Ctx) -> io::Result<bool> {
    c.log.step("TLS")?;
    tls::ensure_ca(c.host, c.log)?;
    // The server reads its key as user 999.
    let changed = tls::ensure_server_cert(
        c.host,
        c.log,
        &format!("{}/server", tls_dir()),
        CONTAINER,
        "999:999",
        c.config.get("PUBLIC_HOST"),
    )?;
    c.log
        .ok(&format!("clients verify the server with {CA_HOST_PATH}"))?;
    Ok(changed)
}

/// The image with mysqlbinlog and mysqlcheck, built from the 8.4 LTS repository of Oracle.
pub fn tools_dockerfile() -> String {
    [
        "FROM oraclelinux:9-slim",
        "RUN rpm -i https://repo.mysql.com/mysql84-community-release-el9.rpm \\",
        " && microdnf install -y --nodocs --disablerepo=\"*\" --enablerepo=mysql-8.4-lts-community --enablerepo=ol9_baseos_latest --enablerepo=ol9_appstream mysql-community-client \\",
        " && microdnf clean all && mysqlbinlog --version && mysqlcheck --version",
        "LABEL coolify-dbhost.managed=true",
    ]
    .join("\n")
}

/// `ensure_mysql_tools [--rebuild]`.
/// A tool of the MySQL tools image against the running server, through its socket: no network, the root
/// credentials as a read-only file.
pub fn tools_argv(tool: &[&str]) -> Vec<String> {
    let mut argv: Vec<String> = [
        "run",
        "--rm",
        "-i",
        "--network",
        "none",
        "--log-driver",
        "none",
        "--env",
        "TZ=UTC",
        "--security-opt",
        "no-new-privileges",
        "-v",
        &format!("{HOME}/run:/var/run/mysqld"),
        "-v",
        &format!("{HOME}/secrets/host-root.cnf:/etc/mysql-root.cnf:ro"),
        TOOLS_IMAGE,
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    argv.extend(tool.iter().map(|s| (*s).to_owned()));
    argv
}

pub fn ensure_tools(h: &dyn Host, log: &dyn Sink, rebuild: bool) -> io::Result<()> {
    if !rebuild && h.succeeds("docker", &["image", "inspect", TOOLS_IMAGE]) {
        return Ok(());
    }
    h.must_with(
        "docker",
        &["build", "--quiet", "--pull", "--tag", TOOLS_IMAGE, "-"],
        Some(tools_dockerfile().as_bytes()),
    )
    .map_err(|e| {
        io::Error::other(format!(
            "the image with mysqlbinlog and mysqlcheck could not be built: {e}"
        ))
    })?;
    let v = h
        .must(
            "docker",
            &[
                "run",
                "--rm",
                "--network",
                "none",
                TOOLS_IMAGE,
                "mysqlbinlog",
                "--version",
            ],
        )?
        .stdout;
    let version = v.split_whitespace().nth(2).unwrap_or("").to_owned();
    log.ok(&format!("mysqlbinlog {version}"))?;
    Ok(())
}

/// Writes my.cnf, checked by mysqld first, the tools image and the compose files. Returns whether something changed
/// that needs a restart.
fn write_config(c: &Ctx) -> io::Result<bool> {
    let h = c.host;
    c.log.step("Configuration")?;
    let content = coolify_dbhost::mycnf::render(c.config, c.facts)
        .map_err(|e| io::Error::other(e.to_string()))?;
    let conf = format!("{HOME}/conf/my.cnf");
    let candidate = format!("{HOME}/conf/my.cnf.new");
    h.write_if_changed(&candidate, 0o644, &content)?;
    if !h.succeeds("docker", &["image", "inspect", IMAGE]) {
        docker::pull(h, c.log, IMAGE)
            .map_err(|_| io::Error::other(format!("the image {IMAGE} could not be pulled")))?;
    }
    let check = h.run(
        "docker",
        &[
            "run",
            "--rm",
            "--network",
            "none",
            "--ulimit",
            "nofile=1048576:1048576",
            "--user",
            "999:999",
            "--entrypoint",
            "mysqld",
            "-v",
            &format!("{candidate}:/etc/mysql/conf.d/zz-managed.cnf:ro"),
            "-v",
            &format!("{}/server:/etc/mysql/tls:ro", tls_dir()),
            IMAGE,
            "--validate-config",
            "--log-error-verbosity=2",
        ],
        None,
    )?;
    if !check.ok() {
        return Err(io::Error::other(format!(
            "mysqld rejected the generated configuration: {}",
            check.reason()
        )));
    }
    h.remove_file(&candidate)?;
    let mut changed = h.write_if_changed(&conf, 0o644, &content)?;
    ensure_tools(h, c.log, false)?;
    changed |= h.write_if_changed(&format!("{HOME}/compose.yaml"), 0o640, COMPOSE)?;
    h.write_if_changed(
        &format!("{HOME}/compose.loopback.yaml"),
        0o640,
        COMPOSE_LOOPBACK,
    )?;
    h.write_if_changed(
        &format!("{HOME}/compose.public.yaml"),
        0o640,
        COMPOSE_PUBLIC,
    )?;
    compose(h, c.config, &["config", "--quiet"])?;
    c.log.ok(&summary(&content))?;
    Ok(changed)
}

/// The figures the deployer prints after writing my.cnf.
pub fn summary(mycnf: &str) -> String {
    const SHOWN: &[&str] = &[
        "innodb_buffer_pool_size",
        "innodb_buffer_pool_instances",
        "max_connections",
        "table_open_cache",
        "open_files_limit",
    ];
    mycnf
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            let k = k.trim();
            SHOWN.contains(&k).then(|| format!("{k}={}", v.trim()))
        })
        .collect::<Vec<_>>()
        .join("  ")
}

/// Host bindings of port 3306: what the settings ask for.
pub fn wanted_bindings(c: &Config) -> Vec<String> {
    let mut out = Vec::new();
    if c.is_true("MYSQL_BIND_LOOPBACK") {
        out.push("127.0.0.1:3306".to_owned());
    }
    if !c.get("MYSQL_TRUSTED_SOURCES").is_empty() {
        out.push(format!("*:{}", c.get("MYSQL_PUBLIC_PORT")));
    }
    out.sort();
    out.dedup();
    out
}

/// What the container has, as `docker port` lists it.
pub fn active_bindings(h: &dyn Host) -> Vec<String> {
    let out = h
        .run("docker", &["port", CONTAINER, "3306/tcp"], None)
        .ok()
        .filter(|o| o.ok())
        .map(|o| o.stdout)
        .unwrap_or_default();
    parse_bindings(&out)
}

pub fn parse_bindings(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            if let Some(port) = l.strip_prefix("0.0.0.0:") {
                format!("*:{port}")
            } else if let Some(port) = l.strip_prefix("[::]:") {
                format!("*:{port}")
            } else {
                l.to_owned()
            }
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn start(c: &Ctx, mut changed: bool) -> io::Result<()> {
    let h = c.host;
    c.log.step("MySQL")?;
    let flag = restart_flag();
    if !docker::exists(h, CONTAINER) {
        compose(h, c.config, &["up", "-d", "mysql"])?;
        h.remove_file(&flag)?;
    } else {
        if wanted_bindings(c.config) != active_bindings(h) {
            changed = true;
        }
        if changed {
            h.create_dir(STATE_DIR, 0o700)?;
            h.write_file(&flag, b"", 0o600)?;
        }
        if h.exists(&flag) && c.apply_now {
            c.log.info("applying the changed configuration now")?;
            compose(
                h,
                c.config,
                &["up", "-d", "--force-recreate", "--no-deps", "mysql"],
            )?;
            h.remove_file(&flag)?;
        } else {
            compose(h, c.config, &["up", "-d", "--no-recreate", "mysql"])?;
            if h.exists(&flag) {
                c.log.warn("configuration changes are pending until the next maintenance window; use Apply Now to restart MySQL immediately")?;
            }
        }
    }
    // The first start initialises the data directory.
    docker::wait_healthy(h, c.log, CONTAINER, 600)
}

/// `render_template`: `@@NAME@@` from `values`; an unknown name is an error.
pub fn render(template: &str, values: &[(&str, String)]) -> io::Result<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("@@") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("@@") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let name = &after[..end];
        let valid = !name.is_empty()
            && name.starts_with(|c: char| c.is_ascii_uppercase())
            && name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if !valid {
            out.push_str("@@");
            rest = after;
            continue;
        }
        let value = values
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.as_str())
            .ok_or_else(|| io::Error::other(format!("template variable {name} is not set")))?;
        out.push_str(value);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The values of `provision.sql.tmpl`.
pub fn provision_sql(
    c: &Config,
    passwords: &Passwords,
    cluster_id: &str,
    cluster_name: &str,
    storage_mib: u64,
) -> io::Result<String> {
    let sources = c.get("MYSQL_TRUSTED_SOURCES");
    let port = if sources.is_empty() {
        "3306".to_owned()
    } else {
        c.get("MYSQL_PUBLIC_PORT").to_owned()
    };
    let public = c.get("PUBLIC_HOST");
    let inserts: String = sources
        .split_whitespace()
        .map(|s| {
            format!("INSERT INTO managed.firewall_rules (type, value) VALUES ('ip_addr', '{s}');\n")
        })
        .collect();
    render(
        PROVISION,
        &[
            ("ROOT_PASSWORD", passwords.root.clone()),
            ("BACKUP_PASSWORD", passwords.backup.clone()),
            ("RESTORE_PASSWORD", passwords.restore.clone()),
            ("MONITOR_PASSWORD", passwords.monitor.clone()),
            ("HEALTH_PASSWORD", passwords.health.clone()),
            ("CLUSTER_ID", cluster_id.to_owned()),
            ("CLUSTER_NAME", cluster_name.to_owned()),
            (
                "CLUSTER_HOST",
                if public.is_empty() {
                    CONTAINER.to_owned()
                } else {
                    public.to_owned()
                },
            ),
            ("CLUSTER_PORT", port),
            ("CLUSTER_STORAGE_MIB", storage_mib.to_string()),
            ("FIREWALL_RULE_INSERTS", inserts.trim_end().to_owned()),
        ],
    )
}

/// The system accounts' passwords. Their `Debug` shows none of them.
pub struct Passwords {
    pub root: String,
    pub backup: String,
    pub restore: String,
    pub monitor: String,
    pub health: String,
}

impl std::fmt::Debug for Passwords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Passwords(..)")
    }
}

impl Passwords {
    fn read(h: &dyn Host) -> io::Result<Self> {
        Ok(Self {
            root: read_secret(h, "mysql_root_password")?,
            backup: read_secret(h, "backup_password")?,
            restore: read_secret(h, "restore_password")?,
            monitor: read_secret(h, "monitor_password")?,
            health: read_secret(h, "health_password")?,
        })
    }

    /// The hash that says whether a secret changed, over the files in the deployer's order (`cat *_password`).
    fn fingerprint(&self) -> String {
        let all = format!(
            "{}{}{}{}{}",
            self.backup, self.health, self.monitor, self.root, self.restore
        );
        hex::encode(Sha256::digest(all.as_bytes()))
    }

    /// Sets every password again.
    fn alter_sql(&self) -> String {
        [
            ("deployer_backup", &self.backup),
            ("deployer_restore", &self.restore),
            ("deployer_monitor", &self.monitor),
            ("deployer_health", &self.health),
            ("root", &self.root),
        ]
        .iter()
        .map(|(user, pw)| format!("\nALTER USER '{user}'@'127.0.0.1' IDENTIFIED BY '{pw}';"))
        .collect()
    }
}

fn storage_mib(h: &dyn Host) -> u64 {
    h.run(
        "df",
        &["-BM", "--output=size", &format!("{HOME}/data")],
        None,
    )
    .ok()
    .and_then(|o| {
        o.stdout
            .lines()
            .last()
            .map(|l| l.chars().filter(char::is_ascii_digit).collect::<String>())
    })
    .and_then(|d| d.parse().ok())
    .unwrap_or(0)
}

/// The version stamp of the procedures: SHA-1 of the file, as `sha1sum` prints it.
pub fn procedures_version(h: &dyn Host) -> io::Result<String> {
    let out = h.must_with("sha1sum", &[], Some(PROCEDURES.as_bytes()))?;
    Ok(out
        .stdout
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned())
}

fn provision_accounts(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Accounts")?;
    let pw = Passwords::read(h)?;
    let cluster_id = h.read_file(CLUSTER_ID_FILE)?.trim().to_owned();
    let name = h
        .run("hostname", &["-s"], None)
        .map(|o| o.stdout.trim().to_owned())
        .unwrap_or_default();
    let mut sql = provision_sql(c.config, &pw, &cluster_id, &name, storage_mib(h))?;
    // Passwords are set again only when a secret changed: a new hash would empty the authentication caches.
    let state = format!("{STATE_DIR}/mysql-accounts.sha256");
    let fingerprint = pw.fingerprint();
    let applied = h
        .read_file(&state)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    if applied != fingerprint {
        sql.push_str(&pw.alter_sql());
    }
    // The socket: the account for the administrative interface is created by this very script.
    socket(h, &sql)?;
    h.create_dir(STATE_DIR, 0o700)?;
    h.write_file(&state, format!("{fingerprint}\n").as_bytes(), 0o600)?;
    // Recreating a procedure makes it unavailable for a moment, so it happens only when the file or the server changed.
    let version = procedures_version(h)?;
    let current = root(
        h,
        "SELECT COALESCE(MAX(routine_comment), '') FROM information_schema.routines WHERE routine_schema = 'managed' AND routine_name = 'drop_account'",
    )?;
    if current.trim() != version {
        root(h, PROCEDURES)?;
        root(
            h,
            &format!("ALTER PROCEDURE managed.drop_account COMMENT '{version}'"),
        )?;
    }
    c.log
        .ok("system accounts and account procedures; root is local only")?;
    Ok(())
}

fn provision_projects(c: &Ctx) -> io::Result<bool> {
    let h = c.host;
    c.log.step("Projects")?;
    projects::apply_mysql(h, c.config)?;
    let names = projects::mysql_names(h);
    if names.is_empty() {
        c.log.info("none yet; create one on the Databases page")?;
        return Ok(true);
    }
    // Tests come last: they check that projects cannot reach each other, so all of them must exist.
    for name in &names {
        if let Err(e) = projects::test_mysql(h, c.log, c.config, name) {
            c.log.error(&e.to_string())?;
            c.log
                .error(&format!("the self-test of project {name} failed"))?;
            return Ok(false);
        }
    }
    c.log
        .ok(&format!("{} project(s) applied and tested", names.len()))?;
    Ok(true)
}

fn check_exposure(c: &Ctx) -> io::Result<bool> {
    let h = c.host;
    c.log.step("Exposure")?;
    let pw = read_secret(h, "mysql_root_password")?;
    let env = docker::EnvFile::new(h, &[("MYSQL_PWD", &pw)])?;
    let out = h.run(
        "docker",
        &[
            "run",
            "--rm",
            "--network",
            NETWORK,
            "--env-file",
            env.path(),
            IMAGE,
            "mysql",
            &format!("--host={CONTAINER}"),
            "--user=root",
            "--ssl-mode=REQUIRED",
            "-e",
            "SELECT 1",
        ],
        None,
    )?;
    drop(env);
    if out.ok() {
        c.log.error("root can sign in over the network")?;
        return Ok(false);
    }
    // 1130: before the first project exists, no account at all may connect from that host.
    let text = format!("{}{}", out.stdout, out.stderr);
    if !(text.contains("ERROR 1045") || text.contains("ERROR 1130")) {
        c.log
            .error(&format!("the root check is inconclusive: {}", text.trim()))?;
        return Ok(false);
    }
    c.log.ok("root cannot sign in over the network")?;
    let sources = c.config.get("MYSQL_TRUSTED_SOURCES");
    let port = c.config.get("MYSQL_PUBLIC_PORT");
    let listeners = h.must("ss", &["-tlnH"])?.stdout;
    let unexpected = unexpected_listeners(&listeners, port, !sources.is_empty());
    if !unexpected.is_empty() {
        c.log.error(&format!(
            "MySQL listens on an unexpected host address: {}",
            unexpected.join(" ")
        ))?;
        return Ok(false);
    }
    if wanted_bindings(c.config) != active_bindings(h) {
        c.log
            .warn("the published ports change with the pending restart of MySQL")?;
    } else if !sources.is_empty() {
        c.log.ok(&format!(
            "{}:{port} for {sources}; every other address is dropped",
            c.config.get("PUBLIC_HOST")
        ))?;
    } else {
        c.log.ok(&format!(
            "reachable on the docker network {NETWORK} only (MYSQL_TRUSTED_SOURCES is empty)"
        ))?;
    }
    Ok(true)
}

/// The listeners of `ss -tlnH` on MySQL's ports that are neither on 127.0.0.1 nor the public port when it is open.
pub fn unexpected_listeners(ss: &str, public_port: &str, public: bool) -> Vec<String> {
    let ports = ["3306", "33060", "33062", public_port];
    ss.lines()
        .filter_map(|l| l.split_whitespace().nth(3))
        .filter(|addr| {
            addr.rsplit_once(':')
                .is_some_and(|(_, p)| ports.contains(&p))
        })
        .filter(|addr| {
            !(addr.starts_with("127.0.0.1:")
                || (public && addr.ends_with(&format!(":{public_port}"))))
        })
        .map(str::to_owned)
        .collect()
}

/// Stops the server. The data directory stays.
fn disable(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Managed MySQL")?;
    if docker::exists(h, CONTAINER) {
        h.must("docker", &["stop", "--timeout", "300", CONTAINER])?;
        h.must("docker", &["rm", CONTAINER])?;
        c.log
            .ok(&format!("stopped; its data stays in {HOME}/data"))?;
    } else {
        c.log.info("MANAGED_MYSQL_ENABLED=false: not installed")?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use coolify_dbhost::config::HostEnv;

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    #[test]
    fn templates_need_every_value() {
        assert_eq!(
            render(
                "a @@X@@ b @@Y_2@@",
                &[("X", "1".into()), ("Y_2", "2".into())]
            )
            .unwrap(),
            "a 1 b 2"
        );
        assert!(render("@@MISSING@@", &[]).is_err());
        // Not a template name: left as it is.
        assert_eq!(render("a@@b", &[]).unwrap(), "a@@b");
    }

    #[test]
    fn the_provisioning_names_the_cluster_and_its_trusted_sources() {
        let c = config(
            "MYSQL_TRUSTED_SOURCES=203.0.113.7 198.51.100.0/24\nPUBLIC_HOST=db.example.com\n",
        );
        let pw = Passwords {
            root: "r".repeat(64),
            backup: "b".repeat(48),
            restore: "s".repeat(48),
            monitor: "m".repeat(48),
            health: "h".repeat(48),
        };
        let sql = provision_sql(&c, &pw, "id-1", "db-01", 150000).unwrap();
        assert!(sql.contains("VALUES ('id-1', 'db-01', 'db.example.com', 25060, 150000);"));
        assert!(sql.contains(
            "INSERT INTO managed.firewall_rules (type, value) VALUES ('ip_addr', '203.0.113.7');\nINSERT INTO managed.firewall_rules (type, value) VALUES ('ip_addr', '198.51.100.0/24');\n"
        ));
        assert!(!sql.contains("@@"));
        let local = provision_sql(&config(""), &pw, "id-1", "db-01", 1).unwrap();
        assert!(local.contains("VALUES ('id-1', 'db-01', 'managed-mysql', 3306, 1);"));
        assert!(
            pw.alter_sql()
                .contains("ALTER USER 'deployer_backup'@'127.0.0.1' IDENTIFIED BY 'bbbb")
        );
    }

    #[test]
    fn bindings_and_listeners_follow_the_settings() {
        assert_eq!(wanted_bindings(&config("")), Vec::<String>::new());
        assert_eq!(
            wanted_bindings(&config(
                "MYSQL_BIND_LOOPBACK=true\nMYSQL_TRUSTED_SOURCES=203.0.113.7\n"
            )),
            ["*:25060", "127.0.0.1:3306"]
        );
        assert_eq!(
            parse_bindings("0.0.0.0:25060\n[::]:25060\n127.0.0.1:3306\n"),
            ["*:25060", "127.0.0.1:3306"]
        );
        let ss = "LISTEN 0 151 127.0.0.1:3306 0.0.0.0:*\nLISTEN 0 4096 0.0.0.0:25060 0.0.0.0:*\nLISTEN 0 4096 0.0.0.0:33060 0.0.0.0:*\nLISTEN 0 128 0.0.0.0:22 0.0.0.0:*\n";
        assert_eq!(unexpected_listeners(ss, "25060", true), ["0.0.0.0:33060"]);
        assert_eq!(
            unexpected_listeners(ss, "25060", false),
            ["0.0.0.0:25060", "0.0.0.0:33060"]
        );
    }

    #[test]
    fn option_files_quote_the_password() {
        assert_eq!(
            client_cnf("deployer_backup", "abc", ADMIN),
            "[client]\nuser=deployer_backup\npassword=\"abc\"\nhost=127.0.0.1\nport=33062\nprotocol=TCP\nssl-mode=VERIFY_CA\nssl-ca=/etc/mysql/tls/ca.pem"
        );
    }

    #[test]
    fn database_names_come_back_exactly_and_a_dump_leaves_out_what_it_cannot_carry() {
        use crate::log::tests::Lines;
        use crate::testing::Fake;
        use coolify_dbhost::jobs::Level;

        // A tenant may create any name under its prefix. Batch mode would print `shop_t_a\tb` as `shop_t_a\\tb`,
        // which mysqldump does not find; the query hands such names over as hexadecimal instead.
        let odd = [
            "shop_t_a\tb",
            "shop_t_a\\b",
            "shop_t_x\ny",
            "shop_t_é",
            "-shop",
        ];
        let mut answer = String::from("crm\nshop\n");
        for name in odd {
            answer.push_str(&format!("{HEX_MARK}{}\n", hex::encode(name)));
        }
        let h = Fake::default();
        h.answer_stdin(
            "SELECT schema_name FROM information_schema.schemata",
            0,
            &answer,
            "",
        );
        let all = user_databases(&h).unwrap();
        assert_eq!(
            all,
            [
                "crm",
                "shop",
                "shop_t_a\tb",
                "shop_t_a\\b",
                "shop_t_x\ny",
                "shop_t_é",
                "-shop"
            ]
        );
        let sql = h
            .stdin_of("docker exec -i managed-mysql mysql --defaults-extra-file=/run/mysql-clients/root.cnf")
            .unwrap();
        assert!(sql.contains(
            "REGEXP_LIKE(CONVERT(schema_name USING utf8mb4), '[^A-Za-z0-9_$-]', 'c'), CONCAT('#', HEX(schema_name))"
        ));
        assert!(sql.contains(
            "NOT IN ('information_schema','performance_schema','sys','mysql','managed')"
        ));

        // The dump takes every other database, and says which one it leaves out and why.
        let log = Lines::default();
        let dumped = dump_databases(&h, &log).unwrap();
        assert_eq!(
            dumped,
            ["crm", "shop", "shop_t_a\tb", "shop_t_a\\b", "shop_t_é"]
        );
        assert!(log.has(
            Level::Warn,
            "the database `shop_t_x\\ny` is left out of the dump"
        ));
        assert!(log.has(Level::Warn, "the database `-shop` is left out of the dump"));
        assert_eq!(log.0.borrow().len(), 2);

        // An answer that is not hexadecimal after the mark is an error, not a name.
        assert!(database_names("#zz\n").is_err());
        assert!(database_names(&format!("#{}\n", hex::encode([0xff_u8, 0xfe]))).is_err());
        assert_eq!(database_names("").unwrap(), Vec::<String>::new());
        assert!(dumpable("shop_t_a b") && !dumpable("") && !dumpable("a\nb") && !dumpable("-a"));
        assert_eq!(shown_name(&"x".repeat(100)).len(), 64);
    }

    #[test]
    fn the_summary_names_the_sizing() {
        let s = summary(
            "[mysqld]\ninnodb_buffer_pool_size = 3G\nmax_connections = 300\nskip_name_resolve = ON\n",
        );
        assert_eq!(s, "innodb_buffer_pool_size=3G  max_connections=300");
    }
}
