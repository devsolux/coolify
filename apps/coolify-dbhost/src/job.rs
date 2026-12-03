//! `coolify-dbhost job run <id>`: what the job's systemd unit runs.

use std::io;
use std::net::IpAddr;

use chrono::Utc;
use coolify_dbhost::config::{Config, KEYS, Module};
use coolify_dbhost::jobs::JobState;
use coolify_dbhost::paths;
use coolify_dbhost::projects::Engine;
use coolify_dbhost::protocol::{Action, Request};
use coolify_dbhost::settings::{Mode, Proposal};

use crate::host::Host;
use crate::log::{JobLog, Sink as _};
use crate::store::Store;
use crate::{backup, backups, firewall, harden, lock, ops, postgresql, redis, settings};

/// The argument `rpc` sets from the connection's `SSH_CONNECTION`, which systemd-run does not pass on.
pub const SSH_CONNECTION_ARG: &str = "ssh_connection";

/// Runs a queued job to its end and records the outcome. Returns the final state.
pub fn run(store: &Store, host: &dyn Host, id: &str) -> io::Result<JobState> {
    run_with_lock(store, host, id, paths::SETUP_LOCK)
}

/// [`run`] with the setup lock at `setup_lock`. The data lock is the real one with the real setup lock, and
/// `data.lock` beside any other, so a test keeps both in a directory of its own.
pub fn run_with_lock(
    store: &Store,
    host: &dyn Host,
    id: &str,
    setup_lock: &str,
) -> io::Result<JobState> {
    let mut status = store
        .status(id)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such job"))?;
    if status.state != JobState::Queued {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the job has already run",
        ));
    }
    let request = store.take_request(id)?;
    status.state = JobState::Running;
    status.started_at = Some(Utc::now());
    store.save(&status)?;

    // Every secret the job could print: the request's, and those of the settings on the server.
    let mut secrets: Vec<String> = request
        .secrets
        .keys()
        .filter_map(|k| request.secrets.get(k).map(str::to_owned))
        .collect();
    if let Ok(env) = settings::read(host) {
        secrets.extend(
            KEYS.iter()
                .filter(|k| k.secret)
                .filter_map(|k| env.get(k.name).map(str::to_owned)),
        );
    }
    let log = JobLog::new(store, id, component(request.action, &request)).redacting(secrets);
    let started = status.clone();
    let set_state = |state: JobState| {
        let mut s = started.clone();
        s.state = state;
        let _ = store.save(&s);
    };
    let data_lock = if setup_lock == paths::SETUP_LOCK {
        paths::DATA_LOCK.to_owned()
    } else {
        std::path::Path::new(setup_lock)
            .with_file_name("data.lock")
            .to_string_lossy()
            .into_owned()
    };
    let result = std::cell::RefCell::new(None);
    let outcome = Job {
        host,
        log: &log,
        request: &request,
        set_state: &set_state,
        setup_lock,
        data_lock: &data_lock,
        result: &result,
    }
    .run();
    let passed = match outcome {
        Ok(passed) => passed,
        Err(e) => {
            log.error(&e.to_string())?;
            false
        }
    };
    status.state = if passed {
        JobState::Succeeded
    } else {
        JobState::Failed
    };
    status.exit_code = Some(if passed { 0 } else { 1 });
    status.finished_at = Some(Utc::now());
    status.result = result.into_inner();
    store.save(&status)?;
    Ok(status.state)
}

