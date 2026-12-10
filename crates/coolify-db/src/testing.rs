//! Per-test databases loaded with the upstream baseline schema, Coolify v4.7.9 (which v4.7.10
//! shares), as `coolify-rs boot` creates it on an empty database.
//!
//! Requires `COOLIFY_RS_TEST_DATABASE_URL` (an admin connection, e.g. the
//! `compose.yaml` Postgres). Missing infrastructure is a hard failure, never
//! a silent pass.

// Test-only helper: failing loudly is the intended behaviour.
#![allow(clippy::expect_used, clippy::panic)]

use std::time::Duration;

use rand::RngExt;
use sqlx::{Connection, Executor, PgConnection};

use crate::{Db, DbConfig};

/// A database from a Coolify release older than the ones coolify-rs takes over: the baseline
/// without `teams.is_two_factor_required` and its migration. For the tests of the guard's refusal:
/// load it with [`UnguardedDb::new`], since [`TestDb::new`] connects through the guard.
pub const OLDER_COOLIFY_SQL: &str = "DELETE FROM migrations \
     WHERE migration = '2026_10_25_115811_add_is_two_factor_required_to_teams_table'; \
     ALTER TABLE teams DROP COLUMN is_two_factor_required;";

/// A test database, connected through the schema guard. It is dropped when the value goes out of
/// scope, or with [`TestDb::drop_db`], unless its test failed (see [`Cleanup`]).
#[derive(Debug)]
pub struct TestDb {
    pub db: Db,
    pub name: String,
    // Last, so that the pool goes before the database.
    cleanup: Cleanup,
}

/// Drops a test database when it goes out of scope, unless the thread is panicking: a failed test
/// leaves its database behind for inspection. The dev Postgres keeps its data on a tmpfs, which
/// the databases of passing tests used to fill.
struct Cleanup {
    name: String,
    admin_url: String,
}

impl Cleanup {
    /// Drops the database now and waits for it.
    async fn run(mut self) {
        let (name, admin_url) = self.take();
        drop_database(&admin_url, &name).await;
    }

    /// The database's name and the admin URL; afterwards dropping `self` does nothing.
    fn take(&mut self) -> (String, String) {
        (
            std::mem::take(&mut self.name),
            std::mem::take(&mut self.admin_url),
        )
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.name.is_empty() || std::thread::panicking() {
            return;
        }
        let (name, admin_url) = self.take();
        // On a thread and a runtime of its own: the test's runtime may run on this thread, and it
        // must not wait for itself. A failure to drop leaves the database, as a failed test does.
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|runtime| runtime.block_on(drop_database(&admin_url, &name)))
        })
        .join();
    }
}

// Without the admin URL, which holds the password.
impl std::fmt::Debug for Cleanup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cleanup")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn admin_url() -> String {
    std::env::var("COOLIFY_RS_TEST_DATABASE_URL").unwrap_or_else(|_| {
        panic!(
            "COOLIFY_RS_TEST_DATABASE_URL is not set. Start the dev database with \
             `docker compose up -d --wait` and run tests via scripts/test.sh"
        )
    })
}

fn with_database(url: &str, name: &str) -> String {
    match url.rfind('/') {
        Some(i) if !url[..i].ends_with('/') => format!("{}/{name}", &url[..i]),
        _ => format!("{url}/{name}"),
    }
}

/// A test database loaded like [`TestDb::new`] loads it, without a connection through the schema
/// guard: for the tests of what the guard refuses. Dropped like a [`TestDb`].
#[derive(Debug)]
pub struct UnguardedDb {
    pub name: String,
    pub url: String,
    cleanup: Cleanup,
}

impl UnguardedDb {
    /// Creates a fresh database with the upstream schema as `coolify-rs boot` creates it (the
    /// baseline dump, its migrations table, then `bootstrap::MIGRATIONS`), and `seed_sql` applied.
    pub async fn new(seed_sql: &str) -> Self {
        let admin_url = admin_url();
        let name = format!("t_{:016x}", rand::rng().random::<u64>());
        let mut admin = PgConnection::connect(&admin_url)
            .await
            .expect("connect admin database");
        admin
            .execute(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .await
            .expect("create test database");
        // From here on the database goes with the value, or stays if this or the test panics.
        let cleanup = Cleanup {
            name: name.clone(),
            admin_url: admin_url.clone(),
        };
        // Names the test that made it (libtest names the thread after the test), so a database
        // a failed test left behind can be traced to it: `\l+` or `shobj_description`.
        if let Some(test) = std::thread::current().name() {
            admin
                .execute(sqlx::AssertSqlSafe(format!(
                    "COMMENT ON DATABASE {name} IS '{}'",
                    test.replace('\'', "''")
                )))
                .await
                .expect("comment test database");
        }
        drop(admin);

        let url = with_database(&admin_url, &name);
        // The dump changes search_path for its session; use a throwaway connection.
        let mut conn = PgConnection::connect(&url)
            .await
            .expect("connect test database");
        sqlx::raw_sql(sqlx::AssertSqlSafe(crate::bootstrap::schema_sql()))
            .execute(&mut conn)
            .await
            .expect("load baseline schema");
        sqlx::raw_sql(crate::bootstrap::MIGRATIONS_SQL)
            .execute(&mut conn)
            .await
            .expect("load migrations table");
        conn.close().await.ok();
        crate::bootstrap::apply_migrations(&url, crate::bootstrap::MIGRATIONS)
            .await
            .expect("apply bootstrap migrations");
        let mut conn = PgConnection::connect(&url)
            .await
            .expect("reconnect test database");
        sqlx::raw_sql(sqlx::AssertSqlSafe(seed_sql))
            .execute(&mut conn)
            .await
            .expect("apply seed");
        conn.close().await.ok();
        Self { name, url, cleanup }
    }

    /// Drops the database now and waits for it.
    pub async fn drop_db(self) {
        self.cleanup.run().await;
    }
}

async fn drop_database(admin_url: &str, name: &str) {
    if let Ok(mut admin) = PgConnection::connect(admin_url).await {
        let _ = admin
            .execute(sqlx::AssertSqlSafe(format!(
                "DROP DATABASE IF EXISTS {name} WITH (FORCE)"
            )))
            .await;
    }
}

impl TestDb {
    /// Creates a fresh database like [`UnguardedDb::new`] and connects to it through the schema
    /// guard.
    pub async fn new(seed_sql: &str) -> Self {
        let UnguardedDb { name, url, cleanup } = UnguardedDb::new(seed_sql).await;
        let db = Db::connect(&DbConfig {
            url,
            max_connections: 5,
            acquire_timeout: Duration::from_secs(10),
            allow_unknown_schema: false,
        })
        .await
        .expect("connect Db");
        Self { db, name, cleanup }
    }

    /// Closes the pool, then drops the database and waits for it. Going out of scope drops it too,
    /// without waiting for the pool.
    pub async fn drop_db(self) {
        let TestDb { db, cleanup, .. } = self;
        db.pool().close().await;
        cleanup.run().await;
    }
}
