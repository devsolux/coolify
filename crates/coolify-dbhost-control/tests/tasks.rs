//! Tasks on database hosts end to end, without a server: the lab of `coolify_dbhost_control::testing` hands each
//! script to the real agent code (`coolify_dbhost_agent`), with a temporary state directory and a Zenyx Cloud 8 as
//! the host, and jobs run as soon as they start. coolify-rs's side runs against the dev Postgres.
//!
//! Covered: installing the agent with its hash checked, preflight with the host's log copied line by line,
//! a damaged upload, an unreachable server, the limit of unfinished tasks, a restart of coolify-rs while it
//! follows a task (nothing lost, nothing twice), a task the host never got, and the guards.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use coolify_db::testing::TestDb;
use coolify_dbhost::jobs::{JobState, Level, read_lines};
use coolify_dbhost::paths;
use coolify_dbhost::protocol::{Action, Request};
use coolify_dbhost_agent::host::Host as _;
use coolify_dbhost_control::records::{self, Actor, NewJob};
use coolify_dbhost_control::service::STOPPED_UNFINISHED;
use coolify_dbhost_control::service::Task;
use coolify_dbhost_control::testing::{BUILD, FakeServer, Pinned, bundle};
use coolify_dbhost_control::{DbHosts, StartError, Timing, guard, schema};

const SERVER: i64 = 7;

fn fast() -> Timing {
    Timing {
        read_timeout: Duration::from_secs(5),
        backoff: Duration::from_millis(10),
        max_backoff: Duration::from_millis(50),
        max_failures: 3,
        ping: Duration::from_millis(50),
        poll: Duration::from_millis(50),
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
        agent_line(Level::Info, "installing coolify-dbhost 1.1.0 (x86_64)"),
        agent_line(Level::Ok, "coolify-dbhost 1.1.0 installed"),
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
            agent_line(Level::Ok, "coolify-dbhost 1.1.0 is installed"),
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
        agent_line(Level::Info, "updating coolify-dbhost 1.1.0 (x86_64)")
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

fn enroll_task(values: serde_json::Value) -> Task {
    let mut task = Task::new(Action::Enroll);
    task.args.insert("values".into(), values.clone());
    task.secrets.insert(
        "ALERT_WEBHOOK_URL",
        "https://hooks.example.test/very-secret".into(),
    );
    task.summary = serde_json::json!({"values": values, "secrets": ["ALERT_WEBHOOK_URL"]});
    task
}

fn engines_off() -> serde_json::Value {
    serde_json::json!({
        "PUBLIC_HOST": "db.example.com",
        "MANAGED_MYSQL_ENABLED": "false",
        "MANAGED_POSTGRES_ENABLED": "false",
    })
}

async fn host_state(lab: &Lab) -> Option<String> {
    records::host_for_server(&lab.test.db, SERVER)
        .await
        .unwrap()
        .map(|h| h.state)
}

/// The host's state once it is `want`; the end of a task moves it just after the task's record ends.
async fn host_becomes(lab: &Lab, want: &str) -> Option<String> {
    for _ in 0..200 {
        let state = host_state(lab).await;
        if state.as_deref() == Some(want) {
            return state;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    host_state(lab).await
}

#[tokio::test]
async fn enrollment_hardens_the_server_and_makes_the_host_ready() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());

    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert!(matches!(
        host_state(&lab).await.as_deref(),
        Some("enrolling" | "ready")
    ));
    assert!(guard::is_database_host(&lab.test.db, SERVER).await.unwrap());
    let done = lab.wait_until_ended(&job.id).await;
    let lines = lab.messages(&job.id).await;
    assert_eq!(done.state, JobState::Succeeded, "{lines:#?}");
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));
    let host = records::host_for_server(&lab.test.db, SERVER)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        host.engines,
        serde_json::json!({"mysql": false, "postgresql": false})
    );

    let msgs: Vec<&str> = lines.iter().map(|l| l.2.as_str()).collect();
    // Every component this agent carries runs; MySQL, PostgreSQL and backups are off, so their components start nothing.
    assert!(
        msgs.contains(&"Component 1 of 7 · Server Check"),
        "{msgs:#?}"
    );
    assert!(
        msgs.contains(&"Component 2 of 7 · Server Hardening"),
        "{msgs:#?}"
    );
    assert!(msgs.contains(&"Component 3 of 7 · MySQL"), "{msgs:#?}");
    assert!(msgs.contains(&"Managed MySQL"), "{msgs:#?}");
    assert!(msgs.contains(&"Component 4 of 7 · PostgreSQL"), "{msgs:#?}");
    assert!(msgs.contains(&"Component 5 of 7 · Redis"), "{msgs:#?}");
    assert!(
        msgs.contains(&"none yet; add Redis to a project on the Databases page"),
        "{msgs:#?}"
    );
    assert!(msgs.contains(&"Component 6 of 7 · Backups"), "{msgs:#?}");
    assert!(
        msgs.contains(
            &"BACKUP_LOCAL_ENABLED=false and BACKUP_S3_ENABLED=false: nothing is backed up"
        ),
        "{msgs:#?}"
    );
    // Health checks and alerts: the new webhook gets its test message, never written to the log.
    assert!(msgs.contains(&"Component 7 of 7 · Monitoring"), "{msgs:#?}");
    assert!(
        msgs.contains(&"a test message was sent to the new receiver"),
        "{msgs:#?}"
    );
    assert_eq!(msgs.last(), Some(&"the database host is set up"));
    assert!(lines.iter().all(|l| !l.2.contains("very-secret")));
    assert!(!done.summary.to_string().contains("very-secret"));

    let env = server.host.content(paths::HOST_ENV).unwrap();
    assert!(env.contains("ALERT_WEBHOOK_URL=https://hooks.example.test/very-secret\n"));
    assert!(env.contains("FAIL2BAN_IGNORE_IPS=203.0.113.5\n"), "{env}");
    assert!(server.host.exists("/var/lib/coolify-dbhost/enrolled"));
    // The lockout guard saw coolify-rs connect again after the firewall and SSH changes: nothing rolled back.
    assert!(server.host.ran("sshd -t"));
    assert!(
        !server
            .host
            .exists(&coolify_dbhost_agent::lockout::rolled_back_path())
    );
    assert!(!server.host.ran("ufw --force disable"));

    let Err(StartError::Conflict(message)) = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
    else {
        panic!("a second enrollment")
    };
    assert_eq!(message, "This server is already a database host.");
    lab.test.drop_db().await;
}

