//! The lockout guard's rules (ADR 0016): coolify-rs must keep reaching the host over SSH.
//!
//! The agent reads the address coolify-rs connects from out of `SSH_CONNECTION`. A configuration whose
//! `SSH_ALLOWED_CIDRS` leaves that address out is refused, and the address is added to `FAIL2BAN_IGNORE_IPS`, so
//! neither the firewall nor fail2ban can shut coolify-rs out.

use std::net::IpAddr;

use crate::config::{Config, Problem};

/// The client address of `SSH_CONNECTION` (`client_ip client_port server_ip server_port`).
pub fn ssh_client(ssh_connection: &str) -> Option<IpAddr> {
    ssh_connection.split_whitespace().next()?.parse().ok()
}

/// The server port of `SSH_CONNECTION`.
pub fn ssh_port(ssh_connection: &str) -> Option<u16> {
    ssh_connection.split_whitespace().nth(3)?.parse().ok()
}

/// Whether `ip` lies in the address or network `cidr`.
pub fn contains(cidr: &str, ip: IpAddr) -> bool {
    let (net, bits) = match cidr.split_once('/') {
        Some((n, b)) => (n, b.parse::<u32>().ok()),
        None => (cidr, None),
    };
    let Ok(net) = net.parse::<IpAddr>() else {
        return false;
    };
    match (net, ip) {
        (IpAddr::V4(n), IpAddr::V4(a)) => {
            let bits = bits.unwrap_or(32).min(32);
            let mask = if bits == 0 {
                0
            } else {
                u32::MAX << (32 - bits)
            };
            u32::from(n) & mask == u32::from(a) & mask
        }
        (IpAddr::V6(n), IpAddr::V6(a)) => {
            let bits = bits.unwrap_or(128).min(128);
            let mask = if bits == 0 {
                0
            } else {
                u128::MAX << (128 - bits)
            };
            u128::from(n) & mask == u128::from(a) & mask
        }
        // An IPv4 client reaching an IPv6 socket shows as ::ffff:a.b.c.d.
        (IpAddr::V4(_), IpAddr::V6(a)) => a
            .to_ipv4_mapped()
            .is_some_and(|v4| contains(cidr, IpAddr::V4(v4))),
        (IpAddr::V6(_), IpAddr::V4(_)) => false,
    }
}

/// Whether the space-separated list lets `ip` in. An empty list lets everyone in.
pub fn allows(list: &str, ip: IpAddr) -> bool {
    let mut items = list.split_whitespace().peekable();
    items.peek().is_none() || items.any(|c| contains(c, ip))
}

/// The problem with a configuration that would shut coolify-rs out, if any.
pub fn lockout_problem(c: &Config, client: Option<IpAddr>) -> Option<Problem> {
    let client = client?;
    let cidrs = c.get("SSH_ALLOWED_CIDRS");
    (!allows(cidrs, client)).then(|| {
        Problem::at(
            "SSH_ALLOWED_CIDRS",
            format!(
                "SSH_ALLOWED_CIDRS must include {client}, the address coolify-rs connects from; otherwise the firewall would shut it out"
            ),
        )
    })
}

/// `FAIL2BAN_IGNORE_IPS` with `ip` added, when no entry covers it yet.
pub fn with_ignored(list: &str, ip: IpAddr) -> String {
    if list.split_whitespace().any(|c| contains(c, ip)) {
        return list.trim().to_owned();
    }
    let mut items: Vec<String> = list.split_whitespace().map(str::to_owned).collect();
    items.push(ip.to_string());
    items.join(" ")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::config::{HostEnv, HostFacts};

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn reads_ssh_connection() {
        assert_eq!(
            ssh_client("203.0.113.5 51234 198.51.100.2 22"),
            Some(ip("203.0.113.5"))
        );
        assert_eq!(ssh_port("203.0.113.5 51234 198.51.100.2 2222"), Some(2222));
        assert_eq!(
            ssh_client("2001:db8::5 51234 2001:db8::1 22"),
            Some(ip("2001:db8::5"))
        );
        assert_eq!(ssh_client(""), None);
        assert_eq!(ssh_client("not-an-ip 1 2 3"), None);
    }

    #[test]
    fn networks_contain_their_addresses() {
        assert!(contains("203.0.113.0/24", ip("203.0.113.77")));
        assert!(!contains("203.0.113.0/24", ip("203.0.114.1")));
        assert!(contains("203.0.113.5", ip("203.0.113.5")));
        assert!(!contains("203.0.113.5", ip("203.0.113.6")));
        assert!(contains("2001:db8::/32", ip("2001:db8:1::9")));
        assert!(!contains("2001:db8::/32", ip("2001:db9::1")));
        assert!(contains("203.0.113.0/24", ip("::ffff:203.0.113.9")));
        assert!(!contains("2001:db8::/32", ip("203.0.113.9")));
        assert!(!contains("garbage", ip("203.0.113.9")));
        assert!(allows("", ip("192.0.2.1")));
        assert!(allows("10.0.0.0/8 192.0.2.0/24", ip("192.0.2.1")));
        assert!(!allows("10.0.0.0/8", ip("192.0.2.1")));
    }

    #[test]
    fn a_list_that_leaves_coolify_rs_out_is_refused() {
        let facts = HostFacts {
            ram_mb: 7923,
            cpus: 4,
            disk_gb: 150,
        };
        let c = |env: &str| Config::resolve(&HostEnv::parse(env).unwrap(), &facts);
        let client = Some(ip("203.0.113.5"));
        assert!(lockout_problem(&c(""), client).is_none());
        assert!(lockout_problem(&c("SSH_ALLOWED_CIDRS=203.0.113.0/24\n"), client).is_none());
        let p = lockout_problem(&c("SSH_ALLOWED_CIDRS=198.51.100.0/24\n"), client).unwrap();
        assert_eq!(p.key.as_deref(), Some("SSH_ALLOWED_CIDRS"));
        assert!(p.message.contains("203.0.113.5"));
        assert!(lockout_problem(&c("SSH_ALLOWED_CIDRS=198.51.100.0/24\n"), None).is_none());
    }

    #[test]
    fn the_client_is_ignored_by_fail2ban_once() {
        assert_eq!(with_ignored("", ip("203.0.113.5")), "203.0.113.5");
        assert_eq!(
            with_ignored("10.0.0.1", ip("203.0.113.5")),
            "10.0.0.1 203.0.113.5"
        );
        assert_eq!(
            with_ignored("203.0.113.0/24", ip("203.0.113.5")),
            "203.0.113.0/24"
        );
    }
}
