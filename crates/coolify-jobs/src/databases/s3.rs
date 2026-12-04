//! `S3Storage`: `testConnection` (Flysystem `files()` = `ListObjectsV2`), object
//! checks and deletes used by backups, signed with AWS SigV4, with path-style or
//! virtual-hosted-style URLs; `SafeWebhookUrl` for the endpoint; `ValidS3BucketName`.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use chrono::Utc;
use coolify_compat::Encrypter;
use coolify_db::Db;
use coolify_db::database_parts as parts;
use coolify_db::records::Record;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::Jobs;
use crate::git_http::LimitedBody as _;

/// The most bytes read of an S3 answer. Only a failed request's error document is looked at, and
/// the largest answer sent here, a `ListObjectsV2` page of 1,000 keys of up to 1 KiB each, is
/// under 2 MiB. A longer answer is read as an empty body.
const S3_BODY_LIMIT: usize = 16 << 20;

mod connection_host;
pub use connection_host::{
    ConnectionHost, DEFAULT_PORTS, HostStatus, default_port, preferred_ip, scheme_error,
};

/// `ValidationPatterns::isValidS3BucketName`.
pub fn valid_bucket_name(v: &str) -> bool {
    let len = v.chars().count();
    if !(3..=63).contains(&len) {
        return false;
    }
    let ok_edge = |c: char| c.is_ascii_alphanumeric();
    if !v.chars().next().is_some_and(ok_edge) || !v.chars().last().is_some_and(ok_edge) {
        return false;
    }
    if !v
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return false;
    }
    if v.contains("..") || v.contains(".-") || v.contains("-.") {
        return false;
    }
    v.parse::<std::net::Ipv4Addr>().is_err()
}

/// The instance settings `SafeWebhookUrl` reads.
#[derive(Debug, Clone, Default)]
pub struct UrlPolicy {
    /// `webhook_allowed_internal_hosts`, normalized.
    pub allowed: Vec<String>,
    pub allow_localhost: bool,
    /// `allowPrivateNetworks` (`SafeWebhookUrl::forGitSource()`).
    pub allow_private: bool,
}

impl UrlPolicy {
    pub async fn load(db: &Db) -> Self {
        let row: Option<(Option<String>, Option<bool>)> = sqlx_settings(db).await;
        let (allowed, allow_localhost) = row.unwrap_or_default();
        let entries: Vec<String> = allowed
            .map(
                |text| match serde_json::from_str::<Vec<serde_json::Value>>(&text) {
                    Ok(list) => list
                        .iter()
                        .map(|v| {
                            v.as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| v.to_string())
                        })
                        .collect(),
                    Err(_) => text.split(',').map(str::to_owned).collect(),
                },
            )
            .unwrap_or_default();
        Self {
            allowed: entries
                .iter()
                .map(|e| e.trim().to_lowercase().trim_end_matches('.').to_owned())
                .filter(|e| !e.is_empty())
                .collect(),
            allow_localhost: allow_localhost.unwrap_or(false),
            allow_private: false,
        }
    }

    /// `SafeWebhookUrl::resolveUrlForRequest()`: the addresses to pin the request to (none for
    /// an IP host) or the exception message.
    pub async fn request_target(&self, url: &str) -> Result<(String, u16, Vec<IpAddr>), String> {
        let parsed = parse_url(url).ok_or("Webhook URL is invalid.")?;
        if parsed.host.ends_with('.') {
            return Err("Webhook URL host must not end with a trailing dot.".into());
        }
        if parsed.scheme != "http" && parsed.scheme != "https" {
            return Err("Webhook URL scheme is unsafe.".into());
        }
        let host = parsed.host.to_lowercase();
        let host = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(&host)
            .trim_end_matches('.')
            .to_owned();
        if let Ok(ip) = host.parse::<IpAddr>() {
            if !self.allowed_ip(ip, &host) {
                return Err("Webhook URL resolved to an unsafe IP address.".into());
            }
            return Ok((host, parsed.port, Vec::new()));
        }
        let ips = resolve(&host, parsed.port).await;
        if ips.is_empty() {
            return Err("Webhook URL host could not be resolved.".into());
        }
        if ips.iter().any(|ip| !self.allowed_ip(*ip, &host)) {
            return Err("Webhook URL resolved to an unsafe IP address.".into());
        }
        if self.blocked_host(&host) && !self.allowed_host(&host) {
            return Err("Webhook URL host is unsafe.".into());
        }
        Ok((host, parsed.port, ips))
    }

    /// `isBlockedHostname`.
    fn blocked_host(&self, host: &str) -> bool {
        host == "localhost" || (!self.allow_private && blocked_hostname(host))
    }

    fn allowed_host(&self, host: &str) -> bool {
        self.allowed.iter().any(|e| !e.contains('/') && e == host)
    }

    fn allowlisted_ip(&self, ip: IpAddr) -> bool {
        self.allowed.iter().any(|e| {
            if let Some((net, prefix)) = e.split_once('/') {
                match (net.parse::<IpAddr>(), prefix.parse::<u32>()) {
                    (Ok(n), Ok(p)) => in_cidr(ip, n, p),
                    _ => false,
                }
            } else {
                e.parse::<IpAddr>().is_ok_and(|a| a == ip)
            }
        })
    }

    /// `isAllowedIp`.
    fn allowed_ip(&self, ip: IpAddr, host: &str) -> bool {
        let ip = mapped_v4(ip);
        if link_local(ip) {
            return false;
        }
        if public_ip(ip) {
            return true;
        }
        if loopback(ip) {
            return self.allow_localhost && (self.allowed_host(host) || self.allowlisted_ip(ip));
        }
        if private_ip(ip) {
            return self.allow_private || self.allowed_host(host) || self.allowlisted_ip(ip);
        }
        if self.allow_private && v4_in(ip, ("100.64.0.0", 10)) {
            return true;
        }
        self.allowlisted_ip(ip)
    }
}

async fn sqlx_settings(db: &Db) -> Option<(Option<String>, Option<bool>)> {
    coolify_db::instance::webhook_policy(db)
        .await
        .ok()
        .flatten()
}

fn mapped_v4(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

fn in_cidr(ip: IpAddr, net: IpAddr, prefix: u32) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) if prefix <= 32 => {
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            u32::from(a) & mask == u32::from(b) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if prefix <= 128 => {
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix)
            };
            u128::from(a) & mask == u128::from(b) & mask
        }
        _ => false,
    }
}

fn v4_in(ip: IpAddr, cidr: (&str, u32)) -> bool {
    cidr.0
        .parse::<IpAddr>()
        .is_ok_and(|n| in_cidr(ip, n, cidr.1))
}

fn link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(_) => v4_in(ip, ("169.254.0.0", 16)),
        IpAddr::V6(_) => v4_in(ip, ("fe80::", 10)),
    }
}

fn loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(_) => v4_in(ip, ("127.0.0.0", 8)),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

/// `FILTER_FLAG_NO_PRIV_RANGE` fails for these.
fn private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(_) => {
            v4_in(ip, ("10.0.0.0", 8))
                || v4_in(ip, ("172.16.0.0", 12))
                || v4_in(ip, ("192.168.0.0", 16))
        }
        IpAddr::V6(_) => v4_in(ip, ("fc00::", 7)),
    }
}

/// `isPublicIp`: not private, reserved or special use.
fn public_ip(ip: IpAddr) -> bool {
    if private_ip(ip) {
        return false;
    }
    match ip {
        IpAddr::V4(_) => ![
            ("0.0.0.0", 8),
            ("100.64.0.0", 10),
            ("127.0.0.0", 8),
            ("169.254.0.0", 16),
            ("192.0.0.0", 24),
            ("192.0.2.0", 24),
            ("198.18.0.0", 15),
            ("198.51.100.0", 24),
            ("203.0.113.0", 24),
            ("224.0.0.0", 4),
            ("240.0.0.0", 4),
            ("255.255.255.255", 32),
        ]
        .into_iter()
        .any(|c| v4_in(ip, c)),
        IpAddr::V6(_) => ![
            ("::", 128),
            ("::1", 128),
            ("::ffff:0:0", 96),
            ("64:ff9b::", 96),
            ("64:ff9b:1::", 48),
            ("100::", 64),
            ("2001::", 23),
            ("2001:2::", 48),
            ("2001:db8::", 32),
            ("2002::", 16),
            ("fc00::", 7),
            ("fe80::", 10),
            ("ff00::", 8),
        ]
        .into_iter()
        .any(|c| v4_in(ip, c)),
    }
}

fn blocked_hostname(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".cluster.local")
}

