//! The server hardening.
//!
//! Hardens Ubuntu 24.04, installs Docker Engine and closes the Docker/ufw bypass. A lockout guard around the ufw and
//! sshd changes puts the old settings back when coolify-rs cannot connect afterwards.
//!
//! A shared host (ADR 0021) runs on the server coolify-rs runs on. There the module sets up only what the agent
//! itself needs ([`run_shared`]); the server, Docker and its settings stay coolify-rs's and the server owner's.

use std::io;
use std::net::IpAddr;
use std::time::Duration;

use coolify_dbhost::access;
use coolify_dbhost::config::Config;
use coolify_dbhost::paths::{AGENT, ALERTS_DIR, DATA_DIR, ETC_DIR, LIB_DIR, STATE_DIR};
use serde_json::{Map, Value, json};

use crate::host::Host;
use crate::log::Sink;
use crate::{firewall, lockout};

pub const COMPONENT: &str = "hardening";

/// mysqlbinlog and mysqlcheck of MySQL 8.4 come in an image of their own; the packages of Ubuntu are 8.0.
pub const PACKAGES: &[&str] = &[
    "ca-certificates",
    "curl",
    "htop",
    "ncdu",
    "fail2ban",
    "ufw",
    "unattended-upgrades",
    "chrony",
    "openssl",
    "gnupg",
    "iptables",
    "iproute2",
    "logrotate",
    "earlyoom",
    "bash-completion",
];
/// What the agent needs on a shared host, where Docker is coolify-rs's and already there.
pub const SHARED_PACKAGES: &[&str] =
    &["ca-certificates", "curl", "openssl", "iptables", "iproute2"];
pub const DOCKER_PACKAGES: &[&str] = &[
    "docker-ce",
    "docker-ce-cli",
    "containerd.io",
    "docker-buildx-plugin",
    "docker-compose-plugin",
];
/// The fingerprint of Docker's signing key.
pub const DOCKER_KEY_FINGERPRINT: &str = "9DC858229FC7DD38854AE2D88D81803C0EBFCD88";
/// The images every module needs, pulled in the background so the modules find them.
pub const RESTIC_IMAGE: &str = "restic/restic:0.20.0";
pub const MYSQL_IMAGE: &str = "mysql:8.4";

pub const SSHD_FILE: &str = "/etc/ssh/sshd_config.d/10-coolify-dbhost.conf";
pub const FAIL2BAN_FILE: &str = "/etc/fail2ban/jail.d/10-coolify-dbhost.local";
pub const DAEMON_JSON: &str = "/etc/docker/daemon.json";
pub const UFW_FILES: &[&str] = &[
    "/etc/ufw/user.rules",
    "/etc/ufw/user6.rules",
    "/etc/default/ufw",
];
pub const FIREWALL_UNIT: &str = "coolify-dbhost-firewall.service";
/// The Docker drop-in that makes Docker wait for the port guard.
pub const DOCKER_DROP_IN_PATH: &str =
    "/etc/systemd/system/docker.service.d/10-coolify-dbhost-firewall.conf";
pub const THP_UNIT: &str = "coolify-dbhost-thp.service";

const SSHD_HARDENING: &str = include_str!("../assets/sshd-hardening.conf");
const SYSCTL: &str = include_str!("../assets/99-coolify-dbhost.conf");
const EARLYOOM: &str = include_str!("../assets/earlyoom");
const FAIL2BAN: &str = include_str!("../assets/fail2ban-sshd.local.tmpl");
const JOURNALD: &str = include_str!("../assets/journald-coolify-dbhost.conf");
const BBR: &str = include_str!("../assets/modules-bbr.conf");
const AUTO_UPGRADES: &str = include_str!("../assets/20auto-upgrades");
const UNATTENDED: &str = include_str!("../assets/52-coolify-dbhost-unattended-upgrades");
const APT: &str = include_str!("../assets/90-coolify-dbhost-apt");
const FIREWALL_SERVICE: &str = include_str!("../assets/coolify-dbhost-firewall.service");
const DOCKER_DROP_IN: &str = include_str!("../assets/docker-firewall.conf");
const DOCKER_DROP_IN_SHARED: &str = include_str!("../assets/docker-firewall-shared.conf");

/// What the hardening reads besides the server.
pub struct Ctx<'a> {
    pub host: &'a dyn Host,
    pub log: &'a dyn Sink,
    pub config: &'a Config,
    /// `SSH_CONNECTION` of the request that started the job: set when coolify-rs started it, and then the lockout
    /// guard is on.
    pub ssh_connection: Option<&'a str>,
    pub job: &'a str,
}

impl std::fmt::Debug for Ctx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ctx").field("job", &self.job).finish()
    }
}

impl Ctx<'_> {
    fn client(&self) -> Option<IpAddr> {
        self.ssh_connection.and_then(access::ssh_client)
    }
}

fn apt(h: &dyn Host, args: &[&str]) -> io::Result<()> {
    let mut all = vec![
        "-y",
        "-qq",
        "-o",
        "DPkg::Lock::Timeout=600",
        "-o",
        "Dpkg::Use-Pty=0",
        "-o",
        "Dpkg::Options::=--force-confdef",
        "-o",
        "Dpkg::Options::=--force-confold",
    ];
    all.extend_from_slice(args);
    h.must("apt-get", &all).map(|_| ())
}

fn installed(h: &dyn Host, packages: &[&str]) -> bool {
    packages.iter().all(|p| {
        h.run("dpkg-query", &["-W", "-f=${Status}", p], None)
            .is_ok_and(|o| o.stdout.contains("install ok installed"))
    })
}

/// A fresh cloud image updates and upgrades by itself in its first minutes (cloud-init, apt-daily).
fn wait_for_apt(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    if h.has_tool("cloud-init") {
        let _ = h.run("timeout", &["900", "cloud-init", "status", "--wait"], None);
    }
    let mut waited = 0;
    while h.succeeds(
        "systemctl",
        &[
            "is-active",
            "--quiet",
            "apt-daily.service",
            "apt-daily-upgrade.service",
        ],
    ) {
        if waited >= 900 {
            return Err(io::Error::other(
                "apt is busy for 15 minutes (apt-daily); run the server hardening again later",
            ));
        }
        if waited == 0 {
            c.log
                .info("waiting for Ubuntu's own package update to finish")?;
        }
        h.sleep(Duration::from_secs(10));
        waited += 10;
    }
    Ok(())
}

fn apt_update(c: &Ctx) -> io::Result<()> {
    for attempt in 1..=5 {
        if apt(c.host, &["update"]).is_ok() {
            return Ok(());
        }
        c.log.warn(&format!(
            "apt-get update failed (attempt {attempt}); retrying in 30 s"
        ))?;
        c.host.sleep(Duration::from_secs(30));
    }
    Err(io::Error::other("apt-get update failed five times"))
}

