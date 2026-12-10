//! The second half of the server check: the configuration, the ports, DNS, the clock and the S3 bucket.
//!
//! Nothing here changes the server. The S3 test writes one object and deletes it again. No outside service is asked
//! for this server's address: that would tell a third party which address is being set up as a database server.

use std::io;

use chrono::{DateTime, Utc};
use coolify_dbhost::config::{Config, validate};
use coolify_dbhost::jobs::Level;
use coolify_dbhost::paths::STATE_DIR;
use coolify_dbhost::preflight::Finding;

use crate::host::Host;

pub const STEP_CONFIG: &str = "Configuration";
pub const STEP_PORTS: &str = "Port availability";
pub const STEP_DNS: &str = "DNS";
pub const STEP_CLOCK: &str = "Clock";
pub const STEP_S3: &str = "S3 storage";

fn add(out: &mut Vec<Finding>, step: &'static str, level: Level, msg: impl Into<String>) {
    out.push(Finding {
        step,
        level,
        msg: msg.into(),
    });
}

/// Checks the configuration, and reports what it leaves out.
pub fn configuration(host: &dyn Host, c: &Config) -> Vec<Finding> {
    let mut out = Vec::new();
    let problems = validate(c);
    if problems.is_empty() {
        add(
            &mut out,
            STEP_CONFIG,
            Level::Ok,
            "the configuration is valid",
        );
    }
    for p in problems {
        add(&mut out, STEP_CONFIG, Level::Error, p.message);
    }
    if !c.mysql_enabled() && !c.postgres_enabled() {
        add(
            &mut out,
            STEP_CONFIG,
            Level::Warn,
            "MySQL and PostgreSQL are both off; only Redis projects are possible",
        );
    }
    if c.get("PUBLIC_HOST").is_empty() {
        add(
            &mut out,
            STEP_CONFIG,
            Level::Warn,
            "PUBLIC_HOST is empty: the databases are reachable from containers on this server only",
        );
    }
    let webhook = c.get("ALERT_WEBHOOK_URL");
    if webhook.is_empty() {
        add(
            &mut out,
            STEP_CONFIG,
            Level::Warn,
            "ALERT_WEBHOOK_URL is empty; failures will only be visible in the journal",
        );
    }
    if webhook.starts_with("https://api.telegram.org/")
        && c.get("ALERT_TELEGRAM_CHAT_ID").is_empty()
    {
        add(
            &mut out,
            STEP_CONFIG,
            Level::Error,
            "Telegram needs ALERT_TELEGRAM_CHAT_ID",
        );
    }
    for key in ["BACKUP_ONCALENDAR", "MAINTENANCE_ONCALENDAR"] {
        if !host.succeeds("systemd-analyze", &["calendar", c.get(key)]) {
            add(
                &mut out,
                STEP_CONFIG,
                Level::Error,
                format!("{key} is not a valid calendar expression"),
            );
        }
    }
    out
}

/// The processes listening on a port, from `ss`.
fn port_owner(host: &dyn Host, proto: &str, port: &str) -> String {
    let flag = if proto == "udp" { "-ulnpH" } else { "-tlnpH" };
    let out = host
        .run("ss", &[flag, &format!("sport = :{port}")], None)
        .map(|o| o.stdout)
        .unwrap_or_default();
    let mut owners: Vec<String> = out
        .lines()
        .filter_map(|l| {
            let start = l.find("users:((\"")? + 9;
            let end = l[start..].find('"')?;
            Some(l[start..start + end].to_owned())
        })
        .collect();
    owners.sort();
    owners.dedup();
    owners.join(",")
}

/// Whether one of the agent's own containers publishes the port beyond this server.
fn own_publishes(host: &dyn Host, c: &Config, port: &str) -> bool {
    crate::firewall::list(host, c)
        .iter()
        .any(|p| !p.local && p.port.to_string() == port)
}

