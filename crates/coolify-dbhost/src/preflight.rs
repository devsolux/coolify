//! Module 00, the platform part: `check_os`, `check_resources` and `check_commands` of the deployer's
//! `scripts/00-preflight-check.sh`, with the same thresholds and messages.
//!
//! The agent gathers the [`Facts`]; [`evaluate`] decides. The checks of the configuration, ports, DNS, the
//! clock and the S3 bucket need a configuration, and come with it.

use crate::jobs::Level;

/// The tools `check_commands` requires.
pub const TOOLS: &[&str] = &[
    "curl",
    "openssl",
    "awk",
    "sed",
    "grep",
    "ss",
    "getent",
    "systemctl",
    "flock",
];

/// Virtualisations that share the host's kernel: no sysctl, swap or iptables of their own.
const SHARED_KERNEL: &[&str] = &["openvz", "lxc", "lxc-libvirt", "docker", "podman"];

/// What the agent reads from the server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// `ID` of `/etc/os-release`.
    pub os_id: String,
    /// `VERSION_ID` of `/etc/os-release`.
    pub os_version: String,
    /// `uname -m`.
    pub arch: String,
    /// The command name of PID 1.
    pub pid1: String,
    /// `systemd-detect-virt`, empty when it found none or failed.
    pub virt: String,
    /// `MemTotal` in MB.
    pub ram_mb: u64,
    /// `nproc`.
    pub cpus: u64,
    /// The size of `/` in GB (`df -BG`).
    pub disk_gb: u64,
    /// Free space on `/` in GB.
    pub free_gb: u64,
    /// The [`TOOLS`] that are not on `PATH`, in their order.
    pub missing_tools: Vec<String>,
}

/// One result line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The `log_step` it belongs to.
    pub step: &'static str,
    /// `Ok`, `Warn` or `Error`.
    pub level: Level,
    pub msg: String,
}

pub const STEP_OS: &str = "Operating system";
pub const STEP_RESOURCES: &str = "System resources";
pub const STEP_TOOLS: &str = "Required tools";

/// The findings, in the deployer's order.
pub fn evaluate(f: &Facts) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut push = |step, level, msg: String| out.push(Finding { step, level, msg });

    if f.os_id == "ubuntu" && f.os_version == "24.04" {
        push(STEP_OS, Level::Ok, "Ubuntu 24.04 LTS".into());
    } else {
        push(
            STEP_OS,
            Level::Error,
            format!(
                "Ubuntu 24.04 LTS is required, found {} {}",
                f.os_id, f.os_version
            ),
        );
    }
    match f.arch.as_str() {
        "x86_64" | "aarch64" => push(STEP_OS, Level::Ok, format!("architecture {}", f.arch)),
        other => push(
            STEP_OS,
            Level::Error,
            format!("unsupported architecture {other}"),
        ),
    }
    if f.pid1 == "systemd" {
        push(STEP_OS, Level::Ok, "systemd is PID 1".into());
    } else {
        push(STEP_OS, Level::Error, "systemd must be PID 1".into());
    }
    if SHARED_KERNEL.contains(&f.virt.as_str()) {
        push(
            STEP_OS,
            Level::Error,
            format!(
                "virtualisation '{}' shares the host kernel; a KVM VPS is required for sysctl, swap and iptables",
                f.virt
            ),
        );
    } else {
        let virt = if f.virt.is_empty() { "none" } else { &f.virt };
        push(STEP_OS, Level::Ok, format!("virtualisation: {virt}"));
    }

    // A "4 GB" server reports slightly less because the kernel reserves memory.
    if f.ram_mb < 3700 {
        push(
            STEP_RESOURCES,
            Level::Warn,
            format!("RAM {} MB is below 4 GB", f.ram_mb),
        );
    } else {
        push(STEP_RESOURCES, Level::Ok, format!("RAM {} MB", f.ram_mb));
    }
    if f.cpus < 2 {
        push(
            STEP_RESOURCES,
            Level::Warn,
            format!("{} vCPU is below 2", f.cpus),
        );
    } else {
        push(STEP_RESOURCES, Level::Ok, format!("{} vCPU", f.cpus));
    }
    if f.disk_gb < 39 {
        push(
            STEP_RESOURCES,
            Level::Warn,
            format!("root disk {} GB is below 40 GB", f.disk_gb),
        );
    } else {
        push(
            STEP_RESOURCES,
            Level::Ok,
            format!("root disk {} GB", f.disk_gb),
        );
    }
    if f.free_gb < 10 {
        push(
            STEP_RESOURCES,
            Level::Error,
            format!(
                "only {} GB free on /; at least 10 GB are needed for the images and the first data",
                f.free_gb
            ),
        );
    } else {
        push(STEP_RESOURCES, Level::Ok, format!("{} GB free", f.free_gb));
    }

    if f.missing_tools.is_empty() {
        push(STEP_TOOLS, Level::Ok, "all present".into());
    } else {
        push(
            STEP_TOOLS,
            Level::Error,
            format!(
                "missing tools: {} (install the packages curl, openssl, iproute2 and util-linux)",
                f.missing_tools.join(" ")
            ),
        );
    }
    out
}

/// How many findings failed, and how many warned.
pub fn count(findings: &[Finding]) -> (usize, usize) {
    let failures = findings.iter().filter(|f| f.level == Level::Error).count();
    let warnings = findings.iter().filter(|f| f.level == Level::Warn).count();
    (failures, warnings)
}

