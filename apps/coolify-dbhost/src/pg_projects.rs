//! The databases of projects on the managed PostgreSQL: database-deployer's `lib/postgresql.sh` (the registry,
//! `pg_create_project`, `pg_rotate_project`, `pg_list_json`, `pg_test_project`) and `bin/db-project.sh`.
//!
//! The rules (names, extensions, SQL, `connection.env`) are in `coolify_dbhost::postgres`, so coolify-rs checks a new
//! project with the same code. What runs here reads the registry, talks to the server and proves what a role may and
//! may not do.

use std::io;

use coolify_dbhost::config::{Config, valid_project_name};
use coolify_dbhost::paths::{CA_HOST_PATH, NETWORK};
use coolify_dbhost::postgres::{
    PG_CONTAINER, PG_PORT, PG_PROJECTS, PgProject, pg_owners, project_databases_sql,
    project_roles_sql,
};
use coolify_dbhost::projects::{
    AnyDatabase, DatabaseRow, Engine, applied_input, connection_values, valid_password,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::host::{Host, Output};
use crate::log::Sink;
use crate::projects::{Secret, forget};
use crate::{docker, mysql, postgresql};

/// The registry's directory, created by the PostgreSQL module.
pub fn dir() -> String {
    PG_PROJECTS.to_owned()
}

fn project_dir(name: &str) -> String {
    format!("{PG_PROJECTS}/{name}")
}

/// `pg_project_names`.
pub fn names(h: &dyn Host) -> Vec<String> {
    let out = h
        .run(
            "find",
            &[
                PG_PROJECTS,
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

/// `pg_project_exists`.
pub fn exists(h: &dyn Host, name: &str) -> bool {
    valid_project_name(name) && h.exists(&format!("{}/project.conf", project_dir(name)))
}

/// `load_pg_project`: the entry and its password.
pub fn load(h: &dyn Host, name: &str) -> io::Result<(PgProject, Secret)> {
    if !exists(h, name) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("project '{name}' has no PostgreSQL database"),
        ));
    }
    let dir = project_dir(name);
    let conf = h.read_file(&format!("{dir}/project.conf"))?;
    let project = PgProject::parse(name, &conf).map_err(io::Error::other)?;
    let password = h
        .read_file(&format!("{dir}/password"))
        .map(|p| p.trim().to_owned())
        .unwrap_or_default();
    if !valid_password(&password) {
        return Err(io::Error::other(format!(
            "the registry entry of the PostgreSQL project '{name}' is damaged"
        )));
    }
    Ok((project, Secret(password)))
}

fn all_projects(h: &dyn Host) -> io::Result<Vec<PgProject>> {
    names(h)
        .iter()
        .map(|n| load(h, n).map(|(p, _)| p))
        .collect()
}

/// `_pg_require_server`: on, and its container healthy.
pub fn require(h: &dyn Host, c: &Config) -> io::Result<()> {
    if !c.postgres_enabled() {
        return Err(io::Error::other(
            "the managed PostgreSQL is off (MANAGED_POSTGRES_ENABLED=false)",
        ));
    }
    let state = docker::health(h, PG_CONTAINER);
    if state != "healthy" {
        return Err(io::Error::other(format!(
            "{PG_CONTAINER} is not healthy ({state})"
        )));
    }
    Ok(())
}

fn fingerprint(username: &str, password: &str) -> String {
    hex::encode(Sha256::digest(applied_input(username, password).as_bytes()))
}

/// `apply_pg_project`: idempotent; the password is set only when it changed or the role is new.
fn apply(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    p: &PgProject,
    password: &Secret,
) -> io::Result<()> {
    let state = format!("{}/.applied", project_dir(&p.name));
    let wanted = fingerprint(&p.username, &password.0);
    let applied = h
        .read_file(&state)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let role = postgresql::query(
        h,
        "postgres",
        &format!("SELECT 1 FROM pg_roles WHERE rolname = '{}'", p.username),
    )?;
    let set_password = applied != wanted || role.trim().is_empty();
    postgresql::psql(h, "postgres", &p.sql(&password.0, set_password))?;
    settle(h, log, c, p, password)
}

/// What follows the SQL of a project: the record of the password the server got, the extensions, `connection.env`.
fn settle(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    p: &PgProject,
    password: &Secret,
) -> io::Result<()> {
    let dir = project_dir(&p.name);
    let wanted = fingerprint(&p.username, &password.0);
    h.write_file(
        &format!("{dir}/.applied"),
        format!("{wanted}\n").as_bytes(),
        0o600,
    )?;
    // Extensions are created by the superuser only when missing: it does not act in a project database otherwise.
    let mut missing = Vec::new();
    for ext in &p.extensions {
        let there = postgresql::query(
            h,
            &p.database,
            &format!("SELECT 1 FROM pg_extension WHERE extname = '{ext}'"),
        )?;
        if there.trim().is_empty() {
            missing.push(ext.as_str());
        }
    }
    if !missing.is_empty() {
        let sql: String = missing
            .iter()
            .map(|e| format!("CREATE EXTENSION IF NOT EXISTS \"{e}\" SCHEMA public;\n"))
            .collect();
        postgresql::psql(h, &p.database, &sql)?;
        log.ok(&format!("{}: extension(s) {}", p.name, missing.join(" ")))?;
    }
    h.write_if_changed(
        &format!("{dir}/connection.env"),
        0o600,
        &p.connection_env(&password.0, c),
    )?;
    Ok(())
}

/// `pg_apply_all`: every project to its declared state.
pub fn apply_all(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<()> {
    require(h, c)?;
    for name in names(h) {
        let (p, password) = load(h, &name)?;
        apply(h, log, c, &p, &password)?;
    }
    Ok(())
}

/// `apply_pg_project NAME`: one project to its declared state, as after a restore of its database.
pub fn apply_one(h: &dyn Host, log: &dyn Sink, c: &Config, name: &str) -> io::Result<()> {
    require(h, c)?;
    let (p, password) = load(h, name)?;
    apply(h, log, c, &p, &password)
}

/// `pg_create_project NAME EXTENSIONS CONNECTIONS`.
pub fn create(h: &dyn Host, log: &dyn Sink, c: &Config, wanted: &PgProject) -> io::Result<()> {
    let name = &wanted.name;
    if exists(h, name) {
        log.info(&format!("{name}: the PostgreSQL database exists already"))?;
        return Ok(());
    }
    require(h, c)?;
    if let Some(limit) = wanted.connections {
        let max: u32 = postgresql::query(h, "postgres", "SHOW max_connections")?
            .trim()
            .parse()
            .unwrap_or(0);
        if limit > max {
            return Err(io::Error::other(format!(
                "the connection limit is a number from 1 to {max} (max_connections)"
            )));
        }
    }
    let base = &wanted.database;
    let role = postgresql::query(
        h,
        "postgres",
        &format!("SELECT 1 FROM pg_roles WHERE rolname = '{base}'"),
    )?;
    if !role.trim().is_empty() {
        return Err(io::Error::other(format!(
            "the role {base} already exists and belongs to no project"
        )));
    }
    let db = postgresql::query(
        h,
        "postgres",
        &format!("SELECT 1 FROM pg_database WHERE datname = '{base}'"),
    )?;
    if !db.trim().is_empty() {
        return Err(io::Error::other(format!(
            "the database {base} already exists and belongs to no project: drop it as administrator, then create the project and restore into it"
        )));
    }
    let dir = project_dir(name);
    h.must(
        "install",
        &["-d", "-m", "0700", "-o", "root", "-g", "root", PG_PROJECTS],
    )?;
    h.must(
        "install",
        &["-d", "-m", "0700", "-o", "root", "-g", "root", &dir],
    )?;
    mysql::ensure_secret(h, log, &format!("{dir}/password"), 24, 0o400, "root:root")?;
    h.write_if_changed(&format!("{dir}/project.conf"), 0o600, &wanted.render())?;
    let (p, password) = load(h, name)?;
    // The checks above are not the last word: a project's role may create a role of this name in the meantime. The
    // creation itself fails then, and the registry entry goes, so no later run of the component takes that role over.
    let (role_sql, database_sql) = p.create_sql(&password.0);
    if let Err(e) = postgresql::psql(h, "postgres", &role_sql) {
        forget(h, &dir)?;
        return Err(io::Error::other(format!(
            "the role {base} could not be created, so the project was not created: {e}"
        )));
    }
    postgresql::psql(h, "postgres", &database_sql)?;
    settle(h, log, c, &p, &password)?;
    let mut extras = String::new();
    if !p.extensions.is_empty() {
        extras.push_str(&format!(", extensions {}", p.extensions.join(",")));
    }
    if let Some(n) = p.connections {
        extras.push_str(&format!(", at most {n} connections"));
    }
    log.ok(&format!(
        "{name}: PostgreSQL database {base}, role {base}{extras}"
    ))
}

/// `pg_rotate_project NAME`: a new password; open sessions continue, new ones need it.
pub fn rotate(h: &dyn Host, log: &dyn Sink, c: &Config, name: &str) -> io::Result<()> {
    load(h, name)?;
    require(h, c)?;
    let fresh = mysql::random_hex(h, 24)?;
    h.write_file(
        &format!("{}/password", project_dir(name)),
        fresh.as_bytes(),
        0o400,
    )?;
    let (p, password) = load(h, name)?;
    apply(h, log, c, &p, &password)?;
    log.ok(&format!(
        "{name}: postgresql has a new password; update the application with the new connection settings"
    ))
}

/// A database name the drop may put in SQL: what `CREATE DATABASE` gives a project or a copy beside it.
fn droppable(database: &str) -> bool {
    (1..=63).contains(&database.len())
        && database
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'-'))
}

