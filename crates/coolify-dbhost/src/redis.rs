//! Redis of the projects: database-deployer's `lib/redis.sh` and `compose/redis`, without I/O. Each project has a
//! Redis of its own, in its own container.
//!
//! A project is the directory `/data/redis/NAME`:
//!
//! - `project.conf`: `MEMORY_MB`, `CACHE` (`true` or `false`), `PORT` (the published TLS port, or empty) and `SOURCES`
//!   (who may use it);
//! - `password`: of the application, generated once (the user `default`, so a plain AUTH password works);
//! - `admin_password`: of the user `deployer`, for backups, the health of the data and password changes;
//! - `conf/redis.conf`: generated, with only the SHA-256 of both passwords;
//! - `tls/`, `data/`, `compose.yaml`, and `compose.public.yaml` while a port is open.
//!
//! The application may use every command but the administrative ones. Without "cache" the data is durable: an
//! append-only file, written every second, and no key is evicted; as a cache nothing is written to disk and the least
//! recently used keys give way.

use serde::Serialize;

use crate::config::{is_source, valid_project_name};
use crate::paths::{CA_CONTAINER_PATH, CA_HOST_PATH, NETWORK};

/// Where the Redis of the projects live.
pub const REDIS_HOME: &str = "/data/redis";
/// The port without TLS inside the container, on the `databases` network only.
pub const REDIS_PORT: u16 = 6379;
/// The TLS port inside the container; a published port leads here.
pub const REDIS_TLS_PORT: u16 = 6380;
/// The smallest and largest memory limits, in MB (`^[1-9][0-9]{1,5}$`).
pub const MIN_MEMORY_MB: u32 = 10;
pub const MAX_MEMORY_MB: u32 = 999_999;
/// A durable Redis must load all of its data again after a new limit: at most this share of the limit may be in use.
pub const RESIZE_PERCENT: u64 = 60;

/// `redis_container NAME`.
pub fn container(project: &str) -> String {
    format!("redis-{project}")
}

/// `redis_dir NAME`.
pub fn dir(project: &str) -> String {
    format!("{REDIS_HOME}/{project}")
}

/// The Redis of a project, as `load_redis` reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RedisProject {
    pub name: String,
    pub memory_mb: u32,
    pub cache: bool,
    /// The published TLS port; `None` while it is reachable on this server only.
    pub port: Option<u16>,
    pub sources: Vec<String>,
}

fn valid_memory(mb: u32) -> bool {
    (MIN_MEMORY_MB..=MAX_MEMORY_MB).contains(&mb)
}

impl RedisProject {
    /// A new Redis: reachable on this server only.
    pub fn new(name: &str, memory_mb: u32, cache: bool) -> Result<Self, String> {
        if !valid_project_name(name) {
            return Err("a project name has 2 to 24 lower-case letters, digits and dashes, starts with a letter and is not reserved".into());
        }
        if !valid_memory(memory_mb) {
            return Err(format!(
                "the memory limit is {MIN_MEMORY_MB} to {MAX_MEMORY_MB} MB"
            ));
        }
        Ok(Self {
            name: name.to_owned(),
            memory_mb,
            cache,
            port: None,
            sources: Vec::new(),
        })
    }

