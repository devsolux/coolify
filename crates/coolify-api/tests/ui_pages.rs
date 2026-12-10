//! Web UI read models and writes that the REST API has no endpoint for
//! (`/ui/dashboard`, `/ui/projects/{uuid}`, `/ui/keys*`, `/ui/team*`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{Value, json};

struct Ui<'a> {
    h: &'a Harness,
    cookie: String,
    csrf: String,
}

impl Ui<'_> {
    async fn login<'a>(h: &'a Harness, email: &str) -> Ui<'a> {
        let (cookie, csrf) = h.ui_login(email).await;
        Ui { h, cookie, csrf }
    }

    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> common::Resp {
        self.h
            .request(
                method,
                path,
                &[("cookie", &self.cookie), ("x-csrf-token", &self.csrf)],
                body,
            )
            .await
    }

    async fn get(&self, path: &str) -> Value {
        let r = self.send("GET", path, None).await;
        assert_eq!(r.status, 200, "{path}: {}", r.body);
        r.json()
    }
}

async fn exec(h: &Harness, sql: &'static str) {
    sqlx::raw_sql(sql).execute(h.tdb.db.pool()).await.unwrap();
}

/// One statement with `$1` bound to `uuid`.
async fn exec_with(h: &Harness, sql: &'static str, uuid: &str) {
    sqlx::query(sql)
        .bind(uuid)
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn dashboard_and_project_counts() {
    let h = Harness::new().await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let r = alice
        .send("POST", "/ui/api/v1/projects", Some(json!({"name": "Web"})))
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let uuid = r.json()["uuid"].as_str().unwrap().to_string();
    // One live and one trashed service in the production environment.
    exec_with(
        &h,
        "INSERT INTO services (uuid, name, environment_id, docker_compose_raw) \
         SELECT 's1', 'one', e.id, '' FROM environments e JOIN projects p ON p.id = e.project_id WHERE p.uuid = $1",
        &uuid,
    )
    .await;
    exec_with(
        &h,
        "INSERT INTO services (uuid, name, environment_id, docker_compose_raw, deleted_at) \
         SELECT 's2', 'gone', e.id, '', now() FROM environments e JOIN projects p ON p.id = e.project_id WHERE p.uuid = $1",
        &uuid,
    )
    .await;

    let d = alice.get("/ui/dashboard").await;
    let p = d["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["uuid"] == uuid.as_str())
        .unwrap();
    assert_eq!(p["resources"], 1);
    assert_eq!(p["environments"][0]["name"], "production");
    assert_eq!(d["servers"], json!([]));
    assert_eq!(d["private_keys"], 0);
    assert_eq!(d["can_create"], true);

    let page = alice.get(&format!("/ui/projects/{uuid}")).await;
    assert_eq!(page["project"]["name"], "Web");
    assert_eq!(page["environments"][0]["resources"], 1);
    assert!(
        page["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["uuid"] == uuid.as_str())
    );

    // A member reads but cannot create; another team cannot see the project.
    let bob = Ui::login(&h, "bob@example.test").await;
    assert_eq!(bob.get("/ui/dashboard").await["can_create"], false);
    let carol = Ui::login(&h, "carol@example.test").await;
    carol
        .send("GET", &format!("/ui/projects/{uuid}"), None)
        .await
        .assert(404, r#"{"message":"Project not found."}"#);
    // No session, no data.
    assert_eq!(
        h.request("GET", "/ui/dashboard", &[], None).await.status,
        401
    );
    h.finish().await;
}

#[tokio::test]
async fn server_status_labels() {
    let h = Harness::new().await;
    exec(
        &h,
        "INSERT INTO private_keys (id, uuid, name, private_key, team_id) VALUES (900, 'pk', 'k', 'x', 1)",
    )
    .await;
    exec(
        &h,
        "INSERT INTO servers (id, uuid, name, ip, team_id, private_key_id, proxy) VALUES \
         (900, 'a', 'alpha', '10.0.0.1', 1, 900, '{\"type\":\"TRAEFIK\",\"status\":\"exited\"}'), \
         (901, 'b', 'beta', '10.0.0.2', 1, 900, '{}')",
    )
    .await;
    exec(
        &h,
        "INSERT INTO server_settings (server_id, is_reachable, is_usable) VALUES (900, true, true), (901, true, false)",
    )
    .await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let d = alice.get("/ui/dashboard").await;
    let statuses: Vec<(String, String)> = d["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["status"].as_str().unwrap().to_string(),
                s["status_type"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        statuses,
        [
            ("Attention required".into(), "warning".into()),
            ("Not ready".into(), "warning".into())
        ]
    );
    assert_eq!(d["private_keys"], 1);
    h.finish().await;
}

#[tokio::test]
async fn keys_generate_list_and_cleanup() {
    let h = Harness::new().await;
    let alice = Ui::login(&h, "alice@example.test").await;
    for kind in ["ed25519", "rsa"] {
        let r = alice
            .send("POST", "/ui/keys/generate", Some(json!({"type": kind})))
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
    }
    alice
        .send("POST", "/ui/keys/generate", Some(json!({"type": "dsa"})))
        .await
        .assert(
            400,
            r#"{"message":"Invalid request.","error":"Invalid private key type."}"#,
        );
    let list = alice.get("/ui/keys").await;
    let keys = list["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2);
    assert!(
        keys.iter()
            .all(|k| k["description"] == "Created by Coolify")
    );
    assert!(keys.iter().all(|k| k["in_use"] == false));

    // The generated keys are real: the REST API derives their public keys.
    let uuid = keys[0]["uuid"].as_str().unwrap();
    let key = alice.get(&format!("/ui/api/v1/security/keys/{uuid}")).await;
    assert!(key["public_key"].as_str().unwrap().starts_with("ssh-"));

    // A server uses one key; cleanup deletes only the other.
    exec_with(
        &h,
        "INSERT INTO servers (uuid, name, ip, team_id, private_key_id) \
         SELECT 'srv', 'srv', '10.0.0.9', 1, id FROM private_keys WHERE uuid = $1",
        uuid,
    )
    .await;
    let r = alice
        .send("POST", "/ui/keys/cleanup", Some(json!({})))
        .await;
    r.assert(200, r#"{"deleted":1}"#);
    let left = alice.get("/ui/keys").await;
    assert_eq!(left["keys"].as_array().unwrap().len(), 1);
    assert_eq!(left["keys"][0]["in_use"], true);

    // Inspect derives the public key of a pasted key, or null.
    let pem = coolify_compat::sshkey::generate(coolify_compat::sshkey::KeyKind::Ed25519).unwrap();
    let r = alice
        .send(
            "POST",
            "/ui/keys/inspect",
            Some(json!({"private_key": pem})),
        )
        .await
        .json();
    assert!(
        r["public_key"]
            .as_str()
            .unwrap()
            .starts_with("ssh-ed25519 ")
    );
    let r = alice
        .send(
            "POST",
            "/ui/keys/inspect",
            Some(json!({"private_key": "nope"})),
        )
        .await;
    // `Create::validatePrivateKey()` shows `PrivateKey::validationError()` in the form.
    r.assert(
        200,
        r#"{"public_key":null,"error":"The private key is invalid. Paste an unencrypted private key, not a public key or a certificate."}"#,
    );

    // Members cannot generate or clean up.
    let bob = Ui::login(&h, "bob@example.test").await;
    assert_eq!(
        bob.send("POST", "/ui/keys/generate", Some(json!({"type": "rsa"})))
            .await
            .status,
        403
    );
    assert_eq!(
        bob.send("POST", "/ui/keys/cleanup", Some(json!({})))
            .await
            .status,
        403
    );
    h.finish().await;
}

#[tokio::test]
async fn team_settings_update() {
    let h = Harness::new().await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let team = alice.get("/ui/team").await;
    assert_eq!(team["team"]["name"], "Acme");
    assert_eq!(team["team"]["is_mcp_server_enabled"], true);
    assert_eq!(team["members"].as_array().unwrap().len(), 2);
    assert_eq!(team["members"][0]["two_factor"], false);

    let body = |name: &str, twofa: bool| {
        json!({
            "name": name,
            "description": "Docs team",
            "is_mcp_server_enabled": false,
            "is_build_server_fallback_enabled": false,
            "is_two_factor_required": twofa,
        })
    };
    alice
        .send("PATCH", "/ui/team", Some(body("", false)))
        .await
        .assert(
            422,
            r#"{"message":"Validation failed.","errors":{"name":["The Name field is required."]}}"#,
        );
    // Requiring 2FA needs it on the acting account first.
    alice.send("PATCH", "/ui/team", Some(body("Acme", true))).await.assert(
        422,
        r#"{"message":"Enable two-factor authentication on your profile before you require it for the team."}"#,
    );
    let r = alice
        .send("PATCH", "/ui/team", Some(body("Acme Inc", false)))
        .await;
    r.assert(200, r#"{"message":"Team updated."}"#);
    let team = alice.get("/ui/team").await;
    assert_eq!(team["team"]["name"], "Acme Inc");
    assert_eq!(team["team"]["description"], "Docs team");
    assert_eq!(team["team"]["is_build_server_fallback_enabled"], false);
    // The session reflects the new name.
    let info = alice.get("/ui/session").await;
    assert_eq!(info["current_team"]["name"], "Acme Inc");

    let bob = Ui::login(&h, "bob@example.test").await;
    assert_eq!(
        bob.send("PATCH", "/ui/team", Some(body("Mine", false)))
            .await
            .status,
        403
    );
    // Members do not see others' 2FA state.
    assert_eq!(
        bob.get("/ui/team").await["members"][0]["two_factor"],
        Value::Null
    );
    h.finish().await;
}

#[tokio::test]
async fn member_roles_and_removal() {
    let h = Harness::new().await;
    let bob = Ui::login(&h, "bob@example.test").await;
    bob.send(
        "POST",
        "/ui/team/members/1/role",
        Some(json!({"role": "member"})),
    )
    .await
    .assert(
        403,
        r#"{"message":"You are not authorized to perform this action.","error":"Unauthorized"}"#,
    );

    let alice = Ui::login(&h, "alice@example.test").await;
    let r = alice
        .send(
            "POST",
            "/ui/team/members/2/role",
            Some(json!({"role": "admin"})),
        )
        .await;
    r.assert(200, r#"{"message":"Member updated."}"#);
    let role: String =
        sqlx::query_scalar("SELECT role FROM team_user WHERE team_id = 1 AND user_id = 2")
            .fetch_one(h.tdb.db.pool())
            .await
            .unwrap();
    assert_eq!(role, "admin");
    // A promotion keeps the member's tokens for this team; a demotion revokes them
    // (tests/permissions.rs).
    let tokens: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM personal_access_tokens WHERE tokenable_id = 2 AND team_id = '1'",
    )
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    assert_eq!(tokens, 2);

    // An admin cannot act on an owner.
    let bob = Ui::login(&h, "bob@example.test").await;
    bob.send("DELETE", "/ui/team/members/1", None).await.assert(
        403,
        r#"{"message":"You are not authorized to perform this action."}"#,
    );
    // Removal detaches the member and clears their stored team.
    exec(&h, "UPDATE users SET current_team_id = 1 WHERE id = 2").await;
    alice
        .send("DELETE", "/ui/team/members/2", None)
        .await
        .assert(200, r#"{"message":"Member removed."}"#);
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM team_user WHERE team_id = 1 AND user_id = 2")
            .fetch_one(h.tdb.db.pool())
            .await
            .unwrap();
    assert_eq!(left, 0);
    let current: Option<i64> = sqlx::query_scalar("SELECT current_team_id FROM users WHERE id = 2")
        .fetch_one(h.tdb.db.pool())
        .await
        .unwrap();
    assert_eq!(current, None);
    alice
        .send("DELETE", "/ui/team/members/2", None)
        .await
        .assert(404, r#"{"message":"Member not found."}"#);
    h.finish().await;
}

#[tokio::test]
async fn servers_form_create_list_and_delete() {
    let h = Harness::new().await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let r = alice
        .send(
            "POST",
            "/ui/keys/generate",
            Some(json!({"type": "ed25519"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let form = alice.get("/ui/servers/form").await;
    let key_id = form["keys"][0]["id"].as_i64().unwrap();
    assert_eq!(form["name"].as_str().unwrap().split('-').count(), 3);

    // Livewire ByIp messages.
    let r = alice
        .send("POST", "/ui/servers", Some(json!({"name": "web", "ip": "", "user": "", "port": 0, "server_role": "x", "private_key_id": key_id})))
        .await;
    assert_eq!(
        r.json()["errors"],
        json!({
            "ip": ["The IP Address/Domain is required."],
            "user": ["The User field is required."],
            "port": ["The Port field must be between 1 and 65535."],
            "server_role": ["The selected Server Role is invalid."]
        })
    );
    let body = json!({"name": "web", "ip": "10.9.9.9", "user": "root", "port": 22, "server_role": "both", "private_key_id": key_id});
    let r = alice.send("POST", "/ui/servers", Some(body.clone())).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let uuid = r.json()["uuid"].as_str().unwrap().to_string();
    alice.send("POST", "/ui/servers", Some(body)).await.assert(
        422,
        r#"{"message":"A server with this IP\/Domain already exists."}"#,
    );
    // ByIp sets the proxy status before the type, and saves the default role
    // without touching the settings row.
    let (proxy, role_updated): (String, bool) = sqlx::query_as(
        "SELECT s.proxy::text, ss.updated_at > ss.created_at FROM servers s JOIN server_settings ss ON ss.server_id = s.id WHERE s.uuid = $1",
    )
    .bind(&uuid)
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    assert_eq!(
        proxy,
        r#"{"redirect_enabled":true,"status":"exited","type":"TRAEFIK"}"#
    );
    assert!(!role_updated);

    let list = alice.get("/ui/servers").await;
    let s = &list["servers"][0];
    assert_eq!(s["status"], "Validation required");
    assert_eq!(s["functional"], false);
    assert_eq!(list["confirm"], json!({"text": true, "password": true}));

    // Deleting from the UI asks for the account password.
    alice
        .send(
            "POST",
            &format!("/ui/servers/{uuid}/delete"),
            Some(json!({"password": "nope"})),
        )
        .await
        .assert(422, r#"{"message":"The provided password is incorrect."}"#);
    let bob = Ui::login(&h, "bob@example.test").await;
    assert_eq!(
        bob.send(
            "POST",
            &format!("/ui/servers/{uuid}/delete"),
            Some(json!({"password": common::PASSWORD}))
        )
        .await
        .status,
        403
    );
    alice
        .send(
            "POST",
            &format!("/ui/servers/{uuid}/delete"),
            Some(json!({"password": common::PASSWORD})),
        )
        .await
        .assert(200, r#"{"message":"Server deleted."}"#);
    assert_eq!(alice.get("/ui/servers").await["servers"], json!([]));
    h.finish().await;
}

/// `ActiveDeployments`: the five newest unfinished and the five newest finished deployments of
/// the team's applications, deleted ones included; the finished list reads at most five per app.
#[tokio::test]
async fn dashboard_recent_deployments() {
    let h = Harness::new().await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let r = alice
        .send(
            "POST",
            "/ui/api/v1/projects",
            Some(json!({"name": "Deploys"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let uuid = r.json()["uuid"].as_str().unwrap().to_string();
    exec_with(
        &h,
        "INSERT INTO applications (id, uuid, name, environment_id, build_pack, git_branch, git_repository, \
                                   destination_type, destination_id, deleted_at) \
         SELECT v.id, v.uuid, v.name, e.id, 'dockerfile', 'main', 'r', 'App\\Models\\StandaloneDocker', 0, v.deleted \
           FROM environments e JOIN projects p ON p.id = e.project_id, \
                (VALUES (901, 'app-a', 'a', NULL::timestamp), (902, 'app-b', 'b', now()::timestamp)) v(id, uuid, name, deleted) \
          WHERE p.uuid = $1",
        &uuid,
    )
    .await;
    // App a: eight finished (ids 1..8) and one in progress; deleted app b: two finished, newest.
    exec(
        &h,
        "INSERT INTO application_deployment_queues (id, application_id, deployment_uuid, status, application_name) \
         SELECT i, '901', 'd' || i, 'finished', 'a' FROM generate_series(1, 8) i; \
         INSERT INTO application_deployment_queues (id, application_id, deployment_uuid, status, application_name) VALUES \
           (9, '901', 'd9', 'in_progress', 'a'), (10, '902', 'd10', 'failed', 'b'), (11, '902', 'd11', 'finished', 'b'), \
           (12, '999', 'd12', 'finished', 'elsewhere')",
    )
    .await;
    let v = alice.get("/ui/layout/recent-deployments").await;
    let ids = |k: &str| -> Vec<i64> {
        v[k].as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_i64().unwrap())
            .collect()
    };
    assert_eq!(ids("active"), vec![9]);
    assert_eq!(ids("recent"), vec![11, 10, 8, 7, 6]);
    assert_eq!(v["recent"][0]["application_uuid"], "app-b");
    assert_eq!(v["recent"][0]["project"], "Deploys");
    h.finish().await;
}

/// What's New is the changelog the build ships (ADR 0020), read per user in `user_changelog_reads`.
#[tokio::test]
async fn whats_new_reads_the_shipped_changelog_per_user() {
    let h = Harness::new().await;
    // A read Coolify stored for one of its own releases stays, and counts for nothing here.
    exec(
        &h,
        "INSERT INTO user_changelog_reads (id, user_id, release_tag, read_at, created_at, updated_at) \
         VALUES (1, 1, 'v4.0.0-beta.420', now(), now(), now()); \
         SELECT setval('user_changelog_reads_id_seq', 1);",
    )
    .await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;
    let running = format!("v{}", coolify_domain::version::RELEASE);

    let page = alice.get("/ui/changelog").await;
    assert_eq!(page["current_version"], running);
    let entries = page["entries"].as_array().unwrap();
    let tags: Vec<&str> = entries
        .iter()
        .map(|e| e["tag_name"].as_str().unwrap())
        .collect();
    assert!(tags.contains(&running.as_str()), "{tags:?}");
    assert!(
        !tags
            .iter()
            .any(|t| t.contains("beta") || t.eq_ignore_ascii_case("unreleased"))
    );
    // Newest first; the same day goes by version.
    let (pos_101, pos_100) = (
        tags.iter().position(|t| *t == "v1.0.1").unwrap(),
        tags.iter().position(|t| *t == "v1.0.0").unwrap(),
    );
    assert!(pos_101 < pos_100, "{tags:?}");
    for e in entries {
        let tag = e["tag_name"].as_str().unwrap();
        assert_eq!(
            e["url"],
            format!("https://github.com/devsolux/coolify/releases/tag/{tag}")
        );
        assert_eq!(e["is_read"], false);
        assert!(!e["content_html"].as_str().unwrap().contains("<script"));
    }
    assert_eq!(page["unread"], tags.len());

    // Only a release the panel shows can be marked.
    for tag in [
        json!("v9.9.9"),
        json!("v4.0.0-beta.420"),
        json!(null),
        json!(""),
    ] {
        let r = alice
            .send("POST", "/ui/changelog/read", Some(json!({"tag": tag})))
            .await;
        assert_eq!(r.status, 422, "{tag}: {}", r.body);
        assert_eq!(r.json()["errors"]["tag"][0], "The selected tag is invalid.");
    }

    // Marking the same release from several tabs at once is one row.
    let mark = || alice.send("POST", "/ui/changelog/read", Some(json!({"tag": "v1.0.0"})));
    let (a, b, c, d) = tokio::join!(mark(), mark(), mark(), mark());
    for r in [a, b, c, d] {
        assert_eq!(r.status, 200, "{}", r.body);
    }
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM user_changelog_reads WHERE user_id = 1 AND release_tag = 'v1.0.0'",
    )
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    assert_eq!(rows, 1);
    let page = alice.get("/ui/changelog").await;
    assert_eq!(page["unread"], tags.len() - 1);
    let read: Vec<&str> = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["is_read"] == true)
        .map(|e| e["tag_name"].as_str().unwrap())
        .collect();
    assert_eq!(read, ["v1.0.0"]);
    // Bob's reads are his own.
    assert_eq!(bob.get("/ui/changelog").await["unread"], tags.len());

    // Mark all, twice: every shown release once, and the old row left as it was.
    for _ in 0..2 {
        let r = alice
            .send("POST", "/ui/changelog/read-all", Some(json!({})))
            .await;
        assert_eq!(r.status, 200, "{}", r.body);
    }
    assert_eq!(alice.get("/ui/changelog").await["unread"], 0);
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT release_tag FROM user_changelog_reads WHERE user_id = 1 ORDER BY release_tag",
    )
    .fetch_all(h.tdb.db.pool())
    .await
    .unwrap();
    let mut expected: Vec<String> = tags.iter().map(|t| (*t).to_owned()).collect();
    expected.push("v4.0.0-beta.420".to_owned());
    expected.sort();
    assert_eq!(stored, expected);
    assert_eq!(bob.get("/ui/changelog").await["unread"], tags.len());
    h.finish().await;
}

/// The feedback form is gone (ADR 0020): `POST /api/feedback` and `POST /ui/help` are routes that
/// do not exist, for guests, tokens and sessions alike, however often they are called.
#[tokio::test]
async fn feedback_routes_are_gone() {
    const NOT_FOUND: &str = r#"{"message":"Not found.","docs":"https:\/\/coolify.io\/docs"}"#;
    let h = Harness::new().await;
    let feedback = json!({"content": "Feedback from the test"});
    // Upstream throttles feedback at 3 a minute: a live route would answer 429 before the 6th.
    for _ in 0..6 {
        h.call("POST", "/api/feedback", None, Some(feedback.clone()))
            .await
            .assert(404, NOT_FOUND);
        h.call(
            "POST",
            "/api/feedback",
            Some("acme_owner_write"),
            Some(feedback.clone()),
        )
        .await
        .assert(404, NOT_FOUND);
    }
    let ui = Ui::login(&h, "alice@example.test").await;
    for path in ["/ui/help", "/ui/api/feedback"] {
        for _ in 0..4 {
            let r = ui
                .send(
                    "POST",
                    path,
                    Some(json!({"subject": "Help", "description": "x"})),
                )
                .await;
            assert_eq!(r.status, 404, "{path}: {}", r.body);
        }
    }
    h.finish().await;
}

/// Sponsor us is gone (ADR 0020): Advanced settings neither show nor save
/// `is_sponsorship_popup_enabled`, and the column keeps what an older build stored.
#[tokio::test]
async fn the_sponsorship_setting_is_ignored_and_kept() {
    let h = Harness::new().await;
    let root = Ui::login(&h, "root@example.test").await;
    let stored = |h: &Harness| {
        let pool = h.tdb.db.pool().clone();
        async move {
            sqlx::query_scalar::<_, bool>(
                "SELECT is_sponsorship_popup_enabled FROM instance_settings WHERE id = 0",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    for before in [true, false] {
        sqlx::query("UPDATE instance_settings SET is_sponsorship_popup_enabled = $1 WHERE id = 0")
            .bind(before)
            .execute(h.tdb.db.pool())
            .await
            .unwrap();
        let page = root.get("/ui/settings/advanced").await;
        let mut values = page["settings"].as_object().unwrap().clone();
        assert!(!values.contains_key("is_sponsorship_popup_enabled"));
        // A form from an older build still sends it; the value is not written.
        values.insert("is_sponsorship_popup_enabled".into(), json!(!before));
        let r = root
            .send(
                "POST",
                "/ui/settings/advanced",
                Some(json!({"action": "instant", "values": values})),
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert!(
            r.json()["settings"]
                .get("is_sponsorship_popup_enabled")
                .is_none()
        );
        assert_eq!(stored(&h).await, before);
        // The layout no longer carries it either.
        let layout = root.get("/ui/layout").await;
        assert_eq!(
            layout.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["any_notification_enabled"]
        );
    }
    h.finish().await;
}
