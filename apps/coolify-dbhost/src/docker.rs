//! Containers: whether one exists, its health, waiting for it, the shared network and image pulls, and a way to hand a
//! password to `docker run` without a command line.

use std::io;
use std::time::Duration;

use coolify_dbhost::paths::NETWORK;

use crate::host::Host;
use crate::log::Sink;

/// Whether a container is the agent's: it carries the agent's label, or it is MySQL or PostgreSQL, which the agent
/// knows by their names.
pub fn is_own(name: &str, label: &str) -> bool {
    label == "true" || [crate::mysql::CONTAINER, crate::postgresql::CONTAINER].contains(&name)
}

/// The names of the agent's own containers in a state (`restarting`, `paused`, ...). A shared host (ADR 0021) watches
/// only these: the other containers are coolify-rs's and its applications'.
pub fn own_with_status(h: &dyn Host, status: &str) -> Vec<String> {
    let filter = format!("status={status}");
    let format = format!(
        "{{{{.Names}}}}\t{{{{.Label \"{}\"}}}}",
        crate::status::MANAGED_LABEL
    );
    h.run(
        "docker",
        &["ps", "--all", "--filter", &filter, "--format", &format],
        None,
    )
    .map(|o| {
        o.stdout
            .lines()
            .filter_map(|l| {
                let (name, label) = l.split_once('\t').unwrap_or((l, ""));
                (!name.is_empty() && is_own(name, label)).then(|| name.to_owned())
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Whether the container exists.
pub fn exists(h: &dyn Host, name: &str) -> bool {
    h.succeeds("docker", &["container", "inspect", name])
}

/// The container's health: healthy, unhealthy, starting, none (no health check), stopped or missing.
pub fn health(h: &dyn Host, name: &str) -> String {
    match h.run(
        "docker",
        &[
            "container",
            "inspect",
            "-f",
            "{{if not .State.Running}}stopped{{else if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}",
            name,
        ],
        None,
    ) {
        Ok(o) if o.ok() => o.stdout.trim().to_owned(),
        _ => "missing".to_owned(),
    }
}

/// Waits until the container is healthy, or running without a health check. After `timeout_s` seconds it logs the
/// container's last lines and fails.
pub fn wait_healthy(h: &dyn Host, log: &dyn Sink, name: &str, timeout_s: u64) -> io::Result<()> {
    let mut waited = 0;
    let mut state = String::new();
    while waited < timeout_s {
        state = health(h, name);
        if state == "healthy" || state == "none" {
            return Ok(());
        }
        h.sleep(Duration::from_secs(2));
        waited += 2;
    }
    let tail = h
        .run("docker", &["logs", "--tail", "40", name], None)
        .map(|o| format!("{}{}", o.stdout, o.stderr))
        .unwrap_or_default();
    for line in tail.lines().filter(|l| !l.trim().is_empty()) {
        log.info(line)?;
    }
    Err(io::Error::other(format!(
        "{name} is '{state}' after {timeout_s}s"
    )))
}

/// Creates the attachable `databases` network unless it exists, dual stack when the host allows it.
pub fn ensure_network(h: &dyn Host, log: &dyn Sink) -> io::Result<()> {
    if h.succeeds("docker", &["network", "inspect", NETWORK]) {
        return Ok(());
    }
    if h.succeeds(
        "docker",
        &["network", "create", "--attachable", "--ipv6", NETWORK],
    ) {
        log.ok(&format!("created docker network {NETWORK} (dual stack)"))?;
    } else {
        h.must("docker", &["network", "create", "--attachable", NETWORK])?;
        log.ok(&format!("created docker network {NETWORK} (IPv4 only)"))?;
    }
    Ok(())
}

/// Pulls an image, with five tries, because public registries rate limit.
pub fn pull(h: &dyn Host, log: &dyn Sink, image: &str) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        if h.succeeds("docker", &["pull", "--quiet", image]) {
            return Ok(());
        }
        if attempt >= 5 {
            return Err(io::Error::other(format!("pulling {image} failed")));
        }
        log.warn(&format!(
            "pulling {image} failed (attempt {attempt}); retrying"
        ))?;
        h.sleep(Duration::from_secs(attempt * 10));
        attempt += 1;
    }
}

/// A file for `docker run --env-file` that holds secrets, mode 0600 on the host's tmpfs, removed when dropped. A command
/// line would show them to every user.
pub struct EnvFile<'a> {
    host: &'a dyn Host,
    path: String,
}

impl<'a> EnvFile<'a> {
    pub fn new(host: &'a dyn Host, vars: &[(&str, &str)]) -> io::Result<Self> {
        let dir = "/run/coolify-dbhost";
        host.create_dir(dir, 0o700)?;
        let path = host
            .must("mktemp", &[&format!("{dir}/env.XXXXXXXX")])?
            .stdout
            .trim()
            .to_owned();
        if !path.starts_with(dir) {
            return Err(io::Error::other("mktemp gave no file"));
        }
        let mut text = String::new();
        for (k, v) in vars {
            if v.contains(['\n', '\r']) {
                return Err(io::Error::other("a value for an env file has a line break"));
            }
            text.push_str(&format!("{k}={v}\n"));
        }
        host.write_file(&path, text.as_bytes(), 0o600)?;
        Ok(Self { host, path })
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

impl Drop for EnvFile<'_> {
    fn drop(&mut self) {
        let _ = self.host.remove_file(&self.path);
    }
}

impl std::fmt::Debug for EnvFile<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvFile").field("path", &self.path).finish()
    }
}
