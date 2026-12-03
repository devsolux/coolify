//! Database hosts end to end (ADR 0016): coolify-rs sets up the SSH lab (compat/dbhost/lab/ssh) as a database host
//! over SSH, with the real agent, and runs it through the web UI's endpoints the way an owner would: it checks and
//! enrolls the server, creates a project with every engine and tests its databases, backs up, restores one database to
//! a point in time and from a backup, exports and imports, changes a setting and updates the agent. Last it is
//! restarted while a restore runs: the restore goes on on the server, and the new coolify-rs follows it to its end.
//!
//! Runs only with `COOLIFY_RS_TEST_DBHOST=1`, against a lab started by `scripts/dbhost-lab-up.sh` and the agents built
//! by `scripts/dbhost-agent.sh`. Otherwise it returns at once and passes. Setting up takes minutes: the server pulls
//! the engines' images.
//!
//! - `COOLIFY_RS_TEST_DBHOST_SSH`: the lab's address, `127.0.0.1:2224` by default.
//! - `COOLIFY_RS_TEST_DBHOST_SSH_KEY`: root's key, `compat/dbhost/lab/secrets/id_ed25519` by default; the lab's host
//!   key is `host_key.pub` beside it.
//! - `COOLIFY_RS_TEST_DBHOST_AGENTS`: the agent builds, `target/dbhost-agent` by default.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::Harness;
use coolify_dbhost_control::bundle::Bundle;
use coolify_dbhost_control::transport::{
    BoxFuture, Output, RemoteTransport, Transport, TransportError,
};
use coolify_dbhost_control::{DbHosts, Timing};
use coolify_remote::{Remote, RemoteConfig, Target};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncRead, ReadBuf};

const W: Option<&str> = Some("acme_owner_write");

struct Lab {
    host: String,
    port: u16,
    key: PathBuf,
    host_key: String,
    agents: PathBuf,
    known_hosts: PathBuf,
    _dir: tempfile::TempDir,
}