struct ParsedUrl {
    scheme: String,
    host: String,
    port: u16,
    authority: String,
    /// The path without a trailing slash; empty for `scheme://host[:port]`.
    path: String,
}

/// The parts of `parse_url` the rule reads, after `FILTER_VALIDATE_URL`.
///
/// The HTTP client parses URLs as WHATWG does, where `\` ends the host and numeric or
/// percent-encoded hosts are rewritten. A URL whose host the client would read differently is
/// not valid, so the host checked here is always the host a request connects to:
/// `http://169.254.169.254\x.example.com` is refused, not checked as one name.
/// `FILTER_VALIDATE_URL` refuses these hosts as well.
fn parse_url(url: &str) -> Option<ParsedUrl> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('\\') {
        return None;
    }
    let path = rest[authority.len()..]
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_owned();
    let hostport = authority.rsplit('@').next()?;
    if hostport.is_empty() || hostport.chars().any(char::is_whitespace) {
        return None;
    }
    let (host, port) = if let Some(stripped) = hostport.strip_prefix('[') {
        let (h, after) = stripped.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p.parse::<u16>().ok()?),
            None if after.is_empty() => None,
            None => return None,
        };
        (format!("[{h}]"), port)
    } else if let Some((h, p)) = hostport.rsplit_once(':') {
        (h.to_owned(), Some(p.parse::<u16>().ok()?))
    } else {
        (hostport.to_owned(), None)
    };
    if host.is_empty() || !client_reads_host(url, &host) {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let port = port.unwrap_or_else(|| default_port(&scheme).unwrap_or(80));
    Some(ParsedUrl {
        scheme,
        authority: hostport.to_owned(),
        host,
        port,
        path,
    })
}

/// Whether the HTTP client (`reqwest::Url`, WHATWG parsing) reads `host` as the host of `url`:
/// the same name (case aside) or the same IPv6 address. An IPv4 host must be written as the
/// client writes it, so `2130706433` or `0x7f.1` (127.0.0.1 to the client) do not match.
fn client_reads_host(url: &str, host: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(client_host) = parsed.host_str() else {
        return false;
    };
    let unbracket = |h: &str| {
        h.strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .map(str::to_owned)
    };
    match (unbracket(client_host), unbracket(host)) {
        (Some(a), Some(b)) => match (
            a.parse::<std::net::Ipv6Addr>(),
            b.parse::<std::net::Ipv6Addr>(),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        },
        (None, None) => client_host.eq_ignore_ascii_case(host),
        _ => false,
    }
}

async fn resolve(host: &str, port: u16) -> Vec<IpAddr> {
    if host == "localhost" {
        return vec![
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        ];
    }
    tokio::net::lookup_host((host, port))
        .await
        .map(|a| {
            let mut out: Vec<IpAddr> = Vec::new();
            for s in a {
                if !out.contains(&s.ip()) {
                    out.push(s.ip());
                }
            }
            out
        })
        .unwrap_or_default()
}

/// `SafeWebhookUrl::validate`: the failure message, `:attribute` replaced by the caller's name.
/// `settings_url` is `route('settings.advanced')`.
pub async fn endpoint_error(
    url: &str,
    attribute: &str,
    policy: &UrlPolicy,
    settings_url: &str,
) -> Option<String> {
    endpoint_error_for(url, attribute, policy, settings_url, &["http", "https"]).await
}

/// `SafeWebhookUrl::validate` of a rule with `schemes`: the URL schemes to
/// accept, for example `sftp` for a backup storage.
pub async fn endpoint_error_for(
    url: &str,
    attribute: &str,
    policy: &UrlPolicy,
    settings_url: &str,
    schemes: &[&str],
) -> Option<String> {
    let private_message = || {
        format!(
            "The {attribute} points to a local or private address that is not allowed. Configure allowed internal targets: {settings_url}#endpoint-section"
        )
    };
    let Some(parsed) = parse_url(url) else {
        return Some(format!("The {attribute} must be a valid URL."));
    };
    if !schemes.contains(&parsed.scheme.as_str()) {
        return Some(format!(
            "The {attribute} must use the {} scheme.",
            schemes.join(" or ")
        ));
    }
    if parsed.host.ends_with('.') {
        return Some(format!(
            "The {attribute} host must not end with a trailing dot."
        ));
    }
    let host = parsed.host.to_lowercase();
    let for_ip = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(&host)
        .to_owned();
    if policy.blocked_host(&for_ip) && !policy.allowed_host(&for_ip) {
        return Some(private_message());
    }
    if let Ok(ip) = for_ip.parse::<IpAddr>() {
        if !policy.allowed_ip(ip, &for_ip) {
            return Some(if link_local(mapped_v4(ip)) {
                format!("The {attribute} must not point to link-local addresses.")
            } else {
                private_message()
            });
        }
        return None;
    }
    let ips = resolve(&for_ip, parsed.port).await;
    if ips.is_empty() {
        return Some(format!("The {attribute} host could not be resolved."));
    }
    for ip in ips {
        if !policy.allowed_ip(ip, &for_ip) {
            return Some(if link_local(mapped_v4(ip)) {
                format!("The {attribute} must not resolve to a link-local address.")
            } else {
                private_message()
            });
        }
    }
    None
}

/// `SafeWebhookUrl::httpClientOptions` without the DNS servers of the instance: the host, its
/// validated addresses (none for an IP host) and the port, for pinning the request.
pub async fn safe_url_pin(
    url: &str,
    policy: &UrlPolicy,
) -> Result<(String, Vec<IpAddr>, u16), String> {
    safe_url_pin_for(url, policy, &["http", "https"]).await
}

/// `SafeWebhookUrl::pinnedAddress($url, $schemes, $trustedInternalHosts)`: the address to connect
/// to for an endpoint that is not HTTP (SFTP, FTPS): the validated IP of its host, IPv4 first, so
/// a DNS change after the check cannot send the connection to another address. The host itself
/// when it is an IP address.
pub async fn pinned_address(
    url: &str,
    policy: &UrlPolicy,
    schemes: &[&str],
) -> Result<String, String> {
    let (host, ips, _) = safe_url_pin_for(url, policy, schemes).await?;
    Ok(ips
        .iter()
        .find(|ip| ip.is_ipv4())
        .or(ips.first())
        .map_or(host, IpAddr::to_string))
}

/// `SafeWebhookUrl::resolveUrlForRequest()` with the URL schemes to accept.
pub async fn safe_url_pin_for(
    url: &str,
    policy: &UrlPolicy,
    schemes: &[&str],
) -> Result<(String, Vec<IpAddr>, u16), String> {
    let parsed = parse_url(url).ok_or("Webhook URL is invalid.")?;
    if parsed.host.ends_with('.') {
        return Err("Webhook URL host must not end with a trailing dot.".to_owned());
    }
    if !schemes.contains(&parsed.scheme.as_str()) {
        return Err("Webhook URL scheme is unsafe.".to_owned());
    }
    let host = parsed.host.to_lowercase();
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(&host)
        .to_owned();
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !policy.allowed_ip(ip, &host) {
            return Err("Webhook URL resolved to an unsafe IP address.".to_owned());
        }
        return Ok((host, Vec::new(), parsed.port));
    }
    let ips = resolve(&host, parsed.port).await;
    if ips.is_empty() {
        return Err("Webhook URL host could not be resolved.".to_owned());
    }
    if ips.iter().any(|ip| !policy.allowed_ip(*ip, &host)) {
        return Err("Webhook URL resolved to an unsafe IP address.".to_owned());
    }
    if blocked_hostname(&host) && !policy.allowed_host(&host) {
        return Err("Webhook URL host is unsafe.".to_owned());
    }
    Ok((host, ips, parsed.port))
}

/// `SafeWebhookUrl::minioClientResolveOptions`: `host:port=ip`, IPv4 first; none for an IP host.
pub async fn minio_resolve_options(url: &str) -> Vec<String> {
    let Some(parsed) = parse_url(url) else {
        return Vec::new();
    };
    let host = parsed.host.to_lowercase();
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(&host)
        .to_owned();
    if host.parse::<IpAddr>().is_ok() {
        return Vec::new();
    }
    let mut ips = resolve(&host, parsed.port).await;
    // IPv4 first; mc keeps one IP per host, so `minio_client_resolve_options` picks one entry.
    ips.sort_by_key(IpAddr::is_ipv6);
    ips.iter()
        .map(|ip| format!("{host}:{}={ip}", parsed.port))
        .collect()
}

/// `S3Storage::RESOLVE_PROBE_TIMEOUT_SECONDS`: how long the helper container waits for a TCP
/// connection to one IP of the endpoint.
const RESOLVE_PROBE_TIMEOUT_SECONDS: u64 = 5;

