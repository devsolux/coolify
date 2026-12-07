//! The host checks in `deploy/*/verify-host.sh` name what this agent installs: its paths, units and containers, and
//! the version line of the agent this release ships. A rename in the agent fails here instead of on a server.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

use coolify_dbhost::backup::{BACKUP_KEY, BACKUP_KEY_SAVED, LAST_SUCCESS_FILE};
use coolify_dbhost::paths::{AGENT, HOST_ENV, STATE_DIR};
use coolify_dbhost_agent::{
    backups, harden, maintenance, mysql, ops, postgresql, recover, watchdog,
};

fn scripts() -> Vec<(PathBuf, String)> {
    let deploy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
    let mut found: Vec<(PathBuf, String)> = std::fs::read_dir(deploy)
        .unwrap()
        .map(|e| e.unwrap().path().join("verify-host.sh"))
        .filter(|p| p.is_file())
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap();
            (p, text)
        })
        .collect();
    found.sort();
    assert!(!found.is_empty(), "deploy/ has no verify-host.sh");
    found
}

/// The value of `readonly NAME=VALUE` in a script.
fn constant(script: &str, name: &str) -> String {
    let prefix = format!("readonly {name}=");
    script
        .lines()
        .find_map(|l| l.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("{name} is not a constant of the script"))
        .to_owned()
}

#[test]
fn verify_host_names_what_the_agent_installs() {
    for (path, script) in scripts() {
        let at = path.display();
        assert_eq!(
            constant(&script, "DEFAULT_VERSION"),
            coolify_dbhost::VERSION,
            "{at}: the version this release ships"
        );
        for (name, want) in [
            ("AGENT", AGENT.to_owned()),
            ("HOST_ENV", HOST_ENV.to_owned()),
            ("BACKUP_KEY", BACKUP_KEY.to_owned()),
            ("BACKUP_KEY_SAVED", BACKUP_KEY_SAVED.to_owned()),
            ("ENROLLED", ops::enrolled_marker()),
            ("ENROLLING", ops::ENROLLING.to_owned()),
            ("RECOVERING", recover::marker()),
            (
                "BACKUP_LAST_SUCCESS",
                format!("{STATE_DIR}/{LAST_SUCCESS_FILE}"),
            ),
            (
                "WATCHDOG_LAST_RUN",
                format!("{STATE_DIR}/{}", watchdog::LAST_RUN_FILE),
            ),
            ("MYSQL_CONTAINER", mysql::CONTAINER.to_owned()),
            ("POSTGRES_CONTAINER", postgresql::CONTAINER.to_owned()),
            ("FIREWALL_UNIT", harden::FIREWALL_UNIT.to_owned()),
            ("WATCHDOG_TIMER", format!("{}.timer", watchdog::UNIT)),
            ("MAINTENANCE_TIMER", format!("{}.timer", maintenance::UNIT)),
            ("BACKUP_TIMER", format!("{}.timer", backups::BACKUP_UNIT)),
            ("VERIFY_TIMER", format!("{}.timer", backups::VERIFY_UNIT)),
        ] {
            assert_eq!(constant(&script, name), want, "{at}: {name}");
        }
    }
}

/// The script compares `coolify-dbhost version` with this line, built from the version it expects.
#[test]
fn the_agent_prints_the_version_line_the_script_expects() {
    let out = Command::new(env!("CARGO_BIN_EXE_coolify-dbhost"))
        .arg("version")
        .output()
        .unwrap();
    assert!(out.status.success());
    let v = coolify_dbhost::VERSION;
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim_end(),
        format!("coolify-dbhost {v} (coolify-dbhost@{v})")
    );
    for (path, script) in scripts() {
        assert!(
            script.contains(r#"want="coolify-dbhost $expected (coolify-dbhost@$expected)""#),
            "{}",
            path.display()
        );
    }
}
