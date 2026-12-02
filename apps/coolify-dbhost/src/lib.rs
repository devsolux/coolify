//! The agent coolify-rs installs on a database host (ADR 0016, section 4).
//!
//! It holds database-deployer's logic, ported to Rust. coolify-rs reaches it only through `rpc`, with the
//! request in a heredoc; writes run as jobs under systemd, so they survive coolify-rs and the connection.
//! Every external tool is called with an argument array, never through a shell.

pub mod host;
pub mod job;
pub mod log;
pub mod preflight;
pub mod rpc;
pub mod runner;
pub mod store;
