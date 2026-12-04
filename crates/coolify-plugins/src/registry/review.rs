//! The checks of a registry change that need no build (ADR 0010, section 7): metadata, the capability
//! difference to the previous version, immutability of published versions, and the review tier. The
//! registry workflow runs them with `coolify-rs plugin review registry --published <dir>`, against the
//! signed index it published last ([`last_published`]), and then rebuilds every new version
//! (`scripts/registry-rebuild.sh`).

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use super::index::{Build, Entry, Index, Release, compare_versions, github_owner};
use super::signing::{self, TrustedKey};
use crate::manifest::{Capabilities, Manifest};

/// OSI-approved licenses accepted for plugins, by SPDX id.
pub const OSI_LICENSES: &[&str] = &[
    "0BSD",
    "AFL-3.0",
    "AGPL-3.0-only",
    "AGPL-3.0-or-later",
    "Apache-2.0",
    "Artistic-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CDDL-1.0",
    "EPL-2.0",
    "EUPL-1.2",
    "GPL-2.0-only",
    "GPL-2.0-or-later",
    "GPL-3.0-only",
    "GPL-3.0-or-later",
    "ISC",
    "LGPL-2.1-only",
    "LGPL-2.1-or-later",
    "LGPL-3.0-only",
    "LGPL-3.0-or-later",
    "MIT",
    "MIT-0",
    "MPL-2.0",
    "MulanPSL-2.0",
    "NCSA",
    "OSL-3.0",
    "PostgreSQL",
    "UPL-1.0",
    "Unlicense",
    "Zlib",
];
/// License exceptions allowed after `WITH`.
const EXCEPTIONS: &[&str] = &["LLVM-exception", "Classpath-exception-2.0"];

/// Publishers that cannot be used: `catalog` would collide with `/api/v1/plugins/catalog/...`.
const RESERVED_PUBLISHERS: &[&str] = &["catalog"];

/// The publisher of the first-party plugins, `plugins/official` in this repository.
pub const FIRST_PARTY: &str = "coolify-rs";
/// The only repository first-party versions are built from. Other publishers must own their source
/// repository; this one is held by the `devsolux` account instead, and a GitHub account named
/// `coolify-rs` publishes nothing as first party.
pub const FIRST_PARTY_SOURCE: &str = "https://github.com/devsolux/coolify";

static AFFILIATION: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)\b(official|officially|endorsed|certified|sponsored|affiliated|partnered)\b",
        r"(?i)\b(by|from)\s+(the\s+)?coolify(-rs)?\b",
        r"(?i)\bcoolify(-rs)?\s+(team|labs|maintainers|developers)\b",
    ]
    .iter()
    .map(|p| Regex::new(p).unwrap_or_else(|_| unreachable!()))
    .collect()
});

/// Who has to approve a change (the table in ADR 0010, section 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Yanking, revoking: one maintainer.
    OneMaintainer,
    /// A new version with the same or fewer capabilities: one maintainer checks the source diff.
    OneMaintainerSourceDiff,
    /// A new plugin: one maintainer reads the source and confirms the capabilities match its purpose.
    OneMaintainerFullReview,
    /// More capabilities, or any new `http` host or `ui` panel (both send the plugin's data out): two
    /// maintainers.
    TwoMaintainers,
    /// `resources` or `deploy` held by a new plugin, or added or widened by a version: two maintainers and
    /// a security review of every code path that uses them (ADR 0011, section 5).
    TwoMaintainersSecurityReview,
}

