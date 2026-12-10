//! `find_resource_destination_for_current_team()` in the web UI's create forms: the destination's
//! server must host resources (`canHostResources()`), then pass `ServerPolicy::placeResource`
//! (8011d0d6a), like the REST API. coolify-rs adds its own rule to the policy: a
//! database host takes no resource (ADR 0016). The components that call the finder inside `try`
//! show the refusal as a toast; the others answer 403.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use coolify_dbhost_control::guard;
use serde_json::{Value, json};

const HOST_DENIED: &str = "Only an admin can place resources on the server that runs Coolify.";
const SERVER_DENIED: &str = "You need write access on the whole team, or on a resource that already runs on this server, to place resources on it.";

/// Four servers of Acme, each with a destination: `srv-a` runs the application and the Redis of
/// project A, `srv-local` is the Coolify host (`host.docker.internal`), `srv-build` is a build
/// server and `srv-db` becomes a database host. Project B has nothing yet.
const FIXTURE: &str = r#"
INSERT INTO private_keys (id, uuid, name, private_key, team_id) VALUES (900, 'pk', 'k', 'x', 1);
INSERT INTO servers (id, uuid, name, ip, port, team_id, private_key_id) VALUES
  (900, 'srv-a', 'alpha', '10.0.0.1', 22, 1, 900),
  (901, 'srv-local', 'local', 'host.docker.internal', 22, 1, 900),
  (902, 'srv-build', 'builder', '10.0.0.2', 22, 1, 900),
  (903, 'srv-db', 'db-01', '10.0.0.3', 22, 1, 900);
INSERT INTO server_settings (server_id, is_reachable, is_usable, server_role) VALUES
  (900, true, true, 'both'), (901, true, true, 'both'), (902, true, true, 'build'), (903, true, true, 'both');
INSERT INTO standalone_dockers (id, name, uuid, network, server_id) VALUES
  (910, 'coolify', 'dest-a', 'coolify', 900),
  (911, 'coolify', 'dest-local', 'coolify', 901),
  (912, 'coolify', 'dest-build', 'coolify', 902),
  (913, 'coolify', 'dest-db', 'coolify', 903);
INSERT INTO projects (id, uuid, name, team_id, created_at, updated_at) VALUES
  (800, 'proj-a', 'A', 1, now(), now()),
  (801, 'proj-b', 'B', 1, now(), now());
INSERT INTO environments (id, uuid, name, project_id, created_at, updated_at) VALUES
  (810, 'env-a', 'production', 800, now(), now()),
  (811, 'env-b', 'production', 801, now(), now());
INSERT INTO applications (id, uuid, name, environment_id, build_pack, git_branch, git_repository, destination_type, destination_id) VALUES
  (820, 'app-a', 'shop', 810, 'dockerfile', 'main', 'r', 'App\Models\StandaloneDocker', 910);
INSERT INTO standalone_redis (id, uuid, name, environment_id, destination_type, destination_id)
  VALUES (840, 'redis-a', 'cache', 810, 'App\Models\StandaloneDocker', 910);
"#;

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

    async fn post(&self, path: &str, body: Value) -> common::Resp {
        self.h
            .request(
                "POST",
                path,
                &[("cookie", &self.cookie), ("x-csrf-token", &self.csrf)],
                Some(body),
            )
            .await
    }
}

async fn exec(h: &Harness, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
}

/// Bob's access in Acme.
async fn grant(h: &Harness, access: Value) {
    sqlx::query("UPDATE team_user SET access = $1::json WHERE team_id = 1 AND user_id = 2")
        .bind(access.to_string())
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
}

fn database(env: &str, destination: &str) -> Value {
    json!({
        "project_uuid": if env == "env-a" { "proj-a" } else { "proj-b" },
        "environment_uuid": env,
        "destination_uuid": destination,
        "type": "mysql",
    })
}

fn service(destination: &str) -> Value {
    json!({
        "project_uuid": "proj-a",
        "environment_uuid": "env-a",
        "destination_uuid": destination,
        "type": "one-click-service-whoami",
    })
}

