//! The memory and disk budget of a server. What MySQL and
//! PostgreSQL take, and how many Redis fit beside them.

use serde::{Deserialize, Serialize};

use crate::config::{Config, HostFacts};
use crate::mycnf;

/// System, Docker, SSH, Coolify's Sentinel and the health checks, in MB. A shared host's budget leaves them out already.
pub const SYSTEM_MB: i64 = 600;
/// MySQL beside its buffer pool: connections and caches.
pub const MYSQL_OVERHEAD_MB: i64 = 350;
/// PostgreSQL beside `shared_buffers`: its processes, and 8 MB for each of 50 connections in use.
pub const POSTGRES_OVERHEAD_MB: i64 = 150;
pub const POSTGRES_BUDGET_CONNECTIONS: i64 = 50;
pub const POSTGRES_MB_PER_CONNECTION: i64 = 8;

/// A shared host's part of the server (ADR 0021): the server's whole memory, and the share of it the plan's `ram` is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    pub server_ram: i64,
    pub percent: i64,
}

/// The plan, with the fields of `coolify-dbhost capacity --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub ram: i64,
    pub cpus: i64,
    pub disk: i64,
    pub system: i64,
    pub mysql: i64,
    pub pool: i64,
    pub postgresql: i64,
    pub shared_buffers: i64,
    pub cache: i64,
    pub left: i64,
    pub redis_limit: i64,
    pub redis_count: i64,
    pub disk_data: i64,
    pub disk_backups: i64,
    /// Not in the JSON: what the text shows.
    pub disk_system: i64,
    pub disk_free: i64,
    pub backup_server_days: i64,
    pub mysql_enabled: bool,
    pub postgres_enabled: bool,
    /// A shared host's part of the server; absent on a dedicated host, whose plan is the whole server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<Share>,
}

/// The plan for a resolved configuration. An oversized MySQL buffer pool is refused.
pub fn plan(c: &Config, facts: &HostFacts) -> Result<Plan, mycnf::PoolTooLarge> {
    let ram = c.memory_mb(facts);
    let system = if c.shared() { 0 } else { SYSTEM_MB };
    let (mut mysql, mut pool, mut postgresql, mut shared) = (0, 0, 0, 0);
    if c.mysql_enabled() {
        pool = mycnf::sizing(c, facts)?.pool;
        mysql = pool + MYSQL_OVERHEAD_MB;
    }
    if c.postgres_enabled() {
        shared = ram * c.int("POSTGRES_SHARED_BUFFERS_PERCENT") / 100;
        postgresql = shared
            + POSTGRES_OVERHEAD_MB
            + POSTGRES_BUDGET_CONNECTIONS * POSTGRES_MB_PER_CONNECTION;
    }
    let cache = ram * 10 / 100;
    let left = ram - system - mysql - postgresql - cache;
    let redis_limit = c.int("REDIS_MEMORY_MB");
    let redis_count = if left > 0 && redis_limit > 0 {
        left / redis_limit
    } else {
        0
    };

    // Disk: 20% stay free; the backups on this server need about a third of what is left.
    let disk = facts.disk_gb;
    let usable = disk * 80 / 100;
    // A shared host makes no swap file.
    let swap = if c.shared() {
        0
    } else {
        (c.int("SWAP_SIZE_MB") + 512) / 1024
    };
    let backups = if c.local_enabled() {
        (usable - 10 - swap) / 3
    } else {
        0
    };
    let data = usable - 10 - swap - backups;
    Ok(Plan {
        ram,
        cpus: facts.cpus,
        disk,
        system,
        mysql,
        pool,
        postgresql,
        shared_buffers: shared,
        cache,
        left,
        redis_limit,
        redis_count,
        disk_data: data,
        disk_backups: backups,
        disk_system: 10 + swap,
        disk_free: disk - usable,
        backup_server_days: c.int("BACKUP_SERVER_DAYS"),
        mysql_enabled: c.mysql_enabled(),
        postgres_enabled: c.postgres_enabled(),
        share: c.shared().then(|| Share {
            server_ram: facts.ram_mb,
            percent: c.memory_percent(),
        }),
    })
}

impl Plan {
    /// Whether one Redis with the default limit still fits.
    pub fn room_for_redis(&self) -> bool {
        self.left >= self.redis_limit
    }

    /// The plan as text, for `coolify-dbhost capacity`.
    pub fn text(&self) -> String {
        let mut out = match &self.share {
            None => format!(
                "Server: {} MB RAM, {} vCPU, {} GB disk\n\nMemory\n",
                self.ram, self.cpus, self.disk
            ),
            Some(s) => format!(
                "Server: {} MB RAM, {} vCPU, {} GB disk, shared with Coolify\n\nMemory for the databases: {} MB ({}%)\n",
                s.server_ram, self.cpus, self.disk, self.ram, s.percent
            ),
        };
        let mb = |out: &mut String, label: &str, v: i64| {
            out.push_str(&format!("  {label:<56} {v:>6} MB\n"))
        };
        let gb = |out: &mut String, label: &str, v: i64| {
            out.push_str(&format!("  {label:<56} {v:>6} GB\n"))
        };
        if self.share.is_none() {
            mb(&mut out, "System, Docker, SSH, health checks", self.system);
        }
        if self.mysql_enabled {
            mb(
                &mut out,
                &format!("Managed MySQL (buffer pool {} MB)", self.pool),
                self.mysql,
            );
        }
        if self.postgres_enabled {
            mb(
                &mut out,
                &format!(
                    "Managed PostgreSQL (shared_buffers {} MB, {POSTGRES_BUDGET_CONNECTIONS} connections)",
                    self.shared_buffers
                ),
                self.postgresql,
            );
        }
        mb(&mut out, "File cache for both", self.cache);
        mb(&mut out, "Left for Redis", self.left);
        out.push_str(&format!(
            "  {:<56} {:>6}\n\n",
            format!("Redis with the default limit of {} MB", self.redis_limit),
            self.redis_count
        ));
        out.push_str("Disk\n");
        if self.share.is_none() {
            gb(&mut out, "System, images and swap", self.disk_system);
        } else {
            gb(&mut out, "System and images", self.disk_system);
        }
        gb(&mut out, "Kept free (20%)", self.disk_free);
        gb(
            &mut out,
            &format!(
                "Backups of the last {} days on this server",
                self.backup_server_days
            ),
            self.disk_backups,
        );
        gb(
            &mut out,
            if self.share.is_none() {
                "Left for the data of all databases, WAL and binary logs"
            } else {
                "Left for the databases' data and logs, Coolify and its applications"
            },
            self.disk_data,
        );
        out
    }

    /// The warning when nothing is left for Redis.
    pub fn warning(&self) -> Option<&'static str> {
        (!self.room_for_redis()).then_some(
            "no memory is left for Redis; lower MYSQL_BUFFER_POOL_PERCENT or POSTGRES_SHARED_BUFFERS_PERCENT",
        )
    }
}
