//! Deployment queue, service storage and shared variable behaviour of the API.
//!
//! - 62a1cabb6: a deploy, start or restart of a commit that is already queued returns the uuid of
//!   that deployment, and start and restart answer 429 when the deployment queue is full.
//! - 3e0c7724a: `GET /api/v1/services/{uuid}/storages` lists the file storages of a service.
//! - 937acada3: a cloned service keeps its bind-mounted configuration files as files.
//! - ca4087e6e: the variable form of a database suggests the shared variables of its server, and
//!   links to the shared variable pages of the resource's own scopes.
//!
//! A stand-in for `ssh` answers the server jobs, and the server runs no builds at once
//! (`concurrent_builds = 0`), so a queued deployment never starts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::os::unix::fs::PermissionsExt;

use base64::Engine as _;
use common::Harness;
use coolify_remote::{Remote, RemoteConfig};
use serde_json::json;

const ROOT: Option<&str> = Some("acme_owner_root");
const FAKE_SSH: &str = "#!/bin/sh\ncat > /dev/null\necho ok\n";

async fn harness() -> (Harness, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("ssh"), FAKE_SSH).unwrap();
    std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cfg = RemoteConfig::new(root.join("data"));
    cfg.ssh_binary = bin.join("ssh");
    (Harness::with_remote(Remote::new(cfg).unwrap()).await, tmp)
}

fn uuid(r: common::Resp) -> String {
    assert!(r.status.is_success(), "{}", r.body);
    r.json()["uuid"].as_str().unwrap().to_owned()
}

/// A usable server that builds nothing and a project. Returns their uuids.
async fn server_and_project(h: &Harness) -> (String, String) {
    let pem = coolify_compat::sshkey::generate(coolify_compat::sshkey::KeyKind::Ed25519).unwrap();
    let key = uuid(
        h.call(
            "POST",
            "/api/v1/security/keys",
            ROOT,
            Some(json!({"name": "key", "private_key": pem})),
        )
        .await,
    );
    let server = uuid(
        h.call(
            "POST",
            "/api/v1/servers",
            ROOT,
            Some(json!({"name": "builds-nothing", "ip": "203.0.113.70", "private_key_uuid": key})),
        )
        .await,
    );
    sqlx::query(
        "UPDATE server_settings SET is_reachable = true, is_usable = true, docker_version = '29.1.3', \
         concurrent_builds = 0 WHERE server_id = (SELECT id FROM servers WHERE uuid = $1)",
    )
    .bind(&server)
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
    let project = uuid(
        h.call(
            "POST",
            "/api/v1/projects",
            ROOT,
            Some(json!({"name": "deployments"})),
        )
        .await,
    );
    (server, project)
}

/// A Docker image application on the server of [`server_and_project`]. Returns the uuids of the
/// server and the application.
async fn application(h: &Harness) -> (String, String) {
    let (server, project) = server_and_project(h).await;
    let app = uuid(
        h.call(
            "POST",
            "/api/v1/applications/dockerimage",
            ROOT,
            Some(json!({
                "server_uuid": server,
                "project_uuid": project,
                "environment_name": "production",
                "name": "web",
                "docker_registry_image_name": "nginx",
                "docker_registry_image_tag": "alpine",
                "ports_exposes": "80",
                "instant_deploy": false,
            })),
        )
        .await,
    );
    (server, app)
}

async fn queue_rows(h: &Harness, app: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM application_deployment_queues q \
         JOIN applications a ON a.id = q.application_id::bigint WHERE a.uuid = $1",
    )
    .bind(app)
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap()
}

fn deployment_uuid(r: &common::Resp) -> String {
    assert_eq!(r.status, 200, "{}", r.body);
    let v = r.json();
    v["deployment_uuid"]
        .as_str()
        .or_else(|| v["deployments"][0]["deployment_uuid"].as_str())
        .unwrap_or_else(|| panic!("no deployment uuid: {}", r.body))
        .to_owned()
}

