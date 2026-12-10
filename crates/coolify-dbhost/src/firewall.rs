//! The container port guard.
//!
//! Docker publishes ports with DNAT in PREROUTING, so the packets never reach the INPUT chain that ufw filters. The
//! guard is a chain, `DB-GUARD`, first in `DOCKER-USER`: it drops everything that does not come from a Docker bridge,
//! loopback or a trusted interface, except the engines' public ports from their trusted sources and the custom rules
//! of `coolify-dbhost firewall allow`. Ports are compared with the original destination port, before DNAT.
//!
//! Nothing is open to everyone: a database host serves no web interface, so 80 and 443 stay closed.
//!
//! A shared host (ADR 0021) runs beside coolify-rs, its proxy and its applications, whose published ports are not the
//! agent's. There the guard drops only the rest of the ports it guards, the engines' and the custom rules', and
//! returns everything else to Docker's chains.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::config::{Config, is_source};

/// The chain. The backups and the tenant contract know it by this name.
pub const CHAIN: &str = "DB-GUARD";
/// The custom rules, one `port proto source` per line, mode 0600. Part of the backups.
pub const RULES_FILE: &str = "/etc/coolify-dbhost/firewall.rules";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Proto {
    Tcp,
    Udp,
}

impl Proto {
    pub fn as_str(self) -> &'static str {
        match self {
            Proto::Tcp => "tcp",
            Proto::Udp => "udp",
        }
    }
}

/// IPv4 or IPv6: one rule set each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Family {
    V4,
    V6,
}

impl Family {
    pub fn number(self) -> u8 {
        match self {
            Family::V4 => 4,
            Family::V6 => 6,
        }
    }
}

/// A port that is open to certain sources.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Rule {
    pub port: u16,
    pub proto: Proto,
    pub source: String,
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.port, self.proto.as_str(), self.source)
    }
}

/// Parses a port: `26379`, `26379/tcp` or `10000/udp`.
pub fn parse_port(s: &str) -> Result<(u16, Proto), String> {
    const USAGE: &str = "a port looks like 26379, 26379/tcp or 10000/udp";
    let (port, proto) = match s.split_once('/') {
        Some((p, "tcp")) => (p, Proto::Tcp),
        Some((p, "udp")) => (p, Proto::Udp),
        Some(_) => return Err(USAGE.to_owned()),
        None => (s, Proto::Tcp),
    };
    let digits_ok = !port.is_empty()
        && port.len() <= 5
        && !port.starts_with('0')
        && port.bytes().all(|b| b.is_ascii_digit());
    match port.parse::<u32>() {
        Ok(n) if digits_ok && (1..=65535).contains(&n) => Ok((n as u16, proto)),
        _ => Err(USAGE.to_owned()),
    }
}

/// The custom rules of `firewall.rules`: lines of a port, a protocol and a source other than `any`, sorted and unique.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CustomRules(BTreeSet<Rule>);