#[tokio::test]
async fn a_failed_enrollment_can_start_again() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    server
        .host
        .fail("dockerd --validate", "unknown storage driver");
    let hosts = lab.hosts(&server, fast());

    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert_eq!(lab.wait_until_ended(&job.id).await.state, JobState::Failed);
    assert_eq!(host_becomes(&lab, "error").await.as_deref(), Some("error"));
    assert!(!server.host.exists("/var/lib/coolify-dbhost/enrolled"));
    // Still a database host for the guards: the server was changed.
    assert!(guard::is_database_host(&lab.test.db, SERVER).await.unwrap());

    server
        .host
        .answer("dockerd --validate", 0, "configuration OK");
    let again = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert_eq!(
        lab.wait_until_ended(&again.id).await.state,
        JobState::Succeeded
    );
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));
    lab.test.drop_db().await;
}

#[tokio::test]
async fn without_a_new_connection_the_ssh_change_rolls_back() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    server.host.reconnects.store(false, Ordering::SeqCst);
    let hosts = lab.hosts(&server, fast());

    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert_eq!(lab.wait_until_ended(&job.id).await.state, JobState::Failed);
    let lines = lab.messages(&job.id).await;
    assert!(
        lines.iter().any(|l| l.2
            == "coolify-rs could not connect again within 120 seconds after the firewall change; the previous firewall settings are back"),
        "{lines:#?}"
    );
    assert_eq!(host_becomes(&lab, "error").await.as_deref(), Some("error"));
    assert!(server.host.ran("ufw --force disable"));
    assert!(
        server
            .host
            .exists(&coolify_dbhost_agent::lockout::rolled_back_path())
    );
    lab.test.drop_db().await;
}

#[tokio::test]
async fn coolify_rs_keeps_connecting_while_a_change_of_ssh_runs() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());
    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    lab.wait_until_ended(&job.id).await;

    let pings = || {
        server
            .ops
            .lock()
            .unwrap()
            .iter()
            .filter(|op| **op == "dbhost.agent_info")
            .count()
    };
    // The stream stops after one event and stays silent until the read times out.
    *server.hang_after.lock().unwrap() = Some(1);
    let slow = lab.hosts(
        &server,
        Timing {
            read_timeout: Duration::from_millis(600),
            ..fast()
        },
    );
    let before = pings();
    let mut task = Task::new(Action::Module);
    task.args.insert("module".into(), "harden".into());
    let job = slow.start(&actor(), SERVER, task).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(pings() >= before + 3, "{} pings", pings() - before);
    assert_eq!(
        lab.wait_until_ended(&job.id).await.state,
        JobState::Succeeded
    );
    let after = pings();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(pings(), after, "the pings end with the task");

    // A preflight changes nothing on the server: no pings.
    let job = slow.start_preflight(&actor(), SERVER).await.unwrap();
    lab.wait_until_ended(&job.id).await;
    let after = pings();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(pings(), after);
    lab.test.drop_db().await;
}

