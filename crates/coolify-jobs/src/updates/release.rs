//! The Stable release an installation updates to (ADR 0020): the newest published, non-draft,
//! non-prerelease GitHub Release of the project, read anonymously, or the release an operator
//! mirrors. A release is resolved once, to its exact tag, and everything an upgrade downloads
//! comes from that tag's assets and must match the release's `SHA256SUMS`.
//!
//! Where the releases come from is the installation's own setting (`COOLIFY_RS_CDN`, which the
//! installer writes): the project's GitHub releases, or any other address, a mirror. An
//! installation without one has updates off, so publishing the repository changes nothing for it.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use coolify_domain::product::{REPOSITORY, REPOSITORY_URL};
use coolify_domain::semver::Version;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The files of a release that an upgrade runs, applies or reads. Every one is listed in the
/// release's [`SUMS`].
pub const ASSETS: &[&str] = &[
    "upgrade.sh",
    "docker-compose.yml",
    "docker-compose.prod.yml",
    "env.production",
    "upgrade-postgres.sh",
    "versions.json",
];

/// The checksum file of a release, `sha256sum` output for its assets.
pub const SUMS: &str = "SHA256SUMS";

/// The largest answer read from a release source: the release list or a release file.
const LIMIT: usize = 4 * 1024 * 1024;

/// Where an installation's releases come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The project's GitHub releases: `api` is the REST API of the repository, `site` its page.
    GitHub { api: String, site: String },
    /// A folder that holds the assets of one release and its `SHA256SUMS`.
    Mirror { base: String },
}

impl Source {
    /// The project's own GitHub releases.
    pub fn github() -> Self {
        Self::GitHub {
            api: format!("https://api.github.com/repos/{REPOSITORY}"),
            site: REPOSITORY_URL.to_owned(),
        }
    }

    /// The source an installation names: `COOLIFY_RS_CDN`, or the folder of the older
    /// `COOLIFY_RS_VERSIONS_URL`. Any address under the project's GitHub releases (the installer's
    /// default `.../releases/latest/download` among them) means the GitHub releases, read through
    /// the API; any other `http(s)` address is a mirror. Nothing, or another scheme: updates off.
    pub fn from_settings(cdn: Option<&str>, versions_url: Option<&str>) -> Option<Self> {
        fn given(v: Option<&str>) -> Option<&str> {
            v.map(str::trim).filter(|v| !v.is_empty())
        }
        let address = match given(cdn) {
            Some(cdn) => cdn.trim_end_matches('/').to_owned(),
            None => given(versions_url)?.rsplit_once('/')?.0.to_owned(),
        };
        let releases = format!("{REPOSITORY_URL}/releases");
        if address == releases || address.starts_with(&format!("{releases}/")) {
            return Some(Self::github());
        }
        let lower = address.to_ascii_lowercase();
        if !(lower.starts_with("https://") || lower.starts_with("http://"))
            || address.chars().any(char::is_control)
        {
            return None;
        }
        Some(Self::Mirror { base: address })
    }

    /// [`Source::from_settings`] with this process's environment, which is the installation's
    /// `.env`.
    pub fn from_env() -> Option<Self> {
        let var = |k: &str| std::env::var(k).ok();
        Self::from_settings(
            var("COOLIFY_RS_CDN").as_deref(),
            var("COOLIFY_RS_VERSIONS_URL").as_deref(),
        )
    }

    /// Names the source in the release cache, so a cached release from another source is not used.
    pub fn label(&self) -> String {
        match self {
            Self::GitHub { site, .. } => format!("github:{site}"),
            Self::Mirror { base } => format!("mirror:{base}"),
        }
    }

    /// How the source is named in messages.
    fn describe(&self) -> String {
        match self {
            Self::GitHub { .. } => format!("the GitHub releases of {REPOSITORY}"),
            Self::Mirror { base } => format!("the release mirror {base}"),
        }
    }
}

/// The update settings of this installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateConfig {
    pub source: Option<Source>,
    /// `COOLIFY_RS_PULL`: `false` when the image is built or loaded on the server. Such an
    /// installation never updates on its own.
    pub pull: bool,
    /// The image without its tag: `COOLIFY_RS_REGISTRY`/`COOLIFY_RS_IMAGE`, as `upgrade.sh`
    /// and the Compose files name it.
    pub image: String,
}

