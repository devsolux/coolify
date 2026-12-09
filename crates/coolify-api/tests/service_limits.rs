//! Default limits and capacity warnings for services (ADR 0019), through a real service start.
//!
//! A stand-in for `ssh` records every script a start sends. With `COOLIFY_RS_SERVICE_LIMITS` off
//! the Compose file written is the stored one, byte for byte, and the start log has no new lines;
//! with it on, the file has the caps and the log says what was added and how full the server is.
//!
//! The live test sends the file to the SSH test host (scripts/testing-host-up.sh) and reads it back
//! when `COOLIFY_RS_TEST_SSH=host:port` and `COOLIFY_RS_TEST_SSH_KEY=<path>` are set. The test
//! host's `docker` is a stand-in, so Docker applying the caps is not part of it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use common::Harness;
use coolify_jobs::services::limits::{self, ServerFacts, Settings};
use coolify_remote::{Remote, RemoteConfig};
use serde_json::json;

const W: Option<&str> = Some("acme_owner_write");

const COMPOSE: &str = "services:\n  web:\n    image: nginx:1.27\n  worker:\n    image: busybox:1.36\n    command: sleep infinity\n    mem_limit: 1g\n";

const METADATA: &str =
    r#"{"os": "Ubuntu 24.04", "arch": "x86_64", "cpus": 2, "memory_bytes": 4294967296}"#;

struct Setup {
    h: Harness,
    log: PathBuf,
    service_id: i64,
    uuid: String,
    _tmp: tempfile::TempDir,
}