#[tokio::test]
async fn settings_change_the_hosts_env_and_reads_keep_their_last_answer() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());
    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert_eq!(
        lab.wait_until_ended(&job.id).await.state,
        JobState::Succeeded
    );
    // The job's end is saved before the host becomes ready, and a failed read marks only a ready host degraded.
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));

    let mut task = Task::new(Action::SettingsSet);
    task.args.insert(
        "values".into(),
        serde_json::json!({"MYSQL_TRUSTED_SOURCES": "198.51.100.0/24"}),
    );
    let job = hosts.start(&actor(), SERVER, task).await.unwrap();
    assert_eq!(
        lab.wait_until_ended(&job.id).await.state,
        JobState::Succeeded
    );
    assert!(
        server
            .host
            .content(paths::HOST_ENV)
            .unwrap()
            .contains("MYSQL_TRUSTED_SOURCES=198.51.100.0/24\n")
    );

    let read = Request::new(coolify_dbhost_control::service::new_id(), Action::Settings);
    let live = hosts.observe(SERVER, "settings", &read).await.unwrap();
    assert!(live.live);
    assert_eq!(
        live.data["values"]["MYSQL_TRUSTED_SOURCES"],
        "198.51.100.0/24"
    );
    assert_eq!(
        live.data["values"]["ALERT_WEBHOOK_URL"],
        serde_json::json!({"set": true})
    );

    server.down.store(true, Ordering::SeqCst);
    let old = hosts.observe(SERVER, "settings", &read).await.unwrap();
    assert!(!old.live);
    assert_eq!(old.data, live.data);
    assert_eq!(
        old.error.as_deref(),
        Some("ssh: connect to host 192.0.2.10 port 22: Connection refused")
    );
    assert_eq!(host_state(&lab).await.as_deref(), Some("degraded"));
    // Nothing kept for this one: the error answers.
    let capacity = Request::new(coolify_dbhost_control::service::new_id(), Action::Capacity);
    assert!(hosts.observe(SERVER, "capacity", &capacity).await.is_err());

    server.down.store(false, Ordering::SeqCst);
    assert!(hosts.observe(SERVER, "settings", &read).await.unwrap().live);
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));
    lab.test.drop_db().await;
}

#[tokio::test]
async fn writes_need_the_agent_this_coolify_rs_ships() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());
    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    lab.wait_until_ended(&job.id).await;

    std::fs::write(server.agent_path(), b"another build").unwrap();
    let mut task = Task::new(Action::Module);
    task.args.insert("module".into(), "harden".into());
    let job = hosts.start(&actor(), SERVER, task).await.unwrap();
    assert_eq!(lab.wait_until_ended(&job.id).await.state, JobState::Failed);
    assert_eq!(
        lab.messages(&job.id).await.last().unwrap(),
        &agent_line(
            Level::Error,
            coolify_dbhost_control::service::AGENT_MISMATCH
        )
    );
    assert_eq!(
        std::fs::read(server.agent_path()).unwrap(),
        b"another build"
    );
    lab.test.drop_db().await;
}