impl CustomRules {
    /// Reads the file. A line that is not a rule is skipped.
    pub fn parse(text: &str) -> CustomRules {
        let mut rules = BTreeSet::new();
        for line in text.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [port, proto, source] = fields.as_slice() else {
                continue;
            };
            if *source == "any" {
                continue;
            }
            let proto = match *proto {
                "tcp" => Proto::Tcp,
                "udp" => Proto::Udp,
                _ => continue,
            };
            let Ok(port) = port.parse::<u16>() else {
                continue;
            };
            rules.insert(Rule {
                port,
                proto,
                source: (*source).to_owned(),
            });
        }
        CustomRules(rules)
    }

    /// The file's content: one rule per line, sorted, unique, ending with a line break. Empty when there is no rule.
    pub fn render(&self) -> String {
        self.0.iter().map(|r| format!("{r}\n")).collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Rule> {
        self.0.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Opens a port to these sources: the port's earlier sources are replaced by these. A database server never opens a
    /// port to the whole internet: every rule names its sources.
    pub fn allow(&mut self, port: &str, sources: &[&str]) -> Result<(), String> {
        let (port, proto) = parse_port(port)?;
        if sources.is_empty() {
            return Err(format!(
                "name the addresses that may use port {port}: coolify-dbhost firewall allow {port} 203.0.113.7"
            ));
        }
        for s in sources {
            if !is_source(s) {
                return Err(format!(
                    "'{s}' is not an IP address or network (a /0 network is refused)"
                ));
            }
        }
        self.0.retain(|r| !(r.port == port && r.proto == proto));
        for s in sources {
            self.0.insert(Rule {
                port,
                proto,
                source: (*s).to_owned(),
            });
        }
        Ok(())
    }

    /// Closes a port: every rule of the port goes.
    pub fn deny(&mut self, port: &str) -> Result<(), String> {
        let (port, proto) = parse_port(port)?;
        self.0.retain(|r| !(r.port == port && r.proto == proto));
        Ok(())
    }
}

/// Every port that is open to sources, the engines' first.
pub fn limited(c: &Config, custom: &CustomRules) -> Vec<Rule> {
    let mut out = Vec::new();
    let engine = |out: &mut Vec<Rule>, enabled: bool, port: &str, sources: &str| {
        let Ok(port) = port.parse::<u16>() else {
            return;
        };
        if !enabled {
            return;
        }
        for s in sources.split_whitespace() {
            out.push(Rule {
                port,
                proto: Proto::Tcp,
                source: s.to_owned(),
            });
        }
    };
    engine(
        &mut out,
        c.mysql_enabled(),
        c.get("MYSQL_PUBLIC_PORT"),
        c.get("MYSQL_TRUSTED_SOURCES"),
    );
    engine(
        &mut out,
        c.postgres_enabled(),
        c.get("POSTGRES_PUBLIC_PORT"),
        c.get("POSTGRES_TRUSTED_SOURCES"),
    );
    out.extend(custom.iter().cloned());
    out
}

/// The ports a shared host guards: the public ports of the engines that run, and the ports of the custom rules.
pub fn guarded(c: &Config, custom: &CustomRules) -> BTreeSet<(u16, Proto)> {
    let mut out = BTreeSet::new();
    for (enabled, key) in [
        (c.mysql_enabled(), "MYSQL_PUBLIC_PORT"),
        (c.postgres_enabled(), "POSTGRES_PUBLIC_PORT"),
    ] {
        if let (true, Ok(port)) = (enabled, c.get(key).parse::<u16>()) {
            out.insert((port, Proto::Tcp));
        }
    }
    out.extend(custom.iter().map(|r| (r.port, r.proto)));
    out
}

/// The rule that ends the chain: everything else is dropped on a dedicated host, and goes on to Docker's chains on a
/// shared one.
pub fn last_rule(c: &Config) -> String {
    let target = if c.shared() { "RETURN" } else { "DROP" };
    format!("-A {CHAIN} -j {target}")
}

/// The guard of one family as the input of `iptables-restore --noflush`. Declaring the existing chain flushes it, so
/// the whole guard is replaced in one atomic commit.
/// A network in CIDR notation, as `docker network inspect` gives a subnet, with its family; `None` for anything else, so
/// nothing but an address and a prefix reaches `iptables-restore`.
pub fn network(s: &str) -> Option<(Family, String)> {
    let (addr, prefix) = s.trim().split_once('/')?;
    let ip: std::net::IpAddr = addr.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    let (family, max) = if ip.is_ipv4() {
        (Family::V4, 32)
    } else {
        (Family::V6, 128)
    };
    (prefix <= max).then(|| (family, format!("{ip}/{prefix}")))
}

/// The rules of one family. `own` are the subnets of the agent's own network (`databases`), which only a shared host
/// needs: see the module's documentation.
pub fn rules(family: Family, c: &Config, custom: &CustomRules, own: &[String]) -> String {
    let mut out = String::from("*filter\n");
    out.push_str(&format!(":{CHAIN} - [0:0]\n"));
    out.push_str(&format!(
        "-A {CHAIN} -m conntrack --ctstate RELATED,ESTABLISHED -j RETURN\n"
    ));
    out.push_str(&format!("-A {CHAIN} -i lo -j RETURN\n"));
    out.push_str(&format!("-A {CHAIN} -i docker0 -j RETURN\n"));
    out.push_str(&format!("-A {CHAIN} -i br-+ -j RETURN\n"));
    for i in c.words("FIREWALL_TRUSTED_INTERFACES") {
        out.push_str(&format!("-A {CHAIN} -i {i} -j RETURN\n"));
    }
    for r in limited(c, custom) {
        let v6 = r.source.contains(':');
        if (family == Family::V4 && v6) || (family == Family::V6 && !v6) {
            continue;
        }
        out.push_str(&format!(
            "-A {CHAIN} -s {} -p {} -m conntrack --ctstate DNAT --ctorigdstport {} -j RETURN\n",
            r.source,
            r.proto.as_str(),
            r.port
        ));
    }
    if c.shared() {
        for (port, proto) in guarded(c, custom) {
            out.push_str(&format!(
                "-A {CHAIN} -p {} -m conntrack --ctstate DNAT --ctorigdstport {port} -j DROP\n",
                proto.as_str()
            ));
        }
        // A packet routed straight to a container's address, past every published port, was never translated. Docker
        // accepts it for a published port all the same, and the last rule of a dedicated host is what drops it. Here
        // the last rule returns, so whatever comes from outside into the agent's own network untranslated is dropped.
        for net in own.iter().filter_map(|n| network(n)) {
            if net.0 == family {
                out.push_str(&format!(
                    "-A {CHAIN} -d {} -m conntrack ! --ctstate DNAT -j DROP\n",
                    net.1
                ));
            }
        }
    }
    out.push_str(&last_rule(c));
    out.push_str("\nCOMMIT\n");
    out
}

/// How many `-A` lines [`rules`] has: `status` compares it with the chain in the kernel.
pub fn rule_count(family: Family, c: &Config, custom: &CustomRules, own: &[String]) -> usize {
    rules(family, c, custom, own)
        .lines()
        .filter(|l| l.starts_with("-A "))
        .count()
}

/// The jump that must come first in `DOCKER-USER`.
pub fn jump() -> String {
    format!("-A DOCKER-USER -j {CHAIN}")
}

/// Whether the guard of one family is active, from `iptables -S DOCKER-USER` and `iptables -S DB-GUARD`: the jump
/// comes first, the chain ends with `last_rule` and has as many rules as [`rules`].
pub fn guard_active(
    docker_user: &str,
    chain: &str,
    expected_rules: usize,
    last_rule: &str,
) -> bool {
    let first = docker_user.lines().find(|l| l.starts_with("-A "));
    let appended: Vec<&str> = chain.lines().filter(|l| l.starts_with("-A ")).collect();
    first == Some(jump().as_str())
        && chain.lines().last() == Some(last_rule)
        && appended.len() == expected_rules
}

/// Who outside may reach a published port.
pub fn reach(port: u16, proto: Proto, c: &Config, custom: &CustomRules) -> Vec<String> {
    let mut sources: Vec<String> = limited(c, custom)
        .into_iter()
        .filter(|r| r.port == port && r.proto == proto)
        .map(|r| r.source)
        .collect();
    sources.sort();
    sources.dedup();
    sources
}

/// One published port of `docker ps --format '{{.Names}}\t{{.Ports}}'`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    pub container: String,
    pub port: u16,
    pub proto: Proto,
    /// Bound to 127.0.0.1 or ::1: this server only.
    pub local: bool,
    /// The sources that may reach it; empty when it is blocked or local.
    pub sources: Vec<String>,
}

