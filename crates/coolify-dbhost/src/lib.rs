//! Database hosts (ADR 0016): the parts coolify-rs and the `coolify-dbhost` agent share.
//!
//! Nothing here does I/O, so all of it is tested on any OS. The agent (`apps/coolify-dbhost`) runs it on the
//! host; coolify-rs (`coolify-dbhost-control`) uses the same types to build requests and read answers.

pub mod jobs;
pub mod paths;
pub mod preflight;
pub mod protocol;

/// The release of coolify-rs. The agent carries the same; builds are told apart by their SHA-256.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The request protocol both sides speak.
pub const PROTOCOL: &str = concat!("coolify-dbhost@", env!("CARGO_PKG_VERSION"));