/// A harness whose `ssh` appends each script to a log, a reachable server with known size, and a
/// service that was created but not started.
async fn setup(limits: Option<Settings>) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let log = root.join("scripts.log");
    let ssh = root.join("ssh");
    std::fs::write(
        &ssh,
        format!(
            "#!/bin/sh\ncat >> '{}'\nprintf '\\n' >> '{}'\necho ok\n",
            log.display(),
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cfg = RemoteConfig::new(root.join("data"));
    cfg.ssh_binary = ssh;
    let h = Harness::with_remote(Remote::new(cfg).unwrap()).await;
    if let Some(settings) = limits {
        h.state.jobs.as_ref().unwrap().set_service_limits(settings);
    }
    let (server, project) = server_and_project(&h).await;
    sqlx::query("UPDATE servers SET server_metadata = $1::json WHERE uuid = $2")
        .bind(METADATA)
        .bind(&server)
        .execute(h.tdb.db.pool())
        .await
        .unwrap();
    let r = h
        .call(
            "POST",
            "/api/v1/services",
            W,
            Some(json!({
                "server_uuid": server,
                "project_uuid": project,
                "environment_name": "production",
                "docker_compose_raw": base64::engine::general_purpose::STANDARD.encode(COMPOSE),
                "instant_deploy": false,
            })),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    let uuid = r.json()["uuid"].as_str().unwrap().to_owned();
    let service_id: i64 = sqlx::query_scalar("SELECT id FROM services WHERE uuid = $1")
        .bind(&uuid)
        .fetch_one(h.tdb.db.pool())
        .await
        .unwrap();
    Setup {
        h,
        log,
        service_id,
        uuid,
        _tmp: tmp,
    }
}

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
            Some(json!({"name": "srv", "ip": "203.0.113.64", "private_key_uuid": key})),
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

fn uuid_of(r: &common::Resp) -> String {
    assert!(r.status.is_success(), "{}", r.body);
    r.json()["uuid"].as_str().unwrap().to_owned()
}

/// Starts the service and waits for the scripts up to `docker compose up`.
async fn start(s: &Setup) -> String {
    let jobs = s.h.state.jobs.as_ref().unwrap();
    jobs.start_service(s.service_id, false, false)
        .await
        .unwrap();
    for _ in 0..100 {
        let text = std::fs::read_to_string(&s.log).unwrap_or_default();
        if text.contains(" up -d") {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "the start did not reach docker compose up:\n{}",
        std::fs::read_to_string(&s.log).unwrap_or_default()
    );
}

/// The content of the last `docker-compose.yml` the scripts wrote for the service.
fn written_compose(scripts: &str, uuid: &str) -> String {
    let path = format!("/data/coolify/services/{uuid}/docker-compose.yml");
    let line = scripts
        .lines()
        .rev()
        .find(|l| l.contains("| base64 -d | tee") && l.contains(&path))
        .expect("no write of docker-compose.yml");
    let encoded = line
        .split('\'')
        .nth(1)
        .expect("the base64 text of the write");
    String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap(),
    )
    .unwrap()
}

async fn stored_compose(s: &Setup) -> String {
    sqlx::query_scalar("SELECT docker_compose FROM services WHERE id = $1")
        .bind(s.service_id)
        .fetch_one(s.h.tdb.db.pool())
        .await
        .unwrap()
}

fn echoed(line: &str) -> String {
    format!("echo {}", coolify_remote::shell::quote(line))
}

#[tokio::test]
async fn off_the_file_is_the_stored_one_and_the_log_is_unchanged() {
    let s = setup(None).await;
    let scripts = start(&s).await;
    assert_eq!(written_compose(&scripts, &s.uuid), stored_compose(&s).await);
    for absent in ["Default limits", "Memory claimed", "pids_limit"] {
        assert!(!scripts.contains(absent), "{absent}:\n{scripts}");
    }
    s.h.finish().await;
}

#[tokio::test]
async fn on_the_file_gets_the_caps_and_the_log_says_so() {
    let settings = Settings::default();
    let s = setup(Some(settings)).await;
    let scripts = start(&s).await;
    let stored = stored_compose(&s).await;
    let written = written_compose(&scripts, &s.uuid);
    let facts = ServerFacts::from_metadata(Some(&serde_json::from_str(METADATA).unwrap()));
    assert_eq!(
        Some(written.clone()),
        limits::cap(&stored, &facts, &settings).compose
    );
    // web declares nothing; worker keeps its own memory limit and gets the process cap.
    assert!(written.contains("mem_limit: 3072m"), "{written}");
    assert!(written.contains("mem_limit: 1g"), "{written}");
    assert_eq!(written.matches("pids_limit: 4096").count(), 2, "{written}");
    for line in [
        "Default limits for web: mem_limit 3072m, pids_limit 4096.",
        "Default limits for worker: pids_limit 4096.",
        // The service's own containers: 1 GiB declared and 256 MiB for web.
        "Memory claimed on this server: 1280 MiB of 4096 MiB (31%). CPU limits declared: 0.00 of 2 CPUs.",
    ] {
        assert!(scripts.contains(&echoed(line)), "{line}:\n{scripts}");
    }
    // The notes come before the containers are started.
    let up = scripts.find(" up -d").unwrap();
    assert!(scripts.find("Default limits for web").unwrap() < up);
    // The database and the API keep upstream's bytes.
    assert!(!stored.contains("pids_limit"), "{stored}");
    s.h.finish().await;
}

#[tokio::test]
async fn on_a_full_server_and_a_template_for_another_architecture_warn() {
    let s = setup(Some(Settings::default())).await;
    let db = s.h.tdb.db.pool();
    // 1 GiB of memory, an ARM server, and a template that is amd64 only.
    sqlx::query(
        "UPDATE servers SET server_metadata = '{\"arch\": \"aarch64\", \"cpus\": 1, \"memory_bytes\": 1073741824}'::json \
         WHERE id = (SELECT server_id FROM services WHERE id = $1)",
    )
    .bind(s.service_id)
    .execute(db)
    .await
    .unwrap();
    let amd_only = coolify_jobs::services::templates::get_service_templates()
        .iter()
        .find(|(_, t)| t.get("amd_only") == Some(&json!(true)))
        .map(|(k, _)| k.clone())
        .expect("a template marked amd_only");
    sqlx::query("UPDATE services SET service_type = $1 WHERE id = $2")
        .bind(&amd_only)
        .bind(s.service_id)
        .execute(db)
        .await
        .unwrap();
    let scripts = start(&s).await;
    for line in [
        "Warning: Memory claimed on this server: 1280 MiB of 1024 MiB (125%). CPU limits declared: 0.00 of 1 CPUs. That is over 90%, so the server may run out of memory.",
        "Warning: This service's template is for x86-64 (amd64) servers, and this server is aarch64. Its images may not run here.",
    ] {
        assert!(scripts.contains(&echoed(line)), "{line}:\n{scripts}");
    }
    s.h.finish().await;
}

/// The file reaches the SSH test host and reads back as written.
#[tokio::test]
async fn live_the_capped_file_reaches_the_test_host() {
    let (Ok(addr), Ok(key_path)) = (
        std::env::var("COOLIFY_RS_TEST_SSH"),
        std::env::var("COOLIFY_RS_TEST_SSH_KEY"),
    ) else {
        return;
    };
    let (host, port) = addr.rsplit_once(':').unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let h = Harness::with_remote(
        Remote::new(RemoteConfig::new(
            tmp.path().canonicalize().unwrap().join("data"),
        ))
        .unwrap(),
    )
    .await;
    let jobs = h.state.jobs.as_ref().unwrap();
    jobs.set_service_limits(Settings::default());
    let key = uuid_of(
        &h.call(
            "POST",
            "/api/v1/security/keys",
            W,
            Some(json!({"name": "key", "private_key": std::fs::read_to_string(Path::new(&key_path)).unwrap()})),
        )
        .await,
    );
    let server = uuid_of(
        &h.call(
            "POST",
            "/api/v1/servers",
            W,
            Some(json!({"name": "live", "ip": "203.0.113.65", "private_key_uuid": key, "user": "root"})),
        )
        .await,
    );
    sqlx::query(
        "UPDATE servers SET ip = $1, port = $2, server_metadata = $3::json WHERE uuid = $4",
    )
    .bind(host)
    .bind(port.parse::<i32>().unwrap())
    .bind(METADATA)
    .bind(&server)
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE server_settings SET is_reachable = true, is_usable = true, docker_version = '28.0.1' \
         WHERE server_id = (SELECT id FROM servers WHERE uuid = $1)",
    )
    .bind(&server)
    .execute(h.tdb.db.pool())
    .await
    .unwrap();
    let project = uuid_of(
        &h.call("POST", "/api/v1/projects", W, Some(json!({"name": "Live"})))
            .await,
    );
    // Seeded rather than created through the API: creating a service validates its Compose file
    // with `docker compose config` on the server, which the test host's `docker` cannot answer.
    let uuid = "svc-limits-live";
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO services (uuid, name, environment_id, destination_type, destination_id, server_id, \
           docker_compose_raw, docker_compose) \
         SELECT $1, 'limits-live', e.id, 'App\\Models\\StandaloneDocker', d.id, s.id, $2, $2 \
           FROM servers s JOIN standalone_dockers d ON d.server_id = s.id, environments e \
           JOIN projects p ON p.id = e.project_id \
          WHERE s.uuid = $3 AND p.uuid = $4 AND e.name = 'production' \
         RETURNING id",
    )
    .bind(uuid)
    .bind(COMPOSE)
    .bind(&server)
    .bind(&project)
    .fetch_one(h.tdb.db.pool())
    .await
    .unwrap();
    let row = coolify_db::services::find_by_id(&h.tdb.db, id)
        .await
        .unwrap()
        .unwrap();
    let (_, target) = jobs.service_target(&row).await.unwrap();
    let notes = jobs.save_compose_configs(&row, &target).await.unwrap();
    assert!(
        notes
            .info
            .contains(&"Default limits for web: mem_limit 3072m, pids_limit 4096.".to_owned()),
        "{notes:?}"
    );
    let path = format!("/data/coolify/services/{uuid}/docker-compose.yml");
    let read = jobs
        .remote()
        .run(
            &target,
            &[format!("cat {path}").as_str()],
            coolify_remote::RunOptions::op("test.read"),
        )
        .await
        .unwrap();
    let stored = row.str("docker_compose").unwrap();
    let facts = ServerFacts::from_metadata(Some(&serde_json::from_str(METADATA).unwrap()));
    let expected = limits::cap(stored, &facts, &Settings::default())
        .compose
        .unwrap();
    assert_eq!(read.unwrap_or_default().trim_end(), expected.trim_end());
    let _ = jobs
        .remote()
        .run(
            &target,
            &[format!("rm -rf /data/coolify/services/{uuid}").as_str()],
            coolify_remote::RunOptions::op("test.cleanup"),
        )
        .await;
    h.finish().await;
}

