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
            other => Err(AgentError::failed(format!(
                "{} is not a read.",
                other.as_str()
            ))),
        }
    }

    fn write(&self, r: &Request) -> Result<Answer, AgentError> {
        match self.store.create(r, Utc::now()) {
            Ok(Created::Existing(status)) => Ok(Answer::job(self.reap(status).as_ref())),
            Ok(Created::New(mut status)) => {
                if let Err(e) = self.runner.start(&r.id) {
                    let log = JobLog {
                        store: &self.store,
                        id: &r.id,
                        component: "agent",
                    };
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
        let log = JobLog {
            store: &self.store,
            id: &failed.id,
            component: "agent",
        };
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
        assert_eq!(info["version"], "1.0.0");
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
}