/// The `docker run` of `minioClientResolveOptions()` that prints the first IP that connects.
pub(crate) fn resolve_probe_command(
    ips: &[&str],
    port: u16,
    image: &str,
    network: Option<&str>,
) -> String {
    let quoted: Vec<String> = ips
        .iter()
        .map(|ip| coolify_remote::shell::quote(ip))
        .collect();
    let probe = format!(
        "for ip in {}; do if timeout {RESOLVE_PROBE_TIMEOUT_SECONDS} bash -c \"exec 3<>/dev/tcp/$ip/{port}\" 2>/dev/null; then echo \"$ip\"; exit 0; fi; done",
        quoted.join(" ")
    );
    format!(
        "docker run --rm{} {} bash -c {}",
        network.map_or(String::new(), |n| format!(
            " --network {}",
            coolify_remote::shell::quote(n)
        )),
        coolify_remote::shell::quote(image),
        coolify_remote::shell::quote(&probe)
    )
}

/// `S3Storage::minioClientResolveOptions($server, $image, $network)`: the mc `--resolve` option
/// that pins the endpoint host to one of its validated IPs. mc keeps one IP per host, so when the
/// host has more than one IP, a helper container on the upload network connects to each IP, IPv4
/// first, and the first IP that connects is used. When no IP connects, the first IP is used, so
/// mc reports the real connection error.
pub async fn minio_client_resolve_options(
    jobs: &Jobs,
    target: &coolify_remote::Target,
    endpoint: &str,
    image: &str,
    network: Option<&str>,
) -> String {
    let entries = minio_resolve_options(endpoint).await;
    let Some(first) = entries.first() else {
        return String::new();
    };
    let mut entry = first.clone();
    if entries.len() > 1 {
        let ips: Vec<&str> = entries
            .iter()
            .map(|e| e.rsplit_once('=').map_or(e.as_str(), |(_, ip)| ip))
            .collect();
        let port = first
            .rsplit_once('=')
            .and_then(|(host, _)| host.rsplit_once(':'))
            .and_then(|(_, port)| port.parse::<u16>().ok())
            .unwrap_or(0);
        let command = resolve_probe_command(&ips, port, image, network);
        let timeout = Duration::from_secs(ips.len() as u64 * RESOLVE_PROBE_TIMEOUT_SECONDS + 60);
        let reachable = jobs
            .remote()
            .run_quiet(
                target,
                &[command.as_str()],
                coolify_remote::RunOptions::op("s3.resolve").timeout(timeout),
            )
            .await
            .unwrap_or_default();
        if let Some(index) = ips.iter().position(|ip| *ip == reachable.trim()) {
            entry = entries[index].clone();
        }
    }
    format!(" --resolve {}", coolify_remote::shell::quote(&entry))
}

/// `S3Storage::VIRTUAL_HOSTED_STYLE_HOST_SUFFIXES`: endpoint host suffixes of providers that reject
/// path-style URLs: Alibaba Cloud OSS, Tencent Cloud COS (buckets created after 2024-01-01), and
/// Volcengine / BytePlus TOS.
const VIRTUAL_HOSTED_STYLE_HOST_SUFFIXES: [&str; 4] = [
    "aliyuncs.com",
    "myqcloud.com",
    "volces.com",
    "bytepluses.com",
];

/// `S3Storage::PATH_STYLE_REJECTION_ERRORS`: parts of the errors these providers return for a
/// path-style request.
const PATH_STYLE_REJECTION_ERRORS: [&str; 5] = [
    "secondleveldomainforbidden",
    "pathstyledomainforbidden",
    "virtual hosted style",
    "virtual-hosted style",
    "virtual-styled",
];

/// `S3Storage::MINIO_CLIENT_UPLOAD_RETRY_DELAYS_MS`: waits before the second and the third attempt
/// of an upload with the MinIO client.
pub const MINIO_CLIENT_UPLOAD_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_secs(10), Duration::from_secs(30)];

/// `S3Storage::REMOTE_COMMAND_TIMEOUT_EXIT_CODE`: the code of a remote command that timed out.
pub const REMOTE_COMMAND_TIMEOUT_EXIT_CODE: i32 = 124;

/// `S3Storage::detectPathStyleEndpoint`: the URL style for a new storage: virtual-hosted style for
/// providers that reject path-style URLs, else path-style.
pub fn detect_path_style_endpoint(endpoint: Option<&str>) -> bool {
    let host = crate::compose_parser::php::parse_url(endpoint.unwrap_or_default())
        .and_then(|u| u.host)
        .unwrap_or_default()
        .to_lowercase();
    !VIRTUAL_HOSTED_STYLE_HOST_SUFFIXES
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

/// `S3Storage::usesPathStyleEndpoint`: a row without the column (older schema) or a storage that
/// is not saved yet uses the default, path-style URLs.
pub fn uses_path_style_endpoint(row: &Record) -> bool {
    row.get("use_path_style_endpoint")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
}

/// `S3Storage::isPathStyleRejection`.
fn is_path_style_rejection(message: &str) -> bool {
    let lower = message.to_lowercase();
    PATH_STYLE_REJECTION_ERRORS
        .iter()
        .any(|e| lower.contains(e))
}

/// `S3Storage::minioClientAliasOptions`: the `mc alias set` options. `--api S3v4` signs as
/// `filesystem()` does; without it, mc probes the signature version on every run and a network
/// error during the probe makes it try S3v2, which most providers reject. `--path off` uses
/// virtual-hosted-style URLs; with path-style URLs mc keeps its own `auto` lookup.
pub fn minio_client_alias_options(path_style: bool) -> &'static str {
    if path_style {
        " --api S3v4"
    } else {
        " --api S3v4 --path off"
    }
}

/// `S3Storage::MINIO_CLIENT_CHECKSUM_OPTION` (v4.7.9): the MinIO client option that sends
/// Content-MD5 with each upload request. An Object Lock bucket on AWS rejects uploads without it.
/// `mc` adds it by itself only when the key can read the lock configuration of the bucket.
pub const MINIO_CLIENT_CHECKSUM_OPTION: &str = " --checksum=MD5";

/// `S3Storage::CHECKSUM_REQUIRED_ERROR` (v4.7.9): part of the error of AWS when an upload to an
/// Object Lock bucket has no Content-MD5 or checksum header.
pub const CHECKSUM_REQUIRED_ERROR: &str = "content-md5 or x-amz-checksum";

/// `S3Storage::MINIO_CLIENT_STAT_TIMEOUT_SECONDS`.
const MINIO_CLIENT_STAT_TIMEOUT: Duration = Duration::from_secs(60);

