//! `coolify-dbhost firewall`: the container port guard on the server. The rule set comes from
//! [`coolify_dbhost::firewall`]; this applies it with `iptables-restore --noflush` and checks it.

use std::io;

use coolify_dbhost::config::Config;
use coolify_dbhost::firewall::{
    CHAIN, CustomRules, Family, Published, RULES_FILE, guard_active, last_rule, published,
    rule_count, rules,
};
use serde::Serialize;

use crate::host::Host;
use crate::log::Sink;

pub const COMPONENT: &str = "firewall";

/// The subnets of the agent's network as last read from Docker, one per line: a guard applied while Docker is down,
/// as at boot before Docker starts, still closes the network.
pub fn own_networks_file() -> String {
    format!("{}/own-networks", coolify_dbhost::paths::STATE_DIR)
}

/// The subnets of the agent's own network (`databases`) on a shared host (ADR 0021), which the guard closes to
/// whatever is routed there untranslated; none on a dedicated host, whose guard drops all it does not allow anyway.
/// Read from Docker and kept in [`own_networks_file`]; while Docker does not answer, the kept ones.
pub fn own_networks(host: &dyn Host, c: &Config) -> Vec<String> {
    if !c.shared() {
        return Vec::new();
    }
    let file = own_networks_file();
    let read = host
        .run(
            "docker",
            &[
                "network",
                "inspect",
                coolify_dbhost::paths::NETWORK,
                "--format",
                "{{range .IPAM.Config}}{{.Subnet}} {{end}}",
            ],
            None,
        )
        .ok()
        .filter(|o| o.ok())
        .map(|o| o.stdout)
        .unwrap_or_default();
    let nets: Vec<String> = read
        .split_whitespace()
        .filter_map(coolify_dbhost::firewall::network)
        .map(|(_, n)| n)
        .collect();
    if nets.is_empty() {
        return host
            .read_file(&file)
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(coolify_dbhost::firewall::network)
            .map(|(_, n)| n)
            .collect();
    }
    let text = format!("{}\n", nets.join("\n"));
    if host.read_file(&file).ok().as_deref() != Some(text.as_str()) {
        let _ = host.write_file(&file, text.as_bytes(), 0o644);
    }
    nets
}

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
    let own = own_networks(host, c);
    for f in families(host) {
        // Creating DOCKER-USER before the daemon starts closes the boot-time race; Docker keeps an existing chain.
        if !ipt(host, f, &["-nL", "DOCKER-USER"])?.ok() {
            host.must(iptables(f), &["-w", "30", "-N", "DOCKER-USER"])?;
        }
        host.must_with(
            restore(f),
            &["-w", "30", "--noflush"],
            Some(rules(f, c, &custom, &own).as_bytes()),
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
    let own = own_networks(host, c);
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
                active: guard_active(
                    &user,
                    &chain,
                    rule_count(f, c, &custom, &own),
                    &last_rule(c),
                ),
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

/// The `docker ps` format of [`list`]: name and ports, and on a shared host the agent's label, to leave out
/// coolify-rs's and its applications' containers.
fn list_format(c: &Config) -> String {
    if c.shared() {
        format!(
            "{{{{.Names}}}}\t{{{{.Ports}}}}\t{{{{.Label \"{}\"}}}}",
            crate::status::MANAGED_LABEL
        )
    } else {
        "{{.Names}}\t{{.Ports}}".to_owned()
    }
}

/// The lines of `docker ps` (name, ports, label) for the agent's own containers, as name and ports.
fn own_lines(ps: &str) -> String {
    ps.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (name, ports, label) = (f.next()?, f.next().unwrap_or(""), f.next().unwrap_or(""));
            crate::docker::is_own(name, label).then(|| format!("{name}\t{ports}\n"))
        })
        .collect()
}

/// The published container ports and who may reach them. A shared host lists only its own containers.
pub fn list(host: &dyn Host, c: &Config) -> Vec<Published> {
    let format = list_format(c);
    let ps = host
        .run("docker", &["ps", "--format", &format], None)
        .map(|o| o.stdout)
        .unwrap_or_default();
    let ps = if c.shared() { own_lines(&ps) } else { ps };
    published(&ps, c, &custom(host))
}

/// The ports every container is set to publish, running or stopped (a stopped one publishes them again when it
/// starts), from their `HostConfig.PortBindings`. Unlike [`list`], a failure of Docker is an error, not an empty list.
/// A binding without a host address is on every address, so it counts as published beyond this server. A shared host
/// looks only at its own containers.
pub fn configured(host: &dyn Host, c: &Config) -> io::Result<Vec<Published>> {
    let ids = if c.shared() {
        let format = format!(
            "{{{{.ID}}}}\t{{{{.Names}}}}\t{{{{.Label \"{}\"}}}}",
            crate::status::MANAGED_LABEL
        );
        host.must(
            "docker",
            &["ps", "--all", "--no-trunc", "--format", &format],
        )?
        .stdout
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (id, name, label) = (f.next()?, f.next().unwrap_or(""), f.next().unwrap_or(""));
            crate::docker::is_own(name, label).then(|| format!("{id}\n"))
        })
        .collect()
    } else {
        host.must("docker", &["ps", "--all", "--quiet", "--no-trunc"])?
            .stdout
    };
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
    fn a_shared_host_closes_its_network_with_the_subnets_docker_gives_or_kept() {
        let host = Fake::default();
        let c = config("HOST_PLACEMENT=shared\n");
        host.answer(
            "docker network inspect databases --format",
            0,
            "10.0.5.0/24 fd00:5::/64 \n",
        );
        assert_eq!(own_networks(&host, &c), ["10.0.5.0/24", "fd00:5::/64"]);
        assert_eq!(
            host.read_file(&own_networks_file()).unwrap(),
            "10.0.5.0/24\nfd00:5::/64\n"
        );
        // At boot, before Docker answers: the kept subnets, and nothing that is not one.
        let boot = Fake::default();
        boot.answer("docker network inspect", 1, "");
        boot.file(&own_networks_file(), "10.0.5.0/24\n-A DB-GUARD -j ACCEPT\n");
        assert_eq!(own_networks(&boot, &c), ["10.0.5.0/24"]);
        // A dedicated host asks Docker nothing.
        let dedicated = Fake::default();
        assert!(own_networks(&dedicated, &config("")).is_empty());
        assert!(!dedicated.ran("docker network inspect"));
    }

    #[test]
    fn a_shared_host_lists_only_its_own_published_ports() {
        let host = Fake::default();
        host.answer(
            "docker ps --format",
            0,
            "coolify-proxy\t0.0.0.0:443->443/tcp\t\nredis-shop\t0.0.0.0:26379->6380/tcp\ttrue\nmanaged-mysql\t127.0.0.1:3306->3306/tcp\t\n",
        );
        host.answer(
            "docker ps --all --no-trunc --format",
            0,
            "aa11\tcoolify\t\nbb22\tredis-shop\ttrue\n",
        );
        host.answer("docker inspect", 0, "/redis-shop\t:26379->6380/tcp, \n");
        let c = config("HOST_PLACEMENT=shared\n");
        let names: Vec<String> = list(&host, &c).into_iter().map(|p| p.container).collect();
        assert_eq!(names, ["managed-mysql", "redis-shop"]);
        let configured = configured(&host, &c).unwrap();
        assert_eq!(configured.len(), 1);
        assert_eq!(configured[0].container, "redis-shop");
        assert!(host.ran("docker inspect --format"));
        assert!(
            host.calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.starts_with("docker inspect") && c.ends_with(" bb22")),
            "only the agent's container is inspected"
        );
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
