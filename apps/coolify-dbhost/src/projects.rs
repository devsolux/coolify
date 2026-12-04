//! The databases of projects on the managed MySQL: database-deployer's `bin/db-project.sh` and `lib/mysql.sh`.
//!
//! The registry is `coolify_dbhost::projects::MYSQL_PROJECTS`; the rules (names, SQL, `connection.env`, conflicts)
//! are in `coolify_dbhost::projects`, so coolify-rs checks a new project with the same code. What runs here reads
//! the registry, talks to the server and proves what an account may and may not do.

use std::cell::RefCell;
use std::io;

use coolify_dbhost::config::{Config, valid_project_name};
use coolify_dbhost::paths::{CA_HOST_PATH, CLUSTER_ID_FILE, NETWORK};
use coolify_dbhost::projects::{
    AnyDatabase, DatabaseRow, Engine, MYSQL_CONTAINER, MYSQL_DENIALS, MYSQL_PROJECTS, MysqlProject,
    MysqlType, applied_input, connection_values, mysql_conflicts, mysql_owners, sql_ident,
    sql_quote, valid_password,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::host::{Host, Output};
use crate::log::Sink;
use crate::{docker, mysql};

/// The registry's directory, created by the MySQL module.
pub fn mysql_dir() -> String {
    MYSQL_PROJECTS.to_owned()
}

fn project_dir(name: &str) -> String {
    format!("{MYSQL_PROJECTS}/{name}")
}

/// `project_names`: every directory of the registry with a `project.conf`, sorted.
pub fn mysql_names(h: &dyn Host) -> Vec<String> {
    let out = h
        .run(
            "find",
            &[
                MYSQL_PROJECTS,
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

/// `project_exists`.
pub fn mysql_exists(h: &dyn Host, name: &str) -> bool {
    valid_project_name(name) && h.exists(&format!("{}/project.conf", project_dir(name)))
}

/// `load_project`: the entry and its password. A damaged one is an error that names it.
pub fn load(h: &dyn Host, name: &str) -> io::Result<(MysqlProject, Secret)> {
    if !mysql_exists(h, name) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("unknown project '{name}'"),
        ));
    }
    let dir = project_dir(name);
    let conf = h.read_file(&format!("{dir}/project.conf"))?;
    let project = MysqlProject::parse(name, &conf).map_err(io::Error::other)?;
    let password = h
        .read_file(&format!("{dir}/password"))
        .map(|p| p.trim().to_owned())
        .unwrap_or_default();
    if !valid_password(&password) {
        return Err(io::Error::other(format!(
            "the registry entry of project '{name}' is damaged"
        )));
    }
    Ok((project, Secret(password)))
}

/// A project's password. Its `Debug` does not show it.
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// Removes the registry entry `dir` of a project whose creation stopped before the server held anything of it, so that
/// no later run of the component creates or takes over what the creation refused. `project.conf` goes first: without
/// it the project does not exist, even if the directory stays.
pub(crate) fn forget(h: &dyn Host, dir: &str) -> io::Result<()> {
    h.remove_file(&format!("{dir}/project.conf"))?;
    h.must("rm", &["-rf", "--", dir]).map(|_| ())
}

fn all_projects(h: &dyn Host) -> io::Result<Vec<MysqlProject>> {
    mysql_names(h)
        .iter()
        .map(|n| load(h, n).map(|(p, _)| p))
        .collect()
}

/// The accounts of every registered project: with the system accounts, those the agent recreates by itself
/// (`managed_accounts_sql`).
pub fn mysql_accounts(h: &dyn Host) -> io::Result<Vec<String>> {
    Ok(all_projects(h)?.into_iter().map(|p| p.username).collect())
}

/// `project_databases`: the databases of a project.
pub fn mysql_databases(h: &dyn Host, p: &MysqlProject) -> io::Result<Vec<String>> {
    Ok(mysql::user_databases(h)?
        .into_iter()
        .filter(|db| p.owns(db))
        .collect())
}

/// `db-project delete NAME mysql`: the project's accounts, the rights of the definer and its registry entry; with
/// `drop`, its databases first. The caller made the safety copy.
pub fn delete_mysql(h: &dyn Host, c: &Config, name: &str, drop: bool) -> io::Result<()> {
    let (p, _) = load(h, name)?;
    require(h, c)?;
    if drop {
        for db in mysql_databases(h, &p)? {
            mysql::root(h, &format!("DROP DATABASE IF EXISTS {}", sql_ident(&db)))?;
        }
    }
    let created: Vec<String> = mysql::root(
        h,
        &format!(
            "SELECT account FROM managed.accounts WHERE project = {}",
            sql_quote(&p.name)
        ),
    )?
    .lines()
    .map(|l| l.trim().to_owned())
    .filter(|l| !l.is_empty())
    .collect();
    mysql::root(h, &p.drop_sql(&created))?;
    h.must("rm", &["-rf", "--", &project_dir(name)])?;
    Ok(())
}

/// `require_mysql`: on, and its container healthy.
pub fn require(h: &dyn Host, c: &Config) -> io::Result<()> {
    if !c.mysql_enabled() {
        return Err(io::Error::other(
            "the managed MySQL is off (MANAGED_MYSQL_ENABLED=false)",
        ));
    }
    let state = docker::health(h, MYSQL_CONTAINER);
    if state != "healthy" {
        return Err(io::Error::other(format!(
            "{MYSQL_CONTAINER} is not healthy ({state})"
        )));
    }
    Ok(())
}

fn fingerprint(username: &str, password: &str) -> String {
    hex::encode(Sha256::digest(applied_input(username, password).as_bytes()))
}

fn cluster_id(h: &dyn Host) -> String {
    h.read_file(CLUSTER_ID_FILE)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// `apply_project NAME`: idempotent; the password is set only when it changed.
fn apply_project(
    h: &dyn Host,
    c: &Config,
    project: &MysqlProject,
    password: &Secret,
    accounts: &[String],
) -> io::Result<()> {
    let dir = project_dir(&project.name);
    let state = format!("{dir}/.applied");
    let wanted = fingerprint(&project.username, &password.0);
    let applied = h
        .read_file(&state)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let sql = project.sql(&password.0, applied != wanted, accounts);
    mysql::root(h, &sql)?;
    h.write_file(&state, format!("{wanted}\n").as_bytes(), 0o600)?;
    h.write_if_changed(
        &format!("{dir}/connection.env"),
        0o600,
        &project.connection_env(&password.0, c, &cluster_id(h)),
    )?;
    Ok(())
}

/// `apply mysql`: brings every project to its declared state, while the server is healthy.
pub fn apply_mysql(h: &dyn Host, c: &Config) -> io::Result<()> {
    if !c.mysql_enabled() || docker::health(h, MYSQL_CONTAINER) != "healthy" {
        return Ok(());
    }
    let projects = all_projects(h)?;
    let accounts: Vec<String> = projects.iter().map(|p| p.username.clone()).collect();
    for p in &projects {
        let (_, password) = load(h, &p.name)?;
        apply_project(h, c, p, &password, &accounts)?;
    }
    Ok(())
}

/// `create_mysql NAME PREFIX`.
pub fn create_mysql(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    name: &str,
    prefix: &str,
) -> io::Result<()> {
    if mysql_exists(h, name) {
        log.info(&format!("{name}: the MySQL database exists already"))?;
        return Ok(());
    }
    let project = MysqlProject::new(name, prefix).map_err(io::Error::other)?;
    require(h, c)?;
    let projects = all_projects(h)?;
    mysql_conflicts(
        &project.database,
        &project.prefix,
        &projects,
        &mysql::user_databases(h)?,
    )
    .map_err(io::Error::other)?;
    // The name is checked: lower-case letters, digits and underscores.
    let taken = mysql::root(
        h,
        &format!(
            "SELECT 1 FROM mysql.user WHERE User = {}",
            sql_quote(&project.username)
        ),
    )?;
    if !taken.trim().is_empty() {
        return Err(io::Error::other(format!(
            "the account {} already exists",
            project.username
        )));
    }
    claimed(h, &project)?;
    let dir = project_dir(name);
    h.must("install", &["-d", "-m", "0700", &dir])?;
    mysql::ensure_secret(h, log, &format!("{dir}/password"), 24, 0o400, "root:root")?;
    h.write_if_changed(&format!("{dir}/project.conf"), 0o600, &project.render())?;
    let (project, password) = load(h, name)?;
    // The checks above are not the last word: another project may create an account of this name in the meantime.
    // Creating the account fails then, and once it exists another project's claim on the name means it is not this
    // project's alone; either way it is not taken over, and the registry entry goes with it.
    if let Err(e) = mysql::root(h, &project.create_account_sql(&password.0)) {
        forget(h, &dir)?;
        return Err(io::Error::other(format!(
            "the account {} could not be created, so the project was not created: {e}",
            project.username
        )));
    }
    if let Err(e) = claimed(h, &project) {
        mysql::root(
            h,
            &format!(
                "SET SESSION sql_log_bin = 0;\nDROP USER IF EXISTS {}@'%';\n",
                sql_quote(&project.username)
            ),
        )?;
        forget(h, &dir)?;
        return Err(e);
    }
    let mut accounts: Vec<String> = projects.iter().map(|p| p.username.clone()).collect();
    accounts.push(project.username.clone());
    apply_project(h, c, &project, &password, &accounts)?;
    log.ok(&format!(
        "{name}: MySQL database {}, account {}{}",
        project.database,
        project.username,
        if project.prefix.is_empty() {
            String::new()
        } else {
            format!(", may create {}*", project.prefix)
        }
    ))?;
    Ok(())
}

/// Refuses a project's account name that `managed.accounts` gives to another project.
fn claimed(h: &dyn Host, p: &MysqlProject) -> io::Result<()> {
    let owners = mysql::root(h, &p.claims_sql())?;
    match owners.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(owner) => Err(io::Error::other(format!(
            "the account name {} belongs to the project {owner}",
            p.username
        ))),
        None => Ok(()),
    }
}

/// `rotate_mysql NAME`: a new password, set at once.
pub fn rotate_mysql(h: &dyn Host, log: &dyn Sink, c: &Config, name: &str) -> io::Result<()> {
    let (project, _) = load(h, name)?;
    require(h, c)?;
    let file = format!("{}/password", project_dir(name));
    let fresh = mysql::random_hex(h, 24)?;
    h.write_file(&file, fresh.as_bytes(), 0o400)?;
    let (project, password) = load(h, &project.name)?;
    let accounts: Vec<String> = all_projects(h)?
        .iter()
        .map(|p| p.username.clone())
        .collect();
    apply_project(h, c, &project, &password, &accounts)?;
    log.ok(&format!(
        "{name}: mysql has a new password; update the application with the new connection settings"
    ))?;
    Ok(())
}

/// Every database of the server with its size, the system schemas left out.
fn sizes(h: &dyn Host) -> io::Result<Vec<(String, u64)>> {
    let out = mysql::root(
        h,
        "SELECT s.schema_name, COALESCE(SUM(t.data_length + t.index_length), 0) FROM information_schema.schemata s \
         LEFT JOIN information_schema.tables t ON t.table_schema = s.schema_name \
         WHERE s.schema_name NOT IN ('information_schema', 'performance_schema', 'sys', 'mysql', 'managed') GROUP BY s.schema_name ORDER BY 1",
    )?;
    Ok(out
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(db, bytes)| (db.to_owned(), bytes.trim().parse().unwrap_or(0)))
        .collect())
}

