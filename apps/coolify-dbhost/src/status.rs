//! `coolify-dbhost status`: the host at a glance, for an operator on the server. The parts this module reads are the
//! containers, the timers, the server certificates and the restarts that wait. `main.rs` adds the firewall, the
//! projects, the restorable period, the newest backups and the health checks through their own commands. It changes
//! nothing.

use coolify_dbhost::redis::REDIS_HOME;

use crate::host::Host;
use crate::{mysql, ops, postgresql, redis, remove};

/// The label of the containers the agent builds or renders itself; MySQL and PostgreSQL are known by their names.
pub const MANAGED_LABEL: &str = "coolify-dbhost.managed";

/// The host's containers, running or not, as a table: MySQL, PostgreSQL and every container with the agent's label.
/// Or why they could not be listed.
pub fn containers(h: &dyn Host) -> String {
    let format = format!(
        "{{{{.Names}}}}\t{{{{.Status}}}}\t{{{{.Image}}}}\t{{{{.Label \"{MANAGED_LABEL}\"}}}}"
    );
    let out = match h.run("docker", &["ps", "--all", "--format", &format], None) {
        Ok(o) if o.ok() => o.stdout,
        Ok(o) => return format!("docker ps failed: {}", o.reason()),
        Err(e) => return format!("docker ps failed: {e}"),
    };
    let rows: Vec<[&str; 3]> = out
        .lines()
        .filter_map(|line| {
            let mut f = line.split('\t');
            let (name, status, image) = (f.next()?, f.next()?, f.next()?);
            let managed = f.next() == Some("true")
                || [mysql::CONTAINER, postgresql::CONTAINER].contains(&name);
            managed.then_some([name, status, image])
        })
        .collect();
    if rows.is_empty() {
        return "no containers of the database host".to_owned();
    }
    let name_w = rows.iter().map(|r| r[0].len()).max().unwrap_or(0).max(5);
    let status_w = rows.iter().map(|r| r[1].len()).max().unwrap_or(0).max(6);
    std::iter::once(["NAMES", "STATUS", "IMAGE"])
        .chain(rows)
        .map(|[n, st, img]| format!("{n:<name_w$}   {st:<status_w$}   {img}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// One line for each timer of the host that is enabled: whether it runs, when it is due and how its service ended last.
pub fn timers(h: &dyn Host) -> Vec<String> {
    remove::timers()
        .iter()
        .filter(|timer| h.succeeds("systemctl", &["is-enabled", "--quiet", timer]))
        .map(|timer| {
            let unit = timer.trim_end_matches(".timer");
            let active = h
                .output("systemctl", &["is-active", timer])
                .map(|(_, out)| out.trim().to_owned())
                .unwrap_or_default();
            let next = show(h, timer, "NextElapseUSecRealtime");
            let result = show(h, &format!("{unit}.service"), "Result");
            format!(
                "{unit:<30} {:<9} next: {:<30} last result: {}",
                or(&active, "unknown"),
                or(&next, "none"),
                or(&result, "unknown"),
            )
        })
        .collect()
}

/// One line for each server certificate: its file and when it ends.
pub fn certificates(h: &dyn Host) -> Vec<String> {
    let mut certs = vec![
        format!("{}/tls/server/server-cert.pem", mysql::HOME),
        format!("{}/tls/server-cert.pem", postgresql::HOME),
    ];
    certs.extend(
        redis::names(h)
            .iter()
            .map(|n| format!("{REDIS_HOME}/{n}/tls/server-cert.pem")),
    );
    certs
        .iter()
        .filter(|cert| h.read_file(cert).is_ok_and(|t| !t.is_empty()))
        .map(|cert| {
            let end = h
                .output("openssl", &["x509", "-in", cert, "-noout", "-enddate"])
                .ok()
                .and_then(|(code, out)| {
                    (code == Some(0)).then(|| out.trim().trim_start_matches("notAfter=").to_owned())
                })
                .unwrap_or_else(|| "unreadable".to_owned());
            format!("{cert}: until {end}")
        })
        .collect()
}

/// A warning for each configuration change that waits for the maintenance window.
pub fn restarts(h: &dyn Host) -> Vec<String> {
    ops::waiting_restarts(h)
        .iter()
        .filter_map(|r| r["title"].as_str())
        .map(|title| {
            format!("{title}: a configuration change is pending until the next maintenance window")
        })
        .collect()
}

fn show(h: &dyn Host, unit: &str, property: &str) -> String {
    h.output("systemctl", &["show", unit, "-p", property, "--value"])
        .map(|(_, out)| out.trim().to_owned())
        .unwrap_or_default()
}

fn or<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Fake;

    #[test]
    fn the_containers_are_the_engines_and_the_labelled_ones() {
        let h = Fake::default();
        h.answer(
            "docker ps --all --format",
            0,
            "managed-mysql\tUp 2 hours (healthy)\tmysql:8.4\t\nredis-shop\tExited (0)\tredis:8-alpine\ttrue\nmy-app\tUp\tnginx\t\n",
        );
        let table = containers(&h);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 3, "{table}");
        assert!(lines[0].starts_with("NAMES "));
        assert!(
            lines[1].starts_with("managed-mysql ") && lines[1].ends_with("mysql:8.4"),
            "{table}"
        );
        assert!(
            lines[2].starts_with("redis-shop ") && lines[2].contains("Exited (0)"),
            "{table}"
        );
        assert!(!table.contains("my-app"));
        let failing = Fake::default();
        failing.fail("docker ps", "Cannot connect to the Docker daemon");
        assert!(containers(&failing).starts_with("docker ps failed"));
    }

    #[test]
    fn only_enabled_timers_are_listed_with_their_next_run_and_last_result() {
        let h = Fake::default();
        h.answer(
            "systemctl is-enabled --quiet coolify-dbhost-backup.timer",
            0,
            "",
        )
        .answer("systemctl is-enabled --quiet", 1, "")
        .answer(
            "systemctl is-active coolify-dbhost-backup.timer",
            0,
            "active\n",
        )
        .answer(
            "systemctl show coolify-dbhost-backup.timer -p NextElapseUSecRealtime",
            0,
            "Thu 2026-12-03 03:30:00 UTC\n",
        )
        .answer(
            "systemctl show coolify-dbhost-backup.service -p Result",
            0,
            "success\n",
        );
        let lines = timers(&h);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("coolify-dbhost-backup "),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("active"));
        assert!(lines[0].contains("next: Thu 2026-12-03 03:30:00 UTC"));
        assert!(lines[0].ends_with("last result: success"));
    }

    #[test]
    fn certificates_show_their_end_and_missing_ones_are_left_out() {
        let h = Fake::default();
        h.file("/data/managed-mysql/tls/server/server-cert.pem", "PEM")
            .answer("find", 0, "")
            .answer(
                "openssl x509 -in /data/managed-mysql/tls/server/server-cert.pem",
                0,
                "notAfter=Mar  3 06:00:00 2027 GMT\n",
            );
        assert_eq!(
            certificates(&h),
            ["/data/managed-mysql/tls/server/server-cert.pem: until Mar  3 06:00:00 2027 GMT"]
        );
    }

    #[test]
    fn waiting_restarts_are_warnings() {
        let h = Fake::default();
        h.answer("find", 0, "");
        assert!(restarts(&h).is_empty());
        h.file(&postgresql::restart_flag(), "");
        assert_eq!(
            restarts(&h),
            ["PostgreSQL: a configuration change is pending until the next maintenance window"]
        );
    }
}