/// 62a1cabb6: the uuid of the deployment that is already queued, which the deployments
/// endpoint finds, instead of a new uuid that does not exist.
#[tokio::test]
async fn a_second_deploy_of_the_same_commit_returns_the_queued_deployment() {
    for path in [
        "/api/v1/deploy?uuid={uuid}",
        "/api/v1/applications/{uuid}/start",
        "/api/v1/applications/{uuid}/restart",
    ] {
        let (h, _tmp) = harness().await;
        let (_, app) = application(&h).await;
        let path = path.replace("{uuid}", &app);
        let first = deployment_uuid(&h.call("POST", &path, ROOT, None).await);
        let second = h.call("POST", &path, ROOT, None).await;
        assert_eq!(deployment_uuid(&second), first, "{path}");
        if !path.starts_with("/api/v1/deploy") {
            second.assert(
                200,
                &format!(
                    r#"{{"message":"Deployment already queued for this commit.","deployment_uuid":"{first}"}}"#
                ),
            );
        }
        assert_eq!(queue_rows(&h, &app).await, 1, "{path}");
        let found = h
            .call(
                "GET",
                &format!("/api/v1/deployments/{first}"),
                Some("acme_owner_read"),
                None,
            )
            .await;
        assert_eq!(found.status, 200, "{path}: {}", found.body);
        assert_eq!(found.json()["deployment_uuid"], first.as_str());
        h.finish().await;
    }
}

/// 62a1cabb6: start and restart answer 429 when the deployment queue is full, without a
/// deployment uuid, and queue nothing.
#[tokio::test]
async fn start_and_restart_answer_429_when_the_queue_is_full() {
    for action in ["start", "restart"] {
        let (h, _tmp) = harness().await;
        let (server, app) = application(&h).await;
        sqlx::query(
            "UPDATE server_settings SET deployment_queue_limit = 0 \
             WHERE server_id = (SELECT id FROM servers WHERE uuid = $1)",
        )
        .bind(&server)
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
        h.call(
            "POST",
            &format!("/api/v1/applications/{app}/{action}"),
            ROOT,
            None,
        )
        .await
        .assert(
            429,
            r#"{"message":"Deployment queue is full. Please wait for existing deployments to complete."}"#,
        );
        assert_eq!(queue_rows(&h, &app).await, 0, "{action}");
        h.finish().await;
    }
}

/// The file storages of a service's applications: (mount path, is directory, content, chown,
/// chmod, fs path), by mount path.
async fn file_storages(
    h: &Harness,
    service: &str,
) -> Vec<(
    String,
    bool,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
)> {
    sqlx::query_as(
        "SELECT v.mount_path, v.is_directory, v.content, v.chown, v.chmod, v.fs_path \
         FROM local_file_volumes v \
         JOIN service_applications a ON a.id = v.resource_id \
           AND v.resource_type = 'App\\Models\\ServiceApplication' \
         JOIN services s ON s.id = a.service_id WHERE s.uuid = $1 ORDER BY v.mount_path",
    )
    .bind(service)
    .fetch_all(h.tdb.db.pool())
    .await
    .unwrap()
}

/// A service with two bind-mounted files, one with content, and a bind-mounted directory, on
/// `server` in `project`. Returns its uuid.
async fn service_with_file_storages(h: &Harness, server: &str, project: &str) -> String {
    let compose = "services:\n  searxng:\n    image: searxng/searxng:latest\n    volumes:\n      \
        - type: bind\n        source: ./settings.yml\n        target: /etc/searxng/settings.yml\n        \
        content: |\n          use_default_settings: true\n      \
        - type: bind\n        source: ./limiter.toml\n        target: /etc/searxng/limiter.toml\n        \
        is_directory: false\n      \
        - type: bind\n        source: ./data\n        target: /var/data\n";
    uuid(
        h.call(
            "POST",
            "/api/v1/services",
            ROOT,
            Some(json!({
                "server_uuid": server,
                "project_uuid": project,
                "environment_name": "production",
                "docker_compose_raw": base64::engine::general_purpose::STANDARD.encode(compose),
                "instant_deploy": false,
            })),
        )
        .await,
    )
}

