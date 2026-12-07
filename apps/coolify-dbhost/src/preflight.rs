//! The platform part of the server check, on the server: gathers the facts about the operating system, the resources
//! and the commands, and writes the findings of [`coolify_dbhost::preflight::evaluate`].

use std::io;

use coolify_dbhost::config::Config;
use coolify_dbhost::jobs::Level;
use coolify_dbhost::preflight::{
    Facts, TOOLS, count, df_gb, evaluate, meminfo_mb, os_release_value, result,
};

use crate::host::Host;
use crate::log::Sink;

pub const COMPONENT: &str = "preflight";

/// The facts of the server. A value that cannot be read stays empty or 0, and the check
/// that needs it fails or warns.
pub fn facts(host: &dyn Host) -> Facts {
    let os = host.read_file("/etc/os-release").unwrap_or_default();
    let first = |program: &str, args: &[&str]| {
        host.output(program, args)
            .map(|(_, out)| out.trim().to_owned())
            .unwrap_or_default()
    };
    Facts {
        os_id: os_release_value(&os, "ID"),
        os_version: os_release_value(&os, "VERSION_ID"),
        arch: first("uname", &["-m"]),
        pid1: host
            .read_file("/proc/1/comm")
            .map(|s| s.trim().to_owned())
            .unwrap_or_default(),
        // Prints "none" and exits 1 on bare metal; whatever it printed is kept.
        virt: first("systemd-detect-virt", &[]),
        ram_mb: host
            .read_file("/proc/meminfo")
            .ok()
            .and_then(|m| meminfo_mb(&m))
            .unwrap_or(0),
        cpus: first("nproc", &[]).parse().unwrap_or(0),
        disk_gb: df_gb(&first("df", &["-BG", "--output=size", "/"])).unwrap_or(0),
        free_gb: df_gb(&first("df", &["-BG", "--output=avail", "/"])).unwrap_or(0),
        missing_tools: TOOLS
            .iter()
            .filter(|t| !host.has_tool(t))
            .map(|t| (*t).to_owned())
            .collect(),
    }
}

/// Runs the checks; `true` when none failed. With a configuration, the configuration, ports, DNS, clock and S3 are
/// checked too, once the server itself passed.
pub fn run(host: &dyn Host, log: &dyn Sink, config: Option<&Config>) -> io::Result<bool> {
    let mut findings = evaluate(&facts(host));
    let server_failed = count(&findings).0 > 0;
    if let (Some(c), false) = (config, server_failed) {
        findings.extend(crate::checks::all(host, c)?);
    }
    let mut step = "";
    for f in &findings {
        if f.step != step {
            log.step(f.step)?;
            step = f.step;
        }
        log.line(f.level, &f.msg)?;
    }
    let (level, msg) = match (config, server_failed) {
        (Some(_), false) => match count(&findings) {
            (0, warnings) => (
                Level::Ok,
                format!("preflight passed with {warnings} warning(s)"),
            ),
            (failures, warnings) => (
                Level::Error,
                format!(
                    "{failures} check(s) failed, {warnings} warning(s); the system was not changed"
                ),
            ),
        },
        _ => result(&findings),
    };
    if level == Level::Error {
        log.error(&msg)?;
        return Ok(false);
    }
    log.step("Result")?;
    log.line(level, &msg)?;
    Ok(true)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub use crate::testing::Fake as FakeHost;

    pub fn cloud8() -> FakeHost {
        let h = FakeHost::default();
        h.file("/etc/os-release", "ID=ubuntu\nVERSION_ID=\"24.04\"\n")
            .file("/proc/1/comm", "systemd\n")
            .file("/proc/meminfo", "MemTotal:        8113432 kB\n");
        for (cmd, out) in [
            ("uname -m", "x86_64\n"),
            ("systemd-detect-virt", "kvm\n"),
            ("nproc", "4\n"),
            ("df -BG --output=size /", " 1G-blocks\n     150G\n"),
            ("df -BG --output=avail /", " Avail\n  140G\n"),
        ] {
            h.answer(cmd, 0, out);
        }
        h
    }

    #[test]
    fn reads_a_cloud_8() {
        let f = facts(&cloud8());
        assert_eq!(
            (
                f.os_id.as_str(),
                f.os_version.as_str(),
                f.arch.as_str(),
                f.virt.as_str()
            ),
            ("ubuntu", "24.04", "x86_64", "kvm")
        );
        assert_eq!(
            (f.ram_mb, f.cpus, f.disk_gb, f.free_gb),
            (7923, 4, 150, 140)
        );
        assert!(f.missing_tools.is_empty());
    }

    #[test]
    fn a_server_it_cannot_read_fails_instead_of_passing() {
        let f = facts(&FakeHost::default());
        let (failures, _) = coolify_dbhost::preflight::count(&evaluate(&f));
        assert!(failures >= 4, "{failures}");
    }
}
