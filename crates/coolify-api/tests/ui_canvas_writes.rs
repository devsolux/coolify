//! What the canvases change, and who may (`/canvas/api`). Since 4.7.7 a member's in-memory canvas
//! token holds the abilities their access grants give somewhere, so a member with write on one
//! project passes `api.ability:write` everywhere. The controllers then authorize the target:
//! `SharedVariableCanvasController` asks `viewSharedVariables` on the scope and
//! `manageEnvironment` on the resource, `TagCanvasController` asks `update` on the resource, and
//! the environment, project and server canvases ask `update` on what they change.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{Value, json};

/// Projects One and Two of Acme, each with an application and a Redis on `srv-a`; a team variable,
/// a variable of project Two, a tag on Two's application, and a link between Two's resources.
const FIXTURE: &str = r#"
INSERT INTO private_keys (id, uuid, name, private_key, team_id) VALUES (900, 'pk', 'k', 'x', 1);
INSERT INTO servers (id, uuid, name, ip, port, team_id, private_key_id) VALUES (900, 'srv-a', 'alpha', '10.0.0.1', 22, 1, 900);
INSERT INTO server_settings (server_id, is_reachable, is_usable) VALUES (900, true, true);
INSERT INTO standalone_dockers (id, name, uuid, network, server_id) VALUES (910, 'coolify', 'dest-a', 'coolify', 900);
INSERT INTO projects (id, uuid, name, team_id, created_at, updated_at) VALUES
  (101, 'p-one', 'One', 1, now(), now()),
  (102, 'p-two', 'Two', 1, now(), now());
INSERT INTO environments (id, uuid, name, project_id, created_at, updated_at) VALUES
  (201, 'e-one', 'production', 101, now(), now()),
  (202, 'e-two', 'production', 102, now(), now());
INSERT INTO applications (id, uuid, name, environment_id, build_pack, git_branch, git_repository, destination_type, destination_id) VALUES
  (301, 'app-one', 'web-one', 201, 'dockerfile', 'main', 'r', 'App\Models\StandaloneDocker', 910),
  (302, 'app-two', 'web-two', 202, 'dockerfile', 'main', 'r', 'App\Models\StandaloneDocker', 910);
INSERT INTO standalone_redis (id, uuid, name, environment_id, destination_type, destination_id) VALUES
  (401, 'redis-one', 'cache-one', 201, 'App\Models\StandaloneDocker', 910),
  (402, 'redis-two', 'cache-two', 202, 'App\Models\StandaloneDocker', 910);
INSERT INTO shared_environment_variables (id, key, value, type, team_id, project_id, created_at, updated_at) VALUES
  (501, 'TEAM_KEY', 'x', 'team', 1, NULL, now(), now()),
  (502, 'PROJECT_KEY', 'x', 'project', 1, 102, now(), now());
INSERT INTO tags (id, uuid, name, team_id, created_at, updated_at) VALUES (601, 'tag-1', 'prod', 1, now(), now());
INSERT INTO taggables (tag_id, taggable_id, taggable_type) VALUES (601, 302, 'App\Models\Application');
INSERT INTO resource_links (id, uuid, environment_id, source_type, source_id, target_type, target_id, created_at, updated_at) VALUES
  (701, 'link-1', 202, 'App\Models\Application', 302, 'App\Models\StandaloneRedis', 402, now(), now());
"#;

const UNAUTHORIZED: &str =
    r#"{"message":"You are not authorized to perform this action.","error":"Unauthorized"}"#;

struct Canvas<'a> {
    h: &'a Harness,
    cookie: String,
    csrf: String,
}

impl Canvas<'_> {
    async fn login<'a>(h: &'a Harness, email: &str) -> Canvas<'a> {
        let (cookie, csrf) = h.ui_login(email).await;
        Canvas { h, cookie, csrf }
    }

    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> common::Resp {
        self.h
            .request(
                method,
                &format!("/canvas/api/{path}"),
                &[
                    ("cookie", &self.cookie),
                    ("x-csrf-token", &self.csrf),
                    ("x-canvas-team", "1"),
                ],
                body,
            )
            .await
    }
}

