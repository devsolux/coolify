//! Database hosts in the API (ADR 0016): the switch, who may see and start what, the eligibility reasons,
//! preflight as a task with its Activity, and the guards that keep Coolify's resources, proxy, delete and
//! transfer off a database host, also while the feature is switched off.
//!
//! `crates/coolify-dbhost-control/tests/tasks.rs` covers the tasks themselves against the real agent.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use common::Harness;
use coolify_dbhost_control::guard;
use serde_json::{Value, json};

/// Two servers of Acme: `ready` can become a database host, `busy` cannot. A project to place resources in.
const SERVERS: &str = r#"
INSERT INTO private_keys (id, uuid, name, private_key, team_id) VALUES (900, 'pk', 'k', 'x', 1);
INSERT INTO servers (id, uuid, name, ip, "user", team_id, private_key_id, proxy) VALUES
  (900, 'ready', 'db-01', '192.0.2.10', 'root', 1, 900, '{"type":"NONE"}'),
  (901, 'busy', 'web-01', '192.0.2.11', 'ubuntu', 1, 900, '{"type":"TRAEFIK"}');
INSERT INTO server_settings (server_id, is_reachable, is_usable, ssh_host_key) VALUES
  (900, true, true, 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl'),
  (901, false, false, NULL);
INSERT INTO projects (id, uuid, name, team_id, created_at, updated_at) VALUES (800, 'proj', 'Web', 1, now(), now());
INSERT INTO environments (id, uuid, name, project_id, created_at, updated_at) VALUES (810, 'env', 'production', 800, now(), now());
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
}

async fn exec(h: &Harness, sql: &str) {
    sqlx::raw_sql(sql).execute(h.tdb.db.pool()).await.unwrap();
}

async fn schema_exists(h: &Harness) -> bool {
    coolify_dbhost_control::schema::exists(&h.tdb.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn switched_off_every_route_is_not_found_and_nothing_is_created() {
    let h = Harness::with_extra_sql(SERVERS).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    for (method, path, body) in [
        ("GET", "/ui/database-hosts/nav", None),
        ("GET", "/ui/database-hosts", None),
        ("GET", "/ui/database-hosts/eligible-servers", None),
        (
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "ready"})),
        ),
        ("GET", "/ui/database-hosts/ready/status", None),
        ("GET", "/ui/database-hosts/ready/jobs", None),
    ] {
        let r = alice.send(method, path, body).await;
        assert_eq!(r.status, 404, "{method} {path}: {}", r.body);
        assert_eq!(
            r.json()["message"],
            "Database hosts are switched off on this instance."
        );
    }
    assert!(!schema_exists(&h).await);
    h.finish().await;
}

#[tokio::test]
async fn eligibility_names_what_keeps_a_server_from_becoming_a_host() {
    let h = Harness::with_database_hosts(SERVERS, Err("no builds".into())).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;

    let nav = alice.send("GET", "/ui/database-hosts/nav", None).await;
    assert_eq!(nav.json(), json!({"enabled": true, "admin": true}));
    assert_eq!(
        bob.send("GET", "/ui/database-hosts/nav", None).await.json(),
        json!({"enabled": true, "admin": false})
    );
    assert_eq!(
        alice.send("GET", "/ui/database-hosts", None).await.json(),
        json!({"hosts": [], "admin": true})
    );

    let r = alice
        .send("GET", "/ui/database-hosts/eligible-servers", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let servers = r.json()["servers"].clone();
    assert_eq!(servers[0]["uuid"], "ready");
    assert_eq!(servers[0]["name"], "db-01");
    assert_eq!(servers[0]["eligible"], true);
    assert_eq!(servers[0]["reasons"], json!([]));
    assert_eq!(servers[1]["uuid"], "busy");
    assert_eq!(servers[1]["eligible"], false);
    let codes: Vec<&str> = servers[1]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["code"].as_str().unwrap())
        .collect();
    assert_eq!(
        codes,
        [
            "not_root",
            "unreachable",
            "host_key_not_pinned",
            "has_proxy"
        ]
    );
    assert_eq!(
        servers[1]["reasons"][3]["message"],
        "It has a Coolify proxy. Set the proxy to None first."
    );

    // Members see the status of a server, not the list of candidates.
    let r = bob
        .send("GET", "/ui/database-hosts/eligible-servers", None)
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let status = bob
        .send("GET", "/ui/database-hosts/busy/status", None)
        .await
        .json();
    assert_eq!(status["host"], Value::Null);
    assert_eq!(status["eligible"], false);
    assert_eq!(status["admin"], false);

    // Another team's server does not exist for Carol.
    let carol = Ui::login(&h, "carol@example.test").await;
    let r = carol
        .send("GET", "/ui/database-hosts/ready/status", None)
        .await;
    assert_eq!(r.status, 404, "{}", r.body);
    h.finish().await;
}

