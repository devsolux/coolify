//! `coolify-rs plugin ...`: tools for plugin authors and the plugin registry workflow (ADR 0010, section 7).
//! None of them needs a database.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use coolify_plugins::registry::{conformance, index::Index, review, signing, source};

#[derive(Subcommand)]
pub enum PluginCmd {
    /// Conformance check: load the component in the real sandbox, send it every subscribed event and
    /// malformed input, call its routes. Prints a JSON report; exits non-zero on failure.
    Check {
        component: PathBuf,
        manifest: PathBuf,
    },
    /// Create a registry signing key pair. Prints only the public half.
    Keygen {
        /// Where to write the secret half (created; never overwritten).
        secret_out: PathBuf,
        /// Where to write the public half.
        public_out: PathBuf,
        #[arg(long)]
        key_id: String,
        /// Last day (YYYY-MM-DD) instances accept the key.
        #[arg(long)]
        not_after: String,
    },
    /// Build and sign `index.json` from a registry folder (`registry/` in this repository).
    BuildIndex {
        registry_dir: PathBuf,
        /// The secret key file from `keygen`.
        #[arg(long)]
        key: PathBuf,
        /// Output folder; `<registry-dir>/dist` by default.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Verify `index.json` and `index.json.sig` in a folder with the compiled-in keys.
    VerifyIndex {
        dist_dir: PathBuf,
        /// Also trust this public key file (from `keygen`).
        #[arg(long)]
        trust: Vec<PathBuf>,
    },
    /// Checks of a registry folder against the index the registry workflow published last: metadata,
    /// capability diff, review tier, and the versions to rebuild. Exits non-zero when a check fails.
    Review {
        registry_dir: PathBuf,
        /// Every version of `<registry-dir>/dist` in the repository's history, one folder each with
        /// `index.json` and `index.json.sig` (`scripts/registry-published.sh` writes it). The newest index a
        /// compiled-in key signed is the base, and `<registry-dir>/dist` must be exactly it. Without this
        /// option every plugin counts as new.
        #[arg(long)]
        published: Option<PathBuf>,
        /// Also trust this public key file (from `keygen`) for `--published`.
        #[arg(long)]
        trust: Vec<PathBuf>,
        /// Writes review.json, summary.md and one folder per version to rebuild.
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

fn json(v: &impl serde::Serialize) -> Result<String> {
    Ok(serde_json::to_string_pretty(v)?)
}

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).with_context(|| path.display().to_string())
}

pub async fn run(cmd: PluginCmd) -> Result<()> {
    match cmd {
        PluginCmd::Check {
            component,
            manifest,
        } => {
            let component = read(&component)?;
            let manifest = std::fs::read_to_string(&manifest)
                .with_context(|| manifest.display().to_string())?;
            let report =
                conformance::check(&component, &manifest, coolify_plugins::Settings::default())
                    .await;
            println!("{}", json(&report)?);
            if !report.ok {
                std::process::exit(1);
            }
            Ok(())
        }
        PluginCmd::Keygen {
            secret_out,
            public_out,
            key_id,
            not_after,
        } => {
            let not_after = not_after
                .parse()
                .context("--not-after must be YYYY-MM-DD")?;
            let (secret, public) =
                signing::generate(&key_id, not_after).map_err(anyhow::Error::msg)?;
            write_new(&secret_out, &json(&secret)?, true)?;
            write_new(&public_out, &json(&public)?, false)?;
            println!("{}", json(&public)?);
            Ok(())
        }
        PluginCmd::BuildIndex {
            registry_dir,
            key,
            out,
        } => {
            let secret: signing::SecretKeyFile = serde_json::from_slice(&read(&key)?)
                .with_context(|| format!("{}: not a key file from keygen", key.display()))?;
            let index = source::build_index(&registry_dir, chrono::Utc::now())
                .map_err(anyhow::Error::msg)?;
            let bytes = index.to_bytes();
            let sig = signing::sign(&bytes, &secret).map_err(anyhow::Error::msg)?;
            let out = out.unwrap_or_else(|| registry_dir.join("dist"));
            std::fs::create_dir_all(&out)?;
            std::fs::write(out.join("index.json"), &bytes)?;
            std::fs::write(out.join("index.json.sig"), &sig)?;
            println!(
                "{}",
                json(&serde_json::json!({
                    "plugins": index.plugins.len(),
                    "key_id": secret.key_id,
                    "generated_at": index.generated_at,
                    "out": out,
                }))?
            );
            Ok(())
        }
        PluginCmd::VerifyIndex { dist_dir, trust } => {
            let keys = trusted_keys(&trust)?;
            if keys.is_empty() {
                bail!(
                    "no key to verify with: this build has no production registry key; pass --trust"
                );
            }
            let bytes = read(&dist_dir.join("index.json"))?;
            let sig = read(&dist_dir.join("index.json.sig"))?;
            let key = signing::verify(&bytes, &sig, &keys, chrono::Utc::now())?;
            let index = Index::parse(&bytes).map_err(anyhow::Error::msg)?;
            let revoked: Vec<&str> = index
                .plugins
                .iter()
                .filter(|e| e.revoked.is_some())
                .map(|e| e.id.as_str())
                .collect();
            println!(
                "{}",
                json(&serde_json::json!({
                    "verified": true,
                    "key_id": key.id,
                    "generated_at": index.generated_at,
                    "plugins": index.plugins.len(),
                    "revoked": revoked,
                }))?
            );
            Ok(())
        }
        PluginCmd::Review {
            registry_dir,
            published,
            trust,
            out,
        } => {
            let head = source::load(&registry_dir).map_err(anyhow::Error::msg)?;
            let (base, described) = match published {
                Some(history) => {
                    let keys = trusted_keys(&trust)?;
                    let dist = registry_dir.join("dist");
                    let current = read_published(&dist, "registry/dist")?;
                    match review::last_published(&read_history(&history)?, current.as_ref(), &keys)
                        .map_err(anyhow::Error::msg)?
                    {
                        Some(index) => (
                            index.plugins,
                            format!(
                                "the signed index the registry workflow published at {}",
                                index.generated_at
                            ),
                        ),
                        None => (vec![], "nothing: no index has been published yet".into()),
                    }
                }
                None => (
                    vec![],
                    "nothing (no --published): every plugin is new".into(),
                ),
            };
            let mut r = review::review(&base, &head);
            r.base = Some(described);
            let summary = r.markdown();
            if let Some(out) = out {
                std::fs::create_dir_all(out.join("builds"))?;
                std::fs::write(out.join("review.json"), json(&r)?)?;
                std::fs::write(out.join("summary.md"), &summary)?;
                for b in &r.builds {
                    let dir = out.join("builds").join(format!(
                        "{}__{}",
                        b.id.replace('/', "__"),
                        b.version
                    ));
                    std::fs::create_dir_all(&dir)?;
                    std::fs::write(dir.join("release.json"), json(b)?)?;
                    std::fs::write(dir.join("plugin.toml"), &b.manifest_toml)?;
                }
            }
            print!("{summary}");
            if !r.errors.is_empty() {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

/// The compiled-in production keys, and the public key files of `--trust`.
fn trusted_keys(trust: &[PathBuf]) -> Result<Vec<signing::TrustedKey>> {
    let mut keys = signing::production_keys();
    for path in trust {
        let public: signing::PublicKeyFile = serde_json::from_slice(&read(path)?)
            .with_context(|| format!("{}: not a public key file", path.display()))?;
        keys.push(public.trusted().map_err(anyhow::Error::msg)?);
    }
    Ok(keys)
}

/// `index.json` and `index.json.sig` of a `dist` folder; `None` when it has no `index.json`. A missing
/// signature reads as empty, which verifies as nothing.
fn read_published(dist: &Path, label: &str) -> Result<Option<review::Published>> {
    let index = dist.join("index.json");
    if !index.is_file() {
        return Ok(None);
    }
    let signature = dist.join("index.json.sig");
    Ok(Some(review::Published {
        label: label.to_owned(),
        index: read(&index)?,
        signature: if signature.is_file() {
            read(&signature)?
        } else {
            Vec::new()
        },
    }))
}

/// Every published index under `dir`, one folder each (named after its commit).
fn read_history(dir: &Path) -> Result<Vec<review::Published>> {
    let mut out = Vec::new();
    let entries = std::fs::read_dir(dir).with_context(|| dir.display().to_string())?;
    for entry in entries {
        let path = entry?.path();
        if !path.is_dir() {
            continue;
        }
        let label = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(p) = read_published(&path, &label)? {
            out.push(p);
        }
    }
    out.sort_by(|a, b| a.label.cmp(&b.label));
    Ok(out)
}

/// Writes a file that must not exist yet; `secret` makes it readable by the owner only.
fn write_new(path: &Path, text: &str, secret: bool) -> Result<()> {
    use std::io::Write as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = secret;
    let mut f = opts
        .open(path)
        .with_context(|| format!("{}: refusing to overwrite or cannot create", path.display()))?;
    f.write_all(text.as_bytes())?;
    f.write_all(b"\n")?;
    Ok(())
}
