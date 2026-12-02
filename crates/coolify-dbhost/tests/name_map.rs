//! The agent's names follow `compat/dbhost/name-map.toml` (ADR 0016, section 10): its path constants are the
//! map's new names, and nothing the agent writes on a host carries a deployer name the map renames.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use coolify_dbhost::paths;
use serde::Deserialize;

#[derive(Deserialize)]
struct Rename {
    deployer: String,
    dbhost: String,
}

#[derive(Deserialize)]
struct NameMap {
    source_rev: String,
    path: Vec<Rename>,
    unit: Vec<Rename>,
    command: Vec<Rename>,
    key: Vec<Rename>,
    removed_keys: Vec<String>,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn map() -> NameMap {
    let text =
        std::fs::read_to_string(root().join("compat/dbhost/name-map.toml")).expect("name-map.toml");
    toml::from_str(&text).expect("name-map.toml parses")
}

#[test]
fn path_constants_are_the_new_names() {
    let m = map();
    assert_eq!(m.source_rev, "a917bde");
    let new = |old: &str| {
        m.path
            .iter()
            .find(|r| r.deployer == old)
            .map(|r| r.dbhost.clone())
            .unwrap_or_else(|| panic!("{old} is not in the name map"))
    };
    assert_eq!(paths::ETC_DIR, new("/etc/database-deployer"));
    assert_eq!(paths::STATE_DIR, new("/var/lib/database-deployer"));
    assert_eq!(paths::LIB_DIR, new("/usr/local/lib/database-deployer"));
    assert!(paths::AGENT.starts_with(paths::LIB_DIR));
}

#[test]
fn every_rename_is_complete() {
    let m = map();
    for r in m.path.iter().chain(&m.unit).chain(&m.command).chain(&m.key) {
        assert!(!r.deployer.is_empty() && !r.dbhost.is_empty());
        assert_ne!(r.deployer, r.dbhost);
        assert!(
            !r.dbhost.contains("database-deployer"),
            "{} keeps the old name",
            r.dbhost
        );
    }
    for k in &m.key {
        assert!(k.deployer.starts_with("STRATO_S3_") && k.dbhost.starts_with("BACKUP_S3_"));
    }
    assert!(m.removed_keys.iter().any(|k| k == "CONSOLE_ENABLED"));
}

/// Files the agent installs on a host (templates, units, drop-ins) live under `apps/coolify-dbhost/assets`.
#[test]
fn no_asset_carries_a_deployer_name() {
    let m = map();
    let dir = root().join("apps/coolify-dbhost/assets");
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            assert!(
                !text.contains("database-deployer"),
                "{} names database-deployer",
                p.display()
            );
            for u in &m.unit {
                let old = format!("{}.service", u.deployer.trim_end_matches('@'));
                assert!(!text.contains(&old), "{} names the unit {old}", p.display());
            }
            for k in &m.key {
                assert!(
                    !text.contains(&k.deployer),
                    "{} names {}",
                    p.display(),
                    k.deployer
                );
            }
        }
    }
}
