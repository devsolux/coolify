//! One setup component, run the same way by a job, a recovery and an operator at the terminal.

use std::io;

use coolify_dbhost::config::{Config, Module};

use crate::host::Host;
use crate::log::Sink;
use crate::postgresql::FromBackup;
use crate::{backups, harden, monitoring, mysql, postgresql, preflight, redis, settings};

/// What a component run depends on besides the component.
#[derive(Clone, Copy)]
pub struct Run<'a> {
    pub host: &'a dyn Host,
    pub config: &'a Config,
    /// `SSH_CONNECTION` of the request that started the job: the lockout guard is on when it is set.
    pub ssh_connection: Option<&'a str>,
    /// The job, or `terminal`.
    pub job: &'a str,
    /// A change that needs a restart is applied at once instead of in the maintenance window.
    pub apply_now: bool,
    /// A recovery: PostgreSQL starts from the backups.
    pub from_backup: Option<&'a FromBackup>,
}

impl std::fmt::Debug for Run<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Run")
            .field("job", &self.job)
            .field("apply_now", &self.apply_now)
            .field("from_backup", &self.from_backup)
            .finish_non_exhaustive()
    }
}

/// The component a module's lines are written under.
pub fn component(m: Module) -> &'static str {
    match m {
        Module::Preflight => preflight::COMPONENT,
        Module::Harden => harden::COMPONENT,
        Module::Mysql => mysql::COMPONENT,
        Module::Postgresql => postgresql::COMPONENT,
        Module::Redis => redis::COMPONENT,
        Module::Backups => backups::COMPONENT,
        Module::Monitoring => monitoring::COMPONENT,
    }
}

/// Runs `m`; false when it found a problem it reported.
pub fn run(r: &Run, log: &dyn Sink, m: Module) -> io::Result<bool> {
    match m {
        Module::Preflight => preflight::run(r.host, log, Some(r.config)),
        Module::Harden => harden::run(&harden::Ctx {
            host: r.host,
            log,
            config: r.config,
            ssh_connection: r.ssh_connection,
            job: r.job,
        }),
        Module::Mysql => {
            let facts = settings::facts(r.host);
            mysql::run(&mysql::Ctx {
                host: r.host,
                log,
                config: r.config,
                facts: &facts,
                apply_now: r.apply_now,
            })
        }
        Module::Postgresql => {
            let facts = settings::facts(r.host);
            postgresql::run(&postgresql::Ctx {
                host: r.host,
                log,
                config: r.config,
                facts: &facts,
                apply_now: r.apply_now,
                from_backup: r.from_backup,
            })
        }
        Module::Redis => redis::run(r.host, log, r.config, r.apply_now),
        Module::Backups => backups::run(r.host, log, r.config),
        Module::Monitoring => monitoring::run(r.host, log, r.config),
    }
}
