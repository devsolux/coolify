//! Tasks on database hosts end to end, without a server: the transport below hands each script to the real
//! agent code (`coolify_dbhost_agent`), with a temporary state directory and a Zenyx Cloud 8 as the host, and
//! jobs run as soon as they start. coolify-rs's side runs against the dev Postgres.
//!
//! Covered: installing the agent with its hash checked, preflight with the host's log copied line by line,
//! a damaged upload, an unreachable server, the limit of unfinished tasks, a restart of coolify-rs while it
//! follows a task (nothing lost, nothing twice), a task the host never got, and the guards.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use coolify_db::testing::TestDb;
use coolify_dbhost::jobs::{JobState, Level, read_lines};
use coolify_dbhost::paths;
use coolify_dbhost_agent::host::Host;
use coolify_dbhost_agent::rpc::Agent;
use coolify_dbhost_agent::runner::Runner;
use coolify_dbhost_agent::store::Store;
use coolify_dbhost_control::bundle::Bundle;
use coolify_dbhost_control::records::{self, Actor, NewJob};
use coolify_dbhost_control::service::STOPPED_UNFINISHED;
use coolify_dbhost_control::transport::{BoxFuture, Output, Transport, TransportError};
use coolify_dbhost_control::{DbHosts, StartError, Targets, Timing, guard, schema};
use coolify_remote::{HostKeyCheck, PrivateKey, Target};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncWriteExt as _, BufReader};

const BUILD: &[u8] = b"coolify-dbhost build for x86_64";
const SERVER: i64 = 7;

/// A Zenyx Cloud 8, as the agent reads it.
#[derive(Debug)]
struct Cloud8 {
    files: HashMap<&'static str, &'static str>,
    commands: HashMap<&'static str, &'static str>,
}

impl Cloud8 {
    fn new() -> Self {
        Self {
            files: HashMap::from([
                ("/etc/os-release", "ID=ubuntu\nVERSION_ID=\"24.04\"\n"),
                ("/proc/1/comm", "systemd\n"),
                ("/proc/meminfo", "MemTotal:        8113432 kB\n"),
            ]),
            commands: HashMap::from([
                ("uname -m", "x86_64\n"),
                ("systemd-detect-virt", "kvm\n"),
                ("nproc", "4\n"),
                ("df -BG --output=size /", " 1G-blocks\n     150G\n"),
                ("df -BG --output=avail /", " Avail\n  140G\n"),
            ]),
        }
    }
}

impl Host for Cloud8 {
    fn read_file(&self, path: &str) -> io::Result<String> {
        self.files
            .get(path)
            .map(|s| (*s).to_owned())
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
    fn output(&self, program: &str, args: &[&str]) -> io::Result<(Option<i32>, String)> {
        let key = std::iter::once(program)
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
            .join(" ");
        self.commands
            .get(key.as_str())
            .map(|out| (Some(0), (*out).to_owned()))
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
    fn has_tool(&self, _: &str) -> bool {
        true
    }
}

/// Runs a job as soon as it starts, as its systemd unit would.
struct Inline<'a> {
    store: &'a Store,
    host: &'a Cloud8,
}

impl Runner for Inline<'_> {
    fn start(&self, id: &str) -> io::Result<()> {
        coolify_dbhost_agent::job::run(self.store, self.host, id).map(|_| ())
    }
    fn alive(&self, _: &str) -> bool {
        false
    }
}

/// The server: the agent's state directory and its installed binary, reached through scripts.
struct FakeServer {
    root: PathBuf,
    host: Cloud8,
    /// Every call fails, as SSH to a server that is down does.
    down: AtomicBool,
    /// The next upload arrives changed.
    damage: AtomicBool,
    /// The next `job_follow` stream stops after this many events and then stays open, silent.
    hang_after: Mutex<Option<usize>>,
    /// The open ends of silent streams.
    hung: Mutex<Vec<tokio::io::DuplexStream>>,
    ops: Mutex<Vec<&'static str>>,
    /// Every target had its pinned host key enforced.
    enforced: AtomicBool,
}

impl FakeServer {
    fn new(root: &Path) -> Arc<Self> {
        Arc::new(Self {
            root: root.to_owned(),
            host: Cloud8::new(),
            down: AtomicBool::new(false),
            damage: AtomicBool::new(false),
            hang_after: Mutex::new(None),
            hung: Mutex::new(Vec::new()),
            ops: Mutex::new(Vec::new()),
            enforced: AtomicBool::new(true),
        })
    }