/// Checks that the engines' public ports are free, or already published by their container.
pub fn ports(host: &dyn Host, c: &Config) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut wanted = Vec::new();
    if c.mysql_enabled() && !c.get("MYSQL_TRUSTED_SOURCES").is_empty() {
        wanted.push(c.get("MYSQL_PUBLIC_PORT"));
    }
    if c.postgres_enabled() && !c.get("POSTGRES_TRUSTED_SOURCES").is_empty() {
        wanted.push(c.get("POSTGRES_PUBLIC_PORT"));
    }
    for port in &wanted {
        let owner = port_owner(host, "tcp", port);
        if owner.is_empty() {
            add(
                &mut out,
                STEP_PORTS,
                Level::Ok,
                format!("{port}/tcp is free"),
            );
        } else if owner == "docker-proxy" && (!c.shared() || own_publishes(host, c, port)) {
            add(
                &mut out,
                STEP_PORTS,
                Level::Ok,
                format!("{port}/tcp is published by a container of coolify-dbhost"),
            );
        } else if owner == "docker-proxy" {
            // On a shared host the other containers are coolify-rs's and its applications'.
            add(
                &mut out,
                STEP_PORTS,
                Level::Error,
                format!("{port}/tcp is published by another container on this server"),
            );
        } else {
            add(
                &mut out,
                STEP_PORTS,
                Level::Error,
                format!("{port}/tcp is in use by: {owner}"),
            );
        }
    }
    if wanted.is_empty() {
        add(
            &mut out,
            STEP_PORTS,
            Level::Ok,
            "no port is published to other servers",
        );
    }
    out
}

