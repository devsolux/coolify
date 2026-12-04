//! Schema creation for a new installation. Every database here is created by the test itself on the
//! dev Postgres (`COOLIFY_RS_TEST_DATABASE_URL`) and dropped at the end.
#![cfg(feature = "testing")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use coolify_db::bootstrap::{self, BootstrapError, Migration, Prepared};
use coolify_db::testing::TestDb;
use rand::RngExt;
use sqlx::{Connection, Executor, PgConnection};

fn admin_url() -> String {
    std::env::var("COOLIFY_RS_TEST_DATABASE_URL").expect("COOLIFY_RS_TEST_DATABASE_URL")
}

fn url_of(name: &str) -> String {
    let admin = admin_url();
    let i = admin.rfind('/').expect("database url");
    format!("{}/{name}", &admin[..i])
}

struct Empty(String);

impl Empty {
    async fn new() -> Self {
        let name = format!("t_boot_{:016x}", rand::rng().random::<u64>());
        let mut admin = PgConnection::connect(&admin_url()).await.unwrap();
        admin
            .execute(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .await
            .unwrap();
        Self(name)
    }

    fn url(&self) -> String {
        url_of(&self.0)
    }

    async fn drop_db(self) {
        let mut admin = PgConnection::connect(&admin_url()).await.unwrap();
        admin
            .execute(sqlx::AssertSqlSafe(format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.0
            )))
            .await
            .unwrap();
    }

    async fn count(&self, sql: &str) -> i64 {
        let mut conn = PgConnection::connect(&self.url()).await.unwrap();
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(&mut conn)
            .await
            .unwrap()
    }
}

