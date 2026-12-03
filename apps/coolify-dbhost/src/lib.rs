//! The agent coolify-rs installs on a database host (ADR 0016, section 4).
//!
//! It holds database-deployer's logic, ported to Rust. coolify-rs reaches it only through `rpc`, with the
//! request in a heredoc; writes run as jobs under systemd, so they survive coolify-rs and the connection.
//! Every external tool is called with an argument array, never through a shell.

pub mod alert;
pub mod backup;
pub mod backups;
pub mod checks;
pub mod docker;
pub mod firewall;
pub mod harden;
pub mod host;
pub mod job;
pub mod lock;
pub mod lockout;
pub mod log;
pub mod maintenance;
pub mod modules;
pub mod monitoring;
pub mod mysql;
pub mod ops;
pub mod pg_projects;
pub mod pgbackrest;
pub mod postgresql;
pub mod preflight;
pub mod projects;
pub mod recover;
pub mod redis;
pub mod remove;
pub mod restic;
pub mod restore;
pub mod rpc;
pub mod runner;
pub mod settings;
pub mod status;
pub mod store;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod tls;
pub mod watchdog;
