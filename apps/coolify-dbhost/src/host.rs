//! What the agent reads from the server, behind a trait so the logic is tested without a server.

use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

pub trait Host {
    fn read_file(&self, path: &str) -> io::Result<String>;
    /// Runs `program` with `args` (never through a shell) and returns its exit code and stdout.
    fn output(&self, program: &str, args: &[&str]) -> io::Result<(Option<i32>, String)>;
    /// `command -v name`: an executable of that name is on `PATH`.
    fn has_tool(&self, name: &str) -> bool;
}

/// The server the agent runs on.
#[derive(Debug, Clone, Copy, Default)]
pub struct System;

impl Host for System {
    fn read_file(&self, path: &str) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn output(&self, program: &str, args: &[&str]) -> io::Result<(Option<i32>, String)> {
        let out = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()?;
        Ok((
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        ))
    }

    fn has_tool(&self, name: &str) -> bool {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path).any(|dir| executable(&dir.join(name)))
    }
}

fn executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Whether the process runs as root: the effective uid of `/proc/self/status` is 0.
pub fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status").is_ok_and(|s| {
        s.lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .and_then(|ids| ids.split_whitespace().nth(1))
            == Some("0")
    })
}
