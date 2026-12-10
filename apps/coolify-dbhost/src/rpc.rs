//! `coolify-dbhost rpc`: one request from the heredoc, one answer on stdout (ADR 0016, section 5).
//!
//! Reads answer at once, writes start a job and answer with it, and `job_follow` streams events until the
//! job ends. The request was already checked by coolify-rs; every field is checked here again.

use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::Utc;
use coolify_dbhost::jobs::{
    FollowEvent, HEARTBEAT_SECS, JobChunk, JobState, JobStatus, read_entries,
};
use coolify_dbhost::protocol::{Action, AgentError, Answer, ErrorCode, Kind, Request};
use coolify_dbhost::{PROTOCOL, VERSION};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use crate::host::Host;
use crate::log::{JobLog, Sink as _};
use crate::runner::Runner;
use crate::store::{Created, Store};

/// How often `job_follow` looks for new lines.
const POLL: Duration = Duration::from_millis(500);

pub struct Agent<'a> {
    pub store: Store,
    pub host: &'a dyn Host,
    pub runner: &'a dyn Runner,
    /// The running binary, for its hash.
    pub exe: PathBuf,
    /// `SSH_CONNECTION` of this request's connection: coolify-rs's address, for the lockout guard.
    pub ssh_connection: Option<String>,
}

impl std::fmt::Debug for Agent<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent").field("store", &self.store).finish()
    }
}

fn write_line(out: &mut dyn Write, value: &impl serde::Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *out, value).map_err(io::Error::other)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn io_failed(e: &io::Error) -> AgentError {
    AgentError::failed(format!("The agent could not read its state: {e}."))
}

fn not_found() -> AgentError {
    AgentError::new(ErrorCode::NotFound, "There is no such job.")
}