/// 937acada3: the clone of a service gets the content, type, owner and mode of each file storage
/// of the source. Its saved Compose file has no `content:`, so parsing alone made each bind a
/// directory, and the clone did not start.
#[tokio::test]
async fn a_cloned_service_keeps_its_bind_mounted_files_as_files() {
    let (h, _tmp) = harness().await;
    let (server, project) = server_and_project(&h).await;
    let service = service_with_file_storages(&h, &server, &project).await;
    sqlx::query(
        "UPDATE local_file_volumes SET chown = '977:977', chmod = '644' \
         WHERE mount_path = '/etc/searxng/settings.yml'",
    )
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
    let source = file_storages(&h, &service).await;
    assert_eq!(source.len(), 3, "{source:?}");
    assert!(
        source
            .iter()
            .any(|s| s.0 == "/etc/searxng/settings.yml" && s.2.is_some()),
        "the settings file has content: {source:?}"
    );

    let destination: String = sqlx::query_scalar(
        "SELECT d.uuid FROM standalone_dockers d JOIN servers s ON s.id = d.server_id WHERE s.uuid = $1",
    )
    .bind(&server)
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    let clone = uuid(
        h.call(
            "POST",
            &format!("/api/v1/services/{service}/clone"),
            ROOT,
            Some(json!({"destination_uuid": destination})),
        )
        .await,
    );
    let cloned = file_storages(&h, &clone).await;
    assert_eq!(cloned.len(), 3, "{cloned:?}");
    for (s, c) in source.iter().zip(&cloned) {
        assert_eq!((&c.0, c.1, &c.2, &c.3, &c.4), (&s.0, s.1, &s.2, &s.3, &s.4));
        assert!(c.5.contains(&clone), "{}", c.5);
    }
    let by_mount = |mount: &str| cloned.iter().find(|c| c.0 == mount).unwrap();
    assert!(!by_mount("/etc/searxng/settings.yml").1);
    assert!(!by_mount("/etc/searxng/limiter.toml").1);
    assert!(by_mount("/var/data").1);
    assert_eq!(
        by_mount("/etc/searxng/settings.yml").3.as_deref(),
        Some("977:977")
    );
    h.finish().await;
}

