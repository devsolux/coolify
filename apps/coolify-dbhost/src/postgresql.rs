//! Module 03, the managed PostgreSQL: database-deployer's `scripts/03-managed-postgresql.sh` and `lib/postgresql.sh`.
//!
//! The image (the official one with pgBackRest and pgvector, built on the host), TLS, `postgresql.conf` checked by
//! `postgres` before it is written, `pg_hba.conf`, the server-wide rights, every registered project and the exposure
//! check, in the deployer's order. A different `POSTGRES_VERSION` never initialises an empty server beside existing
//! data: a major upgrade is a migration. The `/data/managed-postgresql` layout, the container and the `databases`
//! network keep the deployer's names (`compat/dbhost/name-map.toml`).
//!
//! The WAL archive follows the backup targets (`pgbackrest`): with none, `archive_command` is `/bin/true` and the WAL is
//! not kept.

use std::io;

use coolify_dbhost::config::{Config, HostFacts};
use coolify_dbhost::paths::{CA_HOST_PATH, NETWORK, STATE_DIR};
use coolify_dbhost::pgconf;
use coolify_dbhost::postgres::{PG_CONTAINER, PG_PORT};

use sha2::{Digest as _, Sha256};

use crate::host::Host;
use crate::log::Sink;
use crate::{docker, firewall, mysql, pg_projects, pgbackrest, tls};

pub const COMPONENT: &str = "postgresql";

pub const HOME: &str = "/data/managed-postgresql";
pub const CONTAINER: &str = PG_CONTAINER;
/// The compose service.
const SERVICE: &str = "postgresql";
/// The superuser's search path in every session the agent opens. A project owns its databases and may set their
/// `search_path`, which a superuser session there would otherwise take over: a function or view of the project named
/// like a catalog object (`quote_ident`, `pg_roles`) would run with the superuser's rights. A setting given at connection
/// outranks the database's and the role's.
pub const SEARCH_PATH: &str = "PGOPTIONS=-c search_path=pg_catalog,pg_temp";

const DOCKERFILE: &str = include_str!("../assets/postgresql/Dockerfile");
const COMPOSE: &str = include_str!("../assets/postgresql/compose.yaml");
const COMPOSE_LOOPBACK: &str = include_str!("../assets/postgresql/compose.loopback.yaml");
const COMPOSE_PUBLIC: &str = include_str!("../assets/postgresql/compose.public.yaml");
const PG_HBA: &str = include_str!("../assets/postgresql/pg_hba.conf");
const PROVISION: &str = include_str!("../assets/postgresql/provision.sql");

/// `pg_image`: built on the host, never pushed.
pub fn image(c: &Config) -> String {
    format!("coolify-dbhost/postgresql:{}", c.get("POSTGRES_VERSION"))
}

/// `PG_RESTART_FLAG`: a change that needs a restart waits for the maintenance window or "Apply Now".
pub fn restart_flag() -> String {
    format!("{STATE_DIR}/postgresql-restart-required")
}

fn compose_state() -> String {
    format!("{STATE_DIR}/postgresql-compose.sha256")
}

/// `pg_repo_dir`: repo1, on this server.
pub fn repo_dir(c: &Config) -> String {
    format!("{}/pgbackrest", c.get("BACKUP_DIR"))
}

/// A recovery onto a new server: PostgreSQL starts from the physical backups and the WAL archive of `repo`, up to
/// `target` (UTC, or `latest`), instead of as an empty server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FromBackup {
    pub target: String,
    pub repo: coolify_dbhost::backup::Repository,
}

/// What the module reads besides the server.
pub struct Ctx<'a> {
    pub host: &'a dyn Host,
    pub log: &'a dyn Sink,
    pub config: &'a Config,
    pub facts: &'a HostFacts,
    /// `--apply-now`: a change that needs a restart is applied at once instead of in the maintenance window.
    pub apply_now: bool,
    /// Set by a recovery; a server that has data already ignores it.
    pub from_backup: Option<&'a FromBackup>,
}

impl std::fmt::Debug for Ctx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ctx")
            .field("apply_now", &self.apply_now)
            .field("from_backup", &self.from_backup)
            .finish()
    }
}