#[tokio::test]
async fn preflight_is_a_task_with_its_activity() {
    let builds = tempfile::tempdir().unwrap();
    let build = b"agent";
    std::fs::write(builds.path().join("coolify-dbhost-x86_64"), build).unwrap();
    std::fs::write(
        builds.path().join("SHA256SUMS"),
        format!("{}  coolify-dbhost-x86_64\n", sha2_hex(build)),
    )
    .unwrap();
    let bundle = coolify_dbhost_control::bundle::Bundle::load(builds.path()).unwrap();
    let h = Harness::with_database_hosts(SERVERS, Ok(bundle)).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;

    let r = bob
        .send(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "ready"})),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);

    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "busy"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.json()["message"],
        "This server cannot become a database host."
    );
    assert_eq!(r.json()["reasons"][0]["code"], "not_root");

    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "nope"})),
        )
        .await;
    assert_eq!(r.status, 404, "{}", r.body);

    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "ready"})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job = r.json()["job"].clone();
    assert_eq!(job["action"], "preflight");
    assert_eq!(job["state"], "queued");
    let id = job["id"].as_str().unwrap().to_owned();
    for hidden in ["server_id", "team_id", "user_id", "host_offset"] {
        assert!(job.get(hidden).is_none(), "{hidden}");
    }

    // This instance has no commands configured, so the task ends at its first step; the Activity shows how.
    let path = format!("/ui/database-hosts/ready/jobs/{id}");
    let mut task = Value::Null;
    for _ in 0..250 {
        task = bob.send("GET", &path, None).await.json();
        if task["job"]["state"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(task["job"]["state"], "failed");
    let lines = task["lines"].as_array().unwrap();
    assert_eq!(lines[0]["msg"], "Agent");
    assert_eq!(lines[0]["level"], "step");
    assert_eq!(
        lines.last().unwrap()["msg"],
        "coolify-rs is still starting. Try again in a moment."
    );
    let next = task["next"].as_i64().unwrap();
    assert_eq!(next, lines.last().unwrap()["seq"].as_i64().unwrap());
    let rest = bob
        .send("GET", &format!("{path}?after={next}"), None)
        .await
        .json();
    assert_eq!(rest["lines"], json!([]));
    assert_eq!(rest["next"], next);

    let list = bob
        .send("GET", "/ui/database-hosts/ready/jobs", None)
        .await
        .json();
    assert_eq!(list["total"], 1);
    assert_eq!(list["page"], 1);
    assert_eq!(list["jobs"][0]["id"], id.as_str());

    // A task is found only under its own server, by a member of its team, with a well-formed id.
    for (who, path) in [
        (&bob, format!("/ui/database-hosts/busy/jobs/{id}")),
        (&bob, "/ui/database-hosts/ready/jobs/../../nav".to_owned()),
        (&bob, "/ui/database-hosts/ready/jobs/not-an-id".to_owned()),
    ] {
        let r = who.send("GET", &path, None).await;
        assert_eq!(r.status, 404, "{path}: {}", r.body);
    }
    let carol = Ui::login(&h, "carol@example.test").await;
    let r = carol.send("GET", &path, None).await;
    assert_eq!(r.status, 404, "{}", r.body);

    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM coolify_rs_dbhosts.audit WHERE action = 'preflight' AND server_id = 900 \
         AND user_id = 1 AND target = $1",
    )
    .bind(&id)
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    assert_eq!(audited, 1);
    h.finish().await;
}

