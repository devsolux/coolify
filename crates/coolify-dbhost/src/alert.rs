//! The alerts of a database host: database-deployer's `send_alert` (`lib/common.sh`) and the alert state of
//! `db-watchdog` (one file per open problem, "count sent title").
//!
//! The payload depends on the webhook: Discord, Telegram and Slack get their own shape, any other receiver the generic
//! one. The text is cut at 1800 characters. The URL and the payload reach curl as a config on standard input, never on
//! the command line, because both hold secrets or internal details. Payloads are byte for byte those of `jq -nc`.

use std::fmt::Write as _;

/// How serious an alert is; the text starts with its mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Critical,
    Warning,
    Recovered,
    Info,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Critical => "critical",
            Severity::Warning => "warning",
            Severity::Recovered => "recovered",
            Severity::Info => "info",
        }
    }

    pub fn parse(s: &str) -> Option<Severity> {
        match s {
            "critical" => Some(Severity::Critical),
            "warning" => Some(Severity::Warning),
            "recovered" => Some(Severity::Recovered),
            "info" => Some(Severity::Info),
            _ => None,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Severity::Critical => "[CRITICAL]",
            Severity::Warning => "[WARNING]",
            Severity::Recovered => "[RECOVERED]",
            Severity::Info => "[INFO]",
        }
    }
}

/// The longest text an alert carries (Discord takes 2000 characters).
pub const MAX_TEXT: usize = 1800;

/// `text`: "[MARK] host: title" and the body on the next line, without trailing newlines (a command substitution drops
/// them), cut at [`MAX_TEXT`] characters.
pub fn text(severity: Severity, host: &str, title: &str, body: &str) -> String {
    let full = format!("{} {host}: {title}\n{body}", severity.icon());
    let full = full.trim_end_matches('\n');
    full.chars().take(MAX_TEXT).collect()
}

/// Where an alert goes: the shape of the payload follows the receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receiver {
    Discord,
    Telegram,
    Slack,
    Generic,
}

/// The receiver of a webhook, with the deployer's patterns (`case $ALERT_WEBHOOK_URL in ...`).
pub fn receiver(url: &str) -> Receiver {
    if url.starts_with("https://discord.com/")
        || url.starts_with("https://discordapp.com/")
        || glob_subdomain(url, "https://", ".discord.com/")
    {
        Receiver::Discord
    } else if url.starts_with("https://api.telegram.org/") {
        Receiver::Telegram
    } else if url.starts_with("https://hooks.slack.com/") {
        Receiver::Slack
    } else {
        Receiver::Generic
    }
}

/// The shell pattern `PREFIX*MIDDLE*`: the URL starts with `PREFIX` and holds `MIDDLE` after it.
fn glob_subdomain(url: &str, prefix: &str, middle: &str) -> bool {
    url.strip_prefix(prefix)
        .is_some_and(|rest| rest.contains(middle))
}

/// The payload for `url`, as `jq -nc` writes it.
pub fn payload(
    url: &str,
    chat_id: &str,
    severity: Severity,
    host: &str,
    title: &str,
    body: &str,
) -> String {
    let t = text(severity, host, title, body);
    match receiver(url) {
        Receiver::Discord => format!(
            r#"{{"content":{},"allowed_mentions":{{"parse":[]}}}}"#,
            jq_string(&t)
        ),
        Receiver::Telegram => format!(
            r#"{{"chat_id":{},"text":{},"disable_web_page_preview":true}}"#,
            jq_string(chat_id),
            jq_string(&t)
        ),
        Receiver::Slack => format!(r#"{{"text":{}}}"#, jq_string(&t)),
        Receiver::Generic => {
            let s = severity.as_str();
            format!(
                r#"{{"severity":{},"host":{},"title":{},"body":{},"text":{}}}"#,
                jq_string(s),
                jq_string(host),
                jq_string(title),
                jq_string(body),
                jq_string(&format!("[{s}] {host}: {title}\n{body}"))
            )
        }
    }
}

/// A JSON string as jq writes it: `\b \t \n \f \r`, `\"` and `\\`, every other control character and DEL as `\u00xx`;
/// everything else as it is.
pub fn jq_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Why a webhook URL is refused: it must be https, without spaces, quotes or backslashes, because it goes into a curl
/// config between quotes.
pub fn check_url(url: &str) -> Result<(), &'static str> {
    if url.starts_with("https://")
        && !url
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\\')
    {
        Ok(())
    } else {
        Err("ALERT_WEBHOOK_URL must be an https URL without spaces, quotes or backslashes")
    }
}