/// `pg_psql -d DATABASE < sql`: the superuser through the local socket, statements on standard input, with the
/// [`SEARCH_PATH`] pinned.
pub fn psql(h: &dyn Host, database: &str, sql: &str) -> io::Result<String> {
    Ok(h.must_with(
        "docker",
        &[
            "exec",
            "-i",
            "-e",
            SEARCH_PATH,
            "-u",
            "postgres",
            CONTAINER,
            "psql",
            "-X",
            "-q",
            "-v",
            "ON_ERROR_STOP=1",
            "-d",
            database,
        ],
        Some(sql.as_bytes()),
    )?
    .stdout)
}

/// `pg_query DATABASE SQL`: unaligned rows, columns separated by a tab, with the [`SEARCH_PATH`] pinned. The SQL holds
/// names and no secret.
pub fn query(h: &dyn Host, database: &str, sql: &str) -> io::Result<String> {
    Ok(h.must(
        "docker",
        &[
            "exec",
            "-e",
            SEARCH_PATH,
            "-u",
            "postgres",
            CONTAINER,
            "psql",
            "-X",
            "-q",
            "-A",
            "-t",
            "-F",
            "\t",
            "-v",
            "ON_ERROR_STOP=1",
            "-d",
            database,
            "-c",
            sql,
        ],
    )?
    .stdout
    .trim_end_matches('\n')
    .to_owned())
}

/// The compose files the settings enable, with the env file that carries their variables.
fn compose_args(h: &dyn Host, c: &Config) -> io::Result<Vec<String>> {
    let env = format!("{HOME}/.env");
    h.write_if_changed(
        &env,
        0o600,
        &format!(
            "POSTGRES_VERSION={}\nPOSTGRES_PUBLIC_PORT={}\nPG_REPO_DIR={}",
            c.get("POSTGRES_VERSION"),
            c.get("POSTGRES_PUBLIC_PORT"),
            repo_dir(c)
        ),
    )?;
    let mut argv = vec![
        "compose".to_owned(),
        "--env-file".to_owned(),
        env,
        "-f".to_owned(),
        format!("{HOME}/compose.yaml"),
    ];
    if c.is_true("POSTGRES_BIND_LOOPBACK") {
        argv.extend(["-f".to_owned(), format!("{HOME}/compose.loopback.yaml")]);
    }
    if !c.get("POSTGRES_TRUSTED_SOURCES").is_empty() {
        argv.extend(["-f".to_owned(), format!("{HOME}/compose.public.yaml")]);
    }
    Ok(argv)
}

/// `pg_compose ARGS...`.
fn compose(h: &dyn Host, c: &Config, args: &[&str]) -> io::Result<String> {
    let mut argv = compose_args(h, c)?;
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    Ok(h.must("docker", &refs)?.stdout)
}

/// `_pg_compose_fingerprint`: what compose would run, so a changed setting is noticed.
fn compose_fingerprint(h: &dyn Host, c: &Config) -> String {
    let rendered = compose(h, c, &["config"]).unwrap_or_default();
    hex::encode(Sha256::digest(rendered.as_bytes()))
}

