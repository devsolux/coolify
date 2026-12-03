//! Installing the agent and calling it (ADR 0016, sections 4 to 6).
//!
//! The install scripts are constants built from the agent's fixed paths. The new build is written next to the
//! old one, its SHA-256 is read back and compared here, and only then is it moved into place: a broken upload
//! never replaces a working agent.

use std::time::Duration;

use coolify_dbhost::protocol::{AgentError, Answer, Reply, Request};
use coolify_dbhost::{PROTOCOL, paths};
use coolify_remote::Target;

use crate::bundle::Build;
use crate::transport::{Output, Transport, TransportError};

/// A read answers within this time.
pub const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// A read of the backups asks restic once per repository, and S3 is slower than the disk: database-deployer's
/// console gave these reads two minutes.
pub const BACKUP_READ_TIMEOUT: Duration = Duration::from_secs(120);
/// A recovery's read loads restic on a new server and lists the backups in S3.
pub const RECOVER_READ_TIMEOUT: Duration = Duration::from_secs(300);
/// Creating a job, or one install step, ends within this time.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(120);

/// What a failed call to the server or the agent says.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    /// SSH failed, or the command did.
    #[error("{0}")]
    Transport(String),
    /// The agent answered with a refusal or a failure.
    #[error("{0}")]
    Agent(AgentError),
}

impl From<TransportError> for CallError {
    fn from(e: TransportError) -> Self {
        CallError::Transport(e.0)
    }
}

/// What is on the server before anything is installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// `uname -m`.
    pub arch: String,
    /// The SHA-256 of the installed agent; `None` when there is none.
    pub sha256: Option<String>,
}

pub(crate) fn probe_script() -> String {
    format!(
        "uname -m\nif [ -f {agent} ]; then sha256sum {agent}; fi",
        agent = paths::AGENT
    )
}

pub(crate) fn prepare_script() -> String {
    format!(
        "install -d -m 0755 {lib}\nrm -f {new}",
        lib = paths::LIB_DIR,
        new = paths::AGENT_UPLOAD
    )
}

pub(crate) fn hash_upload_script() -> String {
    format!(
        "chmod 0755 {new}\nsha256sum {new}",
        new = paths::AGENT_UPLOAD
    )
}

pub(crate) fn discard_upload_script() -> String {
    format!("rm -f {new}", new = paths::AGENT_UPLOAD)
}

/// The directory an import's dump is uploaded to: root's only.
pub(crate) fn imports_dir_script() -> String {
    format!(
        "install -d -m 0700 {dir}",
        dir = coolify_dbhost::restore::IMPORTS_DIR
    )
}

/// After a removal that asked for it: the agent, and its directory when nothing else is in it.
pub(crate) fn uninstall_script() -> String {
    format!(
        "rm -f {agent} {new}\nrmdir {lib} 2>/dev/null || true",
        agent = paths::AGENT,
        new = paths::AGENT_UPLOAD,
        lib = paths::LIB_DIR
    )
}

pub(crate) fn activate_script() -> String {
    format!(
        "mv -f {new} {agent}",
        new = paths::AGENT_UPLOAD,
        agent = paths::AGENT
    )
}

/// The first word of a `sha256sum` line, when it is a SHA-256.
fn sum_of(line: &str) -> Option<String> {
    let sum = line.split_whitespace().next()?;
    (sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| sum.to_ascii_lowercase())
}