impl UpdateConfig {
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        Self {
            source: Source::from_env(),
            pull: var("COOLIFY_RS_PULL").is_none_or(|v| !v.trim().eq_ignore_ascii_case("false")),
            image: format!(
                "{}/{}",
                var("COOLIFY_RS_REGISTRY").unwrap_or_else(|| "ghcr.io".to_owned()),
                var("COOLIFY_RS_IMAGE").unwrap_or_else(|| coolify_domain::product::IMAGE
                    .trim_start_matches("ghcr.io/")
                    .to_owned()),
            ),
        }
    }
}

/// A resolved release: its version, the exact address of its assets, and its checked
/// `SHA256SUMS` and `versions.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// The folder of this release's assets, never a moving `latest` address.
    pub base: String,
    /// The `sha256sum` lines of [`SUMS`], by file name.
    pub sums: BTreeMap<String, String>,
    /// The SHA-256 of [`SUMS`] itself, which `upgrade.sh` checks its own download against.
    pub sums_sha256: String,
    /// The release's `versions.json`, checked against [`SUMS`].
    pub versions: Value,
    /// [`Source::label`].
    pub source: String,
}

impl Release {
    pub fn tag(&self) -> String {
        self.version.tag()
    }

    /// Whether this release is newer than the running release.
    pub fn is_newer_than(&self, running: &str) -> bool {
        Version::parse(running).is_some_and(|r| self.version.precedence(&r).is_gt())
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        // GitHub's API refuses requests without one; the product, nothing about the installation.
        .user_agent(concat!("coolify-rs/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

/// A GET with up to two tries for connection errors and 5xx answers: the status and at most
/// [`LIMIT`] bytes of the body.
async fn get(url: &str) -> Result<(u16, Vec<u8>), String> {
    let client = client()?;
    let mut last = Err("no attempt".to_owned());
    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let response = match client
            .get(url)
            .header("Accept", "application/vnd.github+json, */*")
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last = Err(e.without_url().to_string());
                continue;
            }
        };
        let status = response.status().as_u16();
        let mut response = response;
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| e.without_url().to_string())?
        {
            if body.len() + chunk.len() > LIMIT {
                return Err(format!("{url} is larger than {} MiB", LIMIT / 1024 / 1024));
            }
            body.extend_from_slice(&chunk);
        }
        last = Ok((status, body));
        if status < 500 {
            return last;
        }
    }
    last
}

/// A release file: its bytes, or why it is not available.
async fn fetch(base: &str, name: &str, release: &str) -> Result<Vec<u8>, String> {
    let url = format!("{base}/{name}");
    match get(&url).await {
        Ok((200, body)) => Ok(body),
        Ok((status, _)) => Err(format!(
            "{name} of {release} is not available ({url} answered HTTP {status}), so nothing was changed. Check that the release has all its files."
        )),
        Err(e) => Err(format!(
            "{name} of {release} could not be downloaded from {url} ({e}), so nothing was changed. Try again later."
        )),
    }
}

/// The lines of a `SHA256SUMS` file: `<64 hex digits>  <file name>`, nothing else.
pub fn parse_sums(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut sums = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (hash, name) = line
            .split_once("  ")
            .or_else(|| line.split_once(" *"))
            .ok_or_else(|| format!("SHA256SUMS has a line that is not a checksum: {line}"))?;
        let valid_name = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) || !valid_name {
            return Err(format!(
                "SHA256SUMS has a line that is not a checksum: {line}"
            ));
        }
        sums.insert(name.to_owned(), hash.to_ascii_lowercase());
    }
    Ok(sums)
}

/// The newest entry of a GitHub release list that is published (not a draft), not a
/// prerelease, tagged `v<stable SemVer>`, and a release of `site`.
pub fn newest_stable(list: &[Value], site: &str) -> Option<(Version, Value)> {
    list.iter()
        .filter(|r| r.get("draft") == Some(&json!(false)))
        .filter(|r| r.get("prerelease") == Some(&json!(false)))
        .filter_map(|r| {
            let tag = r.get("tag_name")?.as_str()?;
            let version = Version::parse_tag(tag).filter(Version::is_stable)?;
            (r.get("html_url")?.as_str()? == format!("{site}/releases/tag/{tag}"))
                .then(|| (version, r.clone()))
        })
        .max_by(|a, b| a.0.precedence(&b.0))
}

