//! `server_claims` (ADR 0019 §3): which resources of a server count, and what they declare.
#![cfg(feature = "testing")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use coolify_db::server_claims::{self, ColumnClaim, ServiceClaim};
use coolify_db::testing::TestDb;

const SEED: &str = r#"
INSERT INTO teams (id, name, personal_team, created_at, updated_at) VALUES (1, 'Acme', false, now(), now());
INSERT INTO private_keys (id, uuid, name, private_key, team_id) VALUES (900, 'pk', 'k', 'x', 1);
INSERT INTO servers (id, uuid, name, ip, "user", team_id, private_key_id) VALUES
  (900, 'here', 'here', '192.0.2.10', 'root', 1, 900),
  (901, 'there', 'there', '192.0.2.11', 'root', 1, 900);
INSERT INTO standalone_dockers (id, name, uuid, network, server_id) VALUES
  (910, 'coolify', 'dest-here', 'coolify', 900), (911, 'coolify', 'dest-there', 'coolify', 901);
INSERT INTO projects (id, uuid, name, team_id, created_at, updated_at) VALUES (800, 'proj', 'Web', 1, now(), now());
INSERT INTO environments (id, uuid, name, project_id, created_at, updated_at) VALUES (810, 'env', 'production', 800, now(), now());
INSERT INTO applications (id, uuid, name, environment_id, build_pack, git_branch, git_repository, destination_type, destination_id,
                          status, limits_memory, limits_memory_reservation, limits_cpus, deleted_at) VALUES
  (1, 'a-run', 'api', 810, 'nixpacks', 'main', 'x/y', 'App\Models\StandaloneDocker', 910, 'running:healthy', '1g', '0', '1.5', NULL),
  (2, 'a-degraded', 'web', 810, 'nixpacks', 'main', 'x/y', 'App\Models\StandaloneDocker', 910, 'degraded:unhealthy', '0', '0', '0', NULL),
  (3, 'a-exited', 'stopped', 810, 'nixpacks', 'main', 'x/y', 'App\Models\StandaloneDocker', 910, 'exited', '2g', '0', '0', NULL),
  (4, 'a-deleted', 'gone', 810, 'nixpacks', 'main', 'x/y', 'App\Models\StandaloneDocker', 910, 'running:healthy', '2g', '0', '0', now()),
  (5, 'a-there', 'elsewhere', 810, 'nixpacks', 'main', 'x/y', 'App\Models\StandaloneDocker', 911, 'running:healthy', '2g', '0', '0', NULL),
  (6, 'a-extra', 'replica', 810, 'nixpacks', 'main', 'x/y', 'App\Models\StandaloneDocker', 911, 'running:healthy', '0', '512m', '0', NULL);
INSERT INTO additional_destinations (application_id, standalone_docker_id, server_id, status) VALUES (6, 910, 900, 'running:healthy');
INSERT INTO standalone_postgresqls (id, uuid, name, postgres_password, environment_id, destination_type, destination_id,
                                    status, limits_memory, limits_memory_reservation, limits_cpus) VALUES
  (20, 'pg', 'main-db', 'x', 810, 'App\Models\StandaloneDocker', 910, 'starting:unknown', '4g', '2g', '2');
INSERT INTO standalone_redis (id, uuid, name, environment_id, destination_type, destination_id, status) VALUES
  (21, 'redis', 'cache', 810, 'App\Models\StandaloneDocker', 910, 'exited');
INSERT INTO services (id, uuid, name, environment_id, docker_compose_raw, docker_compose, server_id, destination_type, destination_id) VALUES
  (30, 's-self', 'self', 810, '', 'services: {}', 900, 'App\Models\StandaloneDocker', 910),
  (31, 's-run', 'stack', 810, '', 'services: {}', 900, 'App\Models\StandaloneDocker', 910),
  (32, 's-idle', 'idle', 810, '', 'services: {}', 900, 'App\Models\StandaloneDocker', 910),
  (33, 's-there', 'remote', 810, '', 'services: {}', 901, 'App\Models\StandaloneDocker', 911);
INSERT INTO service_applications (id, uuid, name, service_id, status, is_removed_from_compose) VALUES
  (40, 'sa-self', 'web', 30, 'running:healthy', false),
  (41, 'sa-web', 'web', 31, 'running:healthy', false),
  (42, 'sa-worker', 'worker', 31, 'restarting:unknown', false),
  (43, 'sa-old', 'old', 31, 'running:healthy', true),
  (44, 'sa-idle', 'web', 32, 'exited', false),
  (45, 'sa-there', 'web', 33, 'running:healthy', false);
INSERT INTO service_databases (id, uuid, name, service_id, status) VALUES (50, 'sd-db', 'db', 31, 'running:healthy');
"#;

fn column(kind: &str, name: &str, memory: &str, reservation: &str, cpus: &str) -> ColumnClaim {
    ColumnClaim {
        kind: kind.into(),
        name: name.into(),
        limits_memory: memory.into(),
        limits_memory_reservation: reservation.into(),
        limits_cpus: cpus.into(),
    }
}

#[tokio::test]
async fn only_running_resources_of_the_server_count() {
    let t = TestDb::new(SEED).await;
    assert_eq!(
        server_claims::column_claims(&t.db, 900).await.unwrap(),
        vec![
            column("application", "api", "1g", "0", "1.5"),
            column("application", "replica", "0", "512m", "0"),
            column("application", "web", "0", "0", "0"),
            column("database", "main-db", "4g", "2g", "2"),
        ]
    );
    // The service being started is left out; removed and stopped containers do not count.
    assert_eq!(
        server_claims::service_claims(&t.db, 900, 30).await.unwrap(),
        vec![ServiceClaim {
            id: 31,
            name: "stack".into(),
            docker_compose: Some("services: {}".into()),
            running: vec!["db".into(), "web".into(), "worker".into()],
        }]
    );
    assert_eq!(
        server_claims::service_claims(&t.db, 901, 0)
            .await
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![33]
    );
    t.drop_db().await;
}