/// `pg_drop_project NAME`: sessions, its databases, the project role and the roles it created; then the registry
/// entry. A role that still owns a database cannot be dropped, so the copies go as well. Run again, it finishes an
/// interrupted removal. The roles are those of [`project_roles_sql`]: the role and every role it created, never a
/// role of another project, even one shared with it.
pub fn remove(h: &dyn Host, log: &dyn Sink, c: &Config, name: &str) -> io::Result<()> {
    let (p, _) = load(h, name)?;
    require(h, c)?;
    let projects = all_projects(h)?;
    let others: Vec<String> = projects
        .iter()
        .filter(|o| o.name != p.name)
        .map(|o| o.username.clone())
        .collect();
    let roles = project_roles_sql(&p.username, &others);
    let databases = project_databases(h, &p, &projects)?;
    let mut listed = String::new();
    for db in &databases {
        if !droppable(db) {
            return Err(io::Error::other(format!(
                "the database name {db} is unexpected; nothing was removed"
            )));
        }
        listed.push_str(&format!(",'{db}'"));
    }
    postgresql::query(
        h,
        "postgres",
        &format!(
            "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE datname IN (''{listed}) OR usename IN ({roles})"
        ),
    )?;
    for db in &databases {
        postgresql::query(
            h,
            "postgres",
            &format!("DROP DATABASE IF EXISTS \"{db}\" WITH (FORCE)"),
        )?;
    }
    // Objects and rights of these roles in every other database: other projects may have granted them something.
    let remaining = postgresql::query(
        h,
        "postgres",
        "SELECT datname FROM pg_database WHERE datallowconn ORDER BY 1",
    )?;
    for db in remaining.lines().map(str::trim).filter(|l| !l.is_empty()) {
        postgresql::psql(
            h,
            db,
            &format!(
                "SELECT 'DROP OWNED BY ' || string_agg(quote_ident(rolname), ', ') FROM ({roles}) r HAVING count(*) > 0 \\gexec\n"
            ),
        )?;
    }
    // The roles it created first: the project role granted their memberships.
    postgresql::psql(
        h,
        "postgres",
        &format!(
            "SELECT 'DROP ROLE ' || quote_ident(rolname) FROM ({roles}) r ORDER BY rolname = '{}', rolname \\gexec\n",
            p.username
        ),
    )?;
    h.must("rm", &["-rf", "--", &project_dir(name)])?;
    let gone = if databases.is_empty() {
        "none left".to_owned()
    } else {
        databases.join(" ")
    };
    log.ok(&format!(
        "{name}: PostgreSQL database(s) {gone} and the roles of the project removed"
    ))
}