/// One package index and one installation for everything. A repeated run on the same day has nothing to do.
fn setup_packages(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Packages")?;
    let stamp = format!("{STATE_DIR}/apt-upgrade");
    let all: Vec<&str> = PACKAGES.iter().chain(DOCKER_PACKAGES).copied().collect();
    let fresh = || {
        h.run("find", &[&stamp, "-mmin", "-720"], None)
            .is_ok_and(|o| !o.stdout.trim().is_empty())
    };
    let upgrade = c.config.get("APT_UPGRADE") == "true";
    if installed(h, &all) && (!upgrade || fresh()) {
        return c.log.ok("installed and up to date");
    }
    h.write_if_changed("/etc/apt/apt.conf.d/90-coolify-dbhost", 0o644, APT)?;
    wait_for_apt(c)?;
    if !h.has_tool("gpg") || !h.has_tool("curl") {
        apt_update(c)?;
        apt(
            h,
            &[
                "install",
                "--no-install-recommends",
                "ca-certificates",
                "curl",
                "gnupg",
            ],
        )?;
    }
    prepare_docker_repository(c)?;
    apt_update(c)?;
    // --with-new-pkgs: a new kernel is a new package, which "upgrade" alone keeps back. It would then come with the
    // next unattended upgrade, and its restart with it, onto a server that holds data by then.
    if upgrade {
        apt(h, &["upgrade", "--with-new-pkgs"])?;
    }
    let mut install = vec!["install", "--no-install-recommends"];
    install.extend_from_slice(&all);
    apt(h, &install)?;
    h.create_dir(STATE_DIR, 0o700)?;
    h.write_file(&stamp, b"", 0o600)?;
    c.log.ok("base packages and Docker Engine installed")
}

fn prepare_docker_repository(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    if h.has_tool("snap") && h.succeeds("snap", &["list", "docker"]) {
        return Err(io::Error::other(
            "Docker is installed as a snap; remove it first (snap remove docker)",
        ));
    }
    if installed(h, &["docker-ce"]) {
        return Ok(());
    }
    let conflicting: Vec<&str> = [
        "docker.io",
        "docker-doc",
        "docker-compose",
        "docker-compose-v2",
        "podman-docker",
        "containerd",
        "runc",
    ]
    .into_iter()
    .filter(|p| installed(h, &[p]))
    .collect();
    if !conflicting.is_empty() {
        let mut args = vec!["remove"];
        args.extend_from_slice(&conflicting);
        apt(h, &args)?;
    }
    h.create_dir("/etc/apt/keyrings", 0o755)?;
    h.create_dir(STATE_DIR, 0o700)?;
    let key = format!("{STATE_DIR}/docker.asc.new");
    h.must(
        "curl",
        &[
            "-fsSL",
            "--retry",
            "5",
            "--max-time",
            "60",
            "https://download.docker.com/linux/ubuntu/gpg",
            "-o",
            &key,
        ],
    )?;
    let shown = h
        .run(
            "gpg",
            &["--batch", "--quiet", "--show-keys", "--with-colons", &key],
            None,
        )?
        .stdout;
    let wanted = format!("fpr:::::::::{DOCKER_KEY_FINGERPRINT}:");
    if !shown.lines().any(|l| l.starts_with(&wanted)) {
        h.remove_file(&key)?;
        return Err(io::Error::other(
            "the Docker signing key has an unexpected fingerprint",
        ));
    }
    h.must(
        "install",
        &["-m", "0644", &key, "/etc/apt/keyrings/docker.asc"],
    )?;
    h.remove_file(&key)?;
    let arch = h
        .must("dpkg", &["--print-architecture"])?
        .stdout
        .trim()
        .to_owned();
    h.write_if_changed(
        "/etc/apt/sources.list.d/docker.list",
        0o644,
        &format!(
            "deb [arch={arch} signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable"
        ),
    )?;
    Ok(())
}

/// Creates the agent's directories. The settings file is written by enrollment and the settings page.
fn publish_runtime(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    h.create_dir(ETC_DIR, 0o750)?;
    h.create_dir(LIB_DIR, 0o755)?;
    h.create_dir(STATE_DIR, 0o700)?;
    h.create_dir(ALERTS_DIR, 0o700)
}

fn setup_time(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Time")?;
    let zone = c.config.get("SERVER_TIMEZONE");
    let now = h.run("timedatectl", &["show", "-p", "Timezone", "--value"], None)?;
    if now.stdout.trim() != zone {
        h.must("timedatectl", &["set-timezone", zone])?;
    }
    h.must(
        "systemctl",
        &["enable", "--now", "--quiet", "chrony.service"],
    )?;
    for _ in 0..15 {
        let tracking = h
            .run("chronyc", &["-n", "tracking"], None)
            .map(|o| o.stdout)
            .unwrap_or_default();
        if tracking.lines().any(|l| {
            l.strip_prefix("Leap status").is_some_and(|rest| {
                rest.trim_start()
                    .strip_prefix(':')
                    .is_some_and(|v| v.trim() == "Normal")
            })
        }) {
            return c.log.ok("chrony is synchronised");
        }
        h.sleep(Duration::from_secs(2));
    }
    c.log.warn("chrony is running but not synchronised yet")
}

fn setup_unattended_upgrades(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Unattended security updates")?;
    h.write_if_changed("/etc/apt/apt.conf.d/20auto-upgrades", 0o644, AUTO_UPGRADES)?;
    h.write_if_changed(
        "/etc/apt/apt.conf.d/52-coolify-dbhost-unattended-upgrades",
        0o644,
        UNATTENDED,
    )?;
    h.must(
        "systemctl",
        &["enable", "--now", "--quiet", "unattended-upgrades.service"],
    )?;
    c.log.ok("enabled")
}

/// The reserved local ports: what this server publishes never serves as the local port of an outgoing connection.
pub fn reserved_ports(c: &Config) -> String {
    let base = c.int("REDIS_PUBLIC_PORT_BASE");
    format!(
        "# Managed by coolify-dbhost, from host.env.\nnet.ipv4.ip_local_reserved_ports = {},{},{}-{}",
        c.get("MYSQL_PUBLIC_PORT"),
        c.get("POSTGRES_PUBLIC_PORT"),
        base,
        base + 99
    )
}

/// Writes and loads the reserved local ports: they only keep outgoing connections off the agent's ports.
fn load_reserved_ports(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    h.write_if_changed(
        "/etc/sysctl.d/98-coolify-dbhost-ports.conf",
        0o644,
        &reserved_ports(c.config),
    )?;
    if !h.succeeds(
        "sysctl",
        &[
            "--quiet",
            "--load",
            "/etc/sysctl.d/98-coolify-dbhost-ports.conf",
        ],
    ) {
        c.log.warn("the reserved ports were not accepted")?;
    }
    Ok(())
}

fn setup_sysctl(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Kernel parameters")?;
    h.write_if_changed("/etc/modules-load.d/coolify-dbhost.conf", 0o644, BBR)?;
    let _ = h.run("modprobe", &["tcp_bbr"], None);
    h.write_if_changed("/etc/sysctl.d/99-coolify-dbhost.conf", 0o644, SYSCTL)?;
    load_reserved_ports(c)?;
    // A kernel without a module (BBR) refuses one value; the others are applied, and the module goes on.
    if !h.succeeds(
        "sysctl",
        &["--quiet", "--load", "/etc/sysctl.d/99-coolify-dbhost.conf"],
    ) {
        c.log.warn(
            "some kernel parameters were not accepted; see: sysctl --load /etc/sysctl.d/99-coolify-dbhost.conf",
        )?;
    }
    let value = |k: &str| {
        h.run("sysctl", &["-n", k], None)
            .map(|o| o.stdout.trim().to_owned())
            .unwrap_or_default()
    };
    c.log.ok(&format!(
        "vm.swappiness={} vm.overcommit_memory={} net.core.somaxconn={}",
        value("vm.swappiness"),
        value("vm.overcommit_memory"),
        value("net.core.somaxconn")
    ))
}

