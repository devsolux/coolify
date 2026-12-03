//! `shared_environment_variables` for every scope, and `tags`.

use chrono::NaiveDateTime;

use crate::records::{Record, parse_row};
use crate::{Db, DbError, DbResult};

/// The scope of a shared variable: its `type` and the owning row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Team,
    Project(i64),
    Environment(i64),
    Server(i64),
}

impl Scope {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Team => "team",
            Self::Project(_) => "project",
            Self::Environment(_) => "environment",
            Self::Server(_) => "server",
        }
    }

    /// (project_id, environment_id, server_id) columns.
    pub fn columns(self) -> (Option<i64>, Option<i64>, Option<i64>) {
        match self {
            Self::Team => (None, None, None),
            Self::Project(p) => (Some(p), None, None),
            Self::Environment(e) => (None, Some(e), None),
            Self::Server(s) => (None, None, Some(s)),
        }
    }
}

fn decode(text: &str) -> DbResult<Record> {
    parse_row(text).map_err(|e| DbError::Schema(format!("decoding shared variable: {e}")))
}

/// `findEnvInScope` compares only the scope's own column: the owner columns of the other scopes
/// are bound as NULL, which matches any row.
macro_rules! in_scope {
    () => {
        "($3::bigint IS NULL OR project_id = $3) \
         AND ($4::bigint IS NULL OR environment_id = $4) \
         AND ($5::bigint IS NULL OR server_id = $5)"
    };
}

/// `listEnvs`: `ownedByCurrentTeamAPI`, the type and scope, ordered by id.
pub async fn list(db: &Db, team_id: i64, scope: Scope) -> DbResult<Vec<Record>> {
    let (project, environment, server) = scope.columns();
    let rows: Vec<String> = sqlx::query_scalar(concat!(
        "SELECT row_to_json(e)::text FROM shared_environment_variables e \
         WHERE team_id = $1 AND type = $2 AND ",
        in_scope!(),
        " ORDER BY id"
    ))
    .bind(team_id)
    .bind(scope.kind())
    .bind(project)
    .bind(environment)
    .bind(server)
    .fetch_all(db.pool())
    .await?;
    rows.iter().map(|t| decode(t)).collect()
}

/// `findEnvInScope`.
pub async fn find(db: &Db, team_id: i64, scope: Scope, id: i64) -> DbResult<Option<Record>> {
    let (project, environment, server) = scope.columns();
    let row: Option<String> = sqlx::query_scalar(concat!(
        "SELECT row_to_json(e)::text FROM shared_environment_variables e \
         WHERE team_id = $1 AND type = $2 AND ",
        in_scope!(),
        " AND id = $6 LIMIT 1"
    ))
    .bind(team_id)
    .bind(scope.kind())
    .bind(project)
    .bind(environment)
    .bind(server)
    .bind(id)
    .fetch_optional(db.pool())
    .await?;
    row.as_deref().map(decode).transpose()
}

/// `keyExistsInScope`.
pub async fn key_exists(
    db: &Db,
    team_id: i64,
    scope: Scope,
    key: &str,
    except: Option<i64>,
) -> DbResult<bool> {
    // `keyExistsInScope` also requires the owner columns of the other scopes to be NULL.
    let (project, environment, server) = scope.columns();
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM shared_environment_variables WHERE team_id = $1 AND type = $2 AND key = $3 \
         AND project_id IS NOT DISTINCT FROM $4::bigint \
         AND environment_id IS NOT DISTINCT FROM $5::bigint \
         AND server_id IS NOT DISTINCT FROM $6::bigint \
         AND ($7::bigint IS NULL OR id <> $7))",
    )
    .bind(team_id)
    .bind(scope.kind())
    .bind(key)
    .bind(project)
    .bind(environment)
    .bind(server)
    .bind(except)
    .fetch_one(db.pool())
    .await?)
}

/// `SharedEnvironmentVariable::create`.
#[derive(Debug)]
pub struct NewShared<'a> {
    pub team_id: i64,
    pub key: &'a str,
    pub value_encrypted: Option<&'a str>,
    pub is_literal: bool,
    pub is_multiline: bool,
    pub is_shown_once: bool,
    pub comment: Option<&'a str>,
}