/// A coolify-rs that ships another agent build than the one on a host: writes and reads wait for "Update Agent",
/// the page keeps what it read last, and the update makes the host ready again.
#[tokio::test]
async fn an_outdated_agent_waits_for_update_agent() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());
    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert_eq!(
        lab.wait_until_ended(&job.id).await.state,
        JobState::Succeeded
    );
    let read = Request::new(coolify_dbhost_control::service::new_id(), Action::Settings);
    let live = hosts.observe(SERVER, "settings", &read).await.unwrap();
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));

    // What a coolify-rs upgrade leaves behind: the host runs the agent the previous coolify-rs installed.
    std::fs::write(server.agent_path(), b"the previous build").unwrap();
    records::set_agent(&lab.test.db, SERVER, &"0".repeat(64))
        .await
        .unwrap();
    let mut task = Task::new(Action::Module);
    task.args.insert("module".into(), "harden".into());
    let Err(StartError::Conflict(message)) = hosts.start(&actor(), SERVER, task).await else {
        panic!("a write with an outdated agent")
    };
    assert_eq!(message, coolify_dbhost_control::service::AGENT_MISMATCH);

    let old = hosts.observe(SERVER, "settings", &read).await.unwrap();
    assert!(!old.live);
    assert_eq!(old.data, live.data);
    assert_eq!(
        old.error.as_deref(),
        Some(coolify_dbhost_control::service::AGENT_MISMATCH)
    );
    assert_eq!(host_state(&lab).await.as_deref(), Some("agent_mismatch"));
    // The agent's own information and the task views still answer, and say nothing about the build.
    let info = Request::new(coolify_dbhost_control::service::new_id(), Action::AgentInfo);
    hosts.observe(SERVER, "agent_info", &info).await.unwrap();
    assert_eq!(host_state(&lab).await.as_deref(), Some("agent_mismatch"));
    let host = records::host_for_server(&lab.test.db, SERVER)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        hosts.check_agent(host).await.unwrap().state,
        "agent_mismatch"
    );

    let update = hosts
        .start(&actor(), SERVER, Task::new(Action::AgentUpdate))
        .await
        .unwrap();
    assert!(matches!(
        host_state(&lab).await.as_deref(),
        Some("updating" | "ready")
    ));
    let Err(StartError::Conflict(_)) = hosts
        .start(&actor(), SERVER, Task::new(Action::AgentUpdate))
        .await
    else {
        panic!("a second update while one runs")
    };
    let done = lab.wait_until_ended(&update.id).await;
    let lines = lab.messages(&update.id).await;
    assert_eq!(done.state, JobState::Succeeded, "{lines:#?}");
    assert!(
        lines
            .iter()
            .any(|l| l.2.starts_with("updating coolify-dbhost")),
        "{lines:#?}"
    );
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));
    assert_eq!(std::fs::read(server.agent_path()).unwrap(), BUILD);
    let host = records::host_for_server(&lab.test.db, SERVER)
        .await
        .unwrap()
        .unwrap();
    assert!(hosts.agent_current(&host));
    assert!(hosts.observe(SERVER, "settings", &read).await.unwrap().live);
    lab.test.drop_db().await;
}

/// A recovery starts a host on a new server only, and a failed one can start again.
#[tokio::test]
async fn a_recovery_starts_on_a_new_server_and_again_after_it_failed() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());
    let recover = || {
        let mut task = Task::new(Action::Recover);
        let values = serde_json::json!({
            "BACKUP_S3_ENDPOINT": "s3.example.test",
            "BACKUP_S3_BUCKET": "backups",
            "BACKUP_S3_ACCESS_KEY_ID": "AKIAEXAMPLE",
        });
        task.args.insert("values".into(), values.clone());
        task.secrets
            .insert("BACKUP_S3_SECRET_ACCESS_KEY", "very-secret-s3".into());
        task.secrets.insert("BACKUP_KEY", "very-secret-key".into());
        task.summary = serde_json::json!({"values": values, "run": "latest"});
        task
    };

    // The fake server holds no backups: the recovery fails, and says why.
    let job = hosts.start(&actor(), SERVER, recover()).await.unwrap();
    assert!(matches!(
        host_state(&lab).await.as_deref(),
        Some("recovering" | "error")
    ));
    assert!(guard::is_database_host(&lab.test.db, SERVER).await.unwrap());
    let done = lab.wait_until_ended(&job.id).await;
    let lines = lab.messages(&job.id).await;
    assert_eq!(done.state, JobState::Failed, "{lines:#?}");
    assert_eq!(host_becomes(&lab, "error").await.as_deref(), Some("error"));
    assert!(lines.iter().all(|l| !l.2.contains("very-secret")));
    assert!(!done.summary.to_string().contains("very-secret"));

    let again = hosts.start(&actor(), SERVER, recover()).await.unwrap();
    lab.wait_until_ended(&again.id).await;
    assert_eq!(host_becomes(&lab, "error").await.as_deref(), Some("error"));

    // A host that is set up is never the target of a recovery.
    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert_eq!(
        lab.wait_until_ended(&job.id).await.state,
        JobState::Succeeded
    );
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));
    let Err(StartError::Conflict(message)) = hosts.start(&actor(), SERVER, recover()).await else {
        panic!("a recovery onto a database host")
    };
    assert_eq!(
        message,
        "This server is already a database host. Recover onto a new server."
    );
    lab.test.drop_db().await;
}