fn setup_swap(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Swap")?;
    if !h
        .run("swapon", &["--show", "--noheadings"], None)?
        .stdout
        .trim()
        .is_empty()
    {
        return c.log.ok("swap already exists; unchanged");
    }
    let size = c.config.int("SWAP_SIZE_MB");
    if size == 0 {
        return c.log.info("SWAP_SIZE_MB=0: no swap");
    }
    let free: i64 = h
        .run("df", &["-BM", "--output=avail", "/"], None)?
        .stdout
        .lines()
        .last()
        .map(|l| l.chars().filter(char::is_ascii_digit).collect::<String>())
        .and_then(|d| d.parse().ok())
        .unwrap_or(0);
    if free < size + 10240 {
        return c.log.warn(&format!(
            "not enough free disk space for a {size} MB swap file; skipped"
        ));
    }
    h.remove_file("/swapfile")?;
    if !h.succeeds("fallocate", &["-l", &format!("{size}M"), "/swapfile"]) {
        h.must(
            "dd",
            &[
                "if=/dev/zero",
                "of=/swapfile",
                "bs=1M",
                &format!("count={size}"),
                "status=none",
            ],
        )?;
    }
    h.set_mode("/swapfile", 0o600)?;
    h.must("mkswap", &["/swapfile"])?;
    h.must("swapon", &["/swapfile"])?;
    let fstab = h.read_file("/etc/fstab").unwrap_or_default();
    if !fstab
        .lines()
        .any(|l| l.split_whitespace().next() == Some("/swapfile"))
    {
        let mut next = fstab;
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str("/swapfile none swap sw 0 0\n");
        h.write_file("/etc/fstab", next.as_bytes(), 0o644)?;
    }
    c.log.ok(&format!("created /swapfile ({size} MB)"))
}

/// No telemetry. Ubuntu reports to Canonical in the background; a database server sends nothing it does not need.
/// The packages stay installed, because ubuntu-server depends on apport and motd-news-config; each one is switched
/// off instead.
fn disable_telemetry(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Telemetry")?;
    let mut changed: Vec<String> = Vec::new();
    if let Ok(motd) = h.read_file("/etc/default/motd-news")
        && !motd.lines().any(|l| l == "ENABLED=0")
    {
        h.write_if_changed(
            "/etc/default/motd-news",
            0o644,
            "# Managed by coolify-dbhost: no telemetry (server hardening).\nENABLED=0",
        )?;
        changed.push("motd-news".into());
    }
    if h.has_tool("pro") {
        let news = h
            .run("pro", &["config", "show", "apt_news"], None)
            .map(|o| o.stdout)
            .unwrap_or_default();
        if news.split_whitespace().nth(1) != Some("False")
            && h.succeeds("pro", &["config", "set", "apt_news=false"])
        {
            changed.push("apt-news".into());
        }
    }
    let mut edit =
        |path: &str, matches: &dyn Fn(&str) -> bool, done: &str, name: &str| -> io::Result<()> {
            let Ok(text) = h.read_file(path) else {
                return Ok(());
            };
            if text.lines().any(|l| l == done) && !text.lines().any(|l| matches(l) && l != done) {
                return Ok(());
            }
            if !text.lines().any(matches) {
                return Ok(());
            }
            let next: String = text
                .lines()
                .map(|l| {
                    if matches(l) {
                        done.to_owned()
                    } else {
                        l.to_owned()
                    }
                })
                .map(|l| l + "\n")
                .collect();
            h.write_file(path, next.as_bytes(), 0o644)?;
            changed.push(name.to_owned());
            Ok(())
        };
    edit(
        "/etc/default/apport",
        &|l| l.starts_with("enabled=1"),
        "enabled=0",
        "apport",
    )?;
    edit(
        "/etc/popularity-contest.conf",
        &|l| l.starts_with("PARTICIPATE="),
        "PARTICIPATE=\"no\"",
        "popularity-contest",
    )?;
    edit(
        "/etc/update-manager/release-upgrades",
        &|l| l.starts_with("Prompt="),
        "Prompt=never",
        "release-upgrades",
    )?;
    for unit in [
        "motd-news.timer",
        "motd-news.service",
        "apport.service",
        "apport-forward.socket",
        "apport-autoreport.path",
        "apport-autoreport.timer",
        "whoopsie.service",
        "whoopsie.path",
        "fwupd-refresh.timer",
    ] {
        // Only units that exist, and only once: a masked unit stays masked across package upgrades.
        let exists = h
            .run("systemctl", &["list-unit-files", "--no-legend", unit], None)
            .is_ok_and(|o| !o.stdout.trim().is_empty());
        let masked = h
            .run("systemctl", &["is-enabled", unit], None)
            .is_ok_and(|o| o.stdout.trim() == "masked");
        if exists && !masked {
            let _ = h.run("systemctl", &["disable", "--now", "--quiet", unit], None);
            h.must("systemctl", &["mask", "--quiet", unit])?;
            changed.push(unit.to_owned());
        }
    }
    if changed.is_empty() {
        c.log.ok("nothing reports to Canonical or anybody else")
    } else {
        c.log.ok(&format!("switched off: {}", changed.join(" ")))
    }
}

/// The SSH ports: what sshd says, what its socket listens on, and the port of the request's connection.
pub fn ssh_ports(c: &Ctx) -> Vec<u16> {
    let h = c.host;
    // Without its runtime directory sshd refuses to print its configuration.
    let _ = h.create_dir("/run/sshd", 0o755);
    let mut ports: Vec<u16> = Vec::new();
    if let Ok(o) = h.run("sshd", &["-T"], None) {
        ports.extend(o.stdout.lines().filter_map(|l| {
            let mut w = l.split_whitespace();
            if w.next() == Some("port") {
                w.next()?.parse::<u16>().ok()
            } else {
                None
            }
        }));
    }
    if let Ok(o) = h.run(
        "systemctl",
        &["show", "ssh.socket", "-p", "Listen", "--value"],
        None,
    ) {
        for word in o
            .stdout
            .split(|ch: char| !(ch.is_ascii_digit() || ch == ':'))
        {
            if let Some(p) = word.rsplit_once(':').and_then(|(_, p)| p.parse().ok()) {
                ports.push(p);
            }
        }
    }
    if let Some(p) = c.ssh_connection.and_then(access::ssh_port) {
        ports.push(p);
    }
    ports.retain(|p| *p > 0);
    ports.sort_unstable();
    ports.dedup();
    ports
}

fn allow_ssh(c: &Ctx, ports: &[u16], comment: &str) -> io::Result<()> {
    let cidrs = c.config.words("SSH_ALLOWED_CIDRS");
    for port in ports {
        if cidrs.is_empty() {
            c.host.must(
                "ufw",
                &["allow", &format!("{port}/tcp"), "comment", comment],
            )?;
        } else {
            for cidr in &cidrs {
                c.host.must(
                    "ufw",
                    &[
                        "allow",
                        "from",
                        cidr,
                        "to",
                        "any",
                        "port",
                        &port.to_string(),
                        "proto",
                        "tcp",
                        "comment",
                        comment,
                    ],
                )?;
            }
        }
    }
    Ok(())
}