/// `pg_project_databases NAME`: the project's database and those its role created.
pub fn databases(h: &dyn Host, name: &str) -> io::Result<Vec<String>> {
    let (p, _) = load(h, name)?;
    project_databases(h, &p, &all_projects(h)?)
}

fn database_size(h: &dyn Host, database: &str) -> Option<u64> {
    postgresql::query(
        h,
        "postgres",
        &format!("SELECT pg_database_size(oid) FROM pg_database WHERE datname = '{database}'"),
    )
    .ok()
    .and_then(|v| v.trim().parse().ok())
}

/// `pg_list_json`: one row per project.
pub fn rows(h: &dyn Host, c: &Config) -> io::Result<Vec<DatabaseRow>> {
    let state = docker::health(h, PG_CONTAINER);
    let sources: Vec<String> = c
        .words("POSTGRES_TRUSTED_SOURCES")
        .into_iter()
        .map(str::to_owned)
        .collect();
    let port = if sources.is_empty() {
        None
    } else {
        c.get("POSTGRES_PUBLIC_PORT").parse().ok()
    };
    Ok(all_projects(h)?
        .into_iter()
        .map(|p| DatabaseRow {
            bytes: if state == "healthy" {
                database_size(h, &p.database)
            } else {
                None
            },
            project: p.name.clone(),
            engine: Engine::Postgresql,
            name: p.database.clone(),
            prefix: String::new(),
            user: p.username.clone(),
            databases: 1,
            state: state.clone(),
            memory_mb: None,
            cache: false,
            port,
            sources: sources.clone(),
        })
        .collect())
}