    fn agent_path(&self) -> PathBuf {
        self.root.join("agent")
    }

    fn upload_path(&self) -> PathBuf {
        self.root.join("agent.new")
    }

    fn store(&self) -> Store {
        Store::new(&self.root.join("state"))
    }

    fn check(&self, target: &Target) -> Result<(), TransportError> {
        if !matches!(target.host_key, HostKeyCheck::Pinned { enforce: true, .. }) {
            self.enforced.store(false, Ordering::SeqCst);
        }
        if self.down.load(Ordering::SeqCst) {
            return Err(TransportError(
                "ssh: connect to host 192.0.2.10 port 22: Connection refused".into(),
            ));
        }
        Ok(())
    }

    /// The heredoc's body, after checking the script is the fixed `rpc` script with only base64 inside.
    fn rpc_body(script: &str) -> String {
        let lines: Vec<&str> = script.lines().collect();
        assert_eq!(
            lines[0],
            "exec /usr/local/lib/coolify-dbhost/coolify-dbhost rpc <<'COOLIFY_DBHOST_EOF'"
        );
        assert_eq!(lines[lines.len() - 1], "COOLIFY_DBHOST_EOF");
        let body = &lines[1..lines.len() - 1];
        assert!(body.iter().all(|l| {
            l.len() <= 76
                && l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        }));
        body.join("\n")
    }

    fn rpc(&self, script: &str) -> Vec<u8> {
        let store = self.store();
        let runner = Inline {
            store: &store,
            host: &self.host,
        };
        let agent = Agent {
            store: store.clone(),
            host: &self.host,
            runner: &runner,
            exe: self.agent_path(),
        };
        let mut out = Vec::new();
        let looks = std::cell::Cell::new(0u32);
        agent
            .handle_with(&Self::rpc_body(script), &mut out, &|_| {
                looks.set(looks.get() + 1);
                assert!(looks.get() < 1000, "followed a job that never ends");
            })
            .unwrap();
        out
    }

    fn sha(path: &Path) -> Option<String> {
        std::fs::read(path)
            .ok()
            .map(|b| hex::encode(Sha256::digest(&b)))
    }
}

impl Transport for FakeServer {
    fn run<'a>(
        &'a self,
        target: &'a Target,
        script: &'a str,
        op: &'static str,
        _: Duration,
    ) -> BoxFuture<'a, Result<String, TransportError>> {
        Box::pin(async move {
            self.check(target)?;
            self.ops.lock().unwrap().push(op);
            Ok(match op {
                "dbhost.agent.probe" => match Self::sha(&self.agent_path()) {
                    Some(sum) => format!("x86_64\n{sum}  {}", paths::AGENT),
                    None => "x86_64".into(),
                },
                "dbhost.agent.prepare" => String::new(),
                "dbhost.agent.hash" => format!(
                    "{}  {}",
                    Self::sha(&self.upload_path()).unwrap_or_default(),
                    paths::AGENT_UPLOAD
                ),
                "dbhost.agent.discard" => {
                    let _ = std::fs::remove_file(self.upload_path());
                    String::new()
                }
                "dbhost.agent.activate" => {
                    std::fs::rename(self.upload_path(), self.agent_path()).unwrap();
                    String::new()
                }
                _ => String::from_utf8(self.rpc(script)).unwrap(),
            })
        })
    }

    fn upload<'a>(
        &'a self,
        target: &'a Target,
        local: &'a Path,
        remote: &'static str,
    ) -> BoxFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            self.check(target)?;
            assert_eq!(remote, paths::AGENT_UPLOAD);
            let mut bytes = std::fs::read(local).unwrap();
            if self.damage.swap(false, Ordering::SeqCst) {
                bytes.push(b'!');
            }
            std::fs::write(self.upload_path(), bytes).unwrap();
            Ok(())
        })
    }

    fn stream<'a>(
        &'a self,
        target: &'a Target,
        script: &'a str,
    ) -> BoxFuture<'a, Result<Output, TransportError>> {
        Box::pin(async move {
            self.check(target)?;
            let out = self.rpc(script);
            let hang = self.hang_after.lock().unwrap().take();
            let Some(n) = hang else {
                return Ok(Box::new(BufReader::new(io::Cursor::new(out))) as Output);
            };
            let first: Vec<u8> = out
                .split_inclusive(|b| *b == b'\n')
                .take(n)
                .flatten()
                .copied()
                .collect();
            let (mut writer, reader) = tokio::io::duplex(out.len() + 1);
            writer.write_all(&first).await.unwrap();
            self.hung.lock().unwrap().push(writer);
            Ok(Box::new(BufReader::new(reader)) as Output)
        })
    }
}