/// ca4087e6e: `HasSharedVariableAutocomplete` takes the scopes from the resource, so a database
/// suggests the variables of its server (`destination.server`) like an application, each scope
/// only to a user who may view its variables, and `scope_urls` name the resource's environment
/// and server.
#[tokio::test]
async fn a_database_suggests_the_shared_variables_of_its_server() {
    let (h, _tmp) = harness().await;
    let (server, project) = server_and_project(&h).await;
    for (path, key) in [
        (format!("/api/v1/servers/{server}/envs"), "SERVER_KEY"),
        ("/api/v1/team/envs".to_owned(), "TEAM_KEY"),
        (format!("/api/v1/projects/{project}/envs"), "PROJECT_KEY"),
        (
            format!("/api/v1/projects/{project}/environments/production/envs"),
            "ENVIRONMENT_KEY",
        ),
    ] {
        let r = h
            .call("POST", &path, ROOT, Some(json!({"key": key, "value": "v"})))
            .await;
        assert_eq!(r.status, 201, "{path}: {}", r.body);
    }
    let database = uuid(
        h.call(
            "POST",
            "/api/v1/databases/postgresql",
            ROOT,
            Some(json!({
                "server_uuid": server,
                "project_uuid": project,
                "environment_name": "production",
                "instant_deploy": false,
            })),
        )
        .await,
    );
    let environment: String = sqlx::query_scalar(
        "SELECT e.uuid FROM environments e JOIN projects p ON p.id = e.project_id \
         WHERE p.uuid = $1 AND e.name = 'production'",
    )
    .bind(&project)
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();

    let available = |headers: Vec<(&'static str, String)>| {
        let h = &h;
        let path = format!("/ui/resources/database/{database}/envs/available");
        async move {
            let headers: Vec<(&str, &str)> =
                headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let r = h.request("GET", &path, &headers, None).await;
            assert_eq!(r.status, 200, "{}", r.body);
            r.json()
        }
    };
    let (cookie, csrf) = h.ui_login("alice@example.test").await;
    let owner = available(vec![("cookie", cookie), ("x-csrf-token", csrf)]).await;
    // A server is created with its predefined variables.
    assert_eq!(
        owner["server"],
        json!(["COOLIFY_SERVER_UUID", "COOLIFY_SERVER_NAME", "SERVER_KEY"]),
        "{owner}"
    );
    assert_eq!(owner["team"], json!(["TEAM_KEY"]), "{owner}");
    assert_eq!(owner["project"], json!(["PROJECT_KEY"]), "{owner}");
    assert_eq!(owner["environment"], json!(["ENVIRONMENT_KEY"]), "{owner}");
    assert_eq!(
        owner["scope_urls"],
        json!({
            "team": "/shared-variables/team",
            "project": "/shared-variables/projects",
            "environment": format!("/shared-variables/environments/project/{project}/environment/{environment}"),
            "server": format!("/shared-variables/server/{server}"),
            "default": "/shared-variables",
        })
    );

    // `viewSharedVariables` for each scope: a member who may read only the project gets its
    // project and environment keys, and no team or server keys (`access.team-wide`).
    sqlx::query("UPDATE team_user SET access = $1::json WHERE team_id = 1 AND user_id = 2")
        .bind(json!([{"scope": "project", "uuid": project, "levels": ["read"]}]).to_string())
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
    let (cookie, csrf) = h.ui_login("bob@example.test").await;
    let member = available(vec![("cookie", cookie), ("x-csrf-token", csrf)]).await;
    assert_eq!(member["team"], json!([]), "{member}");
    assert_eq!(member["server"], json!([]), "{member}");
    assert_eq!(member["project"], json!(["PROJECT_KEY"]), "{member}");
    assert_eq!(
        member["environment"],
        json!(["ENVIRONMENT_KEY"]),
        "{member}"
    );
    h.finish().await;
}

/// 3e0c7724a: upstream answered 500 when a service had file storages, because it loaded the
/// resource of each storage through a wrong morph class. Each file storage is listed with the
/// uuid and type of its service application, and its content when the token may read secrets
/// (`canReadResourceSecretsFromApi`).
#[tokio::test]
async fn the_storages_of_a_service_list_its_file_storages() {
    let (h, _tmp) = harness().await;
    let (server, project) = server_and_project(&h).await;
    let service = service_with_file_storages(&h, &server, &project).await;
    let application: String = sqlx::query_scalar(
        "SELECT a.uuid FROM service_applications a JOIN services s ON s.id = a.service_id \
         WHERE s.uuid = $1",
    )
    .bind(&service)
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    let path = format!("/api/v1/services/{service}/storages");

    let r = h.call("GET", &path, ROOT, None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let files = r.json()["file_storages"].as_array().unwrap().clone();
    assert_eq!(files.len(), 3, "{}", r.body);
    for f in &files {
        assert_eq!(f["resource_uuid"], application.as_str(), "{f}");
        assert_eq!(f["resource_type"], "application", "{f}");
    }
    let settings = files
        .iter()
        .find(|f| f["mount_path"] == "/etc/searxng/settings.yml")
        .unwrap();
    assert_eq!(settings["content"], "use_default_settings: true\n");

    let r = h.call("GET", &path, Some("acme_owner_read"), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let files = r.json()["file_storages"].as_array().unwrap().clone();
    assert_eq!(files.len(), 3, "{}", r.body);
    assert!(
        files.iter().all(|f| f.get("content").is_none()),
        "{}",
        r.body
    );
    h.finish().await;
}