/// `pg_project_databases NAME`: its own database first, then every other one its roles own.
fn project_databases(h: &dyn Host, p: &PgProject, all: &[PgProject]) -> io::Result<Vec<String>> {
    let others: Vec<String> = all
        .iter()
        .filter(|o| o.name != p.name)
        .map(|o| o.username.clone())
        .collect();
    Ok(
        postgresql::query(h, "postgres", &project_databases_sql(p, &others))?
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

/// `all_json` for PostgreSQL: every database, with the project it belongs to.
pub fn all(h: &dyn Host, c: &Config) -> io::Result<Vec<AnyDatabase>> {
    if !c.postgres_enabled() || docker::health(h, PG_CONTAINER) != "healthy" {
        return Ok(Vec::new());
    }
    let projects = all_projects(h)?;
    let mut owned = Vec::new();
    for p in &projects {
        owned.push((p.clone(), project_databases(h, p, &projects)?));
    }
    let sizes: Vec<(String, u64)> = postgresql::query(
        h,
        "postgres",
        "SELECT datname, pg_database_size(oid) FROM pg_database WHERE NOT datistemplate AND datallowconn AND datname <> 'postgres' ORDER BY 1",
    )?
    .lines()
    .filter_map(|l| l.split_once('\t'))
    .map(|(db, bytes)| (db.to_owned(), bytes.trim().parse().unwrap_or(0)))
    .collect();
    Ok(pg_owners(&owned, &sizes))
}

/// `show NAME postgresql`: the connection settings. They hold the password.
pub fn show(h: &dyn Host, name: &str) -> io::Result<Value> {
    let (p, _) = load(h, name)?;
    let env = h.read_file(&format!("{}/connection.env", project_dir(name)))?;
    let values: Vec<Value> = connection_values(&env)
        .into_iter()
        .map(|(k, v)| json!({"key": k, "value": v}))
        .collect();
    Ok(json!({
        "project": p.name,
        "engine": Engine::Postgresql,
        "database": p.database,
        "user": p.username,
        "extensions": p.extensions,
        "connections": p.connections,
        "env": env,
        "values": values,
        "ca": h.read_file(CA_HOST_PATH).unwrap_or_default(),
    }))
}

/// One run of `pg_test_project`: a client container on the `databases` network connects as an application would.
struct SelfTest<'a> {
    h: &'a dyn Host,
    log: &'a dyn Sink,
    project: &'a PgProject,
    password: &'a str,
    client: String,
}

impl SelfTest<'_> {
    /// `_pgt USER PASSWORD DATABASE SSLMODE < SQL`: the password in an env file, never on a command line.
    fn pgt(
        &self,
        user: &str,
        password: &str,
        database: &str,
        sslmode: &str,
        sql: &str,
    ) -> io::Result<Output> {
        let env = docker::EnvFile::new(self.h, &[("PGPASSWORD", password)])?;
        self.h.run(
            "docker",
            &[
                "exec",
                "-i",
                "--env-file",
                env.path(),
                &self.client,
                "psql",
                &format!(
                    "host={PG_CONTAINER} port={PG_PORT} user={user} dbname={database} sslmode={sslmode} sslrootcert=/ca.pem connect_timeout=8"
                ),
                "-X",
                "-A",
                "-t",
                "-q",
                "-v",
                "ON_ERROR_STOP=1",
            ],
            Some(sql.as_bytes()),
        )
    }

    fn ok(
        &self,
        user: &str,
        password: &str,
        database: &str,
        sql: &str,
        failure: &str,
    ) -> io::Result<String> {
        let out = self.pgt(user, password, database, "verify-full", sql)?;
        if out.ok() {
            Ok(out.stdout)
        } else {
            Err(io::Error::other(format!(
                "{failure}: {}",
                last_line(&format!("{}{}", out.stdout, out.stderr))
            )))
        }
    }

    /// `_pgt_denied`: must fail with exactly that error. A network problem never looks like a passed check.
    #[allow(clippy::too_many_arguments)]
    fn denied(
        &self,
        what: &str,
        expected: &[&str],
        user: &str,
        password: &str,
        database: &str,
        sslmode: &str,
        sql: &str,
    ) -> io::Result<()> {
        let out = self.pgt(user, password, database, sslmode, sql)?;
        if out.ok() {
            return Err(io::Error::other(format!(
                "security check failed, this was allowed: {what}"
            )));
        }
        let text = format!("{}{}", out.stdout, out.stderr);
        if !is_denial(&text, expected) {
            return Err(io::Error::other(format!(
                "security check inconclusive: {what}: {}",
                text.lines().rev().take(2).collect::<Vec<_>>().join(" ")
            )));
        }
        self.log.ok(&format!("denied: {what}"))
    }

    fn run(&self, id: &str, sub: &str, subpw: &str, others: &[PgProject]) -> io::Result<()> {
        let p = self.project;
        let (u, d, pw) = (p.username.as_str(), p.database.as_str(), self.password);
        let out = self.ok(
            u,
            pw,
            d,
            &format!(
                "CREATE TABLE selftest_{id} (id int PRIMARY KEY, name text NOT NULL);\n\
                 INSERT INTO selftest_{id} VALUES (1, 'ok');\n\
                 UPDATE selftest_{id} SET name = 'x';\n\
                 DROP TABLE selftest_{id};\n\
                 SELECT 'tls=' || ssl || ' ' || version FROM pg_stat_ssl WHERE pid = pg_backend_pid();"
            ),
            "the role cannot use its database",
        )?;
        let out = out.trim();
        let Some(version) = tls_version(out) else {
            return Err(io::Error::other(format!(
                "the connection is not encrypted: {out}"
            )));
        };
        self.log
            .ok(&format!("own database over verified TLS ({version})"))?;
        self.ok(
            u,
            pw,
            d,
            &format!(
                "CREATE ROLE {sub} LOGIN PASSWORD '{subpw}';\nGRANT CONNECT ON DATABASE \"{d}\" TO {sub};"
            ),
            "the role cannot create a role of its own",
        )?;
        let me = self.ok(
            sub,
            subpw,
            d,
            "SELECT current_user",
            "the role that the project created cannot connect to the project database",
        )?;
        if me.trim() != sub {
            return Err(io::Error::other(
                "the role that the project created cannot connect to the project database",
            ));
        }
        self.log
            .ok("role of its own with access to the project database")?;
        let deny = |what: &str,
                    expected: &[&str],
                    user: &str,
                    password: &str,
                    database: &str,
                    sslmode: &str,
                    sql: &str| {
            self.denied(what, expected, user, password, database, sslmode, sql)
        };
        let wrong = format!("wrong{id}");
        deny(
            "connection without TLS",
            &["pg_hba.conf rejects connection", "no encryption"],
            u,
            pw,
            d,
            "disable",
            "SELECT 1",
        )?;
        deny(
            "wrong password",
            &["password authentication failed"],
            u,
            &wrong,
            d,
            "verify-full",
            "SELECT 1",
        )?;
        deny(
            "superuser over the network",
            &["pg_hba.conf rejects connection", "user \"postgres\""],
            "postgres",
            &wrong,
            "postgres",
            "verify-full",
            "SELECT 1",
        )?;
        deny(
            "database postgres",
            &["permission denied for database \"postgres\""],
            u,
            pw,
            "postgres",
            "verify-full",
            "SELECT 1",
        )?;
        deny(
            "database template1",
            &["permission denied for database \"template1\""],
            u,
            pw,
            "template1",
            "verify-full",
            "SELECT 1",
        )?;
        deny(
            "CREATE DATABASE",
            &["permission denied to create database"],
            u,
            pw,
            d,
            "verify-full",
            &format!("CREATE DATABASE selftest_{id}"),
        )?;
        deny(
            "superuser role",
            &["permission denied to create role"],
            u,
            pw,
            d,
            "verify-full",
            &format!("CREATE ROLE st_su_{id} SUPERUSER"),
        )?;
        deny(
            "membership in pg_read_server_files",
            &["permission denied to grant role"],
            u,
            pw,
            d,
            "verify-full",
            &format!("GRANT pg_read_server_files TO \"{u}\""),
        )?;
        deny(
            "pg_read_file",
            &["permission denied for function pg_read_file"],
            u,
            pw,
            d,
            "verify-full",
            "SELECT pg_read_file('/etc/passwd')",
        )?;
        deny(
            "COPY TO PROGRAM",
            &["COPY to or from an external program"],
            u,
            pw,
            d,
            "verify-full",
            "COPY (SELECT 1) TO PROGRAM 'id'",
        )?;
        deny(
            "own role created: database postgres",
            &["permission denied for database \"postgres\""],
            sub,
            subpw,
            "postgres",
            "verify-full",
            "SELECT 1",
        )?;
        deny(
            "own role created: CREATE ROLE",
            &["permission denied to create role"],
            sub,
            subpw,
            d,
            "verify-full",
            &format!("CREATE ROLE st_x_{id}"),
        )?;
        for other in others.iter().filter(|o| o.name != p.name) {
            let (on, od, ou) = (&other.name, &other.database, &other.username);
            let no_db = format!("permission denied for database \"{od}\"");
            deny(
                &format!("database of project {on}"),
                &[&no_db],
                u,
                pw,
                od,
                "verify-full",
                "SELECT 1",
            )?;
            deny(
                &format!("own role created: database of project {on}"),
                &[&no_db],
                sub,
                subpw,
                od,
                "verify-full",
                "SELECT 1",
            )?;
            deny(
                &format!("password of project {on}"),
                &["permission denied to alter role"],
                u,
                pw,
                d,
                "verify-full",
                &format!("ALTER ROLE \"{ou}\" PASSWORD 'x{id}'"),
            )?;
            deny(
                &format!("role of project {on}"),
                &["permission denied to drop role"],
                u,
                pw,
                d,
                "verify-full",
                &format!("DROP ROLE \"{ou}\""),
            )?;
        }
        Ok(())
    }

    fn cleanup(&self, id: &str, sub: &str) {
        let h = self.h;
        let _ = h.run("docker", &["rm", "-f", &self.client], None);
        let d = &self.project.database;
        let _ = postgresql::query(h, d, &format!("DROP TABLE IF EXISTS public.selftest_{id}"));
        let _ = postgresql::query(h, d, &format!("DROP OWNED BY {sub}"));
        let _ = postgresql::query(h, "postgres", &format!("DROP ROLE IF EXISTS {sub}"));
    }
}