struct Pinned;

impl Targets for Pinned {
    fn target(&self, _: i64) -> BoxFuture<'_, Result<Target, String>> {
        Box::pin(async {
            Ok(Target {
                server_uuid: "dbhost-lab".into(),
                host: "192.0.2.10".into(),
                port: 22,
                user: "root".into(),
                key: PrivateKey::new("key", String::new()),
                connection_timeout: None,
                cloudflare_tunnel: false,
                force_disabled: false,
                host_key: HostKeyCheck::Pinned {
                    keys: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA".into(),
                    enforce: false,
                },
            })
        })
    }
}

fn bundle(dir: &Path) -> Bundle {
    std::fs::write(dir.join("coolify-dbhost-x86_64"), BUILD).unwrap();
    std::fs::write(
        dir.join("SHA256SUMS"),
        format!(
            "{}  coolify-dbhost-x86_64\n",
            hex::encode(Sha256::digest(BUILD))
        ),
    )
    .unwrap();
    Bundle::load(dir).unwrap()
}

fn fast() -> Timing {
    Timing {
        read_timeout: Duration::from_secs(5),
        backoff: Duration::from_millis(10),
        max_backoff: Duration::from_millis(50),
        max_failures: 3,
    }
}

fn actor() -> Actor {
    Actor {
        team_id: 0,
        user_id: Some(1),
        ip: Some("203.0.113.5".into()),
        user_agent: Some("test".into()),
    }
}

struct Lab {
    test: TestDb,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
    server_root: PathBuf,
    bundle_dir: PathBuf,
}

impl Lab {
    async fn new() -> Self {
        let test = TestDb::new("").await;
        schema::migrate(&test.db).await.unwrap();
        let (server, builds) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        Self {
            test,
            server_root: server.path().to_owned(),
            bundle_dir: builds.path().to_owned(),
            _dirs: (server, builds),
        }
    }

    fn hosts(&self, server: &Arc<FakeServer>, timing: Timing) -> DbHosts {
        let hosts = DbHosts::with_timing(
            self.test.db.clone(),
            server.clone(),
            Ok(bundle(&self.bundle_dir)),
            timing,
        );
        hosts.set_targets(Arc::new(Pinned));
        hosts
    }

    async fn messages(&self, id: &str) -> Vec<(Level, String, String)> {
        records::lines(&self.test.db, id, 0, 10_000)
            .await
            .unwrap()
            .into_iter()
            .map(|l| (l.level, l.component, l.msg))
            .collect()
    }

    async fn wait_until_ended(&self, id: &str) -> records::Job {
        for _ in 0..500 {
            let job = records::find(&self.test.db, id).await.unwrap().unwrap();
            if job.state.is_final() {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("task {id} did not end")
    }
}

/// The host's log of a job, as `(level, component, msg)`.
fn host_log(server: &FakeServer, id: &str) -> Vec<(Level, String, String)> {
    read_lines(&server.store().log(id).unwrap(), 0)
        .0
        .into_iter()
        .map(|e| (e.level, e.component, e.msg))
        .collect()
}

fn agent_line(level: Level, msg: &str) -> (Level, String, String) {
    (level, "agent".into(), msg.into())
}

#[tokio::test]
async fn preflight_installs_the_agent_and_copies_the_hosts_log() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());

    let job = hosts.start_preflight(&actor(), SERVER).await.unwrap();
    assert_eq!(
        (job.action.as_str(), job.state),
        ("preflight", JobState::Queued)
    );
    let done = lab.wait_until_ended(&job.id).await;
    assert_eq!(done.state, JobState::Succeeded);
    assert!(done.started_at.is_some() && done.finished_at.is_some());

