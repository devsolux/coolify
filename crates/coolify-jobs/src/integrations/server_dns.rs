//! `ServerDnsAddresses` (v4.7.9): the addresses that DNS records of the resources on a server
//! point to. The public IPs of a server (`server_settings.public_ipv4` / `public_ipv6`, or the
//! instance settings for the server that runs Coolify) win over its SSH address: Coolify can
//! connect to a server over a private network while DNS records point to its public IP.

use std::net::IpAddr;

use coolify_db::Db;

use super::cloudflare::is_public_address;

/// `filter_var($v, FILTER_VALIDATE_IP, FILTER_FLAG_IPV4)` / `FILTER_FLAG_IPV6`.
fn ip_version(address: &str) -> Option<u8> {
    match address.parse::<IpAddr>() {
        Ok(IpAddr::V4(_)) => Some(4),
        Ok(IpAddr::V6(_)) => Some(6),
        Err(_) => None,
    }
}

/// `filled()` of a string column.
fn filled(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// `normalizeIpAddress($value)`: an IPv6 address without brackets in its canonical form; other
/// values trimmed.
pub fn normalize_ip_address(value: &str) -> String {
    let value = value.trim();
    let without_brackets = value.trim_matches(['[', ']']);
    match without_brackets.parse::<std::net::Ipv6Addr>() {
        Ok(ip) => ip.to_string(),
        Err(_) => value.to_owned(),
    }
}

/// The `public_ipv4` / `public_ipv6` mutator of `ServerSetting`: a blank value is stored as null,
/// anything else through `normalizeIpAddress()`.
pub fn normalize_public_ip(value: Option<&str>) -> Option<String> {
    value
        .filter(|v| !v.trim().is_empty())
        .map(normalize_ip_address)
}

/// `resolveServerIpAddress($ipOrHost)`: `(ip, configured)`. An IP (brackets stripped) is its own
/// `ip`; a hostname resolves to its first A record, else its first AAAA record; `ip` is `None`
/// when it does not resolve.
pub async fn resolve_server_ip(ip_or_host: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(configured) = ip_or_host.map(str::trim).filter(|c| !c.is_empty()) else {
        return (None, None);
    };
    let candidate = configured.trim_matches(['[', ']']);
    if candidate.parse::<IpAddr>().is_ok() {
        return (Some(candidate.to_owned()), Some(configured.to_owned()));
    }
    let found: Vec<IpAddr> = match tokio::net::lookup_host((candidate, 0)).await {
        Ok(addrs) => addrs.map(|a| a.ip()).collect(),
        Err(_) => Vec::new(),
    };
    let ip = found
        .iter()
        .find(|ip| ip.is_ipv4())
        .or_else(|| found.iter().find(|ip| ip.is_ipv6()))
        .map(ToString::to_string);
    (ip, Some(configured.to_owned()))
}

/// `ServerDnsAddresses`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerDnsAddresses {
    /// The resolved IP, or the configured value when it does not resolve.
    pub address: Option<String>,
    /// The address as configured (can be a hostname).
    pub configured: Option<String>,
    /// The IPv4 for DNS records (see [`ips_by_family`]).
    pub public_ipv4: Option<String>,
    /// The IPv6 for DNS records (see [`ips_by_family`]).
    pub public_ipv6: Option<String>,
}

/// `ServerDnsAddresses::publicIps($server)`: the public IPv4 and IPv6 set for a server. The
/// server that runs Coolify (id 0) uses the instance settings.
pub async fn public_ips(db: &Db, server_id: Option<i64>) -> (Option<String>, Option<String>) {
    let Some(server_id) = server_id else {
        return (None, None);
    };
    let row: Option<(Option<String>, Option<String>)> = if server_id == 0 {
        sqlx::query_as("SELECT public_ipv4, public_ipv6 FROM instance_settings WHERE id = 0")
            .fetch_optional(db.pool())
            .await
            .ok()
            .flatten()
    } else {
        sqlx::query_as(
            "SELECT public_ipv4, public_ipv6 FROM server_settings WHERE server_id = $1 LIMIT 1",
        )
        .bind(server_id)
        .fetch_optional(db.pool())
        .await
        .ok()
        .flatten()
    };
    let (v4, v6) = row.unwrap_or_default();
    (filled(v4), filled(v6))
}

/// `ServerDnsAddresses::ipsByFamily($server)` from the public IPs of the server and its `ip`:
/// the public IP of each family, or else the server IP when it is of that family. A public IPv6
/// alone must not hide the IPv4 of the server, and the other way around.
pub async fn ips_by_family_of(
    public: (Option<String>, Option<String>),
    server_ip: Option<&str>,
) -> (Option<String>, Option<String>) {
    let (mut ipv4, mut ipv6) = public;
    if ipv4.is_some() && ipv6.is_some() {
        return (ipv4, ipv6);
    }
    if let (Some(ip), _) = resolve_server_ip(server_ip).await {
        if ipv4.is_none() && ip_version(&ip) == Some(4) {
            ipv4 = Some(ip.clone());
        }
        if ipv6.is_none() && ip_version(&ip) == Some(6) {
            ipv6 = Some(ip);
        }
    }
    (ipv4, ipv6)
}