fn component(action: Action, request: &Request) -> &'static str {
    match action {
        Action::Preflight => crate::preflight::COMPONENT,
        Action::FirewallAllow | Action::FirewallDeny => firewall::COMPONENT,
        Action::Module => match request.str_arg("module").ok().and_then(Module::parse) {
            Some(m) => module_component(m),
            None => "setup",
        },
        Action::SettingsSet => "settings",
        Action::DatabaseCreate | Action::DatabaseTest | Action::DatabaseRotate => {
            match request.str_arg("engine").ok() {
                Some("postgresql") => "postgresql",
                Some("redis") => "redis",
                _ => crate::mysql::COMPONENT,
            }
        }
        Action::DatabaseAllow | Action::DatabaseDeny | Action::DatabaseResize => redis::COMPONENT,
        Action::DatabaseDelete => match request.str_arg("engine").ok() {
            Some("postgresql") => "postgresql",
            Some("redis") => "redis",
            _ => crate::mysql::COMPONENT,
        },
        Action::BackupRun
        | Action::BackupVerify
        | Action::BackupSync
        | Action::BackupFreeSpace
        | Action::BackupUnpause => backup::COMPONENT,
        Action::KeySaved => backups::COMPONENT,
        Action::Restore | Action::DatabaseExport | Action::DatabaseImport => {
            crate::restore::COMPONENT
        }
        Action::MaintenanceRun => crate::maintenance::COMPONENT,
        Action::AlertTest => crate::alert::COMPONENT,
        Action::Recover => crate::recover::COMPONENT,
        Action::Remove => crate::remove::COMPONENT,
        _ => "setup",
    }
}

fn module_component(m: Module) -> &'static str {
    crate::modules::component(m)
}

fn engine_component(engine: Engine) -> &'static str {
    match engine {
        Engine::Mysql => crate::mysql::COMPONENT,
        Engine::Postgresql => postgresql::COMPONENT,
        Engine::Redis => redis::COMPONENT,
    }
}

fn invalid(e: coolify_dbhost::protocol::AgentError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, e.message)
}

struct Job<'a> {
    host: &'a dyn Host,
    log: &'a JobLog<'a>,
    request: &'a Request,
    /// Records `waiting` while a lock is taken, and `running` again once the job has it.
    set_state: &'a dyn Fn(JobState),
    setup_lock: &'a str,
    data_lock: &'a str,
    /// What the job leaves for coolify-rs beside its log: the safety copies of a restore, the file of an export.
    result: &'a std::cell::RefCell<Option<serde_json::Value>>,
}