    /// `load_redis`: `project.conf` of project `name`.
    pub fn parse(name: &str, conf: &str) -> Result<Self, String> {
        let value = |key: &str| {
            conf.lines()
                .filter_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .next_back()
                .unwrap_or("")
                .to_owned()
        };
        let damaged = || format!("the registry entry of Redis '{name}' is damaged");
        let memory = value("MEMORY_MB");
        let memory_mb: u32 = memory.parse().map_err(|_| damaged())?;
        if !valid_memory(memory_mb) || memory.starts_with('0') {
            return Err(damaged());
        }
        let cache = match value("CACHE").as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(damaged()),
        };
        let port_text = value("PORT");
        let port = if port_text.is_empty() {
            None
        } else {
            let p: u16 = port_text.parse().map_err(|_| damaged())?;
            if p < 1000 || port_text.starts_with('0') {
                return Err(damaged());
            }
            Some(p)
        };
        let sources: Vec<String> = value("SOURCES")
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if sources.iter().any(|s| !is_source(s)) {
            return Err(damaged());
        }
        Ok(Self {
            name: name.to_owned(),
            memory_mb,
            cache,
            port,
            sources,
        })
    }

    /// `save_redis_registry`.
    pub fn render(&self) -> String {
        format!(
            "MEMORY_MB={}\nCACHE={}\nPORT={}\nSOURCES={}",
            self.memory_mb,
            self.cache,
            self.port.map(|p| p.to_string()).unwrap_or_default(),
            self.sources.join(" ")
        )
    }

    pub fn container(&self) -> String {
        container(&self.name)
    }

    /// `maxmemory`: 70% of the container's limit, because a background save forks and copy-on-write needs room.
    pub fn maxmemory_mb(&self) -> u32 {
        self.memory_mb * 70 / 100
    }

    /// `redis_conf`: with the SHA-256 of the application's and the agent's passwords.
    pub fn conf(&self, password_sha256: &str, admin_sha256: &str) -> String {
        let mut out = format!(
            "# Written by coolify-dbhost for project {name}. Changes are overwritten.\n\
             bind * -::*\n\
             protected-mode yes\n\
             port {REDIS_PORT}\n\
             tls-port {REDIS_TLS_PORT}\n\
             tls-cert-file /tls/server-cert.pem\n\
             tls-key-file /tls/server-key.pem\n\
             tls-ca-cert-file /tls/ca.pem\n\
             tls-auth-clients no\n\
             tls-protocols \"TLSv1.2 TLSv1.3\"\n\
             tcp-keepalive 60\n\
             timeout 0\n\
             dir /data\n\
             loglevel notice\n\
             maxmemory {max}mb\n\
             maxclients 2000\n\
             enable-protected-configs no\n\
             enable-debug-command no\n\
             enable-module-command no\n\
             \n\
             # The application: every command except the administrative ones. The agent: everything.\n\
             user default on #{password_sha256} ~* &* +@all -@admin +config|get\n\
             user deployer on #{admin_sha256} ~* &* +@all\n",
            name = self.name,
            max = self.maxmemory_mb(),
        );
        if self.cache {
            out.push_str("\n# A cache: nothing is written to disk, old keys give way.\nmaxmemory-policy allkeys-lru\nappendonly no\nsave \"\"\n");
        } else {
            out.push_str("\n# Durable: every write is in the append-only file within a second; snapshots for the backups.\nmaxmemory-policy noeviction\nappendonly yes\nappendfsync everysec\nauto-aof-rewrite-percentage 100\nauto-aof-rewrite-min-size 64mb\nsave 3600 1 300 100\n");
        }
        out
    }

    /// `compose.yaml` (`compose/redis/compose.yaml.tmpl`).
    pub fn compose(&self, image: &str) -> String {
        let c = self.container();
        let name = &self.name;
        let dir = dir(name);
        let mem = self.memory_mb;
        format!(
            r#"# Redis of project {name}, written by coolify-dbhost. Change it in coolify-rs, not here.
# Containers on this server use {c}:6379 (or 6380 with TLS) on the network "{NETWORK}". No port is published
# unless outside access was opened for certain addresses (compose.public.yaml, TLS only).
name: {c}

services:
  redis:
    image: {image}
    container_name: {c}
    hostname: {c}
    restart: unless-stopped
    user: "999:999"
    command: ["redis-server", "/usr/local/etc/redis/redis.conf"]
    read_only: true
    tmpfs:
      - /tmp
    # Without swap: a Redis that outgrows its limit must be noticed, not slowed down.
    mem_limit: {mem}m
    memswap_limit: {mem}m
    oom_score_adj: -500
    stop_grace_period: 2m
    cap_drop: [ALL]
    security_opt:
      - no-new-privileges:true
    volumes:
      - {dir}/data:/data
      - {dir}/conf/redis.conf:/usr/local/etc/redis/redis.conf:ro
      - {dir}/tls:/tls:ro
    expose:
      - "6379"
      - "6380"
    networks:
      {NETWORK}:
        aliases:
          - {c}
    sysctls:
      net.core.somaxconn: 1024
    # An unauthenticated PING answers NOAUTH: the server is up and accepts commands. No password lives in the container.
    healthcheck:
      test: ["CMD-SHELL", "redis-cli -p 6379 PING 2>&1 | grep -qE '^(PONG|NOAUTH)'"]
      interval: 10s
      timeout: 5s
      retries: 6
      start_period: 5m
      start_interval: 2s
    labels:
      - coolify-dbhost.managed=true
      - coolify-dbhost.engine=redis
      - coolify-dbhost.project={name}
    logging:
      driver: json-file
      options:
        max-size: "10m"
        max-file: "3"

networks:
  {NETWORK}:
    name: {NETWORK}
    external: true
"#
        )
    }

    /// `compose.public.yaml`, while a port is open.
    pub fn compose_public(&self) -> Option<String> {
        self.port.map(|port| {
            format!(
                "# Access from outside for the addresses opened in coolify-rs. TLS only; DB-GUARD in DOCKER-USER drops\n\
                 # every other address.\n\
                 services:\n  redis:\n    ports:\n      - \"{port}:{REDIS_TLS_PORT}\"\n"
            )
        })
    }

    /// `write_redis_connection`: `connection.env`, without the final line break.
    pub fn connection_env(&self, password: &str, public_host: &str) -> String {
        let c = self.container();
        let kind = if self.cache {
            ", a cache: old keys give way, nothing survives a restart"
        } else {
            ", durable: append-only file, no eviction"
        };
        let mut out = format!(
            "# Generated by coolify-dbhost for the Redis of project {name}. Do not edit; change it in coolify-rs.\n\
             # Limit {mem} MB{kind}.\n\
             \n\
             # Containers on this server (attached to the docker network \"{NETWORK}\")\n\
             REDIS_HOST={c}\n\
             REDIS_PORT={REDIS_PORT}\n\
             REDIS_PASSWORD={password}\n\
             REDIS_URL=redis://:{password}@{c}:{REDIS_PORT}/0\n\
             # The same with TLS; verify the server with {CA_HOST_PATH} (mounted read-only at {CA_CONTAINER_PATH}).\n\
             REDIS_TLS_URL=rediss://:{password}@{c}:{REDIS_TLS_PORT}/0",
            name = self.name,
            mem = self.memory_mb,
        );
        if let Some(port) = self.port {
            let host = if public_host.is_empty() {
                "ADDRESS_OF_THIS_SERVER"
            } else {
                public_host
            };
            out.push_str(&format!(
                "\n\n# Applications outside this server, from {} only, with TLS. Copy {CA_HOST_PATH} to the other server.\n\
                 REDIS_PUBLIC_URL=rediss://:{password}@{host}:{port}/0",
                self.sources.join(" ")
            ));
        }
        out
    }
}