    let lines = lab.messages(&job.id).await;
    let host = host_log(&server, &job.id);
    let mut expected = vec![
        agent_line(Level::Step, "Agent"),
        agent_line(Level::Info, "installing coolify-dbhost 1.0.0 (x86_64)"),
        agent_line(Level::Ok, "coolify-dbhost 1.0.0 installed"),
    ];
    expected.extend(host.clone());
    assert_eq!(lines, expected);
    assert_eq!(
        host[0],
        (Level::Step, "preflight".into(), "Operating system".into())
    );
    assert!(
        host.last()
            .unwrap()
            .2
            .starts_with("the server meets the requirements")
    );

    assert_eq!(std::fs::read(server.agent_path()).unwrap(), BUILD);
    assert!(!server.upload_path().exists());
    assert!(server.enforced.load(Ordering::SeqCst));
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM coolify_rs_dbhosts.audit WHERE action = 'preflight' AND target = $1 \
         AND ip = '203.0.113.5'",
    )
    .bind(&job.id)
    .fetch_one(lab.test.db.pool())
    .await
    .unwrap();
    assert_eq!(audited, 1);

    // The agent is current now: the next preflight installs nothing.
    server.ops.lock().unwrap().clear();
    let again = hosts.start_preflight(&actor(), SERVER).await.unwrap();
    assert_eq!(
        lab.wait_until_ended(&again.id).await.state,
        JobState::Succeeded
    );
    assert_eq!(
        lab.messages(&again.id).await[..2],
        [
            agent_line(Level::Step, "Agent"),
            agent_line(Level::Ok, "coolify-dbhost 1.0.0 is installed"),
        ]
    );
    assert!(!server.ops.lock().unwrap().contains(&"dbhost.agent.prepare"));

    let (list, total) = records::list(&lab.test.db, SERVER, 1, 20).await.unwrap();
    assert_eq!(total, 2);
    assert_eq!(list[0].id, again.id);
    lab.test.drop_db().await;
}

#[tokio::test]
async fn a_damaged_upload_replaces_nothing() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    std::fs::write(server.agent_path(), b"an older agent").unwrap();
    server.damage.store(true, Ordering::SeqCst);
    let hosts = lab.hosts(&server, fast());

    let job = hosts.start_preflight(&actor(), SERVER).await.unwrap();
    assert_eq!(lab.wait_until_ended(&job.id).await.state, JobState::Failed);
    let lines = lab.messages(&job.id).await;
    assert_eq!(
        lines[1],
        agent_line(Level::Info, "updating coolify-dbhost 1.0.0 (x86_64)")
    );
    assert_eq!(
        lines.last().unwrap(),
        &agent_line(
            Level::Error,
            "The agent arrived damaged: its SHA-256 on the server differs from the build. Nothing was replaced."
        )
    );
    assert_eq!(
        std::fs::read(server.agent_path()).unwrap(),
        b"an older agent"
    );
    assert!(!server.upload_path().exists());
    lab.test.drop_db().await;
}

#[tokio::test]
async fn an_unreachable_server_fails_the_task_with_what_ssh_said() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    server.down.store(true, Ordering::SeqCst);
    let hosts = lab.hosts(&server, fast());

    let job = hosts.start_preflight(&actor(), SERVER).await.unwrap();
    assert_eq!(lab.wait_until_ended(&job.id).await.state, JobState::Failed);
    assert_eq!(
        lab.messages(&job.id).await.last().unwrap(),
        &agent_line(
            Level::Error,
            "ssh: connect to host 192.0.2.10 port 22: Connection refused"
        )
    );
    lab.test.drop_db().await;
}

