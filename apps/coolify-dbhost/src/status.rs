//! `coolify-dbhost status`: the host at a glance, for an operator on the server. The parts this module reads are the
//! containers, the timers, the server certificates and the restarts that wait. `main.rs` adds the firewall, the
//! projects, the restorable period, the newest backups and the health checks through their own commands. It changes
//! nothing.

use coolify_dbhost::config::Config;
use coolify_dbhost::redis::REDIS_HOME;
use serde_json::{Value, json};

use crate::host::Host;
use crate::{docker, mysql, ops, postgresql, redis, remove};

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

/// The host's containers for the Overview: MySQL, PostgreSQL and every container with the agent's label, by name.
/// Each has its name, Docker's state (`running`, `exited`, …), Docker's status line and its image. `None` when Docker
/// could not list them.
pub fn container_list(h: &dyn Host) -> Option<Value> {
    let format = format!(
        "{{{{.Names}}}}\t{{{{.State}}}}\t{{{{.Status}}}}\t{{{{.Image}}}}\t{{{{.Label \"{MANAGED_LABEL}\"}}}}"
    );
    let out = h
        .run("docker", &["ps", "--all", "--format", &format], None)
        .ok()
        .filter(|o| o.ok())?;
    let mut rows: Vec<Value> = out
        .stdout
        .lines()
        .filter_map(|line| {
            let mut f = line.split('\t');
            let (name, state, status, image) = (f.next()?, f.next()?, f.next()?, f.next()?);
            let managed = f.next() == Some("true")
                || [mysql::CONTAINER, postgresql::CONTAINER].contains(&name);
            managed.then(|| {
                json!({"name": name, "state": state, "status": status, "image": image,
                       "health": container_health(state, status)})
            })
        })
        .collect();
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Some(Value::Array(rows))
}

/// The health check's verdict on a running container, from Docker's status line ("Up 2 hours (healthy)"):
/// `healthy`, `unhealthy` or `starting`; `None` when it is not running or has no health check.
fn container_health(state: &str, status: &str) -> Option<&'static str> {
    if state != "running" {
        return None;
    }
    if status.ends_with("(unhealthy)") {
        Some("unhealthy")
    } else if status.ends_with("(health: starting)") {
        Some("starting")
    } else if status.ends_with("(healthy)") {
        Some("healthy")
    } else {
        None
    }
}

/// The host's timers for the Overview, in one call to systemd: whether each is enabled and active, when it fires
/// next and fired last (Unix seconds, 0 for never), and how its service ended last. `null` when systemd did not
/// answer, so the Overview claims nothing about them.
pub fn timer_list(h: &dyn Host) -> Value {
    let timers = remove::timers();
    let services: Vec<String> = timers
        .iter()
        .map(|t| format!("{}.service", t.trim_end_matches(".timer")))
        .collect();
    let mut args = vec![
        "show",
        "--timestamp=unix",
        "-p",
        "Id",
        "-p",
        "UnitFileState",
        "-p",
        "ActiveState",
        "-p",
        "NextElapseUSecRealtime",
        "-p",
        "LastTriggerUSec",
        "-p",
        "Result",
    ];
    args.extend(timers.iter().map(String::as_str));
    args.extend(services.iter().map(String::as_str));
    let text = match h.output("systemctl", &args) {
        Ok((Some(0), out)) => out,
        _ => return Value::Null,
    };
    // `systemctl show` prints one block of `Key=Value` lines per unit, with a blank line between them.
    let units: Vec<std::collections::HashMap<&str, &str>> = text
        .split("\n\n")
        .map(|block| {
            block
                .lines()
                .filter_map(|l| l.split_once('='))
                .collect::<std::collections::HashMap<_, _>>()
        })
        .collect();
    let of = |id: &str| units.iter().find(|u| u.get("Id") == Some(&id));
    let unix = |v: Option<&&str>| -> i64 {
        v.and_then(|v| v.trim().trim_start_matches('@').parse::<i64>().ok())
            .unwrap_or(0)
    };
    timers
        .iter()
        .zip(&services)
        .map(|(timer, service)| {
            let t = of(timer);
            let s = of(service);
            json!({
                "unit": timer.trim_end_matches(".timer"),
                "enabled": t.and_then(|t| t.get("UnitFileState")) == Some(&"enabled"),
                "active": t.and_then(|t| t.get("ActiveState")) == Some(&"active"),
                "next": unix(t.and_then(|t| t.get("NextElapseUSecRealtime"))),
                "last": unix(t.and_then(|t| t.get("LastTriggerUSec"))),
                "result": s.and_then(|s| s.get("Result")).copied().unwrap_or(""),
            })
        })
        .collect()
}

