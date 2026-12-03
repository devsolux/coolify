//! The `my.cnf` of the managed MySQL: database-deployer's `scripts/generate-mycnf.sh`, sized for the server's RAM
//! and CPUs and the expected number of databases.

use crate::config::{Config, HostFacts, clamp};

/// `CHUNK_MB`: `innodb_buffer_pool_chunk_size`.
pub const CHUNK_MB: i64 = 128;

/// The calculated values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizing {
    pub ram: i64,
    pub cpus: i64,
    pub pool: i64,
    pub instances: i64,
    pub connections: i64,
    pub tables: i64,
    pub definitions: i64,
    pub open_tables: i64,
    pub open_files: i64,
    pub redo: i64,
    pub temptable: i64,
    pub thread_cache: i64,
    pub io_max: i64,
    pub purge: i64,
    pub digests: i64,
    pub instrumentation: &'static str,
    pub log_buffer: i64,
    pub primary_key: &'static str,
}

/// `die "the buffer pool (… MB) exceeds 80% of the host RAM (… MB)"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolTooLarge {
    pub pool: i64,
    pub ram: i64,
}

impl std::fmt::Display for PoolTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the buffer pool ({} MB) exceeds 80% of the host RAM ({} MB)",
            self.pool, self.ram
        )
    }
}

impl std::error::Error for PoolTooLarge {}

/// The sizing of `generate-mycnf.sh` for a resolved configuration.
pub fn sizing(c: &Config, facts: &HostFacts) -> Result<Sizing, PoolTooLarge> {
    let ram = facts.ram_mb;
    let cpus = facts.cpus;

    // Buffer pool: a share of the host RAM, aligned to instances x chunk size.
    let mut pool = if c.get("MYSQL_BUFFER_POOL_MB") == "auto" {
        ram * c.int("MYSQL_BUFFER_POOL_PERCENT") / 100
    } else {
        c.int("MYSQL_BUFFER_POOL_MB")
    };
    if pool > ram * 80 / 100 {
        return Err(PoolTooLarge { pool, ram });
    }
    if pool < 256 {
        pool = 256;
    }
    // One instance per GB, not more than one per vCPU, at most 16, as a power of two.
    let mut limit = clamp(pool / 1024, 1, 16);
    if limit > cpus {
        limit = cpus;
    }
    let mut instances = 1;
    while instances * 2 <= limit {
        instances *= 2;
    }
    if pool < 1024 {
        instances = 1;
    }
    let unit = CHUNK_MB * instances;
    pool = pool / unit * unit;
    if pool < CHUNK_MB {
        pool = CHUNK_MB;
    }

    // Connections: 20 per GB of RAM, fewer when PostgreSQL shares the server.
    let connections = if c.get("MYSQL_MAX_CONNECTIONS") == "auto" {
        let per_gb = if c.postgres_enabled() { 14 } else { 20 };
        clamp(ram * per_gb / 1024, 100, 2000)
    } else {
        c.int("MYSQL_MAX_CONNECTIONS")
    };

    // Table caches for many databases.
    let expected = c.int("MYSQL_EXPECTED_DATABASES");
    let tables = expected * c.int("MYSQL_TABLES_PER_DATABASE");
    let definitions = clamp(tables + 2000, 2000, clamp(ram * 4, 4000, 200_000));
    // Open handlers: about 12 KB each, at most a twentieth of the RAM beside the buffer pool, a thirtieth beside
    // PostgreSQL.
    let handler_share = if c.postgres_enabled() { 30 } else { 20 };
    let handler_cap = clamp((ram - pool) * 1024 / handler_share / 12, 2000, 262_144);
    let open_tables = clamp(tables * 3 / 2 + connections * 4, 2000, handler_cap);
    let open_files = clamp(open_tables * 2 + connections * 2 + 8192, 65536, 1_048_576);

    // Redo log, temporary tables, threads.
    let redo = clamp(pool / 2, 256, 8192);
    let temptable = clamp(pool / 4, 64, 2048);
    let thread_cache = clamp(connections / 4 + 8, 16, 256);
    let io_max = c.int("MYSQL_IO_CAPACITY") * 2;
    let purge = if cpus >= 8 {
        4
    } else if cpus >= 4 {
        2
    } else {
        1
    };
    let digests = clamp(5000 + expected * 50, 10000, 40000);
    // The instrumentation costs 150 to 250 MB, which a small shared server needs elsewhere.
    let instrumentation = if ram < 12000 { "OFF" } else { "ON" };
    let log_buffer = if pool < 2048 { 16 } else { 64 };
    let primary_key = if c.get("MYSQL_REQUIRE_PRIMARY_KEY") == "false" {
        "OFF"
    } else {
        "ON"
    };
    Ok(Sizing {
        ram,
        cpus,
        pool,
        instances,
        connections,
        tables,
        definitions,
        open_tables,
        open_files,
        redo,
        temptable,
        thread_cache,
        io_max,
        purge,
        digests,
        instrumentation,
        log_buffer,
        primary_key,
    })
}

