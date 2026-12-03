//! The agent builds coolify-rs ships (ADR 0016, sections 4 and 6).
//!
//! The directory holds `coolify-dbhost-x86_64`, `coolify-dbhost-aarch64` and `SHA256SUMS`, as `sha256sum`
//! writes it. A build is identified by its version and its SHA-256: coolify-rs installs only a build whose
//! hash `SHA256SUMS` lists and the file has, and accepts an installed agent only when its hash is one of them.

use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// Where the container image puts the builds.
pub const DEFAULT_DIR: &str = "/usr/share/coolify-rs/dbhost";
/// Overrides [`DEFAULT_DIR`].
pub const DIR_ENV: &str = "COOLIFY_RS_DBHOST_AGENTS";
/// The architectures the agent is built for, as `uname -m` names them.
pub const ARCHES: &[&str] = &["x86_64", "aarch64"];
const SUMS: &str = "SHA256SUMS";

/// The file name of the build for `arch`.
pub fn file_name(arch: &str) -> String {
    format!("coolify-dbhost-{arch}")
}

/// One build of the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    pub arch: &'static str,
    pub path: PathBuf,
    /// Lowercase hex.
    pub sha256: String,
}

/// The builds of this coolify-rs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    builds: Vec<Build>,
}

#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{0} lists no agent build")]
    Empty(PathBuf),
    #[error("{path} line {line} is not a SHA-256 sum")]
    Malformed { path: PathBuf, line: usize },
    #[error("{0} does not have the SHA-256 that SHA256SUMS lists")]
    Mismatch(PathBuf),
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Bundle {
    /// Reads `SHA256SUMS` in `dir` and checks every build it lists against its file. Lines for other files are
    /// ignored; a build listed with a different hash than its file has fails the whole bundle.
    pub fn load(dir: &Path) -> Result<Self, BundleError> {
        let sums_path = dir.join(SUMS);
        let sums = std::fs::read_to_string(&sums_path).map_err(|source| BundleError::Read {
            path: sums_path.clone(),
            source,
        })?;
        let mut builds = Vec::new();
        for (i, line) in sums.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let (sum, name) = line
                .split_once(' ')
                .map(|(s, n)| (s, n.trim_start_matches([' ', '*'])))
                .ok_or_else(|| BundleError::Malformed {
                    path: sums_path.clone(),
                    line: i + 1,
                })?;
            if !is_sha256(sum) {
                return Err(BundleError::Malformed {
                    path: sums_path.clone(),
                    line: i + 1,
                });
            }
            let Some(arch) = ARCHES.iter().find(|a| file_name(a) == name) else {
                continue;
            };
            let path = dir.join(name);
            let bytes = std::fs::read(&path).map_err(|source| BundleError::Read {
                path: path.clone(),
                source,
            })?;
            if hex::encode(Sha256::digest(&bytes)) != sum {
                return Err(BundleError::Mismatch(path));
            }
            builds.retain(|b: &Build| b.arch != *arch);
            builds.push(Build {
                arch,
                path,
                sha256: sum.to_owned(),
            });
        }
        if builds.is_empty() {
            return Err(BundleError::Empty(sums_path));
        }
        Ok(Self { builds })
    }

    /// The build for a server whose `uname -m` is `arch`.
    pub fn build(&self, arch: &str) -> Option<&Build> {
        self.builds.iter().find(|b| b.arch == arch)
    }

    pub fn builds(&self) -> &[Build] {
        &self.builds
    }

    /// Whether an agent with this SHA-256 is one of these builds: one this coolify-rs ships.
    pub fn ships(&self, sha256: &str) -> bool {
        self.builds.iter().any(|b| b.sha256 == sha256)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> String {
        std::fs::write(dir.join(name), bytes).unwrap();
        hex::encode(Sha256::digest(bytes))
    }

    #[test]
    fn loads_the_listed_builds_and_checks_their_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let x86 = write(dir.path(), "coolify-dbhost-x86_64", b"x86 build");
        let arm = write(dir.path(), "coolify-dbhost-aarch64", b"arm build");
        let sums =
            format!("{x86}  coolify-dbhost-x86_64\n{arm} *coolify-dbhost-aarch64\n{x86}  README\n");
        std::fs::write(dir.path().join("SHA256SUMS"), sums).unwrap();
        let bundle = Bundle::load(dir.path()).unwrap();
        assert_eq!(bundle.builds().len(), 2);
        assert_eq!(bundle.build("x86_64").unwrap().sha256, x86);
        assert_eq!(bundle.build("aarch64").unwrap().sha256, arm);
        assert!(bundle.build("riscv64").is_none());
    }

    #[test]
    fn a_changed_build_fails_the_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let sum = write(dir.path(), "coolify-dbhost-x86_64", b"x86 build");
        std::fs::write(
            dir.path().join("SHA256SUMS"),
            format!("{sum}  coolify-dbhost-x86_64\n"),
        )
        .unwrap();
        write(dir.path(), "coolify-dbhost-x86_64", b"tampered");
        assert!(matches!(
            Bundle::load(dir.path()),
            Err(BundleError::Mismatch(_))
        ));
    }

    #[test]
    fn missing_or_empty_sums_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            Bundle::load(dir.path()),
            Err(BundleError::Read { .. })
        ));
        std::fs::write(dir.path().join("SHA256SUMS"), "\n").unwrap();
        assert!(matches!(
            Bundle::load(dir.path()),
            Err(BundleError::Empty(_))
        ));
        std::fs::write(
            dir.path().join("SHA256SUMS"),
            "nothex  coolify-dbhost-x86_64\n",
        )
        .unwrap();
        assert!(matches!(
            Bundle::load(dir.path()),
            Err(BundleError::Malformed { line: 1, .. })
        ));
    }
}
