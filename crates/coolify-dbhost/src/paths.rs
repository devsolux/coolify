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
/// The host's settings: `KEY=VALUE` lines, mode 0600, written only by the agent.
pub const HOST_ENV: &str = "/etc/coolify-dbhost/host.env";
/// Taken by every setup component, as the deployer's modules take it.
pub const SETUP_LOCK: &str = "/run/lock/coolify-dbhost-setup.lock";
/// Taken by everything that reads or changes the databases' data.
pub const DATA_LOCK: &str = "/run/lock/coolify-dbhost-data.lock";
/// The health checks' alert state.
pub const ALERTS_DIR: &str = "/var/lib/coolify-dbhost/alerts";
/// The lockout guard's snapshot of the SSH and firewall settings it may put back.
pub const LOCKOUT_DIR: &str = "/var/lib/coolify-dbhost/lockout";
/// The systemd unit of the lockout guard's rollback timer.
pub const LOCKOUT_UNIT: &str = "coolify-dbhost-lockout";
/// Where every database lives.
pub const DATA_DIR: &str = "/data";
/// The root CA's key and certificate. The key never leaves this directory.
pub const CA_DIR: &str = "/etc/coolify-dbhost/ca";
/// What clients of the databases may read: the CA certificate.
pub const CLIENT_DIR: &str = "/data/client";
/// The CA certificate, published for clients.
pub const CA_HOST_PATH: &str = "/data/client/ca.pem";
/// Where a container that connects to the databases finds the CA, mounted read-only from `CA_HOST_PATH`.
pub const CA_CONTAINER_PATH: &str = "/etc/ssl/certs/coolify-dbhost-ca.pem";
/// The Docker network the engines and the applications that use them share.
pub const NETWORK: &str = "databases";
/// The host's own id, named in `managed.cluster` and in the public part of `connection.env`.
pub const CLUSTER_ID_FILE: &str = "/etc/coolify-dbhost/cluster-id";