impl Job<'_> {
    fn ssh_connection(&self) -> Option<&str> {
        self.request
            .args
            .get(SSH_CONNECTION_ARG)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    }

    fn client(&self) -> Option<IpAddr> {
        ops::client(self.ssh_connection())
    }

    /// Apply Now: a change that needs a restart is applied at once instead of in the maintenance window.
    fn apply_now(&self) -> bool {
        self.request.bool_arg("apply_now").unwrap_or(false)
    }

    fn setup_lock(&self) -> io::Result<lock::Held> {
        self.lock(self.setup_lock, lock::MAX_WAIT)
    }

    /// The lock of everything that reads or changes the databases' data, with database-deployer's waits: an hour
    /// for a backup, its check and the copy to S3, ten minutes for a delete, a minute to free space.
    fn data_lock(&self, wait: std::time::Duration) -> io::Result<lock::Held> {
        self.lock(self.data_lock, wait)
    }

    fn lock(&self, path: &str, wait: std::time::Duration) -> io::Result<lock::Held> {
        let mut waited = false;
        let held = lock::acquire(path, wait, &mut || {
            waited = true;
            (self.set_state)(JobState::Waiting);
            let _ = self.log.info("waiting for another task to finish");
        })?;
        if waited {
            (self.set_state)(JobState::Running);
        }
        Ok(held)
    }

    fn proposal(&self, mode: Mode) -> io::Result<Proposal> {
        match ops::proposal(self.host, self.request, mode, self.client()) {
            Ok((p, _)) => Ok(p),
            Err(Ok(problems)) => {
                for p in &problems {
                    self.log.error(&p.message)?;
                }
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    coolify_dbhost::config::summary(&problems),
                ))
            }
            Err(Err(e)) => Err(io::Error::other(e.message)),
        }
    }

    fn run(&self) -> io::Result<bool> {
        match self.request.action {
            Action::Preflight => {
                let config = if self.request.args.contains_key("values") {
                    Some(self.proposal(Mode::Enroll)?.config)
                } else if settings::exists(self.host) {
                    Some(settings::load(self.host)?.1)
                } else {
                    None
                };
                crate::preflight::run(self.host, self.log, config.as_ref())
            }
            Action::Enroll => {
                let _held = self.setup_lock()?;
                if ops::enrolled(self.host) {
                    return Err(io::Error::other(
                        "this server is already a database host; a host removed from coolify-rs is not added again",
                    ));
                }
                let p = self.proposal(Mode::Enroll)?;
                settings::write(self.host, &p.env)?;
                self.log.ok(&format!("wrote {}", paths::HOST_ENV))?;
                let modules: Vec<Module> = Module::ALL
                    .into_iter()
                    .filter(|m| ops::available(*m))
                    .collect();
                if !self.run_modules(&modules, &p.config)? {
                    return Ok(false);
                }
                self.host.create_dir(paths::STATE_DIR, 0o700)?;
                self.host.write_file(
                    &ops::enrolled_marker(),
                    Utc::now().to_rfc3339().as_bytes(),
                    0o600,
                )?;
                self.log.step("Result")?;
                self.log.ok("the database host is set up")?;
                Ok(true)
            }
            Action::SettingsSet => {
                let _held = self.setup_lock()?;
                let p = self.proposal(Mode::Settings)?;
                settings::write(self.host, &p.env)?;
                self.log.ok(&if p.changed.is_empty() {
                    "nothing changed".to_owned()
                } else {
                    format!("saved: {}", p.changed.join(", "))
                })?;
                let (run, skipped): (Vec<Module>, Vec<Module>) =
                    p.modules.iter().partition(|m| ops::available(**m));
                for m in skipped {
                    self.log.info(&format!(
                        "{} is not set up on this server; the change applies when it is",
                        m.title()
                    ))?;
                }
                if !self.run_modules(&run, &p.config)? {
                    return Ok(false);
                }
                // The engines' allowed addresses live in the port guard.
                if self
                    .host
                    .exists(&format!("/etc/systemd/system/{}", harden::FIREWALL_UNIT))
                {
                    firewall::apply(
                        self.host,
                        &self.log.component(firewall::COMPONENT),
                        &p.config,
                    )?;
                }
                Ok(true)
            }
            Action::Module => {
                let module = self
                    .request
                    .str_arg("module")
                    .ok()
                    .and_then(Module::parse)
                    .filter(|m| ops::available(*m))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "not a component of this agent")
                    })?;
                let _held = self.setup_lock()?;
                let (_, config, _) = settings::load(self.host)?;
                self.run_modules(&[module], &config)
            }
            Action::FirewallAllow | Action::FirewallDeny => {
                let _held = self.setup_lock()?;
                let (_, config, _) = settings::load(self.host)?;
                let port = self
                    .request
                    .str_arg("port")
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.message))?;
                if self.request.action == Action::FirewallAllow {
                    let sources = ops::sources_arg(self.request)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.message))?;
                    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
                    firewall::allow(self.host, self.log, &config, port, &refs)?;
                } else {
                    firewall::deny(self.host, self.log, &config, port)?;
                }
                Ok(true)
            }
            Action::DatabaseCreate => {
                let _held = self.setup_lock()?;
                let (_, config, facts) = settings::load(self.host)?;
                let proposal = ops::create_args(self.request, &config, &facts).map_err(invalid)?;
                let mut passed = true;
                for engine in &proposal.engines {
                    let log = self.log.component(engine_component(*engine));
                    ops::create(self.host, &log, &config, &proposal, *engine)?;
                    if let Err(e) = ops::test(self.host, &log, &config, &proposal.name, *engine) {
                        log.error(&e.to_string())?;
                        log.error(&format!(
                            "the self-test of project {} failed",
                            proposal.name
                        ))?;
                        passed = false;
                    }
                }
                if passed {
                    self.log.step("Result")?;
                    self.log
                        .ok(&format!("project {} is ready", proposal.name))?;
                }
                Ok(passed)
            }
            Action::DatabaseTest => {
                let _held = self.setup_lock()?;
                let (_, config, _) = settings::load(self.host)?;
                let (name, engine) = ops::project_args(self.request, &config).map_err(invalid)?;
                let log = self.log.component(engine_component(engine));
                match ops::test(self.host, &log, &config, &name, engine) {
                    Ok(()) => Ok(true),
                    Err(e) => {
                        log.error(&e.to_string())?;
                        Ok(false)
                    }
                }
            }
            Action::DatabaseRotate => {
                let _held = self.setup_lock()?;
                let (_, config, _) = settings::load(self.host)?;
                let (name, engine) = ops::project_args(self.request, &config).map_err(invalid)?;
                if !self.request.confirmed(&name) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the project name was not confirmed",
                    ));
                }
                let log = self.log.component(engine_component(engine));
                ops::rotate(self.host, &log, &config, &name, engine)?;
                Ok(true)
            }
            Action::DatabaseAllow => {
                let _held = self.setup_lock()?;
                let (_, config, _) = settings::load(self.host)?;
                let (name, port, sources) =
                    ops::allow_args(self.host, self.request, &config).map_err(invalid)?;
                redis::allow(self.host, self.log, &config, &name, port, &sources)?;
                Ok(true)
            }
            Action::DatabaseDeny => {
                let _held = self.setup_lock()?;
                let (_, config, _) = settings::load(self.host)?;
                let name = self.request.str_arg("project").map_err(invalid)?;
                redis::deny(self.host, self.log, &config, name)?;
                Ok(true)
            }
            Action::DatabaseResize => {
                let _held = self.setup_lock()?;
                let (_, config, _) = settings::load(self.host)?;
                let (name, mb) = ops::resize_args(self.host, self.request).map_err(invalid)?;
                redis::resize(self.host, self.log, &config, &name, mb)?;
                Ok(true)
            }
            Action::DatabaseDelete => {
                let _held = self.setup_lock()?;
                let (_, config, _) = settings::load(self.host)?;
                let (name, engine) = ops::project_args(self.request, &config).map_err(invalid)?;
                if !self.request.confirmed(&name) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the project name was not confirmed",
                    ));
                }
                // A PostgreSQL project is its role and its database, a Redis its container: both go with their data.
                let drop =
                    self.request.bool_arg("drop").map_err(invalid)? || engine != Engine::Mysql;
                let _data = self.data_lock(std::time::Duration::from_secs(600))?;
                let log = self.log.component(engine_component(engine));
                backup::delete(self.host, &log, &config, &name, engine, drop)?;
                Ok(true)
            }
            Action::BackupRun
            | Action::BackupVerify
            | Action::BackupSync
            | Action::BackupFreeSpace => {
                let (_, config, _) = settings::load(self.host)?;
                let wait = if self.request.action == Action::BackupFreeSpace {
                    std::time::Duration::from_secs(60)
                } else {
                    std::time::Duration::from_secs(3600)
                };
                let _data = self.data_lock(wait)?;
                let b = backup::Backup::new(self.host, &config, self.log);
                match self.request.action {
                    Action::BackupRun => b.run()?,
                    Action::BackupVerify => {
                        let run = ops::run_arg(self.request).map_err(invalid)?;
                        b.verify(run.as_deref())?;
                    }
                    Action::BackupSync => b.sync()?,
                    _ => {
                        if !b.restic().free_space()? {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
            Action::BackupUnpause => {
                crate::restic::unpause_all(self.host)?;
                self.log.ok("no Redis is frozen")?;
                Ok(true)
            }
            Action::KeySaved => {
                let _held = self.setup_lock()?;
                backups::key_saved(self.host, self.log)?;
                Ok(true)
            }
            Action::Restore => {
                let spec = ops::restore_args(self.host, self.request).map_err(invalid)?;
                if !self.request.confirmed(&spec.confirmation()) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the restore was not confirmed",
                    ));
                }
                let (_, config, _) = settings::load(self.host)?;
                let _data = self.data_lock(std::time::Duration::from_secs(3600))?;
                let restore = crate::restore::Restore::new(self.host, &config, self.log);
                let done = restore.run(&spec);
                self.keep(&restore.outcome());
                done?;
                Ok(true)
            }
            Action::DatabaseExport => {
                let (engine, db, bytes) =
                    ops::export_args(self.host, self.request).map_err(invalid)?;
                let (_, config, _) = settings::load(self.host)?;
                let file = crate::restore::Restore::new(self.host, &config, self.log)
                    .export(engine, &db, bytes)?;
                *self.result.borrow_mut() = Some(file);
                Ok(true)
            }
            Action::MaintenanceRun => {
                let options = ops::maintenance_args(self.request).map_err(invalid)?;
                let (_, config, _) = settings::load(self.host)?;
                // The order every job takes the two locks in: setup, then data.
                let _setup = self.setup_lock()?;
                let _data = if options.mode == crate::maintenance::Mode::Window {
                    Some(self.data_lock(std::time::Duration::from_secs(3600))?)
                } else {
                    None
                };
                crate::maintenance::Maintenance::new(self.host, self.log, &config, options)
                    .run()?;
                Ok(true)
            }
            Action::AlertTest => {
                let (_, config, _) = settings::load(self.host)?;
                Ok(crate::alert::test(self.host, self.log, &config)?)
            }
            Action::DatabaseImport => {
                let (engine, db, path) =
                    ops::import_args(self.host, self.request).map_err(invalid)?;
                if !self.request.confirmed(&db) {
                    let _ = self.host.remove_file(&path);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the database name was not confirmed",
                    ));
                }
                let (_, config, _) = settings::load(self.host)?;
                let _data = self.data_lock(std::time::Duration::from_secs(3600))?;
                let restore = crate::restore::Restore::new(self.host, &config, self.log);
                let done = restore.import(engine, &db, &path);
                self.keep(&restore.outcome());
                done?;
                Ok(true)
            }
            Action::Recover => {
                let input = crate::recover::input(self.host, self.request, self.client())
                    .map_err(invalid)?;
                // The order every job takes the two locks in: setup, then data.
                let _setup = self.setup_lock()?;
                let _data = self.data_lock(std::time::Duration::from_secs(3600))?;
                crate::recover::Recovery {
                    h: self.host,
                    log: self.log,
                    from: input.from,
                    input: Some(&input),
                    run: input.run.clone(),
                    client: self.client(),
                    platform: true,
                }
                .run(&|m, config, from_backup| {
                    let log = self.log.component(module_component(m));
                    crate::modules::run(&self.module_run(config, from_backup), &log, m)
                })
            }
            Action::AgentUpdate => {
                let _held = self.setup_lock()?;
                let (_, config, _) = settings::load(self.host)?;
                self.log.ok(&format!(
                    "coolify-dbhost {} is installed; every component runs with it",
                    coolify_dbhost::VERSION
                ))?;
                let modules: Vec<Module> = Module::ALL
                    .into_iter()
                    .filter(|m| ops::available(*m))
                    .collect();
                self.run_modules(&modules, &config)
            }
            Action::Remove => {
                let options = crate::remove::options(self.request).map_err(invalid)?;
                let _setup = self.setup_lock()?;
                let _data = self.data_lock(std::time::Duration::from_secs(3600))?;
                let (_, config, _) = settings::load(self.host)?;
                let delete_agent = crate::remove::run(self.host, self.log, &config, options)?;
                *self.result.borrow_mut() =
                    Some(serde_json::json!({ "delete_agent": delete_agent }));
                Ok(true)
            }
            other => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a job", other.as_str()),
            )),
        }
    }

    /// Keeps a restore's outcome as the job's result, also when the restore failed: its safety copies are what undoes it.
    fn keep(&self, outcome: &crate::restore::Outcome) {
        if let Ok(v) = serde_json::to_value(outcome) {
            *self.result.borrow_mut() = Some(v);
        }
    }

    /// How this job runs a component.
    fn module_run<'b>(
        &'b self,
        config: &'b Config,
        from_backup: Option<&'b crate::postgresql::FromBackup>,
    ) -> crate::modules::Run<'b> {
        crate::modules::Run {
            host: self.host,
            config,
            ssh_connection: self.ssh_connection(),
            job: self.log.id,
            apply_now: self.apply_now(),
            from_backup,
        }
    }

    /// Runs components in order, each under its own name, with "Component 2 of 3" progress.
    fn run_modules(&self, modules: &[Module], config: &Config) -> io::Result<bool> {
        let total = u32::try_from(modules.len()).unwrap_or(u32::MAX);
        for (i, m) in modules.iter().enumerate() {
            let log = self.log.component(module_component(*m));
            let done = u32::try_from(i).unwrap_or(0);
            log.progress(
                &format!("Component {} of {total} · {}", done + 1, m.title()),
                done,
                total,
            )?;
            let passed = crate::modules::run(&self.module_run(config, None), &log, *m)?;
            if !passed {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