/// A removal: coolify-rs forgets the host, the databases keep running, and the agent goes only when asked.
#[tokio::test]
async fn a_removal_forgets_the_host_and_deletes_the_agent_only_when_asked() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());
    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert_eq!(
        lab.wait_until_ended(&job.id).await.state,
        JobState::Succeeded
    );
    // The job's end is saved before the host becomes ready, and only a host that is set up can be removed.
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));
    let read = Request::new(coolify_dbhost_control::service::new_id(), Action::Settings);
    hosts.observe(SERVER, "settings", &read).await.unwrap();
    let remove = |stop_timers: bool, remove_agent: bool| {
        let mut task = Task::new(Action::Remove);
        task.args.insert("stop_timers".into(), stop_timers.into());
        task.args.insert("remove_agent".into(), remove_agent.into());
        task
    };

    // The timers run the agent: it goes only with them. The host is set up as before.
    let refused = hosts
        .start(&actor(), SERVER, remove(false, true))
        .await
        .unwrap();
    assert_eq!(
        lab.wait_until_ended(&refused.id).await.state,
        JobState::Failed
    );
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));
    assert!(server.agent_path().exists());

    let job = hosts
        .start(&actor(), SERVER, remove(true, true))
        .await
        .unwrap();
    let done = lab.wait_until_ended(&job.id).await;
    assert_eq!(
        done.state,
        JobState::Succeeded,
        "{:#?}",
        lab.messages(&job.id).await
    );
    for _ in 0..200 {
        if host_state(&lab).await.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host_state(&lab).await, None);
    assert!(!guard::is_database_host(&lab.test.db, SERVER).await.unwrap());
    assert!(
        records::observation(&lab.test.db, SERVER, "settings")
            .await
            .unwrap()
            .is_none()
    );
    assert!(!server.agent_path().exists());
    let lines = lab.messages(&job.id).await;
    assert!(
        lines
            .iter()
            .any(|l| l.2 == "coolify-rs deleted the agent from the server"),
        "{lines:#?}"
    );
    assert!(server.host.ran(
        "systemctl disable --now --quiet coolify-dbhost-backup.timer coolify-dbhost-backup-verify.timer coolify-dbhost-watchdog.timer coolify-dbhost-maintenance.timer"
    ));
    // The host's own records stay: the enrollment marker, its settings and its data.
    assert!(server.host.exists(paths::HOST_ENV));
    lab.test.drop_db().await;
}

/// By default a removal leaves the timers and the agent: the host goes on backing itself up.
#[tokio::test]
async fn a_removal_keeps_the_timers_and_the_agent_by_default() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());
    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert_eq!(
        lab.wait_until_ended(&job.id).await.state,
        JobState::Succeeded
    );
    // The job's end is saved before the host becomes ready, and only a host that is set up can be removed.
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));
    let systemctl = server.host.count("systemctl");
    let job = hosts
        .start(&actor(), SERVER, Task::new(Action::Remove))
        .await
        .unwrap();
    assert_eq!(
        lab.wait_until_ended(&job.id).await.state,
        JobState::Succeeded
    );
    for _ in 0..200 {
        if host_state(&lab).await.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host_state(&lab).await, None);
    assert_eq!(std::fs::read(server.agent_path()).unwrap(), BUILD);
    assert_eq!(server.host.count("systemctl"), systemctl, "no unit changed");
    // Gone from coolify-rs, and not added again: the server itself still is a database host.
    let again = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert_eq!(
        lab.wait_until_ended(&again.id).await.state,
        JobState::Failed
    );
    assert_eq!(
        lab.messages(&again.id).await.last().unwrap().2,
        "This server is already a database host. A host removed from coolify-rs is not added again: recover its backups onto a new server instead."
    );
    lab.test.drop_db().await;
}

#[tokio::test]
async fn an_enrollment_starts_once_and_again_only_after_it_failed() {
    let lab = Lab::new().await;
    let db = &lab.test.db;
    let engines = serde_json::json!({});
    let first = records::begin_enrollment(db, "h1", SERVER, 0, Some(1), &engines)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (first.uuid.as_str(), first.state.as_str()),
        ("h1", "enrolling")
    );
    assert!(
        records::begin_enrollment(db, "h2", SERVER, 0, Some(1), &engines)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        records::move_host(db, SERVER, &["enrolling"], "error")
            .await
            .unwrap()
    );
    // Another team never takes over the host of a server.
    assert!(
        records::begin_enrollment(db, "h3", SERVER, 9, Some(1), &engines)
            .await
            .unwrap()
            .is_none()
    );
    let again = records::begin_enrollment(db, "h4", SERVER, 0, Some(2), &engines)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (again.uuid.as_str(), again.state.as_str()),
        ("h1", "enrolling")
    );
    assert!(
        !records::move_host(db, SERVER, &["ready"], "degraded")
            .await
            .unwrap()
    );
    lab.test.drop_db().await;
}