/// The file.
pub fn render(c: &Config, facts: &HostFacts) -> Result<String, PoolTooLarge> {
    let s = sizing(c, facts)?;
    let expected = c.get("MYSQL_EXPECTED_DATABASES");
    let per_db = c.get("MYSQL_TABLES_PER_DATABASE");
    let io = c.get("MYSQL_IO_CAPACITY");
    let binlog = c.get("MYSQL_BINLOG_EXPIRE_SECONDS");
    Ok(format!(
        r#"# Managed by coolify-dbhost. Local changes are overwritten; change the settings in coolify-rs.
# Host: {ram} MB RAM, {cpus} vCPU. Sized for {expected} databases with {per_db} tables each.

[mysqld]
# --- Identity and network ---
server_id                              = 1
skip_name_resolve                      = ON
mysqlx                                 = OFF
local_infile                           = OFF
default_time_zone                      = '+00:00'
character_set_server                   = utf8mb4
collation_server                       = utf8mb4_0900_ai_ci
max_allowed_packet                     = 64M
sql_require_primary_key                = {primary_key}

# --- Administrative interface: reachable only inside the container, not limited by max_connections ---
admin_address                          = 127.0.0.1
admin_port                             = 33062
create_admin_listener_thread           = ON

# --- TLS: clients without encryption are rejected (the local socket counts as secure) ---
require_secure_transport               = ON
tls_version                            = TLSv1.2,TLSv1.3
ssl_ca                                 = /etc/mysql/tls/ca.pem
ssl_cert                               = /etc/mysql/tls/server-cert.pem
ssl_key                                = /etc/mysql/tls/server-key.pem

# --- Connections ---
max_connections                        = {connections}
max_connect_errors                     = 100000
back_log                               = 1024
thread_cache_size                      = {thread_cache}
wait_timeout                           = 1800
interactive_timeout                    = 1800
net_read_timeout                       = 60
net_write_timeout                      = 120
connect_timeout                        = 15
lock_wait_timeout                      = 300

# --- InnoDB memory ---
innodb_buffer_pool_size                = {pool}M
innodb_buffer_pool_chunk_size          = {chunk}M
innodb_buffer_pool_instances           = {instances}
innodb_buffer_pool_dump_at_shutdown    = ON
innodb_buffer_pool_load_at_startup     = ON
innodb_buffer_pool_dump_pct            = 40
innodb_log_buffer_size                 = {log_buffer}M

# --- InnoDB durability and IO ---
innodb_flush_log_at_trx_commit         = 1
sync_binlog                            = 1
innodb_flush_method                    = O_DIRECT
innodb_doublewrite                     = ON
innodb_redo_log_capacity               = {redo}M
innodb_io_capacity                     = {io}
innodb_io_capacity_max                 = {io_max}
innodb_flush_neighbors                 = 0
innodb_purge_threads                   = {purge}
innodb_print_all_deadlocks             = ON
innodb_lock_wait_timeout               = 30
innodb_rollback_on_timeout             = ON
innodb_stats_on_metadata               = OFF

# --- Table caches: {tables} expected tables ---
table_definition_cache                 = {definitions}
table_open_cache                       = {open_tables}
table_open_cache_instances             = 16
innodb_open_files                      = {open_tables}
open_files_limit                       = {open_files}

# --- Per-session memory: small on purpose, it is multiplied by max_connections ---
sort_buffer_size                       = 512K
join_buffer_size                       = 512K
read_buffer_size                       = 256K
read_rnd_buffer_size                   = 512K
tmp_table_size                         = 64M
max_heap_table_size                    = 64M
temptable_max_ram                      = {temptable}M

# --- Binary log: point-in-time recovery with a bounded disk footprint. GTID stays off: a single server does not need
#     it, and with it every mysqldump of a project account would need global privileges. ---
log_bin                                = mysql-bin
binlog_row_image                       = FULL
max_binlog_size                        = 256M
binlog_expire_logs_seconds             = {binlog}
binlog_expire_logs_auto_purge          = ON
binlog_cache_size                      = 128K
log_bin_trust_function_creators        = ON

# --- Logging ---
log_error_verbosity                    = 2
slow_query_log                         = ON
slow_query_log_file                    = /var/log/mysql/slow.log
long_query_time                        = 1
log_slow_extra                         = ON
log_output                             = FILE
log_timestamps                         = UTC

# --- Performance schema: statement digests without the expensive wait and stage instruments ---
performance_schema                     = {instrumentation}
performance_schema_digests_size        = {digests}
performance-schema-instrument          = 'wait/synch/%=OFF'
performance-schema-instrument          = 'wait/lock/metadata/sql/mdl=ON'
performance-schema-instrument          = 'stage/%=OFF'
performance-schema-consumer-events-statements-history-long = OFF
performance-schema-consumer-events-waits-current           = OFF
performance-schema-consumer-events-stages-current          = OFF
"#,
        ram = s.ram,
        cpus = s.cpus,
        primary_key = s.primary_key,
        connections = s.connections,
        thread_cache = s.thread_cache,
        pool = s.pool,
        chunk = CHUNK_MB,
        instances = s.instances,
        log_buffer = s.log_buffer,
        redo = s.redo,
        io_max = s.io_max,
        purge = s.purge,
        tables = s.tables,
        definitions = s.definitions,
        open_tables = s.open_tables,
        open_files = s.open_files,
        temptable = s.temptable,
        instrumentation = s.instrumentation,
        digests = s.digests,
    ))
}