/// The published ports of the containers, and who may reach them. Sorted and unique.
pub fn published(docker_ps: &str, c: &Config, custom: &CustomRules) -> Vec<Published> {
    let mut out = Vec::new();
    for line in docker_ps.lines() {
        let Some((name, ports)) = line.split_once('\t') else {
            continue;
        };
        for entry in ports.split(',').map(str::trim) {
            let Some((address, target)) = entry.split_once("->") else {
                continue;
            };
            let proto = match target.rsplit_once('/').map(|(_, p)| p) {
                Some("udp") => Proto::Udp,
                _ => Proto::Tcp,
            };
            let Some(port) = address
                .rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
            else {
                continue;
            };
            let local = address.starts_with("127.0.0.1:") || address.starts_with("[::1]:");
            out.push(Published {
                container: name.chars().take(34).collect(),
                port,
                proto,
                local,
                sources: if local {
                    Vec::new()
                } else {
                    reach(port, proto, c, custom)
                },
            });
        }
    }
    out.sort_by(|a, b| {
        (&a.container, a.port, a.proto, a.local).cmp(&(&b.container, b.port, b.proto, b.local))
    });
    out.dedup();
    out
}

/// The text of `list`.
pub fn list_text(ports: &[Published]) -> String {
    let mut out = format!(
        "{:<34} {:<12} {}\n",
        "CONTAINER", "PORT", "REACHABLE FROM OUTSIDE"
    );
    for p in ports {
        let who = if p.local {
            "no (this server only)".to_owned()
        } else if p.sources.is_empty() {
            "no (blocked)".to_owned()
        } else {
            p.sources.join(",")
        };
        out.push_str(&format!(
            "{:<34} {:<12} {who}\n",
            p.container,
            format!("{}/{}", p.port, p.proto.as_str())
        ));
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::config::{HostEnv, HostFacts};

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
    fn ports_parse_with_or_without_a_protocol() {
        assert_eq!(parse_port("26379"), Ok((26379, Proto::Tcp)));
        assert_eq!(parse_port("26379/tcp"), Ok((26379, Proto::Tcp)));
        assert_eq!(parse_port("10000/udp"), Ok((10000, Proto::Udp)));
        for bad in [
            "",
            "0",
            "65536",
            "080",
            "26379/sctp",
            "26379/",
            "abc",
            "123456",
            "-1",
            "1 2",
        ] {
            assert!(parse_port(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_guard_drops_everything_but_trusted_sources() {
        let c = config(
            "MYSQL_TRUSTED_SOURCES=203.0.113.7 2001:db8::/48\nPOSTGRES_TRUSTED_SOURCES=198.51.100.0/24\nFIREWALL_TRUSTED_INTERFACES=wg0\n",
        );
        let mut custom = CustomRules::default();
        custom.allow("26379", &["192.0.2.10"]).unwrap();
        let v4 = rules(Family::V4, &c, &custom, &[]);
        assert_eq!(
            v4,
            "*filter
:DB-GUARD - [0:0]
-A DB-GUARD -m conntrack --ctstate RELATED,ESTABLISHED -j RETURN
-A DB-GUARD -i lo -j RETURN
-A DB-GUARD -i docker0 -j RETURN
-A DB-GUARD -i br-+ -j RETURN
-A DB-GUARD -i wg0 -j RETURN
-A DB-GUARD -s 203.0.113.7 -p tcp -m conntrack --ctstate DNAT --ctorigdstport 25060 -j RETURN
-A DB-GUARD -s 198.51.100.0/24 -p tcp -m conntrack --ctstate DNAT --ctorigdstport 25061 -j RETURN
-A DB-GUARD -s 192.0.2.10 -p tcp -m conntrack --ctstate DNAT --ctorigdstport 26379 -j RETURN
-A DB-GUARD -j DROP
COMMIT
"
        );
        let v6 = rules(Family::V6, &c, &custom, &[]);
        assert!(
            v6.contains(
                "-s 2001:db8::/48 -p tcp -m conntrack --ctstate DNAT --ctorigdstport 25060"
            )
        );
        assert!(!v6.contains("203.0.113.7"));
        assert!(!v4.contains("2001:db8"));
        assert!(!v4.contains("--ctorigdstport 80") && !v4.contains("--ctorigdstport 443"));
        assert_eq!(rule_count(Family::V4, &c, &custom, &[]), 9);
    }

    #[test]
    fn a_shared_host_drops_what_is_routed_into_its_network_untranslated() {
        let c = config("HOST_PLACEMENT=shared\nMANAGED_POSTGRES_ENABLED=false\n");
        let custom = CustomRules::default();
        let own = [
            "10.0.5.0/24".to_owned(),
            "fd00:5::/64".to_owned(),
            "10.0.6.0/24\n-A DB-GUARD -j ACCEPT".to_owned(),
            "not a network".to_owned(),
            "10.0.7.0/33".to_owned(),
        ];
        let v4 = rules(Family::V4, &c, &custom, &own);
        assert!(
            v4.ends_with(
                "-A DB-GUARD -d 10.0.5.0/24 -m conntrack ! --ctstate DNAT -j DROP\n-A DB-GUARD -j RETURN\nCOMMIT\n"
            ),
            "{v4}"
        );
        assert!(!v4.contains("ACCEPT") && !v4.contains("10.0.6") && !v4.contains("10.0.7"));
        assert!(!v4.contains("fd00"));
        let v6 = rules(Family::V6, &c, &custom, &own);
        assert!(v6.contains("-A DB-GUARD -d fd00:5::/64 -m conntrack ! --ctstate DNAT -j DROP\n"));
        assert_eq!(
            rule_count(Family::V4, &c, &custom, &own),
            rule_count(Family::V4, &c, &custom, &[]) + 1
        );
        // A dedicated host's last rule drops it already.
        let dedicated = config("");
        assert_eq!(
            rules(Family::V4, &dedicated, &custom, &own),
            rules(Family::V4, &dedicated, &custom, &[])
        );
        assert_eq!(
            network(" 10.0.5.0/24 "),
            Some((Family::V4, "10.0.5.0/24".to_owned()))
        );
        assert_eq!(network("10.0.5.0"), None);
    }

    #[test]
    fn a_shared_host_guards_only_its_own_ports() {
        let c = config(
            "HOST_PLACEMENT=shared\nMYSQL_TRUSTED_SOURCES=203.0.113.7\nMANAGED_POSTGRES_ENABLED=false\n",
        );
        let mut custom = CustomRules::default();
        custom.allow("26379", &["192.0.2.10"]).unwrap();
        let v4 = rules(Family::V4, &c, &custom, &[]);
        assert_eq!(
            v4,
            "*filter
:DB-GUARD - [0:0]
-A DB-GUARD -m conntrack --ctstate RELATED,ESTABLISHED -j RETURN
-A DB-GUARD -i lo -j RETURN
-A DB-GUARD -i docker0 -j RETURN
-A DB-GUARD -i br-+ -j RETURN
-A DB-GUARD -s 203.0.113.7 -p tcp -m conntrack --ctstate DNAT --ctorigdstport 25060 -j RETURN
-A DB-GUARD -s 192.0.2.10 -p tcp -m conntrack --ctstate DNAT --ctorigdstport 26379 -j RETURN
-A DB-GUARD -p tcp -m conntrack --ctstate DNAT --ctorigdstport 25060 -j DROP
-A DB-GUARD -p tcp -m conntrack --ctstate DNAT --ctorigdstport 26379 -j DROP
-A DB-GUARD -j RETURN
COMMIT
"
        );
        // Without trusted sources the engine's port is still the agent's: nobody outside reaches it.
        let v6 = rules(Family::V6, &c, &custom, &[]);
        assert!(v6.contains("--ctorigdstport 25060 -j DROP"));
        assert!(!v6.contains("-s 203.0.113.7"));
        assert!(!v6.contains("--ctorigdstport 25061"), "PostgreSQL is off");
        assert!(!v4.contains("--ctorigdstport 80 ") && !v4.contains("--ctorigdstport 443 "));
        assert_eq!(last_rule(&c), "-A DB-GUARD -j RETURN");
        assert_eq!(rule_count(Family::V4, &c, &custom, &[]), 9);
        let chain = v4
            .lines()
            .filter(|l| l.starts_with("-A "))
            .collect::<Vec<_>>()
            .join("\n");
        let user = "-N DOCKER-USER\n-A DOCKER-USER -j DB-GUARD\n-A DOCKER-USER -j RETURN";
        assert!(guard_active(user, &chain, 9, &last_rule(&c)));
        assert!(!guard_active(user, &chain, 9, "-A DB-GUARD -j DROP"));
    }

    #[test]
    fn a_disabled_engine_opens_nothing() {
        let c = config("MANAGED_MYSQL_ENABLED=false\nMYSQL_TRUSTED_SOURCES=203.0.113.7\n");
        assert!(!rules(Family::V4, &c, &CustomRules::default(), &[]).contains("25060"));
    }

    #[test]
    fn custom_rules_replace_a_port_and_never_open_it_to_everyone() {
        let mut r = CustomRules::parse(
            "26379 tcp 192.0.2.1\n26379 tcp any\nbad line\n26380 udp 192.0.2.2\n",
        );
        assert_eq!(r.render(), "26379 tcp 192.0.2.1\n26380 udp 192.0.2.2\n");
        r.allow("26379/tcp", &["192.0.2.5", "192.0.2.6"]).unwrap();
        assert_eq!(
            r.render(),
            "26379 tcp 192.0.2.5\n26379 tcp 192.0.2.6\n26380 udp 192.0.2.2\n"
        );
        assert!(
            r.allow("26379", &[])
                .unwrap_err()
                .contains("name the addresses")
        );
        assert_eq!(
            r.allow("26379", &["0.0.0.0/0"]).unwrap_err(),
            "'0.0.0.0/0' is not an IP address or network (a /0 network is refused)"
        );
        assert!(r.allow("26379", &["10.0.0.0/7"]).is_err());
        assert!(r.allow("26379", &["2001:db8::/15"]).is_err());
        r.deny("26380/udp").unwrap();
        assert_eq!(r.render(), "26379 tcp 192.0.2.5\n26379 tcp 192.0.2.6\n");
        r.deny("26379").unwrap();
        assert!(r.is_empty() && r.render().is_empty());
    }

    #[test]
    fn status_wants_the_jump_first_and_every_rule() {
        let c = config("");
        let custom = CustomRules::default();
        let n = rule_count(Family::V4, &c, &custom, &[]);
        let chain = format!(
            "-N DB-GUARD\n{}",
            rules(Family::V4, &c, &custom, &[])
                .lines()
                .filter(|l| l.starts_with("-A "))
                .map(|l| format!("{l}\n"))
                .collect::<String>()
        );
        let user = "-N DOCKER-USER\n-A DOCKER-USER -j DB-GUARD\n-A DOCKER-USER -j RETURN\n";
        let last = last_rule(&c);
        assert_eq!(last, "-A DB-GUARD -j DROP");
        assert!(guard_active(user, chain.trim_end(), n, &last));
        assert!(!guard_active(
            "-N DOCKER-USER\n-A DOCKER-USER -j RETURN\n-A DOCKER-USER -j DB-GUARD\n",
            &chain,
            n,
            &last
        ));
        assert!(!guard_active(user, &chain, n + 1, &last));
        assert!(!guard_active(user, "-N DB-GUARD\n", 0, &last));
    }

    #[test]
    fn list_shows_who_reaches_each_published_port() {
        let c = config("MYSQL_TRUSTED_SOURCES=203.0.113.7\n");
        let mut custom = CustomRules::default();
        custom.allow("26380", &["192.0.2.9"]).unwrap();
        let ps = "managed-mysql\t0.0.0.0:25060->3306/tcp, [::]:25060->3306/tcp\n\
                  redis-shop\t127.0.0.1:26379->6379/tcp\n\
                  redis-blog\t0.0.0.0:26380->6379/tcp\n\
                  redis-old\t0.0.0.0:26381->6379/tcp\n\
                  managed-postgresql\t5432/tcp\n";
        let ports = published(ps, &c, &custom);
        assert_eq!(
            list_text(&ports),
            "CONTAINER                          PORT         REACHABLE FROM OUTSIDE
managed-mysql                      25060/tcp    203.0.113.7
redis-blog                         26380/tcp    192.0.2.9
redis-old                          26381/tcp    no (blocked)
redis-shop                         26379/tcp    no (this server only)
"
        );
    }
}