/// Whether a refusal carries every expected part of its error.
pub fn is_denial(text: &str, expected: &[&str]) -> bool {
    expected.iter().all(|part| text.contains(part))
}

fn last_line(text: &str) -> String {
    text.trim().lines().last().unwrap_or_default().to_owned()
}

/// `pg_test_project NAME`: proves what the project's role may and may not do. Whatever it creates is removed again,
/// also when a check fails.
pub fn test(h: &dyn Host, log: &dyn Sink, c: &Config, name: &str) -> io::Result<()> {
    let (project, password) = load(h, name)?;
    require(h, c)?;
    if !h.exists(CA_HOST_PATH) {
        return Err(io::Error::other(format!("{CA_HOST_PATH} is missing")));
    }
    let others = all_projects(h)?;
    let id = mysql::random_hex(h, 4)?;
    let sub = format!("st_{id}");
    let subpw = mysql::random_hex(h, 24)?;
    let test = SelfTest {
        h,
        log,
        project: &project,
        password: &password.0,
        client: format!("coolify-dbhost-pgtest-{id}"),
    };
    let started = h.run(
        "docker",
        &[
            "run",
            "-d",
            "--rm",
            "--name",
            &test.client,
            "--network",
            NETWORK,
            "--user",
            "999:999",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--log-driver",
            "none",
            "-v",
            &format!("{CA_HOST_PATH}:/ca.pem:ro"),
            "--entrypoint",
            "sleep",
            &postgresql::image(c),
            "600",
        ],
        None,
    )?;
    let result = if started.ok() {
        test.run(&id, &sub, &subpw, &others)
    } else {
        Err(io::Error::other("the test client could not be started"))
    };
    test.cleanup(&id, &sub);
    result?;
    log.ok(&format!("{name}: postgresql passed"))
}

