//! What the agent reads and changes on the server, behind a trait so the logic is tested without a server.
//!
//! Every program runs with an argument array, never through a shell. Secrets go in on stdin, never in argv.

use std::io::{self, BufRead, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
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
    /// Opens a file to stream its bytes, with its size: an export on its way to coolify-rs.
    fn open_file(&self, path: &str) -> io::Result<(u64, Box<dyn io::Read + '_>)>;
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

    /// `producer | filter | consumer`, with the agent as the filter: every line the producer writes, line break
    /// included, goes to `each`, which appends what passes on to its second argument. Without a consumer the lines
    /// are only read. The producer is always read to its end, also after the consumer stopped, so it never fails with
    /// a broken pipe. The outputs are the producer's (its stderr only) and the consumer's (exit 0 without one).
    ///
    /// A line longer than [`MAX_LINE`] is never held whole: `each` gets its first [`MAX_LINE`] bytes with a line
    /// break, as if they were the line, and decides for all of it (see [`filter_lines`]).
    fn stream(
        &self,
        producer: (&str, &[&str]),
        each: &mut dyn FnMut(&[u8], &mut Vec<u8>),
        consumer: Option<(&str, &[&str])>,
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

/// The most of one line that [`Host::stream`] holds, and that its filter sees. Larger than the lines mysqldump writes
/// for rows of ordinary size (its extended INSERTs stop at `--net-buffer-length`, about a megabyte), so only a row with
/// a very large value takes the way of [`filter_lines`] for long lines; and small enough that a dump made of one huge
/// line cannot exhaust the agent's memory.
pub const MAX_LINE: usize = 8 << 20;

/// Reads one line of at most `max` bytes into `line`: `true` when it ended (with its line break, or at the end of the
/// input), `false` when `max` bytes came without a line break. An empty `line` with `true` is the end of the input.
fn read_line_capped(reader: &mut dyn BufRead, line: &mut Vec<u8>, max: usize) -> io::Result<bool> {
    loop {
        let buf = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            return Ok(true);
        }
        let room = max.saturating_sub(line.len());
        let window = &buf[..buf.len().min(room)];
        if let Some(i) = window.iter().position(|&b| b == b'\n') {
            line.extend_from_slice(&window[..=i]);
            reader.consume(i + 1);
            return Ok(true);
        }
        let n = window.len();
        line.extend_from_slice(window);
        reader.consume(n);
        if line.len() >= max {
            return Ok(false);
        }
    }
}

/// Reads the rest of a line, its line break included, and hands it to `write` piece by piece.
fn pass_rest(reader: &mut dyn BufRead, write: &mut dyn FnMut(&[u8])) -> io::Result<()> {
    loop {
        let buf = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            return Ok(());
        }
        if let Some(i) = buf.iter().position(|&b| b == b'\n') {
            write(&buf[..=i]);
            reader.consume(i + 1);
            return Ok(());
        }
        let n = buf.len();
        write(buf);
        reader.consume(n);
    }
}

/// The filter of [`Host::stream`]: every line of `reader` goes to `each`, and what it passes on to `write`.
///
/// A line of more than `max` bytes is not read whole. `each` gets its first `max` bytes and a line break, as if they
/// were the line, and its answer counts for the whole line: an empty answer drops all of it; an answer that ends with
/// the line break passes, as `each` made it, followed by the rest of the line unchanged. The filters decide by how a
/// line starts (a section header, `USE`, a `DEFINER` clause), so a long line is judged as it would be whole, and it is
/// never cut apart nor joined to another. Any other answer is an error: there is nothing safe to do with the rest.
fn filter_lines(
    reader: &mut dyn BufRead,
    max: usize,
    each: &mut dyn FnMut(&[u8], &mut Vec<u8>),
    write: &mut dyn FnMut(&[u8]),
) -> io::Result<()> {
    let max = max.max(1);
    let (mut line, mut out) = (Vec::new(), Vec::new());
    loop {
        line.clear();
        let whole = read_line_capped(reader, &mut line, max)?;
        if line.is_empty() {
            return Ok(());
        }
        out.clear();
        if whole {
            each(&line, &mut out);
            if !out.is_empty() {
                write(&out);
            }
            continue;
        }
        line.push(b'\n');
        each(&line, &mut out);
        match out.pop() {
            None => pass_rest(reader, &mut |_| {})?,
            Some(b'\n') => {
                if !out.is_empty() {
                    write(&out);
                }
                pass_rest(reader, write)?;
            }
            Some(_) => {
                return Err(io::Error::other(format!(
                    "a line of more than {max} bytes could not be filtered"
                )));
            }
        }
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

    fn open_file(&self, path: &str) -> io::Result<(u64, Box<dyn io::Read + '_>)> {
        let f = std::fs::File::open(path)?;
        let size = f.metadata()?.len();
        Ok((size, Box::new(io::BufReader::new(f))))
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
        static WRITES: AtomicU64 = AtomicU64::new(0);
        let target = Path::new(path);
        let dir = target.parent().unwrap_or(Path::new("/"));
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = dir.join(format!(
            ".{name}.coolify-dbhost.{}.{}",
            std::process::id(),
            WRITES.fetch_add(1, Ordering::Relaxed)
        ));
        let result = (|| {
            let mut f = new_private_file(&tmp, mode)?;
            // The mode of the creation is narrowed by the umask: this one is exact.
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

    fn stream(
        &self,
        producer: (&str, &[&str]),
        each: &mut dyn FnMut(&[u8], &mut Vec<u8>),
        consumer: Option<(&str, &[&str])>,
    ) -> io::Result<(Output, Output)> {
        use std::io::{BufReader, BufWriter, Read as _};
        let mut first = Command::new(producer.0)
            .args(producer.1)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (Some(source), Some(mut first_err)) = (first.stdout.take(), first.stderr.take()) else {
            let _ = first.kill();
            let _ = first.wait();
            return Err(io::Error::other(format!(
                "{} gave no output stream",
                producer.0
            )));
        };
        let mut second = match consumer {
            Some((program, args)) => match Command::new(program)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(child) => Some(child),
                Err(e) => {
                    let _ = first.kill();
                    let _ = first.wait();
                    return Err(e);
                }
            },
            None => None,
        };
        let sink = second.as_mut().and_then(|c| c.stdin.take());
        let (read, made_err, taken) = std::thread::scope(|s| {
            // The other streams are drained at once, so neither program stalls on a full pipe.
            let made_err = s.spawn(move || {
                let mut buf = Vec::new();
                let _ = first_err.read_to_end(&mut buf);
                buf
            });
            let taken = second.map(|child| s.spawn(move || child.wait_with_output()));
            let mut sink = sink.map(|w| BufWriter::with_capacity(1 << 16, w));
            let mut reader = BufReader::with_capacity(1 << 16, source);
            let read = filter_lines(&mut reader, MAX_LINE, each, &mut |bytes| {
                // A consumer that stopped reading is no reason to stop: its exit code tells what happened.
                if sink.as_mut().is_some_and(|w| w.write_all(bytes).is_err()) {
                    sink = None;
                }
            });
            // The producer is read to its end even when the filter refused a line, so it never fails with a broken
            // pipe; nothing more reaches the consumer.
            if read.is_err() {
                sink = None;
                let _ = io::copy(&mut reader, &mut io::sink());
            }
            if let Some(mut w) = sink {
                let _ = w.flush();
            }
            (
                read,
                made_err.join().unwrap_or_default(),
                taken.map(|t| t.join()),
            )
        });
        let status = first.wait()?;
        read?;
        let made = Output {
            code: status.code(),
            stdout: String::new(),
            stderr: String::from_utf8_lossy(&made_err).into_owned(),
        };
        let taken = match taken {
            None => Output {
                code: Some(0),
                ..Output::default()
            },
            Some(joined) => {
                let o =
                    joined.map_err(|_| io::Error::other("waiting for the consumer failed"))??;
                Output {
                    code: o.status.code(),
                    stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
                }
            }
        };
        Ok((made, taken))
    }
}

/// Creates `path` as a new file, open for writing, with at most `mode`. Whatever is at `path` (a temporary file a
/// crash left, or a link somebody put there) is removed first, and the creation is exclusive: `O_CREAT | O_EXCL`
/// follows no symbolic link, so the agent never writes through one to another file, and a link that appears between
/// the two steps makes the creation fail instead.
fn new_private_file(path: &Path, mode: u32) -> io::Result<std::fs::File> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// `filter_lines` over `input` with a line cap of `max`: what passes, and every line `each` saw.
    fn filtered(
        input: &[u8],
        max: usize,
        each: &mut dyn FnMut(&[u8], &mut Vec<u8>),
    ) -> (Vec<u8>, io::Result<()>) {
        let mut reader = io::BufReader::with_capacity(7, input);
        let mut passed = Vec::new();
        let result = filter_lines(&mut reader, max, each, &mut |b| passed.extend_from_slice(b));
        (passed, result)
    }

    #[test]
    fn short_lines_reach_the_filter_whole() {
        let input = b"USE `a`;\nINSERT 1;\n\nlast without a break";
        let mut seen = Vec::new();
        let (passed, result) = filtered(input, 64, &mut |l, out| {
            seen.push(l.to_vec());
            if !l.starts_with(b"USE ") {
                out.extend_from_slice(l);
            }
        });
        result.unwrap();
        assert_eq!(passed, b"INSERT 1;\n\nlast without a break");
        assert_eq!(
            seen,
            [
                &b"USE `a`;\n"[..],
                b"INSERT 1;\n",
                b"\n",
                b"last without a break"
            ]
        );
    }

    #[test]
    fn a_long_line_is_judged_by_its_head_and_never_held_whole() {
        let long = format!("INSERT INTO `t` VALUES ({});\n", "x".repeat(100));
        let input = format!("a\n{long}b\n");
        // Passed: the line comes out whole, though the filter saw only its first 16 bytes and a line break.
        let mut seen = Vec::new();
        let (passed, result) = filtered(input.as_bytes(), 16, &mut |l, out| {
            seen.push(l.to_vec());
            out.extend_from_slice(l);
        });
        result.unwrap();
        assert_eq!(passed, input.as_bytes());
        assert_eq!(seen[1], b"INSERT INTO `t` \n");
        assert!(seen.iter().all(|l| l.len() <= 17));
        assert_eq!(
            seen.len(),
            3,
            "the rest of the long line is no line of its own"
        );

        // Dropped: nothing of it passes, and the next line is judged on its own.
        let (passed, result) = filtered(input.as_bytes(), 16, &mut |l, out| {
            if !l.starts_with(b"INSERT") {
                out.extend_from_slice(l);
            }
        });
        result.unwrap();
        assert_eq!(passed, b"a\nb\n");

        // Changed: the head as the filter made it, then the rest unchanged.
        let definer = format!(
            "CREATE DEFINER=`root`@`%` PROCEDURE p() SELECT '{}';\n",
            "y".repeat(100)
        );
        let (passed, result) = filtered(definer.as_bytes(), 40, &mut |l, out| {
            let line = String::from_utf8_lossy(l);
            out.extend_from_slice(
                line.replace("DEFINER=`root`@`%`", "DEFINER=CURRENT_USER")
                    .as_bytes(),
            );
        });
        result.unwrap();
        assert_eq!(
            String::from_utf8(passed).unwrap(),
            definer.replace("DEFINER=`root`@`%`", "DEFINER=CURRENT_USER")
        );

        // A line of exactly the cap, and a long last line without a line break.
        let exact = b"0123456789abcdef\n0123456789abcdefXYZ";
        let (passed, result) = filtered(exact, 16, &mut |l, out| out.extend_from_slice(l));
        result.unwrap();
        assert_eq!(passed, exact);
    }

    #[test]
    fn an_answer_for_a_long_line_that_is_not_a_line_is_refused() {
        let input = format!("{}\nnext\n", "z".repeat(50));
        let (passed, result) = filtered(input.as_bytes(), 8, &mut |l, out| {
            out.extend_from_slice(&l[..l.len() - 1]);
        });
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("more than 8 bytes")
        );
        assert!(passed.is_empty());
    }

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    }

    #[test]
    fn a_file_is_replaced_whole_with_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.env");
        let p = path.to_str().unwrap();
        System.write_file(p, b"A=1\n", 0o600).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"A=1\n");
        assert_eq!(mode(&path), 0o600);
        System.write_file(p, b"A=2\n", 0o640).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"A=2\n");
        assert_eq!(mode(&path), 0o640);
        // No temporary file stays behind.
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["host.env"]);
    }

    #[test]
    fn a_link_in_place_of_the_temporary_file_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("shadow");
        std::fs::write(&victim, b"untouched").unwrap();
        // A link to an existing file, and a dangling one, which O_CREAT alone would create through.
        let tmp = dir.path().join(".x.tmp");
        symlink(&victim, &tmp).unwrap();
        let mut f = new_private_file(&tmp, 0o600).unwrap();
        f.write_all(b"new").unwrap();
        drop(f);
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert!(
            !std::fs::symlink_metadata(&tmp)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&tmp).unwrap(), b"new");
        assert_eq!(mode(&tmp) & 0o077, 0);

        let missing = dir.path().join("created-through-the-link");
        let dangling = dir.path().join(".y.tmp");
        symlink(&missing, &dangling).unwrap();
        new_private_file(&dangling, 0o600).unwrap();
        assert!(!missing.exists());

        // The target itself a link: the rename replaces the link, never the file it points to.
        let target = dir.path().join("my.cnf");
        symlink(&victim, &target).unwrap();
        System
            .write_file(target.to_str().unwrap(), b"[mysqld]\n", 0o644)
            .unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert_eq!(std::fs::read(&target).unwrap(), b"[mysqld]\n");
        assert!(
            !std::fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}