/// ufw guards the host itself: only SSH. Container ports are guarded by the port guard in DOCKER-USER, because
/// Docker's DNAT bypasses ufw.
fn setup_ufw(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Firewall (ufw)")?;
    let ports = ssh_ports(c);
    if ports.is_empty() {
        return Err(io::Error::other(
            "cannot determine the SSH port; refusing to enable the firewall",
        ));
    }
    let ports_text: Vec<String> = ports.iter().map(u16::to_string).collect();
    let cidrs = c.config.get("SSH_ALLOWED_CIDRS");
    let wanted = format!(
        "{} from {}",
        ports_text.join(" "),
        if cidrs.is_empty() { "any" } else { cidrs }
    );
    let state = format!("{STATE_DIR}/ufw-ssh");
    let changes = h.read_file(&state).map(|s| s.trim_end().to_owned()).ok() != Some(wanted.clone());
    let defaults = h.read_file("/etc/default/ufw").unwrap_or_default();
    let ipv6 = defaults
        .lines()
        .map(|l| {
            if l.starts_with("IPV6=") {
                "IPV6=yes".to_owned()
            } else {
                l.to_owned()
            }
        })
        .map(|l| l + "\n")
        .collect::<String>();
    let active = h.run("ufw", &["status"], None).is_ok_and(|o| {
        o.stdout
            .lines()
            .next()
            .is_some_and(|l| l.trim() == "Status: active")
    });
    let guarded = c.ssh_connection.is_some() && (changes || ipv6 != defaults || !active);
    if guarded {
        lockout::arm(h, c.job, "firewall", UFW_FILES)?;
    }
    if !defaults.is_empty() && ipv6 != defaults {
        h.write_file("/etc/default/ufw", ipv6.as_bytes(), 0o644)?;
    }
    h.must("ufw", &["default", "deny", "incoming"])?;
    h.must("ufw", &["default", "allow", "outgoing"])?;
    h.must("ufw", &["default", "deny", "routed"])?;
    // The rules that are wanted are marked first, so ufw itself decides which of the present ones are the same; then
    // the unmarked ones go. SSH is never closed in between, and an address taken off the list loses its access.
    if changes {
        allow_ssh(c, &ports, "SSH wanted")?;
        let added = h.run("ufw", &["show", "added"], None)?.stdout;
        for line in added.lines() {
            let Some(rule) = line
                .strip_prefix("ufw ")
                .and_then(|r| r.strip_suffix(" comment 'SSH'"))
            else {
                continue;
            };
            let mut args = vec!["--force", "delete"];
            args.extend(rule.split_whitespace());
            h.must("ufw", &args)?;
        }
        if !cidrs.is_empty() {
            for port in &ports {
                let _ = h.run(
                    "ufw",
                    &["--force", "delete", "allow", &format!("{port}/tcp")],
                    None,
                );
            }
        }
    }
    allow_ssh(c, &ports, "SSH")?;
    h.create_dir(STATE_DIR, 0o700)?;
    h.write_file(&state, format!("{wanted}\n").as_bytes(), 0o600)?;
    for port in ["80/tcp", "443/tcp", "443/udp"] {
        let _ = h.run("ufw", &["--force", "delete", "allow", port], None);
    }
    h.must("ufw", &["--force", "enable"])?;
    h.must("systemctl", &["enable", "--quiet", "ufw.service"])?;
    if guarded {
        lockout::applied(h)?;
        lockout::wait(h, c.log)?;
    }
    c.log.ok(&format!(
        "active; SSH on {} from {}; nothing else reaches the host",
        ports_text.join(","),
        if cidrs.is_empty() {
            "any address"
        } else {
            cidrs
        }
    ))
}

fn setup_container_guard(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Container port guard (DOCKER-USER)")?;
    let mut units = h.write_if_changed(
        &format!("/etc/systemd/system/{FIREWALL_UNIT}"),
        0o644,
        FIREWALL_SERVICE,
    )?;
    h.create_dir("/etc/systemd/system/docker.service.d", 0o755)?;
    let drop_in = if c.config.shared() {
        DOCKER_DROP_IN_SHARED
    } else {
        DOCKER_DROP_IN
    };
    units |= h.write_if_changed(DOCKER_DROP_IN_PATH, 0o644, drop_in)?;
    if units {
        h.must("systemctl", &["daemon-reload"])?;
    }
    h.must("systemctl", &["enable", "--quiet", FIREWALL_UNIT])?;
    h.must("systemctl", &["start", FIREWALL_UNIT])?;
    firewall::apply(h, c.log, c.config)?;
    firewall::status(h, c.log, c.config).map(|_| ())
}

/// earlyoom acts before the kernel does, and never chooses a database server.
fn setup_memory_protection(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Memory protection")?;
    let changed = h.write_if_changed("/etc/default/earlyoom", 0o644, EARLYOOM)?;
    if changed || !h.succeeds("systemctl", &["is-active", "--quiet", "earlyoom.service"]) {
        h.must("systemctl", &["restart", "earlyoom.service"])?;
    }
    h.must("systemctl", &["enable", "--quiet", "earlyoom.service"])?;
    c.log.ok("earlyoom stops a runaway helper before the server freezes; MySQL, PostgreSQL and Redis are spared")
}

/// The unit that sets transparent huge pages to "madvise" at boot.
pub fn thp_unit() -> &'static str {
    "[Unit]\nDescription=Transparent huge pages only on request (coolify-dbhost)\nBefore=docker.service\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/bin/sh -c \"echo madvise > /sys/kernel/mm/transparent_hugepage/enabled; echo madvise > /sys/kernel/mm/transparent_hugepage/defrag\"\n\n[Install]\nWantedBy=multi-user.target"
}

/// Transparent huge pages make Redis forks slow and PostgreSQL latency uneven; both recommend "madvise" or "never".
fn setup_thp(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    if h.write_if_changed(
        &format!("/etc/systemd/system/{THP_UNIT}"),
        0o644,
        thp_unit(),
    )? {
        h.must("systemctl", &["daemon-reload"])?;
    }
    h.must("systemctl", &["enable", "--quiet", THP_UNIT])?;
    h.must("systemctl", &["start", THP_UNIT])?;
    let state = h
        .read_file("/sys/kernel/mm/transparent_hugepage/enabled")
        .ok()
        .and_then(|s| {
            let start = s.find('[')?;
            let end = s[start..].find(']')?;
            Some(s[start..=start + end].to_owned())
        })
        .unwrap_or_else(|| "unknown".to_owned());
    c.log.ok(&format!("transparent huge pages: {state}"))
}

/// Merges `b` into `a`: objects recursively, anything else replaced.
fn merge(a: &mut Value, b: &Value) {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                match a.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => merge(existing, v),
                    _ => {
                        a.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (a, b) => *a = b.clone(),
    }
}

