//! Where a module writes its lines: the job's log, or the terminal of an operator.

use std::io::{self, Write as _};

use chrono::Utc;
use coolify_dbhost::jobs::{Level, LogEntry};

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

/// The log of a job.
#[derive(Debug)]
pub struct JobLog<'a> {
    pub store: &'a Store,
    pub id: &'a str,
    pub component: &'static str,
}

impl Sink for JobLog<'_> {
    fn line(&self, level: Level, msg: &str) -> io::Result<()> {
        self.store.append(
            self.id,
            &LogEntry {
                ts: Utc::now(),
                level,
                component: self.component.to_owned(),
                msg: msg.to_owned(),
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
