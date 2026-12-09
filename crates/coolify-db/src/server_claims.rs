//! What the running resources of a server declare about memory and CPU, for the capacity line of
//! a service's start (ADR 0019 §3). Read-only; coolify-rs's own, upstream has no such query.
//!
//! A resource counts while its last known status is running, starting, restarting or degraded.
//! Applications count on their destination's server and on the servers of their additional
//! destinations; standalone databases on their destination's server; services on `server_id`.
//! Swarm destinations do not count.

use crate::{Db, DbResult};

/// The statuses that count, as the first part of a `status:health` value.
macro_rules! up {
    ($column:literal) => {
        concat!(
            "split_part(",
            $column,
            ", ':', 1) IN ('running', 'starting', 'restarting', 'degraded')"
        )
    };
}

macro_rules! databases {
    ($($table:literal),*) => {
        concat!($(
            "SELECT 'database', name, limits_memory, limits_memory_reservation, limits_cpus FROM ",
            $table,
            " WHERE deleted_at IS NULL AND destination_type = 'App\\Models\\StandaloneDocker' \
              AND destination_id IN (SELECT id FROM standalone_dockers WHERE server_id = $1) AND ",
            up!("status"),
            " UNION ALL ",
        )*)
    };
}

const COLUMN_CLAIMS: &str = concat!(
    databases!(
        "standalone_postgresqls",
        "standalone_redis",
        "standalone_mongodbs",
        "standalone_mysqls",
        "standalone_mariadbs",
        "standalone_keydbs",
        "standalone_dragonflies",
        "standalone_clickhouses",
        "standalone_sqlites"
    ),
    "SELECT 'application', a.name, a.limits_memory, a.limits_memory_reservation, a.limits_cpus \
     FROM applications a WHERE a.deleted_at IS NULL AND ((a.destination_type = 'App\\Models\\StandaloneDocker' \
     AND a.destination_id IN (SELECT id FROM standalone_dockers WHERE server_id = $1) AND ",
    up!("a.status"),
    ") OR EXISTS (SELECT 1 FROM additional_destinations ad WHERE ad.application_id = a.id \
     AND ad.server_id = $1 AND ",
    up!("ad.status"),
    ")) ORDER BY 1, 2"
);

const SERVICE_CLAIMS: &str = concat!(
    "SELECT s.id, s.name, s.docker_compose, ARRAY(\
     SELECT p.name FROM service_applications p WHERE p.service_id = s.id AND p.deleted_at IS NULL \
     AND NOT p.is_removed_from_compose AND ",
    up!("p.status"),
    " UNION ALL SELECT p.name FROM service_databases p WHERE p.service_id = s.id AND p.deleted_at IS NULL \
     AND NOT p.is_removed_from_compose AND ",
    up!("p.status"),
    " ORDER BY 1) FROM services s WHERE s.server_id = $1 AND s.deleted_at IS NULL AND s.id <> $2 \
     ORDER BY s.id"
);

/// A running application or standalone database and its `limits_*` columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnClaim {
    /// `application` or `database`.
    pub kind: String,
    pub name: String,
    pub limits_memory: String,
    pub limits_memory_reservation: String,
    pub limits_cpus: String,
}

/// A service with running containers, its stored Compose file and the names of those containers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceClaim {
    pub id: i64,
    pub name: String,
    pub docker_compose: Option<String>,
    pub running: Vec<String>,
}

/// The running applications and standalone databases of a server.
pub async fn column_claims(db: &Db, server_id: i64) -> DbResult<Vec<ColumnClaim>> {
    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(COLUMN_CLAIMS)
        .bind(server_id)
        .fetch_all(db.pool())
        .await?;
    Ok(rows
        .into_iter()
        .map(
            |(kind, name, limits_memory, limits_memory_reservation, limits_cpus)| ColumnClaim {
                kind,
                name,
                limits_memory,
                limits_memory_reservation,
                limits_cpus,
            },
        )
        .collect())
}

/// The services of a server other than `except` that have running containers.
pub async fn service_claims(db: &Db, server_id: i64, except: i64) -> DbResult<Vec<ServiceClaim>> {
    let rows: Vec<(i64, String, Option<String>, Vec<String>)> = sqlx::query_as(SERVICE_CLAIMS)
        .bind(server_id)
        .bind(except)
        .fetch_all(db.pool())
        .await?;
    Ok(rows
        .into_iter()
        .filter(|r| !r.3.is_empty())
        .map(|(id, name, docker_compose, running)| ServiceClaim {
            id,
            name,
            docker_compose,
            running,
        })
        .collect())
}
