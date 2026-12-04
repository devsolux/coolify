//! A server for the tests: files in memory, and programs that answer what the test scripted. Every call is recorded
//! with its arguments and stdin, so a test reads what the agent did. Thread-safe, so coolify-rs's tests can put it
//! behind their transport (feature `testing`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::host::{Host, Output};

#[derive(Debug, Default)]
pub struct Fake {
    /// Path to content and mode.
    pub files: Mutex<BTreeMap<String, (String, u32)>>,
    pub dirs: Mutex<BTreeMap<String, u32>>,
    /// The entry with the longest key the command line starts with answers; anything else succeeds silently.
    pub answers: Mutex<Vec<(String, Output)>>,
    /// Answers for command lines that contain a part, for programs whose start varies (restic's container name):
    /// the longest matching part answers before any prefix.
    pub inner: Mutex<Vec<(String, Output)>>,
    /// Answers for calls whose stdin contains a part, for one statement among many that share a command line (every
    /// SQL of the superuser): the longest matching part answers before anything else.
    pub by_stdin: Mutex<Vec<(String, Output)>>,
    /// Like `by_stdin`, but each answers one call only, in the order scripted, before any other answer: for the same
    /// statement answering differently before and after another one.
    pub once_by_stdin: Mutex<Vec<(String, Output)>>,
    /// Every command line, `program arg arg`, in order.
    pub calls: Mutex<Vec<String>>,
    /// The stdin of each call that had one, by command line.
    pub stdin: Mutex<Vec<(String, String)>>,
    pub missing_tools: Vec<&'static str>,
    pub slept: Mutex<Duration>,
    /// coolify-rs connects again while the agent waits, as its keep-alive does during a change of SSH or the
    /// firewall: every wait confirms the lockout guard.
    pub reconnects: AtomicBool,
}

impl Fake {
    pub fn file(&self, path: &str, content: &str) -> &Self {
        self.files
            .lock()
            .unwrap()
            .insert(path.to_owned(), (content.to_owned(), 0o644));
        self
    }

    pub fn content(&self, path: &str) -> Option<String> {
        self.files.lock().unwrap().get(path).map(|(c, _)| c.clone())
    }

    pub fn mode(&self, path: &str) -> Option<u32> {
        self.files.lock().unwrap().get(path).map(|(_, m)| *m)
    }

    /// Scripts the answer of every command line that starts with `prefix`.
    pub fn answer(&self, prefix: &str, code: i32, stdout: &str) -> &Self {
        self.answers.lock().unwrap().push((
            prefix.to_owned(),
            Output {
                code: Some(code),
                stdout: stdout.to_owned(),
                stderr: String::new(),
            },
        ));
        self
    }

    /// Scripts the answer of every command line that contains `part`.
    pub fn answer_inner(&self, part: &str, code: i32, stdout: &str) -> &Self {
        self.inner.lock().unwrap().push((
            part.to_owned(),
            Output {
                code: Some(code),
                stdout: stdout.to_owned(),
                stderr: String::new(),
            },
        ));
        self
    }

    /// Scripts the answer of every call whose stdin contains `part`.
    pub fn answer_stdin(&self, part: &str, code: i32, stdout: &str, stderr: &str) -> &Self {
        self.by_stdin.lock().unwrap().push((
            part.to_owned(),
            Output {
                code: Some(code),
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
            },
        ));
        self
    }

    /// Scripts the answer of the next call whose stdin contains `part`, once.
    pub fn answer_stdin_once(&self, part: &str, code: i32, stdout: &str) -> &Self {
        self.once_by_stdin.lock().unwrap().push((
            part.to_owned(),
            Output {
                code: Some(code),
                stdout: stdout.to_owned(),
                stderr: String::new(),
            },
        ));
        self
    }

    /// Scripts a failure with a message on stderr.
    pub fn fail(&self, prefix: &str, stderr: &str) -> &Self {
        self.answers.lock().unwrap().push((
            prefix.to_owned(),
            Output {
                code: Some(1),
                stdout: String::new(),
                stderr: stderr.to_owned(),
            },
        ));
        self
    }

    pub fn ran(&self, prefix: &str) -> bool {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with(prefix))
    }

    pub fn count(&self, prefix: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with(prefix))
            .count()
    }

    /// The position of the first call that starts with `prefix`.
    pub fn position(&self, prefix: &str) -> Option<usize> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .position(|c| c.starts_with(prefix))
    }

    pub fn stdin_of(&self, prefix: &str) -> Option<String> {
        self.stdin
            .lock()
            .unwrap()
            .iter()
            .find(|(c, _)| c.starts_with(prefix))
            .map(|(_, s)| s.clone())
    }
}