/// Runs the module. `false` when a check failed and the log says why.
pub fn run(c: &Ctx) -> io::Result<bool> {
    let h = c.host;
    if !c.config.postgres_enabled() {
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
    if !check_version(c)? {
        return Ok(false);
    }
    create_secrets(c)?;
    let tls_changed = create_tls(c)?;
    build_image(c.host, c.log, c.config)?;
    let conf_changed = write_config(c)?;
    start(c, conf_changed || tls_changed)?;
    provision(c)?;
    if !archiving(c)? {
        return Ok(false);
    }
    if !provision_projects(c)? {
        return Ok(false);
    }
    if !check_exposure(c)? {
        return Ok(false);
    }
    c.log.step("Result")?;
    c.log.ok(&format!(
        "{CONTAINER}:{PG_PORT} is ready; projects: coolify-dbhost project list, CA: {CA_HOST_PATH}"
    ))?;
    Ok(true)
}

fn install_dir(
    h: &dyn Host,
    mode: &str,
    owner: &str,
    group: &str,
    dirs: &[&str],
) -> io::Result<()> {
    let mut args = vec!["-d", "-m", mode, "-o", owner, "-g", group];
    args.extend_from_slice(dirs);
    h.must("install", &args)?;
    Ok(())
}

fn create_directories(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Directories")?;
    install_dir(h, "0751", "root", "root", &[HOME])?;
    // The owner of the data and of everything the server writes is the postgres user of the image (999).
    let data = format!("{HOME}/data");
    if !h.exists(&data) {
        install_dir(h, "0700", "999", "999", &[&data])?;
    }
    install_dir(
        h,
        "0755",
        "root",
        "root",
        &[
            &format!("{HOME}/conf"),
            &format!("{HOME}/build"),
            &format!("{HOME}/logs"),
            // The mount point of the certificates inside the read-only configuration mount.
            &format!("{HOME}/conf/tls"),
        ],
    )?;
    install_dir(h, "0750", "root", "999", &[&format!("{HOME}/pgbackrest")])?;
    install_dir(
        h,
        "0750",
        "999",
        "999",
        &[&format!("{HOME}/spool"), &format!("{HOME}/logs/pgbackrest")],
    )?;
    install_dir(
        h,
        "0700",
        "root",
        "root",
        &[
            &format!("{HOME}/secrets"),
            &format!("{HOME}/scratch"),
            &pg_projects::dir(),
        ],
    )?;
    // The repository on this server is mounted in any case, so switching backups on needs no new container.
    let backup_dir = c.config.get("BACKUP_DIR");
    if !h.exists(backup_dir) {
        install_dir(h, "0700", "root", "root", &[backup_dir])?;
    }
    install_dir(h, "0750", "999", "999", &[&repo_dir(c.config)])?;
    c.log.ok(HOME)?;
    Ok(())
}

/// `check_version`: the data directories of other major versions refuse the module.
fn check_version(c: &Ctx) -> io::Result<bool> {
    let h = c.host;
    let wanted = c.config.get("POSTGRES_VERSION");
    let found = h
        .run(
            "find",
            &[
                &format!("{HOME}/data"),
                "-mindepth",
                "3",
                "-maxdepth",
                "3",
                "-path",
                "*/docker/PG_VERSION",
            ],
            None,
        )
        .map(|o| o.stdout)
        .unwrap_or_default();
    for file in found.lines().filter(|l| !l.is_empty()) {
        let version = h.read_file(file).map(|v| v.trim().to_owned())?;
        if let Some(problem) = version_problem(&version, wanted) {
            c.log.error(&problem)?;
            return Ok(false);
        }
    }
    Ok(true)
}

/// The refusal of a data directory of another major version.
pub fn version_problem(found: &str, wanted: &str) -> Option<String> {
    (found != wanted).then(|| {
        format!(
            "{HOME}/data holds a PostgreSQL {found} server, but POSTGRES_VERSION={wanted}: a major upgrade is a migration (dump and restore); set POSTGRES_VERSION={found}"
        )
    })
}

fn create_secrets(c: &Ctx) -> io::Result<()> {
    c.log.step("Secrets")?;
    // Only initdb reads it: the superuser signs in through the socket, never over the network.
    mysql::ensure_secret(
        c.host,
        c.log,
        &format!("{HOME}/secrets/postgres_password"),
        32,
        0o400,
        "999:999",
    )?;
    if c.config.backups_enabled() {
        crate::restic::Restic::new(c.host, c.config, c.log).ensure_key()?;
    }
    c.log.ok("complete; existing values were kept")?;
    Ok(())
}

fn create_tls(c: &Ctx) -> io::Result<bool> {
    c.log.step("TLS")?;
    tls::ensure_ca(c.host, c.log)?;
    let changed = tls::ensure_server_cert(
        c.host,
        c.log,
        &format!("{HOME}/tls"),
        CONTAINER,
        "999:999",
        c.config.get("PUBLIC_HOST"),
    )?;
    let public = c.config.get("PUBLIC_HOST");
    c.log.ok(&format!(
        "clients verify {CONTAINER}{} with {CA_HOST_PATH}",
        if public.is_empty() {
            String::new()
        } else {
            format!(" and {public}")
        }
    ))?;
    Ok(changed)
}

/// `pg_build_image`: again when the Dockerfile or the base image changed. The Dockerfile needs no build context, so
/// nothing of this server is sent to the builder.
pub fn build_image(h: &dyn Host, log: &dyn Sink, config: &Config) -> io::Result<()> {
    log.step("Image")?;
    let version = config.get("POSTGRES_VERSION");
    let tag = image(config);
    let base = format!("postgres:{version}");
    let dockerfile = format!("{HOME}/build/Dockerfile");
    h.write_if_changed(&dockerfile, 0o644, DOCKERFILE)?;
    if !h.succeeds("docker", &["image", "inspect", &base]) {
        docker::pull(h, log, &base)
            .map_err(|_| io::Error::other(format!("the image {base} could not be loaded")))?;
    }
    let base_id = h
        .must("docker", &["image", "inspect", "-f", "{{.Id}}", &base])?
        .stdout;
    let fingerprint = image_fingerprint(DOCKERFILE, base_id.trim());
    let state = format!("{STATE_DIR}/postgresql-image-{version}.sha256");
    let before = h
        .run("docker", &["image", "inspect", "-f", "{{.Id}}", &tag], None)
        .ok()
        .filter(|o| o.ok())
        .map(|o| o.stdout.trim().to_owned())
        .unwrap_or_default();
    let built = h
        .read_file(&state)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    if before.is_empty() || built != fingerprint {
        log.info(&format!("building {tag} (pgBackRest, pgvector)"))?;
        h.must_with(
            "docker",
            &[
                "build",
                "--quiet",
                "--build-arg",
                &format!("POSTGRES_VERSION={version}"),
                "--tag",
                &tag,
                "-",
            ],
            Some(DOCKERFILE.as_bytes()),
        )
        .map_err(|e| io::Error::other(format!("the image {tag} could not be built: {e}")))?;
        h.create_dir(STATE_DIR, 0o700)?;
        h.write_file(&state, format!("{fingerprint}\n").as_bytes(), 0o600)?;
    }
    log.ok(&tag)?;
    Ok(())
}

/// The fingerprint of an image build: the Dockerfile and the base image.
pub fn image_fingerprint(dockerfile: &str, base_id: &str) -> String {
    let df = hex::encode(Sha256::digest(dockerfile.as_bytes()));
    hex::encode(Sha256::digest(format!("{df}  -\n{base_id}\n").as_bytes()))
}

/// `_pg_write_configs`: `pg_hba.conf`, `postgresql.conf` once `postgres` accepts it, and `pgbackrest.conf` for the
/// backup targets. The directories are mounted, so the server sees a replaced file. Returns whether a file the running
/// server reads changed.
pub fn write_server_configs(h: &dyn Host, c: &Config, facts: &HostFacts) -> io::Result<bool> {
    let mut changed = h.write_if_changed(&format!("{HOME}/conf/pg_hba.conf"), 0o644, PG_HBA)?;
    let conf = pgconf::render(c, facts);
    let check = h.run(
        "docker",
        &[
            "run",
            "--rm",
            "-i",
            "--network",
            "none",
            "--user",
            "999:999",
            "--entrypoint",
            "sh",
            &image(c),
            "-c",
            "cat >/tmp/postgresql.conf && exec postgres -C shared_buffers -c config_file=/tmp/postgresql.conf -D /tmp",
        ],
        Some(conf.as_bytes()),
    )?;
    if !check.ok() {
        let reason: String = check
            .stderr
            .lines()
            .filter(|l| !l.contains("skipping missing configuration file"))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(io::Error::other(format!(
            "postgres rejected the generated postgresql.conf: {}",
            reason.trim()
        )));
    }
    changed |= h.write_if_changed(&format!("{HOME}/conf/postgresql.conf"), 0o644, &conf)?;
    pgbackrest::write_conf(h, c)?;
    Ok(changed)
}

/// The configuration and the compose files. Returns whether a file the running server reads changed.
fn write_config(c: &Ctx) -> io::Result<bool> {
    let h = c.host;
    c.log.step("Configuration")?;
    h.write_if_changed(&format!("{HOME}/compose.yaml"), 0o640, COMPOSE)?;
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
    let changed = write_server_configs(h, c.config, c.facts)?;
    compose(h, c.config, &["config", "--quiet"])?;
    c.log.ok(&summary(&pgconf::render(c.config, c.facts)))?;
    Ok(changed)
}

/// The figures the deployer prints after writing postgresql.conf.
pub fn summary(conf: &str) -> String {
    const SHOWN: &[&str] = &[
        "shared_buffers",
        "effective_cache_size",
        "work_mem",
        "max_connections",
        "max_wal_size",
    ];
    conf.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(" = ")?;
            SHOWN.contains(&k).then(|| format!("{k}={v}"))
        })
        .collect::<Vec<_>>()
        .join("  ")
}

