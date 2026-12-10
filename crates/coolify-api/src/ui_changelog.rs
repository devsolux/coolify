//! What's New (livewire/settings-dropdown.blade.php): the release notes of this project, read from
//! the `CHANGELOG.md` the build was made from (ADR 0020).
//!
//! Upstream's `ChangelogService` shows Coolify's releases from monthly JSON files that its
//! `PullChangelog` job downloads. coolify-rs shows its own releases instead, so the panel works
//! offline and always describes the build that runs. Newer releases are found by Settings →
//! Updates. Per-user read marks stay in `user_changelog_reads`; rows for Coolify's tags are left
//! alone.

use std::collections::HashMap;
use std::sync::LazyLock;

use axum::extract::State;
use axum::middleware::from_fn_with_state;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use chrono::NaiveDate;
use coolify_domain::product::{REPOSITORY_URL, release_page};
use coolify_domain::semver::Version;
use coolify_domain::version::RELEASE;
use regex::Regex;
use serde_json::{Value, json};

use crate::response::{ApiError, ApiResult, ok};
use crate::session::SessionUser;
use crate::state::AppState;

/// The changelog this build ships: the repository's own, as the release tag has it.
const CHANGELOG: &str = include_str!("../../../CHANGELOG.md");

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/ui/changelog", get(show))
        .route("/ui/changelog/read", post(mark_read))
        .route("/ui/changelog/read-all", post(mark_all_read))
        .route_layer(from_fn_with_state(state, crate::session::user_guard))
}

/// One dated release section of the changelog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub date: NaiveDate,
    /// The section's Markdown, without its heading and without link reference definitions.
    pub content: String,
}

impl Release {
    pub fn tag(&self) -> String {
        self.version.tag()
    }
}

/// `## [1.0.1] - 2026-12-09`, as Keep a Changelog writes a release; the brackets and a `v` are
/// optional, and text after the date (`[YANKED]`) is allowed.
static RELEASE_HEADING: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^##[ \t]+\[?v?(?P<version>[0-9A-Za-z.+-]+?)\]?[ \t]+[-–—][ \t]+(?P<date>\d{4}-\d{2}-\d{2})(?:[ \t].*)?$",
    )
    .ok()
});

/// A link reference definition (`[1.0.0]: https://…`).
static DEFINITION: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"^ {0,3}\[(?P<label>[^\]]+)\]:[ \t]*<?(?P<url>[^\s>]+)>?(?:[ \t]+.*)?$"#).ok()
});

fn fence(line: &str) -> Option<&'static str> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    if trimmed.starts_with("```") {
        Some("```")
    } else if trimmed.starts_with("~~~") {
        Some("~~~")
    } else {
        None
    }
}

/// The dated releases of a Keep a Changelog file, newest first, and its link reference
/// definitions. `[Unreleased]` and any section without a SemVer version and a date are left out.
/// Releases of the same day are ordered by version, highest first.
pub fn parse_changelog(text: &str) -> (Vec<Release>, HashMap<String, String>) {
    let (Some(heading), Some(definition)) = (RELEASE_HEADING.as_ref(), DEFINITION.as_ref()) else {
        return (Vec::new(), HashMap::new());
    };
    let mut releases = Vec::new();
    let mut definitions = HashMap::new();
    let mut current: Option<(Version, NaiveDate, Vec<&str>)> = None;
    let mut open_fence: Option<&'static str> = None;
    let finish = |current: &mut Option<(Version, NaiveDate, Vec<&str>)>,
                  releases: &mut Vec<Release>| {
        if let Some((version, date, lines)) = current.take() {
            releases.push(Release {
                version,
                date,
                content: lines.join("\n").trim().to_owned(),
            });
        }
    };
    for line in text.lines() {
        if let Some(marker) = open_fence {
            if fence(line) == Some(marker) {
                open_fence = None;
            }
            if let Some((_, _, lines)) = current.as_mut() {
                lines.push(line);
            }
            continue;
        }
        if let Some(marker) = fence(line) {
            open_fence = Some(marker);
            if let Some((_, _, lines)) = current.as_mut() {
                lines.push(line);
            }
            continue;
        }
        if line.starts_with("# ") || line.starts_with("## ") || line == "#" || line == "##" {
            finish(&mut current, &mut releases);
            current = heading.captures(line).and_then(|c| {
                let version = Version::parse(&c["version"])?;
                let date = NaiveDate::parse_from_str(&c["date"], "%Y-%m-%d").ok()?;
                Some((version, date, Vec::new()))
            });
            continue;
        }
        if let Some(c) = definition.captures(line) {
            definitions.insert(c["label"].to_lowercase(), c["url"].to_owned());
            continue;
        }
        if let Some((_, _, lines)) = current.as_mut() {
            lines.push(line);
        }
    }
    finish(&mut current, &mut releases);
    releases.sort_by(|a, b| {
        b.date
            .cmp(&a.date)
            .then_with(|| b.version.precedence(&a.version))
    });
    releases.dedup_by(|a, b| a.version.precedence(&b.version).is_eq());
    (releases, definitions)
}

