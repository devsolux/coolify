//! A new installation's database: the baseline schema and the upstream `migrations` rows.
//!
//! `php artisan migrate` builds the same schema by running upstream's migrations; here the dump of
//! the result is loaded. Creation only ever runs on a database with no tables. Anything else is
//! refused without changing it, so an existing Coolify database can never be overwritten.

use sqlx::{Connection, PgConnection};

use crate::{DbError, DbResult};

/// `pg_dump --schema-only` of a fresh Coolify v4.7.9 database, the compatibility baseline. Coolify
/// v4.7.10 creates the same schema (docs/UPSTREAM_BASELINE.md).
pub const SCHEMA_SQL: &str = include_str!("../../../compat/baseline/upstream-4.7.9-schema.sql");
/// The `migrations` rows and sequence value of that dump: the 531 of v4.7.9.
pub const MIGRATIONS_SQL: &str =
    include_str!("../../../compat/baseline/upstream-4.7.9-migrations.sql");

/// [`SCHEMA_SQL`] with its `CHECK ... IN` constraints as upstream's migrations write them.
///
/// The dump renders them as `ANY ((ARRAY['a'::character varying, ...])::text[])`. Postgres parses
/// that text into a different expression than `col IN ('a', ...)` on a `varchar` column, so loading
/// it as it is makes `pg_dump` of the result differ from upstream's. The rules are the same.
pub fn schema_sql() -> String {
    let check = regex::Regex::new(
        r"CHECK \(\(\((\w+)\)::text = ANY \(\(ARRAY\[((?:'[^']*'::character varying(?:, )?)+)\]\)::text\[\]\)\)\)",
    )
    .ok();
    let item = regex::Regex::new(r"'([^']*)'::character varying").ok();
    let (Some(check), Some(item)) = (check, item) else {
        return SCHEMA_SQL.to_owned();
    };
    check
        .replace_all(SCHEMA_SQL, |c: &regex::Captures<'_>| {
            let values: Vec<String> = item
                .captures_iter(&c[2])
                .map(|v| format!("'{}'", &v[1]))
                .collect();
            format!("CHECK (\"{}\" IN ({}))", &c[1], values.join(", "))
        })
        .into_owned()
}

/// Held for the length of the transaction: two starting containers must not both create the schema.
const LOCK_KEY: i64 = 0x0063_6f6f_6c69_6679;

/// Why a database has to be left alone, or that something failed while looking at it.
#[derive(Debug, thiserror::Error)]
pub enum BootstrapError {
    #[error(
        "refusing to create the schema: the database already holds {relations} tables or other objects. \
         Schema creation only runs on an empty database"
    )]
    NotEmpty { relations: i64 },
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

const USER_RELATIONS: &str = "SELECT count(*) FROM pg_catalog.pg_class c \
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') \
       AND n.nspname NOT LIKE 'pg\\_toast%' AND n.nspname NOT LIKE 'pg\\_temp%' \
       AND c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S')";

/// Tables, views and sequences outside the system schemas, in every schema.
pub async fn user_relations(conn: &mut PgConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(USER_RELATIONS).fetch_one(conn).await
}

/// Creates the baseline schema and fills `migrations`. Refuses a database that has any table.
/// The check and the creation are one transaction: a failure leaves the database empty.
pub async fn create_schema(url: &str) -> Result<(), BootstrapError> {
    // The dump changes search_path for its session, so this connection is not reused.
    let mut conn = PgConnection::connect(url).await?;
    let mut tx = conn.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    let relations = user_relations(&mut tx).await?;
    if relations > 0 {
        tx.rollback().await?;
        return Err(BootstrapError::NotEmpty { relations });
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(schema_sql()))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(MIGRATIONS_SQL).execute(&mut *tx).await?;
    tx.commit().await?;
    conn.close().await.ok();
    Ok(())
}

/// What [`prepare`] found.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Prepared {
    /// The database was empty and now holds the baseline.
    Created,
    /// The database already had tables. They were not touched.
    Existing,
}

/// The startup step of an installed server: an empty database gets the baseline, any other is left
/// as it is and goes on to the schema guard of [`crate::Db::connect`].
pub async fn prepare(url: &str) -> DbResult<Prepared> {
    let mut conn = PgConnection::connect(url).await?;
    let relations = user_relations(&mut conn).await?;
    conn.close().await.ok();
    if relations > 0 {
        return Ok(Prepared::Existing);
    }
    match create_schema(url).await {
        Ok(()) => Ok(Prepared::Created),
        // Another container created it between the check and the lock.
        Err(BootstrapError::NotEmpty { .. }) => Ok(Prepared::Existing),
        Err(BootstrapError::Database(e)) => Err(DbError::from(e)),
    }
}

/// A schema change of a later coolify-rs release: a name for the `migrations` table and its SQL.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    pub name: &'static str,
    pub sql: &'static str,
    /// Laravel's `$withinTransaction`. When false the statements of `sql` (separated by `;`) run
    /// one by one outside a transaction, as `CREATE INDEX CONCURRENTLY` requires, and the
    /// `migrations` row is written after them.
    pub transaction: bool,
}

impl Migration {
    /// A migration that runs in a transaction with its `migrations` row (Laravel's default).
    pub const fn new(name: &'static str, sql: &'static str) -> Self {
        Self {
            name,
            sql,
            transaction: true,
        }
    }

