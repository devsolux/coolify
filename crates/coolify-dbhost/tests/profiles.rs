//! The reference server profiles of `deploy/`: what coolify-dbhost generates for each server is what its profile
//! expects, and the profile passes its own acceptance rule.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

use coolify_dbhost::config::{Config, HostEnv, HostFacts};
use coolify_dbhost::{capacity, mycnf, pgconf};
use toml::Value;

fn profiles() -> Vec<PathBuf> {
    let deploy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
    let mut found: Vec<PathBuf> = fs::read_dir(deploy)
        .unwrap()
        .map(|e| e.unwrap().path().join("profile.toml"))
        .filter(|p| p.is_file())
        .collect();
    found.sort();
    assert!(!found.is_empty(), "deploy/ has no profile");
    found
}

fn int(v: &Value, path: &str) -> i64 {
    path.split('.')
        .fold(v, |v, k| {
            v.get(k).unwrap_or_else(|| panic!("{path} is missing"))
        })
        .as_integer()
        .unwrap_or_else(|| panic!("{path} is not a number"))
}

/// `name = value` of a generated file, with the file's own spacing removed.
fn setting(file: &str, name: &str) -> String {
    file.lines()
        .find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == name).then(|| v.trim().trim_matches('\'').to_owned())
        })
        .unwrap_or_else(|| panic!("{name} is not in the file"))
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn config(env: &str, facts: &HostFacts) -> Config {
    Config::resolve(&HostEnv::parse(env).unwrap(), facts)
}

#[test]
fn every_profile_matches_what_is_generated() {
    for path in profiles() {
        let p: Value = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let facts = HostFacts {
            ram_mb: int(&p, "server.ram_mb"),
            cpus: int(&p, "server.vcpu"),
            disk_gb: int(&p, "server.disk_gb"),
        };
        let at = |what: &str| format!("{}: {what}", path.display());

        // Every value on auto, both engines on: what the profile's [expected] was generated from.
        let auto = config("", &facts);
        let plan = capacity::plan(&auto, &facts).unwrap();
        let mem = |k: &str| int(&p, &format!("expected.memory_mb.{k}"));
        assert_eq!(plan.system, mem("system"), "{}", at("system"));
        assert_eq!(plan.mysql, mem("mysql"), "{}", at("mysql"));
        assert_eq!(plan.pool, mem("mysql_buffer_pool"), "{}", at("pool"));
        assert_eq!(plan.postgresql, mem("postgresql"), "{}", at("postgresql"));
        assert_eq!(
            plan.shared_buffers,
            mem("postgres_shared_buffers"),
            "{}",
            at("shared_buffers")
        );
        assert_eq!(
            capacity::POSTGRES_BUDGET_CONNECTIONS,
            mem("postgres_budget_connections")
        );
        assert_eq!(plan.cache, mem("file_cache"), "{}", at("cache"));
        assert_eq!(plan.left, mem("left_for_redis"), "{}", at("left"));
        assert_eq!(
            plan.redis_limit,
            mem("redis_limit"),
            "{}",
            at("redis_limit")
        );
        assert_eq!(
            plan.redis_count,
            mem("redis_count"),
            "{}",
            at("redis_count")
        );

        assert_eq!(
            auto.int("SWAP_SIZE_MB"),
            int(&p, "expected.sizing.swap_mb"),
            "{}",
            at("swap")
        );
        assert_eq!(
            auto.int("MYSQL_EXPECTED_DATABASES"),
            int(&p, "expected.sizing.mysql_expected_databases")
        );
        let s3 = "BACKUP_S3_ENABLED=true\nBACKUP_S3_BUCKET=example\nBACKUP_S3_ACCESS_KEY_ID=example\nBACKUP_S3_SECRET_ACCESS_KEY=example\n";
        assert_eq!(
            config(s3, &facts).int("BACKUP_SERVER_DAYS"),
            int(&p, "expected.sizing.backup_server_days_with_s3")
        );
        assert_eq!(
            auto.int("BACKUP_SERVER_DAYS"),
            int(&p, "expected.sizing.backup_server_days_without_s3")
        );

        for (table, env) in [
            ("backups_off_or_s3_only", ""),
            ("backups_on_server", "BACKUP_LOCAL_ENABLED=true\n"),
        ] {
            let plan = capacity::plan(&config(env, &facts), &facts).unwrap();
            let disk = |k: &str| int(&p, &format!("expected.disk_gb.{table}.{k}"));
            assert_eq!(
                plan.disk_system,
                disk("system_images_swap"),
                "{}",
                at(table)
            );
            assert_eq!(plan.disk_free, disk("kept_free"), "{}", at(table));
            assert_eq!(
                plan.disk_backups,
                disk("backups_on_server"),
                "{}",
                at(table)
            );
            assert_eq!(plan.disk_data, disk("data"), "{}", at(table));
        }

        let cnf = mycnf::render(&auto, &facts).unwrap();
        for (k, v) in p["expected"]["mycnf"].as_table().unwrap() {
            assert_eq!(setting(&cnf, k), text(v), "{}", at(&format!("my.cnf {k}")));
        }
        let conf = pgconf::render(&auto, &facts);
        for (k, v) in p["expected"]["postgresql_conf"].as_table().unwrap() {
            assert_eq!(
                setting(&conf, k),
                text(v),
                "{}",
                at(&format!("postgresql.conf {k}"))
            );
        }

        // The acceptance rule.
        assert!(
            plan.left > int(&p, "acceptance.min_left_for_redis_mb"),
            "{}",
            at("left for Redis")
        );
        assert!(
            plan.redis_count >= int(&p, "acceptance.min_redis_count"),
            "{}",
            at("Redis count")
        );
    }
}