/// Bob's access in Acme.
async fn grant(h: &Harness, access: Value) {
    sqlx::query("UPDATE team_user SET access = $1::json WHERE team_id = 1 AND user_id = 2")
        .bind(access.to_string())
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
}

/// Team-wide read, and write on project One only.
async fn reader_writing_project_one(h: &Harness) {
    grant(
        h,
        json!([
            {"scope": "team", "levels": ["read"]},
            {"scope": "project", "uuid": "p-one", "levels": ["write"]},
        ]),
    )
    .await;
}

async fn count(h: &Harness, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(h.tdb.db.pool())
        .await
        .unwrap()
}

/// Variables of Two's application, without the preview copies.
async fn variables_of_app_two(h: &Harness) -> i64 {
    count(
        h,
        r"SELECT count(*) FROM environment_variables WHERE resourceable_type = 'App\Models\Application' AND resourceable_id = 302 AND NOT is_preview",
    )
    .await
}

/// `storeLink` and `destroyLink` of the team's shared variables: `authorize('manageEnvironment',
/// $resource)` after the target is found.
#[tokio::test]
async fn a_shared_variable_link_needs_write_on_the_resource() {
    let h = Harness::with_extra_sql(FIXTURE).await;
    reader_writing_project_one(&h).await;
    let bob = Canvas::login(&h, "bob@example.test").await;
    let link = |target: &str| json!({"source": "variable:501", "target": target});

    bob.send(
        "POST",
        "shared-variables/team/canvas/links",
        Some(link("app-two")),
    )
    .await
    .assert(403, UNAUTHORIZED);
    assert_eq!(variables_of_app_two(&h).await, 0);
    // Project One's application takes it.
    let r = bob
        .send(
            "POST",
            "shared-variables/team/canvas/links",
            Some(link("app-one")),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);

    // Alice links Two's application; Bob cannot remove the link.
    let alice = Canvas::login(&h, "alice@example.test").await;
    let r = alice
        .send(
            "POST",
            "shared-variables/team/canvas/links",
            Some(link("app-two")),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(variables_of_app_two(&h).await, 1);
    bob.send(
        "DELETE",
        "shared-variables/team/canvas/links/variable:501%7Capp-two",
        None,
    )
    .await
    .assert(403, UNAUTHORIZED);
    assert_eq!(variables_of_app_two(&h).await, 1);
    let r = alice
        .send(
            "DELETE",
            "shared-variables/team/canvas/links/variable:501%7Capp-two",
            None,
        )
        .await;
    r.assert(200, r#"{"message":"Link removed."}"#);
    assert_eq!(variables_of_app_two(&h).await, 0);
    h.finish().await;
}

/// `authorize('viewSharedVariables', $owner)` in `storeLink` and `destroyLink`, as in `show`: a
/// member who can change a resource of a project but cannot read the project gets none of its
/// variables.
#[tokio::test]
async fn a_shared_variable_link_needs_read_on_the_scope() {
    let h = Harness::with_extra_sql(FIXTURE).await;
    grant(
        &h,
        json!([{"scope": "resource", "uuid": "app-two", "levels": ["write"]}]),
    )
    .await;
    let bob = Canvas::login(&h, "bob@example.test").await;
    bob.send("GET", "shared-variables/project/p-two/canvas", None)
        .await
        .assert(403, UNAUTHORIZED);
    bob.send(
        "POST",
        "shared-variables/project/p-two/canvas/links",
        Some(json!({"source": "variable:502", "target": "app-two"})),
    )
    .await
    .assert(403, UNAUTHORIZED);
    bob.send(
        "DELETE",
        "shared-variables/project/p-two/canvas/links/variable:502%7Capp-two",
        None,
    )
    .await
    .assert(403, UNAUTHORIZED);
    assert_eq!(variables_of_app_two(&h).await, 0);
    h.finish().await;
}

/// `TagCanvasController`: `authorize('update', $resource)`, with the deny messages of
/// `ApplicationPolicy` and `DatabasePolicy`.
#[tokio::test]
async fn tagging_needs_write_on_the_resource() {
    let h = Harness::with_extra_sql(FIXTURE).await;
    reader_writing_project_one(&h).await;
    let bob = Canvas::login(&h, "bob@example.test").await;
    let tag = |target: &str| json!({"source": "tag:tag-1", "target": target});
    let taggables = || count(&h, "SELECT count(*) FROM taggables WHERE tag_id = 601");

    bob.send("POST", "tags/canvas/links", Some(tag("redis-two")))
        .await
        .assert(
            403,
            r#"{"message":"You need at least admin or owner permissions to update this database.","error":"Unauthorized"}"#,
        );
    bob.send("DELETE", "tags/canvas/links/tag:tag-1%7Capp-two", None)
        .await
        .assert(
            403,
            r#"{"message":"You need at least admin or owner permissions to update this application.","error":"Unauthorized"}"#,
        );
    assert_eq!(taggables().await, 1);

    let r = bob
        .send("POST", "tags/canvas/links", Some(tag("app-one")))
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(taggables().await, 2);
    h.finish().await;
}

/// `EnvironmentCanvasController`: `authorize('update', $environment)` before positions and links
/// change.
#[tokio::test]
async fn the_environment_canvas_needs_write_on_the_environment() {
    let h = Harness::with_extra_sql(FIXTURE).await;
    reader_writing_project_one(&h).await;
    let bob = Canvas::login(&h, "bob@example.test").await;
    let two = "projects/p-two/environments/e-two/canvas";
    let links = || count(&h, "SELECT count(*) FROM resource_links");

    for (method, path, body) in [
        (
            "PATCH",
            format!("{two}/positions"),
            Some(json!({"positions": {"app-two": {"x": 1, "y": 2}}})),
        ),
        (
            "POST",
            format!("{two}/links"),
            Some(json!({"source": "redis-two", "target": "app-two"})),
        ),
        (
            "PATCH",
            format!("{two}/links/link-1"),
            Some(json!({"label": "cache"})),
        ),
        ("DELETE", format!("{two}/links/link-1"), None),
    ] {
        bob.send(method, &path, body)
            .await
            .assert(403, UNAUTHORIZED);
    }
    assert_eq!(links().await, 1);
    let label: Option<String> =
        sqlx::query_scalar("SELECT label FROM resource_links WHERE uuid = 'link-1'")
            .fetch_one(h.tdb.db.pool())
            .await
            .unwrap();
    assert_eq!(label, None);

    // Project One's environment is Bob's to change.
    let r = bob
        .send(
            "POST",
            "projects/p-one/environments/e-one/canvas/links",
            Some(json!({"source": "app-one", "target": "redis-one"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(links().await, 2);
    h.finish().await;
}

/// `ProjectCanvasController` and `ServerCanvasController::updatePositions`: `update` on every
/// project or server that moves.
#[tokio::test]
async fn moving_a_card_needs_update_on_what_it_shows() {
    let h = Harness::with_extra_sql(FIXTURE).await;
    reader_writing_project_one(&h).await;
    let bob = Canvas::login(&h, "bob@example.test").await;
    let at = |uuid: &str| json!({"positions": {uuid: {"x": 10, "y": 20}}});

    bob.send("PATCH", "projects/canvas/positions", Some(at("p-two")))
        .await
        .assert(403, UNAUTHORIZED);
    bob.send("PATCH", "projects/canvas/positions", Some(at("p-one")))
        .await
        .assert(200, r#"{"positions":{"p-one":{"x":10,"y":20}}}"#);
    // A server needs an admin of its team.
    bob.send("PATCH", "servers/canvas/positions", Some(at("srv-a")))
        .await
        .assert(403, UNAUTHORIZED);
    let moved = || {
        count(
            &h,
            "SELECT count(*) FROM servers WHERE id = 900 AND canvas_position IS NOT NULL",
        )
    };
    assert_eq!(moved().await, 0);
    let alice = Canvas::login(&h, "alice@example.test").await;
    alice
        .send("PATCH", "servers/canvas/positions", Some(at("srv-a")))
        .await
        .assert(200, r#"{"positions":{"srv-a":{"x":10,"y":20}}}"#);
    assert_eq!(moved().await, 1);
    h.finish().await;
}