/// `mysql_list_json`: one row per project.
pub fn mysql_rows(h: &dyn Host, c: &Config) -> io::Result<Vec<DatabaseRow>> {
    let state = docker::health(h, MYSQL_CONTAINER);
    let sizes = if state == "healthy" {
        sizes(h)?
    } else {
        Vec::new()
    };
    let sources: Vec<String> = c
        .words("MYSQL_TRUSTED_SOURCES")
        .into_iter()
        .map(str::to_owned)
        .collect();
    let port = if sources.is_empty() {
        None
    } else {
        c.get("MYSQL_PUBLIC_PORT").parse().ok()
    };
    Ok(all_projects(h)?
        .into_iter()
        .map(|p| {
            let owned: Vec<&(String, u64)> = sizes.iter().filter(|(db, _)| p.owns(db)).collect();
            DatabaseRow {
                project: p.name.clone(),
                engine: Engine::Mysql,
                name: p.database.clone(),
                prefix: p.prefix.clone(),
                user: p.username.clone(),
                databases: u64::try_from(owned.len()).unwrap_or(u64::MAX),
                bytes: (state == "healthy").then(|| owned.iter().map(|(_, b)| b).sum()),
                state: state.clone(),
                memory_mb: None,
                cache: false,
                port,
                sources: sources.clone(),
            }
        })
        .collect())
}

