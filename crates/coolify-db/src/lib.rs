//! Access to an upstream-compatible Coolify PostgreSQL database.
//!
//! coolify-rs adopts the upstream schema as-is and never runs DDL against it
//! (docs/DATABASE_COMPATIBILITY.md). Every query names its table explicitly,
//! scopes by team where upstream does, and writes rows exactly as upstream's
//! models would (including model-event side effects such as the default
//! `production` environment of a new project).
//!
//! Queries add no `ORDER BY` where upstream has none: results then come in the
//! same (heap) order upstream returns, which differential tests compare byte
//! for byte.

pub mod access;
pub mod application_ops;
pub mod applications;
pub mod audit;
pub mod auth;
pub mod auth_pages;
pub mod bootstrap;
pub mod canvas;
pub mod cloud;
pub mod compose;
pub mod dashboard;
pub mod database_pages;
pub mod database_parts;
pub mod database_specs;
pub mod databases;
pub mod deployment_queue;
pub mod destinations;
pub mod environment_variables;
pub mod git_sources;
pub mod github_runners;
pub mod image_scans;
pub mod instance;
pub mod instance_jobs;
pub mod instance_settings;
pub mod integration_tokens;
pub mod managed_dns;
pub mod notification_settings;
pub mod private_keys;
pub mod profile;
pub mod projects;
pub mod records;
pub mod resource_envs;
pub mod resource_ops;
pub mod scheduled_jobs;
pub mod scheduled_tasks;
pub mod schema;
pub mod secret_managers;
pub mod server_claims;
pub mod server_ops;
pub mod servers;
pub mod service_parts;
pub mod services;
pub mod shared_variables;
pub mod ssh_host_keys;
pub mod stars;
pub mod storages;
pub mod tag_pages;
pub mod tags;
pub mod team_pages;
pub mod teams;
#[cfg(feature = "testing")]
pub mod testing;
pub mod traffic;
pub mod ui_servers;
pub mod users;
pub mod volume_backups;
pub mod worker_host;

use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgPool};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("schema guard: {0}")]
    Schema(String),
    #[error("writes are disabled: {0}")]
    ReadOnly(String),
}

pub type DbResult<T> = Result<T, DbError>;

/// Handle to the database plus what the schema guard learned at startup.
#[derive(Debug, Clone)]
pub struct Db {
    pool: PgPool,
    schema: schema::SchemaInfo,
}

/// The connection settings. `url` holds the database password, so `Debug` leaves it out.
#[derive(Clone)]
pub struct DbConfig {
    pub url: String,
    pub max_connections: u32,
    pub acquire_timeout: Duration,
    /// Permit writes even if the database has upstream migrations this build
    /// does not know about (COOLIFY_RS_ALLOW_UNKNOWN_SCHEMA).
    pub allow_unknown_schema: bool,
}

impl std::fmt::Debug for DbConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbConfig")
            .field("max_connections", &self.max_connections)
            .field("acquire_timeout", &self.acquire_timeout)
            .field("allow_unknown_schema", &self.allow_unknown_schema)
            .finish_non_exhaustive()
    }
}

impl Db {
    pub async fn connect(cfg: &DbConfig) -> DbResult<Self> {
        let opts: PgConnectOptions = cfg
            .url
            .parse::<PgConnectOptions>()?
            // Upstream writes naive timestamps in UTC (config/database.php:37).
            .options([("timezone", "UTC")])
            .log_statements(tracing::log::LevelFilter::Debug);
        let pool = PgPoolOptions::new()
            .max_connections(cfg.max_connections)
            .acquire_timeout(cfg.acquire_timeout)
            .connect_with(opts)
            .await?;
        let schema = schema::inspect(&pool, cfg.allow_unknown_schema).await?;
        Ok(Self { pool, schema })
    }

    /// A handle that never connects: every query fails, and writes are refused. For tools that run
    /// without a database, such as `coolify-rs plugin check`. Needs a tokio runtime.
    pub fn unconnected() -> Self {
        let opts = PgConnectOptions::new().host("unconnected.invalid").port(1);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(100))
            .connect_lazy_with(opts);
        let schema = schema::SchemaInfo {
            read_only_reason: Some("there is no database".into()),
            ..Default::default()
        };
        Self { pool, schema }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub fn schema(&self) -> &schema::SchemaInfo {
        &self.schema
    }

    /// Fails unless the schema guard allows writes.
    pub fn ensure_writable(&self) -> DbResult<()> {
        match &self.schema.read_only_reason {
            None => Ok(()),
            Some(reason) => Err(DbError::ReadOnly(reason.clone())),
        }
    }

    pub async fn ping(&self) -> DbResult<()> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_config_debug_leaves_out_the_password() {
        let cfg = DbConfig {
            url: "postgres://coolify:s3cret-pass@db:5432/coolify".into(),
            max_connections: 4,
            acquire_timeout: Duration::from_secs(5),
            allow_unknown_schema: false,
        };
        let shown = format!("{cfg:?}");
        assert!(!shown.contains("s3cret-pass"), "{shown}");
        assert!(!shown.contains("postgres://"), "{shown}");
    }
}