/// Docker Compose accepts every shape of capped file: it refuses top-level limits beside a
/// `deploy.resources.limits` section, which no unit test of the YAML can see. Needs the `docker` CLI
/// (as the dev database does); returns early without it.
#[tokio::test]
async fn compose_accepts_the_capped_files() {
    if std::process::Command::new("docker")
        .args(["compose", "version"])
        .output()
        .map_or(true, |o| !o.status.success())
    {
        eprintln!("compose_accepts_the_capped_files: skipped, no docker compose");
        return;
    }
    let settings = Settings {
        cpu_cap_percent: Some(50),
        ..Settings::default()
    };
    let facts = ServerFacts::from_metadata(Some(&serde_json::from_str(METADATA).unwrap()));
    let shapes = [
        "",
        "mem_limit: 1g",
        "cpus: 1",
        "pids_limit: 10",
        "mem_reservation: 64m",
        "deploy:\n      replicas: 1",
        "deploy:\n      resources:\n        reservations:\n          memory: 128M",
        "deploy:\n      resources:\n        limits:\n          memory: 768M",
        "deploy:\n      resources:\n        limits:\n          cpus: '1'",
        "deploy:\n      resources:\n        limits:\n          pids: 100",
    ];
    for shape in shapes {
        let compose = format!("services:\n  web:\n    image: nginx:1.27\n    {shape}\n");
        let written = limits::cap(&compose, &facts, &settings)
            .compose
            .unwrap_or(compose);
        let mut child = std::process::Command::new("docker")
            .args([
                "compose",
                "-p",
                "coolifyrs-limits",
                "-f",
                "-",
                "config",
                "-q",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), written.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{shape:?}:\n{written}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