/// The lab, when this run is asked to use it.
fn lab() -> Option<Lab> {
    if std::env::var("COOLIFY_RS_TEST_DBHOST").ok().as_deref() != Some("1") {
        eprintln!("database_hosts_ssh: skipped, COOLIFY_RS_TEST_DBHOST is not 1");
        return None;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let address =
        std::env::var("COOLIFY_RS_TEST_DBHOST_SSH").unwrap_or_else(|_| "127.0.0.1:2224".into());
    let (host, port) = address
        .rsplit_once(':')
        .expect("COOLIFY_RS_TEST_DBHOST_SSH is host:port");
    let key = std::env::var("COOLIFY_RS_TEST_DBHOST_SSH_KEY")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.join("compat/dbhost/lab/secrets/id_ed25519"));
    let host_key = std::fs::read_to_string(key.with_file_name("host_key.pub"))
        .expect("the lab's host key: run scripts/dbhost-lab-up.sh")
        .trim()
        .to_owned();
    let agents = std::env::var("COOLIFY_RS_TEST_DBHOST_AGENTS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.join("target/dbhost-agent"));
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = dir.path().join("known_hosts");
    std::fs::write(&known_hosts, format!("[{host}]:{port} {host_key}\n")).unwrap();
    Some(Lab {
        host: host.to_owned(),
        port: port.parse().expect("the lab's port"),
        key,
        host_key,
        agents,
        known_hosts,
        _dir: dir,
    })
}

impl Lab {
    /// Runs `script` as root on the lab, past coolify-rs: what the test itself writes and reads there.
    async fn sh(&self, script: &str) -> String {
        use tokio::io::AsyncWriteExt as _;
        let mut child = tokio::process::Command::new("ssh")
            .arg("-i")
            .arg(&self.key)
            .arg("-p")
            .arg(self.port.to_string())
            .args(["-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes", "-o"])
            .arg(format!("UserKnownHostsFile={}", self.known_hosts.display()))
            .args(["-o", "StrictHostKeyChecking=yes", "-o", "LogLevel=ERROR"])
            .arg(format!("root@{}", self.host))
            .args(["bash", "-s"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(format!("set -euo pipefail\n{script}\n").as_bytes())
            .await
            .unwrap();
        drop(stdin);
        let out = child.wait_with_output().await.unwrap();
        assert!(
            out.status.success(),
            "on the lab: {script}\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// One SQL statement in the project's MySQL database, as root; tab-separated rows.
    async fn mysql(&self, sql: &str) -> String {
        self.sh(&format!(
            "docker exec -i managed-mysql mysql --defaults-extra-file=/run/mysql-clients/root.cnf -N -B shop <<'SQL'\n{sql}\nSQL"
        ))
        .await
    }

    /// One SQL statement in the project's PostgreSQL database, as the server's superuser; `|`-separated rows.
    async fn psql(&self, sql: &str) -> String {
        self.sh(&format!(
            "docker exec -i managed-postgresql psql -X -q -v ON_ERROR_STOP=1 -U postgres -d shop -At <<'SQL'\n{sql}\nSQL"
        ))
        .await
    }

    /// The server's clock, as a restore takes a point in time: `YYYY-MM-DD HH:MM:SS` in UTC.
    async fn now(&self) -> String {
        self.sh("date -u '+%Y-%m-%d %H:%M:%S'")
            .await
            .trim()
            .to_owned()
    }
}

/// coolify-rs's SSH transport, which the test can cut as a process that dies cuts its connections: every call
/// after the cut, and every read of a stream opened before it, waits forever.
struct Cuttable {
    inner: RemoteTransport,
    cut: Arc<AtomicBool>,
}

struct CutOutput {
    inner: Output,
    cut: Arc<AtomicBool>,
}

impl AsyncRead for CutOutput {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let me = self.get_mut();
        if me.cut.load(Ordering::SeqCst) {
            return std::task::Poll::Pending;
        }
        std::pin::Pin::new(&mut me.inner).poll_read(cx, buf)
    }
}

impl AsyncBufRead for CutOutput {
    fn poll_fill_buf(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<&[u8]>> {
        let me = self.get_mut();
        if me.cut.load(Ordering::SeqCst) {
            return std::task::Poll::Pending;
        }
        std::pin::Pin::new(&mut me.inner).poll_fill_buf(cx)
    }

    fn consume(self: std::pin::Pin<&mut Self>, amt: usize) {
        std::pin::Pin::new(&mut self.get_mut().inner).consume(amt);
    }
}

impl Transport for Cuttable {
    fn run<'a>(
        &'a self,
        target: &'a Target,
        script: &'a str,
        op: &'static str,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<String, TransportError>> {
        if self.cut.load(Ordering::SeqCst) {
            return Box::pin(std::future::pending());
        }
        self.inner.run(target, script, op, timeout)
    }

    fn upload<'a>(
        &'a self,
        target: &'a Target,
        local: &'a Path,
        remote: &'a str,
    ) -> BoxFuture<'a, Result<(), TransportError>> {
        if self.cut.load(Ordering::SeqCst) {
            return Box::pin(std::future::pending());
        }
        self.inner.upload(target, local, remote)
    }

    fn stream<'a>(
        &'a self,
        target: &'a Target,
        script: &'a str,
    ) -> BoxFuture<'a, Result<Output, TransportError>> {
        if self.cut.load(Ordering::SeqCst) {
            return Box::pin(std::future::pending());
        }
        let cut = self.cut.clone();
        Box::pin(async move {
            let inner = self.inner.stream(target, script).await?;
            Ok(Box::new(CutOutput { inner, cut }) as Output)
        })
    }
}

fn timing() -> Timing {
    Timing {
        read_timeout: Duration::from_secs(45),
        backoff: Duration::from_millis(500),
        max_backoff: Duration::from_secs(5),
        max_failures: 12,
        ping: Duration::from_secs(20),
        poll: Duration::from_secs(60),
    }
}

fn remote(dir: &Path) -> Remote {
    Remote::new(RemoteConfig::new(dir.to_path_buf())).unwrap()
}

fn builds(lab: &Lab) -> Result<Bundle, String> {
    Bundle::load(&lab.agents).map_err(|e| e.to_string())
}

struct Ui<'a> {
    h: &'a Harness,
    cookie: String,
    csrf: String,
}