/// `S3Storage::retryMinioClientUpload($upload, $isUploaded)`: runs an upload with the MinIO client
/// again when it fails, for example after a short network outage, waiting 10 and then 30 seconds.
/// A timeout is not retried, because another full attempt can pass the timeout of the backup job.
///
/// v4.7.9: an upload can fail after the object is complete in the bucket, for example when the
/// provider answers a repeated `CompleteMultipartUpload` with "multipart completion is already in
/// progress". So after each failure, and again before each new attempt, `is_uploaded` checks the
/// bucket, and a complete object ends the upload. When the bucket requires a checksum, the next
/// attempt starts at once and gets [`MINIO_CLIENT_CHECKSUM_OPTION`]. Other uploads never get the
/// option, so providers that do not support it work as before.
///
/// `upload` receives the checksum option for the `mc` command, or an empty string.
pub async fn retry_minio_client_upload<T, F, Fut, U, UFut>(
    upload: F,
    is_uploaded: U,
) -> Result<(), coolify_remote::RemoteError>
where
    F: FnMut(&'static str) -> Fut,
    Fut: std::future::Future<Output = Result<T, coolify_remote::RemoteError>>,
    U: FnMut() -> UFut,
    UFut: std::future::Future<Output = bool>,
{
    retry_upload(&MINIO_CLIENT_UPLOAD_RETRY_DELAYS, upload, is_uploaded).await
}

/// The loop of [`retry_minio_client_upload`], with the delays as a parameter for the tests.
async fn retry_upload<T, F, Fut, U, UFut>(
    delays: &[Duration],
    mut upload: F,
    mut is_uploaded: U,
) -> Result<(), coolify_remote::RemoteError>
where
    F: FnMut(&'static str) -> Fut,
    Fut: std::future::Future<Output = Result<T, coolify_remote::RemoteError>>,
    U: FnMut() -> UFut,
    UFut: std::future::Future<Output = bool>,
{
    let mut delays = delays.iter();
    let mut checksum_option = "";
    loop {
        let error = match upload(checksum_option).await {
            Ok(_) => return Ok(()),
            Err(e) => e,
        };
        if is_uploaded().await {
            return Ok(());
        }
        if checksum_option.is_empty()
            && error
                .message
                .to_lowercase()
                .contains(CHECKSUM_REQUIRED_ERROR)
        {
            checksum_option = MINIO_CLIENT_CHECKSUM_OPTION;
            continue;
        }
        let delay = match delays.next() {
            Some(delay) if error.code != Some(REMOTE_COMMAND_TIMEOUT_EXIT_CODE) => *delay,
            _ => return Err(error),
        };
        tokio::time::sleep(delay).await;
        if is_uploaded().await {
            return Ok(());
        }
    }
}

/// `S3Storage::minioClientStatHasSize()` (v4.7.9): whether the `mc stat --json` output describes
/// one object of `size` bytes.
pub fn minio_client_stat_has_size(stat_output: &str, size: i64) -> bool {
    let Ok(stat) = serde_json::from_str::<serde_json::Value>(stat_output.trim()) else {
        return false;
    };
    stat.is_object()
        && stat.get("status").and_then(serde_json::Value::as_str) == Some("success")
        && stat.get("type").and_then(serde_json::Value::as_str) == Some("file")
        && stat.get("size").and_then(serde_json::Value::as_i64) == Some(size)
}

impl Jobs {
    /// `S3Storage::minioClientObjectHasSize()` (v4.7.9): whether `key` exists in the bucket with
    /// `size` bytes. It runs `mc stat --json` with the alias `temporary` in `container`, so it
    /// works only after the alias is set. Any error counts as "not uploaded".
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn minio_client_object_has_size(
        &self,
        target: &coolify_remote::Target,
        container: &str,
        bucket: &str,
        key: &str,
        size: i64,
        resolve_options: &str,
        op: &'static str,
    ) -> bool {
        use coolify_remote::shell::quote;
        let command = format!(
            "docker exec {} mc stat --json{resolve_options} {}",
            quote(container),
            quote(&format!(
                "temporary/{bucket}/{}",
                key.trim_start_matches('/')
            ))
        );
        let output = self
            .remote()
            .run_quiet(
                target,
                &[command.as_str()],
                coolify_remote::RunOptions::op(op)
                    .timeout(MINIO_CLIENT_STAT_TIMEOUT)
                    .attempts(1),
            )
            .await;
        output.is_some_and(|o| minio_client_stat_has_size(&o, size))
    }
}

/// A decrypted S3 storage.
#[derive(Clone)]
pub struct S3Target {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub key: String,
    pub secret: String,
    /// `usesPathStyleEndpoint()`: `endpoint/bucket` URLs, else `bucket.endpoint`.
    pub path_style: bool,
    /// `skip_tls_verification`: no check of the TLS certificate of the endpoint, for a
    /// storage with a self-signed or private CA certificate.
    pub skip_tls_verification: bool,
}

impl std::fmt::Debug for S3Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Target")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .finish_non_exhaustive()
    }
}

impl S3Target {
    pub fn from_row(enc: &Encrypter, row: &Record) -> Result<Self, String> {
        let text = |k: &str| parts::str_of(row, k).unwrap_or_default().to_owned();
        let secret = |k: &str| {
            enc.decrypt_string(parts::str_of(row, k).unwrap_or_default())
                .map_err(|_| "The MAC is invalid.".to_owned())
        };
        Ok(Self {
            endpoint: text("endpoint"),
            bucket: text("bucket"),
            region: text("region"),
            key: secret("key")?,
            secret: secret("secret")?,
            path_style: uses_path_style_endpoint(row),
            skip_tls_verification: parts::bool_of(row, "skip_tls_verification"),
        })
    }

    /// [`S3Target::locate`] below the path of the endpoint (`https://host/storage/v1/s3`).
    fn locate_url(&self, parsed: &ParsedUrl, encoded_key: &str) -> (String, String) {
        let (authority, path) = self.locate(&parsed.authority, encoded_key);
        (authority, format!("{}{path}", parsed.path))
    }

    /// `S3Storage::minioClientEnvOptions()`: the `docker run` options of the MinIO client helper.
    /// `MC_REGION` makes mc sign requests for the storage region, as `filesystem()` does. Without
    /// it, mc signs for us-east-1, and providers that enforce the region reject the requests.
    /// `MC_INSECURE` turns off the TLS certificate check, as `httpClientOptions()` does.
    pub fn minio_client_env_options(&self) -> String {
        format!(
            "-e {}{}",
            coolify_remote::shell::quote(&format!("MC_REGION={}", self.region)),
            if self.skip_tls_verification {
                " -e MC_INSECURE=true"
            } else {
                ""
            }
        )
    }

    /// The host and the path of an object (`key`, already encoded; empty for the bucket): the
    /// bucket is the first path segment, or the first label of the host.
    fn locate(&self, authority: &str, encoded_key: &str) -> (String, String) {
        if self.path_style {
            let path = if encoded_key.is_empty() {
                format!("/{}/", uri_encode(&self.bucket))
            } else {
                format!("/{}/{encoded_key}", uri_encode(&self.bucket))
            };
            (authority.to_owned(), path)
        } else {
            (
                format!("{}.{authority}", self.bucket),
                format!("/{encoded_key}"),
            )
        }
    }

    /// The client of one request to `host`, pinned to its checked addresses `ips` (none for an IP
    /// host), so a DNS change after the check cannot send the request to another address.
    fn client(&self, host: &str, ips: &[IpAddr], port: u16) -> Result<reqwest::Client, String> {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            // `httpClientOptions()`: `'verify' => ! $this->skip_tls_verification`.
            .danger_accept_invalid_certs(self.skip_tls_verification);
        if !ips.is_empty() {
            let addrs: Vec<SocketAddr> = ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect();
            builder = builder.resolve_to_addrs(host, &addrs);
        }
        builder.build().map_err(|e| e.to_string())
    }

    /// One request signed with SigV4. The host of the request URL (`bucket.host` with
    /// virtual-hosted-style URLs) is checked against `policy` and the request is pinned to its
    /// checked addresses (`SafeWebhookUrl::httpClientOptions`).
    async fn request(
        &self,
        policy: &UrlPolicy,
        method: reqwest::Method,
        key: &str,
        query: &[(&str, &str)],
    ) -> Result<(reqwest::StatusCode, String, Option<u64>), String> {
        let parsed = parse_url(&self.endpoint).ok_or("S3 endpoint is invalid.")?;
        let encoded_key = if key.is_empty() {
            String::new()
        } else {
            key.split('/').map(uri_encode).collect::<Vec<_>>().join("/")
        };
        let (authority, path) = self.locate_url(&parsed, &encoded_key);
        let mut pairs: Vec<(String, String)> = query
            .iter()
            .map(|(k, v)| (uri_encode(k), uri_encode(v)))
            .collect();
        pairs.sort();
        let canonical_query = pairs
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = now.format("%Y%m%d").to_string();
        let payload = hex(&Sha256::digest(b""));
        let canonical_headers =
            format!("host:{authority}\nx-amz-content-sha256:{payload}\nx-amz-date:{amz_date}\n");
        let signed = "host;x-amz-content-sha256;x-amz-date";
        let canonical = format!(
            "{}\n{path}\n{canonical_query}\n{canonical_headers}\n{signed}\n{payload}",
            method.as_str()
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let k_date = hmac(format!("AWS4{}", self.secret).as_bytes(), date.as_bytes());
        let k_region = hmac(&k_date, self.region.as_bytes());
        let k_service = hmac(&k_region, b"s3");
        let k_signing = hmac(&k_service, b"aws4_request");
        let signature = hex(&hmac(&k_signing, to_sign.as_bytes()));
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={signature}",
            self.key
        );
        let url = format!(
            "{}://{authority}{path}{}",
            parsed.scheme,
            if canonical_query.is_empty() {
                String::new()
            } else {
                format!("?{canonical_query}")
            }
        );
        let (host, ips, port) = safe_url_pin(&url, policy).await?;
        let resp = self
            .client(&host, &ips, port)?
            .request(method, url)
            .header("x-amz-content-sha256", payload)
            .header("x-amz-date", amz_date)
            .header("authorization", auth)
            .send()
            .await
            .map_err(|e| {
                let mut message = e.to_string();
                if e.is_timeout() || e.is_connect() {
                    message.push_str(" connection refused");
                }
                message
            })?;
        let status = resp.status();
        let length = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let body = resp.text_limited(S3_BODY_LIMIT).await.unwrap_or_default();
        Ok((status, body, length))
    }