/// Sorts the keys of every object.
fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), sorted(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// The wanted `daemon.json`. Foreign keys are kept. An existing address pool is kept too, because changing it would
/// not move existing networks. The unique local IPv6 pool lets the network "databases" carry IPv6.
pub fn daemon_json(current: &Value, c: &Config) -> Value {
    let mut desired = current.clone();
    merge(
        &mut desired,
        &json!({
            "log-driver": "json-file",
            "log-opts": {"max-size": "20m", "max-file": "5"},
            "live-restore": c.get("DOCKER_LIVE_RESTORE") == "true",
            "default-shm-size": "256M",
            "max-concurrent-downloads": 10,
            "max-concurrent-uploads": 5,
            "builder": {"gc": {"enabled": true, "defaultKeepStorage": "4GB"}},
        }),
    );
    if let Value::Object(m) = &mut desired
        && !m.contains_key("default-address-pools")
    {
        m.insert(
            "default-address-pools".into(),
            json!([
                {"base": c.get("DOCKER_ADDRESS_POOL_BASE"), "size": c.int("DOCKER_ADDRESS_POOL_SIZE")},
                {"base": "fdd0:dd::/48", "size": 64}
            ]),
        );
    }
    sorted(&desired)
}

fn configure_daemon(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    h.create_dir("/etc/docker", 0o755)?;
    let text = h.read_file(DAEMON_JSON).unwrap_or_default();
    let current = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str::<Value>(&text)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| {
                io::Error::other(format!("{DAEMON_JSON} is not valid JSON; fix it first"))
            })?
    };
    let desired = daemon_json(&current, c.config);
    if desired == sorted(&current) {
        return c.log.ok("daemon.json is up to date");
    }
    if !text.trim().is_empty() {
        let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S");
        h.write_file(
            &format!("{DAEMON_JSON}.bak-{stamp}"),
            text.as_bytes(),
            0o644,
        )?;
    }
    let pretty = serde_json::to_string_pretty(&desired).map_err(io::Error::other)?;
    let next = format!("{DAEMON_JSON}.new");
    h.write_file(&next, format!("{pretty}\n").as_bytes(), 0o644)?;
    if !h.succeeds("dockerd", &["--validate", "--config-file", &next]) {
        h.remove_file(&next)?;
        return Err(io::Error::other(
            "the generated daemon.json was rejected by dockerd",
        ));
    }
    h.write_file(DAEMON_JSON, format!("{pretty}\n").as_bytes(), 0o644)?;
    h.remove_file(&next)?;
    if h.succeeds("systemctl", &["is-active", "--quiet", "docker.service"]) {
        h.must("systemctl", &["restart", "docker.service"])?;
    }
    c.log.ok(&format!(
        "daemon.json written (log rotation 20m x 5, live-restore {}, address pool)",
        c.config.get("DOCKER_LIVE_RESTORE")
    ))
}

fn setup_docker(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Docker Engine")?;
    configure_daemon(c)?;
    h.must(
        "systemctl",
        &[
            "enable",
            "--now",
            "--quiet",
            "docker.service",
            "containerd.service",
        ],
    )?;
    check_docker(c)
}

/// Docker Engine 27 or later, with the Compose plugin.
fn check_docker(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    let version = h
        .must("docker", &["version", "--format", "{{.Server.Version}}"])?
        .stdout
        .trim()
        .to_owned();
    let major: u32 = version
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    if major < 27 {
        return Err(io::Error::other(format!(
            "Docker Engine {major} is too old"
        )));
    }
    if !h.succeeds("docker", &["compose", "version"]) {
        return Err(io::Error::other("the Docker Compose plugin is missing"));
    }
    let compose = h
        .run("docker", &["compose", "version", "--short"], None)
        .map(|o| o.stdout.trim().to_owned())
        .unwrap_or_default();
    c.log.ok(&format!("Docker {version}, Compose {compose}"))
}

/// Anonymous pulls from Docker Hub are rate limited per address, which a busy server reaches quickly.
fn setup_registry_login(c: &Ctx) -> io::Result<()> {
    let user = c.config.get("DOCKERHUB_USERNAME");
    let token = c.config.get("DOCKERHUB_TOKEN");
    if user.is_empty() || token.is_empty() {
        return Ok(());
    }
    c.log.step("Docker Hub")?;
    let login = c.host.run(
        "docker",
        &["login", "--username", user, "--password-stdin"],
        Some(format!("{token}\n").as_bytes()),
    );
    if login.is_ok_and(|o| o.ok()) {
        let _ = c.host.set_mode("/root/.docker/config.json", 0o600);
        c.log.ok(&format!("signed in as {user}"))
    } else {
        c.log
            .warn("Docker Hub refused the login; pulls stay anonymous")
    }
}

/// The images of the modules, each pulled by a unit of its own in the background, so the modules find them.
pub fn images(c: &Config) -> Vec<String> {
    let mut out = vec![RESTIC_IMAGE.to_owned(), c.get("REDIS_IMAGE").to_owned()];
    if c.mysql_enabled() {
        out.push(MYSQL_IMAGE.to_owned());
    }
    if c.postgres_enabled() {
        out.push(format!("postgres:{}", c.get("POSTGRES_VERSION")));
    }
    out
}

fn prefetch_images(c: &Ctx) {
    for (i, image) in images(c.config).iter().enumerate() {
        if c.host.succeeds("docker", &["image", "inspect", image]) {
            continue;
        }
        let _ = c.host.run(
            "systemd-run",
            &[
                &format!("--unit=coolify-dbhost-prefetch-{i}"),
                "--collect",
                "--quiet",
                "--no-block",
                "docker",
                "pull",
                "--quiet",
                image,
            ],
            None,
        );
    }
}

/// The fail2ban jail, with coolify-rs's address among the ignored ones.
pub fn fail2ban_jail(c: &Config, client: Option<IpAddr>, ports: &[u16]) -> String {
    let ignore = match client {
        Some(ip) => access::with_ignored(c.get("FAIL2BAN_IGNORE_IPS"), ip),
        None => c.get("FAIL2BAN_IGNORE_IPS").to_owned(),
    };
    let csv: Vec<String> = ports.iter().map(u16::to_string).collect();
    FAIL2BAN
        .replace("@@FAIL2BAN_IGNORE_IPS@@", &ignore)
        .replace("@@SSH_PORTS_CSV@@", &csv.join(","))
}

fn setup_fail2ban(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("fail2ban")?;
    let content = fail2ban_jail(c.config, c.client(), &ssh_ports(c));
    let changed = h.write_if_changed(FAIL2BAN_FILE, 0o644, &content)?;
    h.must("systemctl", &["enable", "--quiet", "fail2ban.service"])?;
    if changed || !h.succeeds("systemctl", &["is-active", "--quiet", "fail2ban.service"]) {
        h.must("systemctl", &["restart", "fail2ban.service"])?;
    }
    for _ in 0..15 {
        if h.succeeds("fail2ban-client", &["status", "sshd"]) {
            return c.log.ok("sshd jail is active");
        }
        h.sleep(Duration::from_secs(1));
    }
    Err(io::Error::other("the fail2ban sshd jail did not start"))
}