/// The curl config that sends `payload` to `url` (checked with [`check_url`]): it goes to `curl --config -`.
pub fn curl_config(url: &str, payload: &str) -> String {
    let data = payload.replace('\\', "\\\\").replace('"', "\\\"");
    format!("url = \"{url}\"\nheader = \"Content-Type: application/json\"\ndata = \"{data}\"\n")
}

/// curl's options after `--config -`, as `send_alert` passes them.
pub const CURL_ARGS: &[&str] = &[
    "--silent",
    "--show-error",
    "--fail",
    "--max-time",
    "20",
    "--retry",
    "3",
    "--retry-delay",
    "2",
    "--output",
    "/dev/null",
    "--config",
    "-",
];

/// One open problem of the health checks: `count sent title` in its file under the alerts directory. `count` is how
/// many checks in a row found it, `sent` when the last alert went out (Unix seconds, 0 for never). A second line
/// holds the severity it was raised with, which the deployer's file does not keep: the same key can be a warning or
/// critical (a disk at 80% or at 92%).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub count: u64,
    pub sent: i64,
    pub title: String,
    pub severity: Option<Severity>,
}

impl State {
    /// Reads a state file the way `read -r count sent title` does; numbers that are not numbers count as 0.
    pub fn parse(text: &str) -> State {
        let mut lines = text.lines();
        let line = lines.next().unwrap_or("");
        let severity = lines.next().and_then(|l| Severity::parse(l.trim()));
        let mut words = line.trim_start_matches([' ', '\t']).splitn(3, [' ', '\t']);
        let count = words.next().unwrap_or("");
        let sent = words.next().unwrap_or("");
        let title = words
            .next()
            .unwrap_or("")
            .trim_start_matches([' ', '\t'])
            .trim_end_matches([' ', '\t']);
        let number = |s: &str| {
            (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse().ok())
                .flatten()
        };
        State {
            count: number(count).unwrap_or(0),
            sent: number(sent).map(|n: u64| n as i64).unwrap_or(0),
            title: title.to_owned(),
            severity,
        }
    }

    pub fn render(&self) -> String {
        match self.severity {
            Some(s) => format!(
                "{} {} {}\n{}\n",
                self.count,
                self.sent,
                self.title,
                s.as_str()
            ),
            None => format!("{} {} {}\n", self.count, self.sent, self.title),
        }
    }
}

/// What `raise` does with a problem the check found again: whether an alert goes out now. It goes out once the problem
/// was seen `need` times in a row, and again every `remind_hours`.
pub fn due(state: &State, need: u64, remind_hours: i64, now: i64) -> bool {
    state.count >= need && (state.sent == 0 || now - state.sent >= remind_hours * 3600)
}