/// The closing line: the deployer's `die` after the platform checks, or what the next step is.
pub fn result(findings: &[Finding]) -> (Level, String) {
    match count(findings) {
        (0, warnings) => (
            Level::Ok,
            format!(
                "the server meets the requirements with {warnings} warning(s); the configuration is checked when it is set"
            ),
        ),
        (failures, _) => (
            Level::Error,
            format!("{failures} check(s) failed; nothing was changed"),
        ),
    }
}

/// A value of `/etc/os-release`, as `. /etc/os-release && printf '%s' "$KEY"` reads it: the last assignment
/// wins, and one level of single or double quotes is removed.
pub fn os_release_value(text: &str, key: &str) -> String {
    let mut value = String::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix(key) else {
            continue;
        };
        let Some(raw) = rest.strip_prefix('=') else {
            continue;
        };
        let raw = raw.trim();
        value = if raw.len() >= 2
            && ((raw.starts_with('"') && raw.ends_with('"'))
                || (raw.starts_with('\'') && raw.ends_with('\'')))
        {
            raw[1..raw.len() - 1].to_owned()
        } else {
            raw.to_owned()
        };
    }
    value
}

/// `MemTotal` of `/proc/meminfo` in MB, as `awk '{ printf "%d", $2 / 1024 }'` computes it.
pub fn meminfo_mb(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|kb| kb.parse::<u64>().ok())
        .map(|kb| kb / 1024)
}

/// The number of `df -BG --output=<field> /`: the last line, digits only (`tail -n 1 | tr -dc '0-9'`).
pub fn df_gb(output: &str) -> Option<u64> {
    let digits: String = output
        .lines()
        .last()?
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cloud8() -> Facts {
        Facts {
            os_id: "ubuntu".into(),
            os_version: "24.04".into(),
            arch: "x86_64".into(),
            pid1: "systemd".into(),
            virt: "kvm".into(),
            ram_mb: 7923,
            cpus: 4,
            disk_gb: 150,
            free_gb: 140,
            missing_tools: vec![],
        }
    }

    fn messages(f: &Facts) -> Vec<String> {
        evaluate(f)
            .into_iter()
            .map(|x| format!("{} {}", x.level.label(), x.msg))
            .collect()
    }

    #[test]
    fn a_cloud_8_passes_every_check() {
        assert_eq!(
            messages(&cloud8()),
            [
                "OK Ubuntu 24.04 LTS",
                "OK architecture x86_64",
                "OK systemd is PID 1",
                "OK virtualisation: kvm",
                "OK RAM 7923 MB",
                "OK 4 vCPU",
                "OK root disk 150 GB",
                "OK 140 GB free",
                "OK all present",
            ]
        );
        let findings = evaluate(&cloud8());
        assert_eq!(count(&findings), (0, 0));
        assert_eq!(result(&findings).0, Level::Ok);
    }

    #[test]
    fn failures_and_warnings_use_the_deployers_words() {
        let f = Facts {
            os_id: "debian".into(),
            os_version: "12".into(),
            arch: "riscv64".into(),
            pid1: "sh".into(),
            virt: "docker".into(),
            ram_mb: 1900,
            cpus: 1,
            disk_gb: 20,
            free_gb: 8,
            missing_tools: vec!["ss".into(), "flock".into()],
        };
        assert_eq!(
            messages(&f),
            [
                "ERROR Ubuntu 24.04 LTS is required, found debian 12",
                "ERROR unsupported architecture riscv64",
                "ERROR systemd must be PID 1",
                "ERROR virtualisation 'docker' shares the host kernel; a KVM VPS is required for sysctl, swap and iptables",
                "WARN RAM 1900 MB is below 4 GB",
                "WARN 1 vCPU is below 2",
                "WARN root disk 20 GB is below 40 GB",
                "ERROR only 8 GB free on /; at least 10 GB are needed for the images and the first data",
                "ERROR missing tools: ss flock (install the packages curl, openssl, iproute2 and util-linux)",
            ]
        );
        let findings = evaluate(&f);
        assert_eq!(count(&findings), (6, 3));
        assert_eq!(
            result(&findings),
            (
                Level::Error,
                "6 check(s) failed; nothing was changed".into()
            )
        );
    }

    #[test]
    fn thresholds_are_the_deployers() {
        let mut f = cloud8();
        (f.ram_mb, f.cpus, f.disk_gb, f.free_gb) = (3700, 2, 39, 10);
        assert_eq!(count(&evaluate(&f)), (0, 0));
        f.virt = String::new();
        assert!(messages(&f).contains(&"OK virtualisation: none".to_owned()));
    }

    #[test]
    fn reads_os_release_meminfo_and_df() {
        let os = "NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nID=ubuntu\nID_LIKE=debian\n";
        assert_eq!(os_release_value(os, "ID"), "ubuntu");
        assert_eq!(os_release_value(os, "VERSION_ID"), "24.04");
        assert_eq!(os_release_value(os, "PRETTY"), "");
        assert_eq!(
            meminfo_mb("MemTotal:        8113432 kB\nMemFree: 1 kB\n"),
            Some(7923)
        );
        assert_eq!(meminfo_mb("nothing"), None);
        assert_eq!(df_gb(" 1B-blocks\n     150G\n"), Some(150));
        assert_eq!(df_gb("Avail\n"), None);
    }
}