pub async fn create(db: &Db, scope: Scope, n: &NewShared<'_>, now: NaiveDateTime) -> DbResult<i64> {
    db.ensure_writable()?;
    let (p, e, s) = scope.columns();
    Ok(sqlx::query_scalar(
        "INSERT INTO shared_environment_variables (key, value, is_literal, is_multiline, is_shown_once, comment, \
         type, team_id, project_id, environment_id, server_id, updated_at, created_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$12) RETURNING id",
    )
    .bind(n.key)
    .bind(n.value_encrypted)
    .bind(n.is_literal)
    .bind(n.is_multiline)
    .bind(n.is_shown_once)
    .bind(n.comment)
    .bind(scope.kind())
    .bind(n.team_id)
    .bind(p)
    .bind(e)
    .bind(s)
    .bind(now)
    .fetch_one(db.pool())
    .await?)
}

// ── tags ──────────────────────────────────────────────────────────────

fn tag_decode(text: &str) -> DbResult<Record> {
    parse_row(text).map_err(|e| DbError::Schema(format!("decoding tag: {e}")))
}

/// `Tag::where('team_id', ...)->orderBy('name')`.
pub async fn tags(db: &Db, team_id: i64) -> DbResult<Vec<Record>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT row_to_json(t)::text FROM tags t WHERE team_id = $1 ORDER BY name",
    )
    .bind(team_id)
    .fetch_all(db.pool())
    .await?;
    rows.iter().map(|t| tag_decode(t)).collect()
}

pub async fn find_tag(db: &Db, team_id: i64, uuid: &str) -> DbResult<Option<Record>> {
    let row: Option<String> = sqlx::query_scalar(
        "SELECT row_to_json(t)::text FROM tags t WHERE team_id = $1 AND uuid = $2 LIMIT 1",
    )
    .bind(team_id)
    .bind(uuid)
    .fetch_optional(db.pool())
    .await?;
    row.as_deref().map(tag_decode).transpose()
}

pub async fn tag_name_exists(
    db: &Db,
    team_id: i64,
    name: &str,
    except: Option<i64>,
) -> DbResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tags WHERE team_id = $1 AND name = $2 AND ($3::bigint IS NULL OR id <> $3))",
    )
    .bind(team_id)
    .bind(name)
    .bind(except)
    .fetch_one(db.pool())
    .await?)
}

/// `Tag::create`: `None` when the unique constraint refused it.
pub async fn create_tag(
    db: &Db,
    team_id: i64,
    uuid: &str,
    name: &str,
    now: NaiveDateTime,
) -> DbResult<Option<Record>> {
    db.ensure_writable()?;
    let row: Option<String> = sqlx::query_scalar(
        "INSERT INTO tags (uuid, name, team_id, created_at, updated_at) VALUES ($1,$2,$3,$4,$4) \
         ON CONFLICT DO NOTHING RETURNING row_to_json(tags)::text",
    )
    .bind(uuid)
    .bind(name)
    .bind(team_id)
    .bind(now)
    .fetch_optional(db.pool())
    .await?;
    row.as_deref().map(tag_decode).transpose()
}

pub async fn rename_tag(
    db: &Db,
    id: i64,
    name: &str,
    now: NaiveDateTime,
) -> DbResult<Option<Record>> {
    db.ensure_writable()?;
    let row: Option<String> = sqlx::query_scalar(
        "UPDATE tags SET name = $2, updated_at = $3 WHERE id = $1 RETURNING row_to_json(tags)::text",
    )
    .bind(id)
    .bind(name)
    .bind(now)
    .fetch_optional(db.pool())
    .await?;
    row.as_deref().map(tag_decode).transpose()
}

pub async fn delete_tag(db: &Db, id: i64) -> DbResult<()> {
    db.ensure_writable()?;
    sqlx::query("DELETE FROM tags WHERE id = $1")
        .bind(id)
        .execute(db.pool())
        .await?;
    Ok(())
}
