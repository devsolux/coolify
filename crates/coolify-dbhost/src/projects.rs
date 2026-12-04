//! Projects: database-deployer's registry and its rules (`lib/mysql.sh`, `bin/db-project.sh`), without I/O.
//!
//! A project is a name with at most one database per engine. On MySQL it is the directory
//! `/data/managed-mysql/projects/NAME`:
//!
//! - `project.conf`: `TYPE`, `DATABASE`, `USERNAME` and `PREFIX`;
//! - `password`: 48 hex characters, generated once;
//! - `connection.env`: what the application needs;
//! - `.applied`: the hash of the account and password the server last got.
//!
//! `TYPE=single` is one database and one account with all rights on it. `TYPE=tenants` is a central database and an
//! account that also creates databases with its own prefix. Both create further accounts for their own databases
//! through the procedures of the `managed` schema; no project account holds CREATE USER or GRANT OPTION.

use serde::{Deserialize, Serialize};

use crate::config::{Config, valid_project_name};
use crate::paths::{CA_CONTAINER_PATH, CA_HOST_PATH};
use crate::postgres::PgProject;
use crate::redis::RedisProject;

/// The registry of MySQL projects.
pub const MYSQL_PROJECTS: &str = "/data/managed-mysql/projects";
/// The container of the managed MySQL, and its name on the `databases` network.
pub const MYSQL_CONTAINER: &str = "managed-mysql";

/// What a project account may do on its databases.
pub const TENANT_PRIVILEGES: &str = "SELECT, INSERT, UPDATE, DELETE, CREATE, ALTER, DROP, INDEX, REFERENCES, CREATE TEMPORARY TABLES, LOCK TABLES, CREATE VIEW, SHOW VIEW, CREATE ROUTINE, ALTER ROUTINE, EXECUTE, EVENT, TRIGGER";

/// The accounts the agent recreates by itself; never a project's (`MYSQL_SYSTEM_ACCOUNTS`).
pub const MYSQL_SYSTEM_ACCOUNTS: &[&str] = &[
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

/// The error codes that count as a denial in the test suite: privilege and transport errors. Anything else, a network
/// problem say, must not look like a passed check.
pub const MYSQL_DENIALS: &[u32] = &[1044, 1045, 1142, 1227, 1370, 1410, 1644, 3118, 3159];

/// The engines a project can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Mysql,
    Postgresql,
    Redis,
}

impl Engine {
    pub const ALL: [Engine; 3] = [Engine::Mysql, Engine::Postgresql, Engine::Redis];

    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Mysql => "mysql",
            Engine::Postgresql => "postgresql",
            Engine::Redis => "redis",
        }
    }

    pub fn parse(s: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| e.as_str() == s)
    }

    pub fn title(self) -> &'static str {
        match self {
            Engine::Mysql => "MySQL",
            Engine::Postgresql => "PostgreSQL",
            Engine::Redis => "Redis",
        }
    }
}

