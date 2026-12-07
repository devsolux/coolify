//! The monitoring component.
//!
//! The alerts (a test message whenever the receiver changes), a journal with limits, the health checks every 5 minutes
//! and the weekly maintenance window. A failed backup, check or window starts `coolify-dbhost-alert@` for its unit.

use std::io;

use coolify_dbhost::alert::check_url;
use coolify_dbhost::config::Config;
use coolify_dbhost::paths::STATE_DIR;
use sha2::{Digest as _, Sha256};

use crate::host::Host;
use crate::log::Sink;
use crate::{alert, maintenance, watchdog};

pub const COMPONENT: &str = "monitoring";

const ALERT_SERVICE: &str = include_str!("../assets/systemd/coolify-dbhost-alert@.service");
const WATCHDOG_SERVICE: &str = include_str!("../assets/systemd/coolify-dbhost-watchdog.service");
const WATCHDOG_TIMER: &str = include_str!("../assets/systemd/coolify-dbhost-watchdog.timer");
const MAINTENANCE_SERVICE: &str =
    include_str!("../assets/systemd/coolify-dbhost-maintenance.service");
const MAINTENANCE_TIMER: &str = include_str!("../assets/systemd/coolify-dbhost-maintenance.timer");

/// The journal keeps a month, at most 1 GB, and survives a reboot: the health checks read it for OOM kills.
pub const JOURNALD_CONF: &str = "/etc/systemd/journald.conf.d/coolify-dbhost.conf";
const JOURNALD: &str = "[Journal]\nStorage=persistent\nSystemMaxUse=1G\nMaxRetentionSec=1month\n";

/// The fingerprint of the receiver that got the last test message, never the URL itself.
pub fn fingerprint_file() -> String {
    format!("{STATE_DIR}/alert-webhook.sha256")
}

/// The receiver: the URL and the Telegram chat, hashed.
pub fn receiver_fingerprint(c: &Config) -> String {
    let mut h = Sha256::new();
    h.update(c.get("ALERT_WEBHOOK_URL").as_bytes());
    h.update([0]);
    h.update(c.get("ALERT_TELEGRAM_CHAT_ID").as_bytes());
    hex::encode(h.finalize())
}

/// The units, the window at `MAINTENANCE_ONCALENDAR`. Settings checked the expression, so it holds no line break.
pub fn units(c: &Config) -> [(String, String); 5] {
    [
        (
            format!("{}.service", alert::ALERT_UNIT),
            ALERT_SERVICE.to_owned(),
        ),
        (
            format!("{}.service", watchdog::UNIT),
            WATCHDOG_SERVICE.to_owned(),
        ),
        (
            format!("{}.timer", watchdog::UNIT),
            WATCHDOG_TIMER.to_owned(),
        ),
        (
            format!("{}.service", maintenance::UNIT),
            MAINTENANCE_SERVICE.to_owned(),
        ),
        (
            format!("{}.timer", maintenance::UNIT),
            MAINTENANCE_TIMER.replace(
                "@@MAINTENANCE_ONCALENDAR@@",
                c.get("MAINTENANCE_ONCALENDAR"),
            ),
        ),
    ]
}

fn timers() -> [String; 2] {
    [
        format!("{}.timer", watchdog::UNIT),
        format!("{}.timer", maintenance::UNIT),
    ]
}