impl Ui<'_> {
    async fn login<'a>(h: &'a Harness) -> Ui<'a> {
        let (cookie, csrf) = h.ui_login("alice@example.test").await;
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

    /// Starts a task: 202 with the task, whose id is returned.
    async fn start(&self, method: &str, path: &str, body: Option<Value>) -> String {
        let r = self.send(method, path, body).await;
        assert_eq!(r.status, 202, "{method} {path}: {}", r.body);
        r.json()["job"]["id"].as_str().unwrap().to_owned()
    }

    /// Waits until the task ends and asserts it succeeded; on failure the message carries the whole log.
    async fn succeeds(&self, server: &str, id: &str, limit: Duration) -> Value {
        let task = self.ended(server, id, limit).await;
        if task["job"]["state"] != "succeeded" {
            let log = self
                .send(
                    "GET",
                    &format!("/ui/database-hosts/{server}/jobs/{id}/log"),
                    None,
                )
                .await
                .body;
            panic!(
                "task {} failed: {:#}\n{log}",
                task["job"]["action"], task["job"]
            );
        }
        task
    }

    async fn ended(&self, server: &str, id: &str, limit: Duration) -> Value {
        let path = format!("/ui/database-hosts/{server}/jobs/{id}");
        let until = Instant::now() + limit;
        loop {
            let task = self.send("GET", &path, None).await.json();
            if matches!(task["job"]["state"].as_str(), Some("succeeded" | "failed")) {
                return task;
            }
            assert!(
                Instant::now() < until,
                "task {id} did not end within {limit:?}: {task:#}"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Waits until the host has `state`.
    async fn host_becomes(&self, server: &str, state: &str, limit: Duration) -> Value {
        let until = Instant::now() + limit;
        loop {
            let status = self
                .send("GET", &format!("/ui/database-hosts/{server}/status"), None)
                .await
                .json();
            if status["host"]["state"] == state {
                return status;
            }
            assert!(
                Instant::now() < until,
                "the host is {}, not {state}",
                status["host"]["state"]
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// The highest line number of a task's log so far.
    async fn last_line(&self, server: &str, id: &str) -> i64 {
        let mut after = 0;
        loop {
            let r = self
                .send(
                    "GET",
                    &format!("/ui/database-hosts/{server}/jobs/{id}?after={after}"),
                    None,
                )
                .await
                .json();
            let next = r["next"].as_i64().unwrap();
            if next == after {
                return after;
            }
            after = next;
        }
    }
}

const MINUTE: Duration = Duration::from_secs(60);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn coolify_rs_sets_up_and_runs_a_database_host_over_ssh() {
    let Some(lab) = lab() else { return };
    let dirs = tempfile::tempdir().unwrap();
    let first = remote(&dirs.path().join("first"));
    let cut = Arc::new(AtomicBool::new(false));
    let transport = Arc::new(Cuttable {
        inner: RemoteTransport::new(first.clone()),
        cut: cut.clone(),
    });
    let mut h = Harness::with_database_hosts_over(first, transport, builds(&lab), timing()).await;

    // The server, as an owner adds it: root's key, then the server, validated as Coolify validates any server. The
    // first connection pins its host key.
    let pem = std::fs::read_to_string(&lab.key).unwrap();
    let r = h
        .call(
            "POST",
            "/api/v1/security/keys",
            W,
            Some(json!({"name": "db-lab", "private_key": pem})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let key = r.json()["uuid"].as_str().unwrap().to_owned();
    let r = h
        .call(
            "POST",
            "/api/v1/servers",
            W,
            Some(
                json!({"name": "db-lab", "ip": lab.host, "port": lab.port, "user": "root",
                        "private_key_uuid": key, "proxy_type": "none"}),
            ),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let uuid = r.json()["uuid"].as_str().unwrap().to_owned();
    let server_id: i64 = sqlx::query_scalar("SELECT id FROM servers WHERE uuid = $1")
        .bind(&uuid)
        .fetch_one(h.tdb.db.pool())
        .await
        .unwrap();
    let r = h
        .call("POST", &format!("/api/v1/servers/{uuid}/validate"), W, None)
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let jobs = h.state.jobs.clone().unwrap();
    let until = Instant::now() + 3 * MINUTE;
    while !jobs.progress(server_id).is_some_and(|p| !p.running) {
        assert!(Instant::now() < until, "validation did not finish");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let (usable, pinned): (Option<bool>, Option<String>) =
        sqlx::query_as("SELECT is_usable, ssh_host_key FROM server_settings WHERE server_id = $1")
            .bind(server_id)
            .fetch_one(h.tdb.db.pool())
            .await
            .unwrap();
    assert_eq!(usable, Some(true), "the lab did not validate");
    assert!(
        pinned
            .as_deref()
            .unwrap_or_default()
            .contains(&lab.host_key),
        "the pinned host key is not the lab's: {pinned:?}"
    );

    let alice = Ui::login(&h).await;
    let base = format!("/ui/database-hosts/{uuid}");

    // The check installs the agent and reads the server; then the setup with both engines and backups on the server.
    let id = alice
        .start(
            "POST",
            "/ui/database-hosts/preflight",
            Some(json!({"server": uuid})),
        )
        .await;
    alice.succeeds(&uuid, &id, 3 * MINUTE).await;
    let setup = alice
        .send(
            "GET",
            &format!("/ui/database-hosts/setup?server={uuid}"),
            None,
        )
        .await;
    assert_eq!(setup.status, 200, "{}", setup.body);
    assert!(setup.json()["facts"]["cpus"].is_i64(), "{}", setup.body);
    let values = json!({
        "PUBLIC_HOST": "db.example.test",
        "MANAGED_MYSQL_ENABLED": "true",
        "MANAGED_POSTGRES_ENABLED": "true",
        "BACKUP_LOCAL_ENABLED": "true",
        "BACKUP_S3_ENABLED": "false",
        "APT_UPGRADE": "false",
        "SWAP_SIZE_MB": "0",
    });
    let r = alice
        .send(
            "POST",
            "/ui/database-hosts/check",
            Some(json!({"server": uuid, "values": values})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let id = alice
        .start(
            "POST",
            "/ui/database-hosts",
            Some(json!({"server": uuid, "values": values, "password": common::PASSWORD})),
        )
        .await;
    alice.succeeds(&uuid, &id, 30 * MINUTE).await;
    alice.host_becomes(&uuid, "ready", MINUTE).await;
    let overview = alice.send("GET", &format!("{base}/overview"), None).await;
    assert_eq!(overview.status, 200, "{}", overview.body);
    let overview = overview.json();
    assert_eq!(overview["live"], true, "{overview:#}");
    // Both servers run and answer; Redis appears once a project has one.
    let engines: Vec<(&str, &str)> = overview["data"]["engines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["engine"].as_str().unwrap(), e["health"].as_str().unwrap()))
        .collect();
    assert_eq!(
        engines,
        [("mysql", "healthy"), ("postgresql", "healthy")],
        "{overview:#}"
    );

    // A project with every engine, and the test of each of its databases.
    let project = json!({"name": "shop", "engines": ["mysql", "postgresql", "redis"]});
    let r = alice
        .send(
            "POST",
            &format!("{base}/projects/check"),
            Some(project.clone()),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let id = alice
        .start("POST", &format!("{base}/projects"), Some(project))
        .await;
    alice.succeeds(&uuid, &id, 10 * MINUTE).await;
    for engine in ["mysql", "postgresql", "redis"] {
        let id = alice
            .start(
                "POST",
                &format!("{base}/databases/shop/{engine}/test"),
                None,
            )
            .await;
        alice.succeeds(&uuid, &id, 3 * MINUTE).await;
    }
    let list = alice
        .send("GET", &format!("{base}/databases"), None)
        .await
        .json();
    assert_eq!(list["live"], true, "{list:#}");
    let mut rows: Vec<(&str, &str)> = list["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["engine"].as_str().unwrap(), r["state"].as_str().unwrap()))
        .collect();
    rows.sort_unstable();
    assert_eq!(
        rows,
        [
            ("mysql", "healthy"),
            ("postgresql", "healthy"),
            ("redis", "healthy")
        ],
        "{list:#}"
    );

    // Data, then a backup that holds it.
    lab.mysql("CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(8)); INSERT INTO t VALUES (1, 'a');")
        .await;
    lab.psql("CREATE TABLE t (id INT PRIMARY KEY, v TEXT); INSERT INTO t VALUES (1, 'a');")
        .await;
    let id = alice
        .start("POST", &format!("{base}/backups/run"), None)
        .await;
    alice.succeeds(&uuid, &id, 15 * MINUTE).await;
    let backups = alice
        .send("GET", &format!("{base}/backups"), None)
        .await
        .json();
    let repo = backups["data"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["repository"] == "server")
        .unwrap_or_else(|| panic!("no backups on the server: {backups:#}"))
        .clone();
    let run = repo["runs"][0]["run"].as_str().unwrap().to_owned();
    assert_eq!(repo["runs"][0]["status"], "complete", "{backups:#}");

    // A row after the backup, the moment to restore to, and a row after that moment. The WAL is archived past it.
    lab.mysql("INSERT INTO t VALUES (2, 'b');").await;
    lab.psql("INSERT INTO t VALUES (2, 'b');").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let moment = lab.now().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    lab.mysql("INSERT INTO t VALUES (3, 'c');").await;
    lab.psql("INSERT INTO t VALUES (3, 'c'); SELECT pg_switch_wal();")
        .await;
    let until = Instant::now() + 3 * MINUTE;
    loop {
        let pitr = alice
            .send("GET", &format!("{base}/backups/pitr"), None)
            .await
            .json();
        let reaches = pitr["data"]["postgresql"]["repos"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|w| w["to"].as_str().is_some_and(|to| to > moment.as_str()));
        if reaches {
            break;
        }
        assert!(
            Instant::now() < until,
            "the WAL archive did not reach {moment}: {pitr:#}"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    // MySQL to the moment: the backup, rolled forward through the binary log.
    let spec = json!({"item": "managed-mysql/shop", "run": run, "from": "server", "until": moment});
    restore(&alice, &uuid, &spec).await;
    assert_eq!(lab.mysql("SELECT v FROM t ORDER BY id;").await, "a\nb\n");

    // MySQL from the backup itself.
    let spec = json!({"item": "managed-mysql/shop", "run": run, "from": "server"});
    restore(&alice, &uuid, &spec).await;
    assert_eq!(lab.mysql("SELECT v FROM t ORDER BY id;").await, "a\n");

    // An export, downloaded through coolify-rs; then imported into the database again.
    let id = alice
        .start(
            "POST",
            &format!("{base}/databases/shop/mysql/export"),
            Some(json!({"database": "shop"})),
        )
        .await;
    let task = alice.succeeds(&uuid, &id, 5 * MINUTE).await;
    let file = task["job"]["result"]["file"]
        .as_str()
        .unwrap_or_else(|| panic!("the export names no file: {task:#}"))
        .to_owned();
    let dump = download(&h, &alice, &format!("{base}/exports/{file}")).await;
    assert_eq!(&dump[..2], [0x1f, 0x8b], "the export is not gzip");
    lab.mysql("INSERT INTO t VALUES (9, 'z');").await;
    let upload = upload(&h, &alice, &uuid, &file, &dump).await;
    let id = alice
        .start(
            "POST",
            &format!("{base}/databases/shop/mysql/import"),
            Some(json!({"database": "shop", "upload": upload, "confirm": "shop"})),
        )
        .await;
    alice.succeeds(&uuid, &id, 5 * MINUTE).await;
    assert_eq!(lab.mysql("SELECT v FROM t ORDER BY id;").await, "a\n");

    // A setting, saved on the server as a task.
    let change = json!({"values": {"MYSQL_TRUSTED_SOURCES": "203.0.113.0/24"}});
    let r = alice
        .send(
            "POST",
            &format!("{base}/settings/check"),
            Some(change.clone()),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let id = alice
        .start("PATCH", &format!("{base}/settings"), Some(change))
        .await;
    alice.succeeds(&uuid, &id, 10 * MINUTE).await;
    let env = lab
        .sh(&format!("cat {}", coolify_dbhost::paths::HOST_ENV))
        .await;
    assert!(
        env.contains("MYSQL_TRUSTED_SOURCES=203.0.113.0/24\n"),
        "{env}"
    );

    // An agent that an earlier coolify-rs installed: coolify-rs refuses to change the host until it updates it.
    let agent = "/usr/local/lib/coolify-dbhost/coolify-dbhost";
    lab.sh(&format!("printf 'older' >> {agent}")).await;
    coolify_dbhost_control::records::set_agent(&h.tdb.db, server_id, &"0".repeat(64))
        .await
        .unwrap();
    let list = alice.send("GET", "/ui/database-hosts", None).await.json();
    assert_eq!(list["hosts"][0]["state"], "agent_mismatch", "{list:#}");
    let id = alice
        .start("POST", &format!("{base}/agent/update"), None)
        .await;
    alice.succeeds(&uuid, &id, 5 * MINUTE).await;
    alice.host_becomes(&uuid, "ready", MINUTE).await;
    let arch = lab.sh("uname -m").await;
    let sums = std::fs::read_to_string(lab.agents.join("SHA256SUMS")).unwrap();
    let want = sums
        .lines()
        .find(|l| l.ends_with(&format!("coolify-dbhost-{}", arch.trim())))
        .and_then(|l| l.split_whitespace().next())
        .unwrap()
        .to_owned();
    let have = lab.sh(&format!("sha256sum {agent}")).await;
    assert!(
        have.starts_with(&want),
        "the server runs {have}, not {want}"
    );

    // PostgreSQL's database to the moment, and coolify-rs dies while it runs: its connections hang, nothing more
    // reaches it. A new coolify-rs on the same database follows the task again; the restore ends on the server.
    let spec = json!({"item": "managed-postgresql/shop", "until": moment});
    let check = alice
        .send(
            "POST",
            &format!("{base}/restores/check"),
            Some(spec.clone()),
        )
        .await;
    assert_eq!(check.status, 200, "{}", check.body);
    let mut start = spec.as_object().unwrap().clone();
    start.insert("confirm".into(), check.json()["confirmation"].clone());
    start.insert("password".into(), json!(common::PASSWORD));
    let id = alice
        .start(
            "POST",
            &format!("{base}/restores"),
            Some(Value::Object(start)),
        )
        .await;
    // coolify-rs stops once the server runs the restore, the moment from which the task is the server's own (the
    // server's job has the task's id). Its first lines are coolify-rs's own, written before it hands the task over.
    let state = format!(
        "{}/{}/{id}/state.json",
        coolify_dbhost::paths::STATE_DIR,
        coolify_dbhost::paths::JOBS_DIR
    );
    let until = Instant::now() + MINUTE;
    loop {
        let on_host = lab.sh(&format!("cat {state} 2>/dev/null || true")).await;
        if on_host.contains(r#""state":"running""#) {
            break;
        }
        let task = alice
            .send("GET", &format!("{base}/jobs/{id}"), None)
            .await
            .json();
        assert!(
            !matches!(task["job"]["state"].as_str(), Some("succeeded" | "failed"))
                && !on_host.contains(r#""state":"succeeded""#),
            "the restore ended before coolify-rs could be stopped: {task:#}\n{on_host}"
        );
        assert!(
            Instant::now() < until,
            "the server did not start the restore"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let seen = alice.last_line(&uuid, &id).await;
    cut.store(true, Ordering::SeqCst);
    drop(alice);

    let second = remote(&dirs.path().join("second"));
    let hosts = DbHosts::with_timing(
        h.tdb.db.clone(),
        Arc::new(RemoteTransport::new(second.clone())),
        builds(&lab),
        timing(),
    );
    h.restart(second, hosts.clone());
    assert!(hosts.reconcile().await.unwrap() >= 1, "nothing to follow");
    let alice = Ui::login(&h).await;
    let task = alice.succeeds(&uuid, &id, 15 * MINUTE).await;
    let last = alice.last_line(&uuid, &id).await;
    assert!(
        last > seen,
        "the new coolify-rs copied no line: {seen} before, {last} after: {task:#}"
    );
    assert_eq!(lab.psql("SELECT v FROM t ORDER BY id;").await, "a\nb\n");
    h.finish().await;
}

/// Reviews and starts a restore with the name the review asks for and the password, and waits for it.
async fn restore(alice: &Ui<'_>, server: &str, spec: &Value) {
    let base = format!("/ui/database-hosts/{server}");
    let r = alice
        .send(
            "POST",
            &format!("{base}/restores/check"),
            Some(spec.clone()),
        )
        .await;
    assert_eq!(r.status, 200, "{spec}: {}", r.body);
    let mut start = spec.as_object().unwrap().clone();
    start.insert("confirm".into(), r.json()["confirmation"].clone());
    start.insert("password".into(), json!(common::PASSWORD));
    let id = alice
        .start(
            "POST",
            &format!("{base}/restores"),
            Some(Value::Object(start)),
        )
        .await;
    alice.succeeds(server, &id, 10 * MINUTE).await;
}

/// A file that coolify-rs streams from the server.
async fn download(h: &Harness, ui: &Ui<'_>, path: &str) -> Vec<u8> {
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;
    let req = axum::http::Request::builder()
        .uri(path)
        .header("cookie", &ui.cookie)
        .body(axum::body::Body::empty())
        .unwrap();
    let res = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), 200, "{path}");
    res.into_body().collect().await.unwrap().to_bytes().to_vec()
}

/// Uploads a dump for an import, as the Import dialog sends it; returns the name the server gave it.
async fn upload(h: &Harness, ui: &Ui<'_>, server: &str, filename: &str, bytes: &[u8]) -> String {
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;
    const BOUNDARY: &str = "XcoolifyrsXboundaryX";
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"upload_id\"\r\n\r\n0a1b2c3d-0000-4000-8000-0000000000e2\r\n\
         --{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/ui/database-hosts/{server}/imports/uploads"))
        .header("cookie", &ui.cookie)
        .header("x-csrf-token", &ui.csrf)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(axum::body::Body::from(body))
        .unwrap();
    let res = h.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let answer = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&answer));
    let uploaded: Value = serde_json::from_slice(&answer).unwrap();
    uploaded["upload"].as_str().unwrap().to_owned()
}