fn sha2_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    hex_encode(&sha2::Sha256::digest(bytes))
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Enrolls `ready` the way enrollment will: a row in the hosts table. The feature stays off.
async fn enroll_ready(h: &Harness) {
    coolify_dbhost_control::schema::migrate(&h.tdb.db)
        .await
        .unwrap();
    exec(
        h,
        "INSERT INTO coolify_rs_dbhosts.hosts (uuid, server_id, team_id, state) \
         VALUES ('host-1', 900, 1, 'ready')",
    )
    .await;
}

#[tokio::test]
async fn guards_hold_while_the_feature_is_off() {
    let h = Harness::with_extra_sql(SERVERS).await;
    enroll_ready(&h).await;
    let owner = "acme_owner_root";

    // Resources: the placement policy refuses the host, whoever asks.
    let database = |server: &str| {
        json!({
            "project_uuid": "proj",
            "environment_name": "production",
            "server_uuid": server,
            "instant_deploy": false,
        })
    };
    let r = h
        .call(
            "POST",
            "/api/v1/databases/postgresql",
            Some(owner),
            Some(database("ready")),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(
        r.json(),
        json!({"message": guard::PLACE_REFUSED, "error": "Unauthorized"})
    );
    let r = h
        .call(
            "POST",
            "/api/v1/databases/postgresql",
            Some(owner),
            Some(database("busy")),
        )
        .await;
    assert_ne!(r.json()["message"], guard::PLACE_REFUSED, "{}", r.body);

    // Delete, through the API and the UI: refused before anything is removed.
    let r = h
        .call("DELETE", "/api/v1/servers/ready", Some(owner), None)
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.json(), json!({"message": guard::DELETE_REFUSED}));
    let alice = Ui::login(&h, "alice@example.test").await;
    let r = alice
        .send(
            "POST",
            "/ui/servers/ready/delete",
            Some(json!({"password": common::PASSWORD, "actions": ["remove_ssh_key"]})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.json()["message"], guard::DELETE_REFUSED);
    let live: i64 =
        sqlx::query_scalar("SELECT count(*) FROM servers WHERE id = 900 AND deleted_at IS NULL")
            .fetch_one(h.tdb.db.pool())
            .await
            .unwrap();
    assert_eq!(live, 1);

    // Transfer to another instance.
    let r = alice
        .send(
            "POST",
            "/ui/server-page/ready/transfer/migrate",
            Some(json!({"target_url": "https://coolify.example.test", "target_token": "1|x"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.json()["message"], guard::TRANSFER_REFUSED);
    h.finish().await;
}

#[tokio::test]
async fn no_proxy_starts_on_a_database_host() {
    let data = tempfile::tempdir().unwrap();
    let remote =
        coolify_remote::Remote::new(coolify_remote::RemoteConfig::new(data.path())).unwrap();
    let h = Harness::with_remote(remote).await;
    exec(&h, SERVERS).await;
    exec(
        &h,
        "UPDATE servers SET proxy = '{\"type\":\"TRAEFIK\"}' WHERE id = 900",
    )
    .await;
    enroll_ready(&h).await;
    let jobs = h.state.jobs.as_ref().unwrap();
    let mut srv = coolify_jobs::server_ops::Srv::load(jobs, 900)
        .await
        .unwrap();
    assert_eq!(
        coolify_jobs::server_ops::proxy::start_proxy(&mut srv, false, true, false).await,
        Err(guard::PROXY_REFUSED.to_owned())
    );
    assert_eq!(
        coolify_jobs::server_ops::proxy::restart_proxy(jobs, 900).await,
        Err(guard::PROXY_REFUSED.to_owned())
    );
    h.finish().await;
}

/// Records every script it is sent next to itself, and has no Docker, so validation would install it.
const RECORDING_SSH: &str = r#"#!/bin/sh
script=$(cat)
printf '%s\n----\n' "$script" >> "$(dirname "$0")/scripts.log"
case "$script" in
  *"ls /"*) echo bin ;;
  *"cat /etc/os-release"*) printf 'ID=ubuntu\nID_LIKE=debian\n' ;;
  *"command -v docker"*) exit 1 ;;
  *"command -v "*) echo /usr/bin/tool ;;
  *"docker version"*|*"docker compose version"*) exit 1 ;;
  *) : ;;