    /// `$disk->temporaryUrl($key, ...)`: a presigned GET (SigV4 query signing).
    pub fn presigned_get(&self, key: &str, expires_seconds: u64) -> Result<String, String> {
        let parsed = parse_url(&self.endpoint).ok_or("S3 endpoint is invalid.")?;
        let encoded_key = key.split('/').map(uri_encode).collect::<Vec<_>>().join("/");
        let (authority, path) = self.locate_url(&parsed, &encoded_key);
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = now.format("%Y%m%d").to_string();
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let query = format!(
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={}&X-Amz-Date={amz_date}&X-Amz-Expires={expires_seconds}&X-Amz-SignedHeaders=host",
            uri_encode(&format!("{}/{scope}", self.key))
        );
        let canonical = format!("GET\n{path}\n{query}\nhost:{authority}\n\nhost\nUNSIGNED-PAYLOAD");
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let k_date = hmac(format!("AWS4{}", self.secret).as_bytes(), date.as_bytes());
        let k_region = hmac(&k_date, self.region.as_bytes());
        let k_service = hmac(&k_region, b"s3");
        let k_signing = hmac(&k_service, b"aws4_request");
        let signature = hex(&hmac(&k_signing, to_sign.as_bytes()));
        Ok(format!(
            "{}://{authority}{path}?{query}&X-Amz-Signature={signature}",
            parsed.scheme
        ))
    }

    /// `$disk->temporaryUploadUrl($key, $expiration)['url']`: a presigned PUT that signs only the
    /// host, for the curl transfer of an endpoint with a path (`prepareCurlUpload()`).
    pub fn presigned_upload(&self, key: &str, expires_seconds: u64) -> Result<String, String> {
        let parsed = parse_url(&self.endpoint).ok_or("S3 endpoint is invalid.")?;
        let encoded_key = key.split('/').map(uri_encode).collect::<Vec<_>>().join("/");
        let (authority, path) = self.locate_url(&parsed, &encoded_key);
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = now.format("%Y%m%d").to_string();
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let query = format!(
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={}&X-Amz-Date={amz_date}&X-Amz-Expires={expires_seconds}&X-Amz-SignedHeaders=host",
            uri_encode(&format!("{}/{scope}", self.key))
        );
        let canonical = format!("PUT\n{path}\n{query}\nhost:{authority}\n\nhost\nUNSIGNED-PAYLOAD");
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let k_date = hmac(format!("AWS4{}", self.secret).as_bytes(), date.as_bytes());
        let k_region = hmac(&k_date, self.region.as_bytes());
        let k_service = hmac(&k_region, b"s3");
        let k_signing = hmac(&k_service, b"aws4_request");
        let signature = hex(&hmac(&k_signing, to_sign.as_bytes()));
        Ok(format!(
            "{}://{authority}{path}?{query}&X-Amz-Signature={signature}",
            parsed.scheme
        ))
    }

    /// `$disk->temporaryUploadUrl($key, ..., ['ContentDisposition' => ...])`: a presigned PUT that
    /// signs the header the uploader must send.
    pub fn presigned_put(
        &self,
        key: &str,
        expires_seconds: u64,
        content_disposition: &str,
    ) -> Result<String, String> {
        let parsed = parse_url(&self.endpoint).ok_or("S3 endpoint is invalid.")?;
        let encoded_key = key.split('/').map(uri_encode).collect::<Vec<_>>().join("/");
        let (authority, path) = self.locate_url(&parsed, &encoded_key);
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = now.format("%Y%m%d").to_string();
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let query = format!(
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={}&X-Amz-Date={amz_date}&X-Amz-Expires={expires_seconds}&X-Amz-SignedHeaders=content-disposition%3Bhost",
            uri_encode(&format!("{}/{scope}", self.key))
        );
        let canonical = format!(
            "PUT\n{path}\n{query}\ncontent-disposition:{content_disposition}\nhost:{authority}\n\ncontent-disposition;host\nUNSIGNED-PAYLOAD"
        );
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let k_date = hmac(format!("AWS4{}", self.secret).as_bytes(), date.as_bytes());
        let k_region = hmac(&k_date, self.region.as_bytes());
        let k_service = hmac(&k_region, b"s3");
        let k_signing = hmac(&k_service, b"aws4_request");
        let signature = hex(&hmac(&k_signing, to_sign.as_bytes()));
        Ok(format!(
            "{}://{authority}{path}?{query}&X-Amz-Signature={signature}",
            parsed.scheme
        ))
    }

    /// `$disk->files()`: `ListObjectsV2` on the bucket root, to an address `policy` allows.
    pub async fn list_root(&self, policy: &UrlPolicy) -> Result<(), String> {
        let (status, body, _) = self
            .request(
                policy,
                reqwest::Method::GET,
                "",
                &[("list-type", "2"), ("prefix", ""), ("delimiter", "/")],
            )
            .await?;
        if status.is_success() {
            Ok(())
        } else {
            // Flysystem's `UnableToListContents` around the AWS SDK's exception message.
            let code = tag(&body, "Code").unwrap_or_default();
            let message = tag(&body, "Message").unwrap_or_default();
            let kind = if status.is_server_error() {
                "server"
            } else {
                "client"
            };
            let url = match parse_url(&self.endpoint) {
                Some(p) if !self.path_style => {
                    format!("{}://{}.{}{}/", p.scheme, self.bucket, p.authority, p.path)
                }
                _ => format!("{}/{}/", self.endpoint.trim_end_matches('/'), self.bucket),
            };
            Err(format!(
                "Unable to list contents for '', shallow listing Reason: Error executing \"ListObjectsV2\" on \"{url}?list-type=2&prefix=&delimiter=%2F\"; AWS HTTP error: {code} ({kind}): {message}"
            ))
        }
    }

    /// `$disk->exists($key)` and `$disk->size($key)`, to an address `policy` allows.
    pub async fn object_size(&self, policy: &UrlPolicy, key: &str) -> Result<Option<u64>, String> {
        let (status, _, length) = self
            .request(policy, reqwest::Method::HEAD, key, &[])
            .await?;
        if status.is_success() {
            Ok(Some(length.unwrap_or(0)))
        } else if status.as_u16() == 404 {
            Ok(None)
        } else {
            Err(format!("S3 returned {}", status.as_u16()))
        }
    }

    /// `$disk->delete($filenames)`: the object keys have no leading slash.
    /// A storage that is not S3 never gets here: `deleteBackupsFromS3()` hands it to
    /// `deleteBackupsFromFileStorage()` ([`Jobs::delete_backups_from_storage`]). The request client
    /// skips the TLS check with `skip_tls_verification` (`'http' => ['verify' => ...]`).
    /// The requests go to addresses `policy` allows.
    pub async fn delete_objects_with(
        &self,
        policy: &UrlPolicy,
        filenames: &[String],
    ) -> Result<(), String> {
        for f in filenames {
            let (status, _, _) = self
                .request(
                    policy,
                    reqwest::Method::DELETE,
                    f.trim_start_matches('/'),
                    &[],
                )
                .await
                .map_err(|_| "One or more S3 backup files could not be deleted.".to_owned())?;
            if !status.is_success() {
                return Err("One or more S3 backup files could not be deleted.".to_owned());
            }
        }
        Ok(())
    }
}

fn tag(body: &str, name: &str) -> Option<String> {
    let start = body.find(&format!("<{name}>"))? + name.len() + 2;
    let end = body[start..].find(&format!("</{name}>"))? + start;
    Some(body[start..end].to_owned())
}

fn uri_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let Ok(mut m) = <Hmac<Sha256> as KeyInit>::new_from_slice(key) else {
        return Vec::new();
    };
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `toUserFriendlyConnectionException`.
fn friendly(message: String) -> String {
    let lower = message.to_lowercase();
    if [
        "timed out",
        "timeout",
        "connection refused",
        "could not resolve",
        "curl error 28",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        "Could not connect to the S3 endpoint within 15 seconds. Please verify the endpoint, bucket, credentials, region, and network/firewall settings.".to_owned()
    } else {
        message
    }
}

impl Jobs {
    /// `S3Storage::testConnection(shouldSave: true)`: stores `is_usable`, and the URL style when
    /// the provider rejected path-style URLs. Returns the URL style to use (`usesPathStyleEndpoint`).
    /// A background test: an SFTP storage without a saved host key is refused.
    pub async fn test_s3_connection(&self, row: &Record) -> Result<bool, String> {
        self.test_storage_connection(row, false).await
    }