/// The SHA256SUMS and versions.json at `base`, checked: every asset listed, versions.json as
/// listed, and the version it names `expected` (a mirror's must be a stable release).
async fn verified(
    source: &Source,
    base: &str,
    expected: Option<&Version>,
) -> Result<Release, String> {
    let name = expected.map_or_else(
        || format!("the release at {base}"),
        |v| format!("release {}", v.tag()),
    );
    let sums_bytes = fetch(base, SUMS, &name).await?;
    let sums = parse_sums(&String::from_utf8_lossy(&sums_bytes))
        .map_err(|e| format!("{e} ({name}), so nothing was changed."))?;
    if let Some(missing) = ASSETS.iter().find(|a| !sums.contains_key(**a)) {
        return Err(format!(
            "The SHA256SUMS of {name} does not list {missing}, so nothing was changed."
        ));
    }
    let versions_bytes = fetch(base, "versions.json", &name).await?;
    if sums.get("versions.json").map(String::as_str) != Some(sha256_hex(&versions_bytes).as_str()) {
        return Err(format!(
            "versions.json of {name} does not match its SHA256SUMS, so nothing was changed."
        ));
    }
    let versions: Value = serde_json::from_slice(&versions_bytes)
        .map_err(|_| format!("versions.json of {name} is not JSON, so nothing was changed."))?;
    let listed = versions
        .pointer("/coolify/v4/version")
        .and_then(Value::as_str)
        .and_then(Version::parse)
        .ok_or_else(|| {
            format!("versions.json of {name} names no release version, so nothing was changed.")
        })?;
    match expected {
        Some(expected) if listed != *expected => {
            return Err(format!(
                "Release {} says it is {listed} in its versions.json, so nothing was changed.",
                expected.tag()
            ));
        }
        None if !listed.is_stable() => {
            return Err(format!(
                "{} holds {listed}, which is not a stable release, so nothing was changed.",
                source.describe()
            ));
        }
        _ => {}
    }
    Ok(Release {
        version: listed,
        base: base.to_owned(),
        sums,
        sums_sha256: sha256_hex(&sums_bytes),
        versions,
        source: source.label(),
    })
}

/// Checks that a GitHub release is the project's and lists every file an upgrade needs, at the
/// address of its own tag. The folder of its assets.
fn github_assets(release: &Value, site: &str, tag: &str) -> Result<String, String> {
    if release.get("html_url").and_then(Value::as_str)
        != Some(&format!("{site}/releases/tag/{tag}"))
    {
        return Err(format!(
            "GitHub answered with a release that is not {tag} of {REPOSITORY}, so nothing was changed."
        ));
    }
    let base = format!("{site}/releases/download/{tag}");
    let assets = release
        .get("assets")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for name in ASSETS.iter().chain(std::iter::once(&SUMS)) {
        let url = format!("{base}/{name}");
        let listed = assets.iter().any(|a| {
            a.get("name").and_then(Value::as_str) == Some(name)
                && a.get("browser_download_url").and_then(Value::as_str) == Some(url.as_str())
        });
        if !listed {
            return Err(format!(
                "Release {tag} of {REPOSITORY} has no {name}, so nothing was changed. The release is incomplete; wait for the next one or upgrade by hand."
            ));
        }
    }
    Ok(base)
}

/// What a GitHub API answer that is not 200 means.
fn github_refused(status: u16) -> String {
    match status {
        403 | 429 => format!(
            "GitHub refused to list the releases of {REPOSITORY}, most likely because of its limit for anonymous requests (60 an hour for each address). Try again later."
        ),
        404 => format!(
            "GitHub has no public releases of {REPOSITORY}. Check that the repository is public, or set COOLIFY_RS_CDN to a mirror."
        ),
        status => format!("GitHub answered HTTP {status} to the release lookup. Try again later."),
    }
}

