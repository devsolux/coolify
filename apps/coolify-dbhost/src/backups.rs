//! The backups component: the timers, the key, the repositories and the WAL archive.
//!
//! It sets up the daily backup, on this server (`BACKUP_LOCAL_ENABLED`), in S3 (`BACKUP_S3_ENABLED`) or both, and the
//! continuous WAL archive of PostgreSQL into the same targets. Without a target nothing runs, and existing backups
//! are left alone.

use std::io;

use chrono::Utc;
use coolify_dbhost::backup::{BACKUP_KEY, BACKUP_KEY_SAVED, Repository};
use coolify_dbhost::config::Config;

use crate::backup;
use crate::host::Host;
use crate::log::Sink;
use crate::restic::{Restic, State};
use crate::{docker, pgbackrest, postgresql};

pub const COMPONENT: &str = "backups";
/// The daily backup.
pub const BACKUP_UNIT: &str = "coolify-dbhost-backup";
/// The weekly check.
pub const VERIFY_UNIT: &str = "coolify-dbhost-backup-verify";

const BACKUP_SERVICE: &str = include_str!("../assets/systemd/coolify-dbhost-backup.service");
const BACKUP_TIMER: &str = include_str!("../assets/systemd/coolify-dbhost-backup.timer");
const VERIFY_SERVICE: &str = include_str!("../assets/systemd/coolify-dbhost-backup-verify.service");
const VERIFY_TIMER: &str = include_str!("../assets/systemd/coolify-dbhost-backup-verify.timer");

fn timers() -> [String; 2] {
    [
        format!("{BACKUP_UNIT}.timer"),
        format!("{VERIFY_UNIT}.timer"),
    ]
}

/// The units, the daily timer at `BACKUP_ONCALENDAR`. Settings checked the expression, so it holds no line break.
pub fn units(c: &Config) -> [(String, String); 4] {
    [
        (format!("{BACKUP_UNIT}.service"), BACKUP_SERVICE.to_owned()),
        (
            format!("{BACKUP_UNIT}.timer"),
            BACKUP_TIMER.replace("@@BACKUP_ONCALENDAR@@", c.get("BACKUP_ONCALENDAR")),
        ),
        (format!("{VERIFY_UNIT}.service"), VERIFY_SERVICE.to_owned()),
        (format!("{VERIFY_UNIT}.timer"), VERIFY_TIMER.to_owned()),
    ]
}