esac
"#;

/// A harness whose `ssh` is [`RECORDING_SSH`], with a server of team 1 that is a database host.
async fn recorded_host() -> (tempfile::TempDir, Harness, i64, String) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut cfg = coolify_remote::RemoteConfig::new(root.join("data"));
    let ssh = root.join("fake-ssh");
    std::fs::write(&ssh, RECORDING_SSH).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    cfg.ssh_binary = ssh;
    let h = Harness::with_remote(coolify_remote::Remote::new(cfg).unwrap()).await;
    let pem = coolify_compat::sshkey::generate(coolify_compat::sshkey::KeyKind::Ed25519).unwrap();
    let r = h
        .call(
            "POST",
            "/api/v1/security/keys",
            Some("acme_owner_write"),
            Some(json!({"name": "key", "private_key": pem})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let key = r.json()["uuid"].as_str().unwrap().to_owned();
    let r = h
        .call(
            "POST",
            "/api/v1/servers",
            Some("acme_owner_write"),
            Some(json!({"name": "db-01", "ip": "203.0.113.30", "private_key_uuid": key, "user": "root"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let uuid = r.json()["uuid"].as_str().unwrap().to_owned();
    let (id, team): (i64, i64) = sqlx::query_as("SELECT id, team_id FROM servers WHERE uuid = $1")
        .bind(&uuid)
        .fetch_one(h.tdb.db.pool())
        .await
        .unwrap();
    coolify_dbhost_control::schema::migrate(&h.tdb.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO coolify_rs_dbhosts.hosts (uuid, server_id, team_id, state) VALUES ('host-r', $1, $2, 'ready')",
    )
    .bind(id)
    .bind(team)
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
    (dir, h, id, uuid)
}

fn scripts(dir: &tempfile::TempDir) -> String {
    std::fs::read_to_string(dir.path().canonicalize().unwrap().join("scripts.log"))
        .unwrap_or_default()
}

#[tokio::test]
async fn validation_does_not_install_docker_on_a_database_host() {
    let (dir, h, id, uuid) = recorded_host().await;
    let r = h
        .call(
            "POST",
            &format!("/api/v1/servers/{uuid}/validate"),
            Some("acme_owner_root"),
            Some(json!({"install": true})),
        )
        .await;
    assert!(r.status.is_success(), "{} {}", r.status, r.body);
    let mut logs: Option<String> = None;
    for _ in 0..300 {
        logs = sqlx::query_scalar("SELECT validation_logs FROM servers WHERE id = $1")
            .bind(id)
            .fetch_one(h.tdb.db.pool())
            .await
            .unwrap();
        if logs.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(logs.as_deref(), Some(guard::DOCKER_INSTALL_REFUSED));
    let sent = scripts(&dir);
    assert!(
        sent.contains("command -v docker"),
        "validation reached the Docker check"
    );
    assert!(
        !sent.contains("get.docker.com") && !sent.contains("daemon.json"),
        "{sent}"
    );
    h.finish().await;
}

#[tokio::test]
async fn docker_cleanup_keeps_volumes_and_networks_of_a_database_host() {
    let (dir, h, id, _) = recorded_host().await;
    let jobs = h.state.jobs.as_ref().unwrap();
    let srv = coolify_jobs::server_ops::Srv::load(jobs, id).await.unwrap();
    let log = coolify_jobs::server_ops::cleanup::cleanup_docker(&srv, true, true, true)
        .await
        .unwrap();
    assert!(
        log.iter().any(|e| e["output"] == guard::PRUNE_KEPT),
        "{log:?}"
    );
    let sent = scripts(&dir);
    assert!(
        sent.contains("docker image prune -f"),
        "the rest of the cleanup ran"
    );
    assert!(
        !sent.contains("volume prune") && !sent.contains("network prune"),
        "{sent}"
    );
    // Only dangling images go: the images the agent pulled carry no Coolify label.
    assert!(!sent.contains("docker images --digests"), "{sent}");
    h.finish().await;
}