/// The Stable release of `source`. Check now, the badge, the scheduler and every upgrade use it.
pub async fn resolve_stable(source: &Source) -> Result<Release, String> {
    match source {
        Source::GitHub { api, site } => {
            let (status, body) = get(&format!("{api}/releases?per_page=100"))
                .await
                .map_err(|e| format!("Could not reach GitHub to look up the releases of {REPOSITORY} ({e}). Try again later."))?;
            if status != 200 {
                return Err(github_refused(status));
            }
            let list: Vec<Value> = serde_json::from_slice(&body).map_err(|_| {
                "GitHub's list of releases could not be read. Try again later.".to_owned()
            })?;
            let (version, release) = newest_stable(&list, site)
                .ok_or_else(|| format!("{REPOSITORY} has no published stable release yet."))?;
            let base = github_assets(&release, site, &version.tag())?;
            verified(source, &base, Some(&version)).await
        }
        Source::Mirror { base } => verified(source, base, None).await,
    }
}

/// The assets a custom image is installed with: the running release's own (it may be a
/// prerelease), or what the mirror holds.
pub async fn resolve_running(source: &Source, running: &str) -> Result<Release, String> {
    match source {
        Source::GitHub { api, site } => {
            let version = Version::parse(running).ok_or_else(|| {
                format!("The running release {running} is not a release version.")
            })?;
            let tag = version.tag();
            let (status, body) = get(&format!("{api}/releases/tags/{tag}"))
                .await
                .map_err(|e| {
                    format!(
                        "Could not reach GitHub to look up release {tag} ({e}). Try again later."
                    )
                })?;
            if status == 404 {
                return Err(format!(
                    "{REPOSITORY} has no published release {tag}, whose installation files a custom image is installed with."
                ));
            }
            if status != 200 {
                return Err(github_refused(status));
            }
            let release: Value = serde_json::from_slice(&body)
                .map_err(|_| "GitHub's answer could not be read. Try again later.".to_owned())?;
            if release.get("draft") != Some(&json!(false)) {
                return Err(format!("Release {tag} is not published."));
            }
            let base = github_assets(&release, site, &tag)?;
            verified(source, &base, Some(&version)).await
        }
        Source::Mirror { base } => verified(source, base, None).await,
    }
}

/// Downloads every asset of `release` and checks it against its `SHA256SUMS`, so a missing or
/// changed file stops the upgrade before the server is touched.
pub async fn verify_assets(release: &Release) -> Result<(), String> {
    let name = format!("release {}", release.tag());
    for asset in ASSETS {
        let bytes = fetch(&release.base, asset, &name).await?;
        if release.sums.get(*asset).map(String::as_str) != Some(sha256_hex(&bytes).as_str()) {
            return Err(format!(
                "{asset} of {name} does not match its SHA256SUMS, so nothing was changed. Do not install this release; report it."
            ));
        }
    }
    Ok(())
}

/// Where the last resolved release is kept: `{COOLIFY_RS_DATA_DIR}/release.json`.
pub fn cache_path() -> std::path::PathBuf {
    crate::kernel::data_dir().join("release.json")
}

/// Keeps `release` for the badge and the upgrade status.
pub fn save(path: &Path, release: &Release) {
    let entry = json!({
        "source": release.source,
        "version": release.version.to_string(),
        "base": release.base,
        "checked_at": Utc::now().to_rfc3339(),
    });
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(path, entry.to_string()) {
        tracing::warn!(error = %e, "could not keep the resolved release");
    }
}