/// A key of the alert state: the file name under the alerts directory.
pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 120
        && !key.starts_with('.')
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_has_the_mark_the_host_and_is_cut() {
        assert_eq!(
            text(
                Severity::Critical,
                "db-01",
                "Docker is not responding",
                "systemctl status docker"
            ),
            "[CRITICAL] db-01: Docker is not responding\nsystemctl status docker"
        );
        // A body that ends with newlines loses them, as in a command substitution.
        assert_eq!(
            text(
                Severity::Warning,
                "h",
                "memory at 93%",
                "Largest containers:\n\n"
            ),
            "[WARNING] h: memory at 93%\nLargest containers:"
        );
        let long = "é".repeat(4000);
        let t = text(Severity::Info, "h", "t", &long);
        assert_eq!(t.chars().count(), MAX_TEXT);
        assert!(t.starts_with("[INFO] h: t\n"));
    }

    #[test]
    fn each_receiver_gets_its_shape() {
        assert_eq!(
            receiver("https://discord.com/api/webhooks/1/x"),
            Receiver::Discord
        );
        assert_eq!(
            receiver("https://ptb.discord.com/api/webhooks/1/x"),
            Receiver::Discord
        );
        assert_eq!(
            receiver("https://discordapp.com/api/webhooks/1/x"),
            Receiver::Discord
        );
        assert_eq!(
            receiver("https://api.telegram.org/bot1:x/sendMessage"),
            Receiver::Telegram
        );
        assert_eq!(
            receiver("https://hooks.slack.com/services/T/B/x"),
            Receiver::Slack
        );
        assert_eq!(
            receiver("https://alerts.example.com/hook"),
            Receiver::Generic
        );
        assert_eq!(receiver("http://discord.com/x"), Receiver::Generic);

        assert_eq!(
            payload(
                "https://discord.com/x",
                "",
                Severity::Critical,
                "db-01",
                "MySQL does not answer queries",
                "a\"b\\c"
            ),
            r#"{"content":"[CRITICAL] db-01: MySQL does not answer queries\na\"b\\c","allowed_mentions":{"parse":[]}}"#
        );
        assert_eq!(
            payload(
                "https://api.telegram.org/bot1:x/sendMessage",
                "-100123",
                Severity::Info,
                "h",
                "test message",
                "ok"
            ),
            r#"{"chat_id":"-100123","text":"[INFO] h: test message\nok","disable_web_page_preview":true}"#
        );
        assert_eq!(
            payload(
                "https://hooks.slack.com/x",
                "",
                Severity::Recovered,
                "h",
                "t",
                "b"
            ),
            r#"{"text":"[RECOVERED] h: t\nb"}"#
        );
        // The generic shape carries the parts whole, and its own text with the severity as it is.
        assert_eq!(
            payload(
                "https://example.com/h",
                "",
                Severity::Warning,
                "h",
                "t",
                "b\n"
            ),
            r#"{"severity":"warning","host":"h","title":"t","body":"b\n","text":"[warning] h: t\nb\n"}"#
        );
    }

    #[test]
    fn strings_are_escaped_as_jq_does() {
        assert_eq!(
            jq_string("a\u{1}b\u{7f}c\u{8}\u{c}\r\t/é"),
            "\"a\\u0001b\\u007fc\\b\\f\\r\\t/é\""
        );
    }

    #[test]
    fn the_url_and_the_config() {
        assert!(check_url("https://hooks.slack.com/services/T/B/x").is_ok());
        for bad in [
            "http://x",
            "https://x y",
            "https://x\"",
            "https://x\\y",
            "ftp://x",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
        assert_eq!(
            curl_config("https://h/x", r#"{"text":"a\"b\\n"}"#),
            "url = \"https://h/x\"\nheader = \"Content-Type: application/json\"\ndata = \"{\\\"text\\\":\\\"a\\\\\\\"b\\\\\\\\n\\\"}\"\n"
        );
    }

    #[test]
    fn the_state_counts_and_reminds() {
        let s = State::parse("2 1700000000 container managed-mysql is unhealthy\n");
        assert_eq!(
            s,
            State {
                count: 2,
                sent: 1_700_000_000,
                title: "container managed-mysql is unhealthy".into(),
                severity: None,
            }
        );
        assert_eq!(
            s.render(),
            "2 1700000000 container managed-mysql is unhealthy\n"
        );
        let disk = State::parse("1 0 root filesystem at 95%\ncritical\n");
        assert_eq!(disk.severity, Some(Severity::Critical));
        assert_eq!(disk.render(), "1 0 root filesystem at 95%\ncritical\n");
        assert_eq!(
            State::parse("x y"),
            State {
                count: 0,
                sent: 0,
                title: String::new(),
                severity: None,
            }
        );
        assert_eq!(
            State::parse(""),
            State {
                count: 0,
                sent: 0,
                title: String::new(),
                severity: None,
            }
        );

        // The first time it is seen; a second check is needed for some problems.
        let first = State {
            count: 1,
            sent: 0,
            title: "t".into(),
            severity: None,
        };
        assert!(due(&first, 1, 6, 1_000));
        assert!(!due(&first, 2, 6, 1_000));
        // Sent an hour ago: the reminder waits for ALERT_REMIND_HOURS.
        let sent = State {
            count: 5,
            sent: 10_000,
            title: "t".into(),
            severity: None,
        };
        assert!(!due(&sent, 1, 6, 10_000 + 3600));
        assert!(due(&sent, 1, 6, 10_000 + 6 * 3600));
    }

    #[test]
    fn keys_are_file_names() {
        assert!(valid_key("container-managed-mysql"));
        assert!(valid_key("disk-var-lib-docker"));
        assert!(valid_key("redis-memory-shop"));
        for bad in ["", ".last-oom", "a/b", "a b", "../x"] {
            assert!(!valid_key(bad), "{bad}");
        }
    }
}