/// `ChangelogService::applyCustomStyling`.
fn apply_styling(html: &str) -> String {
    static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
        [
            (r"<h1[^>]*>", r#"<h1 class="text-xl font-bold dark:text-white mb-2">"#),
            (r"<h2[^>]*>", r#"<h2 class="text-lg font-semibold dark:text-white mb-2">"#),
            (r"<h3[^>]*>", r#"<h3 class="text-md font-semibold dark:text-white mb-1">"#),
            (r"<p[^>]*>", r#"<p class="mb-2 dark:text-neutral-300">"#),
            (r"<ul[^>]*>", r#"<ul class="mb-2 ml-4 list-disc">"#),
            (r"<ol[^>]*>", r#"<ol class="mb-2 ml-4 list-decimal">"#),
            (r"<li[^>]*>", r#"<li class="dark:text-neutral-300">"#),
            (
                r"<pre[^>]*>",
                r#"<pre class="bg-gray-100 dark:bg-coolgray-300 p-2 rounded text-sm overflow-x-auto my-2">"#,
            ),
            (
                r"<code[^>]*>",
                r#"<code class="bg-gray-100 dark:bg-coolgray-300 px-1 py-0.5 rounded text-sm">"#,
            ),
            (
                r"<a([^>]*)>",
                r#"<a$1 class="text-blue-500 hover:text-blue-600 underline" target="_blank" rel="noopener">"#,
            ),
            (r"<strong[^>]*>", r#"<strong class="font-semibold dark:text-white">"#),
            (r"<em[^>]*>", r#"<em class="italic dark:text-neutral-300">"#),
        ]
        .into_iter()
        .filter_map(|(p, r)| Regex::new(p).ok().map(|re| (re, r)))
        .collect()
    });
    let mut out = html.to_string();
    for (re, replacement) in RULES.iter() {
        out = re.replace_all(&out, *replacement).into_owned();
    }
    autolink(&out)
}

/// The last `preg_replace` of `applyCustomStyling`: plain URLs outside tags and `<a>` elements.
fn autolink(html: &str) -> String {
    static RE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#"(?s)<a\b[^>]*>.*?</a>|<[^>]+>|https?://[^\s<>"]+"#).ok());
    let Some(re) = RE.as_ref() else {
        return html.to_string();
    };
    re.replace_all(html, |c: &regex::Captures<'_>| {
        let m = &c[0];
        if m.starts_with('<') {
            m.to_string()
        } else {
            format!(
                r#"<a href="{m}" class="text-blue-500 hover:text-blue-600 underline" target="_blank" rel="noopener">{m}</a>"#
            )
        }
    })
    .into_owned()
}

/// The scheme of a link target, lowercased, when it has one.
fn scheme(url: &str) -> Option<String> {
    let i = url.find([':', '/', '?', '#'])?;
    url[i..]
        .starts_with(':')
        .then(|| url[..i].to_ascii_lowercase())
}

/// Where a link of the release notes of `tag` points: web and mail addresses as they are, a
/// relative path in the repository at that tag (the changelog is at its root), anything else
/// nowhere (`None`).
pub fn resolve_link(url: &str, tag: &str) -> Option<String> {
    let url = url.trim();
    if url.chars().any(char::is_control) {
        return None;
    }
    match scheme(url).as_deref() {
        Some("http" | "https" | "mailto") => return Some(url.to_owned()),
        Some(_) => return None,
        None => {}
    }
    if let Some(rest) = url.strip_prefix("//") {
        return Some(format!("https://{rest}"));
    }
    let blob = format!("{REPOSITORY_URL}/blob/{tag}");
    if url.is_empty() {
        return Some(format!("{blob}/CHANGELOG.md"));
    }
    if url.starts_with('#') || url.starts_with('?') {
        return Some(format!("{blob}/CHANGELOG.md{url}"));
    }
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let (path, suffix) = url.split_at(end);
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.trim_start_matches('/').split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let trailing = if path.ends_with('/') && !segments.is_empty() {
        "/"
    } else {
        ""
    };
    Some(format!("{blob}/{}{trailing}{suffix}", segments.join("/")))
}

/// `ChangelogService::parseMarkdown` for the release notes of `tag`.
///
/// Upstream passes HTML in the Markdown through (CommonMark's `html_input=allow`). The page renders
/// the result as markup, so coolify-rs shows such HTML as text, resolves relative links in the
/// repository at the release's tag, drops link targets with any other scheme and shows images as
/// links (docs/KNOWN_LIMITATIONS.md).
pub fn render_notes(content: &str, tag: &str, definitions: &HashMap<String, String>) -> String {
    use pulldown_cmark::{BrokenLink, CowStr, Event, Tag, TagEnd};
    let mut lookup = |link: BrokenLink<'_>| {
        definitions
            .get(&link.reference.to_lowercase())
            .map(|url| (CowStr::from(url.clone()), CowStr::from("")))
    };
    let parser = pulldown_cmark::Parser::new_with_broken_link_callback(
        content,
        pulldown_cmark::Options::ENABLE_TABLES,
        Some(&mut lookup),
    );
    let mut dropped_link = false;
    let mut events = Vec::new();
    for event in parser {
        match event {
            Event::Html(html) | Event::InlineHtml(html) => events.push(Event::Text(html)),
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            })
            | Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => match resolve_link(&dest_url, tag) {
                Some(url) => events.push(Event::Start(Tag::Link {
                    link_type,
                    dest_url: CowStr::from(url),
                    title,
                    id,
                })),
                None => dropped_link = true,
            },
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if dropped_link {
                    dropped_link = false;
                } else {
                    events.push(Event::End(TagEnd::Link));
                }
            }
            other => events.push(other),
        }
    }
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events.into_iter());
    apply_styling(&html)
}

/// The entries the panel shows: every release of the shipped changelog, newest first.
pub fn entries() -> &'static [Value] {
    static ENTRIES: LazyLock<Vec<Value>> = LazyLock::new(|| entries_of(CHANGELOG));
    &ENTRIES
}