/// A restore outlives coolify-rs: the host's job goes on while coolify-rs restarts in the middle of following it,
/// and the next start copies the rest of its log once and keeps its result, the undo that "Restore Safety Copy"
/// offers.
#[tokio::test]
async fn a_restart_in_the_middle_of_a_restore_keeps_its_log_and_its_undo() {
    use coolify_dbhost::jobs::LogEntry;
    let lab = Lab::new().await;
    let first = FakeServer::new(&lab.server_root);
    let id = coolify_dbhost_control::service::new_id();
    let mut request = Request::new(id.clone(), Action::Restore);
    request
        .args
        .insert("item".into(), serde_json::json!("managed-mysql/shop"));
    records::insert(
        &lab.test.db,
        &NewJob {
            id: &id,
            server_id: SERVER,
            team_id: 0,
            user_id: Some(1),
            action: "restore",
            summary: serde_json::json!({ "item": "managed-mysql/shop" }),
        },
    )
    .await
    .unwrap();
    records::set_state(&lab.test.db, &id, JobState::Running)
        .await
        .unwrap();

    // The host's job, as its systemd unit leaves it: five lines, then the end with the undo.
    let store = first.store();
    let coolify_dbhost_agent::store::Created::New(mut status) =
        store.create(&request, chrono::Utc::now()).unwrap()
    else {
        panic!("the job existed already");
    };
    let msgs = [
        "backup 20261201T020000Z (complete, server): 9 items",
        "present state stored; undo with: coolify-dbhost restore managed-mysql/shop --run 20261203T101500Z --from server",
        "loading managed-mysql/shop",
        "shop restored: 1 table(s) and view(s)",
        "older backups are no longer a starting point for a recovery of shop to a point in time; run Back Up Now",
    ];
    for msg in msgs {
        store
            .append(
                &id,
                &LogEntry {
                    ts: chrono::Utc::now(),
                    level: Level::Info,
                    component: "restore".into(),
                    msg: msg.into(),
                    progress: None,
                },
            )
            .unwrap();
    }
    let undo = serde_json::json!({
        "undo": [{ "item": "managed-mysql/shop", "run": "20261203T101500Z", "from": "server" }]
    });
    status.state = JobState::Succeeded;
    status.exit_code = Some(0);
    status.started_at = Some(chrono::Utc::now());
    status.finished_at = Some(chrono::Utc::now());
    status.result = Some(undo.clone());
    store.save(&status).unwrap();

    // coolify-rs follows, copies three lines, and is gone.
    *first.hang_after.lock().unwrap() = Some(3);
    let before = lab.hosts(
        &first,
        Timing {
            read_timeout: Duration::from_secs(600),
            ..fast()
        },
    );
    before.ensure_following(&records::find(&lab.test.db, &id).await.unwrap().unwrap());
    for _ in 0..500 {
        if lab.messages(&id).await.len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(lab.messages(&id).await.len(), 3);
    let stopped = records::find(&lab.test.db, &id).await.unwrap().unwrap();
    assert!(!stopped.state.is_final());
    assert_eq!(stopped.result, None);
    first.down.store(true, Ordering::SeqCst);

    let second = FakeServer::new(&lab.server_root);
    let after = lab.hosts(&second, fast());
    assert_eq!(after.reconcile().await.unwrap(), 1);
    let ended = lab.wait_until_ended(&id).await;
    assert_eq!(ended.state, JobState::Succeeded);
    assert_eq!(ended.result, Some(undo));
    assert_eq!(
        lab.messages(&id).await,
        msgs.iter()
            .map(|m| (Level::Info, "restore".to_owned(), (*m).to_owned()))
            .collect::<Vec<_>>()
    );
    lab.test.drop_db().await;
}

/// An import's dump goes to the imports directory under a new id; an export streams back after the agent's answer.
#[tokio::test]
async fn an_import_uploads_its_dump_and_an_export_streams_back() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());

    let local = lab.bundle_dir.join("dump.sql");
    std::fs::write(&local, "CREATE TABLE t (id INT PRIMARY KEY);\n").unwrap();
    let upload = hosts.upload_import(SERVER, &local).await.unwrap();
    let remote = coolify_dbhost::restore::import_path(&upload).unwrap();
    assert_eq!(
        server.host.read_file(&remote).unwrap(),
        "CREATE TABLE t (id INT PRIMARY KEY);\n"
    );
    assert_eq!(
        *server.ops.lock().unwrap(),
        ["dbhost.import.prepare", "dbhost.import.upload"]
    );

    let name = "shop-mysql-20261203T101500Z.sql.gz";
    server.host.file(
        &coolify_dbhost::restore::export_path(name).unwrap(),
        "the dump's bytes",
    );
    let (size, mut out) = hosts.download_export(SERVER, name).await.unwrap();
    let mut bytes = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut out, &mut bytes)
        .await
        .unwrap();
    assert_eq!(
        (size, bytes.as_slice()),
        (16, b"the dump's bytes".as_slice())
    );

    // Only a name the agent gives is asked for; a gone one says why.
    for wrong in ["../etc/shadow", "shop.sql.gz"] {
        assert!(hosts.download_export(SERVER, wrong).await.is_err());
    }
    let gone = hosts
        .download_export(SERVER, "shop-mysql-20261101T101500Z.sql.gz")
        .await
        .err()
        .unwrap();
    assert!(gone.to_string().starts_with("The export is gone"), "{gone}");
    lab.test.drop_db().await;
}

