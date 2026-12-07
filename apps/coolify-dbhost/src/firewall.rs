//! `coolify-dbhost firewall`: the container port guard on the server. The rule set comes from
//! [`coolify_dbhost::firewall`]; this applies it with `iptables-restore --noflush` and checks it.

use std::io;

use coolify_dbhost::config::Config;
use coolify_dbhost::firewall::{
    CHAIN, CustomRules, Family, Published, RULES_FILE, guard_active, published, rule_count, rules,
};
use serde::Serialize;

use crate::host::Host;
use crate::log::Sink;

pub const COMPONENT: &str = "firewall";

fn iptables(f: Family) -> &'static str {
    match f {
        Family::V4 => "iptables",
        Family::V6 => "ip6tables",
    }
}

fn restore(f: Family) -> &'static str {
    match f {
        Family::V4 => "iptables-restore",
        Family::V6 => "ip6tables-restore",
    }
}

fn ipt(host: &dyn Host, f: Family, args: &[&str]) -> io::Result<crate::host::Output> {
    let mut all = vec!["-w", "30"];
    all.extend_from_slice(args);
    host.run(iptables(f), &all, None)
}

/// Deletes every jump to the guard from `DOCKER-USER`. Bounded: an iptables that keeps answering yes stops here.
fn drop_jumps(host: &dyn Host, f: Family) -> io::Result<()> {
    for _ in 0..64 {
        if !ipt(host, f, &["-D", "DOCKER-USER", "-j", CHAIN])?.ok() {
            return Ok(());
        }
    }
    Ok(())
}

/// The custom rules, from `firewall.rules`.
pub fn custom(host: &dyn Host) -> CustomRules {
    CustomRules::parse(&host.read_file(RULES_FILE).unwrap_or_default())
}

/// IPv4 always; IPv6 when the kernel has it and ip6tables works.
pub fn families(host: &dyn Host) -> Vec<Family> {
    let mut out = vec![Family::V4];
    if host.exists("/proc/net/if_inet6")
        && ipt(host, Family::V6, &["-nL", "FORWARD"]).is_ok_and(|o| o.ok())
    {
        out.push(Family::V6);
    }
    out
}

/// Applies the guard for the present settings, first in `DOCKER-USER`.
pub fn apply(host: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<()> {
    let custom = custom(host);
    for f in families(host) {
        // Creating DOCKER-USER before the daemon starts closes the boot-time race; Docker keeps an existing chain.
        if !ipt(host, f, &["-nL", "DOCKER-USER"])?.ok() {
            host.must(iptables(f), &["-w", "30", "-N", "DOCKER-USER"])?;
        }
        host.must_with(
            restore(f),
            &["-w", "30", "--noflush"],
            Some(rules(f, c, &custom).as_bytes()),
        )?;
        let listed = ipt(host, f, &["-S", "DOCKER-USER"])?.stdout;
        let first = listed.lines().find(|l| l.starts_with("-A "));
        if first != Some(coolify_dbhost::firewall::jump().as_str()) {
            drop_jumps(host, f)?;
            host.must(
                iptables(f),
                &["-w", "30", "-I", "DOCKER-USER", "1", "-j", CHAIN],
            )?;
        }
    }
    let n = coolify_dbhost::firewall::limited(c, &custom).len();
    log.ok(&format!(
        "container guard active (open to everyone: nothing; limited to sources: {n} rule(s))"
    ))
}

/// The guard's state for one family.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GuardState {
    pub family: u8,
    pub active: bool,
}

/// Whether the guard is in place for each family.
pub fn state(host: &dyn Host, c: &Config) -> Vec<GuardState> {
    let custom = custom(host);
    families(host)
        .into_iter()
        .map(|f| {
            let user = ipt(host, f, &["-S", "DOCKER-USER"])
                .map(|o| o.stdout)
                .unwrap_or_default();
            let chain = ipt(host, f, &["-S", CHAIN])
                .map(|o| o.stdout)
                .unwrap_or_default();
            GuardState {
                family: f.number(),
                active: guard_active(&user, &chain, rule_count(f, c, &custom)),
            }
        })
        .collect()
}