/// The engines for the Overview: for MySQL and PostgreSQL when they are on, the container's health and, while it is
/// healthy, the server's version and its connections against `max_connections`; for Redis, how many there are and
/// how many are healthy. A query gets 10 seconds.
pub fn engine_list(h: &dyn Host, c: &Config, containers: Option<&Value>) -> Value {
    let mut out = Vec::new();
    if c.mysql_enabled() {
        let health = docker::health(h, mysql::CONTAINER);
        let (mut version, mut connections, mut max) = (None, None, None);
        if health == "healthy" {
            let sql = "SELECT VERSION(); SHOW GLOBAL STATUS LIKE 'Threads_connected'; \
                       SHOW GLOBAL VARIABLES LIKE 'max_connections'";
            let args = [
                "10",
                "docker",
                "exec",
                mysql::CONTAINER,
                "mysql",
                "--defaults-extra-file=/run/mysql-clients/monitor.cnf",
                "-N",
                "-B",
                "-e",
                sql,
            ];
            if let Some(o) = h.run("timeout", &args, None).ok().filter(|o| o.ok()) {
                let mut lines = o.stdout.lines();
                version = lines.next().map(|v| v.trim().to_owned());
                for line in lines {
                    let mut f = line.split_whitespace();
                    match (f.next(), f.next().and_then(|v| v.parse::<i64>().ok())) {
                        (Some("Threads_connected"), Some(n)) => connections = Some(n),
                        (Some("max_connections"), Some(n)) => max = Some(n),
                        _ => {}
                    }
                }
            }
        }
        out.push(
            json!({"engine": "mysql", "health": health, "version": version,
                        "connections": connections, "max_connections": max}),
        );
    }
    if c.postgres_enabled() {
        let health = docker::health(h, postgresql::CONTAINER);
        let (mut version, mut connections, mut max) = (None, None, None);
        if health == "healthy" {
            let sql = "SELECT pg_catalog.current_setting('server_version'), \
                       (SELECT pg_catalog.count(*) FROM pg_catalog.pg_stat_activity WHERE backend_type = 'client backend'), \
                       pg_catalog.current_setting('max_connections')";
            let args = [
                "10",
                "docker",
                "exec",
                "-e",
                postgresql::SEARCH_PATH,
                "-u",
                "postgres",
                postgresql::CONTAINER,
                "psql",
                "-X",
                "-q",
                "-A",
                "-t",
                "-F",
                "\t",
                "-v",
                "ON_ERROR_STOP=1",
                "-d",
                "postgres",
                "-c",
                sql,
            ];
            if let Some(o) = h.run("timeout", &args, None).ok().filter(|o| o.ok()) {
                let words: Vec<&str> = o.stdout.trim().split('\t').collect();
                version = words.first().map(|v| v.trim().to_owned());
                connections = words.get(1).and_then(|v| v.trim().parse::<i64>().ok());
                max = words.get(2).and_then(|v| v.trim().parse::<i64>().ok());
            }
        }
        out.push(
            json!({"engine": "postgresql", "health": health, "version": version,
                        "connections": connections, "max_connections": max}),
        );
    }
    let redis: Vec<&Value> = containers
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter(|r| r["name"].as_str().is_some_and(|n| n.starts_with("redis-")))
                .collect()
        })
        .unwrap_or_default();
    if !redis.is_empty() {
        let healthy = redis
            .iter()
            .filter(|r| {
                r["state"] == "running"
                    && r["status"]
                        .as_str()
                        .is_some_and(|s| s.contains("(healthy)"))
            })
            .count();
        out.push(json!({"engine": "redis", "instances": redis.len(), "healthy": healthy}));
    }
    Value::Array(out)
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
    fn the_overview_lists_the_containers_by_name_with_their_state() {
        let h = Fake::default();
        h.answer(
            "docker ps --all --format",
            0,
            "redis-shop\trunning\tUp 3 hours (healthy)\tredis:8-alpine\ttrue\n\
             my-app\trunning\tUp\tnginx\t\n\
             redis-cache\trunning\tUp 5 seconds (health: starting)\tredis:8-alpine\ttrue\n\
             redis-old\texited\tExited (1) 2 minutes ago\tredis:8-alpine\ttrue\n\
             managed-postgresql\trunning\tUp 1 hour (unhealthy)\tcoolify-dbhost/postgresql:18\t\n\
             managed-mysql\trunning\tUp 2 hours (healthy)\tcoolify-dbhost/mysql:8.4\t\n",
        );
        let rows = container_list(&h).unwrap();
        assert_eq!(
            rows,
            json!([
                {"name": "managed-mysql", "state": "running", "status": "Up 2 hours (healthy)", "image": "coolify-dbhost/mysql:8.4", "health": "healthy"},
                {"name": "managed-postgresql", "state": "running", "status": "Up 1 hour (unhealthy)", "image": "coolify-dbhost/postgresql:18", "health": "unhealthy"},
                {"name": "redis-cache", "state": "running", "status": "Up 5 seconds (health: starting)", "image": "redis:8-alpine", "health": "starting"},
                {"name": "redis-old", "state": "exited", "status": "Exited (1) 2 minutes ago", "image": "redis:8-alpine", "health": null},
                {"name": "redis-shop", "state": "running", "status": "Up 3 hours (healthy)", "image": "redis:8-alpine", "health": "healthy"},
            ])
        );
        let failing = Fake::default();
        failing.fail("docker ps", "Cannot connect to the Docker daemon");
        assert_eq!(container_list(&failing), None);
    }

    #[test]
    fn the_overview_reads_every_timer_in_one_call() {
        let h = Fake::default();
        h.answer(
            "systemctl show --timestamp=unix",
            0,
            "Id=coolify-dbhost-backup.timer\nUnitFileState=enabled\nActiveState=active\n\
             NextElapseUSecRealtime=@1764732600\nLastTriggerUSec=@1764646200\nResult=success\n\n\
             Id=coolify-dbhost-backup-verify.timer\nUnitFileState=disabled\nActiveState=inactive\n\
             NextElapseUSecRealtime=\nLastTriggerUSec=n/a\nResult=success\n\n\
             Id=coolify-dbhost-backup.service\nUnitFileState=static\nActiveState=inactive\nResult=exit-code\n",
        );
        let timers = timer_list(&h);
        assert_eq!(h.count("systemctl show"), 1);
        assert_eq!(timers.as_array().unwrap().len(), 4);
        assert_eq!(
            timers[0],
            json!({"unit": "coolify-dbhost-backup", "enabled": true, "active": true,
                   "next": 1_764_732_600, "last": 1_764_646_200, "result": "exit-code"})
        );
        assert_eq!(timers[1]["enabled"], false);
        assert_eq!(timers[1]["next"], 0);
        assert_eq!(timers[1]["last"], 0);
        assert_eq!(timers[2]["result"], "");

        // systemd that does not answer is not a list of timers that are off.
        let failing = Fake::default();
        failing.fail("systemctl show", "Failed to connect to bus");
        assert_eq!(timer_list(&failing), Value::Null);
    }

    #[test]
    fn the_overview_reads_the_engines_versions_and_connections() {
        let h = Fake::default();
        h.answer("docker container inspect -f", 0, "healthy\n")
            .answer(
                "timeout 10 docker exec managed-mysql mysql",
                0,
                "8.4.7\nThreads_connected\t12\nmax_connections\t108\n",
            )
            .answer(
                "timeout 10 docker exec -e PGOPTIONS=-c search_path=pg_catalog,pg_temp -u postgres managed-postgresql psql",
                0,
                "18.1 (Debian 18.1-1.pgdg13+2)\t7\t175\n",
            );
        let config = Config::resolve(
            &coolify_dbhost::config::HostEnv::parse("").unwrap(),
            &coolify_dbhost::config::HostFacts {
                ram_mb: 7923,
                cpus: 4,
                disk_gb: 150,
            },
        );
        let containers = json!([
            {"name": "redis-a", "state": "running", "status": "Up 1 hour (healthy)", "image": "redis"},
            {"name": "redis-b", "state": "exited", "status": "Exited (1)", "image": "redis"},
        ]);
        let engines = engine_list(&h, &config, Some(&containers));
        assert_eq!(
            engines,
            json!([
                {"engine": "mysql", "health": "healthy", "version": "8.4.7", "connections": 12, "max_connections": 108},
                {"engine": "postgresql", "health": "healthy", "version": "18.1 (Debian 18.1-1.pgdg13+2)",
                 "connections": 7, "max_connections": 175},
                {"engine": "redis", "instances": 2, "healthy": 1},
            ])
        );
        // A container that is not healthy is not queried.
        let down = Fake::default();
        down.answer("docker container inspect -f", 0, "stopped\n");
        let engines = engine_list(&down, &config, None);
        assert_eq!(engines[0]["health"], "stopped");
        assert_eq!(engines[0]["version"], Value::Null);
        assert!(!down.ran("timeout"));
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