impl Tier {
    pub fn describe(self) -> &'static str {
        match self {
            Tier::OneMaintainer => "one maintainer",
            Tier::OneMaintainerSourceDiff => {
                "one maintainer checks the source diff since the approved version"
            }
            Tier::OneMaintainerFullReview => {
                "one maintainer reads the source and confirms the capabilities match the stated purpose"
            }
            Tier::TwoMaintainers => {
                "two maintainers (more capabilities, or a new http host or ui panel)"
            }
            Tier::TwoMaintainersSecurityReview => {
                "two maintainers and a security review of every code path that uses resources or deploy"
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub id: String,
    pub version: Option<String>,
    /// `new_plugin`, `new_version`, `yanked`, `unyanked`, `revoked`, `unrevoked`.
    pub kind: &'static str,
    /// The version the capabilities are compared with.
    pub previous: Option<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub tier: Tier,
}

/// A version the CI must rebuild and run `coolify-rs plugin check` on.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BuildJob {
    pub id: String,
    pub version: String,
    pub source: String,
    pub commit: String,
    pub toolchain: String,
    pub builder: String,
    pub build: Build,
    pub sha256: String,
    pub url: String,
    /// `plugin.toml` of the version, for `coolify-rs plugin check`.
    pub manifest_toml: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Review {
    /// What the change was compared with, such as the signed index the workflow published last.
    pub base: Option<String>,
    pub changes: Vec<Change>,
    pub builds: Vec<BuildJob>,
    pub errors: Vec<String>,
}

impl Review {
    pub fn tier(&self) -> Option<Tier> {
        self.changes.iter().map(|c| c.tier).max()
    }

    /// A Markdown summary of the change, for the workflow run.
    pub fn markdown(&self) -> String {
        let mut out = String::from("## Plugin registry review\n\n");
        if let Some(base) = &self.base {
            out.push_str(&format!("Compared with {base}.\n\n"));
        }
        if self.changes.is_empty() {
            out.push_str("No plugin changes.\n");
        }
        for c in &self.changes {
            let version = c.version.as_deref().unwrap_or("");
            out.push_str(&format!("### `{}` {version} ({})\n\n", c.id, c.kind));
            if let Some(p) = &c.previous {
                out.push_str(&format!("Compared with {p}.\n\n"));
            }
            for a in &c.added {
                out.push_str(&format!("- **added** {a}\n"));
            }
            for r in &c.removed {
                out.push_str(&format!("- removed {r}\n"));
            }
            out.push_str(&format!("\nReview: {}.\n\n", c.tier.describe()));
        }
        if let Some(t) = self.tier() {
            out.push_str(&format!("**Required review: {}.**\n\n", t.describe()));
        }
        if !self.errors.is_empty() {
            out.push_str("### Problems\n\n");
            for e in &self.errors {
                out.push_str(&format!("- {e}\n"));
            }
        }
        out
    }
}

/// The capability list as single items, so additions are visible one by one.
pub fn capability_items(c: &Capabilities) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for e in &c.events {
        out.insert(format!("events: {e}"));
    }
    if c.storage {
        out.insert("storage".into());
    }
    if c.routes {
        out.insert("routes".into());
    }
    for h in &c.http {
        out.insert(format!("http: {h}"));
    }
    for k in &c.resources {
        out.insert(format!("resources: {k}"));
    }
    if c.deploy {
        out.insert("deploy".into());
    }
    // One item per panel: a panel can send what the plugin's routes return to another site (ADR 0013),
    // so a new slot or path is a new way out, like a new `http` host.
    for p in &c.ui {
        out.insert(format!("ui: {} {}", p.slot, p.path));
    }
    out
}

/// Capabilities that reach Coolify's data or servers (ADR 0011).
fn high_risk(item: &str) -> bool {
    item == "deploy" || item.starts_with("resources: ")
}

/// Capabilities that send the plugin's data out of coolify-rs: `http` hosts, and `ui` panels, whose frame
/// can navigate itself to another site (ADR 0013, residual risk).
fn sends_out(item: &str) -> bool {
    item.starts_with("http: ") || item.starts_with("ui: ")
}

/// Whether a publisher name looks like coolify-rs's own: `coolify` in it, also spelled with look-alike
/// characters (`c00lify`, `coolify-labs`). Only [`FIRST_PARTY`] may carry it.
fn impersonates_first_party(publisher: &str) -> bool {
    publisher != FIRST_PARTY && skeleton(publisher).contains(&skeleton("coolify"))
}

/// The repository part of a source URL, for comparing: no trailing `/` or `.git`, lowercase (GitHub owners
/// and repositories are case-insensitive).
fn repository(url: &str) -> String {
    let url = url.trim_end_matches('/');
    url.strip_suffix(".git").unwrap_or(url).to_ascii_lowercase()
}

/// Whether the manifest's `source` (where the plugin says its code is) lies in the repository the version is
/// built from: that repository itself, or a path inside it. Otherwise a plugin of `acme` could link to the
/// first-party repository.
fn source_matches(manifest_source: &str, release_source: &str) -> bool {
    let repo = repository(release_source);
    let claimed = repository(manifest_source);
    claimed == repo || claimed.starts_with(&format!("{repo}/"))
}

/// Whether `license` is an SPDX expression of OSI-approved licenses only.
pub fn license_allowed(license: &str) -> bool {
    let text = license.replace(['(', ')'], " ");
    let mut tokens = text.split_whitespace().peekable();
    let mut seen = false;
    while let Some(t) = tokens.next() {
        match t {
            "OR" | "AND" => {}
            "WITH" => match tokens.next() {
                Some(e) if EXCEPTIONS.contains(&e) => {}
                _ => return false,
            },
            id => {
                if !OSI_LICENSES.contains(&id) {
                    return false;
                }
                seen = true;
            }
        }
    }
    seen
}

/// A phrase claiming affiliation with coolify-rs or Coolify, if any.
pub fn claims_affiliation(text: &str) -> Option<String> {
    AFFILIATION
        .iter()
        .find_map(|re| re.find(text).map(|m| m.as_str().to_owned()))
}

/// Edit distance (insertions, deletions, substitutions).
pub fn levenshtein(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// How an id looks: characters that are easy to confuse become one, separators disappear.
fn skeleton(id: &str) -> String {
    id.to_lowercase()
        .replace("rn", "m")
        .replace("vv", "w")
        .chars()
        .filter_map(|c| match c {
            '-' | '_' | '.' => None,
            '0' => Some('o'),
            '1' | 'i' => Some('l'),
            '3' => Some('e'),
            '5' => Some('s'),
            c => Some(c),
        })
        .collect()
}

/// An existing id of another publisher that `id` looks like.
pub fn typosquats<'a>(id: &str, existing: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let publisher = id.split('/').next().unwrap_or_default();
    existing.into_iter().find(|other| {
        let other_publisher = other.split('/').next().unwrap_or_default();
        if *other == id || other_publisher == publisher {
            return false;
        }
        let limit = if id.len().min(other.len()) < 12 { 1 } else { 2 };
        skeleton(id) == skeleton(other) || levenshtein(id, other) <= limit
    })
}

fn manifest_toml(m: &Manifest) -> String {
    toml::to_string(m).unwrap_or_default()
}

/// Compares a registry change (`head`) with the registry as last published (`base`).
pub fn review(base: &[Entry], head: &[Entry]) -> Review {
    let mut out = Review::default();
    let base_ids: Vec<&str> = base.iter().map(|e| e.id.as_str()).collect();

    for old in base {
        if !head.iter().any(|e| e.id == old.id) {
            out.errors.push(format!(
                "{}: plugins are never removed from the registry; revoke it instead",
                old.id
            ));
        }
    }

    for entry in head {
        let id = &entry.id;
        let before = base.iter().find(|e| e.id == *id);
        let publisher = id.split('/').next().unwrap_or_default();

        if before.is_none() {
            if RESERVED_PUBLISHERS.contains(&publisher) {
                out.errors.push(format!(
                    "{id}: the publisher name {publisher:?} is reserved"
                ));
            }
            if impersonates_first_party(publisher) {
                out.errors.push(format!(
                    "{id}: the publisher name {publisher:?} looks like coolify-rs's own; only the first-party plugins are published as {FIRST_PARTY}"
                ));
            }
            let others = base_ids
                .iter()
                .copied()
                .chain(head.iter().map(|e| e.id.as_str()));
            if let Some(similar) = typosquats(id, others) {
                out.errors.push(format!(
                    "{id}: the id looks too much like {similar} (possible typosquatting); a maintainer must confirm"
                ));
            }
        }

        // Revocation.
        let was_revoked = before.and_then(|b| b.revoked.as_ref()).is_some();
        match (was_revoked, entry.revoked.is_some()) {
            (false, true) => out
                .changes
                .push(simple(id, None, "revoked", Tier::OneMaintainer)),
            (true, false) => out
                .changes
                .push(simple(id, None, "unrevoked", Tier::TwoMaintainers)),
            _ => {}
        }

        if let Some(b) = before {
            for old in &b.versions {
                match entry.find(&old.version) {
                    None => out.errors.push(format!(
                        "{id} {}: published versions are never removed; yank it instead",
                        old.version
                    )),
                    Some(new) => {
                        let mut same = new.clone();
                        same.yanked = old.yanked;
                        if same != *old {
                            out.errors.push(format!(
                                "{id} {}: a published version cannot change; only yanked can",
                                old.version
                            ));
                        } else if new.yanked != old.yanked {
                            let kind = if new.yanked { "yanked" } else { "unyanked" };
                            out.changes.push(simple(
                                id,
                                Some(&new.version),
                                kind,
                                Tier::OneMaintainer,
                            ));
                        }
                    }
                }
            }
        }

        let mut new_versions: Vec<&Release> = entry
            .versions
            .iter()
            .filter(|r| before.is_none_or(|b| b.find(&r.version).is_none()))
            .collect();
        new_versions.sort_by(|a, b| compare_versions(&a.version, &b.version));
        for r in new_versions {
            review_version(&mut out, entry, r, before.is_none(), publisher);
        }
    }
    out
}

fn simple(id: &str, version: Option<&str>, kind: &'static str, tier: Tier) -> Change {
    Change {
        id: id.to_owned(),
        version: version.map(str::to_owned),
        kind,
        previous: None,
        added: vec![],
        removed: vec![],
        tier,
    }
}

fn review_version(out: &mut Review, entry: &Entry, r: &Release, new_plugin: bool, publisher: &str) {
    let id = &entry.id;
    let v = &r.version;
    let manifest = match r.manifest() {
        Ok(m) => m,
        Err(e) => {
            out.errors.push(format!("{id} {v}: {e}"));
            return;
        }
    };
    if !license_allowed(&manifest.license) {
        out.errors.push(format!(
            "{id} {v}: license {:?} is not an OSI-approved SPDX expression we accept",
            manifest.license
        ));
    }
    if publisher == FIRST_PARTY {
        if !r
            .source
            .trim_end_matches(".git")
            .eq_ignore_ascii_case(FIRST_PARTY_SOURCE)
        {
            out.errors.push(format!(
                "{id} {v}: first-party plugins are built from {FIRST_PARTY_SOURCE}, not {:?}",
                r.source
            ));
        }
    } else {
        match github_owner(&r.source) {
            Some(owner) if owner.eq_ignore_ascii_case(publisher) => {}
            owner => out.errors.push(format!(
                "{id} {v}: the publisher {publisher:?} must own the source repository (owner {:?})",
                owner.unwrap_or_default()
            )),
        }
    }
    if let Some(claimed) = &manifest.source
        && !source_matches(claimed, &r.source)
    {
        out.errors.push(format!(
            "{id} {v}: the manifest's source {claimed:?} must be the repository the version is built from ({:?}) or a path in it",
            r.source
        ));
    }
    if publisher != FIRST_PARTY {
        for text in [&manifest.name, &manifest.description] {
            if let Some(phrase) = claims_affiliation(text) {
                out.errors.push(format!(
                    "{id} {v}: {phrase:?} claims an affiliation with coolify-rs or Coolify"
                ));
            }
        }
    }

    // Compare with the closest earlier version that this coolify-rs can read.
    let previous = entry
        .sorted()
        .into_iter()
        .filter(|o| compare_versions(&o.version, v).is_lt())
        .find_map(|o| Some((o.version.clone(), o.manifest().ok()?)));
    let now = capability_items(&manifest.capabilities);
    let (prev_version, then) = match &previous {
        Some((pv, m)) => (Some(pv.clone()), capability_items(&m.capabilities)),
        None => (None, BTreeSet::new()),
    };
    let added: Vec<String> = now.difference(&then).cloned().collect();
    let removed: Vec<String> = then.difference(&now).cloned().collect();
    let new_way_out = added.iter().any(|a| sends_out(a));
    let tier = if added.iter().any(|a| high_risk(a)) {
        Tier::TwoMaintainersSecurityReview
    } else if new_way_out || (previous.is_some() && !added.is_empty()) {
        Tier::TwoMaintainers
    } else if new_plugin || previous.is_none() {
        Tier::OneMaintainerFullReview
    } else {
        Tier::OneMaintainerSourceDiff
    };
    out.changes.push(Change {
        id: id.clone(),
        version: Some(v.clone()),
        kind: if new_plugin {
            "new_plugin"
        } else {
            "new_version"
        },
        previous: prev_version,
        added,
        removed,
        tier,
    });
    out.builds.push(BuildJob {
        id: id.clone(),
        version: v.clone(),
        source: r.source.clone(),
        commit: r.commit.clone(),
        toolchain: r.toolchain.clone(),
        builder: r.builder.clone(),
        build: r.build.clone(),
        sha256: r.sha256.clone(),
        url: r.url.clone(),
        manifest_toml: manifest_toml(&manifest),
    });
}

/// One version of `registry/dist` from the repository's history (`scripts/registry-published.sh`).
#[derive(Debug, Clone)]
pub struct Published {
    /// Where it came from, such as its commit; for messages.
    pub label: String,
    /// `index.json`.
    pub index: Vec<u8>,
    /// `index.json.sig`.
    pub signature: Vec<u8>,
}

/// The index the registry workflow published last: what a registry change is reviewed against.
///
/// `history` is every version of `registry/dist` in the repository's history. The base is the newest of them,
/// by its signed `generated_at`, that a key of `keys` signed while the key was valid; nothing unsigned, or
/// older, can take its place. `head`, `registry/dist` as it is now, must be exactly that index, so a change
/// that also edits, rolls back or removes the index cannot choose its own base. Only when the history holds
/// no index at all is there no base (`None`): every plugin is then new.
pub fn last_published(
    history: &[Published],
    head: Option<&Published>,
    keys: &[TrustedKey],
) -> Result<Option<Index>, String> {
    let mut newest: Option<(&Published, Index)> = None;
    for p in history {
        let Ok(index) = Index::parse(&p.index) else {
            continue;
        };
        if signing::verify(&p.index, &p.signature, keys, index.generated_at).is_err() {
            continue;
        }
        if newest
            .as_ref()
            .is_none_or(|(_, n)| index.generated_at > n.generated_at)
        {
            newest = Some((p, index));
        }
    }
    let Some((last, index)) = newest else {
        if history.is_empty() && head.is_none() {
            return Ok(None);
        }
        return Err(format!(
            "registry/dist: none of its {} versions in the history is an index signed by a trusted key",
            history.len()
        ));
    };
    match head {
        Some(h) if h.index == last.index && h.signature == last.signature => Ok(Some(index)),
        Some(_) => Err(format!(
            "registry/dist is not the index the registry workflow published last ({}); only the workflow writes it",
            last.label
        )),
        None => Err(format!(
            "registry/dist was removed; the registry workflow published it last in {}",
            last.label
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::index::tests::release;
    use serde_json::json;

    fn entry(id: &str, versions: Vec<Release>) -> Entry {
        Entry {
            id: id.into(),
            revoked: None,
            versions,
        }
    }

    #[test]
    fn finds_typosquatting() {
        let existing = ["coolify-rs/deploy-stats", "acme/slack-notify"];
        let it = || existing.iter().copied();
        assert_eq!(
            typosquats("co0lify-rs/deploy-stats", it()),
            Some("coolify-rs/deploy-stats")
        );
        assert_eq!(
            typosquats("coolifyrs/deploy-stats", it()),
            Some("coolify-rs/deploy-stats")
        );
        assert_eq!(
            typosquats("coolify-rs/dep1oy-stats", it()),
            None,
            "same publisher"
        );
        assert_eq!(
            typosquats("evil/deploy-stats", it()),
            None,
            "a different publisher may reuse a name"
        );
        assert_eq!(
            typosquats("acrne/slack-notify", it()),
            Some("acme/slack-notify")
        );
        assert_eq!(
            typosquats("acme1/slack-notify", it()),
            Some("acme/slack-notify")
        );
        assert_eq!(typosquats("bob/slack-notify", it()), None);
        assert_eq!(typosquats("acme/slack-notify", it()), None, "itself");
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("", "abc"), 3);
    }

    #[test]
    fn checks_licenses_and_affiliation_claims() {
        for ok in [
            "MIT",
            "Apache-2.0 OR MIT",
            "(MIT AND Zlib)",
            "Apache-2.0 WITH LLVM-exception",
        ] {
            assert!(license_allowed(ok), "{ok}");
        }
        for bad in [
            "",
            "Proprietary",
            "MIT OR SSPL-1.0",
            "BUSL-1.1",
            "MIT WITH Commons-Clause",
            "CC-BY-4.0",
        ] {
            assert!(!license_allowed(bad), "{bad}");
        }
        assert!(claims_affiliation("The official Slack plugin").is_some());
        assert!(claims_affiliation("Made by the Coolify team").is_some());
        assert!(claims_affiliation("Brought to you by coolify-rs").is_some());
        assert!(claims_affiliation("Sends Coolify deployments to Slack").is_none());
    }

    #[test]
    fn diffs_capabilities_and_picks_the_tier() {
        let id = "acme/deploy-stats";
        let v1 = release(
            id,
            "1.0.0",
            json!({"events": ["deployment.succeeded"], "storage": true}),
        );
        let base = vec![entry(id, vec![v1.clone()])];

        // Same capabilities: one maintainer, source diff.
        let same = release(
            id,
            "1.1.0",
            json!({"events": ["deployment.succeeded"], "storage": true}),
        );
        let r = review(&base, &[entry(id, vec![v1.clone(), same])]);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.changes[0].tier, Tier::OneMaintainerSourceDiff);
        assert_eq!(r.builds.len(), 1);
        assert!(r.builds[0].manifest_toml.contains("[capabilities]"));

        // A new host: two maintainers, and the diff names it.
        let more = release(
            id,
            "2.0.0",
            json!({"events": ["deployment.succeeded"], "http": ["hooks.example.com"]}),
        );
        let r = review(&base, &[entry(id, vec![v1.clone(), more])]);
        let c = &r.changes[0];
        assert_eq!(c.tier, Tier::TwoMaintainers);
        assert_eq!(c.previous.as_deref(), Some("1.0.0"));
        assert_eq!(c.added, ["http: hooks.example.com"]);
        assert_eq!(c.removed, ["storage"]);
        assert!(r.markdown().contains("**added** http: hooks.example.com"));

        // Resource data or deployments: two maintainers and a security review, for new kinds too.
        let reads = release(
            id,
            "1.2.0",
            json!({"events": ["deployment.succeeded"], "storage": true, "resources": ["applications"]}),
        );
        let r = review(&base, &[entry(id, vec![v1.clone(), reads.clone()])]);
        assert_eq!(r.changes[0].tier, Tier::TwoMaintainersSecurityReview);
        assert_eq!(r.changes[0].added, ["resources: applications"]);
        let base2 = vec![entry(id, vec![v1.clone(), reads.clone()])];
        let more = release(
            id,
            "1.3.0",
            json!({"events": ["deployment.succeeded"], "storage": true, "resources": ["applications", "servers"], "deploy": true}),
        );
        let r = review(&base2, &[entry(id, vec![v1.clone(), reads, more])]);
        assert_eq!(r.changes[0].tier, Tier::TwoMaintainersSecurityReview);
        assert_eq!(r.changes[0].added, ["deploy", "resources: servers"]);

        // A new plugin: full review.
        let r = review(&[], &base);
        assert_eq!(r.changes[0].kind, "new_plugin");
        assert_eq!(r.changes[0].tier, Tier::OneMaintainerFullReview);
    }

    #[test]
    fn published_versions_are_immutable() {
        let id = "acme/deploy-stats";
        let v1 = release(id, "1.0.0", json!({}));
        let base = vec![entry(id, vec![v1.clone()])];

        let mut moved = v1.clone();
        moved.commit = "f".repeat(40);
        let r = review(&base, &[entry(id, vec![moved])]);
        assert!(r.errors[0].contains("cannot change"), "{:?}", r.errors);

        let mut yanked = v1.clone();
        yanked.yanked = true;
        let r = review(&base, &[entry(id, vec![yanked])]);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.changes[0].kind, "yanked");
        assert!(r.builds.is_empty());

        let r = review(&base, &[entry(id, vec![])]);
        assert!(r.errors[0].contains("never removed"), "{:?}", r.errors);
        let r = review(&base, &[]);
        assert!(r.errors[0].contains("revoke it instead"), "{:?}", r.errors);
    }

    #[test]
    fn checks_publisher_ownership_and_metadata() {
        let mut stolen = release("acme/deploy-stats", "1.0.0", json!({}));
        stolen.source = "https://github.com/mallory/deploy-stats".into();
        stolen.manifest["license"] = "Proprietary".into();
        stolen.manifest["description"] = "The official deploy stats plugin.".into();
        let r = review(&[], &[entry("acme/deploy-stats", vec![stolen])]);
        let all = r.errors.join("\n");
        assert!(all.contains("must own the source repository"), "{all}");
        assert!(all.contains("OSI-approved"), "{all}");
        assert!(all.contains("affiliation"), "{all}");

        let r = review(
            &[],
            &[entry(
                "catalog/install",
                vec![release("catalog/install", "1.0.0", json!({}))],
            )],
        );
        assert!(r.errors.join("\n").contains("reserved"), "{:?}", r.errors);
    }

    #[test]
    fn first_party_plugins_come_from_the_coolify_rs_repository() {
        let id = "coolify-rs/alerts";
        let mut ours = release(id, "1.0.0", json!({}));
        ours.source = FIRST_PARTY_SOURCE.into();
        let r = review(&[], &[entry(id, vec![ours.clone()])]);
        assert!(r.errors.is_empty(), "{:?}", r.errors);

        // Owning a GitHub account named after the publisher is not enough.
        let mut squatted = ours;
        squatted.source = "https://github.com/coolify-rs/alerts".into();
        let r = review(&[], &[entry(id, vec![squatted])]);
        assert!(
            r.errors
                .join("\n")
                .contains("first-party plugins are built from"),
            "{:?}",
            r.errors
        );
    }

    #[test]
    fn ui_panels_are_ways_out_like_http_hosts() {
        let id = "acme/deploy-board";
        let panel = |path: &str| json!([{"slot": "dashboard", "title": "Board", "path": path}]);
        let v1 = release(id, "1.0.0", json!({"routes": true}));
        let base = vec![entry(id, vec![v1.clone()])];

        // A version that adds a panel lists it and needs two maintainers, as a new http host does.
        let with_panel = release(id, "1.1.0", json!({"routes": true, "ui": panel("/panel")}));
        let r = review(&base, &[entry(id, vec![v1.clone(), with_panel.clone()])]);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.changes[0].added, ["ui: dashboard /panel"]);
        assert_eq!(r.changes[0].tier, Tier::TwoMaintainers);
        assert!(r.markdown().contains("**added** ui: dashboard /panel"));

        // Pointing the panel at another path is a new way out too.
        let base2 = vec![entry(id, vec![v1.clone(), with_panel.clone()])];
        let moved = release(id, "1.2.0", json!({"routes": true, "ui": panel("/other")}));
        let r = review(&base2, &[entry(id, vec![v1.clone(), with_panel, moved])]);
        assert_eq!(r.changes[0].added, ["ui: dashboard /other"]);
        assert_eq!(r.changes[0].removed, ["ui: dashboard /panel"]);
        assert_eq!(r.changes[0].tier, Tier::TwoMaintainers);

        // A new plugin with a panel: two maintainers, not one.
        let new = release(id, "1.0.0", json!({"routes": true, "ui": panel("/panel")}));
        let r = review(&[], &[entry(id, vec![new])]);
        assert_eq!(r.changes[0].tier, Tier::TwoMaintainers);
        let plain = review(&[], &base);
        assert_eq!(plain.changes[0].tier, Tier::OneMaintainerFullReview);
    }