    /// `S3Storage::testConnection(shouldSave: true, acceptNewHostKey: $acceptNewHostKey)` for every
    /// storage type. With `accept_new_host_key` (an admin validates the storage), an SFTP storage
    /// without a saved host key saves the presented key.
    pub async fn test_storage_connection(
        &self,
        row: &Record,
        accept_new_host_key: bool,
    ) -> Result<bool, String> {
        let id = parts::id_of(row);
        let mut check = self
            .check_storage_connection(row, accept_new_host_key)
            .await;
        if check.result.is_ok()
            && let Some(host_key) = &check.new_sftp_host_key
            && let Err(e) = self.pin_sftp_host_key(row, host_key).await
        {
            check.result = Err(e);
        }
        let _ = parts::s3_set_usable(&self.0.db, id, check.result.is_ok(), Jobs::now()).await;
        if check.path_style != uses_path_style_endpoint(row) {
            let _ = parts::update_row(
                &self.0.db,
                "s3_storages",
                id,
                &[(
                    "use_path_style_endpoint",
                    coolify_db::servers::ColumnValue::Bool(check.path_style),
                )],
                Jobs::now(),
            )
            .await;
        }
        check.result.map(|()| check.path_style)
    }

    /// `S3Storage::testConnection()` on a model that is not saved.
    pub async fn check_s3_connection(&self, row: &Record) -> Result<(), String> {
        self.check_storage_connection(row, false).await.result
    }

    /// `S3Storage::testConnection()`, with the URL style the storage has afterwards: a storage
    /// that uses path-style URLs and is rejected for that is tried again with virtual-hosted-style
    /// URLs, which it keeps when they work (`listFilesWithAddressingStyleFallback`).
    pub async fn check_s3_connection_style(&self, row: &Record) -> (Result<(), String>, bool) {
        let check = self.check_storage_connection(row, false).await;
        (check.result, check.path_style)
    }

    /// `S3Storage::testConnection(acceptNewHostKey: $acceptNewHostKey)` without saving, for every
    /// storage type: the result, the URL style of an S3 storage afterwards, and the host key that
    /// an SFTP server without a saved key presented.
    pub async fn check_storage_connection(
        &self,
        row: &Record,
        accept_new_host_key: bool,
    ) -> super::file_storage::ConnectionCheck {
        let mut path_style = uses_path_style_endpoint(row);
        if !super::storage_type::is_s3(row) {
            let (result, new_sftp_host_key) = self
                .check_file_storage_connection(row, accept_new_host_key)
                .await;
            return super::file_storage::ConnectionCheck {
                result,
                path_style,
                new_sftp_host_key,
            };
        }
        let result = self.check_s3_connection_with(row, &mut path_style).await;
        super::file_storage::ConnectionCheck {
            result,
            path_style,
            new_sftp_host_key: None,
        }
    }

    /// `S3Storage::prepareCurlUpload()`: prepares the upload of `local_path` in `container` to
    /// `key` and returns the command that runs it.
    pub(crate) async fn prepare_curl_upload(
        &self,
        target: &coolify_remote::Target,
        s3: &S3Target,
        container: &str,
        local_path: &str,
        key: &str,
    ) -> Result<String, coolify_remote::RemoteError> {
        use super::storage_type as st;
        let url = s3
            .presigned_upload(key, st::CURL_TRANSFER_URL_TTL_SECONDS)
            .map_err(|message| coolify_remote::RemoteError {
                message,
                code: None,
            })?;
        self.prepare_curl_transfer(
            target,
            s3,
            container,
            &url,
            &st::curl_upload_options(local_path).map_err(|message| {
                coolify_remote::RemoteError {
                    message,
                    code: None,
                }
            })?,
        )
        .await
    }

    /// `S3Storage::prepareCurlDownload()`: prepares the download of `key` to `local_path` in
    /// `container` and returns the command that runs it.
    pub(crate) async fn prepare_curl_download(
        &self,
        target: &coolify_remote::Target,
        s3: &S3Target,
        container: &str,
        key: &str,
        local_path: &str,
    ) -> Result<String, coolify_remote::RemoteError> {
        use super::storage_type as st;
        let url = s3
            .presigned_get(key, st::CURL_TRANSFER_URL_TTL_SECONDS)
            .map_err(|message| coolify_remote::RemoteError {
                message,
                code: None,
            })?;
        self.prepare_curl_transfer(
            target,
            s3,
            container,
            &url,
            &st::curl_download_options(local_path).map_err(|message| {
                coolify_remote::RemoteError {
                    message,
                    code: None,
                }
            })?,
        )
        .await
    }

    /// `S3Storage::prepareCurlTransfer()`: writes the curl config of a transfer into `container`.
    /// The config holds the presigned URL, so the URL is not in the arguments of any process, and
    /// the S3 keys never reach the server. The `resolve` line pins the endpoint host to its
    /// validated IPs, as `minioClientResolveOptions()` does for mc.
    async fn prepare_curl_transfer(
        &self,
        target: &coolify_remote::Target,
        s3: &S3Target,
        container: &str,
        url: &str,
        options: &[String],
    ) -> Result<String, coolify_remote::RemoteError> {
        use super::storage_type as st;
        let entries = minio_resolve_options(&s3.endpoint).await;
        let config = st::curl_transfer_config(url, options, &entries, s3.skip_tls_verification)
            .map_err(|message| coolify_remote::RemoteError {
                message,
                code: None,
            })?;
        let write =
            st::write_in_container_command(container, st::CURL_TRANSFER_CONFIG_PATH, &config);
        self.remote()
            .run(
                target,
                &[write.as_str()],
                coolify_remote::RunOptions::op("s3.curl"),
            )
            .await?;
        Ok(st::curl_transfer_command(container))
    }

