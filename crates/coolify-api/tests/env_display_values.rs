//! `apiEnvironmentVariableDisplayValue()` (Coolify 4.7.9): `real_value` is `displayRealValue()`.
//! A reference to a shared variable the caller cannot read (`sharedVariablesReadableBy`), or to a
//! locked (shown-once) one, keeps its reference text, for applications and services alike.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::os::unix::fs::PermissionsExt as _;

use base64::Engine as _;
use common::Harness;
use coolify_remote::{Remote, RemoteConfig};
use serde_json::{Value, json};

const W: Option<&str> = Some("acme_owner_write");
const SENSITIVE: &str = "acme_owner_sensitive";

fn uuid_of(r: &common::Resp) -> String {
    assert!(r.status.is_success(), "{}", r.body);
    r.json()["uuid"].as_str().unwrap().to_owned()
}

/// A reachable server and a project of the Acme team: `(server, project)`.
async fn server_and_project(h: &Harness) -> (String, String) {
    let pem = coolify_compat::sshkey::generate(coolify_compat::sshkey::KeyKind::Ed25519).unwrap();
    let key = uuid_of(
        &h.call(
            "POST",
            "/api/v1/security/keys",
            W,
            Some(json!({"name": "key", "private_key": pem})),
        )
        .await,
    );
    let server = uuid_of(
        &h.call(
            "POST",
            "/api/v1/servers",
            W,
            Some(json!({"name": "srv", "ip": "203.0.113.63", "private_key_uuid": key})),
        )
        .await,
    );
    sqlx::query(
        "UPDATE server_settings SET is_reachable = true, is_usable = true, docker_version = '29.1.3' \
         WHERE server_id = (SELECT id FROM servers WHERE uuid = $1)",
    )
    .bind(&server)
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
    let project = uuid_of(
        &h.call("POST", "/api/v1/projects", W, Some(json!({"name": "Shop"})))
            .await,
    );
    (server, project)
}

/// Team variables `PROD_PASSWORD` (readable by admins only) and `LOCKED` (shown once).
async fn team_variables(h: &Harness) {
    for (key, value) in [("PROD_PASSWORD", "s3cret"), ("LOCKED", "hidden")] {
        let r = h
            .call(
                "POST",
                "/api/v1/team/envs",
                W,
                Some(json!({"key": key, "value": value})),
            )
            .await;
        assert!(r.status.is_success(), "{}", r.body);
    }
    sqlx::query(
        "UPDATE shared_environment_variables SET is_shown_once = true WHERE key = 'LOCKED'",
    )
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
}

/// A token of Bob (user 2, a member of Acme) with these abilities and scopes; the bearer value.
async fn member_token(h: &Harness, abilities: &str, scopes: &str) -> String {
    let plain = format!("display-values-{}", std::process::id());
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO personal_access_tokens (tokenable_type, tokenable_id, name, token, team_id, abilities, scopes, created_at, updated_at) \
         VALUES ('App\\Models\\User', 2, 'display values', $1, '1', $2, $3::json, now(), now()) RETURNING id",
    )
    .bind(coolify_compat::hash_token(&plain))
    .bind(abilities)
    .bind(scopes)
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    format!("{id}|{plain}")
}

/// A harness whose jobs reach a fake `ssh`, which services need.
async fn harness_with_jobs() -> (Harness, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("ssh"), "#!/bin/sh\ncat > /dev/null\necho ok\n").unwrap();
    std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cfg = RemoteConfig::new(root.join("data"));
    cfg.ssh_binary = bin.join("ssh");
    (Harness::with_remote(Remote::new(cfg).unwrap()).await, tmp)
}