impl Agent<'_> {
    /// Answers the request in `input`, the heredoc's body.
    pub fn handle(&self, input: &str, out: &mut dyn Write) -> io::Result<()> {
        self.handle_with(input, out, &|d| std::thread::sleep(d))
    }

    /// [`Agent::handle`] with the pause between two looks at a followed job.
    pub fn handle_with(
        &self,
        input: &str,
        out: &mut dyn Write,
        pause: &dyn Fn(Duration),
    ) -> io::Result<()> {
        let request = match Request::decode(input) {
            Ok(r) => r,
            Err(e) => return write_line(out, &Answer::error(e)),
        };
        let answer = match request.action.kind() {
            Kind::Read => self.read(&request),
            Kind::Write => self.write(&request),
            Kind::Stream => return self.follow(&request, out, pause),
            Kind::Download => return self.download(&request, out),
        };
        write_line(
            out,
            &match answer {
                Ok(a) => a,
                Err(e) => Answer::error(e),
            },
        )
    }

    fn read(&self, r: &Request) -> Result<Answer, AgentError> {
        match r.action {
            Action::AgentInfo => {
                let bytes = std::fs::read(&self.exe).map_err(|e| io_failed(&e))?;
                let arch = self
                    .host
                    .output("uname", &["-m"])
                    .map(|(_, out)| out.trim().to_owned())
                    .unwrap_or_default();
                Ok(Answer::data(json!({
                    "version": VERSION,
                    "protocol": PROTOCOL,
                    "sha256": hex::encode(Sha256::digest(&bytes)),
                    "arch": arch,
                    "client": self.client().map(|ip| ip.to_string()),
                    "available": crate::ops::AVAILABLE,
                    "enrolled": crate::ops::enrolled(self.host),
                })))
            }
            Action::JobStatus => {
                let id = r.job_arg()?;
                let offset = r.u64_arg("offset")?.unwrap_or(0);
                let status = self.current(id)?.ok_or_else(not_found)?;
                let log = self.store.log(id).map_err(|e| io_failed(&e))?;
                let (entries, next_offset) = read_entries(&log, offset);
                let chunk = JobChunk {
                    status,
                    lines: entries.into_iter().map(|(_, e)| e).collect(),
                    next_offset,
                };
                Ok(Answer::data(
                    serde_json::to_value(chunk).map_err(|e| AgentError::failed(e.to_string()))?,
                ))
            }
            Action::JobList => {
                let mut jobs = Vec::new();
                for status in self.store.list(Utc::now()).map_err(|e| io_failed(&e))? {
                    jobs.push(self.reap(status));
                }
                Ok(Answer::data(json!({ "jobs": jobs })))
            }
            Action::Settings => crate::ops::read_settings(self.host).map(Answer::data),
            Action::SettingsCheck => {
                crate::ops::check_settings(self.host, r, self.client()).map(Answer::data)
            }
            Action::Capacity => crate::ops::read_capacity(self.host).map(Answer::data),
            Action::Firewall => crate::ops::read_firewall(self.host).map(Answer::data),
            Action::Overview => crate::ops::read_overview(self.host).map(Answer::data),
            Action::Ca => crate::ops::read_ca(self.host).map(Answer::data),
            Action::Databases => crate::ops::read_databases(self.host, r).map(Answer::data),
            Action::DatabaseShow => crate::ops::read_database_show(self.host, r).map(Answer::data),
            Action::Backups => crate::ops::read_backups(self.host).map(Answer::data),
            Action::BackupShow => crate::ops::read_backup_show(self.host, r).map(Answer::data),
            Action::Pitr => crate::ops::read_pitr(self.host).map(Answer::data),
            Action::Watchdog => Ok(Answer::data(crate::watchdog::report(self.host))),
            Action::RecoverRuns => {
                let input = crate::recover::input(self.host, r, self.client())?;
                crate::recover::runs(self.host, &crate::log::Quiet, &input).map(Answer::data)
            }
            other => Err(AgentError::failed(format!(
                "{} is not a read.",
                other.as_str()
            ))),
        }
    }

    /// `export_read`: one answer line with the file's size, then its bytes. Only a name that `database_export` gives is
    /// served, from the exports directory; nothing else on the server can be read this way.
    fn download(&self, r: &Request, out: &mut dyn Write) -> io::Result<()> {
        let opened = (|| {
            if r.action != Action::ExportRead {
                return Err(AgentError::failed(format!(
                    "{} is not a download.",
                    r.action.as_str()
                )));
            }
            let file = r.str_arg("file")?;
            let path = coolify_dbhost::restore::export_path(file).ok_or_else(|| {
                AgentError::invalid("file", "That is not an export of this server.")
            })?;
            match self.host.open_file(&path) {
                Ok((size, reader)) => Ok((file.to_owned(), size, reader)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Err(AgentError::new(
                    ErrorCode::NotFound,
                    "The export is gone from the server: the maintenance window removes exports after 7 days.",
                )),
                Err(e) => Err(io_failed(&e)),
            }
        })();
        match opened {
            Err(e) => write_line(out, &Answer::error(e)),
            Ok((file, size, mut reader)) => {
                write_line(out, &Answer::data(json!({"file": file, "size": size})))?;
                io::copy(&mut reader, out)?;
                out.flush()
            }
        }
    }

    fn client(&self) -> Option<std::net::IpAddr> {
        crate::ops::client(self.ssh_connection.as_deref())
    }

    fn write(&self, r: &Request) -> Result<Answer, AgentError> {
        // A request sent again finds its job; only a new one is checked.
        if self
            .store
            .status(&r.id)
            .map_err(|e| io_failed(&e))?
            .is_none()
        {
            crate::ops::precheck(self.host, r, self.client())?;
        }
        // The job runs under systemd, without this connection's environment: it gets the address here, and
        // whatever the request said about it is replaced.
        let mut r = r.clone();
        r.args.insert(
            crate::job::SSH_CONNECTION_ARG.to_owned(),
            self.ssh_connection
                .clone()
                .map_or(serde_json::Value::Null, serde_json::Value::String),
        );
        let r = &r;
        match self.store.create(r, Utc::now()) {
            Ok(Created::Existing(status)) => Ok(Answer::job(self.reap(status).as_ref())),
            Ok(Created::New(mut status)) => {
                if let Err(e) = self.runner.start(&r.id) {
                    let log = JobLog::new(&self.store, &r.id, "agent");
                    let _ = log.error(&format!("The job could not start: {e}"));
                    status.state = JobState::Failed;
                    status.finished_at = Some(Utc::now());
                    self.store.save(&status).map_err(|e| io_failed(&e))?;
                }
                Ok(Answer::job(status.as_ref()))
            }
            Err(e) => Err(io_failed(&e)),
        }
    }

    /// The job's state, with a job whose process died marked failed.
    fn current(&self, id: &str) -> Result<Option<JobStatus>, AgentError> {
        let status = self.store.status(id).map_err(|e| io_failed(&e))?;
        Ok(status.map(|s| self.reap(s)))
    }

    /// A job that started and whose process is gone without recording an end failed: its unit was killed,
    /// or the server restarted under it.
    fn reap(&self, status: JobStatus) -> JobStatus {
        if !matches!(status.state, JobState::Running | JobState::Waiting)
            || self.runner.alive(&status.id)
        {
            return status;
        }
        // It may have ended between the two reads.
        match self.store.status(&status.id) {
            Ok(Some(now)) if now.state.is_final() => return now,
            _ => {}
        }
        let mut failed = status;
        let log = JobLog::new(&self.store, &failed.id, "agent");
        let _ = log.error("The job stopped without finishing.");
        failed.state = JobState::Failed;
        failed.finished_at = Some(Utc::now());
        let _ = self.store.save(&failed);
        failed
    }

    fn follow(&self, r: &Request, out: &mut dyn Write, pause: &dyn Fn(Duration)) -> io::Result<()> {
        let (id, mut offset) = match r.job_arg().and_then(|id| Ok((id, r.u64_arg("offset")?))) {
            Ok((id, offset)) => (id, offset.unwrap_or(0)),
            Err(e) => return write_line(out, &Answer::error(e)),
        };
        let mut quiet_since = Instant::now();
        let mut reported: Option<JobState> = None;
        loop {
            // The state first: a job writes its last line before its final state, so a final state read here
            // means the log read next is complete.
            let status = match self.current(id) {
                Ok(Some(s)) => s,
                Ok(None) => return write_line(out, &Answer::error(not_found())),
                Err(e) => return write_line(out, &Answer::error(e)),
            };
            let log = self.store.log(id)?;
            let (entries, next) = read_entries(&log, offset);
            let wrote = !entries.is_empty();
            for (end, entry) in entries {
                write_line(out, &FollowEvent::Log { offset: end, entry })?;
            }
            offset = next;
            if status.state.is_final() && next as usize >= log.len() {
                return write_line(out, &FollowEvent::End { status });
            }
            if reported != Some(status.state) {
                // Every change of state is reported at once, also while lines keep coming.
                write_line(
                    out,
                    &FollowEvent::Heartbeat {
                        state: status.state,
                    },
                )?;
                reported = Some(status.state);
                quiet_since = Instant::now();
            } else if wrote {
                quiet_since = Instant::now();
            } else if quiet_since.elapsed() >= Duration::from_secs(HEARTBEAT_SECS) {
                write_line(
                    out,
                    &FollowEvent::Heartbeat {
                        state: status.state,
                    },
                )?;
                quiet_since = Instant::now();
            }
            pause(POLL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preflight::tests::cloud8;
    use base64::Engine as _;
    use coolify_dbhost::jobs::{JobChunk, Level};
    use coolify_dbhost::protocol::Reply;
    use std::cell::{Cell, RefCell};

    const ID: &str = "0b9e3c1a-5d2f-4e8a-9c7b-1f2e3d4c5b6a";
    const JOB: &str = "2c9e3c1a-5d2f-4e8a-9c7b-1f2e3d4c5b6a";

    /// Records starts; the test runs the job itself.
    #[derive(Default)]
    struct Recorder {
        started: RefCell<Vec<String>>,
        fail: bool,
        alive: Cell<bool>,
    }

    impl Runner for Recorder {
        fn start(&self, id: &str) -> io::Result<()> {
            self.started.borrow_mut().push(id.to_owned());
            if self.fail {
                Err(io::Error::other("Failed to connect to bus"))
            } else {
                Ok(())
            }
        }
        fn alive(&self, _: &str) -> bool {
            self.alive.get()
        }
    }

    fn body(request: &Request) -> String {
        let script = request.script().unwrap();
        let lines: Vec<&str> = script.lines().collect();
        lines[1..lines.len() - 1].join("\n")
    }

    fn call(agent: &Agent<'_>, request: &Request) -> Result<Reply, AgentError> {
        let mut out = Vec::new();
        agent.handle(&body(request), &mut out).unwrap();
        Answer::parse(&String::from_utf8(out).unwrap())
    }

    fn agent<'a>(root: &std::path::Path, host: &'a dyn Host, runner: &'a dyn Runner) -> Agent<'a> {
        let exe = root.join("agent-binary");
        std::fs::write(&exe, b"agent").unwrap();
        Agent {
            store: Store::new(root),
            host,
            runner,
            exe,
            ssh_connection: Some("203.0.113.5 50123 192.0.2.10 22".to_owned()),
        }
    }

    #[test]
    fn agent_info_reports_the_build() {
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (cloud8(), Recorder::default());
        let a = agent(root.path(), &host, &runner);
        let Reply::Data(info) = call(&a, &Request::new(ID, Action::AgentInfo)).unwrap() else {
            panic!("data")
        };
        assert_eq!(info["protocol"], PROTOCOL);
        assert_eq!(info["version"], "1.2.0");
        assert_eq!(info["arch"], "x86_64");
        assert_eq!(info["sha256"], hex::encode(Sha256::digest(b"agent")));
    }

    #[test]
    fn a_write_starts_one_job_and_its_log_can_be_read_and_followed() {
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (cloud8(), Recorder::default());
        let a = agent(root.path(), &host, &runner);

        let request = Request::new(JOB, Action::Preflight);
        let Reply::Job(job) = call(&a, &request).unwrap() else {
            panic!("job")
        };
        assert_eq!((job.id.as_str(), job.state), (JOB, JobState::Queued));
        // Sent again, as a retried SSH call would: the same job, not a second one.
        assert!(matches!(call(&a, &request).unwrap(), Reply::Job(j) if j.id == JOB));
        assert_eq!(*runner.started.borrow(), [JOB]);

        // What the unit runs.
        assert_eq!(
            crate::job::run(&a.store, &host, JOB).unwrap(),
            JobState::Succeeded
        );

        let status = Request::new(ID, Action::JobStatus).arg("id", JOB);
        let Reply::Data(data) = call(&a, &status).unwrap() else {
            panic!("data")
        };
        let chunk: JobChunk = serde_json::from_value(data).unwrap();
        assert_eq!(chunk.status.state, JobState::Succeeded);
        assert_eq!(chunk.lines[0].level, Level::Step);
        assert_eq!(chunk.lines[0].msg, "Operating system");
        assert!(chunk.lines.iter().any(|l| l.msg == "systemd is PID 1"));
        let last = chunk.lines.last().unwrap();
        assert_eq!(last.level, Level::Ok);
        assert!(last.msg.starts_with("the server meets the requirements"));

        let follow = Request::new(ID, Action::JobFollow)
            .arg("id", JOB)
            .arg("offset", 0);
        let mut out = Vec::new();
        a.handle_with(&body(&follow), &mut out, &|_| {}).unwrap();
        let events: Vec<FollowEvent> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(events.len(), chunk.lines.len() + 1);
        assert!(
            matches!(events.last(), Some(FollowEvent::End { status }) if status.state == JobState::Succeeded)
        );
        let Some(FollowEvent::Log { offset, .. }) = events.get(events.len() - 2) else {
            panic!("log")
        };
        assert_eq!(*offset, chunk.next_offset);

        let Reply::Data(list) = call(&a, &Request::new(ID, Action::JobList)).unwrap() else {
            panic!("data")
        };
        assert_eq!(list["jobs"][0]["id"], JOB);
    }

    #[test]
    fn a_job_that_cannot_start_or_dies_is_failed() {
        let root = tempfile::tempdir().unwrap();
        let host = cloud8();
        let runner = Recorder {
            fail: true,
            ..Recorder::default()
        };
        let a = agent(root.path(), &host, &runner);
        call(&a, &Request::new(JOB, Action::Preflight)).unwrap();
        let chunk: JobChunk = match call(&a, &Request::new(ID, Action::JobStatus).arg("id", JOB)) {
            Ok(Reply::Data(d)) => serde_json::from_value(d).unwrap(),
            other => panic!("{other:?}"),
        };
        assert_eq!(chunk.status.state, JobState::Failed);
        assert_eq!(
            chunk.lines[0].msg,
            "The job could not start: Failed to connect to bus"
        );

        // Started, then its unit vanished without an end.
        let root = tempfile::tempdir().unwrap();
        let runner = Recorder::default();
        let a = agent(root.path(), &host, &runner);
        call(&a, &Request::new(JOB, Action::Preflight)).unwrap();
        let mut status = a.store.status(JOB).unwrap().unwrap();
        status.state = JobState::Running;
        a.store.save(&status).unwrap();
        let chunk: JobChunk = match call(&a, &Request::new(ID, Action::JobStatus).arg("id", JOB)) {
            Ok(Reply::Data(d)) => serde_json::from_value(d).unwrap(),
            other => panic!("{other:?}"),
        };
        assert_eq!(chunk.status.state, JobState::Failed);
        assert_eq!(chunk.lines[0].msg, "The job stopped without finishing.");
    }

    #[test]
    fn unknown_jobs_and_bad_requests_are_refused_without_a_job() {
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (cloud8(), Recorder::default());
        let a = agent(root.path(), &host, &runner);
        let e = call(&a, &Request::new(ID, Action::JobStatus).arg("id", JOB)).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        let e = call(&a, &Request::new(ID, Action::JobStatus).arg("id", "../x")).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("id"));

        let mut out = Vec::new();
        a.handle(
            &base64::engine::general_purpose::STANDARD.encode(r#"{"protocol":"x"}"#),
            &mut out,
        )
        .unwrap();
        assert!(Answer::parse(&String::from_utf8(out).unwrap()).is_err());
        assert!(runner.started.borrow().is_empty());
    }

    fn enrolled_cloud8() -> crate::testing::Fake {
        let host = cloud8();
        host.file(
            coolify_dbhost::paths::HOST_ENV,
            "PUBLIC_HOST=db.example.com\nMANAGED_MYSQL_ENABLED=false\nMANAGED_POSTGRES_ENABLED=false\nMYSQL_TRUSTED_SOURCES=198.51.100.7\n",
        );
        host.file(
            "/etc/systemd/system/coolify-dbhost-firewall.service",
            "[Unit]\n",
        );
        host.answer("iptables -w 30 -D DOCKER-USER", 1, "");
        host
    }

    #[test]
    fn settings_check_answers_problems_or_the_plan() {
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (cloud8(), Recorder::default());
        let a = agent(root.path(), &host, &runner);
        let check = |values: serde_json::Value| {
            let r = Request::new(ID, Action::SettingsCheck)
                .arg("mode", "enroll")
                .arg("values", values);
            match call(&a, &r).unwrap() {
                Reply::Data(d) => d,
                Reply::Job(_) => panic!("a read"),
            }
        };
        let off = json!({"MANAGED_MYSQL_ENABLED": "false", "MANAGED_POSTGRES_ENABLED": "false"});
        let d = check(off.clone());
        assert_eq!(d["ok"], true, "{d}");
        assert_eq!(d["capacity"]["plan"]["ram"], 7923);
        assert_eq!(d["capacity"]["plan"]["mysql"], 0);
        assert_eq!(d["modules"][1]["module"], "harden");
        assert_eq!(d["modules"][1]["available"], true);
        assert_eq!(d["resolved"]["FAIL2BAN_IGNORE_IPS"], "203.0.113.5");
        // MySQL and PostgreSQL are set up by this agent, so the defaults pass; Monitoring is not carried yet.
        let d = check(json!({}));
        assert_eq!(d["ok"], true, "{d}");
        let module = |name: &str| {
            d["modules"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["module"] == name)
                .cloned()
                .unwrap()
        };
        assert_eq!(module("mysql")["available"], true);
        assert_eq!(module("postgresql")["available"], true);
        assert_eq!(module("redis")["available"], true);
        assert_eq!(module("backups")["available"], true);
        let mut locked_out = off;
        locked_out["SSH_ALLOWED_CIDRS"] = json!("198.51.100.0/24");
        assert_eq!(check(locked_out)["problems"][0]["key"], "SSH_ALLOWED_CIDRS");
        assert!(runner.started.borrow().is_empty());
    }

    #[test]
    fn setup_and_recovery_only_resume_their_own_operation() {
        for dir in [
            crate::mysql::HOME,
            crate::postgresql::HOME,
            coolify_dbhost::redis::REDIS_HOME,
        ] {
            let host = cloud8();
            host.file(dir, "");
            assert_eq!(
                crate::ops::check_enrollment(&host).unwrap_err().code,
                ErrorCode::Refused
            );
            assert_eq!(
                crate::recover::refusal(&host).unwrap().code,
                ErrorCode::Refused
            );
            host.file(crate::ops::ENROLLING, "");
            assert!(crate::ops::check_enrollment(&host).is_ok());
            assert_eq!(
                crate::recover::refusal(&host).unwrap().code,
                ErrorCode::Conflict
            );
        }
        let host = cloud8();
        host.file(&crate::recover::marker(), "20261201T020000Z");
        assert_eq!(
            crate::ops::check_enrollment(&host).unwrap_err().code,
            ErrorCode::Conflict
        );
        assert!(crate::recover::refusal(&host).is_none());
    }

    #[test]
    fn a_refused_write_starts_no_job() {
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (cloud8(), Recorder::default());
        let a = agent(root.path(), &host, &runner);
        let r = Request::new(JOB, Action::Enroll).arg(
            "values",
            json!({"MANAGED_MYSQL_ENABLED": "false", "MANAGED_POSTGRES_ENABLED": "false", "SSH_ALLOWED_CIDRS": "198.51.100.0/24"}),
        );
        let e = call(&a, &r).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_deref()),
            (ErrorCode::Invalid, Some("SSH_ALLOWED_CIDRS"))
        );
        let e = call(
            &a,
            &Request::new(JOB, Action::FirewallDeny).arg("port", "26379"),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Refused, "not a host yet");
        let e = call(
            &a,
            &Request::new(JOB, Action::Module).arg("module", "mysql"),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Refused);
        assert!(runner.started.borrow().is_empty());
        assert!(a.store.status(JOB).unwrap().is_none());
    }

    #[test]
    fn project_writes_are_checked_before_a_job() {
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (enrolled_cloud8(), Recorder::default());
        host.file(
            coolify_dbhost::paths::HOST_ENV,
            "PUBLIC_HOST=db.example.com\nMANAGED_MYSQL_ENABLED=true\nMANAGED_POSTGRES_ENABLED=false\n",
        );
        host.file(
            "/data/managed-mysql/projects/shop/project.conf",
            "TYPE=single\nDATABASE=shop\nUSERNAME=shop\nPREFIX=\n",
        );
        let a = agent(root.path(), &host, &runner);
        let refused = |r: Request| call(&a, &r).unwrap_err();

        let rotate = || {
            Request::new(JOB, Action::DatabaseRotate)
                .arg("project", "shop")
                .arg("engine", "mysql")
        };
        let e = refused(rotate());
        assert_eq!(
            (e.code, e.field.as_deref()),
            (ErrorCode::Invalid, Some("confirm"))
        );
        let mut wrong = rotate();
        wrong.confirm = Some("shop2".to_owned());
        assert_eq!(refused(wrong).field.as_deref(), Some("confirm"));

        let e = refused(
            Request::new(JOB, Action::DatabaseTest)
                .arg("project", "shop")
                .arg("engine", "postgresql"),
        );
        assert_eq!(e.code, ErrorCode::Refused, "PostgreSQL is off");
        let e = refused(
            Request::new(JOB, Action::DatabaseTest)
                .arg("project", "blog")
                .arg("engine", "mysql"),
        );
        assert_eq!(e.code, ErrorCode::NotFound);
        let e = refused(
            Request::new(JOB, Action::DatabaseCreate)
                .arg("name", "Shop")
                .arg("engines", json!(["mysql"])),
        );
        assert_eq!(
            (e.code, e.field.as_deref()),
            (ErrorCode::Invalid, Some("name"))
        );
        let e = refused(
            Request::new(ID, Action::DatabaseShow)
                .arg("project", "blog")
                .arg("engine", "mysql"),
        );
        assert_eq!(e.code, ErrorCode::NotFound);
        assert!(runner.started.borrow().is_empty());

        let mut confirmed = rotate();
        confirmed.confirm = Some("shop".to_owned());
        let Reply::Job(job) = call(&a, &confirmed).unwrap() else {
            panic!("a job")
        };
        assert_eq!(job.state, JobState::Queued);
    }

    #[test]
    fn backup_writes_and_deletes_are_checked_before_a_job() {
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (enrolled_cloud8(), Recorder::default());
        host.file(
            "/data/managed-mysql/projects/shop/project.conf",
            "TYPE=single\nDATABASE=shop\nUSERNAME=shop\nPREFIX=\n",
        );
        let a = agent(root.path(), &host, &runner);
        let refused = |r: Request| call(&a, &r).unwrap_err();
        // Backups are off on this host.
        for action in [Action::BackupRun, Action::BackupVerify, Action::BackupSync] {
            assert_eq!(refused(Request::new(JOB, action)).code, ErrorCode::Refused);
        }
        assert_eq!(
            refused(Request::new(JOB, Action::KeySaved)).code,
            ErrorCode::Refused
        );
        let e = refused(Request::new(ID, Action::BackupShow).arg("run", "../x"));
        assert_eq!(
            (e.code, e.field.as_deref()),
            (ErrorCode::Invalid, Some("run"))
        );

        host.file(
            coolify_dbhost::paths::HOST_ENV,
            "PUBLIC_HOST=db.example.com\nMANAGED_MYSQL_ENABLED=true\nMANAGED_POSTGRES_ENABLED=false\nBACKUP_LOCAL_ENABLED=true\n",
        );
        let e = refused(Request::new(JOB, Action::BackupSync));
        assert_eq!(e.code, ErrorCode::Refused, "a copy to S3 needs S3");
        let delete = || {
            Request::new(JOB, Action::DatabaseDelete)
                .arg("project", "shop")
                .arg("engine", "mysql")
                .arg("drop", true)
        };
        assert_eq!(refused(delete()).field.as_deref(), Some("confirm"));
        let mut typo = delete();
        typo.confirm = Some("sho".to_owned());
        assert_eq!(refused(typo).field.as_deref(), Some("confirm"));
        let mut odd = delete().arg("drop", "yes");
        odd.confirm = Some("shop".to_owned());
        assert_eq!(refused(odd).field.as_deref(), Some("drop"));
        assert!(runner.started.borrow().is_empty());

        let mut confirmed = delete();
        confirmed.confirm = Some("shop".to_owned());
        let Reply::Job(job) = call(&a, &confirmed).unwrap() else {
            panic!("a job")
        };
        assert_eq!(job.state, JobState::Queued);
        let Reply::Job(_) = call(
            &a,
            &Request::new("3c9e3c1a-5d2f-4e8a-9c7b-1f2e3d4c5b6a", Action::BackupRun),
        )
        .unwrap() else {
            panic!("a job")
        };
    }

    #[test]
    fn a_job_gets_the_connection_of_its_request_and_nothing_else() {
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (enrolled_cloud8(), Recorder::default());
        let a = agent(root.path(), &host, &runner);
        let r = Request::new(JOB, Action::FirewallAllow)
            .arg("port", "26379")
            .arg("sources", json!(["192.0.2.5"]))
            .arg("ssh_connection", "10.9.9.9 1 2 22");
        let Reply::Job(job) = call(&a, &r).unwrap() else {
            panic!("a job")
        };
        assert_eq!(job.state, JobState::Queued);
        let stored = a.store.take_request(JOB).unwrap();
        assert_eq!(
            stored.args["ssh_connection"],
            "203.0.113.5 50123 192.0.2.10 22"
        );
    }

    #[test]
    fn settings_set_saves_host_env_and_the_port_guard() {
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (enrolled_cloud8(), Recorder::default());
        host.answer("openssl rand -hex 32", 0, &"ab".repeat(32));
        let a = agent(root.path(), &host, &runner);
        let mut r = Request::new(JOB, Action::SettingsSet).arg(
            "values",
            json!({"MYSQL_TRUSTED_SOURCES": "203.0.113.0/24", "BACKUP_LOCAL_ENABLED": "true"}),
        );
        r.secrets.insert(
            "ALERT_WEBHOOK_URL",
            "https://hooks.example.test/very-secret".to_owned(),
        );
        call(&a, &r).unwrap();
        let lock = root.path().join("setup.lock");
        let state =
            crate::job::run_with_lock(&a.store, &host, JOB, lock.to_str().unwrap()).unwrap();
        let (lines, _) = coolify_dbhost::jobs::read_lines(&a.store.log(JOB).unwrap(), 0);
        let text: Vec<String> = lines
            .iter()
            .map(|l| format!("{} {}", l.level.as_str(), l.msg))
            .collect();
        assert_eq!(state, JobState::Succeeded, "{text:#?}");
        let env = host.content(coolify_dbhost::paths::HOST_ENV).unwrap();
        assert!(
            env.contains("MYSQL_TRUSTED_SOURCES=203.0.113.0/24\n"),
            "{env}"
        );
        assert!(env.contains("ALERT_WEBHOOK_URL=https://hooks.example.test/very-secret\n"));
        assert_eq!(host.mode(coolify_dbhost::paths::HOST_ENV), Some(0o600));
        assert!(
            text.iter()
                .any(|l| l
                    == "ok saved: MYSQL_TRUSTED_SOURCES, BACKUP_LOCAL_ENABLED, ALERT_WEBHOOK_URL"),
            "{text:#?}"
        );
        // A new receiver gets its test message from the monitoring component, through stdin only.
        assert!(
            text.iter()
                .any(|l| l == "step Component 3 of 3 · Monitoring"),
            "{text:#?}"
        );
        assert!(host.stdin_of("curl").unwrap().contains("test message"));
        assert!(
            host.calls
                .lock()
                .unwrap()
                .iter()
                .all(|c| !c.contains("very-secret"))
        );
        // Turning backups on sets them up at once: the key, the repository and a first backup.
        assert!(
            text.iter().any(|l| l == "step Component 2 of 3 · Backups"),
            "{text:#?}"
        );
        assert!(host.ran("systemctl start coolify-dbhost-backup.service"));
        assert!(text.iter().all(|l| !l.contains("very-secret")));
        // MySQL is off, so its addresses open nothing.
        assert!(!host.stdin_of("iptables-restore").unwrap().contains("25060"));
    }

    #[test]
    fn recovery_update_and_removal_are_checked_before_a_job() {
        const OTHER: &str = "3c9e3c1a-5d2f-4e8a-9c7b-1f2e3d4c5b6a";
        let s3 = || {
            json!({
                "BACKUP_S3_BUCKET": "backups",
                "BACKUP_S3_ACCESS_KEY_ID": "AKIA1",
            })
        };
        // coolify-rs names the placement of the server it recovers onto (ADR 0021).
        let with_secrets = |r: Request| {
            let mut r = r.arg("placement", "dedicated");
            r.secrets.insert("BACKUP_KEY", "k".repeat(64));
            r.secrets
                .insert("BACKUP_S3_SECRET_ACCESS_KEY", "s3-secret".to_owned());
            r
        };
        // A new server.
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (cloud8(), Recorder::default());
        let a = agent(root.path(), &host, &runner);
        let refused = |r: Request| call(&a, &r).unwrap_err();
        assert_eq!(
            refused(Request::new(JOB, Action::Recover)).field.as_deref(),
            Some("BACKUP_KEY")
        );
        let other_setting = with_secrets(
            Request::new(JOB, Action::Recover)
                .arg("values", json!({"BACKUP_S3_BUCKET": "b", "BACKUP_S3_ACCESS_KEY_ID": "a", "PUBLIC_HOST": "db.example.com"})),
        );
        assert_eq!(refused(other_setting).field.as_deref(), Some("PUBLIC_HOST"));
        let tape = with_secrets(Request::new(JOB, Action::Recover).arg("from", "tape"));
        assert_eq!(refused(tape).field.as_deref(), Some("from"));
        let odd_run = with_secrets(
            Request::new(JOB, Action::Recover)
                .arg("values", s3())
                .arg("run", "../x"),
        );
        assert_eq!(refused(odd_run).field.as_deref(), Some("run"));
        let mut unplaced = with_secrets(Request::new(JOB, Action::Recover).arg("values", s3()));
        unplaced.args.remove("placement");
        assert_eq!(refused(unplaced).field.as_deref(), Some("placement"));
        let shared = with_secrets(Request::new(JOB, Action::Recover).arg("values", s3()))
            .arg("placement", "shared");
        let e = refused(shared);
        assert_eq!(e.code, ErrorCode::Refused);
        assert!(
            e.message.contains("Coolify does not run on this server"),
            "{}",
            e.message
        );
        assert_eq!(
            refused(Request::new(JOB, Action::AgentUpdate)).code,
            ErrorCode::Refused
        );
        assert_eq!(
            refused(Request::new(JOB, Action::Remove)).code,
            ErrorCode::Refused
        );
        assert!(runner.started.borrow().is_empty());
        let ok = with_secrets(
            Request::new(JOB, Action::Recover)
                .arg("values", s3())
                .arg("run", "20261201T020000Z"),
        );
        let Reply::Job(job) = call(&a, &ok).unwrap() else {
            panic!("a job")
        };
        assert_eq!(job.state, JobState::Queued);

        // A database host: no recovery onto it; the agent goes only with the timers.
        let root = tempfile::tempdir().unwrap();
        let (host, runner) = (enrolled_cloud8(), Recorder::default());
        host.file(&crate::ops::enrolled_marker(), "2026-12-01T00:00:00Z");
        let a = agent(root.path(), &host, &runner);
        let refused = |r: Request| call(&a, &r).unwrap_err();
        let onto_itself = with_secrets(Request::new(JOB, Action::Recover).arg("values", s3()));
        assert_eq!(refused(onto_itself).code, ErrorCode::Conflict);
        let runs = with_secrets(Request::new(ID, Action::RecoverRuns).arg("values", s3()));
        assert_eq!(refused(runs).code, ErrorCode::Conflict);
        let e = refused(Request::new(JOB, Action::Remove).arg("remove_agent", true));
        assert_eq!(e.field.as_deref(), Some("stop_timers"));
        assert!(runner.started.borrow().is_empty());
        for (id, r) in [
            (JOB, Request::new(JOB, Action::AgentUpdate)),
            (
                OTHER,
                Request::new(OTHER, Action::Remove).arg("stop_timers", true),
            ),
        ] {
            let Reply::Job(job) = call(&a, &r).unwrap() else {
                panic!("a job")
            };
            assert_eq!(job.id, id);
        }
    }
}
