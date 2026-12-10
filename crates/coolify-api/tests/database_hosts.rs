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
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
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
        (
            "POST",
            "/ui/database-hosts/check",
            Some(json!({"server": "ready"})),
        ),
        (
            "POST",
            "/ui/database-hosts",
            Some(json!({"server": "ready"})),
        ),
        ("GET", "/ui/database-hosts/ready/overview", None),
        ("GET", "/ui/database-hosts/ready/capacity", None),
        ("GET", "/ui/database-hosts/ready/settings", None),
        (
            "PATCH",
            "/ui/database-hosts/ready/settings",
            Some(json!({})),
        ),
        (
            "POST",
            "/ui/database-hosts/ready/settings/check",
            Some(json!({})),
        ),
        ("POST", "/ui/database-hosts/ready/modules/harden", None),
        ("GET", "/ui/database-hosts/ready/watchdog", None),
        ("POST", "/ui/database-hosts/ready/alerts/test", None),
        ("GET", "/ui/database-hosts/ready/firewall", None),
        ("GET", "/ui/database-hosts/ready/firewall/servers", None),
        (
            "POST",
            "/ui/database-hosts/ready/firewall/rules",
            Some(json!({"port": 26379})),
        ),
        (
            "DELETE",
            "/ui/database-hosts/ready/firewall/rules",
            Some(json!({"port": 26379})),
        ),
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
async fn a_log_download_is_read_a_page_at_a_time_and_bounded() {
    const CUT: &str = "[the log is cut here: it is longer than a download holds]\n";
    const MAX: usize = 32 * 1024 * 1024;
    let h = Harness::with_database_hosts(SERVERS, Err("no builds".into())).await;
    let bob = Ui::login(&h, "bob@example.test").await;
    // A log larger than a download holds, as one stored before coolify-rs limited what it keeps of a task.
    let id = "11111111-1111-4111-8111-111111111111";
    exec(
        &h,
        &format!(
            "INSERT INTO coolify_rs_dbhosts.jobs (id, server_id, team_id, action, state) VALUES ('{id}', 900, 1, 'restore', 'succeeded');
             INSERT INTO coolify_rs_dbhosts.job_lines (job_id, seq, ts, level, component, msg)
               SELECT '{id}', g, '2026-12-04T02:00:00Z', 'info', 'restore', 'line ' || g || ' ' || repeat('x', 4000)
               FROM generate_series(1, 9000) g;"
        ),
    )
    .await;
    let r = bob
        .send(
            "GET",
            &format!("/ui/database-hosts/ready/jobs/{id}/log"),
            None,
        )
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.ctype, "text/plain; charset=utf-8");
    assert!(r.body.ends_with(CUT), "{}", &r.body[r.body.len() - 200..]);
    let kept = r.body.len() - CUT.len();
    assert!((MAX..MAX + 4200).contains(&kept), "{kept}");
    // The pages follow each other in order, with no line lost or repeated between them.
    let lines: Vec<&str> = r.body.lines().collect();
    let shown = lines.len() - 1;
    assert!(shown > 2000 && shown < 9000, "{shown}");
    for (i, l) in lines[..shown].iter().enumerate() {
        assert!(
            l.starts_with(&format!(
                "2026-12-04T02:00:00Z  info   restore  line {} x",
                i + 1
            )),
            "{}",
            &l[..60]
        );
    }

    // A log within the bound is whole.
    let short = "22222222-2222-4222-8222-222222222222";
    exec(
        &h,
        &format!(
            "INSERT INTO coolify_rs_dbhosts.jobs (id, server_id, team_id, action, state) VALUES ('{short}', 900, 1, 'restore', 'succeeded');
             INSERT INTO coolify_rs_dbhosts.job_lines (job_id, seq, ts, level, component, msg)
               SELECT '{short}', g, '2026-12-04T02:00:00Z', 'warn', 'restore', 'step ' || g FROM generate_series(1, 4500) g;"
        ),
    )
    .await;
    let r = bob
        .send(
            "GET",
            &format!("/ui/database-hosts/ready/jobs/{short}/log"),
            None,
        )
        .await;
    assert_eq!(r.status, 200);
    let lines: Vec<&str> = r.body.lines().collect();
    assert_eq!(lines.len(), 4500);
    assert_eq!(
        lines[4499],
        "2026-12-04T02:00:00Z  warn   restore  step 4500"
    );
    assert!(!r.body.contains(CUT.trim_end()));
    h.finish().await;
}