/// Whether a line of `authorized_keys` is an administrator's key: not a comment, not a forced "echo" command.
pub fn is_admin_key(line: &str) -> bool {
    let l = line.trim();
    !l.is_empty()
        && !l.starts_with('#')
        && !l.contains("command=\"echo ")
        && (l.contains("ssh-ed25519")
            || l.contains("ssh-rsa")
            || l.contains("ecdsa-sha2-")
            || l.contains("sk-"))
}

/// Administrator keys of root and of every sudo user.
fn has_admin_key(h: &dyn Host) -> bool {
    let mut users = vec!["root".to_owned()];
    if let Ok(o) = h.run("getent", &["group", "sudo"], None) {
        users.extend(
            o.stdout
                .trim()
                .split(':')
                .nth(3)
                .unwrap_or_default()
                .split(',')
                .filter(|u| !u.is_empty())
                .map(str::to_owned),
        );
    }
    users.iter().any(|user| {
        let home = h
            .run("getent", &["passwd", user], None)
            .ok()
            .and_then(|o| o.stdout.trim().split(':').nth(5).map(str::to_owned))
            .unwrap_or_default();
        !home.is_empty()
            && h.read_file(&format!("{home}/.ssh/authorized_keys"))
                .is_ok_and(|keys| keys.lines().any(is_admin_key))
    })
}

/// The sshd drop-in, and how password logins end up.
pub fn sshd_config(mode: &str, admin_key: bool) -> (String, &'static str) {
    if mode == "auto" && !admin_key {
        // Without an administrator key these two lines could lock the operator out.
        let kept: Vec<&str> = SSHD_HARDENING
            .lines()
            .filter(|l| {
                !(l.starts_with("PermitRootLogin ") || l.starts_with("PasswordAuthentication "))
            })
            .collect();
        (kept.join("\n"), "unchanged")
    } else {
        (SSHD_HARDENING.trim_end().to_owned(), "disabled")
    }
}

fn setup_sshd(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("SSH")?;
    let mode = c.config.get("SSH_HARDENING");
    if mode == "off" {
        return c.log.info("SSH_HARDENING=off: unchanged");
    }
    let admin = has_admin_key(h);
    let (content, password_login) = sshd_config(mode, admin);
    if mode == "auto" && !admin {
        c.log.warn(
            "no administrator SSH key found: login methods stay unchanged to avoid a lock-out. Add a key and run the server hardening again.",
        )?;
    }
    let wanted = format!("{}\n", content.trim_end_matches('\n'));
    if h.read_file(SSHD_FILE).is_ok_and(|now| now == wanted) {
        h.set_mode(SSHD_FILE, 0o644)?;
        return c.log.ok(&format!(
            "already hardened (password login: {password_login})"
        ));
    }
    let backup = h.read_file(SSHD_FILE).ok();
    let guarded = c.ssh_connection.is_some();
    if guarded {
        lockout::arm(h, c.job, "SSH", &[SSHD_FILE])?;
    }
    h.write_file(SSHD_FILE, wanted.as_bytes(), 0o644)?;
    if !h.succeeds("sshd", &["-t"]) {
        match backup {
            Some(old) => h.write_file(SSHD_FILE, old.as_bytes(), 0o644)?,
            None => h.remove_file(SSHD_FILE)?,
        }
        if guarded {
            lockout::disarm(h)?;
        }
        return Err(io::Error::other(
            "sshd rejected the configuration; it was rolled back",
        ));
    }
    h.must("systemctl", &["reload-or-try-restart", "ssh.service"])?;
    if guarded {
        lockout::applied(h)?;
        lockout::wait(h, c.log)?;
    }
    c.log.ok(&format!(
        "configuration applied (password login: {password_login})"
    ))
}

/// journald keeps a month and at most 1 GB.
fn install_journald(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Journal")?;
    h.create_dir("/etc/systemd/journald.conf.d", 0o755)?;
    if h.write_if_changed(
        "/etc/systemd/journald.conf.d/10-coolify-dbhost.conf",
        0o644,
        JOURNALD,
    )? {
        h.must("systemctl", &["restart", "systemd-journald.service"])?;
    }
    c.log.ok("the journal keeps a month, at most 1 GB")
}

/// The lockout guard refuses settings that would shut coolify-rs out before anything changes.
pub fn check_access(c: &Ctx) -> io::Result<()> {
    match access::lockout_problem(c.config, c.client()) {
        Some(p) => Err(io::Error::new(io::ErrorKind::InvalidInput, p.message)),
        None => Ok(()),
    }
}

/// Installs the tools a shared host lacks, and only those: an install of a package that is there would upgrade it.
fn setup_shared_packages(c: &Ctx) -> io::Result<()> {
    let h = c.host;
    c.log.step("Packages")?;
    if !h.has_tool("docker") {
        return Err(io::Error::other(
            "Docker is missing, although coolify-rs runs in Docker on this server",
        ));
    }
    let missing: Vec<&str> = SHARED_PACKAGES
        .iter()
        .copied()
        .filter(|p| !installed(h, &[p]))
        .collect();
    if missing.is_empty() {
        return c.log.ok("the tools the agent needs are installed");
    }
    wait_for_apt(c)?;
    apt_update(c)?;
    let mut install = vec!["install", "--no-install-recommends"];
    install.extend_from_slice(&missing);
    apt(h, &install)?;
    c.log.ok(&format!(
        "installed {}; nothing else was installed or upgraded",
        missing.join(", ")
    ))
}

/// The module on a shared host (ADR 0021): the agent's directories, its reserved ports, the port guard for its own
/// ports, the Docker Hub login when one is set, and its images. ufw, sshd, fail2ban, kernel parameters, earlyoom,
/// swap, huge pages, the clock, journald, apt, Docker's packages and `daemon.json` stay as they are, and nothing
/// restarts Docker.
pub fn run_shared(c: &Ctx) -> io::Result<bool> {
    setup_shared_packages(c)?;
    publish_runtime(c)?;
    c.log.step("Docker Engine")?;
    check_docker(c)?;
    c.log.step("Reserved ports")?;
    load_reserved_ports(c)?;
    c.log.ok(&format!(
        "{} reserved for the database host",
        reserved_ports(c.config)
            .rsplit(" = ")
            .next()
            .unwrap_or_default()
    ))?;
    // The guard closes the agent's network by its subnets, so the network exists before the guard.
    crate::docker::ensure_network(c.host, c.log)?;
    setup_container_guard(c)?;
    setup_registry_login(c)?;
    prefetch_images(c);
    // `/data` holds coolify-rs's own data as well: it keeps its mode.
    if !c.host.exists(DATA_DIR) {
        c.host.create_dir(DATA_DIR, 0o711)?;
    }
    c.log.step("Result")?;
    c.log.ok(
        "ready beside coolify-rs; SSH, the firewall, Docker's settings, kernel parameters and package updates are unchanged",
    )?;
    Ok(true)
}