/// `real_value` of the production variables `DB` and `L` of a listing.
fn real_values(r: &common::Resp) -> Vec<(String, Value)> {
    assert!(r.status.is_success(), "{}", r.body);
    let mut out: Vec<(String, Value)> = r
        .json()
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["is_preview"] != json!(true) && ["DB", "L"].contains(&e["key"].as_str().unwrap_or(""))
        })
        .map(|e| {
            (
                e["key"].as_str().unwrap().to_owned(),
                e.get("real_value").cloned().unwrap_or(Value::Null),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[tokio::test]
async fn application_variables_hide_shared_values_the_reader_cannot_read() {
    let h = Harness::new().await;
    let (server, project) = server_and_project(&h).await;
    team_variables(&h).await;
    let app = uuid_of(
        &h.call(
            "POST",
            "/api/v1/applications/public",
            W,
            Some(json!({
                "server_uuid": server,
                "project_uuid": project,
                "environment_name": "production",
                "git_repository": "https://git.example.test/o/r.git",
                "git_branch": "main",
                "build_pack": "nixpacks",
                "ports_exposes": "3000",
                "instant_deploy": false,
            })),
        )
        .await,
    );
    let path = format!("/api/v1/applications/{app}/envs");
    for (key, value) in [("DB", "{{team.PROD_PASSWORD}}"), ("L", "{{team.LOCKED}}")] {
        let r = h
            .call("POST", &path, W, Some(json!({"key": key, "value": value})))
            .await;
        assert!(r.status.is_success(), "{}", r.body);
    }

    // The owner reads team secrets; the locked one keeps its reference.
    let r = h.get(&path, SENSITIVE).await;
    assert_eq!(
        real_values(&r),
        vec![
            ("DB".to_owned(), json!("s3cret")),
            ("L".to_owned(), json!("{{team.LOCKED}}")),
        ]
    );

    // Bob reads the secrets of the Shop project only: team variables keep their reference.
    let access =
        format!(r#"[{{"scope":"project","uuid":"{project}","levels":["read","read:sensitive"]}}]"#);
    sqlx::query("UPDATE team_user SET access = $1::json WHERE team_id = 1 AND user_id = 2")
        .bind(access)
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
    let bob = member_token(
        &h,
        r#"["read","read:sensitive"]"#,
        &format!(r#"[{{"scope":"project","uuid":"{project}"}}]"#),
    )
    .await;
    let r = h
        .request(
            "GET",
            &path,
            &[("authorization", &format!("Bearer {bob}"))],
            None,
        )
        .await;
    assert_eq!(
        real_values(&r),
        vec![
            ("DB".to_owned(), json!("{{team.PROD_PASSWORD}}")),
            ("L".to_owned(), json!("{{team.LOCKED}}")),
        ]
    );
    h.finish().await;
}

#[tokio::test]
async fn service_variables_keep_references_to_locked_shared_variables() {
    let (h, _tmp) = harness_with_jobs().await;
    let (server, project) = server_and_project(&h).await;
    team_variables(&h).await;
    let compose = "services:\n  web:\n    image: nginx:1.27\n";
    let service = uuid_of(
        &h.call(
            "POST",
            "/api/v1/services",
            W,
            Some(json!({
                "server_uuid": server,
                "project_uuid": project,
                "environment_name": "production",
                "docker_compose_raw": base64::engine::general_purpose::STANDARD.encode(compose),
                "instant_deploy": false,
            })),
        )
        .await,
    );
    let path = format!("/api/v1/services/{service}/envs");
    for (key, value) in [("DB", "{{team.PROD_PASSWORD}}"), ("L", "{{team.LOCKED}}")] {
        let r = h
            .call("POST", &path, W, Some(json!({"key": key, "value": value})))
            .await;
        assert!(r.status.is_success(), "{}", r.body);
    }
    let r = h.call("GET", &path, Some("acme_owner_root"), None).await;
    assert_eq!(
        real_values(&r),
        vec![
            ("DB".to_owned(), json!("s3cret")),
            ("L".to_owned(), json!("{{team.LOCKED}}")),
        ]
    );
    h.finish().await;
}