impl Host for Fake {
    fn read_file(&self, path: &str) -> io::Result<String> {
        self.content(path)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn open_file(&self, path: &str) -> io::Result<(u64, Box<dyn io::Read + '_>)> {
        let bytes = self.read_file(path)?.into_bytes();
        Ok((bytes.len() as u64, Box::new(io::Cursor::new(bytes))))
    }

    fn run(&self, program: &str, args: &[&str], stdin: Option<&[u8]>) -> io::Result<Output> {
        let line = std::iter::once(program)
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
            .join(" ");
        self.calls.lock().unwrap().push(line.clone());
        if let Some(input) = stdin {
            let input = String::from_utf8_lossy(input).into_owned();
            let once = {
                let mut once = self.once_by_stdin.lock().unwrap();
                once.iter()
                    .position(|(part, _)| input.contains(part.as_str()))
                    .map(|i| once.remove(i).1)
            };
            let by_stdin = self
                .by_stdin
                .lock()
                .unwrap()
                .iter()
                .enumerate()
                .filter(|(_, (part, _))| input.contains(part.as_str()))
                .max_by_key(|(i, (part, _))| (part.len(), *i))
                .map(|(_, (_, out))| out.clone());
            self.stdin.lock().unwrap().push((line.clone(), input));
            if let Some(out) = once.or(by_stdin) {
                return Ok(out);
            }
        }
        let inner = self
            .inner
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(_, (part, _))| line.contains(part.as_str()))
            .max_by_key(|(i, (part, _))| (part.len(), *i))
            .map(|(_, (_, out))| out.clone());
        if let Some(out) = inner {
            return Ok(out);
        }
        // The longest matching prefix answers; of equal ones, the one scripted last.
        let answer = self
            .answers
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(_, (prefix, _))| line.starts_with(prefix.as_str()))
            .max_by_key(|(i, (prefix, _))| (prefix.len(), *i))
            .map(|(_, (_, out))| out.clone());
        Ok(answer.unwrap_or(Output {
            code: Some(0),
            ..Output::default()
        }))
    }

    fn has_tool(&self, name: &str) -> bool {
        !self.missing_tools.contains(&name)
    }

    fn write_file(&self, path: &str, contents: &[u8], mode: u32) -> io::Result<()> {
        self.files.lock().unwrap().insert(
            path.to_owned(),
            (String::from_utf8_lossy(contents).into_owned(), mode),
        );
        Ok(())
    }

    fn exists(&self, path: &str) -> bool {
        self.files.lock().unwrap().contains_key(path)
            || self.dirs.lock().unwrap().contains_key(path)
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        self.files.lock().unwrap().remove(path);
        Ok(())
    }

    fn create_dir(&self, path: &str, mode: u32) -> io::Result<()> {
        self.dirs.lock().unwrap().insert(path.to_owned(), mode);
        Ok(())
    }

    fn set_mode(&self, path: &str, mode: u32) -> io::Result<()> {
        if let Some(entry) = self.files.lock().unwrap().get_mut(path) {
            entry.1 = mode;
        } else if let Some(m) = self.dirs.lock().unwrap().get_mut(path) {
            *m = mode;
        }
        Ok(())
    }

    /// Both command lines are recorded in order, and each takes the answer scripted for it. The producer's stdout does
    /// not reach the consumer's stdin: a test asserts on the two calls.
    fn pipe(
        &self,
        producer: (&str, &[&str]),
        consumer: (&str, &[&str]),
    ) -> io::Result<(Output, Output)> {
        let mut made = self.run(producer.0, producer.1, None)?;
        made.stdout.clear();
        let taken = self.run(consumer.0, consumer.1, None)?;
        Ok((made, taken))
    }

    /// The producer's scripted stdout passes line by line through `each`; what comes out is the consumer's stdin, so a
    /// test reads it with [`Fake::stdin_of`].
    fn stream(
        &self,
        producer: (&str, &[&str]),
        each: &mut dyn FnMut(&[u8], &mut Vec<u8>),
        consumer: Option<(&str, &[&str])>,
    ) -> io::Result<(Output, Output)> {
        let mut made = self.run(producer.0, producer.1, None)?;
        let text = std::mem::take(&mut made.stdout);
        let mut passed = Vec::new();
        let mut out = Vec::new();
        for line in text.split_inclusive('\n') {
            out.clear();
            each(line.as_bytes(), &mut out);
            passed.extend_from_slice(&out);
        }
        let taken = match consumer {
            Some((program, args)) => self.run(program, args, Some(&passed))?,
            None => Output {
                code: Some(0),
                ..Output::default()
            },
        };
        Ok((made, taken))
    }

    fn sleep(&self, d: Duration) {
        *self.slept.lock().unwrap() += d;
        if self.reconnects.load(Ordering::SeqCst) {
            let _ = crate::lockout::confirm(self);
        }
    }
}
