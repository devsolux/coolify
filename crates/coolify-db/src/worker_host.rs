//! `RecordsWorkerHost`: scheduled task, database backup and volume backup executions store the
//! host that created them (`worker_host`), so `runningScheduledJobCount()` counts only the runs of
//! this host's workers. coolify-rs runs these jobs in-process, so "this host" is the host of the
//! coolify-rs process: `$HOSTNAME` (the container's host name, which is what `gethostname()`
//! returns in upstream's container), else `hostname`.
//!
//! Like the model's `$hidden`, API responses never show the column.

use std::sync::OnceLock;

/// The column, hidden from API output.
pub const COLUMN: &str = "worker_host";

/// `gethostname()`.
pub fn worker_host() -> &'static str {
    static HOST: OnceLock<String> = OnceLock::new();
    HOST.get_or_init(|| {
        std::env::var("HOSTNAME")
            .ok()
            .filter(|h| !h.trim().is_empty())
            .or_else(|| {
                std::process::Command::new("hostname")
                    .output()
                    .ok()
                    .and_then(|o| String::from_utf8(o.stdout).ok())
            })
            .map(|h| h.trim().to_owned())
            .unwrap_or_default()
    })
}
