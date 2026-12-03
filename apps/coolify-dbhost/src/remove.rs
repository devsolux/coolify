//! Removal (`remove`): coolify-rs stops managing this database host. Its containers and data stay and keep working.
//!
//! By default the timers stay as well: the host keeps backing itself up, checking its health and holding its
//! maintenance window, and the agent stays for them. With `stop_timers` they stop. With `remove_agent` the agent's
//! units go too, the port guard among them, and coolify-rs deletes the agent itself once it has read the end of this
//! job. The port guard is what keeps a published port closed to everyone but its sources, so the agent is removed only
//! while no container publishes a port beyond this server.

use std::io;

use coolify_dbhost::config::Config;
use coolify_dbhost::protocol::{AgentError, Request};

use crate::host::Host;
use crate::log::Sink;
use crate::{alert, backups, firewall, harden, maintenance, watchdog};

pub const COMPONENT: &str = "remove";

/// What goes besides coolify-rs's management.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// The backups, the health checks and the maintenance window stop.
    pub stop_timers: bool,
    /// The agent's units and the port guard go; coolify-rs deletes the agent afterwards.
    pub remove_agent: bool,
}

/// `stop_timers` and `remove_agent`. The timers run the agent, so removing it stops them.
pub fn options(r: &Request) -> Result<Options, AgentError> {
    let o = Options {
        stop_timers: r.bool_arg("stop_timers")?,
        remove_agent: r.bool_arg("remove_agent")?,
    };
    if o.remove_agent && !o.stop_timers {
        return Err(AgentError::invalid(
            "stop_timers",
            "The timers run the agent: removing the agent stops them too.",
        ));
    }
    Ok(o)
}

/// The timers of a database host: the backups and their check, the health checks and the maintenance window.
pub fn timers() -> [String; 4] {
    [
        format!("{}.timer", backups::BACKUP_UNIT),
        format!("{}.timer", backups::VERIFY_UNIT),
        format!("{}.timer", watchdog::UNIT),
        format!("{}.timer", maintenance::UNIT),
    ]
}

/// Every unit file the agent writes.
pub fn unit_files() -> Vec<String> {
    let mut units: Vec<String> = timers().to_vec();
    for unit in [
        backups::BACKUP_UNIT,
        backups::VERIFY_UNIT,
        watchdog::UNIT,
        maintenance::UNIT,
    ] {
        units.push(format!("{unit}.service"));
    }
    units.push(format!("{}.service", alert::ALERT_UNIT));
    units.push(harden::FIREWALL_UNIT.to_owned());
    units
        .into_iter()
        .map(|u| format!("/etc/systemd/system/{u}"))
        .collect()
}

/// Why the agent cannot go: the ports containers publish beyond this server, running or stopped, which only the port
/// guard keeps closed. When Docker cannot say, the agent stays too.
pub fn agent_needed(h: &dyn Host, c: &Config) -> Option<String> {
    let configured = match firewall::configured(h, c) {
        Ok(ports) => ports,
        Err(e) => {
            return Some(format!(
                "The containers and their ports could not be listed ({e}), so the port guard and the agent stay."
            ));
        }
    };
    let mut public: Vec<String> = configured
        .into_iter()
        .filter(|p| !p.local)
        .map(|p| format!("{} ({})", p.port, p.container))
        .collect();
    public.dedup();
    if public.is_empty() {
        return None;
    }
    Some(format!(
        "Containers publish ports beyond this server: {}. The port guard, which the agent runs, keeps them closed to \
         everyone but their allowed sources, so the agent stays. Keep it, or make these ports local first.",
        public.join(", ")
    ))
}