/// Sets up the backups for the present settings: the units, the timers, the key, the repositories and the WAL archive.
/// Without a backup target the timers stop.
pub fn run(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<bool> {
    let changed = install_units(h, c)?;
    if !c.backups_enabled() {
        setup_postgresql(h, log, c)?;
        disable(h, log)?;
        return Ok(true);
    }
    schedule(h, log, changed)?;
    setup_key(h, log, c)?;
    setup_repositories(h, log, c)?;
    setup_postgresql(h, log, c)?;
    log.step("Result")?;
    // A new target, or one that was off for a while, starts with a backup instead of waiting for the night.
    let r = Restic::new(h, c, log);
    let newest_target = if c.s3_enabled() {
        Repository::S3
    } else {
        Repository::Server
    };
    let (last, _) = backup::last_times(h);
    let max_age = c.int("WATCHDOG_BACKUP_MAX_AGE_HOURS") * 3600;
    if Utc::now().timestamp() - last > max_age || r.latest(newest_target)?.is_none() {
        log.info("creating a backup now")?;
        let unit = format!("{BACKUP_UNIT}.service");
        if !h.succeeds("systemctl", &["start", &unit]) {
            return Err(io::Error::other(format!(
                "the backup failed: journalctl -u {BACKUP_UNIT}"
            )));
        }
    }
    let newest = r
        .latest(coolify_dbhost::backup::primary(c))?
        .unwrap_or_else(|| "none".to_owned());
    log.ok(&format!(
        "backups are active ({}); newest: {newest}",
        c.backup_targets()
    ))?;
    Ok(true)
}

/// Writes the units, whether backups are on or not, so turning them on needs no new files. True when one changed.
fn install_units(h: &dyn Host, c: &Config) -> io::Result<bool> {
    let mut changed = false;
    for (name, text) in units(c) {
        changed |= h.write_if_changed(&format!("/etc/systemd/system/{name}"), 0o644, &text)?;
    }
    if changed {
        h.must("systemctl", &["daemon-reload"])?;
    }
    Ok(changed)
}

/// The timers run, and a changed one starts again at its new time.
fn schedule(h: &dyn Host, log: &dyn Sink, changed: bool) -> io::Result<()> {
    log.step("Schedule")?;
    let timers = timers();
    let mut args = vec!["enable", "--now", "--quiet"];
    args.extend(timers.iter().map(String::as_str));
    h.must("systemctl", &args)?;
    if changed {
        let mut args = vec!["restart"];
        args.extend(timers.iter().map(String::as_str));
        h.must("systemctl", &args)?;
    }
    let next = h
        .run(
            "systemctl",
            &[
                "show",
                &format!("{BACKUP_UNIT}.timer"),
                "-p",
                "NextElapseUSecRealtime",
                "--value",
            ],
            None,
        )
        .map(|o| o.stdout.trim().to_owned())
        .unwrap_or_default();
    log.ok(&format!("next backup: {next}"))
}

/// Creates the backup key once, and asks for a copy outside this server until one is confirmed.
fn setup_key(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<()> {
    log.step("Backup key")?;
    Restic::new(h, c, log).ensure_key()?;
    if h.exists(BACKUP_KEY_SAVED) {
        return log.ok("a copy outside this server is confirmed");
    }
    log.warn(&format!(
        "action required: copy the backup key to a safe place outside this server. Every backup and the WAL archive \
         of PostgreSQL are encrypted with it; if this server is lost and the key exists only here, no backup can ever \
         be restored. Copy {BACKUP_KEY} (one line of text) to a password manager, then confirm it with \"I Have Saved \
         It\" on the Backups page"
    ))
}

/// Sets up the restic image and a repository for each backup target that is on.
fn setup_repositories(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<()> {
    log.step("Repositories")?;
    let r = Restic::new(h, c, log);
    r.ensure_image()?;
    if c.s3_enabled() {
        r.ensure_repository(Repository::S3)?;
        log.ok(&format!(
            "S3: {}/{}, {} days",
            c.get("BACKUP_S3_BUCKET"),
            c.get("BACKUP_S3_PREFIX"),
            c.get("BACKUP_S3_DAYS")
        ))?;
    }
    if c.local_enabled() {
        r.ensure_repository(Repository::Server)?;
        log.ok(&format!(
            "server: {}, {} days, at least {}% of the disk stays free",
            c.get("BACKUP_DIR"),
            c.get("BACKUP_SERVER_DAYS"),
            c.get("BACKUP_MIN_FREE_PERCENT")
        ))?;
        if !c.s3_enabled() {
            log.warn(
                "the backups exist on this server only; a lost server means lost data. BACKUP_S3_ENABLED=true adds S3",
            )?;
        }
    } else if r.state(Repository::Server)? != State::Missing {
        log.info(&format!(
            "BACKUP_LOCAL_ENABLED=false: earlier backups stay in {} and can still be restored; delete the directory \
             when you no longer need them",
            c.get("BACKUP_DIR")
        ))?;
    }
    Ok(())
}

/// The WAL archive of a healthy PostgreSQL follows the backup targets: pgBackRest when there is one, nothing otherwise.
fn setup_postgresql(h: &dyn Host, log: &dyn Sink, c: &Config) -> io::Result<()> {
    if !c.postgres_enabled() || docker::health(h, postgresql::CONTAINER) != "healthy" {
        return Ok(());
    }
    log.step("PostgreSQL: WAL archive")?;
    pgbackrest::configure_archiving(h, log, c)?;
    if c.backups_enabled() {
        log.ok(&format!(
            "every change is archived to: {}",
            c.backup_targets()
        ))
    } else {
        log.warn("no WAL archive: PostgreSQL has no recovery to a point in time")
    }
}

/// Turns backups off: the timers stop; existing backups are not touched.
fn disable(h: &dyn Host, log: &dyn Sink) -> io::Result<()> {
    log.step("Backups are off")?;
    for unit in timers() {
        if h.succeeds("systemctl", &["is-enabled", "--quiet", &unit]) {
            h.must("systemctl", &["disable", "--now", "--quiet", &unit])?;
        }
    }
    log.warn("BACKUP_LOCAL_ENABLED=false and BACKUP_S3_ENABLED=false: nothing is backed up")
}

/// "I Have Saved It": the daily reminder stops.
pub fn key_saved(h: &dyn Host, log: &dyn Sink) -> io::Result<()> {
    if !h.exists(BACKUP_KEY) {
        return Err(io::Error::other(
            "this server has no backup key yet; turn backups on first",
        ));
    }
    h.write_file(
        BACKUP_KEY_SAVED,
        format!("{}\n", Utc::now().to_rfc3339()).as_bytes(),
        0o600,
    )?;
    log.ok("a copy of the backup key outside this server is confirmed")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::log::tests::Lines;
    use crate::testing::Fake;
    use coolify_dbhost::config::{HostEnv, HostFacts};
    use coolify_dbhost::paths::AGENT;

    fn config(text: &str) -> Config {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        Config::resolve(&HostEnv::parse(text).unwrap(), &facts)
    }

    #[test]
    fn the_units_run_the_agent_at_its_path_and_the_timer_at_the_configured_time() {
        let c = config("BACKUP_ONCALENDAR=\"*-*-* 01:15:00 UTC\"\n");
        let units = units(&c);
        assert!(
            units[0]
                .1
                .contains(&format!("ExecStart={AGENT} backup run\n"))
        );
        assert!(
            units[0]
                .1
                .contains(&format!("ExecStopPost={AGENT} backup unpause\n"))
        );
        assert!(units[1].1.contains("OnCalendar=*-*-* 01:15:00 UTC\n"));
        assert!(
            units[2]
                .1
                .contains(&format!("ExecStart={AGENT} backup verify\n"))
        );
        assert!(units.iter().all(|(_, t)| !t.contains("@@")));
    }

    #[test]
    fn backups_off_stop_the_timers_and_keep_the_backups() {
        let h = Fake::default();
        let c = config("");
        let log = Lines::default();
        assert!(run(&h, &log, &c).unwrap());
        assert!(h.ran("systemctl daemon-reload"));
        assert!(h.ran("systemctl disable --now --quiet coolify-dbhost-backup.timer"));
        assert!(!h.ran("systemctl enable"));
        assert!(!h.ran("docker run"), "no repository is touched");
        assert!(log.text().contains("nothing is backed up"));
    }

    #[test]
    fn a_first_setup_makes_the_key_the_repository_and_a_backup() {
        let h = Fake::default();
        h.answer("openssl rand -hex 32", 0, &format!("{}\n", "ab".repeat(32)));
        let c = config(
            "BACKUP_LOCAL_ENABLED=true\nMANAGED_MYSQL_ENABLED=false\nMANAGED_POSTGRES_ENABLED=false\n",
        );
        let log = Lines::default();
        assert!(run(&h, &log, &c).unwrap());
        assert_eq!(h.mode(BACKUP_KEY), Some(0o400));
        assert!(h.ran("systemctl enable --now --quiet coolify-dbhost-backup.timer coolify-dbhost-backup-verify.timer"));
        assert!(h.ran("systemctl restart coolify-dbhost-backup.timer"));
        assert!(h.ran("systemctl start coolify-dbhost-backup.service"));
        let text = log.text();
        assert!(text.contains("action required: copy the backup key"));
        assert!(text.contains("created the backup repository (server)"));
        assert!(text.contains("the backups exist on this server only"));
        // Run again: nothing changed, so the timers keep their state, and the confirmed key ends the reminder.
        h.file(BACKUP_KEY_SAVED, "x");
        let again = Lines::default();
        run(&h, &again, &c).unwrap();
        assert_eq!(h.count("systemctl restart"), 1);
        assert!(
            again
                .text()
                .contains("a copy outside this server is confirmed")
        );
    }

    #[test]
    fn the_key_is_confirmed_only_when_there_is_one() {
        let h = Fake::default();
        let log = Lines::default();
        assert!(key_saved(&h, &log).is_err());
        h.file(BACKUP_KEY, "k");
        key_saved(&h, &log).unwrap();
        assert_eq!(h.mode(BACKUP_KEY_SAVED), Some(0o600));
    }
}
