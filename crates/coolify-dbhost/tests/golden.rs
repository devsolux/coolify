//! The generated files against database-deployer's own generators: every case of `compat/dbhost/golden/` holds the
//! deployer's my.cnf, postgresql.conf and capacity plan for its input, renamed (`compat/dbhost/regen-golden.sh`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

use coolify_dbhost::config::{Config, HostEnv, HostFacts};
use coolify_dbhost::{capacity, mycnf, pgconf};

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compat/dbhost/golden")
}

fn facts(dir: &Path) -> HostFacts {
    let text = fs::read_to_string(dir.join("facts.env")).unwrap();
    let get = |name: &str| -> i64 {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{name}=")))
            .unwrap_or_else(|| panic!("{} has no {name}", dir.display()))
            .parse()
            .unwrap()
    };
    HostFacts {
        ram_mb: get("RAM_MB"),
        cpus: get("CPUS"),
        disk_gb: get("DISK_GB"),
    }
}

fn cases() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(golden())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    assert!(dirs.len() >= 6, "the golden cases are missing");
    dirs
}

fn same(case: &Path, file: &str, ours: &str) {
    let want = fs::read_to_string(case.join(file)).unwrap();
    if ours != want {
        let line = ours
            .lines()
            .zip(want.lines())
            .position(|(a, b)| a != b)
            .map_or_else(|| "the length".to_owned(), |n| format!("line {}", n + 1));
        panic!(
            "{}/{file} differs at {line}\n--- ours\n{ours}\n--- database-deployer\n{want}",
            case.display()
        );
    }
}

#[test]
fn every_case_matches_the_deployer() {
    for case in cases() {
        let env = HostEnv::parse(&fs::read_to_string(case.join("input.env")).unwrap()).unwrap();
        let facts = facts(&case);
        let config = Config::resolve(&env, &facts);
        let problems = coolify_dbhost::config::validate(&config);
        assert!(problems.is_empty(), "{}: {problems:?}", case.display());
        same(&case, "my.cnf", &mycnf::render(&config, &facts).unwrap());
        same(&case, "postgresql.conf", &pgconf::render(&config, &facts));
        same(
            &case,
            "capacity.txt",
            &capacity::plan(&config, &facts).unwrap().text(),
        );
    }
}

#[test]
fn the_source_revision_matches_the_name_map() {
    let source = fs::read_to_string(golden().join("SOURCE")).unwrap();
    let map = fs::read_to_string(golden().join("../name-map.toml")).unwrap();
    let rev = source.trim().strip_prefix("database-deployer ").unwrap();
    assert!(
        map.contains(&format!("source_rev = \"{rev}\"")),
        "regenerate the golden files for {rev}"
    );
}
