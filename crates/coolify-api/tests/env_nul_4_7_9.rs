//! `ValidationPatterns::rejectNulByteInEnvironmentVariableValue()` in the `saving` hook of
//! `EnvironmentVariable` (Coolify 4.7.7, `ScopedTokenSharedVariablesTest`): the API refuses an
//! environment variable value with a NUL character and stores nothing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::json;

const W: Option<&str> = Some("acme_owner_write");

fn uuid_of(r: &common::Resp) -> String {
    assert!(r.status.is_success(), "{}", r.body);
    r.json()["uuid"].as_str().unwrap().to_owned()
}

/// A public application of the Acme team on a reachable server.
async fn application(h: &Harness) -> String {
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
            Some(json!({"name": "srv", "ip": "203.0.113.62", "private_key_uuid": key})),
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
    uuid_of(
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
    )
}

async fn count(h: &Harness, key: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM environment_variables WHERE key = $1")
        .bind(key)
        .fetch_one(h.tdb.db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_api_refuses_an_environment_variable_value_with_a_nul_character() {
    let h = Harness::new().await;
    let uuid = application(&h).await;
    let path = format!("/api/v1/applications/{uuid}/envs");

    let r = h
        .call(
            "POST",
            &path,
            W,
            Some(json!({"key": "WITH_NUL", "value": "{{\u{0}team.TEAM_SECRET}}"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.json(),
        json!({
            "message": "The value cannot contain a NUL character.",
            "errors": {"value": ["The value cannot contain a NUL character."]},
        })
    );
    assert_eq!(count(&h, "WITH_NUL").await, 0);

    // An update keeps the stored value.
    let r = h
        .call(
            "POST",
            &path,
            W,
            Some(json!({"key": "PLAIN", "value": "ok"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = h
        .call(
            "PATCH",
            &path,
            W,
            Some(json!({"key": "PLAIN", "value": "a\u{0}b"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);

    // The bulk update stops at the value.
    let r = h
        .call(
            "PATCH",
            &format!("{path}/bulk"),
            W,
            Some(json!({"data": [{"key": "BULK_NUL", "value": "x\u{0}y"}]})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(count(&h, "BULK_NUL").await, 0);
    h.finish().await;
}