    #[test]
    fn the_manifest_source_is_the_repository_built_from() {
        let id = "acme/alerts";
        let mut r = release(id, "1.0.0", json!({}));
        r.source = "https://github.com/acme/alerts".into();
        for ok in [
            "https://github.com/acme/alerts",
            "https://github.com/acme/alerts/",
            "https://github.com/Acme/Alerts.git",
            "https://github.com/acme/alerts/tree/main/plugin",
        ] {
            let mut v = r.clone();
            v.manifest["source"] = ok.into();
            let out = review(&[], &[entry(id, vec![v])]);
            assert!(out.errors.is_empty(), "{ok}: {:?}", out.errors);
        }
        for bad in [
            "https://github.com/devsolux/coolify/tree/main/plugins/official/alerts",
            "https://github.com/acme/alerts-official",
            "https://example.com/acme/alerts",
        ] {
            let mut v = r.clone();
            v.manifest["source"] = bad.into();
            let out = review(&[], &[entry(id, vec![v])]);
            assert!(
                out.errors.join("\n").contains("the manifest's source"),
                "{bad}: {:?}",
                out.errors
            );
        }
        // The first-party plugins' own manifests point into their repository.
        let mut ours = release("coolify-rs/alerts", "1.0.0", json!({}));
        ours.source = FIRST_PARTY_SOURCE.into();
        ours.manifest["source"] =
            "https://github.com/devsolux/coolify/tree/main/plugins/official/alerts".into();
        let out = review(&[], &[entry("coolify-rs/alerts", vec![ours])]);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
    }