fn docker_image(destination: &str) -> Value {
    json!({
        "project_uuid": "proj-a",
        "environment_uuid": "env-a",
        "destination_uuid": destination,
        "image_name": "nginx",
        "image_tag": "1.27",
    })
}

fn denied(message: &str) -> Value {
    json!({"message": message, "error": "Unauthorized"})
}

/// Resources on one of the fixture's destinations, besides the fixture's own.
async fn placed_on(h: &Harness, destination_id: i64) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM standalone_mysqls WHERE destination_id = $1) \
              + (SELECT count(*) FROM services WHERE destination_id = $1) \
              + (SELECT count(*) FROM applications WHERE destination_id = $1 AND id <> 820)",
    )
    .bind(destination_id)
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap()
}

/// `placeResource` on the Coolify host: a member with team-wide write is refused, an owner is not.
#[tokio::test]
async fn only_an_admin_places_a_resource_on_the_coolify_host() {
    let h = Harness::with_extra_sql(FIXTURE).await;
    grant(&h, json!([{"scope": "team", "levels": ["read", "write"]}])).await;
    let bob = Ui::login(&h, "bob@example.test").await;

    for (path, body) in [
        ("/ui/databases", database("env-a", "dest-local")),
        ("/ui/services", service("dest-local")),
        ("/ui/applications", docker_image("dest-local")),
    ] {
        let r = bob.post(path, body).await;
        assert_eq!(r.status, 403, "{path}: {}", r.body);
        assert_eq!(r.json(), denied(HOST_DENIED), "{path}");
    }
    assert_eq!(placed_on(&h, 911).await, 0);

    // Team-wide write is enough on any other server.
    let r = bob.post("/ui/databases", database("env-a", "dest-a")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = bob.post("/ui/applications", docker_image("dest-a")).await;
    assert_eq!(r.status, 201, "{}", r.body);

    // The owner places it on the Coolify host.
    let alice = Ui::login(&h, "alice@example.test").await;
    let r = alice
        .post("/ui/databases", database("env-a", "dest-local"))
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(placed_on(&h, 911).await, 1);
    h.finish().await;
}

/// `AccessResolver::allowsOnServer`: write on one project places resources only on the servers
/// where a resource the member can write already runs.
#[tokio::test]
async fn write_on_one_project_places_only_where_its_resources_run() {
    let h = Harness::with_extra_sql(FIXTURE).await;
    grant(
        &h,
        json!([
            {"scope": "team", "levels": ["read"]},
            {"scope": "project", "uuid": "proj-b", "levels": ["read", "write"]},
        ]),
    )
    .await;
    let bob = Ui::login(&h, "bob@example.test").await;

    // srv-a runs only project A's resources, which Bob can read but not change.
    let r = bob.post("/ui/databases", database("env-b", "dest-a")).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.json(), denied(SERVER_DENIED));
    assert_eq!(placed_on(&h, 910).await, 0);

    // Once a resource of project B runs there, the server takes more.
    exec(
        &h,
        r"INSERT INTO standalone_redis (id, uuid, name, environment_id, destination_type, destination_id)
          VALUES (841, 'redis-b', 'queue', 811, 'App\Models\StandaloneDocker', 910)",
    )
    .await;
    let r = bob.post("/ui/databases", database("env-b", "dest-a")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(placed_on(&h, 910).await, 1);
    h.finish().await;
}

/// `canHostResources()`: a build server is not a destination for a new resource.
#[tokio::test]
async fn a_build_server_hosts_no_new_resource() {
    let h = Harness::with_extra_sql(FIXTURE).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    for (path, body) in [
        ("/ui/databases", database("env-a", "dest-build")),
        ("/ui/services", service("dest-build")),
        ("/ui/applications", docker_image("dest-build")),
    ] {
        let r = alice.post(path, body).await;
        assert_eq!(r.status, 404, "{path}: {}", r.body);
        assert_eq!(
            r.json(),
            json!({"message": "Destination not found."}),
            "{path}"
        );
    }
    assert_eq!(placed_on(&h, 912).await, 0);
    h.finish().await;
}

/// ADR 0016: a database host takes no Coolify resource from the UI either, whoever asks. The forms
/// that call the finder inside `try` show the refusal as a toast.
#[tokio::test]
async fn a_database_host_takes_no_resource_from_the_ui() {
    let h = Harness::with_extra_sql(FIXTURE).await;
    coolify_dbhost_control::schema::migrate(&h.tdb.db)
        .await
        .unwrap();
    exec(
        &h,
        "INSERT INTO coolify_rs_dbhosts.hosts (uuid, server_id, team_id, state) \
         VALUES ('host-1', 903, 1, 'ready')",
    )
    .await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let place = json!({
        "project_uuid": "proj-a",
        "environment_uuid": "env-a",
        "destination_uuid": "dest-db",
    });
    let with = |extra: Value| {
        let mut body = place.clone();
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };

    // Outside `try`: 403.
    for (path, body) in [
        ("/ui/databases", database("env-a", "dest-db")),
        ("/ui/services", service("dest-db")),
        ("/ui/applications", docker_image("dest-db")),
        (
            "/ui/new/dockerfile",
            with(json!({"dockerfile": "FROM nginx\nEXPOSE 80"})),
        ),
        (
            "/ui/public-repository/scan",
            with(json!({
                "repository_url": "https://gitlab.com/example/shop",
                "git_branch": "main",
                "base_directory": "/",
            })),
        ),
    ] {
        let r = alice.post(path, body).await;
        assert_eq!(r.status, 403, "{path}: {}", r.body);
        assert_eq!(r.json(), denied(guard::PLACE_REFUSED), "{path}");
    }
    // Inside `submit()`'s `try`: the toast.
    for (path, body) in [
        (
            "/ui/public-repository",
            with(json!({
                "repository_url": "https://gitlab.com/example/shop",
                "git_branch": "main",
                "port": "3000",
                "build_pack": "nixpacks",
                "base_directory": "/",
            })),
        ),
        (
            "/ui/new/docker-compose",
            with(json!({
                "docker_compose_raw": "services:\n  web:\n    image: nginx\n",
            })),
        ),
    ] {
        let r = alice.post(path, body).await;
        assert_eq!(r.status, 422, "{path}: {}", r.body);
        assert_eq!(r.json(), json!({"message": guard::PLACE_REFUSED}), "{path}");
    }
    assert_eq!(placed_on(&h, 913).await, 0);
    h.finish().await;
}

/// ADR 0021: the server coolify-rs runs on stays open to resources when it is a shared database host, under the
/// Coolify host's own rule, while a dedicated host next to it still takes none.
#[tokio::test]
async fn the_coolify_host_takes_resources_as_a_shared_database_host() {
    let h = Harness::with_extra_sql(FIXTURE).await;
    coolify_dbhost_control::schema::migrate(&h.tdb.db)
        .await
        .unwrap();
    exec(
        &h,
        "INSERT INTO coolify_rs_dbhosts.hosts (uuid, server_id, team_id, state) \
         VALUES ('host-local', 901, 1, 'ready'), ('host-db', 903, 1, 'ready')",
    )
    .await;
    grant(&h, json!([{"scope": "team", "levels": ["read", "write"]}])).await;
    let bob = Ui::login(&h, "bob@example.test").await;
    let r = bob
        .post("/ui/databases", database("env-a", "dest-local"))
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(
        r.json(),
        denied(HOST_DENIED),
        "the Coolify host's rule still holds"
    );

    let alice = Ui::login(&h, "alice@example.test").await;
    for (path, body) in [
        ("/ui/databases", database("env-a", "dest-local")),
        ("/ui/applications", docker_image("dest-local")),
    ] {
        let r = alice.post(path, body).await;
        assert_eq!(r.status, 201, "{path}: {}", r.body);
    }
    assert_eq!(placed_on(&h, 911).await, 2);
    let r = alice
        .post("/ui/databases", database("env-a", "dest-db"))
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.json(), denied(guard::PLACE_REFUSED));
    assert_eq!(placed_on(&h, 913).await, 0);
    h.finish().await;
}
