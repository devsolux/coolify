//! A lab server for tests (feature `testing`): a transport that hands each script to the real agent code, with a
//! temporary state directory and a fresh Zenyx Cloud 8 as the host. Jobs run as soon as they start.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use coolify_dbhost::paths;
use coolify_dbhost_agent::rpc::Agent;
use coolify_dbhost_agent::runner::Runner;
use coolify_dbhost_agent::store::Store;
use coolify_dbhost_agent::testing::Fake;
use coolify_remote::{HostKeyCheck, PrivateKey, Target};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncWriteExt as _, BufReader};

use crate::Targets;
use crate::bundle::Bundle;
use crate::transport::{BoxFuture, Output, Transport, TransportError};

/// The agent build the lab installs.
pub const BUILD: &[u8] = b"coolify-dbhost build for x86_64";
/// `SSH_CONNECTION` on the server: coolify-rs connects from 203.0.113.5.
pub const CONNECTION: &str = "203.0.113.5 50123 192.0.2.10 22";

/// A fresh Ubuntu 24.04 on a Zenyx Cloud 8, as the agent reads it and as hardening finds it.
pub fn cloud8() -> Fake {
    let h = Fake::default();
    h.file("/etc/os-release", "ID=ubuntu\nVERSION_ID=\"24.04\"\n")
        .file("/proc/1/comm", "systemd\n")
        .file("/proc/meminfo", "MemTotal:        8113432 kB\n")
        .file(
            "/etc/default/ufw",
            "IPV6=no\nDEFAULT_INPUT_POLICY=\"DROP\"\n",
        )
        .file("/etc/default/apport", "enabled=1\n")
        .file(
            "/root/.ssh/authorized_keys",
            "ssh-ed25519 AAAAC3Nza coolify\n",
        )
        .file(
            "/sys/kernel/mm/transparent_hugepage/enabled",
            "always [madvise] never\n",
        )
        .file("/proc/net/if_inet6", "");
    for (cmd, code, out) in [
        ("uname -m", 0, "x86_64\n"),
        ("systemd-detect-virt", 0, "kvm\n"),
        ("nproc", 0, "4\n"),
        ("df -BG --output=size /", 0, " 1G-blocks\n     150G\n"),
        ("df -BG --output=avail /", 0, " Avail\n  140G\n"),
        ("dpkg-query", 0, "install ok installed"),
        (
            "find /var/lib/coolify-dbhost/apt-upgrade",
            0,
            "/var/lib/coolify-dbhost/apt-upgrade\n",
        ),
        ("timedatectl show", 0, "UTC\n"),
        ("chronyc -n tracking", 0, "Leap status     : Normal\n"),
        ("systemctl is-active --quiet apt-daily", 3, ""),
        ("swapon --show", 0, ""),
        ("df -BM --output=avail /", 0, " Avail\n140000M\n"),
        ("sshd -T", 0, "port 22\naddressfamily any\n"),
        ("systemctl show ssh.socket", 0, "[::]:22\n"),
        ("ufw status", 0, "Status: inactive\n"),
        (
            "ufw show added",
            0,
            "Added user rules:\nufw allow 22/tcp comment 'SSH'\n",
        ),
        ("iptables -w 30 -D DOCKER-USER", 1, ""),
        (
            "iptables -w 30 -S DOCKER-USER",
            0,
            "-N DOCKER-USER\n-A DOCKER-USER -j DB-GUARD\n",
        ),
        ("docker version --format", 0, "28.5.1\n"),
        ("docker compose version --short", 0, "2.40.0\n"),
        ("docker image inspect", 1, ""),
        ("systemctl list-unit-files", 0, ""),
        ("getent group sudo", 0, "sudo:x:27:\n"),
        ("getent passwd root", 0, "root:x:0:0:root:/root:/bin/bash\n"),
    ] {
        h.answer(cmd, code, out);
    }
    h.reconnects.store(true, Ordering::SeqCst);
    h
}

/// Runs a job as soon as it starts, as its systemd unit would.
struct Inline<'a> {
    store: &'a Store,
    host: &'a Fake,
    setup_lock: PathBuf,
}

