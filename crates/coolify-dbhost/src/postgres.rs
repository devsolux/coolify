//! PostgreSQL projects: database-deployer's registry and rules of `lib/postgresql.sh`, without I/O.
//!
//! A project is the directory `/data/managed-postgresql/projects/NAME`:
//!
//! - `project.conf`: `DATABASE`, `USERNAME`, `EXTENSIONS` and `CONNECTIONS`;
//! - `password`: 48 hex characters, generated once;
//! - `connection.env`: what the application needs;
//! - `.applied`: the hash of the role and password the server last got.
//!
//! The project role owns its database and may create roles of its own (`CREATEROLE`; from PostgreSQL 16 only with
//! rights it holds itself). No role but the superuser connects to a database it was not given.

use serde::Serialize;

use crate::config::{Config, valid_project_name};
use crate::paths::{CA_CONTAINER_PATH, CA_HOST_PATH, NETWORK};
use crate::projects::{AnyDatabase, Engine, Kind, base_name};

/// The registry of PostgreSQL projects.
pub const PG_PROJECTS: &str = "/data/managed-postgresql/projects";
/// The container of the managed PostgreSQL, and its name on the `databases` network.
pub const PG_CONTAINER: &str = "managed-postgresql";
/// The port inside the container.
pub const PG_PORT: u16 = 5432;
/// The extensions a project may ask for. The superuser creates them; every other one stays unavailable.
pub const PG_EXTENSIONS: &[&str] = &[
    "btree_gin",
    "btree_gist",
    "citext",
    "fuzzystrmatch",
    "hstore",
    "pg_stat_statements",
    "pg_trgm",
    "pgcrypto",
    "unaccent",
    "uuid-ossp",
    "vector",
];
/// The largest connection limit a project may have, before the server's `max_connections` limits it further.
pub const MAX_CONNECTIONS: u32 = 99_999;

