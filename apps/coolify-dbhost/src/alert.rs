//! Alerts: database-deployer's `send_alert` (`lib/common.sh`) and `bin/db-alert.sh`.
//!
//! The payload is built by `coolify_dbhost::alert`; here it is delivered. The URL and the payload reach curl as a
//! config on standard input, never on the command line: both hold secrets or internal details. Without a webhook an
//! alert is only logged, and counts as sent, as in the deployer.

use std::io;

use coolify_dbhost::alert::{self as payloads, CURL_ARGS, Severity};
use coolify_dbhost::config::Config;

use crate::host::Host;
use crate::log::Sink;

pub const COMPONENT: &str = "alert";

/// The unit that `OnFailure=` starts for a failed unit.
pub const ALERT_UNIT: &str = "coolify-dbhost-alert@";

/// `alert_host`: `ALERT_HOST_LABEL`, else the server's full name, else its short one.
pub fn host_label(h: &dyn Host, c: &Config) -> String {
    let label = c.get("ALERT_HOST_LABEL");
    if !label.is_empty() {
        return label.to_owned();
    }
    for args in [&["-f"][..], &[][..]] {
        if let Ok(o) = h.run("hostname", args, None)
            && o.ok()
            && !o.stdout.trim().is_empty()
        {
            return o.stdout.trim().to_owned();
        }
    }
    String::new()
}

/// `send_alert SEVERITY TITLE BODY`: true when the receiver took it, or when no webhook is set (it is logged then);
/// false when the URL is refused or the delivery failed.
pub fn send(
    h: &dyn Host,
    log: &dyn Sink,
    c: &Config,
    severity: Severity,
    title: &str,
    body: &str,
) -> io::Result<bool> {
    let url = c.get("ALERT_WEBHOOK_URL");
    if url.is_empty() {
        log.warn(&format!(
            "no ALERT_WEBHOOK_URL configured; alert not delivered: {title}"
        ))?;
        return Ok(true);
    }
    if let Err(why) = payloads::check_url(url) {
        log.error(why)?;
        return Ok(false);
    }
    let host = host_label(h, c);
    let payload = payloads::payload(
        url,
        c.get("ALERT_TELEGRAM_CHAT_ID"),
        severity,
        &host,
        title,
        body,
    );
    let config = payloads::curl_config(url, &payload);
    let out = h.run("curl", CURL_ARGS, Some(config.as_bytes()))?;
    if !out.ok() {
        log.error(&format!("alert delivery failed: {title}"))?;
        return Ok(false);
    }
    Ok(true)
}

/// The lines of the agent's own log that a failure alert quotes: errors and warnings only, which never hold
/// credentials, the last eight of the unit's last forty lines.
pub fn failure_details(journal: &str) -> String {
    let lines: Vec<&str> = journal
        .lines()
        .filter(|l| l.contains("ERROR ") || l.contains("WARN "))
        .collect();
    lines[lines.len().saturating_sub(8)..].join("\n")
}

/// A unit name as `OnFailure=` passes it (`%n`).
pub fn valid_unit(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'-'))
}

/// `db-alert unit NAME`: a unit failed.
pub fn unit_failed(h: &dyn Host, log: &dyn Sink, c: &Config, unit: &str) -> io::Result<bool> {
    if !valid_unit(unit) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: coolify-dbhost alert unit NAME",
        ));
    }
    let journal = h
        .run(
            "journalctl",
            &["-u", unit, "-n", "40", "--no-pager", "-o", "cat"],
            None,
        )
        .map(|o| o.stdout)
        .unwrap_or_default();
    let details = failure_details(&journal);
    let body = if details.is_empty() {
        format!("See: journalctl -u {unit}")
    } else {
        details
    };
    send(
        h,
        log,
        c,
        Severity::Critical,
        &format!("{unit} failed"),
        &body,
    )
}

/// `db-alert test`: a message that says alerts work.
pub fn test(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<bool> {
    send(
        h,
        log,
        c,
        Severity::Info,
        "test message",
        "Alerts from coolify-dbhost are working.",
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::config::{HostEnv, HostFacts};

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    #[test]
    fn without_a_webhook_an_alert_is_logged_and_counts_as_sent() {
        let h = Fake::default();
        let log = Lines::default();
        assert!(send(&h, &log, &config(""), Severity::Critical, "disk full", "b").unwrap());
        assert!(!h.ran("curl"));
        assert!(
            log.text()
                .contains("no ALERT_WEBHOOK_URL configured; alert not delivered: disk full")
        );
    }

    #[test]
    fn the_url_and_the_payload_go_through_stdin() {
        let h = Fake::default();
        h.answer("hostname -f", 0, "db-01.example.com\n");
        let log = Lines::default();
        let c = config("ALERT_WEBHOOK_URL=https://hooks.slack.com/services/T/B/secret\n");
        assert!(send(&h, &log, &c, Severity::Warning, "memory at 93%", "x").unwrap());
        let call = h
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|l| l.starts_with("curl"))
            .cloned()
            .unwrap();
        assert!(!call.contains("secret"), "{call}");
        assert_eq!(
            h.stdin_of("curl").unwrap(),
            "url = \"https://hooks.slack.com/services/T/B/secret\"\nheader = \"Content-Type: application/json\"\ndata = \"{\\\"text\\\":\\\"[WARNING] db-01.example.com: memory at 93%\\\\nx\\\"}\"\n"
        );
    }

    #[test]
    fn a_label_names_the_host_and_a_failed_delivery_is_false() {
        let h = Fake::default();
        h.answer("curl", 22, "");
        let log = Lines::default();
        let c = config("ALERT_WEBHOOK_URL=https://alerts.example.com/h\nALERT_HOST_LABEL=db one\n");
        assert!(!send(&h, &log, &c, Severity::Info, "t", "b").unwrap());
        assert!(!h.ran("hostname"));
        assert!(
            h.stdin_of("curl")
                .unwrap()
                .contains("\\\"host\\\":\\\"db one\\\"")
        );
        assert!(log.text().contains("alert delivery failed: t"));
    }

    #[test]
    fn a_failed_unit_quotes_the_agents_errors() {
        let journal = "[backup] INFO  starting\n[backup] WARN  little free disk space\n[backup] ERROR not backed up: redis/shop\nrestic: something\n";
        assert_eq!(
            failure_details(journal),
            "[backup] WARN  little free disk space\n[backup] ERROR not backed up: redis/shop"
        );
        let h = Fake::default();
        h.answer("journalctl -u coolify-dbhost-backup.service", 0, journal);
        let log = Lines::default();
        let c = config("ALERT_WEBHOOK_URL=https://alerts.example.com/h\nALERT_HOST_LABEL=h\n");
        assert!(unit_failed(&h, &log, &c, "coolify-dbhost-backup.service").unwrap());
        let stdin = h.stdin_of("curl").unwrap();
        assert!(
            stdin.contains("coolify-dbhost-backup.service failed"),
            "{stdin}"
        );
        assert!(
            stdin.contains("\\\"severity\\\":\\\"critical\\\""),
            "{stdin}"
        );
        assert!(unit_failed(&h, &log, &c, "x; rm -rf /").is_err());
    }
}