/// `valid_prefix`: lower-case letters, digits and underscores, ending with an underscore.
pub fn valid_prefix(p: &str) -> bool {
    let b = p.as_bytes();
    (3..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[b.len() - 1] == b'_'
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// MySQL's own schemas and the agent's `managed` schema: no project's rights may reach them.
pub const MYSQL_SYSTEM_SCHEMAS: &[&str] = &[
    "information_schema",
    "performance_schema",
    "sys",
    "mysql",
    "managed",
];

/// The system schema a tenant prefix would reach, if any. A prefix's rights are granted on `PREFIX%`, which covers
/// every database whose name starts with the prefix: `performance_` would give the project's accounts the statement
/// history of every session. Compared without case, so that no setting of `lower_case_table_names` matters.
pub fn reserved_prefix(prefix: &str) -> Option<&'static str> {
    if prefix.is_empty() {
        return None;
    }
    let p = prefix.to_ascii_lowercase();
    MYSQL_SYSTEM_SCHEMAS
        .iter()
        .copied()
        .find(|schema| schema.starts_with(&p))
}

fn reserved_prefix_message(prefix: &str, schema: &str) -> String {
    format!("the prefix {prefix} would cover the system schema {schema}; choose another prefix")
}

/// A project's password: 48 hex characters, as `gen_hex 24` makes it.
pub fn valid_password(p: &str) -> bool {
    p.len() == 48
        && p.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_database(d: &str) -> bool {
    let b = d.as_bytes();
    (2..=41).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

fn valid_username(u: &str) -> bool {
    let b = u.as_bytes();
    (2..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// `sql_ident`: a back-quoted identifier.
pub fn sql_ident(v: &str) -> String {
    format!("`{}`", v.replace('`', "``"))
}

/// `sql_quote`: a quoted string.
pub fn sql_quote(v: &str) -> String {
    format!("'{}'", v.replace('\\', "\\\\").replace('\'', "''"))
}

/// `grant_escape`: GRANT reads `_` and `%` in a database name as wildcards.
pub fn grant_escape(v: &str) -> String {
    v.replace('_', "\\_").replace('%', "\\%")
}

/// `prefix_covers PREFIX DATABASE`.
fn prefix_covers(prefix: &str, database: &str) -> bool {
    database.starts_with(prefix)
}

/// An account a project may have created: `^[a-z][a-z0-9_]{1,31}$`.
pub fn valid_account(a: &str) -> bool {
    let b = a.as_bytes();
    (2..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// The database and account names of a project name: dashes become underscores.
pub fn base_name(project: &str) -> String {
    project.replace('-', "_")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MysqlType {
    Single,
    Tenants,
}

/// A MySQL project, as `load_project` reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MysqlProject {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: MysqlType,
    pub database: String,
    pub username: String,
    /// Empty unless the project has tenants.
    pub prefix: String,
}

impl MysqlProject {
    /// The names `create_mysql` gives a new project. An empty `prefix` is a single database.
    pub fn new(name: &str, prefix: &str) -> Result<Self, String> {
        if !valid_project_name(name) {
            return Err("a project name has 2 to 24 lower-case letters, digits and dashes, starts with a letter and is not reserved".into());
        }
        let base = base_name(name);
        if prefix.is_empty() {
            return Ok(Self {
                name: name.to_owned(),
                kind: MysqlType::Single,
                database: base.clone(),
                username: base,
                prefix: String::new(),
            });
        }
        if !valid_prefix(prefix) {
            return Err("a prefix has lower-case letters, digits and underscores and ends with an underscore".into());
        }
        if let Some(schema) = reserved_prefix(prefix) {
            return Err(reserved_prefix_message(prefix, schema));
        }
        Ok(Self {
            name: name.to_owned(),
            kind: MysqlType::Tenants,
            database: base.clone(),
            username: format!("{base}_admin"),
            prefix: prefix.to_owned(),
        })
    }

    /// `load_project`: `project.conf` of project `name`. A value the deployer would refuse means a damaged entry.
    pub fn parse(name: &str, conf: &str) -> Result<Self, String> {
        // `env_value`: the last line of a key wins, the value is taken as it is.
        let value = |key: &str| {
            conf.lines()
                .filter_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .next_back()
                .unwrap_or("")
                .to_owned()
        };
        let damaged = || format!("the registry entry of project '{name}' is damaged");
        let kind = match value("TYPE").as_str() {
            "single" => MysqlType::Single,
            "tenants" => MysqlType::Tenants,
            _ => return Err(damaged()),
        };
        let p = Self {
            name: name.to_owned(),
            kind,
            database: value("DATABASE"),
            username: value("USERNAME"),
            prefix: value("PREFIX"),
        };
        if !valid_database(&p.database) || !valid_username(&p.username) {
            return Err(damaged());
        }
        if p.kind == MysqlType::Tenants && !valid_prefix(&p.prefix) {
            return Err(damaged());
        }
        Ok(p)
    }

    /// `project.conf`.
    pub fn render(&self) -> String {
        format!(
            "TYPE={}\nDATABASE={}\nUSERNAME={}\nPREFIX={}",
            match self.kind {
                MysqlType::Single => "single",
                MysqlType::Tenants => "tenants",
            },
            self.database,
            self.username,
            self.prefix
        )
    }

    /// `project_databases`: whether `db` is one of the project's databases.
    pub fn owns(&self, db: &str) -> bool {
        db == self.database || (self.kind == MysqlType::Tenants && prefix_covers(&self.prefix, db))
    }

    /// `project_sql`: what brings the project to its declared state. With `set_password` the password is set again.
    /// `projects` are the accounts of every registered project, which the adoption of orphaned accounts leaves alone.
    pub fn sql(&self, password: &str, set_password: bool, project_accounts: &[String]) -> String {
        let account = format!("'{}'@'%'", self.username);
        let definer = "'deployer_accounts'@'localhost'";
        let mut out = String::new();
        out.push_str("SET SESSION sql_log_bin = 0;\n");
        out.push_str(&format!(
            "CREATE DATABASE IF NOT EXISTS {} CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;\n",
            sql_ident(&self.database)
        ));
        out.push_str(&format!(
            "CREATE USER IF NOT EXISTS {account} IDENTIFIED BY '{password}';\n"
        ));
        out.push_str(&format!("ALTER USER {account} REQUIRE SSL;\n"));
        if set_password {
            out.push_str(&format!(
                "ALTER USER {account} IDENTIFIED BY '{password}';\n"
            ));
        }
        let mut patterns = vec![sql_ident(&grant_escape(&self.database))];
        if self.kind == MysqlType::Tenants {
            patterns.push(sql_ident(&format!("{}%", grant_escape(&self.prefix))));
        }
        for pattern in &patterns {
            out.push_str(&format!(
                "GRANT {TENANT_PRIVILEGES} ON {pattern}.* TO {account};\n"
            ));
            out.push_str(&format!(
                "GRANT {TENANT_PRIVILEGES} ON {pattern}.* TO {definer} WITH GRANT OPTION;\n"
            ));
        }
        out.push_str(&format!("GRANT SELECT ON managed.cluster TO {account};\n"));
        out.push_str(&format!(
            "GRANT SELECT ON managed.firewall_rules TO {account};\n"
        ));
        for procedure in [
            "create_account",
            "grant_rights",
            "revoke_rights",
            "drop_account",
        ] {
            out.push_str(&format!(
                "GRANT EXECUTE ON PROCEDURE managed.{procedure} TO {account};\n"
            ));
        }
        out.push_str(&format!(
            "REPLACE INTO managed.projects (account, name, database_name, database_prefix) VALUES ('{}', '{}', '{}', '{}');\n",
            self.username, self.name, self.database, self.prefix
        ));
        // After a full restore the accounts exist without an owner: an account belongs to the project whose
        // databases it may use.
        let managed: Vec<String> = MYSQL_SYSTEM_ACCOUNTS
            .iter()
            .map(|a| format!("'{a}'"))
            .chain(project_accounts.iter().map(|a| format!("'{a}'")))
            .collect();
        let tenants = if self.kind == MysqlType::Tenants {
            format!(
                " OR LEFT(REPLACE(d.Db, '\\_', '_'), {}) = '{}'",
                self.prefix.len(),
                self.prefix
            )
        } else {
            String::new()
        };
        out.push_str(&format!(
            "INSERT IGNORE INTO managed.accounts (account, project) SELECT DISTINCT d.User, '{}' FROM mysql.db d WHERE d.Host = '%' AND d.User NOT IN ({}) AND (REPLACE(d.Db, '\\_', '_') = '{}'{tenants});\n",
            self.name,
            managed.join(","),
            self.database
        ));
        out
    }

    /// What creates the account of a project that is new. Unlike [`Self::sql`], which takes over an account that
    /// exists, `CREATE USER` without `IF NOT EXISTS` fails on a name that exists: an account another project made with
    /// `managed.create_account` after the check stops the creation instead of becoming the new project's. That
    /// procedure creates a new name the same way, so of the two only one gets it.
    pub fn create_account_sql(&self, password: &str) -> String {
        format!(
            "SET SESSION sql_log_bin = 0;\nCREATE USER '{}'@'%' IDENTIFIED BY '{password}' REQUIRE SSL;\n",
            self.username
        )
    }

    /// The projects that `managed.accounts` names as the owner of this project's account name. A project's own account
    /// is never listed there, so any answer means the name belongs to another project.
    pub fn claims_sql(&self) -> String {
        format!(
            "SELECT project FROM managed.accounts WHERE account = {}",
            sql_quote(&self.username)
        )
    }

    /// `drop_project_sql`: everything of the project except its databases: its account, the accounts it created
    /// (`created`, as `managed.accounts` lists them; a name that is not an account name is skipped), the definer's
    /// rights on its patterns, and its rows in the registry tables.
    pub fn drop_sql(&self, created: &[String]) -> String {
        let mut out = format!("DROP USER IF EXISTS '{}'@'%';\n", self.username);
        for account in created.iter().filter(|a| valid_account(a)) {
            out.push_str(&format!("DROP USER IF EXISTS '{account}'@'%';\n"));
        }
        let mut patterns = vec![grant_escape(&self.database)];
        if !self.prefix.is_empty() {
            patterns.push(format!("{}%", grant_escape(&self.prefix)));
        }
        for pattern in patterns {
            out.push_str(&format!(
                "REVOKE IF EXISTS GRANT OPTION, {TENANT_PRIVILEGES} ON {}.* FROM 'deployer_accounts'@'localhost';\n",
                sql_ident(&pattern)
            ));
        }
        out.push_str(&format!(
            "DELETE FROM managed.accounts WHERE project = '{0}';\nDELETE FROM managed.projects WHERE name = '{0}';\n",
            self.name
        ));
        out
    }

    /// `write_connection`: `connection.env`, without the final line break that `write_if_changed` adds.
    pub fn connection_env(&self, password: &str, c: &Config, cluster_id: &str) -> String {
        let mut out = format!(
            "# Generated by coolify-dbhost for project {name}. Do not edit; change it in coolify-rs.\n\
             # TLS is required and the server certificate must be verified with the CA.\n\
             \n\
             # Containers on this server (attached to the docker network \"databases\")\n\
             DB_CONNECTION=mysql\n\
             DB_HOST={MYSQL_CONTAINER}\n\
             DB_PORT=3306\n\
             DB_DATABASE={database}\n\
             DB_USERNAME={username}\n\
             DB_PASSWORD={password}\n\
             # Mount the host file {CA_HOST_PATH} read-only at this path.\n\
             MYSQL_ATTR_SSL_CA={CA_CONTAINER_PATH}",
            name = self.name,
            database = self.database,
            username = self.username,
        );
        if self.kind == MysqlType::Tenants {
            out.push_str(&format!(
                "\n\n# This account creates databases with this prefix; accounts for them through managed.create_account and drop_account.\n\
                 TENANT_DATABASE_PREFIX={}",
                self.prefix
            ));
        }
        let sources = c.get("MYSQL_TRUSTED_SOURCES");
        if !sources.is_empty() {
            out.push_str(&format!(
                "\n\n# Applications outside this server, from a trusted source only ({sources})\n\
                 # The CA certificate is {CA_HOST_PATH}; copy it to the other server and verify the host name.\n\
                 DB_PUBLIC_HOST={}\n\
                 DB_PUBLIC_PORT={}\n\
                 DB_CLUSTER_ID={cluster_id}",
                c.get("PUBLIC_HOST"),
                c.get("MYSQL_PUBLIC_PORT"),
            ));
        }
        out
    }
}

/// `check_conflicts DATABASE PREFIX`: a new MySQL project must not overlap a project or a database that exists.
pub fn mysql_conflicts(
    database: &str,
    prefix: &str,
    projects: &[MysqlProject],
    databases: &[String],
) -> Result<(), String> {
    if let Some(schema) = reserved_prefix(prefix) {
        return Err(reserved_prefix_message(prefix, schema));
    }
    if !prefix.is_empty() && prefix_covers(prefix, database) {
        return Err(format!(
            "the prefix {prefix} would cover the project's own central database {database}"
        ));
    }
    for p in projects {
        if database == p.database {
            return Err(format!(
                "the database {database} belongs to project {}",
                p.name
            ));
        }
        if p.kind == MysqlType::Tenants {
            if prefix_covers(&p.prefix, database) {
                return Err(format!(
                    "the database {database} falls under the prefix {} of project {}",
                    p.prefix, p.name
                ));
            }
            if !prefix.is_empty()
                && (prefix_covers(&p.prefix, prefix) || prefix_covers(prefix, &p.prefix))
            {
                return Err(format!(
                    "the prefixes {prefix} and {} (project {}) overlap",
                    p.prefix, p.name
                ));
            }
        }
        if !prefix.is_empty() && prefix_covers(prefix, &p.database) {
            return Err(format!(
                "the prefix {prefix} would cover the database {} of project {}",
                p.database, p.name
            ));
        }
    }
    for db in databases {
        // Typically restored after its project was deleted: the project comes first, the restore into it second.
        if db == database {
            return Err(format!(
                "the database {database} already exists and belongs to no project: drop it as administrator, then create the project and restore into it"
            ));
        }
        if !prefix.is_empty() && prefix_covers(prefix, db) {
            return Err(format!(
                "the existing database {db} would fall under the prefix {prefix}"
            ));
        }
    }
    Ok(())
}

/// The fingerprint `apply_project` keeps in `.applied`: what `sha256sum <<<"USER PASSWORD"` reads, with the line
/// break of the here-string.
pub fn applied_input(username: &str, password: &str) -> String {
    format!("{username} {password}\n")
}

/// The options of a new project, per engine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Options {
    /// MySQL: the tenant prefix; empty for a single database.
    #[serde(default)]
    pub prefix: String,
    /// PostgreSQL: the extensions, from [`crate::postgres::PG_EXTENSIONS`].
    #[serde(default)]
    pub extensions: Vec<String>,
    /// PostgreSQL: the role's connection limit; `None` for the server's.
    #[serde(default)]
    pub connections: Option<u32>,
    /// Redis: the memory limit; `None` for `REDIS_MEMORY_MB`.
    #[serde(default)]
    pub memory_mb: Option<u32>,
    /// Redis: a cache, whose keys give way and which keeps nothing on disk.
    #[serde(default)]
    pub cache: bool,
}

/// What a new project would be, before it is created: the checks as you type, and the names that result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proposal {
    pub name: String,
    pub engines: Vec<Engine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mysql: Option<MysqlProject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub postgresql: Option<PgProject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redis: Option<RedisProject>,
}

/// A problem with a proposed project, at its field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub field: &'static str,
    pub message: String,
}

fn problem(field: &'static str, message: impl Into<String>) -> Problem {
    Problem {
        field,
        message: message.into(),
    }
}

/// Checks a new project's name, engines and options as `create` does before it changes anything. `available` are
/// the engines the host has; `default_memory_mb` is the Redis limit of the settings.
pub fn propose(
    name: &str,
    engines: &[Engine],
    o: &Options,
    available: &[Engine],
    default_memory_mb: u32,
) -> Result<Proposal, Vec<Problem>> {
    let mut problems = Vec::new();
    if !valid_project_name(name) {
        problems.push(problem("name", "A project name has 2 to 24 lower-case letters, digits and dashes, starts with a letter and is not reserved."));
    }
    if engines.is_empty() {
        problems.push(problem("engines", "Choose at least one engine."));
    }
    for e in engines {
        if !available.contains(e) {
            problems.push(problem(
                "engines",
                format!("{} is not set up on this server.", e.title()),
            ));
        }
    }
    let has = |e: Engine| engines.contains(&e);
    if !o.prefix.is_empty() && !has(Engine::Mysql) {
        problems.push(problem("prefix", "Tenant databases are only for MySQL."));
    } else if !o.prefix.is_empty() && !valid_prefix(&o.prefix) {
        problems.push(problem("prefix", "A prefix has lower-case letters, digits and underscores, and ends with an underscore, for example shop_."));
    } else if let Some(schema) = reserved_prefix(&o.prefix) {
        problems.push(problem(
            "prefix",
            sentence(&reserved_prefix_message(&o.prefix, schema)),
        ));
    }
    if !o.extensions.is_empty() && !has(Engine::Postgresql) {
        problems.push(problem("extensions", "Extensions are only for PostgreSQL."));
    } else if let Err(m) = crate::postgres::extensions(&o.extensions) {
        problems.push(problem("extensions", sentence(&m)));
    }
    if o.connections.is_some() && !has(Engine::Postgresql) {
        problems.push(problem(
            "connections",
            "A connection limit is only for PostgreSQL.",
        ));
    } else if o
        .connections
        .is_some_and(|n| n == 0 || n > crate::postgres::MAX_CONNECTIONS)
    {
        problems.push(problem(
            "connections",
            format!(
                "The connection limit is a number from 1 to {}.",
                crate::postgres::MAX_CONNECTIONS
            ),
        ));
    }
    if (o.memory_mb.is_some() || o.cache) && !has(Engine::Redis) {
        problems.push(problem(
            "memory_mb",
            "A memory limit and the cache are only for Redis.",
        ));
    } else if o
        .memory_mb
        .is_some_and(|m| !(crate::redis::MIN_MEMORY_MB..=crate::redis::MAX_MEMORY_MB).contains(&m))
    {
        problems.push(problem(
            "memory_mb",
            format!(
                "The memory limit is {} to {} MB.",
                crate::redis::MIN_MEMORY_MB,
                crate::redis::MAX_MEMORY_MB
            ),
        ));
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    let mysql = if has(Engine::Mysql) {
        Some(named(MysqlProject::new(name, &o.prefix))?)
    } else {
        None
    };
    let postgresql = if has(Engine::Postgresql) {
        Some(named(PgProject::new(name, &o.extensions, o.connections))?)
    } else {
        None
    };
    let redis = if has(Engine::Redis) {
        Some(named(RedisProject::new(
            name,
            o.memory_mb.unwrap_or(default_memory_mb),
            o.cache,
        ))?)
    } else {
        None
    };
    let mut engines = engines.to_vec();
    engines.sort();
    engines.dedup();
    Ok(Proposal {
        name: name.to_owned(),
        engines,
        mysql,
        postgresql,
        redis,
    })
}

/// A refusal of the names, at the name field.
fn named<T>(r: Result<T, String>) -> Result<T, Vec<Problem>> {
    r.map_err(|m| vec![problem("name", sentence(&m))])
}

/// A message of the rules as a sentence on screen: a capital letter and a full stop.
fn sentence(m: &str) -> String {
    let mut c = m.chars();
    let mut out: String = c
        .next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default();
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// One row of the list: a project's database on one engine (`list --json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseRow {
    pub project: String,
    pub engine: Engine,
    /// The database, or the container of a Redis.
    pub name: String,
    pub prefix: String,
    pub user: String,
    /// How many databases the project has on this engine (with its tenants).
    pub databases: u64,
    /// Bytes of data; `None` while the engine cannot be read.
    pub bytes: Option<u64>,
    /// The container's health: healthy, unhealthy, starting, stopped or missing.
    pub state: String,
    /// A Redis's own memory limit; `None` for a shared server.
    pub memory_mb: Option<u64>,
    /// A Redis that is a cache.
    #[serde(default)]
    pub cache: bool,
    /// The public port, when other servers may connect.
    pub port: Option<u16>,
    pub sources: Vec<String>,
}

/// What a database of `list --all` is to its project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The project's own database.
    Project,
    /// A database under the prefix of a MySQL project.
    Tenant,
    /// A copy beside a PostgreSQL database, owned by the project's role.
    Copy,
    /// No project: a copy made beside, or a database created by hand.
    None,
}

/// One database of `list --all`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnyDatabase {
    pub engine: Engine,
    pub database: String,
    /// Empty when it belongs to no project.
    pub project: String,
    pub kind: Kind,
    pub bytes: u64,
}

/// `all_json` for MySQL: each database with the project it belongs to. The project's own database wins over a
/// prefix; the first project whose prefix covers it wins among prefixes.
pub fn mysql_owners(projects: &[MysqlProject], sizes: &[(String, u64)]) -> Vec<AnyDatabase> {
    sizes
        .iter()
        .map(|(db, bytes)| {
            let mut owner = "";
            let mut kind = Kind::None;
            for p in projects {
                if *db == p.database {
                    owner = &p.name;
                    kind = Kind::Project;
                } else if !p.prefix.is_empty() && db.starts_with(&p.prefix) && owner.is_empty() {
                    owner = &p.name;
                    kind = Kind::Tenant;
                }
            }
            AnyDatabase {
                engine: Engine::Mysql,
                database: db.clone(),
                project: owner.to_owned(),
                kind,
                bytes: *bytes,
            }
        })
        .collect()
}

/// The parsed values of a `connection.env`, for the Connection sheet: every `KEY=VALUE` line, in order.
pub fn connection_values(env: &str) -> Vec<(String, String)> {
    env.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| {
            !k.is_empty()
                && k.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::config::{HostEnv, HostFacts};

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    fn tenants() -> MysqlProject {
        MysqlProject::new("shop-eu", "shop_t_").unwrap()
    }

    #[test]
    fn a_delete_drops_the_accounts_and_the_rights_but_never_the_databases() {
        let sql = tenants().drop_sql(&["shop_eu_app".into(), "Bad;name".into()]);
        assert_eq!(
            sql,
            format!(
                "DROP USER IF EXISTS 'shop_eu_admin'@'%';\n\
                 DROP USER IF EXISTS 'shop_eu_app'@'%';\n\
                 REVOKE IF EXISTS GRANT OPTION, {TENANT_PRIVILEGES} ON `shop\\_eu`.* FROM 'deployer_accounts'@'localhost';\n\
                 REVOKE IF EXISTS GRANT OPTION, {TENANT_PRIVILEGES} ON `shop\\_t\\_%`.* FROM 'deployer_accounts'@'localhost';\n\
                 DELETE FROM managed.accounts WHERE project = 'shop-eu';\n\
                 DELETE FROM managed.projects WHERE name = 'shop-eu';\n"
            )
        );
        assert!(!sql.contains("DROP DATABASE"));
        let single = MysqlProject::new("blog", "").unwrap().drop_sql(&[]);
        assert_eq!(single.matches("REVOKE").count(), 1);
        assert!(
            valid_account("ab")
                && !valid_account("a")
                && !valid_account("1ab")
                && !valid_account(&"a".repeat(33))
        );
    }

    #[test]
    fn names_follow_create_mysql() {
        let single = MysqlProject::new("shop-eu", "").unwrap();
        assert_eq!(single.database, "shop_eu");
        assert_eq!(single.username, "shop_eu");
        assert_eq!(single.kind, MysqlType::Single);
        let t = tenants();
        assert_eq!(t.username, "shop_eu_admin");
        assert_eq!(t.kind, MysqlType::Tenants);
        assert!(MysqlProject::new("shop", "Shop_").is_err());
        assert!(MysqlProject::new("mysql", "").is_err());
        assert!(
            valid_prefix("ab_")
                && !valid_prefix("a_")
                && !valid_prefix("ab")
                && !valid_prefix("1b_")
        );
    }

    #[test]
    fn the_registry_round_trips_and_refuses_damage() {
        let t = tenants();
        assert_eq!(
            t.render(),
            "TYPE=tenants\nDATABASE=shop_eu\nUSERNAME=shop_eu_admin\nPREFIX=shop_t_"
        );
        assert_eq!(MysqlProject::parse("shop-eu", &t.render()).unwrap(), t);
        assert!(MysqlProject::parse("x", "TYPE=single\nDATABASE=Bad\nUSERNAME=x1\n").is_err());
        assert!(
            MysqlProject::parse("x", "TYPE=tenants\nDATABASE=ab\nUSERNAME=ab\nPREFIX=\n").is_err()
        );
        // The last line of a key wins, as env_value reads it.
        let p = MysqlProject::parse("x", "TYPE=single\nDATABASE=aa\nDATABASE=bb\nUSERNAME=bb\n")
            .unwrap();
        assert_eq!(p.database, "bb");
        assert!(valid_password(&"a1".repeat(24)) && !valid_password(&"A1".repeat(24)));
    }

    #[test]
    fn the_sql_matches_project_sql() {
        let pw = "0".repeat(48);
        let sql = tenants().sql(&pw, false, &["blog".into()]);
        let expected = format!(
            "SET SESSION sql_log_bin = 0;\n\
             CREATE DATABASE IF NOT EXISTS `shop_eu` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;\n\
             CREATE USER IF NOT EXISTS 'shop_eu_admin'@'%' IDENTIFIED BY '{pw}';\n\
             ALTER USER 'shop_eu_admin'@'%' REQUIRE SSL;\n\
             GRANT {TENANT_PRIVILEGES} ON `shop\\_eu`.* TO 'shop_eu_admin'@'%';\n\
             GRANT {TENANT_PRIVILEGES} ON `shop\\_eu`.* TO 'deployer_accounts'@'localhost' WITH GRANT OPTION;\n\
             GRANT {TENANT_PRIVILEGES} ON `shop\\_t\\_%`.* TO 'shop_eu_admin'@'%';\n\
             GRANT {TENANT_PRIVILEGES} ON `shop\\_t\\_%`.* TO 'deployer_accounts'@'localhost' WITH GRANT OPTION;\n\
             GRANT SELECT ON managed.cluster TO 'shop_eu_admin'@'%';\n\
             GRANT SELECT ON managed.firewall_rules TO 'shop_eu_admin'@'%';\n\
             GRANT EXECUTE ON PROCEDURE managed.create_account TO 'shop_eu_admin'@'%';\n\
             GRANT EXECUTE ON PROCEDURE managed.grant_rights TO 'shop_eu_admin'@'%';\n\
             GRANT EXECUTE ON PROCEDURE managed.revoke_rights TO 'shop_eu_admin'@'%';\n\
             GRANT EXECUTE ON PROCEDURE managed.drop_account TO 'shop_eu_admin'@'%';\n\
             REPLACE INTO managed.projects (account, name, database_name, database_prefix) VALUES ('shop_eu_admin', 'shop-eu', 'shop_eu', 'shop_t_');\n\
             INSERT IGNORE INTO managed.accounts (account, project) SELECT DISTINCT d.User, 'shop-eu' FROM mysql.db d WHERE d.Host = '%' AND d.User NOT IN ('root','deployer_accounts','deployer_backup','deployer_restore','deployer_monitor','deployer_health','mysql.sys','mysql.session','mysql.infoschema','blog') AND (REPLACE(d.Db, '\\_', '_') = 'shop_eu' OR LEFT(REPLACE(d.Db, '\\_', '_'), 7) = 'shop_t_');\n"
        );
        assert_eq!(sql, expected);
        let again = MysqlProject::new("blog", "").unwrap().sql(&pw, true, &[]);
        assert!(again.contains(&format!("ALTER USER 'blog'@'%' IDENTIFIED BY '{pw}';\n")));
        assert!(again.ends_with("AND (REPLACE(d.Db, '\\_', '_') = 'blog');\n"));
    }

    #[test]
    fn a_new_project_creates_its_account_and_never_takes_one_over() {
        let pw = "0".repeat(48);
        let t = tenants();
        assert_eq!(
            t.create_account_sql(&pw),
            format!(
                "SET SESSION sql_log_bin = 0;\nCREATE USER 'shop_eu_admin'@'%' IDENTIFIED BY '{pw}' REQUIRE SSL;\n"
            )
        );
        assert!(!t.create_account_sql(&pw).contains("IF NOT EXISTS"));
        assert_eq!(
            t.claims_sql(),
            "SELECT project FROM managed.accounts WHERE account = 'shop_eu_admin'"
        );
    }

    #[test]
    fn connection_env_has_the_tenant_and_public_parts() {
        let pw = "f".repeat(48);
        let local = MysqlProject::new("blog", "")
            .unwrap()
            .connection_env(&pw, &config(""), "id-1");
        assert_eq!(
            local,
            format!(
                "# Generated by coolify-dbhost for project blog. Do not edit; change it in coolify-rs.\n\
                 # TLS is required and the server certificate must be verified with the CA.\n\
                 \n\
                 # Containers on this server (attached to the docker network \"databases\")\n\
                 DB_CONNECTION=mysql\nDB_HOST=managed-mysql\nDB_PORT=3306\nDB_DATABASE=blog\nDB_USERNAME=blog\nDB_PASSWORD={pw}\n\
                 # Mount the host file /data/client/ca.pem read-only at this path.\n\
                 MYSQL_ATTR_SSL_CA=/etc/ssl/certs/coolify-dbhost-ca.pem"
            )
        );
        let public = tenants().connection_env(
            &pw,
            &config("MYSQL_TRUSTED_SOURCES=203.0.113.7\nPUBLIC_HOST=db.example.com\n"),
            "id-1",
        );
        assert!(public.contains("\n\n# This account creates databases with this prefix; accounts for them through managed.create_account and drop_account.\nTENANT_DATABASE_PREFIX=shop_t_\n\n"));
        assert!(public.ends_with("(203.0.113.7)\n# The CA certificate is /data/client/ca.pem; copy it to the other server and verify the host name.\nDB_PUBLIC_HOST=db.example.com\nDB_PUBLIC_PORT=25060\nDB_CLUSTER_ID=id-1"));
        let values = connection_values(&public);
        assert_eq!(values[0], ("DB_CONNECTION".into(), "mysql".into()));
        assert!(
            values
                .iter()
                .any(|(k, v)| k == "DB_PUBLIC_PORT" && v == "25060")
        );
        assert!(values.iter().all(|(k, _)| !k.starts_with('#')));
    }

    #[test]
    fn conflicts_follow_check_conflicts() {
        let projects = vec![tenants(), MysqlProject::new("blog", "").unwrap()];
        let none: Vec<String> = vec![];
        assert!(mysql_conflicts("news", "", &projects, &none).is_ok());
        assert_eq!(
            mysql_conflicts("blog", "", &projects, &none).unwrap_err(),
            "the database blog belongs to project blog"
        );
        assert!(
            mysql_conflicts("shop_t_x", "", &projects, &none)
                .unwrap_err()
                .contains("falls under the prefix shop_t_")
        );
        assert!(
            mysql_conflicts("news", "shop_", &projects, &none)
                .unwrap_err()
                .contains("overlap")
        );
        assert!(mysql_conflicts("news", "bl_", &projects, &none).is_ok());
        assert!(
            mysql_conflicts("news", "blo", &projects, &none)
                .unwrap_err()
                .contains("would cover the database blog")
        );
        assert!(mysql_conflicts("news", "news_", &projects, &none).is_ok());
        assert!(
            mysql_conflicts("news_a", "news_", &projects, &none)
                .unwrap_err()
                .contains("own central database")
        );
        let existing = vec!["news".to_owned(), "old_1".to_owned()];
        assert!(
            mysql_conflicts("news", "", &[], &existing)
                .unwrap_err()
                .contains("belongs to no project")
        );
        assert!(
            mysql_conflicts("x1", "old_", &[], &existing)
                .unwrap_err()
                .contains("existing database old_1")
        );
    }

    #[test]
    fn no_tenant_prefix_reaches_a_system_schema() {
        // `GRANT … ON performance\_%.*` would cover performance_schema, and `information\_%` information_schema.
        for prefix in ["performance_", "information_"] {
            assert!(valid_prefix(prefix), "{prefix} is well formed");
            let err = MysqlProject::new("shop", prefix).unwrap_err();
            assert!(err.contains("would cover the system schema"), "{err}");
            assert!(
                mysql_conflicts("shop", prefix, &[], &[])
                    .unwrap_err()
                    .contains("system schema"),
                "{prefix}"
            );
        }
        assert_eq!(reserved_prefix("performance_"), Some("performance_schema"));
        assert_eq!(reserved_prefix("PERFORMANCE_"), Some("performance_schema"));
        assert_eq!(reserved_prefix("information_"), Some("information_schema"));
        // sys, mysql and managed have no underscore, so no prefix (which ends with one) reaches them; a prefix that
        // goes on past where a schema's name differs reaches none either.
        for prefix in [
            "sys_",
            "mysql_",
            "managed_",
            "shop_t_",
            "inform_x_",
            "performance_x_",
        ] {
            assert_eq!(reserved_prefix(prefix), None, "{prefix}");
            assert!(MysqlProject::new("shop", prefix).is_ok(), "{prefix}");
        }
        // No prefix is a single database, never a reserved one.
        assert_eq!(reserved_prefix(""), None);
        assert!(mysql_conflicts("shop", "", &[], &[]).is_ok());
        // As you type, at the prefix field.
        let o = Options {
            prefix: "performance_".into(),
            ..Options::default()
        };
        let e = propose("shop", &[Engine::Mysql], &o, &[Engine::Mysql], 256).unwrap_err();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].field, "prefix");
        assert_eq!(
            e[0].message,
            "The prefix performance_ would cover the system schema performance_schema; choose another prefix."
        );
    }

    #[test]
    fn proposals_check_as_create_does() {
        let all = [Engine::Mysql, Engine::Postgresql, Engine::Redis];
        let prefix = |p: &str| Options {
            prefix: p.into(),
            ..Options::default()
        };
        let p = propose("shop", &[Engine::Mysql], &prefix("shop_t_"), &all, 256).unwrap();
        assert_eq!(p.mysql.unwrap().username, "shop_admin");
        let e = propose("Shop", &[], &prefix("x"), &[Engine::Mysql], 256).unwrap_err();
        let fields: Vec<_> = e.iter().map(|p| p.field).collect();
        assert_eq!(fields, ["name", "engines", "prefix"]);
        let e = propose("shop", &[Engine::Redis], &prefix(""), &[Engine::Mysql], 256).unwrap_err();
        assert_eq!(e[0].message, "Redis is not set up on this server.");
        let o = Options {
            extensions: vec!["vector".into(), "pg_trgm".into()],
            connections: Some(20),
            memory_mb: Some(128),
            cache: true,
            ..Options::default()
        };
        let p = propose("shop", &[Engine::Redis, Engine::Postgresql], &o, &all, 256).unwrap();
        assert_eq!(p.engines, [Engine::Postgresql, Engine::Redis]);
        let pg = p.postgresql.unwrap();
        assert_eq!(
            (pg.extensions.join(","), pg.connections),
            ("pg_trgm,vector".into(), Some(20))
        );
        let r = p.redis.unwrap();
        assert_eq!((r.memory_mb, r.cache), (128, true));
        let d = propose("shop", &[Engine::Redis], &Options::default(), &all, 256).unwrap();
        assert_eq!(d.redis.unwrap().memory_mb, 256);
        let e = propose("shop", &[Engine::Mysql], &o, &all, 256).unwrap_err();
        let fields: Vec<_> = e.iter().map(|p| p.field).collect();
        assert_eq!(fields, ["extensions", "connections", "memory_mb"]);
        let bad = Options {
            extensions: vec!["postgis".into()],
            connections: Some(0),
            ..Options::default()
        };
        let e = propose("shop", &[Engine::Postgresql], &bad, &all, 256).unwrap_err();
        assert!(
            e[0].message
                .starts_with("The extension 'postgis' is not available; allowed: btree_gin")
        );
        assert!(e[0].message.ends_with("."));
        assert_eq!(e[1].field, "connections");
    }

    #[test]
    fn owners_prefer_the_own_database() {
        let projects = vec![tenants(), MysqlProject::new("blog", "").unwrap()];
        let rows = mysql_owners(
            &projects,
            &[
                ("blog".into(), 10),
                ("shop_eu".into(), 20),
                ("shop_t_1".into(), 30),
                ("loose".into(), 0),
            ],
        );
        let kinds: Vec<_> = rows.iter().map(|r| (r.project.as_str(), r.kind)).collect();
        assert_eq!(
            kinds,
            [
                ("blog", Kind::Project),
                ("shop-eu", Kind::Project),
                ("shop-eu", Kind::Tenant),
                ("", Kind::None)
            ]
        );
    }
}