#[tokio::test]
async fn the_poller_keeps_each_hosts_overview_fresh_and_marks_an_unreachable_one_degraded() {
    let lab = Lab::new().await;
    let server = FakeServer::new(&lab.server_root);
    let hosts = lab.hosts(&server, fast());
    let job = hosts
        .start(&actor(), SERVER, enroll_task(engines_off()))
        .await
        .unwrap();
    assert_eq!(
        lab.wait_until_ended(&job.id).await.state,
        JobState::Succeeded
    );
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));

    // One round reads the overview of every host that is set up, and keeps it.
    assert_eq!(hosts.poll_once().await.unwrap(), 1);
    let first = records::observation(&lab.test.db, SERVER, "overview")
        .await
        .unwrap()
        .expect("the overview is kept");
    let overview = first.payload.unwrap();
    assert!(overview["timers"].is_array(), "{overview}");
    assert!(overview["engines"].is_array(), "{overview}");
    assert!(overview.get("containers").is_some(), "{overview}");

    // The host cannot be reached: the poller alone moves it to degraded, and the last read stays.
    server.down.store(true, Ordering::SeqCst);
    let poller = hosts.spawn_poller();
    assert_eq!(
        host_becomes(&lab, "degraded").await.as_deref(),
        Some("degraded")
    );
    let kept = records::observation(&lab.test.db, SERVER, "overview")
        .await
        .unwrap()
        .unwrap();
    assert!(kept.payload.is_some());
    assert!(kept.error.is_some_and(|e| e.contains("Connection refused")));

    // It answers again: ready.
    server.down.store(false, Ordering::SeqCst);
    assert_eq!(host_becomes(&lab, "ready").await.as_deref(), Some("ready"));
    poller.abort();
    lab.test.drop_db().await;
}

/// A hostile host: each `job_follow` stream is the next scripted one, whatever offset coolify-rs asks for.
struct Flood {
    streams: std::sync::Mutex<Vec<String>>,
}

impl coolify_dbhost_control::transport::Transport for Flood {
    fn run<'a>(
        &'a self,
        _: &'a coolify_remote::Target,
        _: &'a str,
        _: &'static str,
        _: Duration,
    ) -> coolify_dbhost_control::transport::BoxFuture<
        'a,
        Result<String, coolify_dbhost_control::transport::TransportError>,
    > {
        Box::pin(async {
            Err(coolify_dbhost_control::transport::TransportError(
                "only follows".into(),
            ))
        })
    }

    fn upload<'a>(
        &'a self,
        _: &'a coolify_remote::Target,
        _: &'a std::path::Path,
        _: &'a str,
    ) -> coolify_dbhost_control::transport::BoxFuture<
        'a,
        Result<(), coolify_dbhost_control::transport::TransportError>,
    > {
        Box::pin(async {
            Err(coolify_dbhost_control::transport::TransportError(
                "only follows".into(),
            ))
        })
    }

    fn stream<'a>(
        &'a self,
        _: &'a coolify_remote::Target,
        _: &'a str,
    ) -> coolify_dbhost_control::transport::BoxFuture<
        'a,
        Result<
            coolify_dbhost_control::transport::Output,
            coolify_dbhost_control::transport::TransportError,
        >,
    > {
        Box::pin(async move {
            let mut streams = self.streams.lock().unwrap();
            if streams.is_empty() {
                return Err(coolify_dbhost_control::transport::TransportError(
                    "gone".into(),
                ));
            }
            let text = streams.remove(0);
            Ok(Box::new(tokio::io::BufReader::new(std::io::Cursor::new(
                text.into_bytes(),
            ))) as coolify_dbhost_control::transport::Output)
        })
    }
}

