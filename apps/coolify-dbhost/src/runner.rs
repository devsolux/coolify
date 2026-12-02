//! How a job starts: as its own systemd unit, so it outlives the SSH connection and coolify-rs.

use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use coolify_dbhost::paths::JOB_UNIT_PREFIX;

pub trait Runner {
    /// Starts `coolify-dbhost job run <id>` in the background.
    fn start(&self, id: &str) -> io::Result<()>;
    /// Whether the job's process still runs. Asked only about a job that has started and not ended.
    fn alive(&self, id: &str) -> bool;
}

/// `systemd-run --unit=coolify-dbhost-job-<id> --collect`.
#[derive(Debug, Clone)]
pub struct Systemd {
    pub agent: PathBuf,
}

fn unit(id: &str) -> String {
    format!("{JOB_UNIT_PREFIX}{id}")
}

impl Runner for Systemd {
    fn start(&self, id: &str) -> io::Result<()> {
        let out = Command::new("systemd-run")
            .arg(format!("--unit={}", unit(id)))
            .args(["--collect", "--quiet", "--property=Type=exec"])
            .arg(&self.agent)
            .args(["job", "run", id])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            // The server is not run by systemd, or has no systemd-run: say which program is missing.
            .map_err(|e| io::Error::new(e.kind(), format!("systemd-run: {e}")))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            ))
        }
    }

    fn alive(&self, id: &str) -> bool {
        Command::new("systemctl")
            .args(["is-active", "--quiet", &unit(id)])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}
