//! Where a module writes its lines: the job's log, or the terminal of an operator.

use std::io::{self, Write as _};

use chrono::Utc;
use coolify_dbhost::jobs::{Level, LogEntry, Progress};

use crate::store::Store;

pub trait Sink {
    fn line(&self, level: Level, msg: &str) -> io::Result<()>;

    fn step(&self, msg: &str) -> io::Result<()> {
        self.line(Level::Step, msg)
    }
    fn ok(&self, msg: &str) -> io::Result<()> {
        self.line(Level::Ok, msg)
    }
    fn info(&self, msg: &str) -> io::Result<()> {
        self.line(Level::Info, msg)
    }
    fn warn(&self, msg: &str) -> io::Result<()> {
        self.line(Level::Warn, msg)
    }
    fn error(&self, msg: &str) -> io::Result<()> {
        self.line(Level::Error, msg)
    }
}

/// The log of a job. Every value in `secrets` is replaced before a line is written.
#[derive(Debug)]
pub struct JobLog<'a> {
    pub store: &'a Store,
    pub id: &'a str,
    pub component: &'static str,
    pub secrets: Vec<String>,
}

/// What a secret becomes in a log line.
pub const REDACTED: &str = "[redacted]";

impl<'a> JobLog<'a> {
    pub fn new(store: &'a Store, id: &'a str, component: &'static str) -> Self {
        Self {
            store,
            id,
            component,
            secrets: Vec::new(),
        }
    }

    /// Redacts these values; empty and very short ones are ignored, they would blank out ordinary words.
    pub fn redacting(mut self, secrets: impl IntoIterator<Item = String>) -> Self {
        self.secrets
            .extend(secrets.into_iter().filter(|s| s.len() >= 4));
        self
    }

    /// The same log under another component.
    pub fn component(&self, component: &'static str) -> JobLog<'a> {
        JobLog {
            store: self.store,
            id: self.id,
            component,
            secrets: self.secrets.clone(),
        }
    }

    fn clean(&self, msg: &str) -> String {
        let mut out = msg.to_owned();
        for s in &self.secrets {
            out = out.replace(s.as_str(), REDACTED);
        }
        out
    }

    /// A step that marks progress: "Component 3 of 6 · MySQL".
    pub fn progress(&self, msg: &str, done: u32, total: u32) -> io::Result<()> {
        self.store.append(
            self.id,
            &LogEntry {
                ts: Utc::now(),
                level: Level::Step,
                component: self.component.to_owned(),
                msg: self.clean(msg),
                progress: Some(Progress { done, total }),
            },
        )
    }
}

impl Sink for JobLog<'_> {
    fn line(&self, level: Level, msg: &str) -> io::Result<()> {
        self.store.append(
            self.id,
            &LogEntry {
                ts: Utc::now(),
                level,
                component: self.component.to_owned(),
                msg: self.clean(msg),
                progress: None,
            },
        )
    }
}

/// Standard error, as the deployer's `log_*` print: `==> step`, then `[component] LEVEL message`.
#[derive(Debug)]
pub struct Terminal {
    pub component: &'static str,
}

impl Sink for Terminal {
    fn line(&self, level: Level, msg: &str) -> io::Result<()> {
        let mut err = io::stderr().lock();
        match level {
            Level::Step => writeln!(err, "\n==> {msg}"),
            _ => writeln!(err, "[{}] {:<5} {msg}", self.component, level.label()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;

    /// The lines a module wrote, for the tests.
    #[derive(Debug, Default)]
    pub struct Lines(pub RefCell<Vec<(Level, String)>>);

    impl Lines {
        /// `level message` per line.
        pub fn text(&self) -> String {
            self.0
                .borrow()
                .iter()
                .map(|(l, m)| format!("{} {m}\n", l.as_str()))
                .collect()
        }

        pub fn has(&self, level: Level, part: &str) -> bool {
            self.0
                .borrow()
                .iter()
                .any(|(l, m)| *l == level && m.contains(part))
        }
    }

    impl Sink for Lines {
        fn line(&self, level: Level, msg: &str) -> io::Result<()> {
            self.0.borrow_mut().push((level, msg.to_owned()));
            Ok(())
        }
    }
}
