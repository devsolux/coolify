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
use coolify_dbhost_agent::store::Store;

const USAGE: &str = "usage: coolify-dbhost <command>

  version               the agent's version and protocol
  preflight             check this server, changing nothing
  job list              the jobs of the last 14 days
  job status <id>       a job's state and log
  rpc                   one request from coolify-rs, on stdin
  job run <id>          run a queued job (systemd starts it)";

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
        ["preflight"] => {
            let log = Terminal {
                component: coolify_dbhost_agent::preflight::COMPONENT,
            };
            coolify_dbhost_agent::preflight::run(&System, &log).map(|passed| {
                if passed {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            })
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
    let agent = Agent {
        store,
        host: &System,
        runner: &runner,
        exe,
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