/// Reports the guard of each family; `true` when every family is guarded.
pub fn status(host: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<bool> {
    let mut all = true;
    for s in state(host, c) {
        if s.active {
            log.ok(&format!("IPv{} guard is active", s.family))?;
        } else {
            log.error(&format!("IPv{} guard is missing or outdated", s.family))?;
            all = false;
        }
    }
    Ok(all)
}

/// Removes the guard: published ports become public.
pub fn remove(host: &dyn Host, log: &dyn Sink) -> io::Result<()> {
    for f in families(host) {
        drop_jumps(host, f)?;
        let _ = ipt(host, f, &["-F", CHAIN]);
        let _ = ipt(host, f, &["-X", CHAIN]);
    }
    log.warn("container guard removed; published ports are now public")
}

fn write_rules(host: &dyn Host, rules: &CustomRules) -> io::Result<()> {
    host.write_file(RULES_FILE, rules.render().as_bytes(), 0o600)
}

/// Opens a published port for these sources, then applies the guard.
pub fn allow(
    host: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    port: &str,
    sources: &[&str],
) -> io::Result<()> {
    let mut rules = custom(host);
    rules
        .allow(port, sources)
        .map_err(|m| io::Error::new(io::ErrorKind::InvalidInput, m))?;
    write_rules(host, &rules)?;
    apply(host, log, c)
}

/// Closes a published port again, then applies the guard.
pub fn deny(host: &dyn Host, log: &dyn Sink, c: &Config, port: &str) -> io::Result<()> {
    let mut rules = custom(host);
    rules
        .deny(port)
        .map_err(|m| io::Error::new(io::ErrorKind::InvalidInput, m))?;
    write_rules(host, &rules)?;
    apply(host, log, c)
}

/// The published container ports and who may reach them.
pub fn list(host: &dyn Host, c: &Config) -> Vec<Published> {
    let ps = host
        .run(
            "docker",
            &["ps", "--format", "{{.Names}}\t{{.Ports}}"],
            None,
        )
        .map(|o| o.stdout)
        .unwrap_or_default();
    published(&ps, c, &custom(host))
}

/// The ports every container is set to publish, running or stopped (a stopped one publishes them again when it
/// starts), from their `HostConfig.PortBindings`. Unlike [`list`], a failure of Docker is an error, not an empty list.
/// A binding without a host address is on every address, so it counts as published beyond this server.
pub fn configured(host: &dyn Host, c: &Config) -> io::Result<Vec<Published>> {
    let ids = host
        .must("docker", &["ps", "--all", "--quiet", "--no-trunc"])?
        .stdout;
    let ids: Vec<&str> = ids
        .split_whitespace()
        .filter(|id| id.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec![
        "inspect",
        "--format",
        "{{.Name}}\t{{range $p, $b := .HostConfig.PortBindings}}{{range $b}}{{.HostIp}}:{{.HostPort}}->{{$p}}, {{end}}{{end}}",
    ];
    args.extend(ids);
    let out = host.must("docker", &args)?.stdout;
    // As `docker ps` prints them: the name without its slash, and an address for a binding on every address.
    let text: String = out
        .lines()
        .map(|l| {
            let l = l.trim_start_matches('/');
            let (name, ports) = l.split_once('\t').unwrap_or((l, ""));
            let ports: Vec<String> = ports
                .split(',')
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .map(|e| match e.strip_prefix(':') {
                    Some(rest) => format!("0.0.0.0:{rest}"),
                    None => e.to_owned(),
                })
                .collect();
            format!("{name}\t{}\n", ports.join(", "))
        })
        .collect();
    Ok(published(&text, c, &custom(host)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::config::{HostEnv, HostFacts};

    fn config(env: &str) -> Config {
        Config::resolve(
            &HostEnv::parse(env).unwrap(),
            &HostFacts {
                ram_mb: 7923,
                cpus: 4,
                disk_gb: 150,
            },
        )
    }

    #[test]
    fn apply_replaces_the_chain_and_puts_its_jump_first() {
        let host = Fake::default();
        host.file("/proc/net/if_inet6", "");
        host.fail(
            "iptables -w 30 -nL DOCKER-USER",
            "No chain/target/match by that name.",
        );
        host.answer(
            "iptables -w 30 -S DOCKER-USER",
            0,
            "-N DOCKER-USER\n-A DOCKER-USER -j RETURN\n",
        );
        host.answer("iptables -w 30 -D DOCKER-USER -j DB-GUARD", 1, "");
        host.answer(
            "ip6tables -w 30 -S DOCKER-USER",
            0,
            "-N DOCKER-USER\n-A DOCKER-USER -j DB-GUARD\n",
        );
        let log = Lines::default();
        apply(
            &host,
            &log,
            &config("MYSQL_TRUSTED_SOURCES=203.0.113.7 2001:db8::/48\n"),
        )
        .unwrap();

        assert!(host.ran("iptables -w 30 -N DOCKER-USER"));
        assert!(!host.ran("ip6tables -w 30 -N DOCKER-USER"));
        let v4 = host.stdin_of("iptables-restore -w 30 --noflush").unwrap();
        assert!(v4.contains(
            "-s 203.0.113.7 -p tcp -m conntrack --ctstate DNAT --ctorigdstport 25060 -j RETURN"
        ));
        assert!(!v4.contains("2001:db8"));
        let v6 = host.stdin_of("ip6tables-restore -w 30 --noflush").unwrap();
        assert!(v6.contains("-s 2001:db8::/48"));
        assert!(host.ran("iptables -w 30 -I DOCKER-USER 1 -j DB-GUARD"));
        assert!(!host.ran("ip6tables -w 30 -I DOCKER-USER"));
        assert_eq!(
            log.text(),
            "ok container guard active (open to everyone: nothing; limited to sources: 2 rule(s))\n"
        );
    }

    #[test]
    fn a_failing_restore_fails_apply() {
        let host = Fake::default();
        host.fail("iptables-restore", "iptables-restore: line 3 failed");
        let err = apply(&host, &Lines::default(), &config("")).unwrap_err();
        assert!(err.to_string().contains("line 3 failed"), "{err}");
    }

    #[test]
    fn allow_writes_the_rules_file_and_applies() {
        let host = Fake::default();
        host.answer("iptables -w 30 -D DOCKER-USER", 1, "");
        host.file(RULES_FILE, "26380 tcp 192.0.2.1\n");
        allow(
            &host,
            &Lines::default(),
            &config(""),
            "26379",
            &["192.0.2.5"],
        )
        .unwrap();
        assert_eq!(
            host.content(RULES_FILE).unwrap(),
            "26379 tcp 192.0.2.5\n26380 tcp 192.0.2.1\n"
        );
        assert_eq!(host.mode(RULES_FILE), Some(0o600));
        assert!(
            host.stdin_of("iptables-restore")
                .unwrap()
                .contains("--ctorigdstport 26379")
        );
        let err = allow(
            &host,
            &Lines::default(),
            &config(""),
            "26379",
            &["0.0.0.0/0"],
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        deny(&host, &Lines::default(), &config(""), "26380").unwrap();
        assert_eq!(host.content(RULES_FILE).unwrap(), "26379 tcp 192.0.2.5\n");
    }

    #[test]
    fn removing_jumps_stops_when_iptables_keeps_saying_yes() {
        // Every `-D` succeeds: an iptables that never runs out of jumps must not hang the agent.
        let host = Fake::default();
        host.file("/proc/net/if_inet6", "");
        apply(&host, &Lines::default(), &config("")).unwrap();
        assert_eq!(host.count("iptables -w 30 -D DOCKER-USER -j DB-GUARD"), 64);
    }
}
