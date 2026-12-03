//! The generated files against database-deployer's own generators (`compat/dbhost/regen-golden.sh`), renamed:
//!
//! - every case of `compat/dbhost/golden/` holds the deployer's my.cnf, postgresql.conf, pgbackrest.conf and capacity
//!   plan (text and JSON) for its input: the machine matrix and the configuration fixtures;
//! - `compat/dbhost/golden-render/` holds the Redis configuration and Compose files, and the provisioning SQL, of fixed
//!   projects.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

use coolify_dbhost::config::{Config, HostEnv, HostFacts};
use coolify_dbhost::projects::MysqlProject;
use coolify_dbhost::redis::RedisProject;
use coolify_dbhost::{backup, capacity, mycnf, pgconf};

/// The backup key of every case: the test value `regen-golden.sh` gives the deployer.
const KEY: &str = "golden-test-backup-key-not-a-secret-0001";
/// The renderings' passwords, as `regen-golden.sh` sets them, and their SHA-256 (`sha256_of`).
const PASSWORD: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";
const PASSWORD_SHA256: &str = "34c26e154bab5ff544f29f8747a691d0fedd3b8a51655f27d0f585b1b2753970";
const ADMIN_SHA256: &str = "e944e4b688d2c07c7d9fde7b4b1fb0675b090edc8186820199625f4f9976c9d5";

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compat/dbhost/golden")
}

fn rendered() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compat/dbhost/golden-render")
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
    // The 30 machines of the matrix and the configuration fixtures.
    assert!(
        dirs.iter()
            .filter(|d| d
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("matrix-"))
            .count()
            == 30,
        "the machine matrix is missing: run compat/dbhost/regen-golden.sh"
    );
    assert!(dirs.len() >= 38, "the golden cases are missing");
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
        let plan = capacity::plan(&config, &facts).unwrap();
        same(&case, "capacity.txt", &plan.text());
        let pg1 = format!(
            "/var/lib/postgresql/{}/docker",
            config.get("POSTGRES_VERSION")
        );
        same(
            &case,
            "pgbackrest.conf",
            &backup::pgbackrest_conf(&config, Some(KEY), facts.disk_gb, &pg1),
        );
        // `capacity-plan.sh --json`: every field the deployer writes, with its value. The plan has a few more.
        let want: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&fs::read_to_string(case.join("capacity.json")).unwrap()).unwrap();
        let ours = serde_json::to_value(&plan).unwrap();
        for (field, value) in &want {
            assert_eq!(
                ours.get(field),
                Some(value),
                "{}/capacity.json: {field}",
                case.display()
            );
        }
    }
}

fn same_rendering(file: &str, ours: &str) {
    same(&rendered(), file, ours);
}

#[test]
fn the_redis_files_match_the_deployer() {
    let image = Config::resolve(
        &HostEnv::parse("").unwrap(),
        &HostFacts {
            ram_mb: 7923,
            cpus: 4,
            disk_gb: 150,
        },
    )
    .get("REDIS_IMAGE")
    .to_owned();

    let durable = RedisProject::new("web-shop", 256, false).unwrap();
    same_rendering(
        "redis-durable.conf",
        &durable.conf(PASSWORD_SHA256, ADMIN_SHA256),
    );
    same_rendering("redis-durable.compose.yaml", &durable.compose(&image));
    assert_eq!(durable.compose_public(), None);

    let mut cache = RedisProject::new("sessions", 128, true).unwrap();
    cache.port = Some(26380);
    cache.sources = vec!["203.0.113.7/32".into(), "198.51.100.0/24".into()];
    same_rendering(
        "redis-cache-public.conf",
        &cache.conf(PASSWORD_SHA256, ADMIN_SHA256),
    );
    same_rendering("redis-cache-public.compose.yaml", &cache.compose(&image));
    same_rendering(
        "redis-cache-public.compose.public.yaml",
        &cache.compose_public().unwrap(),
    );
}

#[test]
fn the_provisioning_sql_matches_the_deployer() {
    // Both projects are registered, in the order of their names, as `project_names` lists them.
    let accounts = ["acme_admin".to_owned(), "web_shop".to_owned()];
    for (file, project) in [
        ("mysql-single", MysqlProject::new("web-shop", "").unwrap()),
        (
            "mysql-tenants",
            MysqlProject::new("acme", "acme_t_").unwrap(),
        ),
    ] {
        same_rendering(
            &format!("{file}.sql"),
            &project.sql(PASSWORD, false, &accounts),
        );
        same_rendering(
            &format!("{file}-password.sql"),
            &project.sql(PASSWORD, true, &accounts),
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
