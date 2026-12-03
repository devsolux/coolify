//! `shared_environment_variables` lookups per scope (`listEnvs`, `findEnvInScope`,
//! `keyExistsInScope`): the scope ids are bound parameters, and a hostile key stays data.
#![cfg(feature = "testing")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use coolify_db::shared_variables::{self as sv, Scope};
use coolify_db::testing::TestDb;

const SEED: &str = r#"
INSERT INTO teams (id, name, personal_team, created_at, updated_at) VALUES
  (1, 'Acme', false, now(), now()), (2, 'Other', false, now(), now());
INSERT INTO projects (id, uuid, name, team_id, created_at, updated_at) VALUES
  (11, 'p-one', 'One', 1, now(), now()), (12, 'p-two', 'Two', 1, now(), now()),
  (21, 'p-other', 'Other', 2, now(), now());
INSERT INTO environments (id, uuid, name, project_id, created_at, updated_at) VALUES
  (111, 'e-one', 'production', 11, now(), now());
INSERT INTO private_keys (id, uuid, name, private_key, team_id) VALUES (900, 'pk', 'k', 'x', 1);
INSERT INTO servers (id, uuid, name, ip, team_id, private_key_id) VALUES (900, 'srv', 'srv', '10.0.0.9', 1, 900);
INSERT INTO shared_environment_variables (id, key, value, type, team_id, project_id, environment_id, server_id) VALUES
  (1, 'TEAM_KEY', 'v', 'team', 1, NULL, NULL, NULL),
  (2, 'P_KEY', 'v', 'project', 1, 11, NULL, NULL),
  (3, 'P_KEY', 'v', 'project', 1, 12, NULL, NULL),
  (4, 'E_KEY', 'v', 'environment', 1, NULL, 111, NULL),
  (5, 'S_KEY', 'v', 'server', 1, NULL, NULL, 900),
  (6, 'P_LOOSE', 'v', 'project', 1, 11, 111, NULL),
  (7, 'OTHER', 'v', 'project', 2, 21, NULL, NULL),
  (8, ''';DROP TABLE shared_environment_variables;--', 'v', 'team', 1, NULL, NULL, NULL);
"#;

async fn ids(t: &TestDb, team: i64, scope: Scope) -> Vec<i64> {
    sv::list(&t.db, team, scope)
        .await
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn lookups_follow_the_scope_and_keep_hostile_keys_as_data() {
    let t = TestDb::new(SEED).await;

    // `listEnvs`: the team, the type and only the scope's own column.
    assert_eq!(ids(&t, 1, Scope::Team).await, vec![1, 8]);
    assert_eq!(ids(&t, 1, Scope::Project(11)).await, vec![2, 6]);
    assert_eq!(ids(&t, 1, Scope::Project(12)).await, vec![3]);
    assert_eq!(ids(&t, 1, Scope::Environment(111)).await, vec![4]);
    assert_eq!(ids(&t, 1, Scope::Server(900)).await, vec![5]);
    assert!(ids(&t, 2, Scope::Project(11)).await.is_empty());
    assert!(ids(&t, 1, Scope::Project(-1)).await.is_empty());

    // `findEnvInScope`.
    let found = |scope, id| {
        let db = &t.db;
        async move {
            sv::find(db, 1, scope, id)
                .await
                .unwrap()
                .map(|r| r["id"].clone())
        }
    };
    assert_eq!(found(Scope::Project(11), 2).await, Some(2.into()));
    assert_eq!(found(Scope::Project(11), 6).await, Some(6.into()));
    assert_eq!(found(Scope::Project(12), 2).await, None);
    assert_eq!(found(Scope::Team, 2).await, None);
    assert_eq!(found(Scope::Server(900), 5).await, Some(5.into()));

    // `keyExistsInScope`: the other owner columns must be NULL, and `except` skips a row.
    let exists = |scope, key: &'static str, except| {
        let db = &t.db;
        async move { sv::key_exists(db, 1, scope, key, except).await.unwrap() }
    };
    assert!(exists(Scope::Project(11), "P_KEY", None).await);
    assert!(!exists(Scope::Project(11), "P_KEY", Some(2)).await);
    assert!(!exists(Scope::Project(11), "P_LOOSE", None).await);
    assert!(exists(Scope::Team, "TEAM_KEY", None).await);
    assert!(!exists(Scope::Team, "P_KEY", None).await);
    assert!(exists(Scope::Environment(111), "E_KEY", None).await);
    assert!(!exists(Scope::Environment(112), "E_KEY", None).await);
    assert!(exists(Scope::Server(900), "S_KEY", None).await);

    // A hostile key is compared as text: it matches only itself and changes nothing.
    assert!(!exists(Scope::Team, "x' OR '1'='1", None).await);
    assert!(!exists(Scope::Team, "TEAM_KEY' --", None).await);
    assert!(
        exists(
            Scope::Team,
            "';DROP TABLE shared_environment_variables;--",
            None
        )
        .await
    );
    assert_eq!(ids(&t, 1, Scope::Team).await, vec![1, 8]);

    t.drop_db().await;
}
