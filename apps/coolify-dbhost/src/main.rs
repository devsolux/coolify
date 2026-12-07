//! `coolify-dbhost`: the agent on a database host (ADR 0016).
//!
//! coolify-rs calls `rpc`; systemd calls `job run`. The other commands are the operator's path over SSH.

use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use chrono::Utc;
use coolify_dbhost::jobs::read_lines;
use coolify_dbhost::protocol::MAX_REQUEST_BYTES;
use coolify_dbhost::{PROTOCOL, VERSION, paths};
use coolify_dbhost_agent::host::{System, is_root};
use coolify_dbhost_agent::log::{Sink as _, Terminal};
use coolify_dbhost_agent::rpc::Agent;
use coolify_dbhost_agent::runner::Systemd;
use coolify_dbhost_agent::settings;
use coolify_dbhost_agent::store::Store;

const USAGE: &str = "usage: coolify-dbhost <command>

  version                          the agent's version and protocol
  preflight                        check this server and its settings, changing nothing
  deploy <component> [--apply-now] run a setup component again (preflight, harden, mysql, postgresql, redis, backups,
                                   monitoring)
  project list [--all] [--json]    the projects and their databases; --all: every database
  project create NAME [ENGINE...] [--prefix PREFIX] [--extensions A,B] [--connections N] [--memory MB] [--cache]
                                   a database and an account on each engine (mysql by default)
  project show NAME [ENGINE]       the connection details, password included
  project test NAME [ENGINE]       the self-test of the project's account
  project rotate NAME [ENGINE]     a new password, set at once
  project allow NAME SOURCE... [--port PORT]
                                   the project's Redis, reachable from these sources with TLS
  project deny NAME                the project's Redis, reachable on this server only
  project resize NAME MB           a new memory limit for the project's Redis
  project delete NAME ENGINE [--drop] [--yes]
                                   remove the project's account; --drop also its data, after a safety copy
  project export NAME [--engine E] [--to FILE|-]
                                   a dump of one database; by default into the exports directory
  project import NAME FILE|- [--engine E] [--yes]
                                   load a dump into a project's database, after a safety copy
  restore ITEM [--run RUN] [--from server|s3] [--as NEW] [--until 'YYYY-MM-DD HH:MM:SS'|latest] [--with-accounts] [--yes]
  restore --everything [--run RUN] [--from server|s3] [--yes]
                                   restore from the backups; ITEM: managed-mysql, managed-mysql/DB, managed-postgresql,
                                   managed-postgresql/DB, redis/NAME
  recover [RUN] [--from s3|server] [--skip-hardening] [--yes]
                                   recover a lost database host onto this new server from its backups, the newest by
                                   default; host.env and backup.key must be in place. --from server: a copy of the lost
                                   server's backup directory; --skip-hardening: the hardening is in place already
  backup run                       back up everything now (the daily timer runs this)
  backup list [--json]             the backups in each repository
  backup show [RUN] [--json]       a backup's parts and errors; the newest by default
  backup pitr [--json]             the restorable period of each engine
  backup sync                      copy this server's backups to S3
  backup verify [RUN]              check the repositories and test-restore one database (the weekly timer runs this)
  backup free-space                remove old backups on this server until enough of the disk is free
  backup unpause                   let go of any Redis a backup froze
  watchdog [run]                   the health checks once (the timer runs this every 5 minutes)
  watchdog status [--json]         the open problems and when the checks ran last
  maintenance [--skip-check] [--restart] [--certificates] [--cleanup-only]
                                   the maintenance window now (the weekly timer runs this); --certificates: renew the
                                   server certificates only; --cleanup-only: caches, unused images and old logs only
  alert test                       send a test message to the alert receiver
  alert unit NAME                  alert that a unit failed (OnFailure= runs this)
  status                           the host at a glance: containers, timers, certificates, firewall, projects,
                                   restorable period, newest backups, waiting restarts and health checks
  capacity [--json]                the memory and disk budget of this server
  firewall list                    published container ports and who can reach them
  firewall allow PORT[/udp] SOURCE...  open a published port for these sources
  firewall deny PORT[/udp]         close it again
  firewall apply | status | remove the container port guard
  job list                         the jobs of the last 14 days
  job status <id>                  a job's state and log
  rpc                              one request from coolify-rs, on stdin
  job run <id>                     run a queued job (systemd starts it)
  lockout rollback                 put back SSH and firewall settings nobody confirmed (a timer starts it)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    if matches!(argv.as_slice(), ["version"] | ["--version"]) {
        println!("coolify-dbhost {VERSION} ({PROTOCOL})");
        return ExitCode::SUCCESS;
    }
    if !is_root() {
        eprintln!("coolify-dbhost must run as root");
        return ExitCode::FAILURE;
    }
    let store = Store::new(Path::new(paths::STATE_DIR));
    let result = match argv.as_slice() {
        ["rpc"] => rpc(store),
        ["job", "run", id] => coolify_dbhost_agent::job::run(&store, &System, id).map(|state| {
            if state.is_final() && state != coolify_dbhost::jobs::JobState::Succeeded {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }),
        ["job", "list"] => job_list(&store),
        ["job", "status", id] => job_status(&store, id),
        ["preflight"] => preflight(),
        ["deploy", module] => deploy(module, false),
        ["deploy", module, "--apply-now"] => deploy(module, true),
        ["project", rest @ ..] => project(rest),
        ["status"] => status(),
        ["capacity"] => capacity(false),
        ["capacity", "--json"] => capacity(true),
        ["firewall", rest @ ..] => firewall(rest),
        ["backup", rest @ ..] => backup(rest),
        ["restore", rest @ ..] => restore(rest),
        ["recover", rest @ ..] => recover(rest),
        ["watchdog", rest @ ..] => watchdog(rest),
        ["maintenance", rest @ ..] => maintenance(rest),
        ["alert", rest @ ..] => alert(rest),
        ["lockout", "rollback"] => {
            let log = Terminal {
                component: "lockout",
            };
            coolify_dbhost_agent::lockout::rollback(&System, &log).map(|_| ExitCode::SUCCESS)
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    result.unwrap_or_else(|e| {
        eprintln!("coolify-dbhost: {e}");
        ExitCode::FAILURE
    })
}

fn rpc(store: Store) -> io::Result<ExitCode> {
    // Base64 of the largest request, with line breaks, and some room.
    let limit = (MAX_REQUEST_BYTES as u64 / 3 + 1) * 4 * 77 / 76 + 1024;
    let mut input = String::new();
    io::stdin().take(limit).read_to_string(&mut input)?;
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(paths::AGENT));
    let runner = Systemd { agent: exe.clone() };
    // Every request is a new connection: one after an SSH or firewall change proves coolify-rs still gets in.
    let _ = coolify_dbhost_agent::lockout::confirm(&System);
    let agent = Agent {
        store,
        host: &System,
        runner: &runner,
        exe,
        ssh_connection: std::env::var("SSH_CONNECTION")
            .ok()
            .filter(|s| !s.is_empty()),
    };
    let mut out = io::stdout().lock();
    agent.handle(&input, &mut out)?;
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

fn job_list(store: &Store) -> io::Result<ExitCode> {
    let mut out = io::stdout().lock();
    for job in store.list(Utc::now())? {
        writeln!(
            out,
            "{}  {:<10} {:<10} {}",
            job.id,
            job.state.as_str(),
            job.action.as_str(),
            job.created_at.format("%Y-%m-%d %H:%M:%S UTC")
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

fn job_status(store: &Store, id: &str) -> io::Result<ExitCode> {
    let Some(job) = store.status(id)? else {
        eprintln!("coolify-dbhost: there is no job {id}");
        return Ok(ExitCode::FAILURE);
    };
    let (lines, _) = read_lines(&store.log(id)?, 0);
    let log = Terminal { component: "job" };
    for line in lines {
        log.line(line.level, &line.msg)?;
    }
    println!("{} {} {}", job.id, job.action.as_str(), job.state.as_str());
    Ok(ExitCode::SUCCESS)
}

fn exit(passed: bool) -> ExitCode {
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn config() -> io::Result<coolify_dbhost::config::Config> {
    if !settings::exists(&System) {
        return Err(io::Error::other(format!(
            "{} does not exist; this server is not a database host yet",
            paths::HOST_ENV
        )));
    }
    Ok(settings::load(&System)?.1)
}

fn preflight() -> io::Result<ExitCode> {
    let log = Terminal {
        component: coolify_dbhost_agent::preflight::COMPONENT,
    };
    let config = if settings::exists(&System) {
        Some(settings::load(&System)?.1)
    } else {
        None
    };
    coolify_dbhost_agent::preflight::run(&System, &log, config.as_ref()).map(exit)
}

/// An operator's run, at the terminal: the lockout guard is off, as the operator is already connected.
fn deploy(module: &str, apply_now: bool) -> io::Result<ExitCode> {
    let module = coolify_dbhost::config::Module::parse(module)
        .filter(|m| coolify_dbhost_agent::ops::available(*m))
        .ok_or_else(|| io::Error::other(format!("{module} is not a component of this agent")))?;
    let _held = coolify_dbhost_agent::lock::acquire(
        paths::SETUP_LOCK,
        std::time::Duration::from_secs(5),
        &mut || {},
    )?;
    let config = config()?;
    let log = Terminal {
        component: coolify_dbhost_agent::modules::component(module),
    };
    let run = coolify_dbhost_agent::modules::Run {
        host: &System,
        config: &config,
        ssh_connection: None,
        job: "terminal",
        apply_now,
        from_backup: None,
    };
    coolify_dbhost_agent::modules::run(&run, &log, module).map(exit)
}

const PROJECT_USAGE: &str = "usage: coolify-dbhost project list [--all] [--json] | create NAME [ENGINE...] [--prefix PREFIX] [--extensions A,B] [--connections N] [--memory MB] [--cache] | show NAME [ENGINE] | test NAME [ENGINE] | rotate NAME [ENGINE] | allow NAME SOURCE... [--port PORT] | deny NAME | resize NAME MB | delete NAME ENGINE [--drop] [--yes] | export NAME [--engine E] [--to FILE|-] | import NAME FILE|- [--engine E] [--yes]";

fn terminal(engine: coolify_dbhost::projects::Engine) -> Terminal {
    use coolify_dbhost::projects::Engine;
    Terminal {
        component: match engine {
            Engine::Mysql => coolify_dbhost_agent::mysql::COMPONENT,
            Engine::Postgresql => coolify_dbhost_agent::postgresql::COMPONENT,
            Engine::Redis => coolify_dbhost_agent::redis::COMPONENT,
        },
    }
}

fn number<T: std::str::FromStr>(value: Option<&&str>, what: &str) -> io::Result<T> {
    value
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| io::Error::other(format!("{what} must be a whole number")))
}

/// The operator's project commands. Changes take the setup lock, as a task from coolify-rs does.
fn project(args: &[&str]) -> io::Result<ExitCode> {
    use coolify_dbhost::projects::{Engine, Options, propose};
    use coolify_dbhost_agent::{lock, ops, redis};
    let config = config()?;
    let available = ops::engines(&config);
    // The project's database on the engine named, MySQL when none is.
    let existing = |name: &str, given: Option<&&str>| -> io::Result<Engine> {
        let e = given.map_or(Some(Engine::Mysql), |e| Engine::parse(e));
        let e = e
            .filter(|e| available.contains(e))
            .ok_or_else(|| io::Error::other("that engine is not set up on this server"))?;
        let there = match e {
            Engine::Mysql => coolify_dbhost_agent::projects::mysql_exists(&System, name),
            Engine::Postgresql => coolify_dbhost_agent::pg_projects::exists(&System, name),
            Engine::Redis => redis::exists(&System, name),
        };
        if there {
            Ok(e)
        } else {
            Err(io::Error::other(format!(
                "there is no project {name} on that engine"
            )))
        }
    };
    let held = || {
        lock::acquire(
            paths::SETUP_LOCK,
            std::time::Duration::from_secs(5),
            &mut || {},
        )
    };
    let redis_log = terminal(Engine::Redis);
    match args {
        ["list", flags @ ..] if flags.iter().all(|f| matches!(*f, "--all" | "--json")) => {
            let (all, json) = (flags.contains(&"--all"), flags.contains(&"--json"));
            let mut out = io::stdout().lock();
            if all {
                let list = ops::all_databases(&System, &config)?;
                if json {
                    writeln!(
                        out,
                        "{}",
                        serde_json::to_string(&list).map_err(io::Error::other)?
                    )?;
                } else {
                    for d in list {
                        let bytes = d.bytes.to_string();
                        writeln!(
                            out,
                            "{:<40} {:<10} {:<24} {:<8} {bytes:>14}",
                            d.database,
                            d.engine.as_str(),
                            d.project,
                            serde_json::to_value(d.kind)
                                .ok()
                                .and_then(|v| v.as_str().map(str::to_owned))
                                .unwrap_or_default(),
                        )?;
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            let rows = ops::project_rows(&System, &config)?;
            if json {
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string(&rows).map_err(io::Error::other)?
                )?;
            } else {
                for r in rows {
                    writeln!(
                        out,
                        "{:<24} {:<10} {:<28} {:<24} {}",
                        r.project,
                        r.engine.as_str(),
                        r.name,
                        r.user,
                        r.state
                    )?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        ["create", name, rest @ ..] => {
            let mut engines = Vec::new();
            let mut options = Options::default();
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match *a {
                    "--prefix" => {
                        options.prefix = it.next().copied().unwrap_or_default().to_owned()
                    }
                    "--extensions" => {
                        options.extensions = it
                            .next()
                            .copied()
                            .unwrap_or_default()
                            .split(',')
                            .filter(|e| !e.is_empty())
                            .map(str::to_owned)
                            .collect();
                    }
                    "--connections" => {
                        options.connections = Some(number(it.next(), "the connection limit")?);
                    }
                    "--memory" => options.memory_mb = Some(number(it.next(), "the memory limit")?),
                    "--cache" => options.cache = true,
                    _ => engines.push(
                        Engine::parse(a)
                            .ok_or_else(|| io::Error::other(format!("{a} is not an engine")))?,
                    ),
                }
            }
            if engines.is_empty() {
                engines.push(Engine::Mysql);
            }
            let proposal = propose(
                name,
                &engines,
                &options,
                &available,
                ops::default_memory_mb(&config),
            )
            .map_err(|p| {
                io::Error::other(
                    p.into_iter()
                        .map(|p| p.message)
                        .collect::<Vec<_>>()
                        .join(" "),
                )
            })?;
            let _held = held()?;
            for e in &proposal.engines {
                let log = terminal(*e);
                ops::create(&System, &log, &config, &proposal, *e)?;
                ops::test(&System, &log, &config, &proposal.name, *e)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        ["show", name, rest @ ..] if rest.len() <= 1 => {
            let e = existing(name, rest.first())?;
            let shown = ops::show(&System, name, e)?;
            print!("{}", shown["env"].as_str().unwrap_or_default());
            Ok(ExitCode::SUCCESS)
        }
        ["test", name, rest @ ..] if rest.len() <= 1 => {
            let e = existing(name, rest.first())?;
            let _held = held()?;
            ops::test(&System, &terminal(e), &config, name, e).map(|()| ExitCode::SUCCESS)
        }
        ["rotate", name, rest @ ..] if rest.len() <= 1 => {
            let e = existing(name, rest.first())?;
            let _held = held()?;
            ops::rotate(&System, &terminal(e), &config, name, e).map(|()| ExitCode::SUCCESS)
        }
        ["allow", name, rest @ ..] if !rest.is_empty() => {
            existing(name, Some(&"redis"))?;
            let mut port = None;
            let mut sources = Vec::new();
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                if *a == "--port" {
                    port = Some(number(it.next(), "the port")?);
                } else {
                    sources.push((*a).to_owned());
                }
            }
            let _held = held()?;
            redis::allow(&System, &redis_log, &config, name, port, &sources)
                .map(|()| ExitCode::SUCCESS)
        }
        ["deny", name] => {
            existing(name, Some(&"redis"))?;
            let _held = held()?;
            redis::deny(&System, &redis_log, &config, name).map(|()| ExitCode::SUCCESS)
        }
        ["resize", name, mb] => {
            existing(name, Some(&"redis"))?;
            let mb = number(Some(mb), "the memory limit")?;
            let _held = held()?;
            redis::resize(&System, &redis_log, &config, name, mb).map(|()| ExitCode::SUCCESS)
        }
        ["delete", name, engine, flags @ ..]
            if flags.iter().all(|f| matches!(*f, "--drop" | "--yes")) =>
        {
            let e = existing(name, Some(engine))?;
            let drop = flags.contains(&"--drop");
            match e {
                Engine::Mysql if !drop => eprintln!(
                    "The account of {name} will be removed; its databases stay. --drop removes them too, after a safety copy."
                ),
                Engine::Mysql => eprintln!(
                    "The account and the databases of {name} will be REMOVED after a safety copy."
                ),
                Engine::Postgresql => eprintln!(
                    "The role and the database of {name} will be REMOVED after a safety copy."
                ),
                Engine::Redis => {}
            }
            if e == Engine::Redis && !drop {
                return Err(io::Error::other(
                    "a Redis is one container with its data; delete it with --drop",
                ));
            }
            let drop = drop || e != Engine::Mysql;
            if !flags.contains(&"--yes") {
                eprint!("Type '{name}' to continue: ");
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                if answer.trim_end_matches(['\r', '\n']) != *name {
                    return Err(io::Error::other("cancelled; nothing was changed"));
                }
            }
            let _held = held()?;
            let _data = lock::acquire(
                paths::DATA_LOCK,
                std::time::Duration::from_secs(600),
                &mut || {},
            )?;
            coolify_dbhost_agent::backup::delete(&System, &terminal(e), &config, name, e, drop)
                .map(|()| ExitCode::SUCCESS)
        }
        ["export", name, flags @ ..] => export(&config, name, flags),
        ["import", name, file, flags @ ..] => import(&config, name, file, flags),
        _ => {
            eprintln!("{PROJECT_USAGE}");
            Ok(ExitCode::from(2))
        }
    }
}

/// Asks for the exact text, as `confirm_exact` does, unless `--yes` was given.
fn confirm_exact(expected: &str, yes: bool) -> io::Result<()> {
    if yes {
        return Ok(());
    }
    eprint!("Type '{expected}' to continue: ");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if answer.trim_end_matches(['\r', '\n']) == expected {
        Ok(())
    } else {
        Err(io::Error::other("cancelled; nothing was changed"))
    }
}

/// The engine and database of a name, as `project list --all` shows them.
fn resolve_database(
    config: &coolify_dbhost::config::Config,
    name: &str,
    engine: Option<coolify_dbhost::projects::Engine>,
) -> io::Result<Option<(coolify_dbhost::projects::Engine, String, u64)>> {
    use coolify_dbhost::projects::Engine;
    let alt = name.replace('-', "_");
    let found: Vec<_> = coolify_dbhost_agent::ops::all_databases(&System, config)?
        .into_iter()
        .filter(|d| d.engine != Engine::Redis && (d.database == name || d.database == alt))
        .filter(|d| engine.is_none_or(|e| d.engine == e))
        .collect();
    if found.len() > 1 {
        return Err(io::Error::other(format!(
            "{name} exists in MySQL and in PostgreSQL: add --engine mysql or --engine postgresql"
        )));
    }
    Ok(found
        .into_iter()
        .next()
        .map(|d| (d.engine, d.database, d.bytes)))
}

fn engine_flag(value: Option<&&str>) -> io::Result<coolify_dbhost::projects::Engine> {
    use coolify_dbhost::projects::Engine;
    match value.and_then(|v| Engine::parse(v)) {
        Some(e @ (Engine::Mysql | Engine::Postgresql)) => Ok(e),
        _ => Err(io::Error::other(
            "--engine is mysql or postgresql; a Redis is in the backups",
        )),
    }
}

/// `coolify-dbhost project export NAME [--engine E] [--to FILE|-]`: a dump of one database, into the exports directory
/// by default.
fn export(
    config: &coolify_dbhost::config::Config,
    name: &str,
    flags: &[&str],
) -> io::Result<ExitCode> {
    use coolify_dbhost::projects::Engine;
    use std::io::IsTerminal as _;
    use std::process::{Command, Stdio};
    let (mut engine, mut to) = (None, None);
    let mut it = flags.iter();
    while let Some(f) = it.next() {
        match *f {
            "--engine" => engine = Some(engine_flag(it.next())?),
            "--to" => {
                to = Some(
                    *it.next()
                        .ok_or_else(|| io::Error::other("--to needs a file or -"))?,
                )
            }
            _ => return Err(io::Error::other(PROJECT_USAGE)),
        }
    }
    let (engine, db, bytes) = resolve_database(config, name, engine)?.ok_or_else(|| {
        io::Error::other(format!(
            "no MySQL or PostgreSQL database is named {name}: coolify-dbhost project list --all"
        ))
    })?;
    let log = Terminal {
        component: coolify_dbhost_agent::restore::COMPONENT,
    };
    let Some(to) = to else {
        coolify_dbhost_agent::restore::Restore::new(&System, config, &log)
            .export(engine, &db, bytes)?;
        return Ok(ExitCode::SUCCESS);
    };
    // A dump to a file of the operator's or to standard output, streamed without passing through the agent.
    let (out, partial) = if to == "-" {
        if io::stdout().is_terminal() {
            return Err(io::Error::other(format!(
                "a dump does not go to the terminal: redirect it, for example: coolify-dbhost project export {name} --to - > {db}.dump"
            )));
        }
        (Stdio::inherit(), None)
    } else {
        if Path::new(to).exists() {
            return Err(io::Error::other(format!("{to} exists already")));
        }
        let partial = format!("{to}.partial");
        let file = std::os::unix::fs::OpenOptionsExt::mode(
            std::fs::OpenOptions::new().write(true).create_new(true),
            0o600,
        )
        .open(&partial)?;
        (Stdio::from(file), Some(partial))
    };
    let argv = coolify_dbhost_agent::restore::dump_argv(engine, &db)?;
    let passed = if engine == Engine::Mysql {
        let mut dump = Command::new("docker")
            .args(&argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = dump
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("mysqldump has no output"))?;
        let mut gzip = Command::new("gzip")
            .arg("-6")
            .stdin(Stdio::from(stdout))
            .stdout(out)
            .spawn()?;
        let a = dump.wait()?;
        let b = gzip.wait()?;
        a.success() && b.success()
    } else {
        Command::new("docker")
            .args(&argv)
            .stdin(Stdio::null())
            .stdout(out)
            .status()?
            .success()
    };
    match (passed, partial) {
        (false, partial) => {
            if let Some(p) = partial {
                let _ = std::fs::remove_file(p);
            }
            Err(io::Error::other(format!("the export of {db} failed")))
        }
        (true, Some(p)) => {
            std::fs::rename(&p, to)?;
            log.ok(&format!("exported {} database {db}: {to}", engine.as_str()))?;
            Ok(ExitCode::SUCCESS)
        }
        (true, None) => {
            log.ok(&format!(
                "exported {} database {db} to standard output",
                engine.as_str()
            ))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// `coolify-dbhost project import NAME FILE|-`: the dump is copied into the imports directory first, which the import
/// empties again.
fn import(
    config: &coolify_dbhost::config::Config,
    name: &str,
    file: &str,
    flags: &[&str],
) -> io::Result<ExitCode> {
    use coolify_dbhost::projects::Engine;
    use coolify_dbhost::restore::IMPORTS_DIR;
    use coolify_dbhost_agent::host::Host as _;
    use std::io::IsTerminal as _;
    let (mut engine, mut yes) = (None, false);
    let mut it = flags.iter();
    while let Some(f) = it.next() {
        match *f {
            "--engine" => engine = Some(engine_flag(it.next())?),
            "--yes" => yes = true,
            _ => return Err(io::Error::other(PROJECT_USAGE)),
        }
    }
    let (engine, db) = match resolve_database(config, name, engine)? {
        Some((e, db, _)) => (e, db),
        None => {
            // A database that does not exist yet, such as a new tenant database: the dump tells the engine.
            let db = name.replace('-', "_");
            let e = match engine {
                Some(e) => e,
                None if file == "-" => {
                    return Err(io::Error::other(format!(
                        "{name} does not exist yet; with a dump on standard input, add --engine mysql or --engine postgresql"
                    )));
                }
                None => {
                    let head = System.run(
                        "sh",
                        &[
                            "-c",
                            "(gzip -dc -- \"$1\" 2>/dev/null || cat -- \"$1\") | head -c 5",
                            "sh",
                            file,
                        ],
                        None,
                    )?;
                    if head.stdout == "PGDMP" {
                        Engine::Postgresql
                    } else {
                        Engine::Mysql
                    }
                }
            };
            (e, db)
        }
    };
    let hex = coolify_dbhost_agent::mysql::random_hex(&System, 16)?;
    let id = format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    let path = coolify_dbhost::restore::import_path(&id)
        .ok_or_else(|| io::Error::other("no name for the copy of the dump"))?;
    System.create_dir(IMPORTS_DIR, 0o700)?;
    let mut copy = std::os::unix::fs::OpenOptionsExt::mode(
        std::fs::OpenOptions::new().write(true).create_new(true),
        0o600,
    )
    .open(&path)?;
    let copied = if file == "-" {
        if io::stdin().is_terminal() {
            let _ = std::fs::remove_file(&path);
            return Err(io::Error::other(
                "- reads the dump from standard input; pipe it in",
            ));
        }
        io::copy(&mut io::stdin().lock(), &mut copy)
    } else {
        std::fs::File::open(file).and_then(|mut f| io::copy(&mut f, &mut copy))
    };
    drop(copy);
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&path);
        return Err(io::Error::other(format!("{file} could not be read: {e}")));
    }
    eprintln!(
        "The database '{db}' will be REPLACED by {file} if it exists, after a safety copy; otherwise it is created."
    );
    if let Err(e) = confirm_exact(&db, yes) {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    let _data = coolify_dbhost_agent::lock::acquire(
        paths::DATA_LOCK,
        std::time::Duration::from_secs(5),
        &mut || {},
    )?;
    let log = Terminal {
        component: coolify_dbhost_agent::restore::COMPONENT,
    };
    coolify_dbhost_agent::restore::Restore::new(&System, config, &log)
        .import(engine, &db, &path)
        .map(|()| ExitCode::SUCCESS)
}

/// `recover`: what coolify-rs's recovery runs, with the settings and the key the operator put in place.
fn recover(args: &[&str]) -> io::Result<ExitCode> {
    use coolify_dbhost::backup::Repository;
    use coolify_dbhost_agent::{modules, recover};
    let mut run = None;
    let mut from = Repository::S3;
    let mut platform = true;
    let mut yes = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            "--from" => {
                from = it
                    .next()
                    .and_then(|v| Repository::parse(v))
                    .ok_or_else(|| io::Error::other("--from needs s3 or server"))?;
            }
            "--skip-hardening" => platform = false,
            "--yes" => yes = true,
            s if !s.starts_with('-') && run.is_none() && coolify_dbhost::backup::valid_run(s) => {
                run = Some(s.to_owned());
            }
            _ => {
                eprintln!("{USAGE}");
                return Ok(ExitCode::from(2));
            }
        }
    }
    if let Some(e) = recover::refusal(&System) {
        return Err(io::Error::other(e.message));
    }
    eprintln!(
        "This sets up this server as the lost database host, from {} ({}). Its databases come back from the backup.",
        run.as_deref().unwrap_or("the newest backup"),
        from.as_str()
    );
    confirm_exact("recover", yes)?;
    let _setup = coolify_dbhost_agent::lock::acquire(
        paths::SETUP_LOCK,
        std::time::Duration::from_secs(5),
        &mut || {},
    )?;
    let _data = coolify_dbhost_agent::lock::acquire(
        paths::DATA_LOCK,
        std::time::Duration::from_secs(5),
        &mut || {},
    )?;
    let log = Terminal {
        component: recover::COMPONENT,
    };
    recover::Recovery {
        h: &System,
        log: &log,
        from,
        input: None,
        run,
        client: None,
        platform,
    }
    .run(&|m, config, from_backup| {
        let log = Terminal {
            component: modules::component(m),
        };
        let run = modules::Run {
            host: &System,
            config,
            ssh_connection: None,
            job: "terminal",
            apply_now: false,
            from_backup,
        };
        modules::run(&run, &log, m)
    })
    .map(exit)
}

/// `coolify-dbhost restore`: the same spec and checks as a restore from coolify-rs.
fn restore(args: &[&str]) -> io::Result<ExitCode> {
    use coolify_dbhost::protocol::{Action, Request};
    use serde_json::Value;
    let mut request = Request::new("00000000-0000-0000-0000-000000000000", Action::Restore);
    let mut yes = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |key: &str| -> io::Result<()> {
            let v = it
                .next()
                .ok_or_else(|| io::Error::other(format!("--{key} needs a value")))?;
            request
                .args
                .insert(key.to_owned(), Value::String((*v).to_owned()));
            Ok(())
        };
        match *a {
            "--run" => value("run")?,
            "--from" => value("from")?,
            "--as" => value("as")?,
            "--until" => value("until")?,
            "--with-accounts" => {
                request
                    .args
                    .insert("with_accounts".into(), Value::Bool(true));
            }
            "--everything" => {
                request
                    .args
                    .insert("item".into(), Value::String("everything".into()));
            }
            "--yes" => yes = true,
            s if s.starts_with('-') || request.args.contains_key("item") => {
                eprintln!("{USAGE}");
                return Ok(ExitCode::from(2));
            }
            s => {
                request
                    .args
                    .insert("item".into(), Value::String(s.to_owned()));
            }
        }
    }
    let spec = coolify_dbhost_agent::ops::restore_args(&System, &request)
        .map_err(|e| io::Error::other(e.message))?;
    let config = config()?;
    let review = coolify_dbhost::restore::review(&spec, true, None);
    eprintln!("{}\n{}", review.changes, review.safety);
    confirm_exact(&spec.confirmation(), yes)?;
    let _data = coolify_dbhost_agent::lock::acquire(
        paths::DATA_LOCK,
        std::time::Duration::from_secs(5),
        &mut || {},
    )?;
    let log = Terminal {
        component: coolify_dbhost_agent::restore::COMPONENT,
    };
    let r = coolify_dbhost_agent::restore::Restore::new(&System, &config, &log);
    let done = r.run(&spec);
    let outcome = r.outcome();
    if let Some(aside) = &outcome.aside {
        log.info(&format!("the previous data directory is kept at {aside}"))?;
    }
    done.map(|()| ExitCode::SUCCESS)
}

const BACKUP_USAGE: &str = "usage: coolify-dbhost backup run | list [--json] | show [RUN] [--json] | pitr [--json] | sync | verify [RUN] | free-space | unpause";

fn print_json(v: &serde_json::Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "{}",
        serde_json::to_string(v).map_err(io::Error::other)?
    )
}

/// `coolify-dbhost backup`. Each change takes the data lock, with its waits.
fn backup(args: &[&str]) -> io::Result<ExitCode> {
    use coolify_dbhost_agent::backup::{Backup, COMPONENT};
    use coolify_dbhost_agent::lock;
    if matches!(args, ["unpause"]) {
        // After a run, however it ended: no settings are needed to let go of a frozen Redis.
        coolify_dbhost_agent::restic::unpause_all(&System)?;
        return Ok(ExitCode::SUCCESS);
    }
    let config = config()?;
    let log = Terminal {
        component: COMPONENT,
    };
    let b = Backup::new(&System, &config, &log);
    let data = |seconds: u64| {
        lock::acquire(
            paths::DATA_LOCK,
            std::time::Duration::from_secs(seconds),
            &mut || {},
        )
    };
    let run_name = |run: &str| -> io::Result<Option<String>> {
        if run == "latest" {
            Ok(None)
        } else if coolify_dbhost::backup::valid_run(run) {
            Ok(Some(run.to_owned()))
        } else {
            Err(io::Error::other(format!("{run} is not a backup")))
        }
    };
    match args {
        [] | ["run"] => {
            let _held = data(3600)?;
            b.run().map(|()| ExitCode::SUCCESS)
        }
        ["list"] => {
            let list = b.list()?;
            let mut out = io::stdout().lock();
            writeln!(out, "{:<10} {:<24} STATUS", "WHERE", "BACKUP")?;
            for repo in list.as_array().into_iter().flatten() {
                let name = repo["repository"].as_str().unwrap_or_default();
                if repo["state"] != "ready" {
                    writeln!(
                        out,
                        "{name:<10} {}",
                        repo["state"].as_str().unwrap_or_default()
                    )?;
                    continue;
                }
                // Oldest first.
                for run in repo["runs"].as_array().into_iter().flatten().rev() {
                    writeln!(
                        out,
                        "{name:<10} {:<24} {}",
                        run["run"].as_str().unwrap_or_default(),
                        run["status"].as_str().unwrap_or_default()
                    )?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        ["list", "--json"] => print_json(&b.list()?).map(|()| ExitCode::SUCCESS),
        ["show", rest @ ..] if rest.len() <= 2 => {
            let json = rest.contains(&"--json");
            let run = match rest.iter().find(|a| **a != "--json") {
                Some(r) => run_name(r)?,
                None => None,
            };
            let v = b.show(run.as_deref())?;
            if json {
                return print_json(&v).map(|()| ExitCode::SUCCESS);
            }
            let mut out = io::stdout().lock();
            writeln!(
                out,
                "backup {} ({}) of {}",
                v["run"].as_str().unwrap_or_default(),
                v["status"].as_str().unwrap_or_default(),
                v["host"].as_str().unwrap_or_default()
            )?;
            for item in v["items"].as_array().into_iter().flatten() {
                writeln!(
                    out,
                    "  {:<60} {:>11}  {}",
                    item["item"].as_str().unwrap_or_default(),
                    coolify_dbhost::backup::iec(item["size"].as_u64().unwrap_or(0)),
                    item["name"].as_str().unwrap_or_default()
                )?;
            }
            for e in v["errors"].as_array().into_iter().flatten() {
                writeln!(out, "NOT BACKED UP: {}", e.as_str().unwrap_or_default())?;
            }
            Ok(ExitCode::SUCCESS)
        }
        ["pitr", "--json"] => print_json(&b.pitr()?).map(|()| ExitCode::SUCCESS),
        ["pitr"] => {
            let v = b.pitr()?;
            let mut out = io::stdout().lock();
            writeln!(out, "PostgreSQL")?;
            let repos = v["postgresql"]["repos"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if repos.is_empty() {
                writeln!(out, "  no window (backups off or no physical backup yet)")?;
            }
            for w in repos {
                writeln!(
                    out,
                    "  {}: {} to {} UTC",
                    w["repo"].as_str().unwrap_or_default(),
                    w["from"].as_str().unwrap_or_default(),
                    w["to"].as_str().unwrap_or_default()
                )?;
            }
            writeln!(out, "MySQL")?;
            match v["mysql"]["from"].as_str() {
                Some(from) => writeln!(
                    out,
                    "  {from} to {} UTC (binary logs on this server)",
                    v["mysql"]["to"].as_str().unwrap_or_default()
                )?,
                None => writeln!(out, "  no window")?,
            }
            Ok(ExitCode::SUCCESS)
        }
        ["sync"] => {
            let _held = data(3600)?;
            b.sync().map(|()| ExitCode::SUCCESS)
        }
        ["verify", rest @ ..] if rest.len() <= 1 => {
            let run = match rest.first() {
                Some(r) => run_name(r)?,
                None => None,
            };
            let _held = data(3600)?;
            b.verify(run.as_deref()).map(|()| ExitCode::SUCCESS)
        }
        ["free-space"] => {
            let _held = data(60)?;
            b.restic().free_space().map(exit)
        }
        _ => {
            eprintln!("{BACKUP_USAGE}");
            Ok(ExitCode::from(2))
        }
    }
}

/// `coolify-dbhost watchdog`: one run at a time; a run that finds another one running leaves it alone.
fn watchdog(args: &[&str]) -> io::Result<ExitCode> {
    use coolify_dbhost_agent::watchdog::{self as wd, COMPONENT, LOCK, Watchdog};
    match args {
        [] | ["run"] => {
            let Ok(_held) =
                coolify_dbhost_agent::lock::acquire(LOCK, std::time::Duration::ZERO, &mut || {})
            else {
                eprintln!("the health checks are already running");
                return Ok(ExitCode::SUCCESS);
            };
            let config = config()?;
            let log = Terminal {
                component: COMPONENT,
            };
            Watchdog::new(&System, &log, &config)
                .run()
                .map(|_| ExitCode::SUCCESS)
        }
        ["status", "--json"] => print_json(&wd::report(&System)).map(|()| ExitCode::SUCCESS),
        ["status"] => {
            print!("{}", wd::status_text(&System));
            Ok(ExitCode::SUCCESS)
        }
        _ => {
            eprintln!("usage: coolify-dbhost watchdog [run] | status [--json]");
            Ok(ExitCode::from(2))
        }
    }
}

/// `coolify-dbhost maintenance`: the window holds the setup and data locks; a cleanup runs once at a time and skips a
/// second one.
fn maintenance(args: &[&str]) -> io::Result<ExitCode> {
    use coolify_dbhost_agent::lock;
    use coolify_dbhost_agent::maintenance::{
        CLEANUP_LOCK, COMPONENT, Maintenance, Mode, parse_args,
    };
    let options = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("coolify-dbhost maintenance: {e}");
            eprintln!(
                "usage: coolify-dbhost maintenance [--skip-check] [--restart] [--certificates] [--cleanup-only]"
            );
            return Ok(ExitCode::from(2));
        }
    };
    let config = config()?;
    let log = Terminal {
        component: COMPONENT,
    };
    let wait = |path: &str, seconds: u64| {
        lock::acquire(path, std::time::Duration::from_secs(seconds), &mut || {})
    };
    let _held = match options.mode {
        Mode::Cleanup => {
            let Ok(held) = wait(CLEANUP_LOCK, 0) else {
                log.info("a cleanup is already running")?;
                return Ok(ExitCode::SUCCESS);
            };
            vec![held]
        }
        Mode::Certificates => vec![wait(paths::SETUP_LOCK, 3600)?],
        Mode::Window => vec![
            wait(paths::SETUP_LOCK, 3600)?,
            wait(paths::DATA_LOCK, 3600)?,
            wait(CLEANUP_LOCK, 900)?,
        ],
    };
    Maintenance::new(&System, &log, &config, options)
        .run()
        .map(|()| ExitCode::SUCCESS)
}

/// `coolify-dbhost alert`: a test message, or the alert for a failed unit.
fn alert(args: &[&str]) -> io::Result<ExitCode> {
    use coolify_dbhost_agent::alert::{COMPONENT, test, unit_failed};
    let config = config()?;
    let log = Terminal {
        component: COMPONENT,
    };
    match args {
        ["test"] => test(&System, &log, &config).map(exit),
        ["unit", name] => unit_failed(&System, &log, &config, name).map(exit),
        _ => {
            eprintln!("usage: coolify-dbhost alert test | unit NAME");
            Ok(ExitCode::from(2))
        }
    }
}

/// The host at a glance. It changes nothing; a part that fails says so and the rest still shows.
fn status() -> io::Result<ExitCode> {
    use coolify_dbhost_agent::status as st;
    let section = |title: &str| println!("\n==> {title}");
    let part = |name: &str, result: io::Result<ExitCode>| {
        if let Err(e) = result {
            println!("  {name}: {e}");
        }
    };
    section("Containers");
    println!("{}", st::containers(&System));
    section("Timers");
    let timers = st::timers(&System);
    if timers.is_empty() {
        println!("  none enabled");
    }
    for line in timers {
        println!("  {line}");
    }
    section("Certificates");
    for line in st::certificates(&System) {
        println!("  {line}");
    }
    section("Firewall");
    part("firewall", firewall(&["status"]));
    section("Projects");
    part("projects", project(&["list"]));
    section("Point in time");
    part("point in time", backup(&["pitr"]));
    section("Backups");
    part("backups", newest_backups(5));
    for line in st::restarts(&System) {
        println!("WARN  {line}");
    }
    section("Watchdog");
    part("watchdog", watchdog(&["status"]));
    Ok(ExitCode::SUCCESS)
}

/// The newest backups of each repository, oldest first, as `backup list` prints them.
fn newest_backups(count: usize) -> io::Result<ExitCode> {
    let config = config()?;
    let log = Terminal {
        component: coolify_dbhost_agent::backup::COMPONENT,
    };
    let list = coolify_dbhost_agent::backup::Backup::new(&System, &config, &log).list()?;
    let mut out = io::stdout().lock();
    writeln!(out, "{:<10} {:<24} STATUS", "WHERE", "BACKUP")?;
    for repo in list.as_array().into_iter().flatten() {
        let name = repo["repository"].as_str().unwrap_or_default();
        if repo["state"] != "ready" {
            writeln!(
                out,
                "{name:<10} {}",
                repo["state"].as_str().unwrap_or_default()
            )?;
            continue;
        }
        // The list is newest first.
        let runs: Vec<_> = repo["runs"]
            .as_array()
            .into_iter()
            .flatten()
            .take(count)
            .collect();
        for run in runs.into_iter().rev() {
            writeln!(
                out,
                "{name:<10} {:<24} {}",
                run["run"].as_str().unwrap_or_default(),
                run["status"].as_str().unwrap_or_default()
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn capacity(as_json: bool) -> io::Result<ExitCode> {
    let (_, config, facts) = settings::load(&System)?;
    let plan = coolify_dbhost::capacity::plan(&config, &facts)
        .map_err(|e| io::Error::other(e.to_string()))?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string(&plan).map_err(io::Error::other)?
        );
    } else {
        print!("{}", plan.text());
        if let Some(w) = plan.warning() {
            Terminal { component: "plan" }.warn(w)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn firewall(args: &[&str]) -> io::Result<ExitCode> {
    use coolify_dbhost_agent::firewall as fw;
    let log = Terminal {
        component: fw::COMPONENT,
    };
    let config = config()?;
    match args {
        ["list"] => {
            print!(
                "{}",
                coolify_dbhost::firewall::list_text(&fw::list(&System, &config))
            );
            Ok(ExitCode::SUCCESS)
        }
        ["apply"] => fw::apply(&System, &log, &config).map(|()| ExitCode::SUCCESS),
        ["status"] => fw::status(&System, &log, &config).map(exit),
        ["remove"] => fw::remove(&System, &log).map(|()| ExitCode::SUCCESS),
        ["allow", port, sources @ ..] => {
            fw::allow(&System, &log, &config, port, sources).map(|()| ExitCode::SUCCESS)
        }
        ["deny", port] => fw::deny(&System, &log, &config, port).map(|()| ExitCode::SUCCESS),
        _ => {
            eprintln!(
                "usage: coolify-dbhost firewall list | allow PORT[/udp] SOURCE... | deny PORT[/udp] | apply | status | remove"
            );
            Ok(ExitCode::from(2))
        }
    }
}