/// `redis_resize`'s rule for a durable Redis: the data must fit in 60% of the new limit, so it loads again with room
/// beside it. The smallest limit that would do is in the message.
pub fn fits(used_mb: u64, new_limit_mb: u32) -> Result<(), String> {
    if used_mb * 100 <= u64::from(new_limit_mb) * RESIZE_PERCENT {
        Ok(())
    } else {
        Err(format!(
            "the Redis holds {used_mb} MB and needs a limit of at least {} MB; nothing was changed",
            used_mb * 100 / RESIZE_PERCENT + 1
        ))
    }
}

/// Room for a new Redis beside the others, in the memory the capacity plan leaves for Redis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Room {
    /// The new Redis fits.
    pub fits: bool,
    /// How many more of the same limit fit after it.
    pub more: u64,
}

/// [`Room`] for a Redis of `new_mb` beside Redis with `limits`, in `left_mb` of memory.
pub fn room(left_mb: i64, limits: &[u64], new_mb: u32) -> Room {
    let taken = limits.iter().fold(0_i64, |sum, l| {
        sum.saturating_add(i64::try_from(*l).unwrap_or(i64::MAX))
    });
    let free = left_mb.saturating_sub(taken);
    let new = i64::from(new_mb.max(1));
    if free < new {
        return Room {
            fits: false,
            more: 0,
        };
    }
    Room {
        fits: true,
        more: u64::try_from((free - new) / new).unwrap_or(0),
    }
}

/// `redis_next_port`: the first port from `base` that no other project, no engine and no listener uses.
pub fn next_port(base: u16, taken: &[u16], busy: &dyn Fn(u16) -> bool) -> Result<u16, String> {
    let mut port = base;
    while taken.contains(&port) || busy(port) {
        port = port.saturating_add(1);
        if port > 65_000 {
            return Err("no free port above REDIS_PUBLIC_PORT_BASE".into());
        }
    }
    Ok(port)
}

/// `used_memory` of `INFO memory`, in whole MB rounded up as the deployer counts it.
pub fn used_mb(info: &str) -> Option<u64> {
    used_bytes(info).map(|b| b / 1_048_576 + 1)
}

