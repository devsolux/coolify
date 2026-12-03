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
  deploy <component>               run a setup component again (preflight, harden)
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
        ["deploy", module] => deploy(module),
        ["capacity"] => capacity(false),
        ["capacity", "--json"] => capacity(true),
        ["firewall", rest @ ..] => firewall(rest),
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

/// An operator's run, at the terminal: the lockout guard is off, as it is for database-deployer's `deploy.sh`.
fn deploy(module: &str) -> io::Result<ExitCode> {
    let module = coolify_dbhost::config::Module::parse(module)
        .filter(|m| coolify_dbhost_agent::ops::available(*m))
        .ok_or_else(|| io::Error::other(format!("{module} is not a component of this agent")))?;
    let _held = coolify_dbhost_agent::lock::acquire(
        paths::SETUP_LOCK,
        std::time::Duration::from_secs(5),
        &mut || {},
    )?;
    let config = config()?;
    match module {
        coolify_dbhost::config::Module::Harden => {
            let log = Terminal {
                component: coolify_dbhost_agent::harden::COMPONENT,
            };
            coolify_dbhost_agent::harden::run(&coolify_dbhost_agent::harden::Ctx {
                host: &System,
                log: &log,
                config: &config,
                ssh_connection: None,
                job: "terminal",
            })
            .map(exit)
        }
        _ => {
            let log = Terminal {
                component: coolify_dbhost_agent::preflight::COMPONENT,
            };
            coolify_dbhost_agent::preflight::run(&System, &log, Some(&config)).map(exit)
        }
    }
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
