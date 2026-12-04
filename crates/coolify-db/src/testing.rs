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

#[derive(Debug)]
pub struct TestDb {
    pub db: Db,
    pub name: String,
    admin_url: String,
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
/// guard: for the tests of what the guard refuses.
#[derive(Debug)]
pub struct UnguardedDb {
    pub name: String,
    pub url: String,
    admin_url: String,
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
        Self {
            name,
            url,
            admin_url,
        }
    }

    /// Drops the database.
    pub async fn drop_db(self) {
        drop_database(&self.admin_url, &self.name).await;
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
        let UnguardedDb {
            name,
            url,
            admin_url,
        } = UnguardedDb::new(seed_sql).await;
        let db = Db::connect(&DbConfig {
            url,
            max_connections: 5,
            acquire_timeout: Duration::from_secs(10),
            allow_unknown_schema: false,
        })
        .await
        .expect("connect Db");
        Self {
            db,
            name,
            admin_url,
        }
    }

    /// Drops the database. Call at the end of a test (failed tests leave it
    /// behind for inspection; the dev Postgres uses tmpfs).
    pub async fn drop_db(self) {
        let TestDb {
            db,
            name,
            admin_url,
        } = self;
        db.pool().close().await;
        drop_database(&admin_url, &name).await;
    }
}