impl Runner for Inline<'_> {
    fn start(&self, id: &str) -> io::Result<()> {
        let lock = self.setup_lock.to_str().unwrap();
        coolify_dbhost_agent::job::run_with_lock(self.store, self.host, id, lock).map(|_| ())
    }
    fn alive(&self, _: &str) -> bool {
        false
    }
}

/// The server: the agent's state directory and its installed binary, reached through scripts.
pub struct FakeServer {
    pub root: PathBuf,
    pub host: Fake,
    /// Every call fails, as SSH to a server that is down does.
    pub down: AtomicBool,
    /// The next upload arrives changed.
    pub damage: AtomicBool,
    /// The next `job_follow` stream stops after this many events and then stays open, silent.
    pub hang_after: Mutex<Option<usize>>,
    /// The open ends of silent streams.
    hung: Mutex<Vec<tokio::io::DuplexStream>>,
    pub ops: Mutex<Vec<&'static str>>,
    /// Every target had its pinned host key enforced.
    pub enforced: AtomicBool,
}

impl std::fmt::Debug for FakeServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeServer")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl FakeServer {
    pub fn new(root: &Path) -> Arc<Self> {
        Arc::new(Self {
            root: root.to_owned(),
            host: cloud8(),
            down: AtomicBool::new(false),
            damage: AtomicBool::new(false),
            hang_after: Mutex::new(None),
            hung: Mutex::new(Vec::new()),
            ops: Mutex::new(Vec::new()),
            enforced: AtomicBool::new(true),
        })
    }

    pub fn agent_path(&self) -> PathBuf {
        self.root.join("agent")
    }

    pub fn upload_path(&self) -> PathBuf {
        self.root.join("agent.new")
    }

    pub fn store(&self) -> Store {
        Store::new(&self.root.join("state"))
    }

    fn check(&self, target: &Target) -> Result<(), TransportError> {
        if !matches!(target.host_key, HostKeyCheck::Pinned { enforce: true, .. }) {
            self.enforced.store(false, Ordering::SeqCst);
        }
        if self.down.load(Ordering::SeqCst) {
            return Err(TransportError(
                "ssh: connect to host 192.0.2.10 port 22: Connection refused".into(),
            ));
        }
        Ok(())
    }

    /// The heredoc's body, after checking the script is the fixed `rpc` script with only base64 inside.
    fn rpc_body(script: &str) -> String {
        let lines: Vec<&str> = script.lines().collect();
        assert_eq!(
            lines[0],
            "exec /usr/local/lib/coolify-dbhost/coolify-dbhost rpc <<'COOLIFY_DBHOST_EOF'"
        );
        assert_eq!(lines[lines.len() - 1], "COOLIFY_DBHOST_EOF");
        let body = &lines[1..lines.len() - 1];
        assert!(body.iter().all(|l| {
            l.len() <= 76
                && l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        }));
        body.join("\n")
    }

    fn rpc(&self, script: &str) -> Vec<u8> {
        let store = self.store();
        let runner = Inline {
            store: &store,
            host: &self.host,
            setup_lock: self.root.join("setup.lock"),
        };
        let agent = Agent {
            store: store.clone(),
            host: &self.host,
            runner: &runner,
            exe: self.agent_path(),
            ssh_connection: Some(CONNECTION.into()),
        };
        // What the agent's main does before every request.
        let _ = coolify_dbhost_agent::lockout::confirm(&self.host);
        let mut out = Vec::new();
        let looks = std::cell::Cell::new(0u32);
        agent
            .handle_with(&Self::rpc_body(script), &mut out, &|_| {
                looks.set(looks.get() + 1);
                assert!(looks.get() < 1000, "followed a job that never ends");
            })
            .unwrap();
        out
    }

    fn sha(path: &Path) -> Option<String> {
        std::fs::read(path)
            .ok()
            .map(|b| hex::encode(Sha256::digest(&b)))
    }
}

