//! `coolify-dbhost job run <id>`: what the job's systemd unit runs.

use std::io;

use chrono::Utc;
use coolify_dbhost::jobs::JobState;
use coolify_dbhost::protocol::Action;

use crate::host::Host;
use crate::log::{JobLog, Sink as _};
use crate::store::Store;

/// Runs a queued job to its end and records the outcome. Returns the final state.
pub fn run(store: &Store, host: &dyn Host, id: &str) -> io::Result<JobState> {
    let mut status = store
        .status(id)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such job"))?;
    if status.state != JobState::Queued {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the job has already run",
        ));
    }
    let request = store.take_request(id)?;
    status.state = JobState::Running;
    status.started_at = Some(Utc::now());
    store.save(&status)?;

    let component = match request.action {
        Action::Preflight => crate::preflight::COMPONENT,
        _ => "agent",
    };
    let log = JobLog {
        store,
        id,
        component,
    };
    let outcome = match request.action {
        Action::Preflight => crate::preflight::run(host, &log),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a job", other.as_str()),
        )),
    };
    let passed = match outcome {
        Ok(passed) => passed,
        Err(e) => {
            log.error(&e.to_string())?;
            false
        }
    };
    status.state = if passed {
        JobState::Succeeded
    } else {
        JobState::Failed
    };
    status.exit_code = Some(if passed { 0 } else { 1 });
    status.finished_at = Some(Utc::now());
    store.save(&status)?;
    Ok(status.state)
}
