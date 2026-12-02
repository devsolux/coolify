//! The guards (ADR 0016, sections 2 and 3). A database host is a dedicated server: coolify-rs places no
//! Coolify resource on it, starts no proxy there, and neither deletes nor transfers it while it is enrolled.
//!
//! The guards read the schema whether the feature is on or off. Turning the feature off must not make it
//! possible to put a proxy or an application on a database host.

use std::collections::HashSet;

use coolify_db::Db;

use crate::schema;

/// Placing an application, database or service on a database host.
pub const PLACE_REFUSED: &str =
    "This server is a database host. Choose another server for this resource.";
/// Starting or restarting Coolify's proxy on a database host.
pub const PROXY_REFUSED: &str =
    "This server is a database host, so coolify-rs does not start a proxy on it.";
/// Deleting a database host's server.
pub const DELETE_REFUSED: &str =
    "This server is a database host. Remove the database host before you delete the server.";
/// Transferring a database host's server to another team.
pub const TRANSFER_REFUSED: &str =
    "This server is a database host. Remove the database host before you transfer the server.";
/// Installing or reconfiguring Docker during validation: the agent owns `daemon.json` on a database host.
pub const DOCKER_INSTALL_REFUSED: &str = "This server is a database host, so coolify-rs does not install or configure Docker on it. Its agent manages Docker.";
/// Docker cleanup on a database host keeps volumes and networks: the `databases` network must survive while
/// its containers are stopped for maintenance.
pub const PRUNE_KEPT: &str = "Skipped: volumes and networks are not pruned on a database host.";

/// Whether the server is enrolled as a database host, in any state: from the start of enrollment until its
/// removal finished.
pub async fn is_database_host(db: &Db, server_id: i64) -> Result<bool, sqlx::Error> {
    if !schema::exists(db).await? {
        return Ok(false);
    }
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM coolify_rs_dbhosts.hosts WHERE server_id = $1)",
    )
    .bind(server_id)
    .fetch_one(db.pool())
    .await
}

/// The servers enrolled as database hosts, to leave out of the destination pickers.
pub async fn database_host_ids(db: &Db) -> Result<HashSet<i64>, sqlx::Error> {
    if !schema::exists(db).await? {
        return Ok(HashSet::new());
    }
    let ids: Vec<i64> = sqlx::query_scalar("SELECT server_id FROM coolify_rs_dbhosts.hosts")
        .fetch_all(db.pool())
        .await?;
    Ok(ids.into_iter().collect())
}

/// How many hosts are enrolled; startup warns when there are some and the feature is off.
pub async fn host_count(db: &Db) -> Result<i64, sqlx::Error> {
    if !schema::exists(db).await? {
        return Ok(0);
    }
    sqlx::query_scalar("SELECT count(*) FROM coolify_rs_dbhosts.hosts")
        .fetch_one(db.pool())
        .await
}