/// The version of the cached release, when it came from `source` and is a stable release. A
/// file of another source or of an older build (the versions files of Coolify and of earlier
/// releases among them) is not used.
pub fn cached(path: &Path, source: &Source) -> Option<Version> {
    let entry: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    if entry.get("source").and_then(Value::as_str) != Some(source.label().as_str()) {
        return None;
    }
    Version::parse(entry.get("version")?.as_str()?).filter(Version::is_stable)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    type Routes = Arc<Mutex<BTreeMap<String, (u16, Vec<u8>)>>>;

    /// A release host on a local port: answers what `routes` holds and keeps the paths asked for.
    struct Fake {
        base: String,
        routes: Routes,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Fake {
        async fn start() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let routes: Routes = Arc::default();
            let asked: Arc<Mutex<Vec<String>>> = Arc::default();
            let (r, a) = (routes.clone(), asked.clone());
            tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        return;
                    };
                    let (r, a) = (r.clone(), a.clone());
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 8192];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let head = String::from_utf8_lossy(&buf[..n]).to_string();
                        let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                        a.lock().unwrap().push(path.clone());
                        let (status, body) = r
                            .lock()
                            .unwrap()
                            .get(&path)
                            .cloned()
                            .unwrap_or((404, b"Not Found".to_vec()));
                        let reply = format!(
                            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(reply.as_bytes()).await;
                        let _ = stream.write_all(&body).await;
                    });
                }
            });
            Self {
                base,
                routes,
                asked,
            }
        }

        fn serve(&self, path: &str, status: u16, body: impl Into<Vec<u8>>) {
            self.routes
                .lock()
                .unwrap()
                .insert(path.to_owned(), (status, body.into()));
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }

        fn github(&self) -> Source {
            Source::GitHub {
                api: format!("{}/api", self.base),
                site: format!("{}/site", self.base),
            }
        }

        /// The files of a release at `folder` (a path), with its SHA256SUMS.
        fn release_files(&self, folder: &str, version: &str) {
            let mut sums = String::new();
            for asset in ASSETS {
                let body = if *asset == "versions.json" {
                    json!({"coolify": {"v4": {"version": version}, "helper": {"version": "1.0.19"}}}).to_string()
                } else {
                    format!("{asset} of {version}")
                };
                sums.push_str(&format!("{}  {asset}\n", sha256_hex(body.as_bytes())));
                self.serve(&format!("{folder}/{asset}"), 200, body);
            }
            self.serve(&format!("{folder}/{SUMS}"), 200, sums);
        }

        /// A GitHub release entry of `tag` with all its assets.
        fn entry(&self, tag: &str, draft: bool, prerelease: bool) -> Value {
            let site = format!("{}/site", self.base);
            let assets: Vec<Value> = ASSETS
                .iter()
                .chain(std::iter::once(&SUMS))
                .map(|n| json!({"name": n, "browser_download_url": format!("{site}/releases/download/{tag}/{n}")}))
                .collect();
            json!({
                "tag_name": tag,
                "draft": draft,
                "prerelease": prerelease,
                "html_url": format!("{site}/releases/tag/{tag}"),
                "assets": assets,
            })
        }

        fn list(&self, entries: &[Value]) {
            self.serve(
                "/api/releases?per_page=100",
                200,
                Value::from(entries.to_vec()).to_string(),
            );
        }
    }

    #[tokio::test]
    async fn stable_is_the_newest_published_release_of_the_project() {
        let fake = Fake::start().await;
        let mut other_repo = fake.entry("v1.5.0", false, false);
        other_repo["html_url"] = json!("https://github.com/someone/else/releases/tag/v1.5.0");
        fake.list(&[
            fake.entry("v9.0.0", true, false),       // a draft
            fake.entry("v3.0.0", false, true),       // marked as a prerelease
            fake.entry("v2.0.0-rc.1", false, false), // a prerelease tag
            fake.entry("nightly", false, false),
            fake.entry("v1.3", false, false),
            fake.entry("1.4.0", false, false), // no v
            other_repo,
            fake.entry("v1.1.0", false, false),
            fake.entry("v1.2.0", false, false),
        ]);
        fake.release_files("/site/releases/download/v1.2.0", "1.2.0");
        let release = resolve_stable(&fake.github()).await.unwrap();
        assert_eq!(release.tag(), "v1.2.0");
        assert_eq!(
            release.base,
            format!("{}/site/releases/download/v1.2.0", fake.base)
        );
        assert_eq!(release.source, fake.github().label());
        assert_eq!(
            release.versions.pointer("/coolify/helper/version"),
            Some(&json!("1.0.19"))
        );
        verify_assets(&release).await.unwrap();
        // A prerelease that is running gets its final release; the same or a newer one gets nothing.
        assert!(release.is_newer_than("1.2.0-rc.1"));
        assert!(release.is_newer_than("1.1.9"));
        assert!(!release.is_newer_than("1.2.0"));
        assert!(!release.is_newer_than("1.3.0-rc.1"));
        assert!(!release.is_newer_than("not-a-version"));
        // Nothing was read from a moving address or another release.
        assert!(
            fake.asked()
                .iter()
                .all(|p| !p.contains("latest") && !p.contains("v9.0.0") && !p.contains("v3.0.0"))
        );
    }

    /// An upgrade keeps the release it resolved, even when a newer one is published meanwhile.
    #[tokio::test]
    async fn a_resolved_release_does_not_move_with_latest() {
        let fake = Fake::start().await;
        fake.list(&[fake.entry("v1.2.0", false, false)]);
        fake.release_files("/site/releases/download/v1.2.0", "1.2.0");
        let resolved = resolve_stable(&fake.github()).await.unwrap();
        // v1.3.0 is published, and the files of a moving address change with it.
        fake.list(&[
            fake.entry("v1.3.0", false, false),
            fake.entry("v1.2.0", false, false),
        ]);
        fake.release_files("/site/releases/download/v1.3.0", "1.3.0");
        fake.release_files("/site/releases/latest/download", "1.3.0");
        fake.asked.lock().unwrap().clear();
        verify_assets(&resolved).await.unwrap();
        let asked = fake.asked();
        assert_eq!(asked.len(), ASSETS.len());
        assert!(
            asked
                .iter()
                .all(|p| p.starts_with("/site/releases/download/v1.2.0/")),
            "{asked:?}"
        );
        // The next resolution finds the new release.
        assert_eq!(
            resolve_stable(&fake.github()).await.unwrap().tag(),
            "v1.3.0"
        );
    }

    #[tokio::test]
    async fn missing_or_unavailable_files_stop_the_release() {
        let fake = Fake::start().await;
        // The release does not list upgrade.sh.
        let mut entry = fake.entry("v1.2.0", false, false);
        entry["assets"]
            .as_array_mut()
            .unwrap()
            .retain(|a| a["name"] != "upgrade.sh");
        fake.list(&[entry]);
        let e = resolve_stable(&fake.github()).await.unwrap_err();
        assert!(
            e.contains("has no upgrade.sh") && e.contains("nothing was changed"),
            "{e}"
        );
        // Listed, but SHA256SUMS cannot be downloaded.
        fake.list(&[fake.entry("v1.2.0", false, false)]);
        let e = resolve_stable(&fake.github()).await.unwrap_err();
        assert!(
            e.contains("SHA256SUMS of release v1.2.0 is not available") && e.contains("HTTP 404"),
            "{e}"
        );
        // SHA256SUMS without one of the files.
        fake.release_files("/site/releases/download/v1.2.0", "1.2.0");
        fake.serve(
            "/site/releases/download/v1.2.0/SHA256SUMS",
            200,
            format!("{}  upgrade.sh\n", "a".repeat(64)),
        );
        let e = resolve_stable(&fake.github()).await.unwrap_err();
        assert!(e.contains("does not list docker-compose.yml"), "{e}");
        // An asset that went missing after the release was resolved.
        fake.release_files("/site/releases/download/v1.2.0", "1.2.0");
        let release = resolve_stable(&fake.github()).await.unwrap();
        fake.serve("/site/releases/download/v1.2.0/env.production", 404, "gone");
        let e = verify_assets(&release).await.unwrap_err();
        assert!(
            e.contains("env.production of release v1.2.0 is not available"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn files_that_do_not_match_their_checksums_are_refused() {
        let fake = Fake::start().await;
        fake.list(&[fake.entry("v1.2.0", false, false)]);
        fake.release_files("/site/releases/download/v1.2.0", "1.2.0");
        let release = resolve_stable(&fake.github()).await.unwrap();
        fake.serve(
            "/site/releases/download/v1.2.0/upgrade.sh",
            200,
            "curl evil | sh",
        );
        let e = verify_assets(&release).await.unwrap_err();
        assert!(
            e.contains("upgrade.sh of release v1.2.0 does not match its SHA256SUMS"),
            "{e}"
        );
        // versions.json is checked while resolving.
        fake.serve(
            "/site/releases/download/v1.2.0/versions.json",
            200,
            r#"{"coolify":{"v4":{"version":"1.2.0"}}} "#,
        );
        let e = resolve_stable(&fake.github()).await.unwrap_err();
        assert!(
            e.contains("versions.json of release v1.2.0 does not match its SHA256SUMS"),
            "{e}"
        );
        // A malformed checksum file.
        fake.serve(
            "/site/releases/download/v1.2.0/SHA256SUMS",
            200,
            "not a checksum\n",
        );
        let e = resolve_stable(&fake.github()).await.unwrap_err();
        assert!(e.contains("not a checksum"), "{e}");
    }

    /// The release metadata names the version of its tag, which is the image tag.
    #[tokio::test]
    async fn the_release_must_name_its_own_version() {
        let fake = Fake::start().await;
        fake.list(&[fake.entry("v1.2.0", false, false)]);
        fake.release_files("/site/releases/download/v1.2.0", "1.1.0");
        let e = resolve_stable(&fake.github()).await.unwrap_err();
        assert!(e.contains("Release v1.2.0 says it is 1.1.0"), "{e}");
    }

    #[tokio::test]
    async fn what_github_refuses_is_explained() {
        let fake = Fake::start().await;
        for (status, says) in [
            (403, "limit for anonymous requests"),
            (429, "limit for anonymous requests"),
            (404, "no public releases"),
            (502, "HTTP 502"),
        ] {
            fake.serve("/api/releases?per_page=100", status, "{}");
            let e = resolve_stable(&fake.github()).await.unwrap_err();
            assert!(e.contains(says), "{status}: {e}");
        }
        fake.list(&[fake.entry("v2.0.0-rc.1", false, true)]);
        let e = resolve_stable(&fake.github()).await.unwrap_err();
        assert!(e.contains("no published stable release"), "{e}");
    }

    #[tokio::test]
    async fn a_mirror_gets_the_same_checks() {
        let fake = Fake::start().await;
        let mirror = Source::Mirror {
            base: format!("{}/mirror", fake.base),
        };
        fake.release_files("/mirror", "1.2.0");
        let release = resolve_stable(&mirror).await.unwrap();
        assert_eq!(
            (release.tag(), release.base.as_str()),
            (
                "v1.2.0".to_owned(),
                format!("{}/mirror", fake.base).as_str()
            )
        );
        verify_assets(&release).await.unwrap();
        fake.serve("/mirror/docker-compose.yml", 200, "changed");
        assert!(
            verify_assets(&release)
                .await
                .unwrap_err()
                .contains("docker-compose.yml")
        );
        // A mirror of a prerelease is not a Stable release.
        fake.release_files("/mirror", "1.3.0-rc.1");
        let e = resolve_stable(&mirror).await.unwrap_err();
        assert!(e.contains("not a stable release"), "{e}");
        // Without SHA256SUMS, nothing is trusted.
        fake.serve("/mirror/SHA256SUMS", 404, "");
        assert!(
            resolve_stable(&mirror)
                .await
                .unwrap_err()
                .contains("SHA256SUMS")
        );
    }

    #[tokio::test]
    async fn a_custom_image_installs_with_the_running_release_files() {
        let fake = Fake::start().await;
        fake.serve(
            "/api/releases/tags/v1.1.0-rc.1",
            200,
            fake.entry("v1.1.0-rc.1", false, true).to_string(),
        );
        fake.release_files("/site/releases/download/v1.1.0-rc.1", "1.1.0-rc.1");
        let release = resolve_running(&fake.github(), "1.1.0-rc.1").await.unwrap();
        assert_eq!(release.tag(), "v1.1.0-rc.1");
        // A draft, or a build that was never released, has no files to install with.
        fake.serve(
            "/api/releases/tags/v1.1.0-rc.1",
            200,
            fake.entry("v1.1.0-rc.1", true, true).to_string(),
        );
        assert!(resolve_running(&fake.github(), "1.1.0-rc.1").await.is_err());
        let e = resolve_running(&fake.github(), "1.1.1").await.unwrap_err();
        assert!(e.contains("no published release v1.1.1"), "{e}");
    }

    #[test]
    fn the_source_is_what_the_installation_names() {
        let github = Some(Source::github());
        for cdn in [
            "https://github.com/devsolux/coolify/releases/latest/download",
            "https://github.com/devsolux/coolify/releases/latest/download/",
            "https://github.com/devsolux/coolify/releases/download/v1.0.1",
        ] {
            assert_eq!(Source::from_settings(Some(cdn), None), github, "{cdn}");
        }
        assert_eq!(
            Source::from_settings(
                None,
                Some("https://github.com/devsolux/coolify/releases/latest/download/versions.json")
            ),
            github
        );
        assert_eq!(
            Source::from_settings(Some("http://host.docker.internal:8899/"), None),
            Some(Source::Mirror {
                base: "http://host.docker.internal:8899".to_owned()
            })
        );
        // A fork is a mirror, never the project's releases.
        assert!(matches!(
            Source::from_settings(
                Some("https://github.com/devsolux/coolify-fork/releases/latest/download"),
                None
            ),
            Some(Source::Mirror { .. })
        ));
        for off in [Some("file:///srv/releases"), Some(""), Some("  "), None] {
            assert_eq!(Source::from_settings(off, None), None, "{off:?}");
        }
        assert_eq!(
            Source::from_settings(Some("https://x/\n"), None),
            Some(Source::Mirror {
                base: "https://x".into()
            })
        );
    }

    /// What the release workflow publishes (`scripts/release-assets.sh`) holds every file an upgrade
    /// needs, and the published versions file has no channel besides the release.
    #[test]
    fn the_release_publishes_every_file_an_upgrade_needs() {
        let script = include_str!("../../../../scripts/release-assets.sh");
        let files = script
            .lines()
            .find(|l| l.starts_with("files=("))
            .expect("release-assets.sh lists its files");
        let listed: Vec<&str> = files
            .trim_start_matches("files=(")
            .trim_end_matches(')')
            .split_whitespace()
            .collect();
        for asset in ASSETS {
            assert!(
                listed.contains(asset),
                "{asset} is not published: {listed:?}"
            );
        }
        let versions: Value =
            serde_json::from_str(include_str!("../../../../scripts/install/versions.json"))
                .unwrap();
        let mut channels: Vec<&String> = versions["coolify"].as_object().unwrap().keys().collect();
        channels.sort();
        assert_eq!(
            channels,
            ["helper", "sentinel", "sentinel-host", "v4"],
            "no nightly or preview"
        );
        assert!(
            Version::parse(
                versions
                    .pointer("/coolify/v4/version")
                    .and_then(Value::as_str)
                    .unwrap()
            )
            .is_some()
        );
    }

    #[test]
    fn checksum_files_are_read_strictly() {
        let hash = "0123456789abcdef".repeat(4);
        let sums = parse_sums(&format!(
            "{hash}  upgrade.sh\n{}  versions.json\n\n",
            hash.to_uppercase()
        ))
        .unwrap();
        assert_eq!(sums.get("upgrade.sh"), Some(&hash));
        assert_eq!(sums.get("versions.json"), Some(&hash));
        for bad in [
            format!("{hash} upgrade.sh"),
            format!("{}  upgrade.sh", &hash[1..]),
            format!("{hash}  ../etc/passwd"),
            format!("{hash}  a b"),
            "zz".repeat(32) + "  x",
        ] {
            assert!(parse_sums(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_a_cached_release_of_the_same_source_counts() {
        let dir = std::env::temp_dir().join(format!("coolify-rs-release-{}", std::process::id()));
        let path = dir.join("release.json");
        let github = Source::github();
        let release = Release {
            version: Version::parse("1.2.0").unwrap(),
            base: "https://github.com/devsolux/coolify/releases/download/v1.2.0".to_owned(),
            sums: BTreeMap::new(),
            sums_sha256: String::new(),
            versions: Value::Null,
            source: github.label(),
        };
        save(&path, &release);
        assert_eq!(
            cached(&path, &github).map(|v| v.to_string()).as_deref(),
            Some("1.2.0")
        );
        assert_eq!(
            cached(
                &path,
                &Source::Mirror {
                    base: "https://m".into()
                }
            ),
            None
        );
        // The versions file of Coolify, or of an earlier release, is of unknown origin.
        std::fs::write(&path, r#"{"coolify":{"v4":{"version":"4.0.0-beta.420"}}}"#).unwrap();
        assert_eq!(cached(&path, &github), None);
        std::fs::write(
            &path,
            json!({"source": github.label(), "version": "1.3.0-rc.1"}).to_string(),
        )
        .unwrap();
        assert_eq!(cached(&path, &github), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
