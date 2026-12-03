//! What the agent reads and changes on the server, behind a trait so the logic is tested without a server.
//!
//! Every program runs with an argument array, never through a shell. Secrets go in on stdin, never in argv.

use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// What a program printed and how it ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// `None` when a signal ended it.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// Standard error, else standard output, trimmed: what a failure says.
    pub fn reason(&self) -> String {
        let err = self.stderr.trim();
        if err.is_empty() {
            self.stdout.trim().to_owned()
        } else {
            err.to_owned()
        }
    }
}

pub trait Host {
    fn read_file(&self, path: &str) -> io::Result<String>;
    /// Runs `program` with `args` and `stdin`, and waits for it.
    fn run(&self, program: &str, args: &[&str], stdin: Option<&[u8]>) -> io::Result<Output>;
    /// `command -v name`: an executable of that name is on `PATH`.
    fn has_tool(&self, name: &str) -> bool;
    /// Replaces `path` atomically: a temporary file beside it, the mode, then a rename. Root owns it.
    fn write_file(&self, path: &str, contents: &[u8], mode: u32) -> io::Result<()>;
    fn exists(&self, path: &str) -> bool;
    /// Removes a file; one that does not exist is no error.
    fn remove_file(&self, path: &str) -> io::Result<()>;
    /// `install -d -m MODE`: creates the directory and its parents, and sets the mode of the last one.
    fn create_dir(&self, path: &str, mode: u32) -> io::Result<()>;
    fn set_mode(&self, path: &str, mode: u32) -> io::Result<()>;
    fn sleep(&self, d: Duration);
    /// `producer | consumer`: the standard output of one is the standard input of the other, through an OS pipe, so a
    /// dump of any size streams without a shell and without passing through the agent. Both are waited for; the
    /// outputs are the producer's (its stderr only) and the consumer's.
    fn pipe(
        &self,
        producer: (&str, &[&str]),
        consumer: (&str, &[&str]),
    ) -> io::Result<(Output, Output)>;

    /// The exit code and stdout of a program, as the preflight reads them.
    fn output(&self, program: &str, args: &[&str]) -> io::Result<(Option<i32>, String)> {
        self.run(program, args, None).map(|o| (o.code, o.stdout))
    }

    /// Runs a program that must succeed; its failure becomes an error that names it.
    fn must(&self, program: &str, args: &[&str]) -> io::Result<Output> {
        self.must_with(program, args, None)
    }

    fn must_with(&self, program: &str, args: &[&str], stdin: Option<&[u8]>) -> io::Result<Output> {
        let out = self.run(program, args, stdin)?;
        if out.ok() {
            Ok(out)
        } else {
            let reason = out.reason();
            let shown: Vec<&str> = std::iter::once(program)
                .chain(args.iter().copied())
                .take(4)
                .collect();
            Err(io::Error::other(if reason.is_empty() {
                format!("{} failed", shown.join(" "))
            } else {
                format!("{} failed: {}", shown.join(" "), clip(&reason, 400))
            }))
        }
    }

    /// Whether the program ran and succeeded; any failure to start it counts as no.
    fn succeeds(&self, program: &str, args: &[&str]) -> bool {
        self.run(program, args, None).is_ok_and(|o| o.ok())
    }

    /// `write_if_changed`: writes `content` and one line break when the file differs, and keeps the mode either way.
    /// Returns whether it changed.
    fn write_if_changed(&self, path: &str, mode: u32, content: &str) -> io::Result<bool> {
        let wanted = format!("{}\n", content.trim_end_matches('\n'));
        if self.read_file(path).is_ok_and(|now| now == wanted) {
            self.set_mode(path, mode)?;
            return Ok(false);
        }
        self.write_file(path, wanted.as_bytes(), mode)?;
        Ok(true)
    }
}

fn clip(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if out.len() < s.len() {
        out.push('…');
    }
    out
}

/// The server the agent runs on.
#[derive(Debug, Clone, Copy, Default)]
pub struct System;

impl Host for System {
    fn read_file(&self, path: &str) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn run(&self, program: &str, args: &[&str], stdin: Option<&[u8]>) -> io::Result<Output> {
        let mut child = Command::new(program)
            .args(args)
            .env("DEBIAN_FRONTEND", "noninteractive")
            .env("NEEDRESTART_SUSPEND", "1")
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            // A program that exits without reading all of it is no error here: its exit code says what happened.
            let _ = pipe.write_all(input);
        }
        let out = child.wait_with_output()?;
        Ok(Output {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn has_tool(&self, name: &str) -> bool {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path).any(|dir| executable(&dir.join(name)))
    }

    fn write_file(&self, path: &str, contents: &[u8], mode: u32) -> io::Result<()> {
        let target = Path::new(path);
        let dir = target.parent().unwrap_or(Path::new("/"));
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = dir.join(format!(".{name}.coolify-dbhost.{}", std::process::id()));
        let result = (|| {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp)?;
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
            f.write_all(contents)?;
            f.sync_all()?;
            std::fs::rename(&tmp, target)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    fn create_dir(&self, path: &str, mode: u32) -> io::Result<()> {
        std::fs::create_dir_all(path)?;
        self.set_mode(path, mode)
    }

    fn set_mode(&self, path: &str, mode: u32) -> io::Result<()> {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }

    fn pipe(
        &self,
        producer: (&str, &[&str]),
        consumer: (&str, &[&str]),
    ) -> io::Result<(Output, Output)> {
        let mut first = Command::new(producer.0)
            .args(producer.1)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let Some(stream) = first.stdout.take() else {
            let _ = first.kill();
            let _ = first.wait();
            return Err(io::Error::other(format!(
                "{} gave no output stream",
                producer.0
            )));
        };
        let second = match Command::new(consumer.0)
            .args(consumer.1)
            .stdin(Stdio::from(stream))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                let _ = first.kill();
                let _ = first.wait();
                return Err(e);
            }
        };
        // Both are drained at once: a producer that fills its stderr must not stall the consumer, nor the other way.
        let (made, taken) = std::thread::scope(|s| {
            let made = s.spawn(move || first.wait_with_output());
            let taken = second.wait_with_output();
            (made.join(), taken)
        });
        let made =
            made.map_err(|_| io::Error::other(format!("waiting for {} failed", producer.0)))??;
        let taken = taken?;
        let output = |o: std::process::Output| Output {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        };
        Ok((output(made), output(taken)))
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