fn has_data(h: &dyn Host, c: &Config) -> bool {
    h.exists(&format!(
        "{HOME}/data/{}/docker/PG_VERSION",
        c.get("POSTGRES_VERSION")
    ))
}

fn start(c: &Ctx, mut changed: bool) -> io::Result<()> {
    let h = c.host;
    c.log.step("PostgreSQL")?;
    let flag = restart_flag();
    let state = compose_state();
    h.create_dir(STATE_DIR, 0o700)?;
    if !docker::exists(h, CONTAINER) {
        match c.from_backup.filter(|_| !has_data(h, c.config)) {
            Some(b) => {
                c.log.info(&format!(
                    "restoring PostgreSQL from the backups ({}) instead of starting an empty server",
                    b.repo.as_str()
                ))?;
                pgbackrest::pitr_cluster(h, c.log, c.config, &b.target, Some(b.repo.as_str()))?;
            }
            None => {
                if !has_data(h, c.config) {
                    c.log.info(&format!(
                        "initialising a new PostgreSQL {} server",
                        c.config.get("POSTGRES_VERSION")
                    ))?;
                }
                compose(h, c.config, &["up", "-d", SERVICE])?;
            }
        }
        h.write_file(
            &state,
            format!("{}\n", compose_fingerprint(h, c.config)).as_bytes(),
            0o600,
        )?;
        h.remove_file(&flag)?;
        // A new container reads the present files anyway.
        changed = false;
    } else {
        let fingerprint = compose_fingerprint(h, c.config);
        if !h.exists(&state) {
            h.write_file(&state, format!("{fingerprint}\n").as_bytes(), 0o600)?;
        }
        let mut reasons = Vec::new();
        if h.read_file(&state)
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
            != fingerprint
        {
            reasons.push("compose settings");
        }
        let running = h
            .must(
                "docker",
                &["container", "inspect", "-f", "{{.Image}}", CONTAINER],
            )?
            .stdout;
        let built = h
            .must(
                "docker",
                &["image", "inspect", "-f", "{{.Id}}", &image(c.config)],
            )?
            .stdout;
        if running.trim() != built.trim() {
            reasons.push("new image");
        }
        if !reasons.is_empty() {
            h.write_file(&flag, b"", 0o600)?;
            c.log
                .info(&format!("restart needed: {}", reasons.join(" ")))?;
        }
        compose(h, c.config, &["up", "-d", "--no-recreate", SERVICE])?;
    }
    docker::wait_healthy(h, c.log, CONTAINER, 900)?;
    // A replaced certificate or configuration is read again without a restart.
    if changed {
        reload(h, c.log)?;
        c.log.ok("configuration reloaded")?;
    }
    if h.exists(&flag) {
        if c.apply_now {
            c.log.info("applying the pending restart now")?;
            apply_restart(h, c.log, c.config)?;
        } else {
            c.log.warn("a restart of PostgreSQL is pending until the next maintenance window; use Apply Now to restart immediately")?;
        }
    }
    c.log.ok(&format!(
        "{} is healthy",
        query(h, "postgres", "SHOW server_version")?.trim()
    ))?;
    Ok(())
}

