//! Where the agent lives and keeps its state on a database host.

/// The agent's directory.
pub const LIB_DIR: &str = "/usr/local/lib/coolify-dbhost";
/// The agent binary. The `rpc` script calls it by this path.
pub const AGENT: &str = "/usr/local/lib/coolify-dbhost/coolify-dbhost";
/// Where an upload lands before its hash is checked and it is moved into place.
pub const AGENT_UPLOAD: &str = "/usr/local/lib/coolify-dbhost/coolify-dbhost.new";
/// Configuration and secrets.
pub const ETC_DIR: &str = "/etc/coolify-dbhost";
/// State: jobs, alerts, markers.
pub const STATE_DIR: &str = "/var/lib/coolify-dbhost";
/// One directory per job: `request.json`, `state.json`, `log.jsonl`.
pub const JOBS_DIR: &str = "jobs";
/// The systemd unit of a job is this prefix and the job id.
pub const JOB_UNIT_PREFIX: &str = "coolify-dbhost-job-";