fn log_event(offset: u64, msg: &str) -> String {
    use coolify_dbhost::jobs::{FollowEvent, LogEntry, Progress};
    let event = FollowEvent::Log {
        offset,
        entry: LogEntry {
            ts: chrono::Utc::now(),
            level: Level::Info,
            component: "restore".into(),
            msg: msg.into(),
            progress: Some(Progress { done: 1, total: 2 }),
        },
    };
    format!("{}\n", serde_json::to_string(&event).unwrap())
}

#[tokio::test]
async fn a_host_that_floods_a_tasks_log_gets_a_cut_log_and_the_task_still_ends() {
    use coolify_dbhost::jobs::{FollowEvent, JobStatus, Progress};
    use coolify_dbhost_control::records::{LOG_CUT, LogLimits, MAX_LINE_BYTES};

    let lab = Lab::new().await;
    let id = coolify_dbhost_control::service::new_id();
    records::insert(
        &lab.test.db,
        &NewJob {
            id: &id,
            server_id: SERVER,
            team_id: 0,
            user_id: Some(1),
            action: "restore",
            summary: serde_json::json!({}),
        },
    )
    .await
    .unwrap();
    records::set_state(&lab.test.db, &id, JobState::Running)
        .await
        .unwrap();

    // The first stream: a line far too long with a NUL in it, then more lines than the log keeps; then it drops.
    let mut first = log_event(10, &format!("a\0b{}", "x".repeat(200_000)));
    for i in 1..80u64 {
        first.push_str(&log_event(10 + i * 10, &format!("line {i}")));
    }
    // After a reconnect: more lines, a heartbeat, a few more, and the end.
    let mut second = String::new();
    for i in 0..30u64 {
        second.push_str(&log_event(2_000 + i * 10, &format!("again {i}")));
    }
    second.push_str(&format!(
        "{}\n",
        serde_json::to_string(&FollowEvent::Heartbeat {
            state: JobState::Running
        })
        .unwrap()
    ));
    for i in 0..5u64 {
        second.push_str(&log_event(3_000 + i * 10, &format!("last {i}")));
    }
    let mut status = JobStatus::queued(id.clone(), Action::Restore, chrono::Utc::now());
    status.state = JobState::Succeeded;
    status.exit_code = Some(0);
    status.progress = Some(Progress { done: 2, total: 2 });
    second.push_str(&format!(
        "{}\n",
        serde_json::to_string(&FollowEvent::End { status }).unwrap()
    ));

    let flood = Arc::new(Flood {
        streams: std::sync::Mutex::new(vec![first, second]),
    });
    let limits = LogLimits {
        lines: 50,
        bytes: 1 << 20,
    };
    let hosts = DbHosts::with_limits(
        lab.test.db.clone(),
        flood.clone(),
        Ok(bundle(&lab.bundle_dir)),
        fast(),
        limits,
    );
    hosts.set_targets(Arc::new(Pinned));
    assert_eq!(hosts.reconcile().await.unwrap(), 1);
    let job = lab.wait_until_ended(&id).await;
    assert_eq!(job.state, JobState::Succeeded);
    assert_eq!(job.progress, Some(Progress { done: 2, total: 2 }));
    assert!(flood.streams.lock().unwrap().is_empty(), "it reconnected");

    let lines = records::lines(&lab.test.db, &id, 0, 10_000).await.unwrap();
    // The limit holds across the reconnect: 49 of the host's lines and the line that says the log was cut.
    assert_eq!(lines.len(), 50);
    assert_eq!(
        lines.iter().map(|l| l.seq).collect::<Vec<_>>(),
        (1..=50).collect::<Vec<_>>()
    );
    let cut = lines.last().unwrap();
    assert_eq!(
        (cut.level, cut.component.as_str(), cut.msg.as_str()),
        (Level::Warn, "agent", LOG_CUT)
    );
    assert_eq!(lines[48].msg, "line 48");
    assert!(
        lines
            .iter()
            .all(|l| !l.msg.starts_with("again") && !l.msg.starts_with("last"))
    );
    // Each line is clipped, and a NUL does not stop the copy.
    assert!(lines[0].msg.len() <= MAX_LINE_BYTES);
    assert!(lines[0].msg.starts_with("a\u{fffd}bxxx") && lines[0].msg.ends_with('…'));
    // Where the host's log is after the lines it no longer kept.
    assert_eq!(job.host_offset, 3_040);
    lab.test.drop_db().await;
}