/// The TLS version in the answer of the self-test's last query, or `None` when the connection is not encrypted. A
/// boolean concatenated to text is `true` (`t` is only psql's display of a boolean column).
fn tls_version(out: &str) -> Option<&str> {
    out.strip_prefix("tls=true ")
        .or_else(|| out.strip_prefix("tls=t "))
        .filter(|v| !v.is_empty())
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
    const QUERY: &str = "docker exec -e PGOPTIONS=-c search_path=pg_catalog,pg_temp -u postgres managed-postgresql psql";

    #[test]
    fn denials_need_every_part_of_the_error() {
        assert!(is_denial(
            "psql: error: connection to server failed: FATAL:  pg_hba.conf rejects connection for host \"172.18.0.4\", user \"shop\", database \"shop\", no encryption",
            &["pg_hba.conf rejects connection", "no encryption"]
        ));
        assert!(!is_denial(
            "psql: error: could not translate host name \"managed-postgresql\"",
            &["permission denied for database \"postgres\""]
        ));
    }

    #[test]
    fn creating_a_project_writes_the_registry_and_applies_it() {
        let h = Fake::default();
        h.answer(HEALTH, 0, "healthy\n")
            .answer("openssl rand -hex 24", 0, &format!("{}\n", "ab".repeat(24)))
            .answer(&format!("{QUERY} -X -q -A -t -F \t -v ON_ERROR_STOP=1 -d postgres -c SHOW max_connections"), 0, "100\n");
        let log = Lines::default();
        let wanted = PgProject::new("shop", &["vector".into()], Some(20)).unwrap();
        create(&h, &log, &config(""), &wanted).unwrap();
        let dir = format!("{PG_PROJECTS}/shop");
        assert_eq!(
            h.content(&format!("{dir}/project.conf")).unwrap(),
            "DATABASE=shop\nUSERNAME=shop\nEXTENSIONS=vector\nCONNECTIONS=20\n"
        );
        assert_eq!(h.mode(&format!("{dir}/password")), Some(0o400));
        let env = h.content(&format!("{dir}/connection.env")).unwrap();
        assert!(env.contains(&format!("PGPASSWORD={}\n", "ab".repeat(24))));
        let sql = h
            .stdin
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| c.starts_with("docker exec -i -e PGOPTIONS=-c search_path=pg_catalog,pg_temp -u postgres managed-postgresql psql"))
            .map(|(_, s)| s.clone())
            .collect::<Vec<_>>()
            .join("");
        // A new project's role and database are created, never taken over.
        assert!(sql.contains(&format!(
            "CREATE ROLE \"shop\" WITH LOGIN NOSUPERUSER NOCREATEDB CREATEROLE NOREPLICATION NOBYPASSRLS INHERIT CONNECTION LIMIT 20 PASSWORD '{}';",
            "ab".repeat(24)
        )));
        assert!(sql.contains("CREATE DATABASE \"shop\" OWNER \"shop\";"));
        assert!(!sql.contains("gexec"));
        assert!(h.content(&format!("{dir}/.applied")).is_some());
        assert!(sql.contains("CREATE EXTENSION IF NOT EXISTS \"vector\" SCHEMA public;"));
        assert!(log.text().contains(
            "shop: PostgreSQL database shop, role shop, extensions vector, at most 20 connections"
        ));
        // No password on any command line.
        assert!(
            h.calls
                .lock()
                .unwrap()
                .iter()
                .all(|c| !c.contains(&"ab".repeat(24)))
        );
    }

    #[test]
    fn a_role_another_project_created_meanwhile_stops_the_creation_and_is_not_taken_over() {
        let h = Fake::default();
        // The check finds no role; then another project's role creates one of the name before the agent does.
        h.answer(HEALTH, 0, "healthy\n")
            .answer("openssl rand -hex 24", 0, &format!("{}\n", "ab".repeat(24)))
            .answer_stdin(
                "CREATE ROLE \"blog\"",
                3,
                "",
                "ERROR:  role \"blog\" already exists",
            );
        let wanted = PgProject::new("blog", &[], None).unwrap();
        let err = create(&h, &Lines::default(), &config(""), &wanted).unwrap_err();
        assert!(
            err.to_string()
                .contains("the role blog could not be created, so the project was not created")
                && err.to_string().contains("role \"blog\" already exists"),
            "{err}"
        );
        // Nothing went on: no database for the role, no password, and no registry entry that a later run of the
        // component would apply to the role it does not own.
        let sql: Vec<String> = h
            .stdin
            .lock()
            .unwrap()
            .iter()
            .map(|(_, s)| s.clone())
            .collect();
        assert_eq!(sql.len(), 1, "{sql:?}");
        assert!(!sql[0].contains("NOT EXISTS"));
        let dir = format!("{PG_PROJECTS}/blog");
        assert!(!exists(&h, "blog"));
        assert!(h.ran(&format!("rm -rf -- {dir}")));
        assert!(h.content(&format!("{dir}/connection.env")).is_none());
    }

    #[test]
    fn a_limit_above_max_connections_and_a_stray_database_are_refused() {
        let h = Fake::default();
        h.answer(HEALTH, 0, "healthy\n").answer(
            &format!(
                "{QUERY} -X -q -A -t -F \t -v ON_ERROR_STOP=1 -d postgres -c SHOW max_connections"
            ),
            0,
            "100\n",
        );
        let wanted = PgProject::new("shop", &[], Some(200)).unwrap();
        let err = create(&h, &Lines::default(), &config(""), &wanted).unwrap_err();
        assert!(err.to_string().contains("from 1 to 100 (max_connections)"));
        let h = Fake::default();
        h.answer(HEALTH, 0, "healthy\n").answer(
            &format!("{QUERY} -X -q -A -t -F \t -v ON_ERROR_STOP=1 -d postgres -c SELECT 1 FROM pg_database"),
            0,
            "1\n",
        );
        let wanted = PgProject::new("shop", &[], None).unwrap();
        let err = create(&h, &Lines::default(), &config(""), &wanted).unwrap_err();
        assert!(
            err.to_string()
                .contains("already exists and belongs to no project")
        );
        let off = create(
            &Fake::default(),
            &Lines::default(),
            &config("MANAGED_POSTGRES_ENABLED=false\n"),
            &wanted,
        );
        assert!(
            off.unwrap_err()
                .to_string()
                .contains("MANAGED_POSTGRES_ENABLED=false")
        );
    }

    #[test]
    fn removing_a_project_drops_its_databases_then_its_roles_and_keeps_other_projects() {
        let h = Fake::default();
        for (name, pw) in [("shop", "cd"), ("blog", "ef")] {
            let dir = format!("{PG_PROJECTS}/{name}");
            h.file(
                &format!("{dir}/project.conf"),
                &format!("DATABASE={name}\nUSERNAME={name}\nEXTENSIONS=\nCONNECTIONS=\n"),
            )
            .file(&format!("{dir}/password"), &pw.repeat(24));
        }
        let q = |sql: &str| {
            format!("{QUERY} -X -q -A -t -F \t -v ON_ERROR_STOP=1 -d postgres -c {sql}")
        };
        h.answer(HEALTH, 0, "healthy\n")
            .answer(
                &format!("find {PG_PROJECTS}"),
                0,
                &format!("{PG_PROJECTS}/blog\n{PG_PROJECTS}/shop\n"),
            )
            .answer(
                &q("SELECT datname FROM pg_database WHERE datname = 'shop'"),
                0,
                "shop\nshop_copy\n",
            )
            .answer(
                &q("SELECT datname FROM pg_database WHERE datallowconn"),
                0,
                "blog\npostgres\n",
            );
        let log = Lines::default();
        remove(&h, &log, &config(""), "shop").unwrap();
        let calls = h.calls.lock().unwrap().clone();
        let terminate = calls
            .iter()
            .position(|c| c.contains("pg_terminate_backend"))
            .unwrap();
        let first_drop = calls
            .iter()
            .position(|c| c.ends_with("DROP DATABASE IF EXISTS \"shop\" WITH (FORCE)"))
            .unwrap();
        assert!(terminate < first_drop);
        assert!(
            calls
                .iter()
                .any(|c| c.ends_with("DROP DATABASE IF EXISTS \"shop_copy\" WITH (FORCE)"))
        );
        // The other project's role is never one of the roles dropped.
        assert!(calls[terminate].contains("rolname NOT IN ('','blog')"));
        let stdin = h.stdin.lock().unwrap().clone();
        let owned: Vec<&(String, String)> = stdin
            .iter()
            .filter(|(_, s)| s.starts_with("SELECT 'DROP OWNED BY '"))
            .collect();
        assert_eq!(owned.len(), 2);
        assert!(owned[0].0.ends_with("-d blog"));
        let roles = stdin
            .iter()
            .find(|(_, s)| s.starts_with("SELECT 'DROP ROLE '"))
            .unwrap();
        assert!(
            roles
                .1
                .contains("ORDER BY rolname = 'shop', rolname \\gexec\n")
        );
        assert!(h.ran(&format!("rm -rf -- {PG_PROJECTS}/shop")));
        assert!(log.text().contains(
            "shop: PostgreSQL database(s) shop shop_copy and the roles of the project removed"
        ));
    }

    #[test]
    fn rows_list_the_projects_with_the_public_port() {
        let h = Fake::default();
        let dir = format!("{PG_PROJECTS}/shop");
        h.file(
            &format!("{dir}/project.conf"),
            "DATABASE=shop\nUSERNAME=shop\nEXTENSIONS=\nCONNECTIONS=\n",
        )
        .file(&format!("{dir}/password"), &"cd".repeat(24))
        .answer(HEALTH, 0, "healthy\n")
        .answer(&format!("find {PG_PROJECTS}"), 0, &format!("{dir}\n"))
        .answer(QUERY, 0, "4096\n");
        let rows = rows(&h, &config("POSTGRES_TRUSTED_SOURCES=203.0.113.7\n")).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].bytes, Some(4096));
        assert_eq!(rows[0].port, Some(25061));
        assert_eq!(rows[0].engine, Engine::Postgresql);
    }

    #[test]
    fn the_tls_check_reads_the_version_of_an_encrypted_connection_only() {
        assert_eq!(tls_version("tls=true TLSv1.3"), Some("TLSv1.3"));
        assert_eq!(tls_version("tls=t TLSv1.3"), Some("TLSv1.3"));
        assert_eq!(tls_version("tls=false "), None);
        assert_eq!(tls_version("tls=f"), None);
        assert_eq!(tls_version(""), None);
    }
}