/// `PG_NAME_RE` (`^[a-z][a-z0-9_]{1,40}$`): a database or role name of a project.
pub fn valid_pg_name(v: &str) -> bool {
    let b = v.as_bytes();
    (2..=41).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// `_pg_extensions CSV`: validated against the allow-list, sorted, without duplicates.
pub fn extensions(list: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for e in list.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
        if !PG_EXTENSIONS.contains(&e) {
            return Err(format!(
                "the extension '{e}' is not available; allowed: {}",
                PG_EXTENSIONS.join(", ")
            ));
        }
        out.push(e.to_owned());
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// A PostgreSQL project, as `load_pg_project` reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PgProject {
    pub name: String,
    pub database: String,
    pub username: String,
    pub extensions: Vec<String>,
    /// The role's connection limit; `None` for the server's.
    pub connections: Option<u32>,
}

impl PgProject {
    /// The names `pg_create_project` gives a new project.
    pub fn new(name: &str, exts: &[String], connections: Option<u32>) -> Result<Self, String> {
        if !valid_project_name(name) {
            return Err("a project name has 2 to 24 lower-case letters, digits and dashes and is not reserved".into());
        }
        if connections.is_some_and(|n| n == 0 || n > MAX_CONNECTIONS) {
            return Err(format!(
                "the connection limit is a number from 1 to {MAX_CONNECTIONS}"
            ));
        }
        let base = base_name(name);
        Ok(Self {
            name: name.to_owned(),
            database: base.clone(),
            username: base,
            extensions: extensions(exts)?,
            connections,
        })
    }

    /// `load_pg_project`: `project.conf` of project `name`. A value the deployer would refuse means a damaged entry.
    pub fn parse(name: &str, conf: &str) -> Result<Self, String> {
        let value = |key: &str| {
            conf.lines()
                .filter_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .next_back()
                .unwrap_or("")
                .to_owned()
        };
        let damaged =
            || format!("the registry entry of the PostgreSQL project '{name}' is damaged");
        let database = value("DATABASE");
        let username = value("USERNAME");
        let csv = value("EXTENSIONS");
        let limit = value("CONNECTIONS");
        if !valid_pg_name(&database) || !valid_pg_name(&username) {
            return Err(damaged());
        }
        let connections = if limit.is_empty() {
            None
        } else {
            let n: u32 = limit.parse().map_err(|_| damaged())?;
            if n == 0 || n > MAX_CONNECTIONS || limit.starts_with('0') {
                return Err(damaged());
            }
            Some(n)
        };
        let list: Vec<String> = if csv.is_empty() {
            Vec::new()
        } else {
            csv.split(',').map(str::to_owned).collect()
        };
        if list.iter().any(|e| e.is_empty()) {
            return Err(damaged());
        }
        for e in &list {
            if !PG_EXTENSIONS.contains(&e.as_str()) {
                return Err(format!(
                    "the registry entry of the PostgreSQL project '{name}' names the unknown extension '{e}'"
                ));
            }
        }
        Ok(Self {
            name: name.to_owned(),
            database,
            username,
            extensions: list,
            connections,
        })
    }

    /// `project.conf`.
    pub fn render(&self) -> String {
        format!(
            "DATABASE={}\nUSERNAME={}\nEXTENSIONS={}\nCONNECTIONS={}",
            self.database,
            self.username,
            self.extensions.join(","),
            self.connections.map(|n| n.to_string()).unwrap_or_default()
        )
    }

    /// `_pg_project_sql`: what brings the project to its declared state. With `set_password` the password is set
    /// again. The statement with the password must not reach the server log, not even as a slow or failed one.
    pub fn sql(&self, password: &str, set_password: bool) -> String {
        let limit = self
            .connections
            .map_or_else(|| "-1".to_owned(), |n| n.to_string());
        let (u, d) = (&self.username, &self.database);
        let mut out = format!(
            "SET log_statement = 'none';\n\
             SET log_min_duration_statement = -1;\n\
             SET log_min_error_statement = panic;\n\
             SELECT 'CREATE ROLE \"{u}\" LOGIN' WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{u}') \\gexec\n\
             ALTER ROLE \"{u}\" WITH LOGIN NOSUPERUSER NOCREATEDB CREATEROLE NOREPLICATION NOBYPASSRLS INHERIT CONNECTION LIMIT {limit};\n"
        );
        if set_password {
            out.push_str(&format!("ALTER ROLE \"{u}\" PASSWORD '{password}';\n"));
        }
        out.push_str(&format!(
            "SELECT 'CREATE DATABASE \"{d}\" OWNER \"{u}\"' WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = '{d}') \\gexec\n\
             ALTER DATABASE \"{d}\" OWNER TO \"{u}\";\n\
             ALTER DATABASE \"{d}\" CONNECTION LIMIT {limit};\n\
             REVOKE ALL ON DATABASE \"{d}\" FROM PUBLIC;\n"
        ));
        out
    }

    /// What creates a project that is new: the role with its password, then the database. Unlike [`Self::sql`], which
    /// takes over a role or database that exists, both statements fail on a name that exists. Project roles may create
    /// roles, and since PostgreSQL 16 the creator of a role holds ADMIN OPTION on it, so a role another project created
    /// under this name after the check must stop the creation instead of becoming the new project's login. The role is
    /// one statement, so it exists with all its attributes or not at all; the statement with the password must not
    /// reach the server log, not even as a failed one.
    pub fn create_sql(&self, password: &str) -> (String, String) {
        let limit = self
            .connections
            .map_or_else(|| "-1".to_owned(), |n| n.to_string());
        let (u, d) = (&self.username, &self.database);
        (
            format!(
                "SET log_statement = 'none';\n\
                 SET log_min_duration_statement = -1;\n\
                 SET log_min_error_statement = panic;\n\
                 CREATE ROLE \"{u}\" WITH LOGIN NOSUPERUSER NOCREATEDB CREATEROLE NOREPLICATION NOBYPASSRLS INHERIT CONNECTION LIMIT {limit} PASSWORD '{password}';\n"
            ),
            format!(
                "CREATE DATABASE \"{d}\" OWNER \"{u}\";\n\
                 ALTER DATABASE \"{d}\" CONNECTION LIMIT {limit};\n\
                 REVOKE ALL ON DATABASE \"{d}\" FROM PUBLIC;\n"
            ),
        )
    }

    /// `_pg_write_connection`: `connection.env`, without the final line break that `write_if_changed` adds.
    pub fn connection_env(&self, password: &str, c: &Config) -> String {
        let (u, d) = (&self.username, &self.database);
        let ca = CA_CONTAINER_PATH;
        let mut out = format!(
            "# Generated by coolify-dbhost for project {name} (PostgreSQL). Do not edit; change it in coolify-rs.\n\
             # TLS is required and the server certificate must be verified: mount the host file {CA_HOST_PATH} read-only at\n\
             # {ca} in the application container.\n\
             \n\
             # Applications on this server (attached to the docker network \"{NETWORK}\")\n\
             DATABASE_URL=postgresql://{u}:{password}@{PG_CONTAINER}:{PG_PORT}/{d}?sslmode=verify-full&sslrootcert={ca}\n\
             PGHOST={PG_CONTAINER}\n\
             PGPORT={PG_PORT}\n\
             PGDATABASE={d}\n\
             PGUSER={u}\n\
             PGPASSWORD={password}\n\
             PGSSLMODE=verify-full\n\
             PGSSLROOTCERT={ca}",
            name = self.name,
        );
        let sources = c.get("POSTGRES_TRUSTED_SOURCES");
        if !sources.is_empty() {
            out.push_str(&format!(
                "\n\n# Applications outside this server, from a trusted source only ({sources}).\n\
                 # Copy {CA_HOST_PATH} to the other server and point sslrootcert at it.\n\
                 DATABASE_PUBLIC_URL=postgresql://{u}:{password}@{host}:{port}/{d}?sslmode=verify-full&sslrootcert={ca}",
                host = c.get("PUBLIC_HOST"),
                port = c.get("POSTGRES_PUBLIC_PORT"),
            ));
        }
        out
    }
}

/// `_pg_created_roles_cte`: the roles `user` created, directly or through roles it created. PostgreSQL 16 grants every
/// new role to its creator WITH ADMIN OPTION, with the bootstrap superuser as grantor; a role another project merely
/// shared is not one of them.
pub fn created_roles_cte(user: &str) -> String {
    format!(
        "WITH RECURSIVE created(oid) AS (SELECT oid FROM pg_roles WHERE rolname = '{user}' UNION SELECT m.roleid FROM pg_auth_members m JOIN created c ON m.member = c.oid WHERE m.admin_option AND m.grantor = 10) SELECT r.rolname FROM pg_roles r JOIN created USING (oid) WHERE NOT r.rolsuper AND r.oid >= 16384 AND r.rolname !~ '^pg_'"
    )
}

/// `_pg_project_roles_sql`: the roles of a project, its own and those it created, without the roles of other
/// projects (`others`).
pub fn project_roles_sql(user: &str, others: &[String]) -> String {
    let others: String = others.iter().map(|o| format!(",'{o}'")).collect();
    format!(
        "SELECT rolname FROM ({}) x WHERE rolname NOT IN (''{others})",
        created_roles_cte(user)
    )
}

/// `pg_project_databases`: its own database first, then every other one its roles own.
pub fn project_databases_sql(p: &PgProject, others: &[String]) -> String {
    format!(
        "SELECT datname FROM pg_database WHERE datname = '{d}' OR datdba IN (SELECT oid FROM pg_roles WHERE rolname IN ({roles})) ORDER BY datname <> '{d}', datname",
        d = p.database,
        roles = project_roles_sql(&p.username, others)
    )
}

/// `all_json` for PostgreSQL: each database with the project it belongs to. `owned` holds, per project, its own
/// database and every database its roles own.
pub fn pg_owners(owned: &[(PgProject, Vec<String>)], sizes: &[(String, u64)]) -> Vec<AnyDatabase> {
    sizes
        .iter()
        .map(|(db, bytes)| {
            let (project, kind) = owned.iter().find(|(_, dbs)| dbs.contains(db)).map_or(
                ("", Kind::None),
                |(p, _)| {
                    (
                        p.name.as_str(),
                        if *db == p.database {
                            Kind::Project
                        } else {
                            Kind::Copy
                        },
                    )
                },
            );
            AnyDatabase {
                engine: Engine::Postgresql,
                database: db.clone(),
                project: project.to_owned(),
                kind,
                bytes: *bytes,
            }
        })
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

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|e| (*e).to_owned()).collect()
    }

    #[test]
    fn names_extensions_and_limits_follow_pg_create_project() {
        let p = PgProject::new("shop-eu", &s(&["vector", "pg_trgm", "vector"]), Some(20)).unwrap();
        assert_eq!(p.database, "shop_eu");
        assert_eq!(p.username, "shop_eu");
        assert_eq!(p.extensions, ["pg_trgm", "vector"]);
        assert_eq!(
            p.render(),
            "DATABASE=shop_eu\nUSERNAME=shop_eu\nEXTENSIONS=pg_trgm,vector\nCONNECTIONS=20"
        );
        assert_eq!(PgProject::parse("shop-eu", &p.render()).unwrap(), p);
        assert!(
            PgProject::new("shop", &s(&["postgis"]), None)
                .unwrap_err()
                .contains("'postgis' is not available")
        );
        assert!(PgProject::new("shop", &[], Some(0)).is_err());
        assert!(PgProject::new("postgres", &[], None).is_err());
        let bare = PgProject::new("blog", &[], None).unwrap();
        assert_eq!(
            bare.render(),
            "DATABASE=blog\nUSERNAME=blog\nEXTENSIONS=\nCONNECTIONS="
        );
        assert_eq!(PgProject::parse("blog", &bare.render()).unwrap(), bare);
    }

    #[test]
    fn a_damaged_entry_is_refused() {
        for conf in [
            "DATABASE=Bad\nUSERNAME=bad\n",
            "DATABASE=ok\nUSERNAME=ok\nCONNECTIONS=0\n",
            "DATABASE=ok\nUSERNAME=ok\nCONNECTIONS=x\n",
            "DATABASE=ok\nUSERNAME=ok\nEXTENSIONS=a,,b\n",
            "DATABASE=ok\nUSERNAME=ok\nEXTENSIONS=postgis\n",
        ] {
            assert!(PgProject::parse("x", conf).is_err(), "{conf}");
        }
    }

    #[test]
    fn the_sql_matches_pg_project_sql() {
        let pw = "0".repeat(48);
        let p = PgProject::new("shop", &[], Some(20)).unwrap();
        assert_eq!(
            p.sql(&pw, true),
            format!(
                "SET log_statement = 'none';\nSET log_min_duration_statement = -1;\nSET log_min_error_statement = panic;\n\
                 SELECT 'CREATE ROLE \"shop\" LOGIN' WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'shop') \\gexec\n\
                 ALTER ROLE \"shop\" WITH LOGIN NOSUPERUSER NOCREATEDB CREATEROLE NOREPLICATION NOBYPASSRLS INHERIT CONNECTION LIMIT 20;\n\
                 ALTER ROLE \"shop\" PASSWORD '{pw}';\n\
                 SELECT 'CREATE DATABASE \"shop\" OWNER \"shop\"' WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'shop') \\gexec\n\
                 ALTER DATABASE \"shop\" OWNER TO \"shop\";\n\
                 ALTER DATABASE \"shop\" CONNECTION LIMIT 20;\n\
                 REVOKE ALL ON DATABASE \"shop\" FROM PUBLIC;\n"
            )
        );
        let again = PgProject::new("blog", &[], None).unwrap().sql(&pw, false);
        assert!(!again.contains("PASSWORD"));
        assert!(again.contains("CONNECTION LIMIT -1;"));
    }

    #[test]
    fn a_new_project_creates_its_role_and_database_and_never_takes_one_over() {
        let pw = "0".repeat(48);
        let (role, database) = PgProject::new("shop", &[], Some(20))
            .unwrap()
            .create_sql(&pw);
        assert_eq!(
            role,
            format!(
                "SET log_statement = 'none';\nSET log_min_duration_statement = -1;\nSET log_min_error_statement = panic;\n\
                 CREATE ROLE \"shop\" WITH LOGIN NOSUPERUSER NOCREATEDB CREATEROLE NOREPLICATION NOBYPASSRLS INHERIT CONNECTION LIMIT 20 PASSWORD '{pw}';\n"
            )
        );
        assert_eq!(
            database,
            "CREATE DATABASE \"shop\" OWNER \"shop\";\n\
             ALTER DATABASE \"shop\" CONNECTION LIMIT 20;\n\
             REVOKE ALL ON DATABASE \"shop\" FROM PUBLIC;\n"
        );
        // No statement that tolerates an existing name: a role created meanwhile makes the creation fail.
        for sql in [&role, &database] {
            assert!(
                !sql.contains("NOT EXISTS") && !sql.contains("gexec"),
                "{sql}"
            );
        }
        let (bare, _) = PgProject::new("blog", &[], None).unwrap().create_sql(&pw);
        assert!(bare.contains("CONNECTION LIMIT -1 PASSWORD"));
    }

    #[test]
    fn connection_env_has_the_public_url_with_trusted_sources() {
        let pw = "f".repeat(48);
        let p = PgProject::new("alpha", &[], None).unwrap();
        let local = p.connection_env(&pw, &config(""));
        assert!(local.contains(&format!(
            "\nDATABASE_URL=postgresql://alpha:{pw}@managed-postgresql:5432/alpha?sslmode=verify-full&sslrootcert=/etc/ssl/certs/coolify-dbhost-ca.pem\n"
        )));
        assert!(local.ends_with("PGSSLROOTCERT=/etc/ssl/certs/coolify-dbhost-ca.pem"));
        assert!(!local.contains("PUBLIC"));
        let public = p.connection_env(
            &pw,
            &config("POSTGRES_TRUSTED_SOURCES=203.0.113.7\nPUBLIC_HOST=db.example.com\n"),
        );
        assert!(public.ends_with(&format!(
            "DATABASE_PUBLIC_URL=postgresql://alpha:{pw}@db.example.com:25061/alpha?sslmode=verify-full&sslrootcert=/etc/ssl/certs/coolify-dbhost-ca.pem"
        )));
    }

    #[test]
    fn roles_of_a_project_leave_other_projects_alone() {
        let sql = project_roles_sql("shop", &s(&["blog", "crm"]));
        assert!(sql.starts_with("SELECT rolname FROM (WITH RECURSIVE created(oid) AS (SELECT oid FROM pg_roles WHERE rolname = 'shop'"));
        assert!(sql.ends_with("x WHERE rolname NOT IN ('','blog','crm')"));
        let p = PgProject::new("shop", &[], None).unwrap();
        assert!(project_databases_sql(&p, &[]).ends_with("ORDER BY datname <> 'shop', datname"));
    }

    #[test]
    fn owners_tell_projects_copies_and_strays_apart() {
        let shop = PgProject::new("shop", &[], None).unwrap();
        let rows = pg_owners(
            &[(shop, s(&["shop", "shop_pitr"]))],
            &[
                ("loose".into(), 1),
                ("shop".into(), 2),
                ("shop_pitr".into(), 3),
            ],
        );
        let kinds: Vec<_> = rows.iter().map(|r| (r.project.as_str(), r.kind)).collect();
        assert_eq!(
            kinds,
            [
                ("", Kind::None),
                ("shop", Kind::Project),
                ("shop", Kind::Copy)
            ]
        );
    }
}