/// Text from the server, made safe to show: one line, printable, at most `max` characters.
pub fn clip(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

pub async fn probe(t: &dyn Transport, target: &Target) -> Result<Installed, CallError> {
    let out = t
        .run(target, &probe_script(), "dbhost.agent.probe", READ_TIMEOUT)
        .await?;
    let mut lines = out.lines();
    let arch = clip(lines.next().unwrap_or_default().trim(), 32);
    let sha256 = lines.next().and_then(sum_of);
    Ok(Installed { arch, sha256 })
}

/// Uploads `build` and moves it into place once the server has the same SHA-256.
pub async fn install(t: &dyn Transport, target: &Target, build: &Build) -> Result<(), CallError> {
    t.run(
        target,
        &prepare_script(),
        "dbhost.agent.prepare",
        WRITE_TIMEOUT,
    )
    .await?;
    t.upload(target, &build.path, paths::AGENT_UPLOAD).await?;
    let out = t
        .run(
            target,
            &hash_upload_script(),
            "dbhost.agent.hash",
            WRITE_TIMEOUT,
        )
        .await?;
    if out.lines().next().and_then(sum_of).as_deref() != Some(build.sha256.as_str()) {
        let _ = t
            .run(
                target,
                &discard_upload_script(),
                "dbhost.agent.discard",
                WRITE_TIMEOUT,
            )
            .await;
        return Err(CallError::Transport(
            "The agent arrived damaged: its SHA-256 on the server differs from the build. Nothing was replaced."
                .into(),
        ));
    }
    t.run(
        target,
        &activate_script(),
        "dbhost.agent.activate",
        WRITE_TIMEOUT,
    )
    .await?;
    Ok(())
}

/// Sends one read or write and returns the agent's answer.
pub async fn call(
    t: &dyn Transport,
    target: &Target,
    request: &Request,
    op: &'static str,
    timeout: Duration,
) -> Result<Reply, CallError> {
    let script = request
        .script()
        .map_err(|e| CallError::Transport(format!("The request could not be encoded: {e}")))?;
    let started = std::time::Instant::now();
    let answer = match t.run(target, &script, op, timeout).await {
        Ok(out) => Answer::parse(&out).map_err(CallError::Agent),
        Err(e) => Err(CallError::from(e)),
    };
    // The operation, the host, how long it took and how it ended: never the script, the request or the answer.
    let outcome = match &answer {
        Ok(_) => "ok",
        Err(CallError::Transport(_)) => "unreachable",
        Err(CallError::Agent(e)) => e.code.as_str(),
    };
    tracing::info!(
        target: "dbhost",
        op,
        server = %target.server_uuid,
        host = %target.host,
        duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        outcome,
        "database host call"
    );
    answer
}

/// Starts `job_follow` and returns its event stream.
pub async fn follow(
    t: &dyn Transport,
    target: &Target,
    request: &Request,
) -> Result<Output, CallError> {
    let script = request
        .script()
        .map_err(|e| CallError::Transport(format!("The request could not be encoded: {e}")))?;
    Ok(t.stream(target, &script).await?)
}

/// The longest first line of `export_read`: its answer, before the file's bytes.
const MAX_DOWNLOAD_HEADER: u64 = 64 * 1024;

/// Starts `export_read`: the agent's first line is its answer with the file's size, the rest of the stream is
/// the file. Returns the size and the stream, positioned at the file's first byte.
pub async fn download(
    t: &dyn Transport,
    target: &Target,
    request: &Request,
) -> Result<(u64, Output), CallError> {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _};
    let script = request
        .script()
        .map_err(|e| CallError::Transport(format!("The request could not be encoded: {e}")))?;
    let mut out = t.stream(target, &script).await?;
    let mut header = Vec::new();
    (&mut out)
        .take(MAX_DOWNLOAD_HEADER)
        .read_until(b'\n', &mut header)
        .await
        .map_err(|e| CallError::Transport(format!("The download stopped: {e}")))?;
    let text = String::from_utf8(header)
        .map_err(|_| CallError::Agent(AgentError::failed("The agent's answer is not valid.")))?;
    match Answer::parse(&text).map_err(CallError::Agent)? {
        Reply::Data(v) => {
            let size = v
                .get("size")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| {
                    CallError::Agent(AgentError::failed("The agent's answer is not valid."))
                })?;
            Ok((size, out))
        }
        Reply::Job(_) => Err(CallError::Agent(AgentError::failed(
            "The agent's answer is not valid.",
        ))),
    }
}

/// Checks the answer of `agent_info`: the protocol of this coolify-rs and the build it installed.
pub fn check_info(info: &serde_json::Value, build: &Build) -> Result<(), String> {
    let protocol = info
        .get("protocol")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let sha256 = info
        .get("sha256")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if protocol != PROTOCOL {
        return Err(format!(
            "The agent on the server speaks {}, and coolify-rs speaks {PROTOCOL}.",
            clip(protocol, 64)
        ));
    }
    if sha256 != build.sha256 {
        return Err("The agent on the server is not the build coolify-rs installed.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scripts hold only the agent's constant paths and fixed words: nothing that varies.
    #[test]
    fn install_scripts_are_constant() {
        for path in [paths::LIB_DIR, paths::AGENT, paths::AGENT_UPLOAD] {
            assert!(
                path.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b)),
                "{path}"
            );
        }
        assert_eq!(
            probe_script(),
            "uname -m\nif [ -f /usr/local/lib/coolify-dbhost/coolify-dbhost ]; then sha256sum /usr/local/lib/coolify-dbhost/coolify-dbhost; fi"
        );
        assert_eq!(
            activate_script(),
            "mv -f /usr/local/lib/coolify-dbhost/coolify-dbhost.new /usr/local/lib/coolify-dbhost/coolify-dbhost"
        );
    }

    #[test]
    fn reads_sums_and_clips_server_text() {
        let sum = "a".repeat(64);
        assert_eq!(sum_of(&format!("{sum}  /x")), Some(sum.clone()));
        assert_eq!(sum_of("short  /x"), None);
        assert_eq!(sum_of(""), None);
        assert_eq!(clip("x86_64\u{1b}[31m", 32), "x86_64[31m");
        assert_eq!(clip(&"a".repeat(100), 32).len(), 32);
    }
}