    async fn check_s3_connection_with(
        &self,
        row: &Record,
        path_style: &mut bool,
    ) -> Result<(), String> {
        let enc = self
            .0
            .encrypter
            .as_ref()
            .ok_or("No application encryption key has been specified.")?;
        // `trustedInternalHosts()`: the bundled MinIO is not a user-supplied destination.
        let policy = self.storage_url_policy(row).await;
        let endpoint = parts::str_of(row, "endpoint").unwrap_or_default();
        let bucket = parts::str_of(row, "bucket").unwrap_or_default();
        let mut result: Result<(), String> = Ok(());
        if endpoint.is_empty() {
            result = Err("S3 endpoint is not allowed: The endpoint field is required.".to_owned());
        } else if let Some(error) =
            // `route('settings.advanced')` outside a request: `config('app.url')`.
            endpoint_error(
                endpoint,
                "endpoint",
                &policy,
                &format!(
                    "{}/settings/advanced",
                    crate::notifications::Ctx::load(&self.0.db).await.app_url
                ),
            )
            .await
        {
            result = Err(format!("S3 endpoint is not allowed: {error}"));
        } else if !valid_bucket_name(bucket) {
            result = Err("S3 bucket name is not allowed: The bucket must be a valid S3 bucket name: 3-63 letters, numbers, dots, or hyphens; start and end with a letter or number; no consecutive dots, dot-hyphen pairs, or IP address format.".to_owned());
        }
        if result.is_ok() {
            result = match S3Target::from_row(enc, row) {
                Ok(mut target) => {
                    target.path_style = *path_style;
                    // Each attempt checks and pins the host it requests: with virtual-hosted-style
                    // URLs, that is `bucket.host`, not the host of the endpoint checked above.
                    match target.list_root(&policy).await {
                        Err(e) if target.path_style && is_path_style_rejection(&e) => {
                            target.path_style = false;
                            match target.list_root(&policy).await {
                                Ok(()) => {
                                    *path_style = false;
                                    Ok(())
                                }
                                Err(_) => Err(e),
                            }
                        }
                        other => other,
                    }
                    .map_err(friendly)
                }
                Err(e) => Err(e),
            };
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resolve_entries_list_every_ip_ipv4_first() {
        assert_eq!(
            minio_resolve_options("http://localhost:9000").await,
            ["localhost:9000=127.0.0.1", "localhost:9000=::1"]
        );
        assert!(
            minio_resolve_options("http://127.0.0.1:9000")
                .await
                .is_empty()
        );
    }

    #[test]
    fn the_resolve_probe_tries_each_ip_in_order() {
        assert_eq!(
            resolve_probe_command(&["127.0.0.1", "::1"], 9000, "img:1", Some("net")),
            r#"docker run --rm --network 'net' 'img:1' bash -c 'for ip in '\''127.0.0.1'\'' '\''::1'\''; do if timeout 5 bash -c "exec 3<>/dev/tcp/$ip/9000" 2>/dev/null; then echo "$ip"; exit 0; fi; done'"#
        );
        assert!(
            resolve_probe_command(&["127.0.0.1"], 443, "img:1", None)
                .starts_with("docker run --rm 'img:1' bash -c ")
        );
    }

    #[test]
    fn bucket_names() {
        assert!(valid_bucket_name("my-bucket.1"));
        assert!(!valid_bucket_name("ab"));
        assert!(!valid_bucket_name("a..b"));
        assert!(!valid_bucket_name("1.2.3.4"));
        assert!(!valid_bucket_name("-abc"));
    }

    #[test]
    fn ip_classes() {
        let p = UrlPolicy::default();
        assert!(!p.allowed_ip("10.1.2.3".parse().unwrap(), "x"));
        assert!(p.allowed_ip("8.8.8.8".parse().unwrap(), "x"));
        assert!(!p.allowed_ip("169.254.169.254".parse().unwrap(), "x"));
        let p = UrlPolicy {
            allowed: vec!["192.168.139.0/24".into()],
            allow_localhost: false,
            allow_private: false,
        };
        assert!(p.allowed_ip("192.168.139.220".parse().unwrap(), "x"));
    }

    #[test]
    fn urls() {
        let u = parse_url("http://minio:9000/x").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("minio", 9000));
        assert!(parse_url("nope").is_none());
    }

    /// The HTTP client ends the host at `\` and rewrites numeric and percent-encoded hosts, so
    /// such a URL would be checked as one host and connect to another: it is not a valid URL.
    #[tokio::test]
    async fn hosts_the_http_client_reads_differently_are_invalid() {
        let policy = UrlPolicy::default();
        for url in [
            "http://169.254.169.254\\x.example.com",
            "http://169.254.169.254\\x.example.com/latest/meta-data",
            "http://example.com\\@169.254.169.254/",
            "http://\\169.254.169.254/",
            "http://2130706433/",
            "http://0x7f.1/",
            "http://127.1/",
            "http://8.8.8/",
            "http://%31%32%37.0.0.1/",
            "http://exa%6dple.com/",
            "sftp://backup\\x.example.com/srv",
        ] {
            assert!(parse_url(url).is_none(), "{url}");
            assert_eq!(
                endpoint_error(url, "endpoint", &policy, "http://c").await,
                Some("The endpoint must be a valid URL.".to_owned()),
                "{url}"
            );
            assert_eq!(
                safe_url_pin(url, &policy).await,
                Err("Webhook URL is invalid.".to_owned()),
                "{url}"
            );
        }
        // Hosts that the client reads as written are unchanged.
        for (url, host) in [
            ("http://MinIO:9000", "MinIO"),
            (
                "https://project.supabase.co/storage/v1/s3/",
                "project.supabase.co",
            ),
            ("http://[::1]:9000", "[::1]"),
            ("http://[0:0:0:0:0:0:0:1]:9000", "[0:0:0:0:0:0:0:1]"),
            ("http://user:p%40ss@8.8.8.8/x?y#z", "8.8.8.8"),
            ("http://my_minio:9000", "my_minio"),
            ("http://s3.example.com.", "s3.example.com."),
            ("sftp://backup.example.com:2222/srv", "backup.example.com"),
            ("ftps://Backup.Example.com", "Backup.Example.com"),
            ("sftp://[2001:db8::1]/srv", "[2001:db8::1]"),
        ] {
            assert_eq!(
                parse_url(url).map(|u| u.host),
                Some(host.to_owned()),
                "{url}"
            );
        }
        assert_eq!(
            endpoint_error("http://s3.example.com.", "endpoint", &policy, "http://c").await,
            Some("The endpoint host must not end with a trailing dot.".to_owned())
        );
    }

    /// A local HTTP server that answers every request with `status` and an empty body, and
    /// counts the connections it accepts.
    async fn serve(status: &'static str) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = connections.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 8192];
                let _ = socket.read(&mut buf).await;
                let response =
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (port, connections)
    }

    fn local_target(port: u16) -> S3Target {
        S3Target {
            endpoint: format!("http://localhost:{port}"),
            bucket: "backups".into(),
            region: "us-east-1".into(),
            key: "k".into(),
            secret: "s".into(),
            path_style: true,
            skip_tls_verification: false,
        }
    }

    /// With virtual-hosted-style URLs the request goes to `bucket.host`, another host than the
    /// endpoint: it is checked itself, so an allowed endpoint does not open its subdomains.
    #[tokio::test]
    async fn virtual_hosted_requests_check_the_bucket_host() {
        let (port, connections) = serve("200 OK").await;
        let policy = UrlPolicy {
            allowed: vec!["localhost".into()],
            allow_localhost: true,
            allow_private: false,
        };
        let mut target = local_target(port);
        assert_eq!(target.list_root(&policy).await, Ok(()));
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 1);
        target.path_style = false;
        let error = target.list_root(&policy).await.unwrap_err();
        assert!(
            error == "Webhook URL resolved to an unsafe IP address."
                || error == "Webhook URL host could not be resolved.",
            "{error}"
        );
        assert!(target.object_size(&policy, "a.dmp").await.is_err());
        assert!(
            target
                .delete_objects_with(&policy, &["a.dmp".to_owned()])
                .await
                .is_err()
        );
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 1);
        // The endpoint host itself is refused when the policy does not allow it.
        target.path_style = true;
        assert_eq!(
            target.list_root(&UrlPolicy::default()).await,
            Err("Webhook URL resolved to an unsafe IP address.".to_owned())
        );
        assert_eq!(
            target
                .delete_objects_with(&UrlPolicy::default(), &["a.dmp".to_owned()])
                .await,
            Err("One or more S3 backup files could not be deleted.".to_owned())
        );
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// The client of a request connects to the checked addresses, never to what the host
    /// resolves to later: a `.invalid` name never resolves, so only the pin reaches the server.
    #[tokio::test]
    async fn requests_connect_to_the_pinned_addresses() {
        let (port, connections) = serve("204 No Content").await;
        let target = local_target(port);
        let response = target
            .client("s3.invalid", &["127.0.0.1".parse().unwrap()], port)
            .unwrap()
            .get(format!("http://s3.invalid:{port}/backups/"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 204);
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn path_style_detection() {
        for virtual_hosted in [
            "https://oss-cn-hangzhou.aliyuncs.com",
            "https://aliyuncs.com",
            "https://cos.ap-guangzhou.myqcloud.com",
            "https://tos-cn-beijing.volces.com",
            "https://tos-ap-southeast-1.bytepluses.com:443",
            "HTTPS://OSS-CN-HANGZHOU.ALIYUNCS.COM",
        ] {
            assert!(
                !detect_path_style_endpoint(Some(virtual_hosted)),
                "{virtual_hosted}"
            );
        }
        for path_style in [
            "https://s3.us-east-1.amazonaws.com",
            "http://minio:9000",
            "https://notaliyuncs.com",
            "https://aliyuncs.com.example.com",
            "oss-cn-hangzhou.aliyuncs.com",
            "",
        ] {
            assert!(detect_path_style_endpoint(Some(path_style)), "{path_style}");
        }
        assert!(detect_path_style_endpoint(None));
        let mut row = Record::new();
        assert!(uses_path_style_endpoint(&row));
        row.insert("use_path_style_endpoint".into(), serde_json::Value::Null);
        assert!(uses_path_style_endpoint(&row));
        row.insert("use_path_style_endpoint".into(), serde_json::json!(false));
        assert!(!uses_path_style_endpoint(&row));
    }

    #[test]
    fn path_style_rejections() {
        assert!(is_path_style_rejection(
            "AWS HTTP error: SecondLevelDomainForbidden (client): Please use virtual hosted style to access."
        ));
        assert!(is_path_style_rejection("PathStyleDomainForbidden"));
        assert!(is_path_style_rejection(
            "the bucket must be addressed using virtual-styled requests"
        ));
        assert!(!is_path_style_rejection(
            "AccessDenied (client): Access Denied"
        ));
        assert_eq!(minio_client_alias_options(true), " --api S3v4");
        assert_eq!(minio_client_alias_options(false), " --api S3v4 --path off");
    }

    #[test]
    fn virtual_hosted_urls() {
        let mut t = S3Target {
            endpoint: "https://oss-cn-hangzhou.aliyuncs.com".into(),
            bucket: "backups".into(),
            region: "cn-hangzhou".into(),
            key: "k".into(),
            secret: "s".into(),
            path_style: true,
            skip_tls_verification: false,
        };
        let authority = "oss-cn-hangzhou.aliyuncs.com";
        assert_eq!(
            t.locate(authority, "a/b.gz"),
            (authority.to_owned(), "/backups/a/b.gz".to_owned())
        );
        assert_eq!(
            t.locate(authority, ""),
            (authority.to_owned(), "/backups/".to_owned())
        );
        t.path_style = false;
        assert_eq!(
            t.locate(authority, "a/b.gz"),
            (
                "backups.oss-cn-hangzhou.aliyuncs.com".to_owned(),
                "/a/b.gz".to_owned()
            )
        );
        assert_eq!(
            t.locate(authority, ""),
            (
                "backups.oss-cn-hangzhou.aliyuncs.com".to_owned(),
                "/".to_owned()
            )
        );
        let url = t.presigned_get("a/b.gz", 60).unwrap();
        assert!(
            url.starts_with("https://backups.oss-cn-hangzhou.aliyuncs.com/a/b.gz?X-Amz-Algorithm="),
            "{url}"
        );
    }

    fn supabase() -> S3Target {
        S3Target {
            endpoint: "https://project.supabase.co/storage/v1/s3/".into(),
            bucket: "backups".into(),
            region: "eu-central-1".into(),
            key: "k".into(),
            secret: "s".into(),
            path_style: true,
            skip_tls_verification: false,
        }
    }

    #[test]
    fn endpoints_with_a_path_keep_it_in_every_url() {
        let u = parse_url("https://project.supabase.co/storage/v1/s3/").unwrap();
        assert_eq!(u.path, "/storage/v1/s3");
        assert_eq!(parse_url("https://s3.example.com").unwrap().path, "");
        assert_eq!(parse_url("https://s3.example.com/?x=1").unwrap().path, "");
        let t = supabase();
        assert_eq!(
            t.locate_url(&u, "data/a.dmp"),
            (
                "project.supabase.co".to_owned(),
                "/storage/v1/s3/backups/data/a.dmp".to_owned()
            )
        );
        let upload = t.presigned_upload("data/a b.dmp", 86400).unwrap();
        assert!(
            upload.starts_with(
                "https://project.supabase.co/storage/v1/s3/backups/data/a%20b.dmp?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=k%2F"
            ),
            "{upload}"
        );
        assert!(upload.contains("&X-Amz-Expires=86400&X-Amz-SignedHeaders=host&X-Amz-Signature="));
        let download = t.presigned_get("data/a.dmp", 60).unwrap();
        assert!(
            download.starts_with("https://project.supabase.co/storage/v1/s3/backups/data/a.dmp?"),
            "{download}"
        );
    }

    #[test]
    fn the_minio_client_gets_the_region_and_the_tls_setting() {
        let mut t = supabase();
        assert_eq!(t.minio_client_env_options(), "-e 'MC_REGION=eu-central-1'");
        t.skip_tls_verification = true;
        assert_eq!(
            t.minio_client_env_options(),
            "-e 'MC_REGION=eu-central-1' -e MC_INSECURE=true"
        );
        let mut row = Record::new();
        for k in ["endpoint", "bucket", "region"] {
            row.insert(k.into(), "x".into());
        }
        row.insert("skip_tls_verification".into(), serde_json::json!(true));
        assert!(parts::bool_of(&row, "skip_tls_verification"));
    }

    #[tokio::test]
    async fn other_schemes_have_their_own_default_ports() {
        assert_eq!(parse_url("sftp://backup.example.com/srv").unwrap().port, 22);
        assert_eq!(parse_url("ftps://backup.example.com").unwrap().port, 21);
        assert_eq!(parse_url("http://backup.example.com").unwrap().port, 80);
        let policy = UrlPolicy::default();
        // An IP host is its own pinned address.
        assert_eq!(
            pinned_address("sftp://8.8.8.8:2222/srv", &policy, &["sftp"]).await,
            Ok("8.8.8.8".to_owned())
        );
        assert_eq!(
            pinned_address("https://8.8.8.8", &policy, &["sftp"]).await,
            Err("Webhook URL scheme is unsafe.".to_owned())
        );
        assert_eq!(
            pinned_address("sftp://10.0.0.5", &policy, &["sftp"]).await,
            Err("Webhook URL resolved to an unsafe IP address.".to_owned())
        );
        assert_eq!(
            endpoint_error_for(
                "https://8.8.8.8",
                "endpoint",
                &policy,
                "http://c",
                &["sftp"]
            )
            .await,
            Some("The endpoint must use the sftp scheme.".to_owned())
        );
        assert_eq!(
            endpoint_error("ftp://8.8.8.8", "endpoint", &policy, "http://c").await,
            Some("The endpoint must use the http or https scheme.".to_owned())
        );
        assert_eq!(
            endpoint_error_for(
                "sftp://8.8.8.8:22/srv",
                "endpoint",
                &policy,
                "http://c",
                &["sftp"]
            )
            .await,
            None
        );
    }

    #[tokio::test]
    async fn uploads_are_not_retried_after_a_timeout() {
        let mut attempts = 0;
        let result = retry_minio_client_upload(
            |_| {
                attempts += 1;
                async {
                    Err::<(), _>(coolify_remote::RemoteError {
                        message: "The command on the server timed out after 3600 seconds.".into(),
                        code: Some(REMOTE_COMMAND_TIMEOUT_EXIT_CODE),
                    })
                }
            },
            || async { false },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(attempts, 1);
        let mut attempts = 0;
        let result = retry_minio_client_upload(
            |_| {
                attempts += 1;
                async { Ok::<_, coolify_remote::RemoteError>(Some("done".to_owned())) }
            },
            || async { false },
        )
        .await;
        assert!(result.is_ok());
        assert_eq!(attempts, 1);
    }

    #[tokio::test]
    async fn failed_uploads_are_tried_three_times() {
        assert_eq!(
            MINIO_CLIENT_UPLOAD_RETRY_DELAYS,
            [Duration::from_secs(10), Duration::from_secs(30)]
        );
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let checks = std::sync::atomic::AtomicUsize::new(0);
        let delays = [Duration::from_millis(1), Duration::from_millis(1)];
        let result = retry_upload(
            &delays,
            |option| {
                attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                assert_eq!(option, "");
                async {
                    Err::<(), _>(coolify_remote::RemoteError {
                        message: "mc: Unable to upload".into(),
                        code: Some(1),
                    })
                }
            },
            || {
                checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { false }
            },
        )
        .await;
        assert_eq!(result.unwrap_err().message, "mc: Unable to upload");
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 3);
        // After each failure, and again before each new attempt.
        assert_eq!(checks.load(std::sync::atomic::Ordering::SeqCst), 5);
    }

    #[tokio::test]
    async fn a_failed_upload_of_a_complete_object_succeeds() {
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let delays = [Duration::from_millis(1), Duration::from_millis(1)];
        let result = retry_upload(
            &delays,
            |_| {
                attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async {
                    Err::<(), _>(coolify_remote::RemoteError {
                        message: "mc: multipart completion is already in progress".into(),
                        code: Some(1),
                    })
                }
            },
            || async { true },
        )
        .await;
        assert!(result.is_ok());
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_bucket_that_requires_a_checksum_gets_it_at_once() {
        let options = std::sync::Mutex::new(Vec::new());
        // A wait would be an hour, so the second attempt must start at once.
        let delays = [Duration::from_secs(3600)];
        let result = retry_upload(
            &delays,
            |option| {
                let first = {
                    let mut seen = options.lock().unwrap();
                    seen.push(option);
                    seen.len() == 1
                };
                async move {
                    if first {
                        Err(coolify_remote::RemoteError {
                            message: "mc: InvalidRequest: Content-MD5 OR x-amz-checksum- HTTP header is required for Put Object requests with Object Lock parameters".into(),
                            code: Some(1),
                        })
                    } else {
                        Ok(())
                    }
                }
            },
            || async { false },
        )
        .await;
        assert!(result.is_ok());
        assert_eq!(
            *options.lock().unwrap(),
            vec!["", MINIO_CLIENT_CHECKSUM_OPTION]
        );
    }

    #[test]
    fn stat_output_with_the_size_is_an_upload() {
        let stat = r#"{"status":"success","type":"file","size":1024,"name":"a.dmp"}"#;
        assert!(minio_client_stat_has_size(stat, 1024));
        assert!(minio_client_stat_has_size(&format!("{stat}\n"), 1024));
        assert!(!minio_client_stat_has_size(stat, 1023));
        assert!(!minio_client_stat_has_size(
            r#"{"status":"success","type":"folder","size":1024}"#,
            1024
        ));
        assert!(!minio_client_stat_has_size(
            r#"{"status":"error","type":"file","size":1024}"#,
            1024
        ));
        assert!(!minio_client_stat_has_size(
            "mc: Object does not exist",
            1024
        ));
        assert!(!minio_client_stat_has_size("", 0));
    }
}