/// The profiles coolify-rs carries are the files in `deploy/`: the same hardware and the same recommendations.
#[test]
fn the_built_in_profiles_are_the_files() {
    let files = profiles();
    assert_eq!(files.len(), coolify_dbhost::profiles::PROFILES.len());
    for path in files {
        let id = path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        let p = coolify_dbhost::profiles::PROFILES
            .iter()
            .find(|p| p.id == id)
            .unwrap_or_else(|| panic!("{id} is not built in"));
        let v: Value = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(p.ram_mb, int(&v, "server.ram_mb"));
        assert_eq!(p.cpus, int(&v, "server.vcpu"));
        assert_eq!(p.disk_gb, int(&v, "server.disk_gb"));
        assert_eq!(
            format!(
                "{} {}",
                v["server"]["provider"].as_str().unwrap(),
                v["server"]["plan"].as_str().unwrap()
            ),
            p.name
        );
        let r = &v["recommended"];
        let text = |k: &str| match &r[k] {
            Value::Boolean(b) => b.to_string(),
            Value::Integer(i) => i.to_string(),
            Value::String(s) => s.clone(),
            other => panic!("{k}: {other:?}"),
        };
        let expected = [
            ("MANAGED_MYSQL_ENABLED", text("mysql")),
            ("MANAGED_POSTGRES_ENABLED", text("postgresql")),
            ("POSTGRES_VERSION", text("postgres_version")),
            ("BACKUP_LOCAL_ENABLED", text("backup_local")),
            ("BACKUP_S3_ENABLED", text("backup_s3")),
            ("BACKUP_ONCALENDAR", text("backup_oncalendar")),
            ("MAINTENANCE_ONCALENDAR", text("maintenance_oncalendar")),
            ("SERVER_TIMEZONE", text("server_timezone")),
        ];
        assert_eq!(
            r.as_table().unwrap().len(),
            expected.len(),
            "every recommendation is built in"
        );
        let built: Vec<(String, String)> = p
            .recommended
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let want: Vec<(String, String)> = expected
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        assert_eq!(built, want);
    }
}
