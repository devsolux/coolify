//! The `coolify_rs_dbhosts` schema (ADR 0016, section 9). Coolify's migrations and coolify-rs's schema guard
//! only look at `public`, so this schema is invisible to both. Nothing here references Coolify's tables: a
//! server id is a plain number, so Coolify can take the database back and deleting a server is never blocked
//! by a row here.
//!
//! It is created at startup while the feature is on, and only then: a database that never had it stays
//! without it.

use coolify_db::Db;

const SCHEMA: &str = "
CREATE SCHEMA IF NOT EXISTS coolify_rs_dbhosts;
CREATE TABLE IF NOT EXISTS coolify_rs_dbhosts.hosts (
    id bigserial PRIMARY KEY,
    uuid text NOT NULL UNIQUE,
    server_id bigint NOT NULL UNIQUE,
    team_id bigint NOT NULL,
    state text NOT NULL,
    agent_sha256 text,
    server_ident text,
    engines jsonb NOT NULL DEFAULT '{}',
    enrolled_by bigint,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS coolify_rs_dbhosts.observations (
    server_id bigint NOT NULL,
    kind text NOT NULL,
    payload jsonb,
    error text,
    observed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (server_id, kind)
);
CREATE TABLE IF NOT EXISTS coolify_rs_dbhosts.jobs (
    id text PRIMARY KEY,
    server_id bigint NOT NULL,
    team_id bigint NOT NULL,
    user_id bigint,
    action text NOT NULL,
    summary jsonb NOT NULL DEFAULT '{}',
    state text NOT NULL,
    exit_code integer,
    progress jsonb,
    result jsonb,
    host_offset bigint NOT NULL DEFAULT 0,
    created_at timestamptz NOT NULL DEFAULT now(),
    started_at timestamptz,
    finished_at timestamptz
);
CREATE INDEX IF NOT EXISTS jobs_server_created ON coolify_rs_dbhosts.jobs (server_id, created_at DESC);
CREATE TABLE IF NOT EXISTS coolify_rs_dbhosts.job_lines (
    job_id text NOT NULL REFERENCES coolify_rs_dbhosts.jobs (id) ON DELETE CASCADE,
    seq integer NOT NULL,
    ts timestamptz NOT NULL,
    level text NOT NULL,
    component text NOT NULL,
    msg text NOT NULL,
    PRIMARY KEY (job_id, seq)
);
CREATE TABLE IF NOT EXISTS coolify_rs_dbhosts.audit (
    id bigserial PRIMARY KEY,
    server_id bigint NOT NULL,
    team_id bigint NOT NULL,
    user_id bigint,
    action text NOT NULL,
    target text NOT NULL DEFAULT '',
    outcome text NOT NULL,
    ip text,
    user_agent text,
    created_at timestamptz NOT NULL DEFAULT now()
);
";

/// Creates the schema when missing.
pub async fn migrate(db: &Db) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(SCHEMA).execute(db.pool()).await?;
    Ok(())
}

/// Whether the schema exists: hosts may have been enrolled while the feature was on.
pub async fn exists(db: &Db) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>("SELECT to_regclass('coolify_rs_dbhosts.hosts') IS NOT NULL")
        .fetch_one(db.pool())
        .await
}
