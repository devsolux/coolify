//! The lockout guard (ADR 0016): an SSH or firewall change that shuts coolify-rs out is put back by itself.
//!
//! Before the server hardening changes ufw or sshd, it saves their files and starts a timer
//! (`systemd-run --on-active=120`) that puts them back. After the change it waits for coolify-rs to open a new
//! connection: every `rpc` confirms ([`confirm`]), because coolify-rs never reuses a connection. Without a
//! confirmation the job puts the files back itself and fails; if the job dies, the timer does it.

use std::io;
use std::time::Duration;

use chrono::{DateTime, Utc};
use coolify_dbhost::paths::{AGENT, LOCKOUT_DIR, LOCKOUT_UNIT};
use serde::{Deserialize, Serialize};

use crate::host::Host;
use crate::log::Sink;

/// How long coolify-rs has to connect again.
pub const WINDOW: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_secs(2);

fn state_path() -> String {
    format!("{LOCKOUT_DIR}/state.json")
}

/// Written when the guard put the settings back; the Overview shows it until the next successful hardening.
pub fn rolled_back_path() -> String {
    format!("{LOCKOUT_DIR}/rolled-back.json")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Saved {
    path: String,
    existed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct State {
    job: String,
    what: String,
    armed_at: DateTime<Utc>,
    #[serde(default)]
    applied_at: Option<DateTime<Utc>>,
    #[serde(default)]
    confirmed_at: Option<DateTime<Utc>>,
    ufw_active: bool,
    files: Vec<Saved>,
}

/// What the Overview shows after a rollback.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RolledBack {
    pub job: String,
    pub what: String,
    pub at: DateTime<Utc>,
}

fn read(host: &dyn Host) -> Option<State> {
    serde_json::from_str(&host.read_file(&state_path()).ok()?).ok()
}

fn write(host: &dyn Host, s: &State) -> io::Result<()> {
    let json = serde_json::to_vec(s).map_err(io::Error::other)?;
    host.write_file(&state_path(), &json, 0o600)
}

fn saved_path(i: usize) -> String {
    format!("{LOCKOUT_DIR}/saved-{i}")
}

fn ufw_active(host: &dyn Host) -> bool {
    host.run("ufw", &["status"], None).is_ok_and(|o| {
        o.stdout
            .lines()
            .next()
            .is_some_and(|l| l.trim() == "Status: active")
    })
}

/// Saves `files` and starts the rollback timer. `what` names the change in messages ("firewall", "SSH").
pub fn arm(host: &dyn Host, job: &str, what: &str, files: &[&str]) -> io::Result<()> {
    host.create_dir(LOCKOUT_DIR, 0o700)?;
    let mut saved = Vec::new();
    for (i, path) in files.iter().enumerate() {
        let existed = match host.read_file(path) {
            Ok(content) => {
                host.write_file(&saved_path(i), content.as_bytes(), 0o600)?;
                true
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        saved.push(Saved {
            path: (*path).to_owned(),
            existed,
        });
    }
    write(
        host,
        &State {
            job: job.to_owned(),
            what: what.to_owned(),
            armed_at: Utc::now(),
            applied_at: None,
            confirmed_at: None,
            ufw_active: ufw_active(host),
            files: saved,
        },
    )?;
    let _ = host.run(
        "systemctl",
        &["stop", &format!("{LOCKOUT_UNIT}.timer")],
        None,
    );
    host.must(
        "systemd-run",
        &[
            &format!("--unit={LOCKOUT_UNIT}"),
            &format!("--on-active={}", WINDOW.as_secs()),
            "--collect",
            "--quiet",
            AGENT,
            "lockout",
            "rollback",
        ],
    )?;
    Ok(())
}

/// The change is in place: from now on a new connection proves it works.
pub fn applied(host: &dyn Host) -> io::Result<()> {
    if let Some(mut s) = read(host) {
        s.applied_at = Some(Utc::now());
        write(host, &s)?;
    }
    Ok(())
}

/// Called by every `rpc`: a new connection after the change confirms it.
pub fn confirm(host: &dyn Host) -> io::Result<bool> {
    let Some(mut s) = read(host) else {
        return Ok(false);
    };
    if s.applied_at.is_none() || s.confirmed_at.is_some() {
        return Ok(false);
    }
    let _ = host.run(
        "systemctl",
        &["stop", &format!("{LOCKOUT_UNIT}.timer")],
        None,
    );
    s.confirmed_at = Some(Utc::now());
    write(host, &s)?;
    Ok(true)
}

/// Waits for [`confirm`]. Without it the settings go back, and the error says so.
pub fn wait(host: &dyn Host, log: &dyn Sink) -> io::Result<()> {
    log.info("waiting for coolify-rs to connect again")?;
    let rounds = WINDOW.as_secs() / POLL.as_secs();
    for _ in 0..=rounds {
        match read(host) {
            Some(s) if s.confirmed_at.is_some() => {
                disarm(host)?;
                log.ok("coolify-rs connected again")?;
                return Ok(());
            }
            // The timer was faster.
            None => break,
            Some(_) => host.sleep(POLL),
        }
    }
    let what = read(host)
        .map(|s| s.what)
        .unwrap_or_else(|| "settings".to_owned());
    rollback(host, log)?;
    Err(io::Error::other(format!(
        "coolify-rs could not connect again within {} seconds after the {what} change; the previous {what} settings are back",
        WINDOW.as_secs()
    )))
}

/// Ends the guard without putting anything back.
pub fn disarm(host: &dyn Host) -> io::Result<()> {
    let _ = host.run(
        "systemctl",
        &["stop", &format!("{LOCKOUT_UNIT}.timer")],
        None,
    );
    if let Some(s) = read(host) {
        for i in 0..s.files.len() {
            host.remove_file(&saved_path(i))?;
        }
    }
    host.remove_file(&state_path())
}

/// `coolify-dbhost lockout rollback`: puts the saved files back and reloads ufw and sshd, unless the change was
/// confirmed. Returns whether it put anything back.
pub fn rollback(host: &dyn Host, log: &dyn Sink) -> io::Result<bool> {
    let Some(s) = read(host) else {
        return Ok(false);
    };
    if s.confirmed_at.is_some() {
        disarm(host)?;
        return Ok(false);
    }
    let mut ssh = false;
    for (i, f) in s.files.iter().enumerate() {
        if f.existed {
            let content = host.read_file(&saved_path(i))?;
            host.write_file(&f.path, content.as_bytes(), 0o644)?;
        } else {
            host.remove_file(&f.path)?;
        }
        ssh |= f.path.starts_with("/etc/ssh/");
    }
    if s.files
        .iter()
        .any(|f| f.path.starts_with("/etc/ufw/") || f.path == "/etc/default/ufw")
    {
        if s.ufw_active {
            host.must("ufw", &["reload"])?;
        } else {
            host.must("ufw", &["--force", "disable"])?;
        }
    }
    if ssh {
        host.must("sshd", &["-t"])?;
        host.must("systemctl", &["reload-or-try-restart", "ssh.service"])?;
    }
    let note = RolledBack {
        job: s.job.clone(),
        what: s.what.clone(),
        at: Utc::now(),
    };
    host.write_file(
        &rolled_back_path(),
        &serde_json::to_vec(&note).map_err(io::Error::other)?,
        0o600,
    )?;
    disarm(host)?;
    log.warn(&format!(
        "no new connection from coolify-rs within {} seconds: the previous {} settings are back",
        WINDOW.as_secs(),
        s.what
    ))?;
    Ok(true)
}

/// The last rollback, if the hardening has not run successfully since.
pub fn last_rollback(host: &dyn Host) -> Option<RolledBack> {
    serde_json::from_str(&host.read_file(&rolled_back_path()).ok()?).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::jobs::Level;

    const RULES: &str = "/etc/ufw/user.rules";
    const SSHD: &str = "/etc/ssh/sshd_config.d/10-coolify-dbhost.conf";

    fn armed() -> Fake {
        let host = Fake::default();
        host.file(RULES, "old rules\n");
        host.answer("ufw status", 0, "Status: active\n\nTo Action From\n");
        arm(&host, "job-1", "firewall", &[RULES, SSHD]).unwrap();
        host
    }

    #[test]
    fn arming_saves_the_files_and_starts_the_timer() {
        let host = armed();
        assert!(host.ran(
            "systemd-run --unit=coolify-dbhost-lockout --on-active=120 --collect --quiet /usr/local/lib/coolify-dbhost/coolify-dbhost lockout rollback"
        ));
        assert_eq!(host.content(&saved_path(0)).unwrap(), "old rules\n");
        assert!(host.content(&saved_path(1)).is_none());
        // Before the change, a connection proves nothing.
        assert!(!confirm(&host).unwrap());
    }

    #[test]
    fn a_new_connection_after_the_change_keeps_it() {
        let host = armed();
        host.file(RULES, "new rules\n");
        applied(&host).unwrap();
        assert!(confirm(&host).unwrap());
        assert!(!confirm(&host).unwrap(), "confirmed once");
        let log = Lines::default();
        wait(&host, &log).unwrap();
        assert_eq!(host.content(RULES).unwrap(), "new rules\n");
        assert!(host.content(&state_path()).is_none());
        assert!(log.has(Level::Ok, "connected again"));
        assert!(!rollback(&host, &log).unwrap());
    }

    #[test]
    fn without_a_connection_the_old_settings_come_back() {
        let host = armed();
        host.file(RULES, "new rules\n");
        host.file(SSHD, "PasswordAuthentication no\n");
        applied(&host).unwrap();
        let log = Lines::default();
        let err = wait(&host, &log).unwrap_err();
        assert!(
            err.to_string()
                .contains("the previous firewall settings are back"),
            "{err}"
        );
        assert_eq!(host.content(RULES).unwrap(), "old rules\n");
        assert!(
            host.content(SSHD).is_none(),
            "a file that did not exist goes again"
        );
        assert!(host.ran("ufw reload"));
        assert!(host.ran("sshd -t") && host.ran("systemctl reload-or-try-restart ssh.service"));
        assert!(*host.slept.lock().unwrap() >= WINDOW);
        let note = last_rollback(&host).unwrap();
        assert_eq!(
            (note.job.as_str(), note.what.as_str()),
            ("job-1", "firewall")
        );
        assert!(log.has(Level::Warn, "the previous firewall settings are back"));
    }

    #[test]
    fn ufw_that_was_off_is_switched_off_again() {
        let host = Fake::default();
        host.answer("ufw status", 0, "Status: inactive\n");
        arm(&host, "job-2", "firewall", &[RULES]).unwrap();
        applied(&host).unwrap();
        assert!(rollback(&host, &Lines::default()).unwrap());
        assert!(host.ran("ufw --force disable"));
        assert!(!host.ran("sshd -t"));
    }
}