    /// A migration with `public $withinTransaction = false`.
    pub const fn without_transaction(name: &'static str, sql: &'static str) -> Self {
        Self {
            name,
            sql,
            transaction: false,
        }
    }
}

/// Upstream's migrations after the baseline, and schema changes of later coolify-rs releases, in
/// name order, the order in which `php artisan migrate` runs pending migrations. A release that
/// changes the schema adds its entry here and its name to `compat/baseline/supported-migrations.txt`.
/// Upgrades apply them at startup, after `upgrade.sh` has taken its backup. Entries the `migrations`
/// table already lists are skipped.
///
/// Empty in coolify-rs 1.0.0: [`SCHEMA_SQL`] is the baseline, and the Coolify releases this build
/// takes over, v4.7.9 and v4.7.10, have its migrations and no others. A database older than the
/// baseline lacks some of them: [`missing_after`] lists them, and `boot` then leaves it unchanged.
pub const MIGRATIONS: &[Migration] = &[];

/// The migrations this build supports that the database at `url` lacks and `migrations` does not
/// add: empty for a database `boot` can bring to this build's schema. Any other database is older
/// than the Coolify releases this build takes over; `boot` applies nothing to it, so it stays as the
/// Coolify release that created it left it, and the schema guard serves it read-only.
pub async fn missing_after(url: &str, migrations: &[Migration]) -> DbResult<Vec<String>> {
    let mut conn = PgConnection::connect(url).await?;
    let applied: Vec<String> = sqlx::query_scalar("SELECT migration FROM migrations")
        .fetch_all(&mut conn)
        .await
        .map_err(|e| DbError::Schema(format!("cannot read upstream migrations table: {e}")))?;
    conn.close().await.ok();
    let applied: std::collections::BTreeSet<String> = applied.into_iter().collect();
    Ok(crate::schema::supported_migrations()
        .into_iter()
        .filter(|m| !applied.contains(m) && !migrations.iter().any(|x| x.name == m.as_str()))
        .collect())
}

/// Runs the entries of `migrations` the `migrations` table does not list, each in a transaction
/// with its row, under one new batch number as `php artisan migrate` does. Returns the names run.
pub async fn apply_migrations(url: &str, migrations: &[Migration]) -> DbResult<Vec<String>> {
    let mut conn = PgConnection::connect(url).await?;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(LOCK_KEY)
        .execute(&mut conn)
        .await?;
    let batch: i32 = sqlx::query_scalar("SELECT COALESCE(MAX(batch), 0) + 1 FROM migrations")
        .fetch_one(&mut conn)
        .await?;
    let mut ran = Vec::new();
    for migration in migrations {
        if migration.transaction {
            // v4.7.9 `Migration` command: Postgres rolls back the migration of a deadlock
            // (40P01) with another session, so it is started again, up to three attempts.
            let mut attempt: u64 = 1;
            let applied = loop {
                match apply_in_transaction(&mut conn, migration, batch).await {
                    Err(e) if is_deadlock(&e) && attempt < DEADLOCK_ATTEMPTS => {
                        tracing::warn!(
                            migration = migration.name,
                            "Migration deadlocked with another database session, retrying ({attempt}/{DEADLOCK_ATTEMPTS})."
                        );
                        tokio::time::sleep(std::time::Duration::from_secs(5 * attempt)).await;
                        attempt += 1;
                    }
                    result => break result?,
                }
            };
            if !applied {
                continue;
            }
        } else {
            if is_listed(&mut conn, migration.name).await? {
                continue;
            }
            // One statement per round trip: several in one query string are an implicit
            // transaction, which `CREATE INDEX CONCURRENTLY` refuses.
            for statement in migration
                .sql
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                sqlx::raw_sql(statement).execute(&mut conn).await?;
            }
            log_migration(&mut conn, migration.name, batch).await?;
        }
        ran.push(migration.name.to_owned());
    }
    conn.close().await.ok();
    Ok(ran)
}

/// `Migration::DEADLOCK_ATTEMPTS`.
const DEADLOCK_ATTEMPTS: u64 = 3;

/// A `QueryException` with SQLSTATE 40P01.
fn is_deadlock(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("40P01"))
}

/// One migration and its `migrations` row in a transaction. `false` when the table lists it.
async fn apply_in_transaction(
    conn: &mut PgConnection,
    migration: &Migration,
    batch: i32,
) -> Result<bool, sqlx::Error> {
    let mut tx = conn.begin().await?;
    if is_listed(&mut tx, migration.name).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    if !migration.sql.trim().is_empty() {
        sqlx::raw_sql(migration.sql).execute(&mut *tx).await?;
    }
    log_migration(&mut tx, migration.name, batch).await?;
    tx.commit().await?;
    Ok(true)
}

async fn is_listed(conn: &mut PgConnection, name: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM migrations WHERE migration = $1)")
        .bind(name)
        .fetch_one(conn)
        .await
}

async fn log_migration(conn: &mut PgConnection, name: &str, batch: i32) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO migrations (migration, batch) VALUES ($1, $2)")
        .bind(name)
        .bind(batch)
        .execute(conn)
        .await
        .map(|_| ())
}