    #[test]
    fn publishers_cannot_look_like_coolify_rs() {
        for publisher in [
            "coolify",
            "coolify-labs",
            "c00lify",
            "co0l1fy-team",
            "mycoolify",
        ] {
            let id = format!("{publisher}/alerts");
            let mut r = release(&id, "1.0.0", json!({}));
            r.source = format!("https://github.com/{publisher}/alerts");
            let out = review(&[], &[entry(&id, vec![r])]);
            assert!(
                out.errors
                    .join("\n")
                    .contains("looks like coolify-rs's own"),
                "{publisher}: {:?}",
                out.errors
            );
        }
        assert!(!impersonates_first_party(FIRST_PARTY));
        assert!(!impersonates_first_party("acme"));
        assert!(!impersonates_first_party("coollabsio"));
    }

    mod published {
        use super::*;
        use crate::registry::index::FORMAT;
        use chrono::{NaiveDate, TimeZone, Utc};

        fn key(id: &str, not_after: &str) -> (signing::SecretKeyFile, TrustedKey) {
            let not_after = NaiveDate::parse_from_str(not_after, "%Y-%m-%d").unwrap();
            let (secret, public) = signing::generate(id, not_after).unwrap();
            (secret, public.trusted().unwrap())
        }

        fn signed(
            label: &str,
            year: i32,
            versions: &[&str],
            secret: &signing::SecretKeyFile,
        ) -> Published {
            let id = "acme/deploy-stats";
            let index = Index {
                format: FORMAT,
                generated_at: Utc.with_ymd_and_hms(year, 1, 1, 0, 0, 0).unwrap(),
                plugins: vec![entry(
                    id,
                    versions.iter().map(|v| release(id, v, json!({}))).collect(),
                )],
            };
            let bytes = index.to_bytes();
            Published {
                label: label.into(),
                signature: signing::sign(&bytes, secret).unwrap(),
                index: bytes,
            }
        }