/// The removal. Returns whether coolify-rs is to delete the agent.
pub fn run(h: &dyn Host, log: &dyn Sink, c: &Config, o: Options) -> io::Result<bool> {
    if o.remove_agent
        && let Some(why) = agent_needed(h, c)
    {
        return Err(io::Error::other(why));
    }
    log.step("Containers and data")?;
    log.ok("the databases keep running, with their data, accounts and certificates")?;
    log.step("Timers")?;
    if o.stop_timers {
        let timers = timers();
        let mut args = vec!["disable", "--now", "--quiet"];
        args.extend(timers.iter().map(String::as_str));
        h.must("systemctl", &args)?;
        log.warn("the backups, the health checks and the maintenance window have stopped")?;
    } else {
        log.ok("the backups, the health checks and the maintenance window keep running")?;
    }
    log.step("Agent")?;
    if !o.remove_agent {
        log.ok("the agent stays for the timers and the command line")?;
        return Ok(false);
    }
    let _ = h.run(
        "systemctl",
        &["disable", "--quiet", harden::FIREWALL_UNIT],
        None,
    );
    for path in unit_files() {
        h.remove_file(&path)?;
    }
    h.remove_file(harden::DOCKER_DROP_IN_PATH)?;
    h.must("systemctl", &["daemon-reload"])?;
    firewall::remove(h, log)?;
    log.ok("the agent's units are gone; coolify-rs removes the agent itself now")?;
    Ok(true)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::config::{HostEnv, HostFacts};
    use coolify_dbhost::jobs::Level;
    use coolify_dbhost::protocol::Action;

    fn config() -> Config {
        Config::resolve(
            &HostEnv::parse("MYSQL_TRUSTED_SOURCES=203.0.113.7\n").unwrap(),
            &HostFacts {
                ram_mb: 7900,
                cpus: 4,
                disk_gb: 150,
            },
        )
    }

    #[test]
    fn the_agent_goes_only_with_the_timers() {
        let r = Request::new("a", Action::Remove).arg("remove_agent", true);
        assert_eq!(
            options(&r).unwrap_err().field.as_deref(),
            Some("stop_timers")
        );
        let r = r.arg("stop_timers", true);
        assert_eq!(
            options(&r).unwrap(),
            Options {
                stop_timers: true,
                remove_agent: true
            }
        );
        assert_eq!(
            options(&Request::new("a", Action::Remove)).unwrap(),
            Options::default()
        );
    }

    #[test]
    fn by_default_everything_keeps_running() {
        let h = Fake::default();
        let log = Lines::default();
        assert!(!run(&h, &log, &config(), Options::default()).unwrap());
        assert_eq!(h.count("systemctl"), 0);
        assert!(log.has(Level::Ok, "keep running"));
    }

    #[test]
    fn stopped_timers_leave_the_agent() {
        let h = Fake::default();
        let log = Lines::default();
        let o = Options {
            stop_timers: true,
            remove_agent: false,
        };
        assert!(!run(&h, &log, &config(), o).unwrap());
        assert!(h.ran("systemctl disable --now --quiet coolify-dbhost-backup.timer coolify-dbhost-backup-verify.timer coolify-dbhost-watchdog.timer coolify-dbhost-maintenance.timer"));
        assert!(!h.ran("systemctl daemon-reload"));
    }

    #[test]
    fn a_public_port_keeps_the_agent() {
        let h = Fake::default();
        h.answer("docker ps --all --quiet", 0, "aaa111\nbbb222\nccc333\n").answer(
            "docker inspect",
            0,
            "/managed-mysql\t0.0.0.0:3306->3306/tcp, :::3306->3306/tcp, \n/redis-shop\t127.0.0.1:26379->6379/tcp, \n/stopped\t\n",
        );
        h.file(
            "/etc/systemd/system/coolify-dbhost-firewall.service",
            "[Unit]\n",
        );
        let o = Options {
            stop_timers: true,
            remove_agent: true,
        };
        let e = run(&h, &Lines::default(), &config(), o).unwrap_err();
        assert!(e.to_string().contains("3306 (managed-mysql)"), "{e}");
        assert!(!e.to_string().contains("26379"));
        assert_eq!(h.count("systemctl"), 0, "nothing changed");
        assert!(
            h.content("/etc/systemd/system/coolify-dbhost-firewall.service")
                .is_some()
        );
    }

    #[test]
    fn without_public_ports_the_units_go() {
        let h = Fake::default();
        h.answer("docker ps --all --quiet", 0, "bbb222\n").answer(
            "docker inspect",
            0,
            "/redis-shop\t127.0.0.1:26379->6379/tcp, \n",
        );
        for path in unit_files() {
            h.file(&path, "[Unit]\n");
        }
        h.file(harden::DOCKER_DROP_IN_PATH, "[Unit]\n");
        let o = Options {
            stop_timers: true,
            remove_agent: true,
        };
        assert!(run(&h, &Lines::default(), &config(), o).unwrap());
        assert!(unit_files().iter().all(|p| h.content(p).is_none()));
        assert!(h.content(harden::DOCKER_DROP_IN_PATH).is_none());
        assert!(h.ran("systemctl daemon-reload"));
    }

    #[test]
    fn a_stopped_container_or_an_unreadable_docker_keeps_the_agent() {
        let o = Options {
            stop_timers: true,
            remove_agent: true,
        };
        // A stopped container lists no ports in `docker ps`, but publishes them again when it starts.
        let h = Fake::default();
        h.answer("docker ps --all --quiet", 0, "ddd444\n").answer(
            "docker inspect",
            0,
            "/redis-crm\t:26380->6379/tcp, \n",
        );
        let e = run(&h, &Lines::default(), &config(), o).unwrap_err();
        assert!(e.to_string().contains("26380 (redis-crm)"), "{e}");
        assert_eq!(h.count("systemctl"), 0);
        let h = Fake::default();
        h.fail("docker ps", "Cannot connect to the Docker daemon");
        let e = run(&h, &Lines::default(), &config(), o).unwrap_err();
        assert!(e.to_string().contains("could not be listed"), "{e}");
        assert_eq!(h.count("systemctl"), 0);
    }
}