#[tokio::test]
async fn eligibility_names_what_keeps_a_server_from_becoming_a_host() {
    let h = Harness::with_database_hosts(SERVERS, Err("no builds".into())).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;

    let nav = alice.send("GET", "/ui/database-hosts/nav", None).await;
    assert_eq!(
        nav.json(),
        json!({"enabled": true, "admin": true, "servers": []})
    );
    assert_eq!(
        bob.send("GET", "/ui/database-hosts/nav", None).await.json(),
        json!({"enabled": true, "admin": false, "servers": []})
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

    // A host whose setup failed can be set up again; a host that is set up cannot.
    coolify_dbhost_control::schema::migrate(&h.tdb.db)
        .await
        .unwrap();
    exec(
        &h,
        "INSERT INTO coolify_rs_dbhosts.hosts (uuid, server_id, team_id, state) \
         VALUES ('host-1', 900, 1, 'error')",
    )
    .await;
    let ready = first_candidate(&alice).await;
    assert_eq!(
        (ready["uuid"].as_str(), ready["eligible"].as_bool()),
        (Some("ready"), Some(true))
    );
    assert_eq!(
        alice
            .send("GET", "/ui/database-hosts/nav", None)
            .await
            .json()["servers"],
        json!(["ready"])
    );
    exec(&h, "UPDATE coolify_rs_dbhosts.hosts SET state = 'ready'").await;
    let ready = first_candidate(&alice).await;
    assert_eq!(ready["eligible"], false);
    assert_eq!(ready["reasons"][0]["code"], "enrolled");
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "ready"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    h.finish().await;
}

async fn first_candidate(ui: &Ui<'_>) -> Value {
    ui.send("GET", "/ui/database-hosts/eligible-servers", None)
        .await
        .json()["servers"][0]
        .clone()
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

/// ADR 0021: the server coolify-rs runs on keeps its proxy as a shared host; any other host still has none.
#[tokio::test]
async fn the_coolify_rs_server_keeps_its_proxy_as_a_shared_host() {
    let (dir, h, id, _) = recorded_host().await;
    exec(
        &h,
        &format!("UPDATE servers SET proxy = '{{\"type\":\"TRAEFIK\"}}' WHERE id = {id}"),
    )
    .await;
    let jobs = h.state.jobs.as_ref().unwrap();
    let mut srv = coolify_jobs::server_ops::Srv::load(jobs, id).await.unwrap();
    assert_eq!(
        coolify_jobs::server_ops::proxy::start_proxy(&mut srv, false, true, false).await,
        Err(guard::PROXY_REFUSED.to_owned())
    );
    assert!(!scripts(&dir).contains("docker"));
    exec(
        &h,
        &format!("UPDATE servers SET ip = 'host.docker.internal' WHERE id = {id}"),
    )
    .await;
    let mut srv = coolify_jobs::server_ops::Srv::load(jobs, id).await.unwrap();
    assert!(srv.is_localhost());
    assert_ne!(
        coolify_jobs::server_ops::proxy::start_proxy(&mut srv, false, true, false).await,
        Err(guard::PROXY_REFUSED.to_owned())
    );
    assert!(scripts(&dir).contains("docker"), "{}", scripts(&dir));
    h.finish().await;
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

/// ADR 0021: on the coolify-rs server, Coolify's image cleanup keeps running for the applications, without the agent's
/// images; volumes and networks stay.
#[tokio::test]
async fn docker_cleanup_on_a_shared_host_keeps_the_agents_images() {
    let (dir, h, id, _) = recorded_host().await;
    exec(
        &h,
        &format!("UPDATE servers SET ip = 'host.docker.internal' WHERE id = {id}"),
    )
    .await;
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
    assert!(sent.contains("docker images --digests"), "{sent}");
    assert!(
        sent.contains(&format!("grep -v -E '{}'", guard::AGENT_IMAGES)),
        "{sent}"
    );
    assert!(
        !sent.contains("volume prune") && !sent.contains("network prune"),
        "{sent}"
    );
    h.finish().await;
}

/// Waits until the task on `server` ends and answers it with its lines.
async fn finished(ui: &Ui<'_>, server: &str, id: &str) -> Value {
    let path = format!("/ui/database-hosts/{server}/jobs/{id}");
    for _ in 0..500 {
        let task = ui.send("GET", &path, None).await.json();
        if matches!(task["job"]["state"].as_str(), Some("succeeded" | "failed")) {
            return task;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("task {id} did not end")
}

/// Waits until the server's host has `state`.
async fn host_becomes(ui: &Ui<'_>, server: &str, state: &str) -> Value {
    let mut status = Value::Null;
    for _ in 0..200 {
        status = ui
            .send("GET", &format!("/ui/database-hosts/{server}/status"), None)
            .await
            .json();
        if status["host"]["state"] == state {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the host is {}, not {state}", status["host"]["state"])
}

fn values() -> Value {
    json!({
        "PUBLIC_HOST": "db.example.com",
        "MANAGED_MYSQL_ENABLED": "false",
        "MANAGED_POSTGRES_ENABLED": "false",
    })
}

/// The server coolify-rs runs on (`host.docker.internal`), with its proxy and an application.
const COOLIFY_SERVER: &str = r#"
INSERT INTO servers (id, uuid, name, ip, "user", team_id, private_key_id, proxy) VALUES
  (902, 'local', 'localhost', 'host.docker.internal', 'root', 1, 900, '{"type":"TRAEFIK"}');
INSERT INTO server_settings (server_id, is_reachable, is_usable, ssh_host_key) VALUES
  (902, true, true, 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl');
INSERT INTO standalone_dockers (id, name, uuid, network, server_id) VALUES (912, 'coolify', 'dest-local', 'coolify', 902);
INSERT INTO applications (id, uuid, name, environment_id, build_pack, git_branch, git_repository, destination_type, destination_id)
  VALUES (920, 'app-local', 'shop', 810, 'dockerfile', 'main', 'r', 'App\Models\StandaloneDocker', 912);
"#;

/// ADR 0021: the server coolify-rs runs on becomes a shared host, beside its proxy and its applications. coolify-rs
/// names the placement; the form offers only what a shared host configures.
#[tokio::test]
async fn the_coolify_rs_server_becomes_a_shared_host() {
    let lab = tempfile::tempdir().unwrap();
    let (h, server) =
        Harness::with_database_host_lab(&format!("{SERVERS}\n{COOLIFY_SERVER}"), lab.path()).await;
    server
        .host
        .answer("docker ps --all --filter name=^coolify$", 0, "coolify\n");
    let alice = Ui::login(&h, "alice@example.test").await;

    let servers = alice
        .send("GET", "/ui/database-hosts/eligible-servers", None)
        .await
        .json()["servers"]
        .clone();
    let local = servers
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["uuid"] == "local")
        .unwrap();
    assert_eq!(local["placement"], "shared");
    assert_eq!(local["eligible"], true, "{local}");
    assert_eq!(servers[0]["placement"], "dedicated");

    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "local"})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        finished(&alice, "local", &id).await["job"]["state"],
        "succeeded"
    );

    // The form and the starting values are a shared host's.
    let keys = |form: &Value| -> Vec<String> {
        form["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["key"].as_str().unwrap().to_owned())
            .collect()
    };
    let shared = alice
        .send("GET", "/ui/database-hosts/form?server=local", None)
        .await
        .json();
    assert_eq!(shared["placement"], "shared");
    assert!(keys(&shared).contains(&"SHARED_MEMORY_PERCENT".to_owned()));
    assert!(!keys(&shared).contains(&"SSH_ALLOWED_CIDRS".to_owned()));
    let dedicated = alice
        .send("GET", "/ui/database-hosts/form", None)
        .await
        .json();
    assert_eq!(dedicated["placement"], "dedicated");
    assert!(!keys(&dedicated).contains(&"SHARED_MEMORY_PERCENT".to_owned()));
    assert!(keys(&dedicated).contains(&"SSH_ALLOWED_CIDRS".to_owned()));
    let setup = alice
        .send("GET", "/ui/database-hosts/setup?server=local", None)
        .await
        .json();
    assert_eq!(setup["placement"], "shared");
    assert_eq!(setup["values"]["SERVER_TIMEZONE"], Value::Null);
    assert_eq!(setup["values"]["MANAGED_MYSQL_ENABLED"], "true");

    // The server's own settings are refused; the share sizes the plan. The form cannot choose the placement.
    let mut swap = values();
    swap["SWAP_SIZE_MB"] = json!("2048");
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/check",
            Some(json!({"server": "local", "values": swap})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.json()["errors"]["SWAP_SIZE_MB"].is_array(), "{}", r.body);
    let mut chosen = values();
    chosen["HOST_PLACEMENT"] = json!("dedicated");
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/check",
            Some(json!({"server": "local", "values": chosen})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["resolved"]["HOST_PLACEMENT"], "shared");
    assert_eq!(r.json()["capacity"]["plan"]["ram"], 3961);
    assert_eq!(r.json()["capacity"]["plan"]["system"], 0);
    assert_eq!(
        r.json()["capacity"]["plan"]["share"],
        json!({"server_ram": 7923, "percent": 50})
    );

    let r = alice
        .send(
            "POST",
            "/ui/database-hosts",
            Some(json!({"server": "local", "values": values(), "password": common::PASSWORD})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    let task = finished(&alice, "local", &id).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    let status = host_becomes(&alice, "local", "ready").await;
    assert_eq!(status["placement"], "shared");
    let settings = alice
        .send("GET", "/ui/database-hosts/local/settings", None)
        .await
        .json();
    assert_eq!(settings["data"]["values"]["HOST_PLACEMENT"], "shared");

    // The share changes later; the server's own settings stay out of reach.
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/local/settings/check",
            Some(json!({"values": {"SHARED_MEMORY_PERCENT": "40"}})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/local/settings/check",
            Some(json!({"values": {"SSH_HARDENING": "force"}})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    h.finish().await;
}

#[tokio::test]
async fn a_server_is_checked_enrolled_and_configured() {
    let lab = tempfile::tempdir().unwrap();
    let (h, server) = Harness::with_database_host_lab(SERVERS, lab.path()).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;

    // The check installs the agent.
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "ready"})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        finished(&alice, "ready", &id).await["job"]["state"],
        "succeeded"
    );

    // Configure starts from the server's profile, for what this agent can set up.
    let form = bob
        .send("GET", "/ui/database-hosts/form", None)
        .await
        .json();
    assert_eq!(form["groups"][0]["title"], "Access");
    assert_eq!(form["fields"][0]["key"], "PUBLIC_HOST");
    let secret = form["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "ALERT_WEBHOOK_URL")
        .unwrap();
    assert_eq!(
        (secret["control"].as_str(), secret["editable"].as_bool()),
        (Some("secret"), Some(true))
    );
    assert_eq!(
        bob.send("GET", "/ui/database-hosts/setup?server=ready", None)
            .await
            .status,
        403
    );
    let setup = alice
        .send("GET", "/ui/database-hosts/setup?server=ready", None)
        .await;
    assert_eq!(setup.status, 200, "{}", setup.body);
    let setup = setup.json();
    assert_eq!(setup["profile"]["name"], "Zenyx Cloud 8");
    assert_eq!(setup["client"], "203.0.113.5");
    assert_eq!(
        setup["available"],
        json!([
            "preflight",
            "harden",
            "mysql",
            "postgresql",
            "redis",
            "backups",
            "monitoring"
        ])
    );
    assert_eq!(setup["facts"]["ram_mb"], 7923);
    assert_eq!(setup["values"]["MANAGED_MYSQL_ENABLED"], "true");
    assert_eq!(setup["values"]["MANAGED_POSTGRES_ENABLED"], "true");
    assert_eq!(setup["values"]["SERVER_TIMEZONE"], "UTC");
    // The agent sets up backups, so the profile's recommendation for them is the starting point too.
    assert_eq!(setup["values"]["BACKUP_LOCAL_ENABLED"], "true");
    assert_eq!(setup["values"]["BACKUP_S3_ENABLED"], "true");
    assert_eq!(setup["values"]["BACKUP_ONCALENDAR"], "*-*-* 02:00:00 UTC");

    // Configure: problems by field, then the plan for this server's hardware.
    let r = bob
        .send(
            "POST",
            "/ui/database-hosts/check",
            Some(json!({"server": "ready", "values": values()})),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/check",
            Some(json!({"server": "ready", "values": {"BACKUP_S3_SECRET_ACCESS_KEY": "x", "NOPE": "1"}})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.json()["errors"]["BACKUP_S3_SECRET_ACCESS_KEY"][0],
        "BACKUP_S3_SECRET_ACCESS_KEY is a secret and is sent apart from the other settings"
    );
    assert_eq!(
        r.json()["errors"]["NOPE"][0],
        "NOPE is not a setting of coolify-dbhost"
    );
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/check",
            Some(json!({"server": "ready", "values": {}})),
        )
        .await;
    // This agent sets up MySQL and PostgreSQL, so the defaults, with both on, pass.
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.json().get("errors").is_none(), "{}", r.body);
    let mut locked_out = values();
    locked_out["SSH_ALLOWED_CIDRS"] = json!("198.51.100.0/24");
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/check",
            Some(json!({"server": "ready", "values": locked_out})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(
        r.json()["errors"]["SSH_ALLOWED_CIDRS"].is_array(),
        "{}",
        r.body
    );
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/check",
            Some(json!({"server": "ready", "values": values()})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["capacity"]["plan"]["ram"], 7923);
    assert_eq!(r.json()["resolved"]["FAIL2BAN_IGNORE_IPS"], "203.0.113.5");

    // Enroll: the password, then the task.
    let body = |password: &str| {
        json!({
            "server": "ready",
            "values": values(),
            "secrets": {"ALERT_WEBHOOK_URL": "https://hooks.example.test/very-secret", "DOCKERHUB_TOKEN": ""},
            "password": password,
        })
    };
    let r = alice
        .send("POST", "/ui/database-hosts", Some(body("wrong")))
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.json()["errors"]["password"][0],
        "The provided password is incorrect."
    );
    let r = alice
        .send("POST", "/ui/database-hosts", Some(body(common::PASSWORD)))
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job = r.json()["job"].clone();
    assert_eq!(job["action"], "enroll");
    assert_eq!(job["summary"]["secrets"], json!(["ALERT_WEBHOOK_URL"]));
    assert!(!r.body.contains("very-secret"));
    let id = job["id"].as_str().unwrap().to_owned();
    let task = finished(&bob, "ready", &id).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    assert!(!task.to_string().contains("very-secret"));
    host_becomes(&bob, "ready", "ready").await;
    let r = alice
        .send("POST", "/ui/database-hosts", Some(body(common::PASSWORD)))
        .await;
    assert_eq!(r.status, 409, "{}", r.body);

    // Read: members see settings with secrets as set or not, the plan, the firewall and the overview.
    let r = bob
        .send("GET", "/ui/database-hosts/ready/settings", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let settings = r.json();
    assert_eq!(settings["live"], true);
    assert_eq!(settings["host"]["state"], "ready");
    assert_eq!(settings["data"]["values"]["PUBLIC_HOST"], "db.example.com");
    assert_eq!(
        settings["data"]["values"]["ALERT_WEBHOOK_URL"],
        json!({"set": true})
    );
    assert_eq!(
        settings["data"]["values"]["DOCKERHUB_TOKEN"],
        json!({"set": false})
    );
    assert!(!r.body.contains("very-secret"));
    for kind in ["capacity", "firewall", "overview"] {
        let r = bob
            .send("GET", &format!("/ui/database-hosts/ready/{kind}"), None)
            .await;
        assert_eq!(r.status, 200, "{kind}: {}", r.body);
    }
    assert_eq!(
        bob.send("GET", "/ui/database-hosts/ready/capacity", None)
            .await
            .json()["data"]["plan"]["disk"],
        150
    );
    // Another team's member finds nothing; a server that is not a host has no settings.
    let carol = Ui::login(&h, "carol@example.test").await;
    assert_eq!(
        carol
            .send("GET", "/ui/database-hosts/ready/settings", None)
            .await
            .status,
        404
    );
    let r = alice
        .send("GET", "/ui/database-hosts/busy/settings", None)
        .await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.json()["message"], "This server is not a database host.");

    // Settings: only the allowlist, checked, then saved as a task.
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/settings/check",
            Some(json!({"values": {"SWAP_SIZE_MB": "2048", "MYSQL_TRUSTED_SOURCES": "203.0.113.0/24"}})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.json()["errors"]["SWAP_SIZE_MB"].is_array(), "{}", r.body);
    let change = json!({"values": {"MYSQL_TRUSTED_SOURCES": "203.0.113.0/24"}, "remove": ["ALERT_WEBHOOK_URL"]});
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/settings/check",
            Some(change.clone()),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.json()["changed"],
        json!(["MYSQL_TRUSTED_SOURCES", "ALERT_WEBHOOK_URL"])
    );
    assert_eq!(
        bob.send(
            "PATCH",
            "/ui/database-hosts/ready/settings",
            Some(change.clone())
        )
        .await
        .status,
        403
    );
    let r = alice
        .send("PATCH", "/ui/database-hosts/ready/settings", Some(change))
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        finished(&alice, "ready", &id).await["job"]["state"],
        "succeeded"
    );
    let env = server
        .host
        .content(coolify_dbhost::paths::HOST_ENV)
        .unwrap();
    assert!(
        env.contains("MYSQL_TRUSTED_SOURCES=203.0.113.0/24\n"),
        "{env}"
    );
    assert!(!env.contains("ALERT_WEBHOOK_URL"), "{env}");

    // Firewall: rules checked here, then applied by a task.
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/firewall/rules",
            Some(json!({"port": 26379, "sources": ["0.0.0.0/0"]})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.json()["errors"]["sources"].is_array(), "{}", r.body);
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/firewall/rules",
            Some(json!({"port": "99999", "sources": ["192.0.2.5"]})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.json()["errors"]["port"].is_array(), "{}", r.body);
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/firewall/rules",
            Some(json!({"port": 26379, "sources": ["192.0.2.5"]})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        finished(&alice, "ready", &id).await["job"]["state"],
        "succeeded"
    );
    let rules = bob
        .send("GET", "/ui/database-hosts/ready/firewall", None)
        .await
        .json();
    assert_eq!(rules["data"]["rules"][0]["port"], 26379, "{rules:#}");
    let r = alice
        .send(
            "DELETE",
            "/ui/database-hosts/ready/firewall/rules",
            Some(json!({"port": "26379"})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        finished(&alice, "ready", &id).await["job"]["state"],
        "succeeded"
    );
    let servers = alice
        .send("GET", "/ui/database-hosts/ready/firewall/servers", None)
        .await
        .json();
    assert_eq!(
        servers["servers"],
        json!([{"uuid": "busy", "name": "web-01", "ip": "192.0.2.11"}])
    );

    // Components run again on request; the agent refuses one it does not carry.
    let r = alice
        .send("POST", "/ui/database-hosts/ready/modules/nope", None)
        .await;
    assert_eq!(r.status, 404, "{}", r.body);
    let r = alice
        .send("POST", "/ui/database-hosts/ready/modules/harden", None)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        finished(&alice, "ready", &id).await["job"]["state"],
        "succeeded"
    );
    // MySQL is off in these settings, so its component changes nothing and succeeds.
    let r = alice
        .send("POST", "/ui/database-hosts/ready/modules/mysql", None)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    let task = finished(&alice, "ready", &id).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    // So is PostgreSQL's.
    let r = alice
        .send("POST", "/ui/database-hosts/ready/modules/postgresql", None)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    let task = finished(&alice, "ready", &id).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    // Backups are off in these settings too: the component stops the timers and succeeds.
    let r = alice
        .send("POST", "/ui/database-hosts/ready/modules/backups", None)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    let task = finished(&alice, "ready", &id).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    // Monitoring: the health checks, the window and the alerts. Apply Now is recorded with the task.
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/modules/monitoring",
            Some(json!({"apply_now": true})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(
        r.json()["job"]["summary"],
        json!({"module": "monitoring", "apply_now": true})
    );
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    let task = finished(&alice, "ready", &id).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    assert!(!task.to_string().contains("very-secret"));
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/modules/monitoring",
            Some(json!({"apply_now": "yes"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);

    // Health checks: members read them; owners and admins send a test alert.
    let r = bob
        .send("GET", "/ui/database-hosts/ready/watchdog", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.json()["data"]["open"].is_array(), "{}", r.body);
    let r = bob
        .send("POST", "/ui/database-hosts/ready/alerts/test", None)
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = alice
        .send("POST", "/ui/database-hosts/ready/alerts/test", None)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    // These settings have no webhook any more: the agent refuses, and says what is missing.
    let task = finished(&alice, "ready", &id).await;
    assert_eq!(task["job"]["action"], "alert_test");
    assert_eq!(task["job"]["state"], "failed", "{task:#}");
    assert_eq!(
        task["lines"].as_array().unwrap().last().unwrap()["msg"],
        "Set ALERT_WEBHOOK_URL first: without it, alerts are only written to the journal."
    );
    let overview = bob
        .send("GET", "/ui/database-hosts/ready/overview", None)
        .await
        .json();
    assert_eq!(
        overview["data"]["monitoring"]["alerts"], false,
        "{overview:#}"
    );
    assert_eq!(
        overview["data"]["monitoring"]["installed"], true,
        "{overview:#}"
    );
    assert_eq!(overview["data"]["restarts"], json!([]));

    // An unreachable host answers with the last read and its age.
    server.down.store(true, std::sync::atomic::Ordering::SeqCst);
    let r = bob
        .send("GET", "/ui/database-hosts/ready/settings", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["live"], false);
    assert_eq!(r.json()["host"]["state"], "degraded");
    assert_eq!(r.json()["data"]["values"]["PUBLIC_HOST"], "db.example.com");
    h.finish().await;
}

/// Checks and enrolls the lab server with `values()`, until its host is ready.
async fn lab_ready(alice: &Ui<'_>) {
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "ready"})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        finished(alice, "ready", &id).await["job"]["state"],
        "succeeded"
    );
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts",
            Some(json!({"server": "ready", "values": values(), "password": common::PASSWORD})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    let task = finished(alice, "ready", &id).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    host_becomes(alice, "ready", "ready").await;
}

#[tokio::test]
async fn projects_are_listed_checked_shown_and_changed_by_admins() {
    const PASSWORD: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";
    let lab = tempfile::tempdir().unwrap();
    let (h, server) = Harness::with_database_host_lab(SERVERS, lab.path()).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;
    lab_ready(&alice).await;

    // MySQL on, healthy, with the project `shop`.
    let env = server
        .host
        .content(coolify_dbhost::paths::HOST_ENV)
        .unwrap()
        .replace("MANAGED_MYSQL_ENABLED=false", "MANAGED_MYSQL_ENABLED=true");
    let dir = "/data/managed-mysql/projects/shop";
    server
        .host
        .file(coolify_dbhost::paths::HOST_ENV, &env)
        .file(
            &format!("{dir}/project.conf"),
            "TYPE=single\nDATABASE=shop\nUSERNAME=shop\nPREFIX=\n",
        )
        .file(&format!("{dir}/password"), PASSWORD)
        .file(
            &format!("{dir}/connection.env"),
            &format!("DB_HOST=managed-mysql\nDB_DATABASE=shop\nDB_USERNAME=shop\nDB_PASSWORD={PASSWORD}\n"),
        )
        .answer("docker container inspect -f", 0, "healthy\n")
        .answer("find /data/managed-mysql/projects", 0, &format!("{dir}\n"));

    // Members see the projects; the connection details are for owners and admins only.
    let r = bob
        .send("GET", "/ui/database-hosts/ready/databases", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let list = r.json();
    assert_eq!(list["live"], true);
    assert_eq!(list["admin"], false);
    assert_eq!(list["data"]["rows"][0]["project"], "shop");
    assert_eq!(list["data"]["rows"][0]["engine"], "mysql");
    assert_eq!(list["data"]["rows"][0]["state"], "healthy");
    // Each Redis is a container of its own, so it needs no server to be on.
    assert_eq!(list["data"]["available"], json!(["mysql", "redis"]));
    assert!(list["data"].get("all").is_none());
    assert!(!r.body.contains(PASSWORD));
    let all = bob
        .send("GET", "/ui/database-hosts/ready/databases?all=1", None)
        .await
        .json();
    assert!(all["data"]["all"].is_array(), "{all}");

    let show = "/ui/database-hosts/ready/databases/shop/mysql";
    assert_eq!(bob.send("GET", show, None).await.status, 403);
    let r = alice.send("GET", show, None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.cache_control.as_deref(), Some("no-store"));
    assert_eq!(r.json()["database"], "shop");
    assert!(r.body.contains(PASSWORD));
    for path in [
        "/ui/database-hosts/ready/databases/blog/mysql",
        "/ui/database-hosts/ready/databases/shop/oracle",
        "/ui/database-hosts/ready/databases/Shop/mysql",
    ] {
        assert_eq!(alice.send("GET", path, None).await.status, 404, "{path}");
    }
    let audited: Vec<(String, String)> = sqlx::query_as(
        "SELECT target, outcome FROM coolify_rs_dbhosts.audit WHERE action = 'database_show' \
         AND server_id = 900 AND user_id = 1 ORDER BY id",
    )
    .fetch_all(h.tdb.db.pool())
    .await
    .unwrap();
    assert_eq!(
        audited,
        vec![
            ("shop/mysql".to_owned(), "ok".to_owned()),
            ("blog/mysql".to_owned(), "failed".to_owned()),
        ]
    );
    // Nothing keeps the details: no observation holds the password.
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM coolify_rs_dbhosts.observations WHERE payload::text LIKE '%' || $1 || '%'",
    )
    .bind(PASSWORD)
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    assert_eq!(kept, 0);

    // A new project is checked as it is typed.
    let check = |body: Value| {
        alice.send(
            "POST",
            "/ui/database-hosts/ready/projects/check",
            Some(body),
        )
    };
    let r = check(json!({"name": "blog", "engines": ["mysql"], "prefix": "blog_t_"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["mysql"]["database"], "blog");
    assert_eq!(r.json()["mysql"]["prefix"], "blog_t_");
    let r = check(json!({"name": "Blog", "engines": ["mysql"]})).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.json()["errors"]["name"].is_array());
    let r = check(json!({"name": "blog", "engines": ["postgresql"]})).await;
    assert_eq!(
        r.json()["errors"]["engines"][0],
        "PostgreSQL is not set up on this server."
    );
    let r = check(json!({"name": "shop", "engines": ["mysql"]})).await;
    assert_eq!(
        r.json()["errors"]["name"][0],
        "shop already has a MySQL database."
    );
    let r = bob
        .send(
            "POST",
            "/ui/database-hosts/ready/projects",
            Some(json!({"name": "blog", "engines": ["mysql"]})),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/projects",
            Some(json!({"name": "blog", "engines": ["mysql"], "prefix": "blog_t_"})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job = r.json()["job"].clone();
    assert_eq!(job["action"], "database_create");
    assert_eq!(
        job["summary"],
        json!({"name": "blog", "engines": ["mysql"], "prefix": "blog_t_"})
    );
    finished(&alice, "ready", job["id"].as_str().unwrap()).await;

    // A new password needs the project's name typed, here and again on the server.
    let password = "/ui/database-hosts/ready/databases/shop/mysql/password";
    let r = bob
        .send("POST", password, Some(json!({"confirm": "shop"})))
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = alice
        .send("POST", password, Some(json!({"confirm": "shop2"})))
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.json()["errors"]["confirm"][0],
        "Type the project name to confirm."
    );
    let r = alice
        .send("POST", password, Some(json!({"confirm": "shop"})))
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job = r.json()["job"].clone();
    assert_eq!(job["action"], "database_rotate");
    assert_eq!(
        job["summary"],
        json!({"project": "shop", "engine": "mysql"})
    );
    let task = finished(&alice, "ready", job["id"].as_str().unwrap()).await;
    assert!(
        !task.to_string().contains("Type the project name"),
        "the agent saw the confirmation: {task:#}"
    );

    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/databases/shop/mysql/test",
            None,
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(r.json()["job"]["action"], "database_test");
    let task = finished(&alice, "ready", r.json()["job"]["id"].as_str().unwrap()).await;
    assert!(!task.to_string().contains(PASSWORD), "{task:#}");
    h.finish().await;
}

#[tokio::test]
async fn a_redis_opens_closes_and_changes_its_limit_through_tasks() {
    const APP: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";
    const ADMIN: &str = "fedcba9876543210fedcba9876543210fedcba9876543210";
    let lab = tempfile::tempdir().unwrap();
    let (h, server) = Harness::with_database_host_lab(SERVERS, lab.path()).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;
    lab_ready(&alice).await;

    // The project `shop` with a durable Redis of 192 MB that holds 42 MB.
    let dir = "/data/redis/shop";
    let conf = format!("{dir}/project.conf");
    server
        .host
        .file(&conf, "MEMORY_MB=192\nCACHE=false\nPORT=\nSOURCES=\n")
        .file(&format!("{dir}/password"), APP)
        .file(&format!("{dir}/admin_password"), ADMIN)
        .file(
            &format!("{dir}/connection.env"),
            &format!("REDIS_URL=rediss://default:{APP}@redis-shop:6380/0\n"),
        )
        .answer("docker container inspect -f", 0, "healthy\n")
        .answer("mktemp -d", 0, "/tmp/tls.1\n")
        .answer("find /data/redis", 0, &format!("{dir}\n"))
        .answer(
            "docker exec -i redis-shop redis-cli",
            0,
            "OK\n# Memory\r\nused_memory:42991616\r\n",
        );
    let list = bob
        .send("GET", "/ui/database-hosts/ready/databases", None)
        .await
        .json();
    let row = &list["data"]["rows"][0];
    assert_eq!(
        (&row["project"], &row["engine"], &row["name"]),
        (&json!("shop"), &json!("redis"), &json!("redis-shop"))
    );
    assert_eq!(row["memory_mb"], 192);
    assert_eq!(row["bytes"], 42_991_616);
    assert_eq!(list["data"]["public_host"], "db.example.com");

    // The engine routes still answer for a Redis beside the routes of its own.
    let r = alice
        .send("GET", "/ui/database-hosts/ready/databases/shop/redis", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["memory_mb"], 192);
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/databases/shop/redis/test",
            None,
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(r.json()["job"]["action"], "database_test");
    finished(&alice, "ready", r.json()["job"]["id"].as_str().unwrap()).await;

    let allow = "/ui/database-hosts/ready/databases/shop/redis/allow";
    let r = bob
        .send("POST", allow, Some(json!({"sources": ["198.51.100.0/24"]})))
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = alice
        .send("POST", allow, Some(json!({"sources": ["not an address"]})))
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.json()["errors"]["sources"].is_array(), "{}", r.body);
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/databases/blog/redis/allow",
            Some(json!({"sources": ["198.51.100.0/24"]})),
        )
        .await;
    assert_eq!(r.status, 404, "{}", r.body);
    let r = alice
        .send("POST", allow, Some(json!({"sources": ["198.51.100.0/24"]})))
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job = r.json()["job"].clone();
    assert_eq!(job["action"], "database_allow");
    assert_eq!(
        job["summary"],
        json!({"project": "shop", "engine": "redis", "port": null, "sources": ["198.51.100.0/24"]})
    );
    let task = finished(&alice, "ready", job["id"].as_str().unwrap()).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    assert_eq!(
        server.host.content(&conf).unwrap(),
        "MEMORY_MB=192\nCACHE=false\nPORT=26379\nSOURCES=198.51.100.0/24\n"
    );
    assert!(!task.to_string().contains(APP) && !task.to_string().contains(ADMIN));

    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/databases/shop/redis/deny",
            None,
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(r.json()["job"]["action"], "database_deny");
    let task = finished(&alice, "ready", r.json()["job"]["id"].as_str().unwrap()).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    assert_eq!(
        server.host.content(&conf).unwrap(),
        "MEMORY_MB=192\nCACHE=false\nPORT=\nSOURCES=\n"
    );

    // 42 MB of data need a limit of at least 71 MB; the check refuses less before a task starts.
    let memory = "/ui/database-hosts/ready/databases/shop/redis/memory";
    let r = alice
        .send("PATCH", memory, Some(json!({"memory_mb": 48})))
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.json()["errors"]["memory_mb"][0],
        "The Redis holds 42 MB and needs a limit of at least 71 MB; nothing was changed."
    );
    let r = alice
        .send("PATCH", memory, Some(json!({"memory_mb": 128})))
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job = r.json()["job"].clone();
    assert_eq!(job["action"], "database_resize");
    assert_eq!(
        job["summary"],
        json!({"project": "shop", "engine": "redis", "memory_mb": 128, "from": 192})
    );
    let task = finished(&alice, "ready", job["id"].as_str().unwrap()).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    assert!(
        server
            .host
            .content(&conf)
            .unwrap()
            .starts_with("MEMORY_MB=128\n")
    );
    h.finish().await;
}

#[tokio::test]
async fn backups_are_read_and_started_and_a_project_is_deleted_with_the_password() {
    let lab = tempfile::tempdir().unwrap();
    let (h, server) = Harness::with_database_host_lab(SERVERS, lab.path()).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;
    lab_ready(&alice).await;

    // Backups on this server, MySQL with the project `shop`, and one backup in the repository.
    let env = server
        .host
        .content(coolify_dbhost::paths::HOST_ENV)
        .unwrap()
        .replace("MANAGED_MYSQL_ENABLED=false", "MANAGED_MYSQL_ENABLED=true")
        + "BACKUP_LOCAL_ENABLED=true\n";
    let list = r#"[{"id":"m1","time":"2026-12-01T02:00:00Z","paths":["/manifest.json"],"tags":["run:20261201T020000Z","server:abc","manifest","complete"]}]"#;
    let manifest = r#"{"format":3,"run":"20261201T020000Z","status":"complete","host":"db-01","completed":1764554400,"items":[{"item":"files","kind":"files","size":2048,"added":1024,"snapshot":"s1"}],"errors":[]}"#;
    server
        .host
        .file(coolify_dbhost::paths::HOST_ENV, &env)
        .file(coolify_dbhost::backup::BACKUP_KEY, &"ab".repeat(32))
        .file(coolify_dbhost::backup::SERVER_ID_FILE, "abc\n")
        .file("/var/backups/coolify-dbhost/restic/config", "x")
        .file(
            "/data/managed-mysql/projects/shop/project.conf",
            "TYPE=single\nDATABASE=shop\nUSERNAME=shop\nPREFIX=\n",
        )
        .file(
            "/data/managed-mysql/projects/shop/password",
            &"c".repeat(48),
        )
        .answer("docker container inspect -f", 0, "healthy\n")
        .answer_inner(" snapshots --json", 0, list)
        .answer_inner(" dump --quiet m1 /manifest.json", 0, manifest);

    // Members see the backups and their parts; the key itself never travels.
    let r = bob
        .send("GET", "/ui/database-hosts/ready/backups", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let b = r.json();
    assert_eq!(b["live"], true);
    let repo = &b["data"]["repositories"][0];
    assert_eq!(repo["repository"], "server");
    assert_eq!(repo["state"], "ready");
    assert_eq!(
        repo["runs"],
        json!([{"run": "20261201T020000Z", "status": "complete"}])
    );
    assert_eq!(b["data"]["status"]["local"], true);
    assert_eq!(b["data"]["status"]["key"], true);
    assert_eq!(b["data"]["status"]["key_saved"], false);
    assert!(!r.body.contains(&"ab".repeat(32)));
    let r = bob
        .send("GET", "/ui/database-hosts/ready/backups/latest", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["backup"]["items"][0]["item"], "files");
    assert_eq!(r.json()["backup"]["repository"], "server");
    for path in [
        "/ui/database-hosts/ready/backups/..%2Fx",
        "/ui/database-hosts/ready/backups/2026",
    ] {
        assert_eq!(bob.send("GET", path, None).await.status, 404, "{path}");
    }
    let r = bob
        .send("GET", "/ui/database-hosts/ready/backups/pitr", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.json()["data"]["mysql"].is_object());

    // The actions are for owners and admins, each a task.
    for (path, action) in [
        ("run", "backup_run"),
        ("verify", "backup_verify"),
        ("free-space", "backup_free_space"),
        ("unpause", "backup_unpause"),
    ] {
        let path = format!("/ui/database-hosts/ready/backups/{path}");
        assert_eq!(bob.send("POST", &path, None).await.status, 403, "{path}");
        let r = alice.send("POST", &path, None).await;
        assert_eq!(r.status, 202, "{path}: {}", r.body);
        assert_eq!(r.json()["job"]["action"], action);
        finished(&alice, "ready", r.json()["job"]["id"].as_str().unwrap()).await;
    }
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/backups/verify",
            Some(json!({"run": "../x"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    // The agent refuses a copy to S3 without S3, and the task says why.
    let r = alice
        .send("POST", "/ui/database-hosts/ready/backups/sync", None)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let task = finished(&alice, "ready", r.json()["job"]["id"].as_str().unwrap()).await;
    assert_eq!(task["job"]["state"], "failed", "{task:#}");
    assert!(
        task.to_string()
            .contains("A copy to S3 needs backups on this server and in S3."),
        "{task:#}"
    );
    let r = alice
        .send("POST", "/ui/database-hosts/ready/backups/key-saved", None)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let task = finished(&alice, "ready", r.json()["job"]["id"].as_str().unwrap()).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    assert!(
        server
            .host
            .content(coolify_dbhost::backup::BACKUP_KEY_SAVED)
            .is_some()
    );

    // A delete needs the name and the password; MySQL keeps its databases unless asked.
    let delete = "/ui/database-hosts/ready/databases/shop/mysql";
    let r = bob
        .send(
            "DELETE",
            delete,
            Some(json!({"confirm": "shop", "password": common::PASSWORD})),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = alice
        .send(
            "DELETE",
            delete,
            Some(json!({"confirm": "sho", "password": common::PASSWORD})),
        )
        .await;
    assert_eq!(
        r.json()["errors"]["confirm"][0],
        "Type the project name to confirm."
    );
    let r = alice
        .send(
            "DELETE",
            delete,
            Some(json!({"confirm": "shop", "password": "wrong"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.json()["errors"]["password"][0],
        "The provided password is incorrect."
    );
    let r = alice
        .send(
            "DELETE",
            delete,
            Some(json!({"confirm": "shop", "password": common::PASSWORD})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job = r.json()["job"].clone();
    assert_eq!(job["action"], "database_delete");
    assert_eq!(
        job["summary"],
        json!({"project": "shop", "engine": "mysql", "drop": false})
    );
    let task = finished(&alice, "ready", job["id"].as_str().unwrap()).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    assert!(
        server
            .host
            .ran("rm -rf -- /data/managed-mysql/projects/shop")
    );
    assert!(!task.to_string().contains(common::PASSWORD));
    h.finish().await;
}

/// A restore is reviewed, then started with the typed name and the password; an export is a task whose file streams
/// back through coolify-rs; an import's dump goes to the server first and the import names it.
#[tokio::test]
async fn restores_exports_and_imports_go_through_the_admins() {
    use axum::body::Body;
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;

    let lab = tempfile::tempdir().unwrap();
    let (h, server) = Harness::with_database_host_lab(SERVERS, lab.path()).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;
    lab_ready(&alice).await;
    let env = server
        .host
        .content(coolify_dbhost::paths::HOST_ENV)
        .unwrap()
        .replace("MANAGED_MYSQL_ENABLED=false", "MANAGED_MYSQL_ENABLED=true")
        + "BACKUP_LOCAL_ENABLED=true\n";
    server
        .host
        .file(coolify_dbhost::paths::HOST_ENV, &env)
        .file(coolify_dbhost::backup::BACKUP_KEY, &"ab".repeat(32))
        .file(
            "/data/managed-mysql/projects/shop/project.conf",
            "TYPE=single\nDATABASE=shop\nUSERNAME=shop\nPREFIX=\n",
        )
        .file(
            "/data/managed-mysql/projects/shop/password",
            &"c".repeat(48),
        )
        .answer("docker container inspect -f", 0, "healthy\n")
        .answer(
            "find /data/managed-mysql/projects",
            0,
            "/data/managed-mysql/projects/shop\n",
        )
        // The database shop exists, with a megabyte of data.
        .answer(
            "docker exec -i managed-mysql mysql --defaults-extra-file=/run/mysql-clients/root.cnf",
            0,
            "shop\t1048576\n",
        );

    // One backup on this server: the full MySQL dump holds shop.
    let list = r#"[{"id":"m1","time":"2026-12-01T02:00:00Z","paths":["/manifest.json"],"tags":["run:20261201T020000Z","server:abc","manifest","complete"]}]"#;
    let manifest = r#"{"format":3,"run":"20261201T020000Z","status":"complete","host":"db-01","completed":1764554400,"items":[{"item":"files","kind":"files","size":2048,"added":1024,"snapshot":"s1"},{"item":"managed-mysql/full","kind":"managed-mysql","size":4096,"added":1024,"snapshot":"s2","databases":{"shop":"CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci"}}],"errors":[]}"#;
    server
        .host
        .file(coolify_dbhost::backup::SERVER_ID_FILE, "abc\n")
        .file("/var/backups/coolify-dbhost/restic/config", "x")
        .answer_inner(" snapshots --json", 0, list)
        .answer_inner(" dump --quiet m1 /manifest.json", 0, manifest);

    // What the backup can restore: every MySQL database, shop, and everything; never the configuration alone.
    let r = bob
        .send(
            "GET",
            "/ui/database-hosts/ready/backups/20261201T020000Z",
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.json()["restorable"],
        json!([
            {"item": "managed-mysql", "source": "managed-mysql/full", "size": 4096},
            {"item": "managed-mysql/shop", "source": "managed-mysql/full"},
            {"item": "everything", "source": "", "size": 4096},
        ])
    );

    // The review: what is replaced, the safety copy, and what to type.
    let check = "/ui/database-hosts/ready/restores/check";
    let body = json!({"item": "managed-mysql/shop", "run": "20261201T020000Z", "from": "server", "as": null});
    assert_eq!(
        bob.send("POST", check, Some(body.clone())).await.status,
        403
    );
    let r = alice.send("POST", check, Some(body)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let review = r.json();
    assert_eq!(review["confirmation"], "shop");
    assert_eq!(
        review["spec"],
        json!({"item": "managed-mysql/shop", "run": "20261201T020000Z", "from": "server"})
    );
    assert!(
        review["review"]["changes"]
            .as_str()
            .unwrap()
            .starts_with("The database shop is replaced by the backup 20261201T020000Z."),
        "{review:#}"
    );
    assert!(
        review["review"]["safety"]
            .as_str()
            .unwrap()
            .starts_with("A safety copy of the present state is stored first"),
        "{review:#}"
    );
    // A named backup that does not hold the part is refused before anything starts.
    let r = alice
        .send(
            "POST",
            check,
            Some(json!({"item": "managed-mysql/crm", "run": "20261201T020000Z", "from": "server"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.json()["errors"]["run"][0],
        "That backup holds no MySQL database crm."
    );
    // A restore from coolify-rs names a backup and where it is, or a point in time: the defaults are the server's only.
    for (body, message) in [
        (
            json!({"item": "redis/shop"}),
            ("run", "Choose a backup or a point in time."),
        ),
        (
            json!({"item": "redis/shop", "run": "20261201T020000Z"}),
            (
                "from",
                "Say where the backup is stored: on this server or in S3.",
            ),
        ),
    ] {
        let r = alice.send("POST", check, Some(body)).await;
        assert_eq!(r.status, 422, "{}", r.body);
        assert_eq!(r.json()["errors"][message.0][0], message.1, "{}", r.body);
    }
    for (body, field) in [
        (json!({"item": "managed-mysql/../x"}), "item"),
        (
            json!({"item": "redis/shop", "until": "2026-12-03 10:00:00"}),
            "until",
        ),
        (json!({"item": "managed-mysql/shop", "run": "../x"}), "run"),
    ] {
        let r = alice.send("POST", check, Some(body)).await;
        assert_eq!(r.status, 422, "{}", r.body);
        assert!(r.json()["errors"][field].is_array(), "{}", r.body);
    }

    // The start: the typed name, then the password; the task carries the spec, never the password.
    let start = "/ui/database-hosts/ready/restores";
    let r = alice
        .send(
            "POST",
            start,
            Some(json!({"item": "managed-mysql/shop", "run": "20261201T020000Z", "from": "server", "confirm": "sho", "password": common::PASSWORD})),
        )
        .await;
    assert_eq!(r.json()["errors"]["confirm"][0], "Type shop to confirm.");
    let r = alice
        .send(
            "POST",
            start,
            Some(json!({"item": "managed-mysql/shop", "run": "20261201T020000Z", "from": "server", "confirm": "shop", "password": "wrong"})),
        )
        .await;
    assert_eq!(
        r.json()["errors"]["password"][0],
        "The provided password is incorrect."
    );
    let r = alice
        .send(
            "POST",
            start,
            Some(
                json!({"item": "managed-mysql/shop", "run": "20261201T020000Z", "from": "server",
                "confirm": "shop", "password": common::PASSWORD}),
            ),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job = r.json()["job"].clone();
    assert_eq!(job["action"], "restore");
    assert_eq!(
        job["summary"],
        json!({"item": "managed-mysql/shop", "run": "20261201T020000Z", "from": "server"})
    );
    let task = finished(&alice, "ready", job["id"].as_str().unwrap()).await;
    assert!(!task.to_string().contains(common::PASSWORD));

    // An export is a task of one database of MySQL or PostgreSQL.
    let export = "/ui/database-hosts/ready/databases/shop/mysql/export";
    assert_eq!(
        bob.send("POST", export, Some(json!({"database": "shop"})))
            .await
            .status,
        403
    );
    let r = alice
        .send("POST", export, Some(json!({"database": "shop"})))
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(r.json()["job"]["action"], "database_export");
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/ready/databases/shop/redis/export",
            Some(json!({"database": "shop"})),
        )
        .await;
    assert_eq!(r.status, 404, "{}", r.body);

    // The file streams back with its size; only names the agent gives are asked for.
    let name = "shop-mysql-20261203T101500Z.sql.gz";
    server.host.file(
        &coolify_dbhost::restore::export_path(name).unwrap(),
        "the dump's bytes",
    );
    let path = format!("/ui/database-hosts/ready/exports/{name}");
    assert_eq!(bob.send("GET", &path, None).await.status, 403);
    let req = axum::http::Request::builder()
        .uri(&path)
        .header("cookie", &alice.cookie)
        .body(Body::empty())
        .unwrap();
    let res = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-length"], "16");
    assert_eq!(res.headers()["cache-control"], "no-store");
    assert_eq!(res.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        res.headers()["content-disposition"],
        format!("attachment; filename=\"{name}\"").as_str()
    );
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"the dump's bytes");
    for (path, status) in [
        ("/ui/database-hosts/ready/exports/..%2Fhost.env", 404),
        ("/ui/database-hosts/ready/exports/shop.sql.gz", 404),
        (
            "/ui/database-hosts/ready/exports/shop-mysql-20261101T101500Z.sql.gz",
            404,
        ),
    ] {
        assert_eq!(alice.send("GET", path, None).await.status, status, "{path}");
    }

    // An import: the dump goes to the server, then the import names it and the typed database.
    const BOUNDARY: &str = "XboundaryX";
    let upload_id = "0a1b2c3d-0000-4000-8000-000000000001";
    let multipart = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"upload_id\"\r\n\r\n{upload_id}\r\n\
         --{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"shop.sql\"\r\n\
         Content-Type: application/octet-stream\r\n\r\nCREATE TABLE t (id INT PRIMARY KEY);\n\r\n--{BOUNDARY}--\r\n"
    );
    let send = |who: &Ui<'_>| {
        axum::http::Request::builder()
            .method("POST")
            .uri("/ui/database-hosts/ready/imports/uploads")
            .header("cookie", &who.cookie)
            .header("x-csrf-token", &who.csrf)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .body(Body::from(multipart.clone()))
            .unwrap()
    };
    let res = h.app.clone().oneshot(send(&bob)).await.unwrap();
    assert_eq!(res.status(), 403);
    let res = h.app.clone().oneshot(send(&alice)).await.unwrap();
    assert_eq!(res.status(), 201);
    let uploaded: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(uploaded["filename"], "shop.sql");
    let upload = uploaded["upload"].as_str().unwrap().to_owned();
    assert_eq!(
        server
            .host
            .content(&coolify_dbhost::restore::import_path(&upload).unwrap())
            .unwrap(),
        "CREATE TABLE t (id INT PRIMARY KEY);\n"
    );
    let import = "/ui/database-hosts/ready/databases/shop/mysql/import";
    let r = alice
        .send(
            "POST",
            import,
            Some(json!({"database": "shop", "upload": upload, "confirm": "sho"})),
        )
        .await;
    assert_eq!(
        r.json()["errors"]["confirm"][0],
        "Type the database name to confirm."
    );
    let r = alice
        .send(
            "POST",
            import,
            Some(json!({"database": "shop", "upload": "../../etc/passwd", "confirm": "shop"})),
        )
        .await;
    assert_eq!(r.json()["errors"]["upload"][0], "Upload the dump first.");
    let r = alice
        .send(
            "POST",
            import,
            Some(json!({"database": "shop", "upload": upload, "confirm": "shop"})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job = r.json()["job"].clone();
    assert_eq!(job["action"], "database_import");
    assert_eq!(
        job["summary"],
        json!({"project": "shop", "engine": "mysql", "database": "shop"})
    );
    let task = finished(&alice, "ready", job["id"].as_str().unwrap()).await;
    // However the import ended, the uploaded file is gone from the server.
    assert!(
        server
            .host
            .content(&coolify_dbhost::restore::import_path(&upload).unwrap())
            .is_none(),
        "{task:#}"
    );
    h.finish().await;
}

/// Recovery through the API: owners and admins only, the password for the start, the agent's checks by field, and
/// the S3 secret and the backup key never written anywhere coolify-rs keeps.
#[tokio::test]
async fn a_recovery_lists_the_backups_in_s3_and_starts_with_the_password() {
    let lab = tempfile::tempdir().unwrap();
    let (h, server) = Harness::with_database_host_lab(SERVERS, lab.path()).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "ready"})),
        )
        .await;
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        finished(&alice, "ready", &id).await["job"]["state"],
        "succeeded"
    );

    let s3 = json!({
        "BACKUP_S3_ENDPOINT": "https://s3.example.test",
        "BACKUP_S3_BUCKET": "backups",
        "BACKUP_S3_ACCESS_KEY_ID": "AKIAEXAMPLE",
    });
    let secrets = json!({
        "BACKUP_S3_SECRET_ACCESS_KEY": "s3-very-secret",
        "BACKUP_KEY": "key-very-secret",
    });
    let body = json!({"server": "ready", "values": s3, "secrets": secrets});
    let r = bob
        .send(
            "POST",
            "/ui/database-hosts/recover/runs",
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);

    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/recover/runs",
            Some(json!({"server": "ready", "values": s3, "secrets": {"BACKUP_S3_SECRET_ACCESS_KEY": "s3-very-secret"}})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.json()["errors"]["BACKUP_KEY"][0], "Paste the backup key.");
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/recover/runs",
            Some(json!({"server": "ready", "values": {"PUBLIC_HOST": "db.example.com"}, "secrets": secrets})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(
        r.json()["errors"]["PUBLIC_HOST"][0]
            .as_str()
            .unwrap()
            .contains("comes from the backup")
    );

    let list = r#"[{"id":"m1","time":"2026-12-01T02:00:00Z","paths":["/manifest.json"],"tags":["run:20261201T020000Z","server:abc","manifest","complete"]}]"#;
    server
        .host
        .answer("mktemp", 0, "/run/coolify-dbhost/key.AbCdEf12\n")
        .answer_inner(" snapshots --json", 0, list);
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/recover/runs",
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let run = &r.json()["runs"][0];
    assert_eq!(
        (
            run["run"].as_str(),
            run["status"].as_str(),
            run["server"].as_str(),
            run["latest"].as_bool()
        ),
        (
            Some("20261201T020000Z"),
            Some("complete"),
            Some("abc"),
            Some(true)
        )
    );
    // The key's copy is gone, and nothing about the read is kept.
    assert!(
        server
            .host
            .content("/run/coolify-dbhost/key.AbCdEf12")
            .is_none()
    );
    assert_eq!(
        alice
            .send("GET", "/ui/database-hosts/ready/status", None)
            .await
            .json()["host"],
        Value::Null
    );

    let start = json!({
        "server": "ready",
        "values": s3,
        "secrets": secrets,
        "run": "20261201T020000Z",
        "password": common::PASSWORD,
    });
    let r = bob
        .send("POST", "/ui/database-hosts/recover", Some(start.clone()))
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let mut wrong = start.clone();
    wrong["password"] = json!("wrong");
    let r = alice
        .send("POST", "/ui/database-hosts/recover", Some(wrong))
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.json()["errors"]["password"][0],
        "The provided password is incorrect."
    );
    let r = alice
        .send("POST", "/ui/database-hosts/recover", Some(start.clone()))
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert!(!r.body.contains("very-secret"));
    let job = r.json()["job"].clone();
    assert_eq!(job["action"], "recover");
    assert_eq!(job["summary"]["run"], "20261201T020000Z");
    assert_eq!(
        job["summary"]["secrets"],
        json!(["BACKUP_KEY", "BACKUP_S3_SECRET_ACCESS_KEY"])
    );
    let id = job["id"].as_str().unwrap().to_owned();
    let task = finished(&alice, "ready", &id).await;
    assert!(!task.to_string().contains("very-secret"), "{task:#}");
    let stored: String = sqlx::query_scalar(
        "SELECT string_agg(t::text, '') FROM (SELECT j::text AS t FROM coolify_rs_dbhosts.jobs j \
         UNION ALL SELECT l::text FROM coolify_rs_dbhosts.job_lines l \
         UNION ALL SELECT h::text FROM coolify_rs_dbhosts.hosts h) s",
    )
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    assert!(!stored.contains("very-secret"));
    // The fake bucket cannot be listed: the server check stops the recovery before it changes anything, and the
    // recovery can start again.
    assert_eq!(task["job"]["state"], "failed", "{task:#}");
    assert!(
        task["lines"].as_array().unwrap().iter().any(|l| l["msg"]
            .as_str()
            .unwrap()
            .starts_with("listing the bucket failed")),
        "{task:#}"
    );
    host_becomes(&alice, "ready", "error").await;
    let r = alice
        .send("POST", "/ui/database-hosts/recover", Some(start))
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    finished(&alice, "ready", &id).await;
    h.finish().await;
}

/// Update Agent and removal: owners and admins only; a host whose agent is outdated waits for the update; a removal
/// needs the password and the server's name, and leaves coolify-rs without the host.
#[tokio::test]
async fn an_outdated_agent_is_updated_and_a_host_is_removed() {
    let lab = tempfile::tempdir().unwrap();
    let (h, server) = Harness::with_database_host_lab(SERVERS, lab.path()).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;
    lab_ready(&alice).await;
    let r = alice
        .send("GET", "/ui/database-hosts/ready/overview", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);

    let r = bob
        .send("POST", "/ui/database-hosts/ready/agent/update", None)
        .await;
    assert_eq!(r.status, 403, "{}", r.body);

    // What a coolify-rs upgrade leaves: the host runs the agent the previous coolify-rs installed.
    coolify_dbhost_control::records::set_agent(&h.tdb.db, 900, &"0".repeat(64))
        .await
        .unwrap();
    let list = bob.send("GET", "/ui/database-hosts", None).await.json();
    assert_eq!(list["hosts"][0]["state"], "agent_mismatch");
    let r = alice
        .send("POST", "/ui/database-hosts/ready/modules/harden", None)
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(
        r.json()["message"],
        coolify_dbhost_control::service::AGENT_MISMATCH
    );
    let r = bob
        .send("GET", "/ui/database-hosts/ready/overview", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let overview = r.json();
    assert_eq!(overview["live"], false);
    assert_eq!(
        overview["error"],
        coolify_dbhost_control::service::AGENT_MISMATCH
    );
    assert_eq!(overview["host"]["state"], "agent_mismatch");

    let r = alice
        .send("POST", "/ui/database-hosts/ready/agent/update", None)
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    let task = finished(&alice, "ready", &id).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    host_becomes(&alice, "ready", "ready").await;
    assert_eq!(
        std::fs::read(server.agent_path()).unwrap(),
        coolify_dbhost_control::testing::BUILD
    );

    let remove = json!({
        "password": common::PASSWORD,
        "confirm": "db-01",
        "stop_timers": true,
        "remove_agent": true,
    });
    let r = bob
        .send("DELETE", "/ui/database-hosts/ready", Some(remove.clone()))
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    for (key, value, field) in [
        ("password", json!("wrong"), "password"),
        ("confirm", json!("db-02"), "confirm"),
        ("confirm", Value::Null, "confirm"),
        ("stop_timers", json!(false), "stop_timers"),
    ] {
        let mut body = remove.clone();
        body[key] = value;
        let r = alice
            .send("DELETE", "/ui/database-hosts/ready", Some(body))
            .await;
        assert_eq!(r.status, 422, "{key}: {}", r.body);
        assert!(r.json()["errors"][field].is_array(), "{key}: {}", r.body);
    }
    let r = alice
        .send("DELETE", "/ui/database-hosts/ready", Some(remove))
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    let task = finished(&alice, "ready", &id).await;
    assert_eq!(task["job"]["state"], "succeeded", "{task:#}");
    let mut status = Value::Null;
    for _ in 0..200 {
        status = alice
            .send("GET", "/ui/database-hosts/ready/status", None)
            .await
            .json();
        if status["host"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(status["host"], Value::Null);
    assert_eq!(
        alice.send("GET", "/ui/database-hosts", None).await.json()["hosts"],
        json!([])
    );
    assert!(!guard::is_database_host(&h.tdb.db, 900).await.unwrap());
    assert!(!server.agent_path().exists());
    let task = alice
        .send("GET", &format!("/ui/database-hosts/ready/jobs/{id}"), None)
        .await
        .json();
    assert!(
        task["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["msg"] == "coolify-rs deleted the agent from the server"),
        "{task:#}"
    );
    let r = alice
        .send("POST", "/ui/database-hosts/ready/agent/update", None)
        .await;
    assert_eq!(r.status, 404, "{}", r.body);
    // The server still is a database host: the check installs the agent again, and the setup says why it stops.
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": "ready"})),
        )
        .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json()["job"]["id"].as_str().unwrap().to_owned();
    finished(&alice, "ready", &id).await;
    let r = alice
        .send("GET", "/ui/database-hosts/setup?server=ready", None)
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(
        r.json()["message"]
            .as_str()
            .unwrap()
            .contains("is not added again")
    );
    h.finish().await;
}

/// A host whose server is gone, or whose setup failed, is forgotten without the server: nothing on it changes, and the
/// audit log keeps who did it. Not while a task changes the host.
#[tokio::test]
async fn a_host_is_forgotten_without_its_server() {
    let lab = tempfile::tempdir().unwrap();
    let (h, server) = Harness::with_database_host_lab(SERVERS, lab.path()).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;
    let db = &h.tdb.db;
    coolify_dbhost_control::schema::migrate(db).await.unwrap();
    coolify_dbhost_control::records::begin_enrollment(db, "lost", 900, 1, Some(1), &json!({}))
        .await
        .unwrap()
        .unwrap();
    let forget = json!({"password": common::PASSWORD, "confirm": "db-01", "forget": true});

    let r = alice
        .send("DELETE", "/ui/database-hosts/ready", Some(forget.clone()))
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(
        r.json()["message"],
        "A task is changing this database host. Wait until it has ended."
    );
    coolify_dbhost_control::records::move_host(db, 900, &["enrolling"], "error")
        .await
        .unwrap();
    let r = bob
        .send("DELETE", "/ui/database-hosts/ready", Some(forget.clone()))
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let mut both = forget.clone();
    both["stop_timers"] = json!(true);
    let r = alice
        .send("DELETE", "/ui/database-hosts/ready", Some(both))
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.json()["errors"]["forget"].is_array());
    let mut wrong = forget.clone();
    wrong["confirm"] = json!("db-1");
    let r = alice
        .send("DELETE", "/ui/database-hosts/ready", Some(wrong))
        .await;
    assert_eq!(r.status, 422, "{}", r.body);

    let r = alice
        .send("DELETE", "/ui/database-hosts/ready", Some(forget))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["forgotten"], true);
    assert_eq!(
        alice
            .send("GET", "/ui/database-hosts/ready/status", None)
            .await
            .json()["host"],
        Value::Null
    );
    assert!(!guard::is_database_host(db, 900).await.unwrap());
    let audit: (String, String, String) = sqlx::query_as(
        "SELECT action, target, outcome FROM coolify_rs_dbhosts.audit WHERE server_id = 900 ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(audit, ("forget".into(), "lost".into(), "ok".into()));
    // Nothing went to the server.
    assert!(
        server.ops.lock().unwrap().is_empty(),
        "{:?}",
        server.ops.lock().unwrap()
    );
    h.finish().await;
}

#[tokio::test]
async fn members_see_the_hosts_summary_the_activity_with_its_filters_and_download_the_ca_and_logs()
{
    let lab = tempfile::tempdir().unwrap();
    let (h, server) = Harness::with_database_host_lab(SERVERS, lab.path()).await;
    let alice = Ui::login(&h, "alice@example.test").await;
    let bob = Ui::login(&h, "bob@example.test").await;
    lab_ready(&alice).await;

    // Before any overview the list knows only how the host was set up.
    let list = bob.send("GET", "/ui/database-hosts", None).await.json();
    let summary = &list["hosts"][0]["summary"];
    assert_eq!(summary["observed_at"], Value::Null, "{list:#}");
    assert_eq!(summary["live"], Value::Null);
    assert_eq!(summary["stale"], false);
    assert_eq!(summary["engines"], json!([]));

    // MySQL on and healthy: the overview reads its version and connections, and the list shows them.
    let env = server
        .host
        .content(coolify_dbhost::paths::HOST_ENV)
        .unwrap()
        .replace("MANAGED_MYSQL_ENABLED=false", "MANAGED_MYSQL_ENABLED=true");
    server
        .host
        .file(coolify_dbhost::paths::HOST_ENV, &env)
        .answer("docker container inspect -f", 0, "healthy\n")
        .answer(
            "timeout 10 docker exec managed-mysql mysql",
            0,
            "8.4.7\nThreads_connected\t3\nmax_connections\t108\n",
        );
    let r = bob
        .send("GET", "/ui/database-hosts/ready/overview", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let overview = r.json();
    assert_eq!(
        overview["data"]["engines"][0],
        json!({"engine": "mysql", "health": "healthy", "version": "8.4.7", "connections": 3, "max_connections": 108})
    );
    assert_eq!(overview["data"]["timers"].as_array().map(Vec::len), Some(4));
    let list = bob.send("GET", "/ui/database-hosts", None).await.json();
    let summary = &list["hosts"][0]["summary"];
    assert_eq!(summary["live"], true, "{list:#}");
    assert!(summary["observed_at"].is_string());
    assert_eq!(
        summary["engines"],
        json!([{"engine": "mysql", "version": "8.4.7", "health": "healthy", "instances": null}])
    );
    assert_eq!(summary["backups"]["on"], false);
    assert_eq!(summary["next_window"], Value::Null);
    assert_eq!(summary["stale"], false);

    // A reading the poller has not renewed for minutes is stale, though it worked; so is one of a host the poller
    // does not read.
    exec(
        &h,
        "UPDATE coolify_rs_dbhosts.observations SET observed_at = now() - interval '1 hour' WHERE kind = 'overview'",
    )
    .await;
    let list = bob.send("GET", "/ui/database-hosts", None).await.json();
    let summary = &list["hosts"][0]["summary"];
    assert_eq!(
        (summary["live"].clone(), summary["stale"].clone()),
        (json!(true), json!(true)),
        "{list:#}"
    );
    exec(
        &h,
        "UPDATE coolify_rs_dbhosts.observations SET observed_at = now() WHERE kind = 'overview'",
    )
    .await;
    exec(
        &h,
        "UPDATE coolify_rs_dbhosts.hosts SET state = 'error' WHERE server_id = 900",
    )
    .await;
    let list = bob.send("GET", "/ui/database-hosts", None).await.json();
    assert_eq!(list["hosts"][0]["summary"]["stale"], true, "{list:#}");
    exec(
        &h,
        "UPDATE coolify_rs_dbhosts.hosts SET state = 'ready' WHERE server_id = 900",
    )
    .await;
    // A read that fails keeps the last figures and their time: the list says the host could not be reached since.
    coolify_dbhost_control::records::observe_error(
        &h.tdb.db,
        900,
        coolify_dbhost_control::service::OVERVIEW,
        "ssh: connect to host 192.0.2.10 port 22: Connection refused",
    )
    .await
    .unwrap();
    let list = bob.send("GET", "/ui/database-hosts", None).await.json();
    let summary = &list["hosts"][0]["summary"];
    assert_eq!(summary["live"], false, "{list:#}");
    assert!(summary["observed_at"].is_string(), "{list:#}");
    assert_eq!(summary["stale"], false);
    assert_eq!(summary["engines"][0]["version"], "8.4.7");

    // The CA certificate is public: members download it, once the server has one, and only a certificate passes.
    let r = bob
        .send("GET", "/ui/database-hosts/ready/ca.pem", None)
        .await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert!(r.json()["message"].as_str().unwrap().contains("no CA yet"));
    let pem = "-----BEGIN CERTIFICATE-----\nMIIBszCCAVmgAwIBAgIUQ\n-----END CERTIFICATE-----\n";
    server.host.file(coolify_dbhost::paths::CA_HOST_PATH, pem);
    let r = bob
        .send("GET", "/ui/database-hosts/ready/ca.pem", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.ctype, "application/x-pem-file");
    assert_eq!(r.body, pem);
    server.host.file(
        coolify_dbhost::paths::CA_HOST_PATH,
        "-----BEGIN CERTIFICATE-----\n<script>\u{7}\n-----END CERTIFICATE-----\n",
    );
    assert_eq!(
        bob.send("GET", "/ui/database-hosts/ready/ca.pem", None)
            .await
            .status,
        502
    );
    assert_eq!(
        bob.send("GET", "/ui/database-hosts/busy/ca.pem", None)
            .await
            .status,
        404
    );

    // Activity: who started each task, the kinds of tasks the server ran, and filters by state and kind.
    let all = bob
        .send("GET", "/ui/database-hosts/ready/jobs", None)
        .await
        .json();
    assert_eq!(all["total"], 2, "{all:#}");
    assert!(
        all["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|j| j["by"] == "Alice Owner")
    );
    assert_eq!(all["actions"], json!(["enroll", "preflight"]));
    let enroll = bob
        .send("GET", "/ui/database-hosts/ready/jobs?action=enroll", None)
        .await
        .json();
    assert_eq!(enroll["total"], 1);
    assert_eq!(enroll["jobs"][0]["action"], "enroll");
    for (query, total) in [
        ("state=succeeded", 2),
        ("state=failed", 0),
        ("state=active", 0),
    ] {
        let r = bob
            .send(
                "GET",
                &format!("/ui/database-hosts/ready/jobs?{query}"),
                None,
            )
            .await
            .json();
        assert_eq!(r["total"], total, "{query}");
    }
    for query in ["state=lost", "action=rm"] {
        let r = bob
            .send(
                "GET",
                &format!("/ui/database-hosts/ready/jobs?{query}"),
                None,
            )
            .await;
        assert_eq!(r.status, 422, "{query}: {}", r.body);
    }

    // A task's whole log as a file.
    let id = enroll["jobs"][0]["id"].as_str().unwrap().to_owned();
    let r = bob
        .send(
            "GET",
            &format!("/ui/database-hosts/ready/jobs/{id}/log"),
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.ctype, "text/plain; charset=utf-8");
    assert!(r.body.contains("the database host is set up"), "{}", r.body);
    assert!(r.body.lines().all(|l| l.contains("Z  ")), "{}", r.body);
    assert!(!r.body.contains("very-secret"));
    let r = bob
        .send(
            "GET",
            "/ui/database-hosts/ready/jobs/00000000-0000-4000-8000-000000000000/log",
            None,
        )
        .await;
    assert_eq!(r.status, 404);
    h.finish().await;
}