        #[test]
        fn the_base_is_the_newest_signed_index_and_head_must_be_it() {
            let (secret, trusted) = key("test-key", "2099-12-31");
            let keys = [trusted];
            let old = signed("old", 2026, &["1.0.0"], &secret);
            let new = signed("new", 2027, &["1.0.0", "1.1.0"], &secret);
            let history = [new.clone(), old.clone()];

            // Nothing published yet: no base.
            assert!(last_published(&[], None, &keys).unwrap().is_none());

            // The newest signed index, whatever order the history comes in.
            let base = last_published(&history, Some(&new), &keys)
                .unwrap()
                .unwrap();
            assert_eq!(base.plugins[0].versions.len(), 2);
            let reversed = [old.clone(), new.clone()];
            assert!(last_published(&reversed, Some(&new), &keys).is_ok());

            // A change that rolls the index back, removes it or replaces it does not choose its base.
            let err = last_published(&history, Some(&old), &keys).unwrap_err();
            assert!(
                err.contains("not the index the registry workflow published last (new)"),
                "{err}"
            );
            let err = last_published(&history, None, &keys).unwrap_err();
            assert!(err.contains("was removed"), "{err}");
            let mut edited = new.clone();
            edited.index = signed("x", 2027, &["1.0.0"], &secret).index;
            let err = last_published(&history, Some(&edited), &keys).unwrap_err();
            assert!(err.contains("not the index"), "{err}");

            // An index signed by an unknown key, even a newer one, is not a base.
            let (other, _) = key("other-key", "2099-12-31");
            let forged = signed("forged", 2030, &[], &other);
            let with_forged = [forged.clone(), new.clone(), old.clone()];
            let base = last_published(&with_forged, Some(&new), &keys)
                .unwrap()
                .unwrap();
            assert_eq!(base.generated_at.format("%Y").to_string(), "2027");
            assert!(last_published(&with_forged, Some(&forged), &keys).is_err());
            let err =
                last_published(std::slice::from_ref(&forged), Some(&forged), &keys).unwrap_err();
            assert!(err.contains("signed by a trusted key"), "{err}");
            assert!(last_published(&[], Some(&forged), &keys).is_err());
        }

        #[test]
        fn a_key_counts_for_the_indexes_it_signed_while_valid() {
            // Expired now, valid when it signed: still the base.
            let (secret, trusted) = key("old-key", "2025-06-30");
            let keys = [trusted];
            let then = signed("then", 2025, &["1.0.0"], &secret);
            assert!(last_published(std::slice::from_ref(&then), Some(&then), &keys).is_ok());
            // An index dated after the key's last day is refused, as instances refuse it.
            let late = signed("late", 2026, &["1.0.0"], &secret);
            assert!(last_published(std::slice::from_ref(&late), Some(&late), &keys).is_err());
        }
    }
}
