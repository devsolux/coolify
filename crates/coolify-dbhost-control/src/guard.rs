//! The guards (ADR 0016, sections 2 and 3). A dedicated database host is a server of its own: coolify-rs places no
//! Coolify resource on it, starts no proxy there, and neither deletes nor transfers it while it is enrolled.
//!
//! A shared host (ADR 0021) is the server coolify-rs runs on. Coolify keeps placing resources there and keeps its
//! proxy, so the placement and proxy guards leave it out; the callers know that server (`Server::isLocalhost()`).
//! It is never deleted or transferred anyway. Its Docker cleanup keeps volumes and networks like every host's, and
//! Coolify's image cleanup runs there without the agent's images ([`AGENT_IMAGES`]).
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

/// The images of a database host's agent, as an extended regular expression over `repository:tag` or
/// `repository@digest`: the agent's own builds (`coolify-dbhost/...`) and the images it pulls. On a shared host
/// (ADR 0021), Coolify's image cleanup keeps running for the applications there and leaves these alone.
pub const AGENT_IMAGES: &str =
    "^(coolify-dbhost/|(restic/restic|mysql|postgres|redis|valkey/valkey)[:@])";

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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use coolify_dbhost::config::{Config, HostEnv, HostFacts};
    use std::io::Write;
    use std::process::{Command, Stdio};

    /// The lines of `images` that `grep -E AGENT_IMAGES` keeps, as the cleanup on the server applies it.
    fn kept(images: &[&str]) -> Vec<String> {
        let mut grep = Command::new("grep")
            .args(["-E", AGENT_IMAGES])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        grep.stdin
            .take()
            .unwrap()
            .write_all(format!("{}\n", images.join("\n")).as_bytes())
            .unwrap();
        let out = grep.wait_with_output().unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn the_cleanup_on_a_shared_host_knows_every_image_of_the_agent() {
        let facts = HostFacts {
            ram_mb: 7900,
            cpus: 4,
            disk_gb: 150,
        };
        let env = HostEnv::parse(
            "MANAGED_MYSQL_ENABLED=true\nMANAGED_POSTGRES_ENABLED=true\nREDIS_IMAGE=valkey/valkey:8\n",
        )
        .unwrap();
        let config = Config::resolve(&env, &facts);
        let mut agent: Vec<String> = coolify_dbhost_agent::harden::images(&config);
        agent.extend(
            [
                coolify_dbhost::backup::RESTIC_IMAGE,
                "coolify-dbhost/postgresql:18",
                "coolify-dbhost/mysql:8.4",
                "coolify-dbhost/mysql-tools:8.4",
                "redis:8-alpine",
                "mysql@sha256:0123",
            ]
            .map(str::to_owned),
        );
        let agent: Vec<&str> = agent.iter().map(String::as_str).collect();
        assert_eq!(kept(&agent), agent);
        let applications = [
            "nginx:1.27",
            "k8w2c0c:7f3a1e",
            "ghcr.io/coollabsio/coolify:4.0.0",
            "mysqlx:1",
            "postgresql-app:2",
            "my/redis:7",
            "coolify-dbhostx:1",
        ];
        assert!(kept(&applications).is_empty(), "{:?}", kept(&applications));
    }
}