/// The module. Returns `true` when it completed.
pub fn run(c: &Ctx) -> io::Result<bool> {
    if c.config.shared() {
        return run_shared(c);
    }
    check_access(c)?;
    setup_packages(c)?;
    publish_runtime(c)?;
    setup_time(c)?;
    setup_unattended_upgrades(c)?;
    // Before the kernel parameters: apport would set its own core pattern again when it started later.
    disable_telemetry(c)?;
    setup_sysctl(c)?;
    setup_swap(c)?;
    // The firewall is active before the first container can publish a port.
    setup_ufw(c)?;
    setup_container_guard(c)?;
    setup_memory_protection(c)?;
    setup_thp(c)?;
    setup_docker(c)?;
    setup_registry_login(c)?;
    prefetch_images(c);
    firewall::apply(c.host, c.log, c.config)?;
    firewall::status(c.host, c.log, c.config)?;
    setup_fail2ban(c)?;
    setup_sshd(c)?;
    install_journald(c)?;
    c.host.create_dir(DATA_DIR, 0o711)?;
    c.host.remove_file(&lockout::rolled_back_path())?;
    c.log.step("Result")?;
    c.log.ok("host hardening complete")?;
    if c.host.exists("/var/run/reboot-required") {
        c.log
            .warn("a kernel update needs a reboot: do it before the databases hold data")?;
    }
    let _ = AGENT;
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

    /// A fresh Ubuntu 24.04 that answers like the lab VM.
    fn server() -> Fake {
        let h = Fake::default();
        h.file(
            "/etc/default/ufw",
            "IPV6=no\nDEFAULT_INPUT_POLICY=\"DROP\"\n",
        );
        h.file("/etc/default/apport", "# set this to 0\nenabled=1\n");
        h.file(
            "/root/.ssh/authorized_keys",
            "ssh-ed25519 AAAAC3Nza coolify\n",
        );
        h.file(
            "/sys/kernel/mm/transparent_hugepage/enabled",
            "always [madvise] never\n",
        );
        h.answer("dpkg-query", 0, "install ok installed")
            .answer("find /var/lib/coolify-dbhost/apt-upgrade", 0, "/var/lib/coolify-dbhost/apt-upgrade\n")
            .answer("timedatectl show", 0, "UTC\n")
            .answer("chronyc -n tracking", 0, "Reference ID    : A9FEA97B\nLeap status     : Normal\n")
            .answer("systemctl is-active --quiet apt-daily", 3, "")
            .answer("swapon --show", 0, "")
            .answer("df -BM --output=avail /", 0, " Avail\n140000M\n")
            .answer("sshd -T", 0, "port 22\naddressfamily any\n")
            .answer("systemctl show ssh.socket", 0, "[::]:22\n")
            .answer("ufw status", 0, "Status: inactive\n")
            .answer("ufw show added", 0, "Added user rules (see 'ufw status' for running firewall):\nufw allow 22/tcp comment 'SSH'\n")
            .answer("iptables -w 30 -D DOCKER-USER", 1, "")
            .answer("iptables -w 30 -S DOCKER-USER", 0, "-N DOCKER-USER\n-A DOCKER-USER -j DB-GUARD\n")
            .answer("docker version --format", 0, "28.5.1\n")
            .answer("docker compose version --short", 0, "2.40.0\n")
            .answer("docker image inspect", 1, "")
            .answer("systemctl list-unit-files --no-legend motd-news.timer", 0, "motd-news.timer enabled enabled\n")
            .answer("systemctl list-unit-files", 0, "")
            .answer("getent group sudo", 0, "sudo:x:27:\n")
            .answer("getent passwd root", 0, "root:x:0:0:root:/root:/bin/bash\n");
        h
    }

    fn harden(h: &Fake, env: &str, ssh: Option<&str>) -> (io::Result<bool>, Lines) {
        let cfg = config(env);
        let log = Lines::default();
        let r = run(&Ctx {
            host: h,
            log: &log,
            config: &cfg,
            ssh_connection: ssh,
            job: "job-1",
        });
        (r, log)
    }

    #[test]
    fn a_shared_host_sets_up_only_what_the_agent_needs() {
        let h = server();
        h.answer("dpkg-query -W -f=${Status} iptables", 1, "");
        h.dirs.lock().unwrap().insert(DATA_DIR.to_owned(), 0o755);
        let (r, log) = harden(
            &h,
            "HOST_PLACEMENT=shared\n",
            Some("10.0.1.5 41000 10.0.1.1 22"),
        );
        assert!(r.unwrap(), "{}", log.text());
        assert!(h.ran("apt-get -y -qq"), "the missing tool is installed");
        assert!(
            h.ran("docker network inspect databases"),
            "the network exists before the guard closes it"
        );
        let installs: Vec<String> = h
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains(" install "))
            .cloned()
            .collect();
        assert_eq!(installs.len(), 1, "{installs:?}");
        assert!(
            installs[0].ends_with("install --no-install-recommends iptables"),
            "{installs:?}"
        );
        for untouched in [
            "apt-get -y -qq -o DPkg::Lock::Timeout=600 -o Dpkg::Use-Pty=0 -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold upgrade",
            "ufw",
            "timedatectl set-timezone",
            "systemctl restart docker",
            "systemctl restart earlyoom",
            "systemctl enable --now --quiet unattended-upgrades",
            "sysctl --quiet --load /etc/sysctl.d/99-coolify-dbhost.conf",
            "dockerd --validate",
            "sshd -t",
            "fail2ban-client",
            "swapon",
            "systemctl restart systemd-journald",
        ] {
            assert!(!h.ran(untouched), "{untouched}");
        }
        for file in [
            DAEMON_JSON,
            SSHD_FILE,
            FAIL2BAN_FILE,
            "/etc/sysctl.d/99-coolify-dbhost.conf",
            "/etc/apt/apt.conf.d/90-coolify-dbhost",
            "/etc/default/earlyoom",
        ] {
            assert!(h.content(file).is_none(), "{file}");
        }
        assert!(h.ran("sysctl --quiet --load /etc/sysctl.d/98-coolify-dbhost-ports.conf"));
        assert!(h.ran("systemctl start coolify-dbhost-firewall.service"));
        let drop_in = h.content(DOCKER_DROP_IN_PATH).unwrap();
        assert!(drop_in.contains("Wants=coolify-dbhost-firewall.service"));
        assert!(!drop_in.contains("Requires="));
        assert!(drop_in.contains(
            "ExecStartPost=-/usr/local/lib/coolify-dbhost/coolify-dbhost firewall apply"
        ));
        assert_eq!(
            h.dirs.lock().unwrap().get(DATA_DIR),
            Some(&0o755),
            "/data keeps its mode"
        );
        assert!(log.has(Level::Ok, "ready beside coolify-rs"));
    }

    #[test]
    fn hardens_a_fresh_server_in_order() {
        let h = server();
        let (r, log) = harden(&h, "", None);
        assert!(r.unwrap(), "{}", log.text());
        let order = [
            "timedatectl show",
            "systemctl enable --now --quiet unattended-upgrades.service",
            "systemctl mask --quiet motd-news.timer",
            "sysctl --quiet --load /etc/sysctl.d/99-coolify-dbhost.conf",
            "ufw --force enable",
            "systemctl start coolify-dbhost-firewall.service",
            "systemctl restart earlyoom.service",
            "systemctl start coolify-dbhost-thp.service",
            "dockerd --validate",
            "fail2ban-client status sshd",
            "sshd -t",
            "systemctl reload-or-try-restart ssh.service",
        ];
        let positions: Vec<usize> = order
            .iter()
            .map(|p| h.position(p).unwrap_or_else(|| panic!("{p} did not run")))
            .collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "{positions:?}");
        assert!(log.has(Level::Ok, "host hardening complete"));
        assert_eq!(
            h.content("/etc/default/ufw").unwrap(),
            "IPV6=yes\nDEFAULT_INPUT_POLICY=\"DROP\"\n"
        );
        assert_eq!(
            h.content("/etc/default/apport").unwrap(),
            "# set this to 0\nenabled=0\n"
        );
        assert!(
            h.content(SSHD_FILE)
                .unwrap()
                .contains("PasswordAuthentication no")
        );
        assert_eq!(
            h.content("/etc/sysctl.d/98-coolify-dbhost-ports.conf")
                .unwrap(),
            "# Managed by coolify-dbhost, from host.env.\nnet.ipv4.ip_local_reserved_ports = 25060,25061,26379-26478\n"
        );
        assert!(h.ran("ufw allow 22/tcp comment SSH wanted"));
        assert!(h.ran("ufw --force delete allow 22/tcp"));
        assert_eq!(
            h.content("/var/lib/coolify-dbhost/ufw-ssh").unwrap(),
            "22 from any\n"
        );
        // Without a request from coolify-rs there is no guard to wait for.
        assert!(!h.ran("systemd-run --unit=coolify-dbhost-lockout"));
        assert!(h.ran("systemd-run --unit=coolify-dbhost-prefetch-0 --collect --quiet --no-block docker pull --quiet restic/restic:0.20.0"));
        assert!(
            h.content("/etc/systemd/journald.conf.d/10-coolify-dbhost.conf")
                .is_some()
        );
        assert_eq!(h.dirs.lock().unwrap().get("/data"), Some(&0o711));
    }

    #[test]
    fn a_second_run_restarts_nothing() {
        let h = server();
        harden(&h, "", None).0.unwrap();
        h.answer("ufw status", 0, "Status: active\n");
        h.answer("swapon --show", 0, "/swapfile file 2G 0B -2\n");
        h.answer("systemctl is-active --quiet", 0, "");
        h.answer("systemctl is-enabled", 0, "masked\n");
        h.calls.lock().unwrap().clear();
        let (r, log) = harden(&h, "", None);
        r.unwrap();
        for restart in [
            "systemctl restart",
            "systemctl daemon-reload",
            "systemctl reload-or-try-restart",
            "ufw allow 22/tcp comment SSH wanted",
            "mkswap",
        ] {
            assert!(
                !h.ran(restart),
                "{restart} ran again:\n{}",
                h.calls.lock().unwrap().join("\n")
            );
        }
        assert!(log.has(Level::Ok, "already hardened"));
        assert!(log.has(Level::Ok, "daemon.json is up to date"));
    }

    #[test]
    fn settings_that_shut_coolify_rs_out_are_refused_before_any_change() {
        let h = server();
        let (r, _) = harden(
            &h,
            "SSH_ALLOWED_CIDRS=198.51.100.0/24\n",
            Some("203.0.113.5 50123 192.0.2.10 22"),
        );
        let err = r.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("203.0.113.5"), "{err}");
        assert!(h.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_firewall_change_waits_for_coolify_rs_and_goes_back_without_it() {
        let h = server();
        let (r, log) = harden(&h, "", Some("203.0.113.5 50123 192.0.2.10 22"));
        let err = r.unwrap_err();
        assert!(
            err.to_string()
                .contains("the previous firewall settings are back"),
            "{err}"
        );
        assert!(h.ran("systemd-run --unit=coolify-dbhost-lockout --on-active=120"));
        assert!(h.ran("ufw --force disable"), "ufw was off before");
        assert!(!h.ran("sshd -t"), "nothing after the firewall ran");
        assert!(log.has(Level::Warn, "previous firewall settings are back"));
        assert_eq!(
            h.content("/etc/default/ufw").unwrap(),
            "IPV6=no\nDEFAULT_INPUT_POLICY=\"DROP\"\n"
        );
    }

    #[test]
    fn coolify_rs_is_never_banned_by_fail2ban() {
        let jail = fail2ban_jail(
            &config("FAIL2BAN_IGNORE_IPS=10.0.0.0/8\n"),
            "203.0.113.5".parse().ok(),
            &[22, 2222],
        );
        assert!(
            jail.contains("ignoreip = 127.0.0.1/8 ::1 10.0.0.0/8 203.0.113.5\n"),
            "{jail}"
        );
        assert!(jail.contains("port = 22,2222\n"));
        assert!(jail.starts_with("# Managed by coolify-dbhost.\n"));
    }

    #[test]
    fn daemon_json_keeps_foreign_keys_and_an_existing_pool() {
        let c = config("");
        let fresh = daemon_json(&json!({}), &c);
        assert_eq!(
            serde_json::to_string(&fresh).unwrap(),
            r#"{"builder":{"gc":{"defaultKeepStorage":"4GB","enabled":true}},"default-address-pools":[{"base":"10.200.0.0/16","size":24},{"base":"fdd0:dd::/48","size":64}],"default-shm-size":"256M","live-restore":true,"log-driver":"json-file","log-opts":{"max-file":"5","max-size":"20m"},"max-concurrent-downloads":10,"max-concurrent-uploads":5}"#
        );
        let existing = json!({"default-address-pools": [{"base": "172.80.0.0/16", "size": 24}], "registry-mirrors": ["https://m.example"], "log-opts": {"tag": "x"}});
        let merged = daemon_json(&existing, &c);
        assert_eq!(merged["default-address-pools"][0]["base"], "172.80.0.0/16");
        assert_eq!(merged["registry-mirrors"][0], "https://m.example");
        assert_eq!(merged["log-opts"]["tag"], "x");
        assert_eq!(merged["log-opts"]["max-size"], "20m");
        assert_eq!(daemon_json(&merged, &c), merged, "stable");
    }

    #[test]
    fn sshd_keeps_password_logins_without_an_admin_key() {
        let (full, mode) = sshd_config("auto", true);
        assert!(full.contains("PermitRootLogin prohibit-password") && mode == "disabled");
        let (kept, mode) = sshd_config("auto", false);
        assert!(!kept.contains("PermitRootLogin") && !kept.contains("PasswordAuthentication"));
        assert!(kept.contains("MaxStartups 30:30:100") && mode == "unchanged");
        assert!(is_admin_key("ssh-ed25519 AAAA user@host"));
        assert!(is_admin_key("from=\"10.0.0.1\" ecdsa-sha2-nistp256 AAAA"));
        assert!(!is_admin_key("# ssh-ed25519 AAAA"));
        assert!(!is_admin_key(
            "command=\"echo 'Please login as ubuntu'\" ssh-rsa AAAA"
        ));
    }

    #[test]
    fn docker_hub_credentials_go_in_on_stdin() {
        let h = server();
        harden(
            &h,
            "DOCKERHUB_USERNAME=team\nDOCKERHUB_TOKEN=dckr_pat_secret\n",
            None,
        )
        .0
        .unwrap();
        assert!(h.ran("docker login --username team --password-stdin"));
        assert!(
            !h.calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.contains("dckr_pat_secret"))
        );
        assert_eq!(h.stdin_of("docker login").unwrap(), "dckr_pat_secret\n");
    }
}