/// Sets up the monitoring: the alert receiver, the journal limits and the timers.
pub fn run(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<bool> {
    alerts(h, log, c)?;
    journal(h, log)?;
    schedule(h, log, c)?;
    Ok(true)
}

/// A new receiver gets a test message, so a wrong URL shows now and not when a disk is full.
fn alerts(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<()> {
    log.step("Alerts")?;
    let url = c.get("ALERT_WEBHOOK_URL");
    if url.is_empty() {
        let _ = h.remove_file(&fingerprint_file());
        return log.warn("no ALERT_WEBHOOK_URL: alerts are only written to the journal");
    }
    if let Err(why) = check_url(url) {
        log.error(why)?;
        return Err(io::Error::other(
            "ALERT_WEBHOOK_URL is not a webhook this agent sends to",
        ));
    }
    let fingerprint = receiver_fingerprint(c);
    let sent = h
        .read_file(&fingerprint_file())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    if sent == fingerprint {
        return log.ok("the receiver is unchanged");
    }
    if alert::test(h, log, c)? {
        h.create_dir(STATE_DIR, 0o700)?;
        h.write_file(
            &fingerprint_file(),
            format!("{fingerprint}\n").as_bytes(),
            0o600,
        )?;
        log.ok("a test message was sent to the new receiver")
    } else {
        // It is tried again with the next run of this component.
        log.warn("the test message could not be delivered; check ALERT_WEBHOOK_URL")
    }
}

fn journal(h: &dyn Host, log: &dyn Sink) -> io::Result<()> {
    log.step("Journal")?;
    h.create_dir("/etc/systemd/journald.conf.d", 0o755)?;
    if h.write_if_changed(JOURNALD_CONF, 0o644, JOURNALD)? {
        h.must("systemctl", &["restart", "systemd-journald"])?;
    }
    log.ok("kept for a month, at most 1 GB")
}

fn schedule(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<()> {
    log.step("Health checks and maintenance window")?;
    let mut changed = false;
    for (name, text) in units(c) {
        changed |= h.write_if_changed(&format!("/etc/systemd/system/{name}"), 0o644, &text)?;
    }
    if changed {
        h.must("systemctl", &["daemon-reload"])?;
    }
    let timers = timers();
    let mut args = vec!["enable", "--now", "--quiet"];
    args.extend(timers.iter().map(String::as_str));
    h.must("systemctl", &args)?;
    if changed {
        let mut args = vec!["restart"];
        args.extend(timers.iter().map(String::as_str));
        h.must("systemctl", &args)?;
    }
    // The first health checks run now, not in 5 minutes; they report through the alerts, not here.
    let service = format!("{}.service", watchdog::UNIT);
    let _ = h.run("systemctl", &["start", "--no-block", &service], None);
    let next = h
        .run(
            "systemctl",
            &[
                "show",
                &format!("{}.timer", maintenance::UNIT),
                "-p",
                "NextElapseUSecRealtime",
                "--value",
            ],
            None,
        )
        .map(|o| o.stdout.trim().to_owned())
        .unwrap_or_default();
    log.ok(&format!(
        "health checks every 5 minutes; next maintenance window: {next}"
    ))
}

/// Turned off on removal: nothing of the host is checked or changed any more.
pub fn disable(h: &dyn Host, log: &dyn Sink) -> io::Result<()> {
    let timers = timers();
    let mut args = vec!["disable", "--now", "--quiet"];
    args.extend(timers.iter().map(String::as_str));
    let _ = h.run("systemctl", &args, None);
    log.ok("the health checks and the maintenance window are off")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::config::{HostEnv, HostFacts};
    use coolify_dbhost::jobs::Level;

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    #[test]
    fn units_name_the_window_and_alert_on_failure() {
        let u = units(&config(""));
        assert_eq!(u[0].0, "coolify-dbhost-alert@.service");
        assert!(
            u[0].1
                .contains("ExecStart=/usr/local/lib/coolify-dbhost/coolify-dbhost alert unit %i")
        );
        assert!(
            u[4].1.contains("OnCalendar=Sun *-*-* 03:30:00 UTC"),
            "{}",
            u[4].1
        );
        assert!(u[4].1.contains("Persistent=false"));
        assert!(u[3].1.contains("OnFailure=coolify-dbhost-alert@%n.service"));
        assert!(u[2].1.contains("OnUnitActiveSec=5min"));
        assert!(
            !u[1].1.contains("OnFailure"),
            "the health checks alert themselves"
        );
    }

    #[test]
    fn a_new_receiver_gets_one_test_message() {
        let h = Fake::default();
        let log = Lines::default();
        let c = config("ALERT_WEBHOOK_URL=https://alerts.example.com/hook\nALERT_HOST_LABEL=db\n");
        assert!(run(&h, &log, &c).unwrap());
        assert_eq!(h.count("curl"), 1);
        assert!(h.stdin_of("curl").unwrap().contains("test message"));
        assert_eq!(
            h.content(&fingerprint_file()).unwrap().trim(),
            receiver_fingerprint(&c)
        );
        assert!(h.ran("systemctl enable --now --quiet coolify-dbhost-watchdog.timer coolify-dbhost-maintenance.timer"));
        assert!(h.ran("systemctl start --no-block coolify-dbhost-watchdog.service"));
        assert!(h.ran("systemctl restart systemd-journald"));
        // The same receiver: no second message.
        assert!(run(&h, &log, &c).unwrap());
        assert_eq!(h.count("curl"), 1);
        // Another chat: a new one.
        let c2 = config(
            "ALERT_WEBHOOK_URL=https://alerts.example.com/hook\nALERT_TELEGRAM_CHAT_ID=-100\nALERT_HOST_LABEL=db\n",
        );
        assert!(run(&h, &log, &c2).unwrap());
        assert_eq!(h.count("curl"), 2);
    }

    #[test]
    fn a_failed_test_message_is_tried_again_and_no_url_only_warns() {
        let h = Fake::default();
        h.answer("curl", 7, "");
        let log = Lines::default();
        let c = config("ALERT_WEBHOOK_URL=https://alerts.example.com/hook\nALERT_HOST_LABEL=db\n");
        assert!(run(&h, &log, &c).unwrap());
        assert!(h.content(&fingerprint_file()).is_none());
        assert!(log.has(Level::Warn, "the test message could not be delivered"));
        let log = Lines::default();
        assert!(run(&h, &log, &config("")).unwrap());
        assert!(log.has(Level::Warn, "alerts are only written to the journal"));
    }
}