#[test]
fn check_constraints_are_written_as_upstream_does() {
    let sql = bootstrap::schema_sql();
    assert!(!sql.contains("::text = ANY ((ARRAY['"));
    assert!(sql.contains(r#"CHECK ("redirect" IN ('www', 'non-www', 'both'))"#));
}

#[tokio::test]
async fn empty_database_gets_the_baseline() {
    let db = Empty::new().await;
    assert_eq!(
        bootstrap::prepare(&db.url()).await.unwrap(),
        Prepared::Created
    );
    assert_eq!(db.count("SELECT count(*) FROM migrations").await, 531);
    assert_eq!(
        db.count(
            "SELECT count(*) FROM pg_constraint WHERE contype = 'c' AND conrelid <> 0 AND pg_get_constraintdef(oid) LIKE '%ANY ((ARRAY[%::text[]%'"
        )
        .await,
        10,
        "the check constraints deparse as upstream's do"
    );
    assert_eq!(
        db.count("SELECT last_value FROM migrations_id_seq").await,
        531
    );
    assert_eq!(
        db.count("SELECT count(*) FROM migrations WHERE batch <> 1")
            .await,
        0
    );
    // The dump is Coolify v4.7.9: the guard accepts it as created, and `boot` has nothing to apply.
    let created = guard(&db.url()).await;
    assert!(
        created.schema().read_only_reason.is_none(),
        "{:?}",
        created.schema()
    );
    assert!(created.schema().missing.is_empty());
    created.pool().close().await;
    assert!(
        bootstrap::missing_after(&db.url(), bootstrap::MIGRATIONS)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        bootstrap::apply_migrations(&db.url(), bootstrap::MIGRATIONS)
            .await
            .unwrap()
            .is_empty()
    );
    // A second start leaves it alone.
    assert_eq!(
        bootstrap::prepare(&db.url()).await.unwrap(),
        Prepared::Existing
    );
    assert_eq!(db.count("SELECT count(*) FROM migrations").await, 531);
    db.drop_db().await;
}

#[tokio::test]
async fn a_database_with_any_table_is_refused_and_unchanged() {
    let db = Empty::new().await;
    let mut conn = PgConnection::connect(&db.url()).await.unwrap();
    conn.execute("CREATE TABLE precious (id int); INSERT INTO precious VALUES (7)")
        .await
        .unwrap();
    conn.close().await.unwrap();

    match bootstrap::create_schema(&db.url()).await {
        Err(BootstrapError::NotEmpty { relations: 1 }) => {}
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(
        bootstrap::prepare(&db.url()).await.unwrap(),
        Prepared::Existing
    );
    assert_eq!(db.count("SELECT count(*) FROM precious").await, 1);
    assert_eq!(
        db.count("SELECT count(*) FROM pg_tables WHERE schemaname = 'public'")
            .await,
        1,
        "nothing was created next to the existing table"
    );
    db.drop_db().await;
}

#[tokio::test]
async fn a_table_in_another_schema_counts() {
    let db = Empty::new().await;
    let mut conn = PgConnection::connect(&db.url()).await.unwrap();
    conn.execute("CREATE SCHEMA other; CREATE TABLE other.t (id int)")
        .await
        .unwrap();
    conn.close().await.unwrap();
    assert!(matches!(
        bootstrap::create_schema(&db.url()).await,
        Err(BootstrapError::NotEmpty { .. })
    ));
    db.drop_db().await;
}

/// The reference database is one of these: a Coolify schema with rows in it. This test builds its
/// own copy of that shape and never connects to the real one.
#[tokio::test]
async fn an_existing_coolify_database_is_refused_and_unchanged() {
    let test = TestDb::new("INSERT INTO teams (id, name, personal_team, created_at, updated_at) VALUES (900, 'kept', false, now(), now());").await;
    let url = url_of(&test.name);
    let before: (i64, i64) = {
        let mut conn = PgConnection::connect(&url).await.unwrap();
        (
            sqlx::query_scalar("SELECT count(*) FROM migrations")
                .fetch_one(&mut conn)
                .await
                .unwrap(),
            sqlx::query_scalar("SELECT count(*) FROM teams")
                .fetch_one(&mut conn)
                .await
                .unwrap(),
        )
    };
    match bootstrap::create_schema(&url).await {
        Err(BootstrapError::NotEmpty { relations }) => assert!(relations > 100),
        other => panic!("expected a refusal, got {other:?}"),
    }
    let mut conn = PgConnection::connect(&url).await.unwrap();
    let after: (i64, i64) = (
        sqlx::query_scalar("SELECT count(*) FROM migrations")
            .fetch_one(&mut conn)
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT count(*) FROM teams")
            .fetch_one(&mut conn)
            .await
            .unwrap(),
    );
    assert_eq!(before, after);
    conn.close().await.unwrap();
    test.drop_db().await;
}

#[tokio::test]
async fn two_starts_at_once_create_it_once() {
    let db = Empty::new().await;
    let url = db.url();
    let (a, b) = tokio::join!(bootstrap::prepare(&url), bootstrap::prepare(&url));
    let mut outcomes = [a.unwrap(), b.unwrap()];
    outcomes.sort_by_key(|o| *o == Prepared::Existing);
    assert_eq!(outcomes, [Prepared::Created, Prepared::Existing]);
    assert_eq!(db.count("SELECT count(*) FROM migrations").await, 531);
    db.drop_db().await;
}

#[tokio::test]
async fn later_schema_changes_run_once_and_a_failure_rolls_back() {
    let db = Empty::new().await;
    bootstrap::prepare(&db.url()).await.unwrap();
    let good = [Migration::new(
        "9999_01_01_000000_add_upgrade_probe",
        "CREATE TABLE public.upgrade_probe (id int)",
    )];
    assert_eq!(
        bootstrap::apply_migrations(&db.url(), &good).await.unwrap(),
        vec![good[0].name.to_owned()]
    );
    assert_eq!(
        db.count("SELECT batch::bigint FROM migrations ORDER BY id DESC LIMIT 1")
            .await,
        2
    );
    assert!(
        bootstrap::apply_migrations(&db.url(), &good)
            .await
            .unwrap()
            .is_empty()
    );

    let bad = [Migration::new(
        "9999_01_01_000001_broken",
        "CREATE TABLE public.half_done (id int); SELECT * FROM does_not_exist",
    )];
    assert!(bootstrap::apply_migrations(&db.url(), &bad).await.is_err());
    assert_eq!(
        db.count("SELECT count(*) FROM pg_tables WHERE tablename = 'half_done'")
            .await,
        0
    );
    assert_eq!(db.count("SELECT count(*) FROM migrations").await, 532);

    // `$withinTransaction = false`: each statement on its own, so `CONCURRENTLY` is accepted.
    let concurrent = [Migration::without_transaction(
        "9999_01_01_000002_add_probe_indexes",
        "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_probe_a ON public.upgrade_probe (id); \
         CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_probe_b ON public.upgrade_probe (id DESC)",
    )];
    assert_eq!(
        bootstrap::apply_migrations(&db.url(), &concurrent)
            .await
            .unwrap(),
        vec![concurrent[0].name.to_owned()]
    );
    assert_eq!(
        db.count("SELECT count(*) FROM pg_indexes WHERE tablename = 'upgrade_probe'")
            .await,
        2
    );
    assert!(
        bootstrap::apply_migrations(&db.url(), &concurrent)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(db.count("SELECT count(*) FROM migrations").await, 533);
    db.drop_db().await;
}

/// What `pg_dump --schema-only` prints, read from the catalog: relations, columns in table order
/// (dropped ones left out, as `pg_dump` does), constraints, indexes, sequences, triggers, views,
/// functions. The literal timestamp defaults upstream's migrations bake in at migration time
/// (`last_online_at`, `sentinel_updated_at`) are normalized, as `compat/diff/install_diff.py` does.
const SCHEMA_FINGERPRINT: &str = r"
SELECT 'relation ' || c.relname || ' ' || c.relkind::text
  FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
  WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
UNION ALL
SELECT 'column ' || c.relname || ' #' || row_number() OVER (PARTITION BY a.attrelid ORDER BY a.attnum)
       || ' ' || a.attname || ' ' || format_type(a.atttypid, a.atttypmod)
       || CASE WHEN a.attnotnull THEN ' NOT NULL' ELSE '' END
       || COALESCE(' DEFAULT ' || regexp_replace(pg_get_expr(d.adbin, d.adrelid),
            '''\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}''::timestamp without time zone',
            '<migration time>'), '')
  FROM pg_attribute a
  JOIN pg_class c ON c.oid = a.attrelid
  JOIN pg_namespace n ON n.oid = c.relnamespace
  LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
  WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p', 'v') AND a.attnum > 0 AND NOT a.attisdropped
UNION ALL
SELECT 'constraint ' || c.conrelid::regclass::text || ' ' || c.conname || ' ' || pg_get_constraintdef(c.oid)
  FROM pg_constraint c JOIN pg_namespace n ON n.oid = c.connamespace
  WHERE n.nspname = 'public'
UNION ALL
SELECT 'index ' || indexdef FROM pg_indexes WHERE schemaname = 'public'
UNION ALL
SELECT 'sequence ' || sequencename || ' ' || data_type::text || ' ' || start_value || ' '
       || increment_by || ' ' || COALESCE(cache_size, 0)
  FROM pg_sequences WHERE schemaname = 'public'
UNION ALL
SELECT 'owned ' || s.relname || ' ' || t.relname || '.' || a.attname
  FROM pg_depend dep
  JOIN pg_class s ON s.oid = dep.objid AND s.relkind = 'S'
  JOIN pg_class t ON t.oid = dep.refobjid
  JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = dep.refobjsubid
  JOIN pg_namespace n ON n.oid = s.relnamespace
  WHERE n.nspname = 'public' AND dep.deptype = 'a'
UNION ALL
SELECT 'trigger ' || pg_get_triggerdef(t.oid) FROM pg_trigger t
  JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
  WHERE n.nspname = 'public' AND NOT t.tgisinternal
UNION ALL
SELECT 'view ' || viewname || ' ' || definition FROM pg_views WHERE schemaname = 'public'
UNION ALL
SELECT 'function ' || p.proname || ' ' || pg_get_functiondef(p.oid) FROM pg_proc p
  JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'public'
ORDER BY 1";

async fn fingerprint(url: &str) -> Vec<String> {
    let mut conn = PgConnection::connect(url).await.unwrap();
    let rows: Vec<String> = sqlx::query_scalar(SCHEMA_FINGERPRINT)
        .fetch_all(&mut conn)
        .await
        .unwrap();
    conn.close().await.ok();
    rows
}

async fn guard(url: &str) -> coolify_db::Db {
    coolify_db::Db::connect(&coolify_db::DbConfig {
        url: url.to_owned(),
        max_connections: 2,
        acquire_timeout: std::time::Duration::from_secs(5),
        allow_unknown_schema: false,
    })
    .await
    .unwrap()
}

/// The database of a Coolify older than v4.7.9 lacks migrations `boot` does not have: the guard
/// refuses it and says which Coolify releases to upgrade to, and `boot` applies nothing to it, so it
/// stays as Coolify left it. A database at the baseline lacks none.
#[tokio::test]
async fn a_database_older_than_the_baseline_is_refused() {
    use coolify_db::testing::{OLDER_COOLIFY_SQL, UnguardedDb};

    let old = UnguardedDb::new(OLDER_COOLIFY_SQL).await;
    let before = fingerprint(&old.url).await;
    let refused = coolify_db::Db::connect(&coolify_db::DbConfig {
        url: old.url.clone(),
        max_connections: 2,
        acquire_timeout: std::time::Duration::from_secs(5),
        allow_unknown_schema: true,
    })
    .await;
    let reason = match refused {
        Err(coolify_db::DbError::Schema(reason)) => reason,
        other => panic!("expected the schema guard to refuse it, got {other:?}"),
    };
    assert!(
        reason.contains("missing 1 upstream migration")
            && reason.contains("upgrade Coolify to v4.7.9 or v4.7.10 first"),
        "{reason}"
    );
    assert_eq!(
        bootstrap::missing_after(&old.url, bootstrap::MIGRATIONS)
            .await
            .unwrap(),
        vec!["2026_10_25_115811_add_is_two_factor_required_to_teams_table".to_owned()]
    );
    assert_eq!(fingerprint(&old.url).await, before);
    old.drop_db().await;

    let current = TestDb::new("").await;
    assert!(
        bootstrap::missing_after(&url_of(&current.name), bootstrap::MIGRATIONS)
            .await
            .unwrap()
            .is_empty()
    );
    current.drop_db().await;
}

/// A database Coolify v4.7.9 or v4.7.10 created (the same schema) is writable as it is, and boot
/// changes nothing in it.
#[tokio::test]
async fn a_4_7_9_database_is_writable() {
    let test = TestDb::new("").await;
    let url = url_of(&test.name);
    assert!(test.db.schema().read_only_reason.is_none());
    assert!(test.db.schema().missing.is_empty());
    assert_eq!(test.db.schema().applied, 531);
    let before = fingerprint(&url).await;
    assert!(
        bootstrap::apply_migrations(&url, bootstrap::MIGRATIONS)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(fingerprint(&url).await, before);
    test.drop_db().await;
}

/// A newer Coolify (4.8.0) has migrations this build does not know: it stays read-only.
#[tokio::test]
async fn a_newer_coolify_database_is_read_only() {
    let test = TestDb::new(
        "INSERT INTO migrations (migration, batch) VALUES \
         ('2026_11_20_120000_a_coolify_4_8_0_migration', 2);",
    )
    .await;
    let reason = test.db.schema().read_only_reason.clone();
    assert!(
        reason.is_some(),
        "unknown migrations make the database read-only"
    );
    assert_eq!(
        test.db.schema().unknown,
        vec!["2026_11_20_120000_a_coolify_4_8_0_migration".to_owned()]
    );
    test.drop_db().await;
}

/// The four rows a real, long-lived Coolify installation has beyond the v4.7.9 tree:
/// migrations upstream renamed or deleted after they ran.
const HISTORICAL_ROWS: &str = "INSERT INTO migrations (migration, batch) VALUES \
     ('2018_08_08_100000_create_telescope_entries_table', 1), \
     ('2025_10_10_120000_create_cloud_init_scripts_table', 30), \
     ('2025_10_10_120000_create_webhook_notification_settings_table', 30), \
     ('2025_10_10_120001_populate_webhook_notification_settings_for_existing_teams', 30);";

/// Those names are known: the database is writable, and boot changes nothing.
#[tokio::test]
async fn a_long_lived_coolify_database_is_writable() {
    let test = TestDb::new(HISTORICAL_ROWS).await;
    let url = url_of(&test.name);
    let schema = test.db.schema();
    assert!(schema.read_only_reason.is_none(), "{schema:?}");
    assert!(schema.unknown.is_empty());
    assert!(schema.missing.is_empty());
    assert_eq!(schema.historical.len(), 4);
    assert_eq!(schema.applied, 535);
    test.db.ensure_writable().unwrap();
    assert!(
        bootstrap::apply_migrations(&url, bootstrap::MIGRATIONS)
            .await
            .unwrap()
            .is_empty()
    );
    test.drop_db().await;

    // A truly unknown name next to them still makes it read-only, and is the one reported.
    let test = TestDb::new(&format!(
        "{HISTORICAL_ROWS} INSERT INTO migrations (migration, batch) VALUES \
         ('2026_11_20_120000_a_coolify_4_8_0_migration', 31);"
    ))
    .await;
    assert!(test.db.schema().read_only_reason.is_some());
    assert!(test.db.ensure_writable().is_err());
    assert_eq!(
        test.db.schema().unknown,
        vec!["2026_11_20_120000_a_coolify_4_8_0_migration".to_owned()]
    );
    assert_eq!(test.db.schema().historical.len(), 4);
    test.drop_db().await;
}