impl Transport for FakeServer {
    fn run<'a>(
        &'a self,
        target: &'a Target,
        script: &'a str,
        op: &'static str,
        _: Duration,
    ) -> BoxFuture<'a, Result<String, TransportError>> {
        Box::pin(async move {
            self.check(target)?;
            self.ops.lock().unwrap().push(op);
            Ok(match op {
                "dbhost.agent.probe" => match Self::sha(&self.agent_path()) {
                    Some(sum) => format!("x86_64\n{sum}  {}", paths::AGENT),
                    None => "x86_64".into(),
                },
                "dbhost.agent.prepare" => String::new(),
                "dbhost.agent.hash" => format!(
                    "{}  {}",
                    Self::sha(&self.upload_path()).unwrap_or_default(),
                    paths::AGENT_UPLOAD
                ),
                "dbhost.agent.discard" => {
                    let _ = std::fs::remove_file(self.upload_path());
                    String::new()
                }
                "dbhost.import.prepare" => String::new(),
                "dbhost.agent.uninstall" => {
                    let _ = std::fs::remove_file(self.agent_path());
                    String::new()
                }
                "dbhost.agent.activate" => {
                    std::fs::rename(self.upload_path(), self.agent_path()).unwrap();
                    String::new()
                }
                _ => String::from_utf8(self.rpc(script)).unwrap(),
            })
        })
    }

    fn upload<'a>(
        &'a self,
        target: &'a Target,
        local: &'a Path,
        remote: &'a str,
    ) -> BoxFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            self.check(target)?;
            if let Some(upload) = remote
                .strip_prefix(coolify_dbhost::restore::IMPORTS_DIR)
                .and_then(|r| r.strip_prefix('/'))
                .and_then(|r| r.strip_suffix(".upload"))
            {
                // A dump for an import: it lands on the host, as `base64 -d >` writes it.
                assert_eq!(
                    coolify_dbhost::restore::import_path(upload).as_deref(),
                    Some(remote)
                );
                let text = String::from_utf8(std::fs::read(local).unwrap()).unwrap();
                self.host.file(remote, &text);
                self.ops.lock().unwrap().push("dbhost.import.upload");
                return Ok(());
            }
            assert_eq!(remote, paths::AGENT_UPLOAD);
            let mut bytes = std::fs::read(local).unwrap();
            if self.damage.swap(false, Ordering::SeqCst) {
                bytes.push(b'!');
            }
            std::fs::write(self.upload_path(), bytes).unwrap();
            Ok(())
        })
    }

    fn stream<'a>(
        &'a self,
        target: &'a Target,
        script: &'a str,
    ) -> BoxFuture<'a, Result<Output, TransportError>> {
        Box::pin(async move {
            self.check(target)?;
            let out = self.rpc(script);
            let hang = self.hang_after.lock().unwrap().take();
            let Some(n) = hang else {
                return Ok(Box::new(BufReader::new(io::Cursor::new(out))) as Output);
            };
            let first: Vec<u8> = out
                .split_inclusive(|b| *b == b'\n')
                .take(n)
                .flatten()
                .copied()
                .collect();
            let (mut writer, reader) = tokio::io::duplex(out.len() + 1);
            writer.write_all(&first).await.unwrap();
            self.hung.lock().unwrap().push(writer);
            Ok(Box::new(BufReader::new(reader)) as Output)
        })
    }
}

#[derive(Debug)]
pub struct Pinned;

impl Targets for Pinned {
    fn target(&self, _: i64) -> BoxFuture<'_, Result<Target, String>> {
        Box::pin(async {
            Ok(Target {
                server_uuid: "dbhost-lab".into(),
                host: "192.0.2.10".into(),
                port: 22,
                user: "root".into(),
                key: PrivateKey::new("key", String::new()),
                connection_timeout: None,
                cloudflare_tunnel: false,
                force_disabled: false,
                host_key: HostKeyCheck::Pinned {
                    keys: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA".into(),
                    enforce: false,
                },
            })
        })
    }
}

pub fn bundle(dir: &Path) -> Bundle {
    std::fs::write(dir.join("coolify-dbhost-x86_64"), BUILD).unwrap();
    std::fs::write(
        dir.join("SHA256SUMS"),
        format!(
            "{}  coolify-dbhost-x86_64\n",
            hex::encode(Sha256::digest(BUILD))
        ),
    )
    .unwrap();
    Bundle::load(dir).unwrap()
}