/// `pg_compose up -d`: the server container again, for a recovery after its container was removed.
pub fn up(h: &dyn Host, c: &Config) -> io::Result<()> {
    compose(h, c, &["up", "-d", SERVICE])?;
    h.create_dir(STATE_DIR, 0o700)?;
    h.write_file(
        &compose_state(),
        format!("{}\n", compose_fingerprint(h, c)).as_bytes(),
        0o600,
    )
}

/// `pg_reload`: changed files and certificates without a restart. Values that need one set the flag.
pub fn reload(h: &dyn Host, log: &dyn Sink) -> io::Result<()> {
    query(h, "postgres", "SELECT pg_reload_conf()")?;
    // The postmaster reads the files asynchronously.
    h.sleep(std::time::Duration::from_secs(2));
    let errors = query(
        h,
        "postgres",
        "SELECT count(*) FROM pg_hba_file_rules WHERE error IS NOT NULL",
    )?;
    if errors.trim() != "0" {
        return Err(io::Error::other(format!(
            "pg_hba.conf has {} invalid line(s); the server keeps the previous rules",
            errors.trim()
        )));
    }
    let errors = query(
        h,
        "postgres",
        "SELECT count(*) FROM pg_file_settings WHERE error IS NOT NULL AND error <> 'setting could not be applied'",
    )?;
    if errors.trim() != "0" {
        let which = query(
            h,
            "postgres",
            "SELECT string_agg(name || ': ' || error, '; ') FROM pg_file_settings WHERE error IS NOT NULL",
        )?;
        return Err(io::Error::other(format!(
            "postgresql.conf has errors: {}",
            which.trim()
        )));
    }
    let pending = query(
        h,
        "postgres",
        "SELECT string_agg(name, ', ' ORDER BY name) FROM pg_settings WHERE pending_restart",
    )?;
    if !pending.trim().is_empty() {
        h.create_dir(STATE_DIR, 0o700)?;
        h.write_file(&restart_flag(), b"", 0o600)?;
        log.warn(&format!(
            "{}: applied with the next restart of PostgreSQL (maintenance window or Apply Now)",
            pending.trim()
        ))?;
    }
    Ok(())
}