/// `all_json` for MySQL: every database, with the project it belongs to.
pub fn mysql_all(h: &dyn Host, c: &Config) -> io::Result<Vec<AnyDatabase>> {
    if !c.mysql_enabled() || docker::health(h, MYSQL_CONTAINER) != "healthy" {
        return Ok(Vec::new());
    }
    Ok(mysql_owners(&all_projects(h)?, &sizes(h)?))
}

/// `show NAME mysql`: the connection settings. They hold the password: the answer is never logged or stored.
pub fn mysql_show(h: &dyn Host, name: &str) -> io::Result<Value> {
    let (project, _) = load(h, name)?;
    let env = h.read_file(&format!("{}/connection.env", project_dir(name)))?;
    let values: Vec<Value> = connection_values(&env)
        .into_iter()
        .map(|(k, v)| json!({"key": k, "value": v}))
        .collect();
    Ok(json!({
        "project": project.name,
        "engine": Engine::Mysql,
        "type": project.kind,
        "database": project.database,
        "user": project.username,
        "prefix": project.prefix,
        "env": env,
        "values": values,
        "ca": h.read_file(CA_HOST_PATH).unwrap_or_default(),
    }))
}

/// `as_user USER PASSWORD SSL_MODE [DATABASE] < sql`: over the network with the server's image, as an application
/// connects. The password goes in an env file, never on a command line.
fn as_user(
    h: &dyn Host,
    user: &str,
    password: &str,
    ssl_mode: &str,
    database: Option<&str>,
    sql: &str,
) -> io::Result<Output> {
    let env = docker::EnvFile::new(h, &[("MYSQL_PWD", password)])?;
    let mut args = client_argv(env.path(), user, ssl_mode);
    args.extend(["-N".to_owned(), "-B".to_owned()]);
    if let Some(db) = database {
        args.push(db.to_owned());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    h.run("docker", &args, Some(sql.as_bytes()))
}

/// The `docker` arguments of a MySQL client that signs in as `user` over the network with the server's image, as an
/// application does; the password is `MYSQL_PWD` in the env file `env`. Options for `mysql` go after these.
pub fn client_argv(env: &str, user: &str, ssl_mode: &str) -> Vec<String> {
    [
        "run",
        "--rm",
        "-i",
        "--log-driver",
        "none",
        "--network",
        NETWORK,
        "-v",
        &format!("{CA_HOST_PATH}:/ca.pem:ro"),
        "--env-file",
        env,
        mysql::IMAGE,
        "mysql",
        &format!("--host={MYSQL_CONTAINER}"),
        &format!("--user={user}"),
        &format!("--ssl-mode={ssl_mode}"),
        "--ssl-ca=/ca.pem",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

/// Whether the output of a refused statement is a denial: only a privilege or transport error counts.
pub fn is_denial(text: &str) -> bool {
    MYSQL_DENIALS
        .iter()
        .any(|code| text.contains(&format!("ERROR {code}")))
}

/// What the test leaves behind until it ends: the account and database it created.
#[derive(Default)]
struct Leftovers {
    user: RefCell<Option<String>>,
    database: RefCell<Option<String>>,
}

/// One run of `test_mysql`.
struct SelfTest<'a> {
    h: &'a dyn Host,
    log: &'a dyn Sink,
    project: &'a MysqlProject,
    password: &'a str,
    left: Leftovers,
}

impl SelfTest<'_> {
    fn ok(&self, sql: &str, database: Option<&str>, failure: &str) -> io::Result<String> {
        self.as_project(sql, database)
            .and_then(|o| {
                if o.ok() {
                    Ok(o.stdout)
                } else {
                    Err(io::Error::other(o.reason()))
                }
            })
            .map_err(|e| io::Error::other(format!("{failure}: {e}")))
    }

    fn as_project(&self, sql: &str, database: Option<&str>) -> io::Result<Output> {
        as_user(
            self.h,
            &self.project.username,
            self.password,
            "VERIFY_IDENTITY",
            database,
            sql,
        )
    }

    /// `expect_denied DESCRIPTION USER PASSWORD SSL_MODE SQL`.
    fn denied(
        &self,
        what: &str,
        user: &str,
        password: &str,
        ssl_mode: &str,
        sql: &str,
    ) -> io::Result<()> {
        let out = as_user(self.h, user, password, ssl_mode, None, sql)?;
        if out.ok() {
            return Err(io::Error::other(format!(
                "security check failed, the operation was allowed: {what}"
            )));
        }
        let text = format!("{}{}", out.stdout, out.stderr);
        if !is_denial(&text) {
            return Err(io::Error::other(format!(
                "security check inconclusive: {what}: {}",
                text.trim()
            )));
        }
        self.log.ok(&format!("denied: {what}"))
    }

    fn denied_project(&self, what: &str, sql: &str) -> io::Result<()> {
        self.denied(
            what,
            &self.project.username,
            self.password,
            "VERIFY_IDENTITY",
            sql,
        )
    }

    fn cleanup(&self) {
        if let Some(user) = self.left.user.borrow_mut().take() {
            let _ = mysql::root(
                self.h,
                &format!(
                    "DROP USER IF EXISTS '{user}'@'%'; DELETE FROM managed.accounts WHERE account = '{user}'"
                ),
            );
        }
        if let Some(db) = self.left.database.borrow_mut().take()
            && db != self.project.database
        {
            let _ = mysql::root(
                self.h,
                &format!(
                    "DROP DATABASE IF EXISTS {}",
                    coolify_dbhost::projects::sql_ident(&db)
                ),
            );
        }
    }

    fn run(&self, id: &str, others: &[MysqlProject]) -> io::Result<()> {
        let p = self.project;
        let test_user = format!("st_{id}");
        self.left.user.replace(Some(test_user.clone()));
        self.left.database.replace(Some(p.database.clone()));
        self.ok(
            &format!(
                "CREATE TABLE selftest_{id} (id INT PRIMARY KEY, name VARCHAR(20));\nINSERT INTO selftest_{id} VALUES (1, 'ok');\nDROP TABLE selftest_{id};\n"
            ),
            Some(&p.database),
            "the account cannot use its database",
        )?;
        self.log.ok("own database over verified TLS")?;
        let status = self.ok(
            "SELECT status FROM managed.cluster",
            None,
            "managed.cluster is not readable",
        )?;
        if status.trim() != "online" {
            return Err(io::Error::other("managed.cluster is not readable"));
        }
        self.log.ok("cluster status through managed.cluster")?;

        let mut test_db = p.database.clone();
        if p.kind == MysqlType::Tenants {
            test_db = format!("{}selftest_{id}", p.prefix);
            self.left.database.replace(Some(test_db.clone()));
            self.ok(
                &format!(
                    "CREATE DATABASE `{test_db}`; ALTER DATABASE `{test_db}` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
                ),
                None,
                "the account cannot create a database",
            )?;
            self.log.ok("database with the project prefix")?;
        }
        let out = self.ok(
            &format!("CALL managed.create_account('{test_user}', NULL, '{test_db}', 'data')"),
            None,
            "the account cannot create an account",
        )?;
        let pw = out
            .lines()
            .next()
            .and_then(|l| l.split('\t').nth(1))
            .unwrap_or_default()
            .trim()
            .to_owned();
        self.ok(
            &format!(
                "CREATE TABLE selftest_{id} (id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, name VARCHAR(50) NOT NULL)"
            ),
            Some(&test_db),
            "the schema change failed",
        )?;
        let used = as_user(
            self.h,
            &test_user,
            &pw,
            "VERIFY_IDENTITY",
            Some(&test_db),
            &format!(
                "INSERT INTO selftest_{id} (name) VALUES ('ok'); UPDATE selftest_{id} SET name = 'x'; DELETE FROM selftest_{id}"
            ),
        )?;
        if !used.ok() {
            return Err(io::Error::other("the new account cannot use its database"));
        }
        let grants = as_user(
            self.h,
            &test_user,
            &pw,
            "VERIFY_IDENTITY",
            None,
            "SHOW GRANTS",
        )?;
        if grants.stdout.lines().count() != 2 {
            return Err(io::Error::other("the new account has unexpected rights"));
        }
        self.log.ok("account with data rights")?;
        self.denied(
            "new account changes the schema",
            &test_user,
            &pw,
            "VERIFY_IDENTITY",
            &format!("CREATE TABLE `{test_db}`.x (id INT PRIMARY KEY)"),
        )?;
        self.denied(
            "new account creates an account",
            &test_user,
            &pw,
            "VERIFY_IDENTITY",
            &format!("CALL managed.create_account('st2_{id}', NULL, '{test_db}', 'data')"),
        )?;
        if p.kind == MysqlType::Tenants {
            self.denied(
                "new account reads the central database",
                &test_user,
                &pw,
                "VERIFY_IDENTITY",
                &format!("USE `{}`", p.database),
            )?;
        }
        self.ok(
            &format!(
                "CALL managed.revoke_rights('{test_user}', '{test_db}'); CALL managed.grant_rights('{test_user}', '{test_db}', 'read'); CALL managed.drop_account('{test_user}')"
            ),
            None,
            "the account cannot manage its account",
        )?;
        self.denied(
            "dropped account",
            &test_user,
            &pw,
            "VERIFY_IDENTITY",
            "SELECT 1",
        )?;
        self.ok(
            &format!("DROP TABLE selftest_{id}"),
            Some(&test_db),
            "the test table could not be dropped",
        )?;

        let u = &p.username;
        let d = &p.database;
        self.denied_project(
            "CREATE USER",
            &format!("CREATE USER 'x_{id}'@'%' IDENTIFIED BY 'x'"),
        )?;
        self.denied_project(
            "shadow account of itself",
            &format!("CREATE USER '{u}'@'10.%' IDENTIFIED BY 'x'"),
        )?;
        self.denied_project(
            "database outside the project",
            &format!("CREATE DATABASE other_{id}"),
        )?;
        self.denied_project("global grant", &format!("GRANT SELECT ON *.* TO '{u}'@'%'"))?;
        self.denied_project(
            "change of a system account",
            "ALTER USER 'deployer_backup'@'127.0.0.1' IDENTIFIED BY 'x'",
        )?;
        self.denied_project(
            "system account through the procedure",
            &format!(
                "CALL managed.create_account('deployer_backup', 'xxxxxxxxxxxx', '{d}', 'data')"
            ),
        )?;
        self.denied_project(
            "system database through the procedure",
            &format!("CALL managed.create_account('st_{id}', NULL, 'mysql', 'read')"),
        )?;
        self.denied_project(
            "internal procedure",
            "CALL managed.check_request('a', NULL, @x)",
        )?;
        self.denied(
            "connection without TLS",
            u,
            self.password,
            "DISABLED",
            "SELECT 1",
        )?;
        self.denied_project("account list", "SELECT user FROM mysql.user")?;
        self.denied_project("project list", "SELECT * FROM managed.projects")?;
        for other in others.iter().filter(|o| o.name != p.name) {
            let (on, od, ou) = (&other.name, &other.database, &other.username);
            self.denied_project(&format!("database of project {on}"), &format!("USE `{od}`"))?;
            self.denied_project(
                &format!("rights on project {on}"),
                &format!("CALL managed.create_account('st_{id}', NULL, '{od}', 'read')"),
            )?;
            self.denied_project(
                &format!("password of project {on}"),
                &format!("ALTER USER '{ou}'@'%' IDENTIFIED BY 'x'"),
            )?;
            self.denied_project(
                &format!("account of project {on} through the procedure"),
                &format!("CALL managed.drop_account('{ou}')"),
            )?;
        }
        Ok(())
    }
}

/// `test_mysql NAME`: proves what the project's account may and may not do. Whatever it creates is removed again,
/// also when a check fails.
pub fn test_mysql(h: &dyn Host, log: &dyn Sink, c: &Config, name: &str) -> io::Result<()> {
    let (project, password) = load(h, name)?;
    require(h, c)?;
    let others = all_projects(h)?;
    let id = mysql::random_hex(h, 4)?;
    let test = SelfTest {
        h,
        log,
        project: &project,
        password: &password.0,
        left: Leftovers::default(),
    };
    let result = test.run(&id, &others);
    test.cleanup();
    result?;
    log.ok(&format!("{name}: mysql passed"))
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

    #[test]
    fn denials_are_only_privilege_and_transport_errors() {
        assert!(is_denial(
            "ERROR 1142 (42000) at line 1: CREATE command denied"
        ));
        assert!(is_denial(
            "ERROR 3159 (HY000): Connections using insecure transport are prohibited"
        ));
        assert!(!is_denial(
            "ERROR 2005 (HY000): Unknown MySQL server host 'managed-mysql'"
        ));
        assert!(!is_denial("docker: Error response from daemon"));
    }

    #[test]
    fn creating_a_project_writes_the_registry_and_applies_it() {
        let h = Fake::default();
        h.answer(HEALTH, 0, "healthy\n")
            .answer("openssl rand -hex 24", 0, &format!("{}\n", "ab".repeat(24)))
            .answer(&format!("find {MYSQL_PROJECTS}"), 0, "");
        let log = Lines::default();
        let c = config("");
        create_mysql(&h, &log, &c, "shop", "shop_t_").unwrap();
        let dir = format!("{MYSQL_PROJECTS}/shop");
        assert_eq!(
            h.content(&format!("{dir}/project.conf")).unwrap(),
            "TYPE=tenants\nDATABASE=shop\nUSERNAME=shop_admin\nPREFIX=shop_t_\n"
        );
        assert_eq!(h.mode(&format!("{dir}/password")), Some(0o400));
        let env = h.content(&format!("{dir}/connection.env")).unwrap();
        assert!(env.contains(&format!("DB_PASSWORD={}\n", "ab".repeat(24))));
        assert_eq!(h.mode(&format!("{dir}/connection.env")), Some(0o600));
        // The first apply sets the password; the fingerprint says so next time.
        let sql = h
            .stdin
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| c.starts_with("docker exec -i managed-mysql mysql"))
            .map(|(_, s)| s.clone())
            .collect::<Vec<_>>();
        // The account is created without IF NOT EXISTS before anything else uses it, and no other project claims it.
        let created = sql
            .iter()
            .position(|s| s.contains("CREATE USER 'shop_admin'@'%' IDENTIFIED BY"))
            .unwrap();
        let claims = sql
            .iter()
            .enumerate()
            .filter(|(_, s)| s.contains("FROM managed.accounts WHERE account = 'shop_admin'"))
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        assert_eq!(claims.len(), 2, "checked before and after the creation");
        assert!(claims[0] < created && created < claims[1]);
        let applied = sql
            .iter()
            .position(|s| s.contains("CREATE USER IF NOT EXISTS"))
            .unwrap();
        assert!(created < applied);
        assert!(sql[applied].contains("ALTER USER 'shop_admin'@'%' IDENTIFIED BY"));
        assert_eq!(
            h.content(&format!("{dir}/.applied")).unwrap().trim(),
            fingerprint("shop_admin", &"ab".repeat(24))
        );
        assert!(
            log.text()
                .contains("shop: MySQL database shop, account shop_admin, may create shop_t_*")
        );
        // No password on any command line.
        assert!(
            h.calls
                .lock()
                .unwrap()
                .iter()
                .all(|c| !c.contains(&"ab".repeat(24)))
        );
    }

    /// The answers a creation of `blog` gets until its account: a healthy server, no project yet, no account.
    fn blog_host() -> Fake {
        let h = Fake::default();
        h.answer(HEALTH, 0, "healthy\n")
            .answer("openssl rand -hex 24", 0, &format!("{}\n", "ab".repeat(24)))
            .answer(&format!("find {MYSQL_PROJECTS}"), 0, "");
        h
    }

    /// Every SQL of the superuser, in order.
    fn root_sql(h: &Fake) -> Vec<String> {
        h.stdin
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| c.starts_with("docker exec -i managed-mysql mysql"))
            .map(|(_, s)| s.clone())
            .collect()
    }

    #[test]
    fn an_account_another_project_created_meanwhile_stops_the_creation_and_is_not_taken_over() {
        // The check finds no account; then another project's managed.create_account makes one of the name.
        let h = blog_host();
        h.answer_stdin(
            "CREATE USER 'blog'@'%'",
            1,
            "",
            "ERROR 1396 (HY000) at line 2: Operation CREATE USER failed for 'blog'@'%'",
        );
        let err = create_mysql(&h, &Lines::default(), &config(""), "blog", "").unwrap_err();
        assert!(
            err.to_string()
                .contains("the account blog could not be created, so the project was not created"),
            "{err}"
        );
        let sql = root_sql(&h);
        assert!(
            sql.iter().all(|s| !s.contains("IF NOT EXISTS 'blog'")
                && !s.contains("ALTER USER 'blog'")
                && !s.contains("GRANT")),
            "nothing was done to the account: {sql:?}"
        );
        let dir = format!("{MYSQL_PROJECTS}/blog");
        assert!(!mysql_exists(&h, "blog"));
        assert!(h.ran(&format!("rm -rf -- {dir}")));
        assert!(h.content(&format!("{dir}/connection.env")).is_none());
    }

    #[test]
    fn an_account_name_another_project_claims_stops_the_creation_and_the_account_goes() {
        const CLAIMS: &str = "FROM managed.accounts WHERE account = 'blog'";
        // Before the account exists nobody claims the name; once it exists, managed.accounts gives it to shop.
        let h = blog_host();
        h.answer_stdin(CLAIMS, 0, "shop\n", "")
            .answer_stdin_once(CLAIMS, 0, "");
        let err = create_mysql(&h, &Lines::default(), &config(""), "blog", "").unwrap_err();
        assert_eq!(
            err.to_string(),
            "the account name blog belongs to the project shop"
        );
        let sql = root_sql(&h);
        let created = sql
            .iter()
            .position(|s| s.contains("CREATE USER 'blog'@'%'"))
            .unwrap();
        let dropped = sql
            .iter()
            .position(|s| s.contains("DROP USER IF EXISTS 'blog'@'%';"))
            .unwrap();
        assert!(created < dropped);
        assert!(
            sql.iter().all(|s| !s.contains("IF NOT EXISTS 'blog'")
                && !s.contains("ALTER USER 'blog'")
                && !s.contains("GRANT")),
            "the account got nothing before it went: {sql:?}"
        );
        assert!(!mysql_exists(&h, "blog"));
        assert!(h.ran(&format!("rm -rf -- {MYSQL_PROJECTS}/blog")));

        // A name claimed before the creation is refused before anything is written.
        let h = blog_host();
        h.answer_stdin(CLAIMS, 0, "shop\n", "");
        let err = create_mysql(&h, &Lines::default(), &config(""), "blog", "").unwrap_err();
        assert_eq!(
            err.to_string(),
            "the account name blog belongs to the project shop"
        );
        assert!(root_sql(&h).iter().all(|s| !s.contains("CREATE USER")));
        assert!(!mysql_exists(&h, "blog"));
        assert!(
            h.content(&format!("{MYSQL_PROJECTS}/blog/password"))
                .is_none()
        );
    }

    /// The account procedures never take over an account another caller created (lab-tested on MySQL 8.4 with a
    /// session holding an old snapshot): their reads start fresh, a new name is claimed only after `CREATE USER`
    /// without `IF NOT EXISTS` made it, and a taken name is the procedures' own error.
    #[test]
    fn the_account_procedures_claim_a_new_name_only_after_creating_it() {
        let p = mysql::PROCEDURES;
        let body = |name: &str| {
            let start = p.find(&format!("PROCEDURE managed.{name}(")).unwrap();
            &p[start..start + p[start..].find("END$$").unwrap()]
        };
        let check = body("check_request");
        assert!(check.find("COMMIT;").unwrap() < check.find("SELECT name").unwrap());
        let create = body("create_account");
        assert!(create.contains("DECLARE EXIT HANDLER FOR 1396"));
        assert!(create.contains("'managed: the account name is not available'"));
        let new_name = create
            .find("CONCAT('CREATE USER ', QUOTE(p_account)")
            .unwrap();
        let execute = create[new_name..]
            .find("EXECUTE managed_prepared;")
            .unwrap()
            + new_name;
        let claim = create.find("INSERT INTO managed.accounts").unwrap();
        assert!(create.find("CALL managed.check_request").unwrap() < new_name);
        assert!(
            execute < claim,
            "the name is claimed after the account exists"
        );
        assert!(claim < create.find("CONCAT('ALTER USER '").unwrap());
        // The only CREATE USER IF NOT EXISTS is for an account the caller's project already owns.
        let owned = create.find("IF v_owned THEN").unwrap();
        assert!(create.find("CREATE USER IF NOT EXISTS").unwrap() > owned);
        assert_eq!(create.matches("CREATE USER IF NOT EXISTS").count(), 1);
    }

    #[test]
    fn a_new_project_needs_a_healthy_server_and_no_conflict() {
        let h = Fake::default();
        h.answer(HEALTH, 0, "starting\n");
        let err = create_mysql(&h, &Lines::default(), &config(""), "shop", "").unwrap_err();
        assert!(err.to_string().contains("is not healthy (starting)"));
        let h = Fake::default();
        h.answer(HEALTH, 0, "healthy\n")
            .answer("docker exec -i managed-mysql mysql", 0, "shop\n");
        let err = create_mysql(&h, &Lines::default(), &config(""), "shop", "").unwrap_err();
        assert!(
            err.to_string()
                .contains("already exists and belongs to no project")
        );
        let off = create_mysql(
            &Fake::default(),
            &Lines::default(),
            &config("MANAGED_MYSQL_ENABLED=false\n"),
            "shop",
            "",
        );
        assert!(
            off.unwrap_err()
                .to_string()
                .contains("MANAGED_MYSQL_ENABLED=false")
        );
    }

    #[test]
    fn rows_list_the_projects_with_their_sizes() {
        let h = Fake::default();
        let dir = format!("{MYSQL_PROJECTS}/shop");
        h.file(
            &format!("{dir}/project.conf"),
            "TYPE=tenants\nDATABASE=shop\nUSERNAME=shop_admin\nPREFIX=shop_t_\n",
        )
        .file(&format!("{dir}/password"), &"cd".repeat(24))
        .answer(HEALTH, 0, "healthy\n")
        .answer(&format!("find {MYSQL_PROJECTS}"), 0, &format!("{dir}\n"))
        .answer(
            "docker exec -i managed-mysql mysql",
            0,
            "loose\t5\nshop\t100\nshop_t_1\t50\n",
        );
        let c = config("MYSQL_TRUSTED_SOURCES=203.0.113.7\n");
        let rows = mysql_rows(&h, &c).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].databases, 2);
        assert_eq!(rows[0].bytes, Some(150));
        assert_eq!(rows[0].port, Some(25060));
        assert_eq!(rows[0].sources, ["203.0.113.7"]);
        let all = mysql_all(&h, &c).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].project, "");
        let shown = mysql_show(&h, "shop");
        // connection.env is missing in this registry.
        assert!(shown.is_err());
    }
}