/// The addresses on the interfaces of this server.
fn local_addresses(host: &dyn Host) -> Vec<String> {
    host.run("ip", &["-o", "addr", "show", "scope", "global"], None)
        .map(|o| {
            o.stdout
                .lines()
                .filter_map(|l| l.split_whitespace().nth(3))
                .map(|a| a.split('/').next().unwrap_or(a).to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The A and AAAA records clients see. systemd-resolved is asked without its synthesized answers: cloud-init often
/// writes the server's own name into /etc/hosts, which getent would read first.
fn dns_addresses(host: &dyn Host, name: &str) -> Vec<String> {
    let mut found = Vec::new();
    if host.has_tool("resolvectl")
        && host.succeeds("systemctl", &["is-active", "--quiet", "systemd-resolved"])
    {
        for kind in ["A", "AAAA"] {
            let out = host
                .run(
                    "resolvectl",
                    &[
                        "query",
                        "--legend=no",
                        "--cache=no",
                        "--synthesize=no",
                        &format!("--type={kind}"),
                        name,
                    ],
                    None,
                )
                .map(|o| o.stdout)
                .unwrap_or_default();
            for l in out.lines() {
                let f: Vec<&str> = l.split_whitespace().collect();
                if f.len() >= 4 && f[1] == "IN" && f[2] == kind {
                    found.push(f[3].to_owned());
                }
            }
        }
    } else {
        for (db, v6) in [("ahostsv4", false), ("ahostsv6", true)] {
            let out = host
                .run("getent", &[db, name], None)
                .map(|o| o.stdout)
                .unwrap_or_default();
            for l in out.lines() {
                if let Some(a) = l.split_whitespace().next()
                    && !(v6 && a.starts_with("::ffff:"))
                {
                    found.push(a.to_owned());
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Checks that `PUBLIC_HOST` points at this server.
pub fn dns(host: &dyn Host, c: &Config) -> Vec<Finding> {
    let mut out = Vec::new();
    let name = c.get("PUBLIC_HOST");
    if name.is_empty() {
        add(&mut out, STEP_DNS, Level::Ok, "no host name configured");
        return out;
    }
    let resolved = dns_addresses(host, name);
    if resolved.is_empty() {
        add(
            &mut out,
            STEP_DNS,
            Level::Warn,
            format!(
                "{name} has no A or AAAA record yet. Clients cannot reach this server by name until it points here"
            ),
        );
        return out;
    }
    let local = local_addresses(host);
    let foreign: Vec<&String> = resolved.iter().filter(|a| !local.contains(a)).collect();
    let all = resolved.join(" ");
    if foreign.is_empty() {
        add(
            &mut out,
            STEP_DNS,
            Level::Ok,
            format!("{name} -> {all} (this server)"),
        );
    } else if foreign.len() == resolved.len() {
        add(
            &mut out,
            STEP_DNS,
            Level::Warn,
            format!(
                "{name} -> {all} is not an address of this server yet (or the server sits behind NAT, where its public address is on no interface). Clients verify this name: point it here"
            ),
        );
    } else {
        let others: Vec<&str> = foreign.iter().map(|s| s.as_str()).collect();
        add(
            &mut out,
            STEP_DNS,
            Level::Warn,
            format!(
                "{name} -> {} is another server, beside an address of this one: remove that A or AAAA record. Clients would be sent there",
                others.join(" ")
            ),
        );
    }
    out
}

/// Checks the clock: S3 rejects signatures that differ by more than 15 minutes.
pub fn clock(host: &dyn Host, c: &Config, now: DateTime<Utc>) -> Vec<Finding> {
    let mut out = Vec::new();
    if !c.s3_enabled() {
        add(
            &mut out,
            STEP_CLOCK,
            Level::Info,
            "chrony keeps it; there is no S3 to compare with",
        );
        return out;
    }
    let head = host
        .run(
            "curl",
            &[
                "--silent",
                "--head",
                "--max-time",
                "15",
                c.get("BACKUP_S3_ENDPOINT"),
            ],
            None,
        )
        .map(|o| o.stdout)
        .unwrap_or_default();
    let remote = head.lines().find_map(|l| {
        let l = l.trim_end_matches('\r');
        l.strip_prefix("Date: ")
            .or_else(|| l.strip_prefix("date: "))
    });
    let Some(remote) = remote.and_then(|d| DateTime::parse_from_rfc2822(d.trim()).ok()) else {
        add(
            &mut out,
            STEP_CLOCK,
            Level::Info,
            "the endpoint returned no Date header; skipping",
        );
        return out;
    };
    let skew = now.timestamp() - remote.timestamp();
    if skew.abs() > 300 {
        add(
            &mut out,
            STEP_CLOCK,
            Level::Error,
            format!("clock differs by {skew} s from the S3 endpoint"),
        );
    } else {
        add(
            &mut out,
            STEP_CLOCK,
            Level::Ok,
            format!("clock skew {skew} s"),
        );
    }
    out
}

/// The error code of an S3 XML response.
fn s3_error(body: &str) -> String {
    body.find("<Code>")
        .and_then(|s| {
            let rest = &body[s + 6..];
            rest.find("</Code>").map(|e| rest[..e].to_owned())
        })
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "no S3 error body; check the endpoint, network and TLS".to_owned())
}

struct S3<'a> {
    host: &'a dyn Host,
    c: &'a Config,
    tmp: String,
}

impl S3<'_> {
    /// One signed request; the key and secret go to curl on stdin. Returns the HTTP status.
    fn call(&self, method: &str, url: &str, extra: &[&str]) -> String {
        let credentials = format!(
            "user = \"{}:{}\"\n",
            self.c.get("BACKUP_S3_ACCESS_KEY_ID"),
            self.c.get("BACKUP_S3_SECRET_ACCESS_KEY")
        );
        let sigv4 = format!("aws:amz:{}:s3", self.c.get("BACKUP_S3_REGION"));
        let mut args = vec![
            "--config",
            "-",
            "--silent",
            "--show-error",
            "--max-time",
            "45",
            "--request",
            method,
            "--aws-sigv4",
            &sigv4,
            "--write-out",
            "%{http_code}",
        ];
        args.extend_from_slice(extra);
        args.push(url);
        self.host
            .run("curl", &args, Some(credentials.as_bytes()))
            .map(|o| o.stdout.trim().to_owned())
            .ok()
            .filter(|s| s.len() == 3)
            .unwrap_or_else(|| "000".to_owned())
    }

    fn file(&self, name: &str) -> String {
        format!("{}/{name}", self.tmp)
    }

    fn body(&self, name: &str) -> String {
        self.host.read_file(&self.file(name)).unwrap_or_default()
    }
}

fn hex(host: &dyn Host, bytes: u32) -> io::Result<String> {
    let out = host.must("openssl", &["rand", "-hex", &bytes.to_string()])?;
    Ok(out.stdout.trim().to_owned())
}

/// Checks the S3 bucket: list, write, read back and delete one object.
pub fn s3(host: &dyn Host, c: &Config) -> io::Result<Vec<Finding>> {
    let mut out = Vec::new();
    if !c.s3_enabled() {
        let msg = if c.local_enabled() {
            "BACKUP_S3_ENABLED=false: backups stay on this server only. A lost server means lost data"
        } else {
            "BACKUP_LOCAL_ENABLED=false and BACKUP_S3_ENABLED=false: there are NO backups"
        };
        add(&mut out, STEP_S3, Level::Warn, msg);
        return Ok(out);
    }
    add(
        &mut out,
        STEP_S3,
        Level::Info,
        format!("endpoint {}", c.get("BACKUP_S3_ENDPOINT")),
    );
    host.create_dir(STATE_DIR, 0o700)?;
    let tmp = format!("{STATE_DIR}/preflight-s3-{}", hex(host, 8)?);
    host.create_dir(&tmp, 0o700)?;
    let s3 = S3 { host, c, tmp };
    let result = s3_steps(&s3, &mut out);
    for f in ["put", "list", "putout", "get", "del"] {
        let _ = host.remove_file(&s3.file(f));
    }
    let _ = host.run("rmdir", &[&s3.tmp], None);
    result.map(|()| out)
}

fn s3_steps(s3: &S3, out: &mut Vec<Finding>) -> io::Result<()> {
    let c = s3.c;
    let base = format!(
        "{}/{}",
        c.get("BACKUP_S3_ENDPOINT"),
        c.get("BACKUP_S3_BUCKET")
    );
    let key = format!(
        "{}/.preflight-{}",
        c.get("BACKUP_S3_PREFIX"),
        hex(s3.host, 8)?
    );
    let token = hex(s3.host, 32)?;
    s3.host
        .write_file(&s3.file("put"), token.as_bytes(), 0o600)?;

    let status = s3.call(
        "GET",
        &format!("{base}?list-type=2&max-keys=1"),
        &["--output", &s3.file("list")],
    );
    if status != "200" {
        let msg = format!(
            "listing the bucket failed (HTTP {status}): {}",
            s3_error(&s3.body("list"))
        );
        add(out, STEP_S3, Level::Error, msg);
        return Ok(());
    }
    add(out, STEP_S3, Level::Ok, "list");
    let object = format!("{base}/{key}");
    let data = format!("@{}", s3.file("put"));
    let status = s3.call(
        "PUT",
        &object,
        &[
            "--header",
            "Content-Type: application/octet-stream",
            "--data-binary",
            &data,
            "--output",
            &s3.file("putout"),
        ],
    );
    if status != "200" {
        let msg = format!(
            "writing an object failed (HTTP {status}): {}",
            s3_error(&s3.body("putout"))
        );
        add(out, STEP_S3, Level::Error, msg);
        return Ok(());
    }
    add(out, STEP_S3, Level::Ok, "write");
    let status = s3.call("GET", &object, &["--output", &s3.file("get")]);
    if status == "200" && s3.body("get") == token {
        add(out, STEP_S3, Level::Ok, "read");
    } else {
        add(
            out,
            STEP_S3,
            Level::Error,
            format!("reading the object back failed (HTTP {status})"),
        );
    }
    let status = s3.call("DELETE", &object, &["--output", &s3.file("del")]);
    if status != "204" && status != "200" {
        let msg = format!(
            "deleting the object failed (HTTP {status}): {}",
            s3_error(&s3.body("del"))
        );
        add(out, STEP_S3, Level::Error, msg);
        return Ok(());
    }
    let status = s3.call("GET", &object, &["--output", "/dev/null"]);
    if status == "404" {
        add(out, STEP_S3, Level::Ok, "delete");
    } else {
        add(
            out,
            STEP_S3,
            Level::Error,
            format!("the object is still readable after its deletion (HTTP {status})"),
        );
    }
    Ok(())
}

/// Every configuration check, in a fixed order.
pub fn all(host: &dyn Host, c: &Config) -> io::Result<Vec<Finding>> {
    let mut out = configuration(host, c);
    out.extend(ports(host, c));
    out.extend(dns(host, c));
    out.extend(clock(host, c, Utc::now()));
    out.extend(s3(host, c)?);
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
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

    fn lines(f: &[Finding]) -> Vec<String> {
        f.iter()
            .map(|f| format!("{} {}", f.level.as_str(), f.msg))
            .collect()
    }

    const S3_ENV: &str = "BACKUP_S3_ENABLED=true\nBACKUP_S3_BUCKET=example-backups\nBACKUP_S3_ACCESS_KEY_ID=EXAMPLEKEYID\nBACKUP_S3_SECRET_ACCESS_KEY=example-secret\nBACKUP_S3_ENDPOINT=https://s3.example.test\n";

    #[test]
    fn the_configuration_warns_about_what_is_missing() {
        let h = Fake::default();
        h.fail("systemd-analyze calendar Sun", "Failed to parse");
        let f = configuration(
            &h,
            &config("ALERT_WEBHOOK_URL=https://api.telegram.org/bot1/sendMessage\n"),
        );
        assert_eq!(
            lines(&f),
            [
                "ok the configuration is valid",
                "warn PUBLIC_HOST is empty: the databases are reachable from containers on this server only",
                "error Telegram needs ALERT_TELEGRAM_CHAT_ID",
                "error MAINTENANCE_ONCALENDAR is not a valid calendar expression",
            ]
        );
    }

    #[test]
    fn a_port_in_use_by_another_program_fails() {
        let h = Fake::default();
        h.answer(
            "ss -tlnpH sport = :25060",
            0,
            "LISTEN 0 4096 0.0.0.0:25060 0.0.0.0:* users:((\"mysqld\",pid=812,fd=23))\n",
        );
        h.answer(
            "ss -tlnpH sport = :25061",
            0,
            "LISTEN 0 4096 0.0.0.0:25061 0.0.0.0:* users:((\"docker-proxy\",pid=9,fd=4))\n",
        );
        let f = ports(
            &h,
            &config("MYSQL_TRUSTED_SOURCES=203.0.113.7\nPOSTGRES_TRUSTED_SOURCES=203.0.113.7\n"),
        );
        assert_eq!(
            lines(&f),
            [
                "error 25060/tcp is in use by: mysqld",
                "ok 25061/tcp is published by a container of coolify-dbhost",
            ]
        );
        assert_eq!(
            lines(&ports(&h, &config(""))),
            ["ok no port is published to other servers"]
        );
    }

    #[test]
    fn a_shared_host_tells_its_ports_from_an_applications() {
        let h = Fake::default();
        for port in ["25060", "25061"] {
            h.answer(
                &format!("ss -tlnpH sport = :{port}"),
                0,
                &format!(
                    "LISTEN 0 4096 0.0.0.0:{port} 0.0.0.0:* users:((\"docker-proxy\",pid=9,fd=4))\n"
                ),
            );
        }
        h.answer(
            "docker ps --format",
            0,
            "my-app\t0.0.0.0:25060->5432/tcp\t\nmanaged-postgresql\t0.0.0.0:25061->5432/tcp\ttrue\n",
        );
        let f = ports(
            &h,
            &config(
                "HOST_PLACEMENT=shared\nMYSQL_TRUSTED_SOURCES=203.0.113.7\nPOSTGRES_TRUSTED_SOURCES=203.0.113.7\nPUBLIC_HOST=db.example.com\n",
            ),
        );
        assert_eq!(
            lines(&f),
            [
                "error 25060/tcp is published by another container on this server",
                "ok 25061/tcp is published by a container of coolify-dbhost",
            ]
        );
    }

    #[test]
    fn dns_must_point_here_and_only_here() {
        let mut h = Fake::default();
        h.missing_tools.push("resolvectl");
        h.answer(
            "ip -o addr show scope global",
            0,
            "2: eth0    inet 192.0.2.10/24 brd 192.0.2.255 scope global eth0\n",
        );
        h.answer(
            "getent ahostsv4 db.example.com",
            0,
            "192.0.2.10      STREAM db.example.com\n192.0.2.10      DGRAM\n",
        );
        h.answer(
            "getent ahostsv6 db.example.com",
            0,
            "2001:db8::99    STREAM db.example.com\n::ffff:192.0.2.10 STREAM\n",
        );
        let f = dns(&h, &config("PUBLIC_HOST=db.example.com\n"));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].level, Level::Warn);
        assert!(
            f[0].msg
                .starts_with("db.example.com -> 2001:db8::99 is another server"),
            "{}",
            f[0].msg
        );
        h.answer("getent ahostsv6 db.example.com", 0, "");
        assert_eq!(
            lines(&dns(&h, &config("PUBLIC_HOST=db.example.com\n"))),
            ["ok db.example.com -> 192.0.2.10 (this server)"]
        );
        assert_eq!(lines(&dns(&h, &config(""))), ["ok no host name configured"]);
    }

    #[test]
    fn the_clock_is_compared_with_the_endpoint() {
        let h = Fake::default();
        h.answer(
            "curl --silent --head",
            0,
            "HTTP/1.1 403 Forbidden\r\nDate: Thu, 03 Dec 2026 10:00:00 GMT\r\n\r\n",
        );
        let now = DateTime::parse_from_rfc3339("2026-12-03T10:07:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            lines(&clock(&h, &config(S3_ENV), now)),
            ["error clock differs by 420 s from the S3 endpoint"]
        );
        let near = DateTime::parse_from_rfc3339("2026-12-03T10:00:02Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            lines(&clock(&h, &config(S3_ENV), near)),
            ["ok clock skew 2 s"]
        );
        assert_eq!(
            lines(&clock(&h, &config(""), now)),
            ["info chrony keeps it; there is no S3 to compare with"]
        );
    }

    #[test]
    fn s3_is_tested_with_the_secret_on_stdin_only() {
        let h = Fake::default();
        h.answer("openssl rand -hex 8", 0, "a1b2c3d4e5f60718\n");
        h.answer("openssl rand -hex 32", 0, "token\n");
        h.answer(
            "curl --config - --silent --show-error --max-time 45 --request GET",
            0,
            "200",
        );
        h.answer(
            "curl --config - --silent --show-error --max-time 45 --request PUT",
            0,
            "200",
        );
        h.answer(
            "curl --config - --silent --show-error --max-time 45 --request DELETE",
            0,
            "204",
        );
        h.answer(
            "curl --config - --silent --show-error --max-time 45 --request GET --aws-sigv4 aws:amz:eu-central-1:s3 --write-out %{http_code} --output /dev/null",
            0,
            "404",
        );
        // The object read back holds the token.
        let tmp = "/var/lib/coolify-dbhost/preflight-s3-a1b2c3d4e5f60718";
        h.file(&format!("{tmp}/get"), "token");
        let f = s3(&h, &config(S3_ENV)).unwrap();
        assert_eq!(
            lines(&f),
            [
                "info endpoint https://s3.example.test",
                "ok list",
                "ok write",
                "ok read",
                "ok delete"
            ]
        );
        assert!(
            h.calls
                .lock()
                .unwrap()
                .iter()
                .all(|c| !c.contains("example-secret"))
        );
        assert_eq!(
            h.stdin_of("curl").unwrap(),
            "user = \"EXAMPLEKEYID:example-secret\"\n"
        );
        assert!(h.ran("curl --config - --silent --show-error --max-time 45 --request PUT --aws-sigv4 aws:amz:eu-central-1:s3 --write-out %{http_code} --header Content-Type: application/octet-stream --data-binary @/var/lib/coolify-dbhost/preflight-s3-a1b2c3d4e5f60718/put"));
        assert!(h.content(&format!("{tmp}/put")).is_none(), "cleaned up");
    }

    #[test]
    fn a_refused_listing_names_the_s3_error() {
        let h = Fake::default();
        h.answer("openssl rand", 0, "ab\n");
        h.answer("curl --config -", 0, "403");
        h.file(
            "/var/lib/coolify-dbhost/preflight-s3-ab/list",
            "<Error><Code>InvalidAccessKeyId</Code></Error>",
        );
        let f = s3(&h, &config(S3_ENV)).unwrap();
        assert_eq!(
            lines(&f)[1],
            "error listing the bucket failed (HTTP 403): InvalidAccessKeyId"
        );
        let off = s3(&h, &config("BACKUP_LOCAL_ENABLED=true\n")).unwrap();
        assert_eq!(
            lines(&off),
            [
                "warn BACKUP_S3_ENABLED=false: backups stay on this server only. A lost server means lost data"
            ]
        );
    }
}