/// `ServerDnsAddresses::ipsByFamily($server)`.
pub async fn ips_by_family(db: &Db, server_id: Option<i64>) -> (Option<String>, Option<String>) {
    let Some(id) = server_id else {
        return (None, None);
    };
    let public = public_ips(db, Some(id)).await;
    if public.0.is_some() && public.1.is_some() {
        return public;
    }
    let ip = server_ip(db, id).await;
    ips_by_family_of(public, ip.as_deref()).await
}

async fn server_ip(db: &Db, server_id: i64) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>("SELECT ip FROM servers WHERE id = $1")
        .bind(server_id)
        .fetch_optional(db.pool())
        .await
        .ok()
        .flatten()
        .flatten()
}

impl ServerDnsAddresses {
    /// `ServerDnsAddresses::forServer($server)`; `None` (no server) has no addresses. A server id
    /// that does not exist behaves like no server.
    pub async fn for_server(db: &Db, server_id: Option<i64>) -> Self {
        let Some(id) = server_id else {
            return Self::default();
        };
        let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM servers WHERE id = $1")
            .bind(id)
            .fetch_optional(db.pool())
            .await
            .ok()
            .flatten();
        if exists.is_none() {
            return Self::default();
        }
        let ip = server_ip(db, id).await;
        let public = public_ips(db, Some(id)).await;
        Self::from_parts(public, ip.as_deref()).await
    }

    /// `forServer()` from the server's public IPs and its `ip`.
    pub async fn from_parts(
        public: (Option<String>, Option<String>),
        server_ip: Option<&str>,
    ) -> Self {
        let configured = public
            .0
            .clone()
            .or_else(|| public.1.clone())
            .or_else(|| server_ip.map(str::to_owned));
        let (resolved, configured) = resolve_server_ip(configured.as_deref()).await;
        let (public_ipv4, public_ipv6) = ips_by_family_of(public, server_ip).await;
        Self {
            address: resolved.or_else(|| configured.clone()),
            configured,
            public_ipv4,
            public_ipv6,
        }
    }

    /// `addresses()`: the IPv4 and IPv6 address.
    pub fn addresses(&self) -> (Option<String>, Option<String>) {
        let (mut ipv4, mut ipv6) = (None, None);
        if let Some(a) = self.address.as_deref().filter(|a| !a.trim().is_empty()) {
            match ip_version(a) {
                Some(4) => ipv4 = Some(a.to_owned()),
                Some(6) => ipv6 = Some(a.to_owned()),
                _ => {}
            }
        }
        if ipv4.is_none() {
            ipv4 = self
                .public_ipv4
                .clone()
                .filter(|v| ip_version(v) == Some(4));
        }
        if ipv6.is_none() {
            ipv6 = self
                .public_ipv6
                .clone()
                .filter(|v| ip_version(v) == Some(6));
        }
        (ipv4, ipv6)
    }

    /// `addresses()` without the missing ones, IPv4 first.
    pub fn address_list(&self) -> Vec<String> {
        let (v4, v6) = self.addresses();
        [v4, v6].into_iter().flatten().collect()
    }

    /// `publicAddresses()`: the addresses that a DNS provider may publish (IPv4 first).
    pub fn public_addresses(&self) -> Vec<String> {
        self.address_list()
            .into_iter()
            .filter(|a| is_public_address(a))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Option<String> {
        Some(v.to_owned())
    }

    #[tokio::test]
    async fn public_ips_win_over_the_ssh_address() {
        // A public address: `public_addresses()` leaves out documentation ranges such as
        // 203.0.113.0/24 (`isPublicAddress()`).
        let a = ServerDnsAddresses::from_parts((s("93.184.216.34"), None), Some("10.0.0.5")).await;
        assert_eq!(a.configured.as_deref(), Some("93.184.216.34"));
        assert_eq!(a.address.as_deref(), Some("93.184.216.34"));
        assert_eq!(a.addresses(), (s("93.184.216.34"), None));
        assert_eq!(a.public_addresses(), ["93.184.216.34"]);
    }

    #[tokio::test]
    async fn a_public_ipv6_alone_keeps_the_ipv4_of_the_server() {
        let a =
            ServerDnsAddresses::from_parts((None, s("2001:db8::5")), Some("198.51.100.4")).await;
        assert_eq!(a.configured.as_deref(), Some("2001:db8::5"));
        assert_eq!(a.addresses(), (s("198.51.100.4"), s("2001:db8::5")));
    }

    #[tokio::test]
    async fn without_public_ips_the_server_ip_is_used() {
        let a = ServerDnsAddresses::from_parts((None, None), Some("198.51.100.4")).await;
        assert_eq!(a.addresses(), (s("198.51.100.4"), None));
        let a = ServerDnsAddresses::from_parts((None, None), None).await;
        assert_eq!(a, ServerDnsAddresses::default());
        assert!(a.address_list().is_empty());
    }

    #[test]
    fn public_ips_are_normalized_or_null() {
        assert_eq!(normalize_public_ip(Some("  ")), None);
        assert_eq!(normalize_public_ip(None), None);
        assert_eq!(normalize_public_ip(Some(" 203.0.113.7 ")), s("203.0.113.7"));
        assert_eq!(
            normalize_public_ip(Some("[2001:0db8:0000::0001]")),
            s("2001:db8::1")
        );
    }
}