/// `pg_apply_restart`: recreates the container with the present image, compose files and configuration.
pub fn apply_restart(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<()> {
    compose(
        h,
        c,
        &["up", "-d", "--force-recreate", "--no-deps", SERVICE],
    )?;
    docker::wait_healthy(h, log, CONTAINER, 900)?;
    h.write_file(
        &compose_state(),
        format!("{}\n", compose_fingerprint(h, c)).as_bytes(),
        0o600,
    )?;
    h.remove_file(&restart_flag())?;
    log.ok("PostgreSQL restarted")
}

fn provision(c: &Ctx) -> io::Result<()> {
    c.log.step("Server roles and rights")?;
    psql(c.host, "postgres", PROVISION)?;
    c.log
        .ok("no role connects to a database it was not given; the superuser is local only")?;
    Ok(())
}

/// `pg_configure_archiving`: the archive follows the backup targets.
fn archiving(c: &Ctx) -> io::Result<bool> {
    c.log.step("Backups and WAL archive")?;
    pgbackrest::configure_archiving(c.host, c.log, c.config)?;
    Ok(true)
}

fn provision_projects(c: &Ctx) -> io::Result<bool> {
    let h = c.host;
    c.log.step("Projects")?;
    pg_projects::apply_all(h, c.log, c.config)?;
    let names = pg_projects::names(h);
    if names.is_empty() {
        c.log.info("none yet; create one on the Databases page")?;
        return Ok(true);
    }
    // Tests come last: they check that projects cannot reach each other, so all of them must exist.
    for name in &names {
        if let Err(e) = pg_projects::test(h, c.log, c.config, name) {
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

/// Host bindings of port 5432: what the settings ask for.
pub fn wanted_bindings(c: &Config) -> Vec<String> {
    let mut out = Vec::new();
    if c.is_true("POSTGRES_BIND_LOOPBACK") {
        out.push(format!("127.0.0.1:{PG_PORT}"));
    }
    if !c.get("POSTGRES_TRUSTED_SOURCES").is_empty() {
        out.push(format!("*:{}", c.get("POSTGRES_PUBLIC_PORT")));
    }
    out.sort();
    out.dedup();
    out
}

fn active_bindings(h: &dyn Host) -> Vec<String> {
    let out = h
        .run("docker", &["port", CONTAINER, "5432/tcp"], None)
        .ok()
        .filter(|o| o.ok())
        .map(|o| o.stdout)
        .unwrap_or_default();
    mysql::parse_bindings(&out)
}

/// The listeners of `ss -tlnH` on PostgreSQL's ports that are neither 127.0.0.1:5432 nor the public port when it is
/// open.
pub fn unexpected_listeners(ss: &str, public_port: &str, public: bool) -> Vec<String> {
    ss.lines()
        .filter_map(|l| l.split_whitespace().nth(3))
        .filter(|addr| {
            addr.rsplit_once(':')
                .is_some_and(|(_, p)| p == "5432" || p == public_port)
        })
        .filter(|addr| {
            !(*addr == "127.0.0.1:5432" || (public && addr.ends_with(&format!(":{public_port}"))))
        })
        .map(str::to_owned)
        .collect()
}

fn check_exposure(c: &Ctx) -> io::Result<bool> {
    let h = c.host;
    c.log.step("Exposure")?;
    let pw = h
        .read_file(&format!("{HOME}/secrets/postgres_password"))?
        .trim()
        .to_owned();
    let env = docker::EnvFile::new(h, &[("PGPASSWORD", &pw)])?;
    let out = h.run(
        "docker",
        &[
            "run",
            "--rm",
            "--network",
            NETWORK,
            "--user",
            "999:999",
            "--cap-drop",
            "ALL",
            "--log-driver",
            "none",
            "-v",
            &format!("{CA_HOST_PATH}:/ca.pem:ro"),
            "--env-file",
            env.path(),
            "--entrypoint",
            "psql",
            &image(c.config),
            &format!(
                "host={CONTAINER} user=postgres dbname=postgres sslmode=verify-full sslrootcert=/ca.pem connect_timeout=8"
            ),
            "-X",
            "-c",
            "SELECT 1",
        ],
        None,
    )?;
    drop(env);
    if out.ok() {
        c.log.error("the superuser can sign in over the network")?;
        return Ok(false);
    }
    let text = format!("{}{}", out.stdout, out.stderr);
    if !text.contains("pg_hba.conf rejects connection") {
        c.log.error(&format!(
            "the superuser check is inconclusive: {}",
            text.trim()
        ))?;
        return Ok(false);
    }
    c.log.ok("the superuser cannot sign in over the network")?;
    let sources = c.config.get("POSTGRES_TRUSTED_SOURCES");
    let port = c.config.get("POSTGRES_PUBLIC_PORT");
    let listeners = h.must("ss", &["-tlnH"])?.stdout;
    let unexpected = unexpected_listeners(&listeners, port, !sources.is_empty());
    if !unexpected.is_empty() {
        c.log.error(&format!(
            "PostgreSQL listens on an unexpected host address: {}",
            unexpected.join(" ")
        ))?;
        return Ok(false);
    }
    if wanted_bindings(c.config) != active_bindings(h) {
        c.log
            .warn("the published ports change with the pending restart of PostgreSQL")?;
    } else if !sources.is_empty() {
        c.log.ok(&format!(
            "{}:{port} for {sources}; every other address is dropped",
            c.config.get("PUBLIC_HOST")
        ))?;
    } else {
        c.log.ok(&format!(
            "reachable on the docker network {NETWORK} only (POSTGRES_TRUSTED_SOURCES is empty)"
        ))?;
    }
    Ok(true)
}

/// Stops the server. The data directory stays.
fn disable(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Managed PostgreSQL")?;
    if docker::exists(h, CONTAINER) {
        h.must("docker", &["stop", "--timeout", "300", CONTAINER])?;
        h.must("docker", &["rm", CONTAINER])?;
        h.remove_file(&restart_flag())?;
        h.remove_file(&compose_state())?;
        c.log
            .ok(&format!("stopped; its data stays in {HOME}/data"))?;
    } else {
        c.log
            .info("MANAGED_POSTGRES_ENABLED=false: not installed")?;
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
    fn the_superuser_never_takes_a_project_database_s_search_path() {
        let h = crate::testing::Fake::default();
        let pinned = "docker exec -e PGOPTIONS=-c search_path=pg_catalog,pg_temp -u postgres managed-postgresql psql";
        h.answer(pinned, 0, "1\n");
        query(
            &h,
            "shop",
            "SELECT 1 FROM pg_extension WHERE extname = 'vector'",
        )
        .unwrap();
        psql(
            &h,
            "shop",
            "CREATE EXTENSION IF NOT EXISTS \"vector\" SCHEMA public;\n",
        )
        .unwrap();
        let calls = h.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].starts_with(pinned), "{}", calls[0]);
        assert!(
            calls[1].starts_with(
                "docker exec -i -e PGOPTIONS=-c search_path=pg_catalog,pg_temp -u postgres managed-postgresql psql"
            ),
            "{}",
            calls[1]
        );
        // Extensions go to a named schema: none is created in the pinned path's pg_catalog.
        assert!(
            PROVISION.contains("CREATE EXTENSION IF NOT EXISTS pg_stat_statements SCHEMA public;")
        );
    }

    #[test]
    fn another_major_version_is_refused() {
        assert_eq!(version_problem("18", "18"), None);
        assert_eq!(
            version_problem("17", "18").unwrap(),
            "/data/managed-postgresql/data holds a PostgreSQL 17 server, but POSTGRES_VERSION=18: a major upgrade is a migration (dump and restore); set POSTGRES_VERSION=17"
        );
    }

    #[test]
    fn pgbackrest_has_the_stanza_and_the_queue_maximum() {
        let conf = coolify_dbhost::backup::pgbackrest_conf(
            &config(""),
            None,
            150,
            "/var/lib/postgresql/18/docker",
        );
        assert!(conf.contains("\narchive-push-queue-max=7GB\n"));
        assert!(conf.ends_with("[main]\npg1-path=/var/lib/postgresql/18/docker\npg1-socket-path=/var/run/postgresql\npg1-port=5432\n"));
        assert!(!conf.contains("repo1"));
        assert!(
            coolify_dbhost::backup::pgbackrest_conf(&config(""), None, 1000, "/x")
                .contains("archive-push-queue-max=16GB")
        );
    }

    #[test]
    fn bindings_and_listeners_follow_the_settings() {
        assert_eq!(wanted_bindings(&config("")), Vec::<String>::new());
        assert_eq!(
            wanted_bindings(&config(
                "POSTGRES_BIND_LOOPBACK=true\nPOSTGRES_TRUSTED_SOURCES=203.0.113.7\n"
            )),
            ["*:25061", "127.0.0.1:5432"]
        );
        let ss = "LISTEN 0 4096 127.0.0.1:5432 0.0.0.0:*\nLISTEN 0 4096 0.0.0.0:25061 0.0.0.0:*\nLISTEN 0 4096 0.0.0.0:5432 0.0.0.0:*\n";
        assert_eq!(unexpected_listeners(ss, "25061", true), ["0.0.0.0:5432"]);
        assert_eq!(
            unexpected_listeners(ss, "25061", false),
            ["0.0.0.0:25061", "0.0.0.0:5432"]
        );
    }

    #[test]
    fn the_summary_and_the_image_follow_the_settings() {
        let conf = pgconf::render(
            &config(""),
            &HostFacts {
                ram_mb: 7900,
                cpus: 4,
                disk_gb: 150,
            },
        );
        let s = summary(&conf);
        assert!(s.starts_with("max_connections="));
        assert!(s.contains("shared_buffers="));
        assert_eq!(image(&config("")), "coolify-dbhost/postgresql:18");
        assert_ne!(image_fingerprint("a", "b"), image_fingerprint("a", "c"));
        assert!(!DOCKERFILE.contains("database-deployer"));
    }
}