pub fn entries_of(changelog: &str) -> Vec<Value> {
    let (releases, definitions) = parse_changelog(changelog);
    releases
        .iter()
        .map(|release| {
            let tag = release.tag();
            json!({
                "tag_name": tag,
                "title": tag,
                "content": release.content,
                "content_html": render_notes(&release.content, &tag, &definitions),
                "published_at": format!("{}T00:00:00+00:00", release.date.format("%Y-%m-%d")),
                "url": release_page(&tag),
            })
        })
        .collect()
}

fn tag_of(entry: &Value) -> &str {
    entry
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

async fn read_tags(state: &AppState, user_id: i64) -> Result<Vec<String>, ApiError> {
    Ok(
        sqlx::query_scalar("SELECT release_tag FROM user_changelog_reads WHERE user_id = $1")
            .bind(user_id)
            .fetch_all(state.db.pool())
            .await
            .map_err(coolify_db::DbError::from)?,
    )
}

/// `getEntriesForUser` and `getUnreadCountForUser`.
async fn show(
    State(state): State<AppState>,
    Extension(session): Extension<SessionUser>,
) -> ApiResult {
    let read = read_tags(&state, session.user_id).await?;
    let list: Vec<Value> = entries()
        .iter()
        .map(|e| {
            let mut e = e.clone();
            let is_read = read.iter().any(|r| r == tag_of(&e));
            e["is_read"] = json!(is_read);
            e
        })
        .collect();
    let unread = list.iter().filter(|e| e["is_read"] == json!(false)).count();
    Ok(ok(json!({
        "entries": list,
        "unread": unread,
        "current_version": format!("v{RELEASE}"),
    }))
    .into_response())
}

/// `UserChangelogRead::markAsRead` for several tags in one statement. The unique index on
/// `(user_id, release_tag)` makes concurrent requests for the same tag safe: the second one
/// updates the row the first one wrote.
async fn mark(state: &AppState, user_id: i64, tags: &[String]) -> Result<(), ApiError> {
    if tags.is_empty() {
        return Ok(());
    }
    state.db.ensure_writable()?;
    sqlx::query(
        "INSERT INTO user_changelog_reads (user_id, release_tag, read_at, created_at, updated_at) \
         SELECT $1, tag, $3, $3, $3 FROM unnest($2::text[]) AS tag \
         ON CONFLICT (user_id, release_tag) DO UPDATE SET read_at = EXCLUDED.read_at, updated_at = EXCLUDED.updated_at",
    )
    .bind(user_id)
    .bind(tags)
    .bind(state.now())
    .execute(state.db.pool())
    .await
    .map_err(coolify_db::DbError::from)?;
    Ok(())
}

async fn mark_read(
    State(state): State<AppState>,
    Extension(session): Extension<SessionUser>,
    Json(body): Json<Value>,
) -> ApiResult {
    let tag = body.get("tag").and_then(Value::as_str).unwrap_or_default();
    // Only a release the panel shows can be marked.
    if !entries().iter().any(|e| tag_of(e) == tag) {
        let mut errors = serde_json::Map::new();
        errors.insert("tag".into(), json!(["The selected tag is invalid."]));
        return Err(ApiError::ValidationWithMessage(
            "The selected tag is invalid.",
            errors,
        ));
    }
    mark(&state, session.user_id, &[tag.to_owned()]).await?;
    Ok(ok(json!({"message": "ok"})).into_response())
}

async fn mark_all_read(
    State(state): State<AppState>,
    Extension(session): Extension<SessionUser>,
) -> ApiResult {
    let tags: Vec<String> = entries().iter().map(|e| tag_of(e).to_owned()).collect();
    mark(&state, session.user_id, &tags).await?;
    Ok(ok(json!({"message": "ok"})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# Changelog\n\
\n\
Intro with a [link](docs/x.md).\n\
\n\
## [Unreleased]\n\
\n\
- Not yet\n\
\n\
## [1.1.0] - 2026-12-20\n\
\n\
### Added\n\
\n\
- A thing ([ADR 0020](docs/decisions/0020-x.md), [notes](./docs/releases/v1.1.0.md#upgrade)).\n\
- See [1.0.0] and [the guide][guide].\n\
\n\
```text\n\
## [9.9.9] - 2026-01-01\n\
[fake]: https://inside.code\n\
```\n\
\n\
## [1.0.1] - 2026-12-09\n\
\n\
Patch.\n\
\n\
## [1.0.0] - 2026-12-09 [YANKED]\n\
\n\
First.\n\
\n\
## [not-a-version] - 2026-12-01\n\
\n\
Hidden.\n\
\n\
[unreleased]: https://github.com/devsolux/coolify/compare/v1.1.0...HEAD\n\
[1.0.0]: https://github.com/devsolux/coolify/releases/tag/v1.0.0\n\
[guide]: docs/INSTALL.md\n";

    #[test]
    fn dated_releases_newest_first_without_unreleased_or_definitions() {
        let (releases, definitions) = parse_changelog(SAMPLE);
        let tags: Vec<String> = releases.iter().map(Release::tag).collect();
        // Same day: the higher version first.
        assert_eq!(tags, ["v1.1.0", "v1.0.1", "v1.0.0"]);
        assert_eq!(releases[2].content, "First.");
        for r in &releases {
            assert!(!r.content.contains("[unreleased]:"), "{}", r.content);
            assert!(!r.content.contains("[1.0.0]:"), "{}", r.content);
        }
        // A heading inside a code block is not a release, and stays in the notes.
        assert!(releases[0].content.contains("## [9.9.9] - 2026-01-01"));
        assert!(releases[0].content.contains("[fake]: https://inside.code"));
        assert!(!definitions.contains_key("fake"));
        assert_eq!(
            definitions.get("guide").map(String::as_str),
            Some("docs/INSTALL.md")
        );
    }

    #[test]
    fn entries_link_to_this_repository() {
        let list = entries_of(SAMPLE);
        assert_eq!(list[0]["tag_name"], "v1.1.0");
        assert_eq!(list[0]["title"], "v1.1.0");
        assert_eq!(list[0]["published_at"], "2026-12-20T00:00:00+00:00");
        assert_eq!(
            list[0]["url"],
            "https://github.com/devsolux/coolify/releases/tag/v1.1.0"
        );
        let html = list[0]["content_html"].as_str().unwrap();
        // Relative links resolve in the repository at the release's tag.
        assert!(
            html.contains(
                r#"href="https://github.com/devsolux/coolify/blob/v1.1.0/docs/decisions/0020-x.md""#
            ),
            "{html}"
        );
        assert!(
            html.contains(r#"href="https://github.com/devsolux/coolify/blob/v1.1.0/docs/releases/v1.1.0.md#upgrade""#),
            "{html}"
        );
        // References resolve through the file's definitions.
        assert!(
            html.contains(r#"href="https://github.com/devsolux/coolify/releases/tag/v1.0.0""#),
            "{html}"
        );
        assert!(
            html.contains(
                r#"href="https://github.com/devsolux/coolify/blob/v1.1.0/docs/INSTALL.md""#
            ),
            "{html}"
        );
    }

    /// The changelog this build embeds names the running release.
    #[test]
    fn the_shipped_changelog_has_the_running_release() {
        let list = entries();
        assert!(!list.is_empty());
        assert!(
            list.iter().any(|e| tag_of(e) == format!("v{RELEASE}")),
            "CHANGELOG.md has no section for {RELEASE}"
        );
        assert!(list.iter().all(|e| tag_of(e) != "vUnreleased"));
        let tags: Vec<&str> = list.iter().map(tag_of).collect();
        let position = |t: &str| tags.iter().position(|x| *x == t);
        if let (Some(a), Some(b)) = (position("v1.0.1"), position("v1.0.0")) {
            assert!(a < b, "{tags:?}");
        }
        for e in list {
            let html = e["content_html"].as_str().unwrap();
            assert!(!html.contains("href=\"docs/"), "{html}");
        }
    }

    /// The image builds the server from the repository root with an allowlist: the changelog
    /// must be in it for `include_str!`.
    #[test]
    fn the_image_build_sees_the_changelog() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let dockerfile = std::fs::read_to_string(format!("{root}/Dockerfile")).unwrap();
        let ignore = std::fs::read_to_string(format!("{root}/.dockerignore")).unwrap();
        assert!(
            dockerfile
                .lines()
                .any(|l| l.starts_with("COPY ") && l.contains("CHANGELOG.md")),
            "the Dockerfile does not copy CHANGELOG.md into the build stage"
        );
        assert!(ignore.lines().any(|l| l.trim() == "!CHANGELOG.md"));
    }

    #[test]
    fn markdown_gets_upstream_classes() {
        let none = HashMap::new();
        let html = render_notes(
            "## Fixes\n\n- One `x`\n\n[a](https://x.test)",
            "v1.0.0",
            &none,
        );
        assert!(html.contains(r#"<h2 class="text-lg font-semibold dark:text-white mb-2">Fixes"#));
        assert!(html.contains(r#"<ul class="mb-2 ml-4 list-disc">"#));
        assert!(html.contains(r#"target="_blank""#));
        let plain = render_notes(
            "see https://x.test/1 and [b](https://x.test/2)",
            "v1.0.0",
            &none,
        );
        assert!(plain.contains(r#"<a href="https://x.test/1" class="#));
        assert_eq!(plain.matches("<a ").count(), 2);
    }

    #[test]
    fn html_in_release_notes_is_text() {
        let html = render_notes(
            "* fix: <form action=/x><input name=p></form> by @x\n\n<style>body{display:none}</style>\n\n<script>alert(1)</script>\n<img src=x onerror=alert(1)>\n",
            "v1.0.0",
            &HashMap::new(),
        );
        for tag in ["<form", "<input", "<style", "<script", "<img"] {
            assert!(!html.contains(tag), "{tag}: {html}");
        }
        assert!(
            html.contains("&lt;form action=/x&gt;&lt;input name=p&gt;"),
            "{html}"
        );
        assert!(html.contains("&lt;script&gt;"), "{html}");
    }

    #[test]
    fn release_note_links_keep_web_schemes_only() {
        let none = HashMap::new();
        for (md, href) in [
            ("[a](https://x.test/p)", Some("https://x.test/p")),
            ("[a](mailto:a@x.test)", Some("mailto:a@x.test")),
            (
                "[a](/docs/x)",
                Some("https://github.com/devsolux/coolify/blob/v1.0.0/docs/x"),
            ),
            (
                "[a](#top)",
                Some("https://github.com/devsolux/coolify/blob/v1.0.0/CHANGELOG.md#top"),
            ),
            (
                "[a](../../etc/passwd)",
                Some("https://github.com/devsolux/coolify/blob/v1.0.0/etc/passwd"),
            ),
            (
                "![logo](docs/logo.png)",
                Some("https://github.com/devsolux/coolify/blob/v1.0.0/docs/logo.png"),
            ),
            ("[a](javascript:alert(1))", None),
            ("[a](JavaScript:alert(1))", None),
            ("[a](&#106;avascript:alert(1))", None),
            ("[a](data:text/html,x)", None),
            ("<vbscript:x>", None),
            ("![x](javascript:alert(1))", None),
        ] {
            let html = render_notes(md, "v1.0.0", &none);
            match href {
                Some(href) => assert!(
                    html.contains(&format!(r#"<a href="{href}""#)),
                    "{md}: {html}"
                ),
                None => {
                    assert!(!html.contains("<a "), "{md}: {html}");
                    assert!(!html.contains("href"), "{md}: {html}");
                }
            }
        }
    }

    #[test]
    fn relative_links_resolve_at_the_tag() {
        assert_eq!(
            resolve_link("docs/releases/v1.0.1.md", "v1.0.1").as_deref(),
            Some("https://github.com/devsolux/coolify/blob/v1.0.1/docs/releases/v1.0.1.md")
        );
        assert_eq!(
            resolve_link("docs/releases/", "v1.0.1").as_deref(),
            Some("https://github.com/devsolux/coolify/blob/v1.0.1/docs/releases/")
        );
        assert_eq!(
            resolve_link("//example.test/x", "v1.0.1").as_deref(),
            Some("https://example.test/x")
        );
        assert_eq!(resolve_link("ftp://x", "v1.0.1"), None);
        assert_eq!(resolve_link("java\tscript:x", "v1.0.1"), None);
    }
}