/// `used_memory` of `INFO memory`, in bytes.
pub fn used_bytes(info: &str) -> Option<u64> {
    info.lines()
        .map(|l| l.trim_end_matches('\r'))
        .find_map(|l| l.strip_prefix("used_memory:"))
        .and_then(|v| v.trim().parse().ok())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_round_trips_and_refuses_damage() {
        let mut r = RedisProject::new("shop", 256, false).unwrap();
        assert_eq!(r.render(), "MEMORY_MB=256\nCACHE=false\nPORT=\nSOURCES=");
        assert_eq!(RedisProject::parse("shop", &r.render()).unwrap(), r);
        r.port = Some(26379);
        r.sources = vec!["198.51.100.0/24".into(), "203.0.113.7".into()];
        assert_eq!(
            r.render(),
            "MEMORY_MB=256\nCACHE=false\nPORT=26379\nSOURCES=198.51.100.0/24 203.0.113.7"
        );
        assert_eq!(RedisProject::parse("shop", &r.render()).unwrap(), r);
        for bad in [
            "MEMORY_MB=5\nCACHE=false\n",
            "MEMORY_MB=0256\nCACHE=false\n",
            "MEMORY_MB=256\nCACHE=yes\n",
            "MEMORY_MB=256\nCACHE=false\nPORT=80\n",
            "MEMORY_MB=256\nCACHE=false\nSOURCES=0.0.0.0/0\n",
        ] {
            assert!(RedisProject::parse("shop", bad).is_err(), "{bad}");
        }
        assert!(RedisProject::new("shop", 9, false).is_err());
        assert!(RedisProject::new("Shop", 64, false).is_err());
    }

    #[test]
    fn the_configuration_has_the_acl_and_the_durability() {
        let r = RedisProject::new("shop", 256, false).unwrap();
        let conf = r.conf("aa", "bb");
        assert!(conf.contains("\nmaxmemory 179mb\n"));
        assert!(conf.contains("\nuser default on #aa ~* &* +@all -@admin +config|get\nuser deployer on #bb ~* &* +@all\n"));
        assert!(conf.ends_with("appendonly yes\nappendfsync everysec\nauto-aof-rewrite-percentage 100\nauto-aof-rewrite-min-size 64mb\nsave 3600 1 300 100\n"));
        let cache = RedisProject::new("crm", 128, true)
            .unwrap()
            .conf("aa", "bb");
        assert!(cache.ends_with("maxmemory-policy allkeys-lru\nappendonly no\nsave \"\"\n"));
    }

    #[test]
    fn compose_files_follow_the_templates() {
        let mut r = RedisProject::new("shop", 192, false).unwrap();
        let c = r.compose("redis:8-alpine");
        assert!(c.contains("\nname: redis-shop\n"));
        assert!(c.contains("    image: redis:8-alpine\n    container_name: redis-shop\n"));
        assert!(c.contains("    mem_limit: 192m\n    memswap_limit: 192m\n"));
        assert!(c.contains(
            "      - /data/redis/shop/conf/redis.conf:/usr/local/etc/redis/redis.conf:ro\n"
        ));
        assert!(c.contains("      - coolify-dbhost.project=shop\n"));
        assert!(!c.contains("database-deployer"));
        assert_eq!(r.compose_public(), None);
        r.port = Some(26380);
        assert!(
            r.compose_public()
                .unwrap()
                .ends_with("      - \"26380:6380\"\n")
        );
    }

    #[test]
    fn connection_env_names_the_tls_url_and_the_public_one() {
        let pw = "c".repeat(48);
        let mut r = RedisProject::new("shop", 256, true).unwrap();
        let local = r.connection_env(&pw, "");
        assert!(
            local.contains(
                "# Limit 256 MB, a cache: old keys give way, nothing survives a restart.\n"
            )
        );
        assert!(local.ends_with(&format!("REDIS_TLS_URL=rediss://:{pw}@redis-shop:6380/0")));
        r.port = Some(26379);
        r.sources = vec!["198.51.100.0/24".into()];
        let public = r.connection_env(&pw, "db.example.com");
        assert!(public.ends_with(&format!(
            "from 198.51.100.0/24 only, with TLS. Copy /data/client/ca.pem to the other server.\nREDIS_PUBLIC_URL=rediss://:{pw}@db.example.com:26379/0"
        )));
    }

    #[test]
    fn a_new_limit_needs_room_for_the_data() {
        assert!(fits(28, 48).is_ok());
        assert_eq!(
            fits(41, 48).unwrap_err(),
            "the Redis holds 41 MB and needs a limit of at least 69 MB; nothing was changed"
        );
        assert_eq!(
            used_mb("# Memory\r\nused_memory:1048576\r\nused_memory_human:1.00M\r\n"),
            Some(2)
        );
        assert_eq!(used_bytes("used_memory:5\n"), Some(5));
    }

    #[test]
    fn room_counts_what_the_other_redis_leave() {
        assert_eq!(
            room(1900, &[], 256),
            Room {
                fits: true,
                more: 6
            }
        );
        assert_eq!(
            room(1900, &[256, 512], 256),
            Room {
                fits: true,
                more: 3
            }
        );
        assert_eq!(
            room(1900, &[1800], 256),
            Room {
                fits: false,
                more: 0
            }
        );
        assert_eq!(
            room(-50, &[], 64),
            Room {
                fits: false,
                more: 0
            }
        );
    }

    #[test]
    fn ports_skip_what_is_taken() {
        let busy = |p: u16| p == 26381;
        assert_eq!(next_port(26379, &[26379, 26380], &busy).unwrap(), 26382);
        assert_eq!(next_port(26379, &[], &|_| false).unwrap(), 26379);
        assert!(next_port(64_999, &[64_999, 65_000], &|_| false).is_err());
    }
}