/// A restart loses nothing: coolify-rs stops in the middle of following a task, and the next start picks the task up
/// where the record ends, with every line once.
#[tokio::test]
async fn a_restart_while_following_loses_nothing() {
    let lab = Lab::new().await;
    let first = FakeServer::new(&lab.server_root);
    *first.hang_after.lock().unwrap() = Some(3);
    let before = lab.hosts(
        &first,
        Timing {
            read_timeout: Duration::from_secs(600),
            ..fast()
        },
    );

    let job = before.start_preflight(&actor(), SERVER).await.unwrap();
    // The agent's three lines, then three of the host's; then the stream goes silent.
    for _ in 0..500 {
        if lab.messages(&job.id).await.len() == 6 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(lab.messages(&job.id).await.len(), 6);
    let stopped = records::find(&lab.test.db, &job.id).await.unwrap().unwrap();
    assert!(!stopped.state.is_final());
    assert!(stopped.host_offset > 0);
    // coolify-rs is gone: its connections are dead, and it never writes again.
    first.down.store(true, Ordering::SeqCst);

    let second = FakeServer::new(&lab.server_root);
    let after = lab.hosts(&second, fast());
    assert_eq!(after.reconcile().await.unwrap(), 1);
    assert_eq!(
        lab.wait_until_ended(&job.id).await.state,
        JobState::Succeeded
    );

    let lines = records::lines(&lab.test.db, &job.id, 0, 10_000)
        .await
        .unwrap();
    assert_eq!(
        lines.iter().map(|l| l.seq).collect::<Vec<_>>(),
        (1..=lines.len() as i32).collect::<Vec<_>>()
    );
    let host = host_log(&second, &job.id);
    assert_eq!(lines.len(), 3 + host.len());
    assert_eq!(
        lines[3..]
            .iter()
            .map(|l| (l.level, l.component.clone(), l.msg.clone()))
            .collect::<Vec<_>>(),
        host
    );
    lab.test.drop_db().await;
}

#[tokio::test]
async fn a_task_the_host_never_got_ended_with_coolify_rs() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let id = coolify_dbhost_control::service::new_id();
    records::insert(
        &lab.test.db,
        &NewJob {
            id: &id,
            server_id: SERVER,
            team_id: 0,
            user_id: Some(1),
            action: "preflight",
            summary: serde_json::json!({}),
        },
    )
    .await
    .unwrap();
    records::set_state(&lab.test.db, &id, JobState::Running)
        .await
        .unwrap();

    let hosts = lab.hosts(&server, fast());
    assert_eq!(hosts.reconcile().await.unwrap(), 1);
    assert_eq!(lab.wait_until_ended(&id).await.state, JobState::Failed);
    assert_eq!(
        lab.messages(&id).await,
        [agent_line(Level::Error, STOPPED_UNFINISHED)]
    );
    lab.test.drop_db().await;
}

#[tokio::test]
async fn a_server_has_at_most_ten_unfinished_tasks_and_needs_agent_builds() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    for _ in 0..10 {
        records::insert(
            &lab.test.db,
            &NewJob {
                id: &coolify_dbhost_control::service::new_id(),
                server_id: SERVER,
                team_id: 0,
                user_id: None,
                action: "preflight",
                summary: serde_json::json!({}),
            },
        )
        .await
        .unwrap();
    }
    let hosts = lab.hosts(&server, fast());
    assert!(matches!(
        hosts.start_preflight(&actor(), SERVER).await,
        Err(StartError::Busy)
    ));

    let without = DbHosts::new(
        lab.test.db.clone(),
        server.clone(),
        Err("no SHA256SUMS".into()),
    );
    without.set_targets(Arc::new(Pinned));
    let Err(StartError::Unavailable(message)) = without.start_preflight(&actor(), 8).await else {
        panic!("a task without agent builds")
    };
    assert_eq!(
        message,
        "This coolify-rs has no agent builds to install (no SHA256SUMS)."
    );
    assert_eq!(records::list(&lab.test.db, 8, 1, 20).await.unwrap().1, 0);
    lab.test.drop_db().await;
}

#[tokio::test]
async fn guards_hold_with_or_without_the_schema() {
    let test = TestDb::new("").await;
    let db = &test.db;
    assert!(!schema::exists(db).await.unwrap());
    assert!(!guard::is_database_host(db, SERVER).await.unwrap());
    assert!(guard::database_host_ids(db).await.unwrap().is_empty());
    assert_eq!(guard::host_count(db).await.unwrap(), 0);

    schema::migrate(db).await.unwrap();
    // Twice: the schema is created with IF NOT EXISTS, and nothing else.
    schema::migrate(db).await.unwrap();
    sqlx::query(
        "INSERT INTO coolify_rs_dbhosts.hosts (uuid, server_id, team_id, state) \
         VALUES ('h1', $1, 0, 'enrolling')",
    )
    .bind(SERVER)
    .execute(db.pool())
    .await
    .unwrap();
    assert!(guard::is_database_host(db, SERVER).await.unwrap());
    assert!(!guard::is_database_host(db, SERVER + 1).await.unwrap());
    assert_eq!(
        guard::database_host_ids(db).await.unwrap(),
        [SERVER].into_iter().collect()
    );
    assert_eq!(guard::host_count(db).await.unwrap(), 1);
    test.drop_db().await;
}
