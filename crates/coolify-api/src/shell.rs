//! The HTML shell of the web UI (`index.html`), rendered with the instance's display name
//! (ADR 0020): `instance_settings.instance_name` trimmed, or "Coolify".
//!
//! The name goes into the `<title>` and the metadata that names the site (`application-name`,
//! `apple-mobile-web-app-title`, `og:site_name`, `og:title`, `twitter:title`). Guest pages are
//! served the same shell, so the name is public; nothing else of the instance settings is. The web
//! UI reads the name back from `application-name` and owns the title from there on
//! (`frontend/src/lib/branding.svelte.ts`).

use std::sync::LazyLock;

use regex::Regex;
use sha2::{Digest, Sha256};

use crate::state::AppState;

/// The metadata that carries the site's name.
const NAME_METADATA: &[&str] = &[
    "application-name",
    "apple-mobile-web-app-title",
    "og:site_name",
    "og:title",
    "twitter:title",
];

/// Text and attribute values: `&`, `<`, `>`, `"` and `'` as entities.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// `template` with `name` as its title and in the metadata that names the site. A template
/// without them is returned as it is.
pub fn render(template: &str, name: &str) -> String {
    static TITLE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?is)<title\b[^>]*>.*?</title>").ok());
    static META: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r#"(?i)<meta\b[^>]*?\b(?:name|property)\s*=\s*"(?P<key>[^"]*)"[^>]*>"#).ok()
    });
    static CONTENT: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#"(?i)\bcontent\s*=\s*"[^"]*""#).ok());
    let (Some(title), Some(meta), Some(content)) =
        (TITLE.as_ref(), META.as_ref(), CONTENT.as_ref())
    else {
        return template.to_owned();
    };
    let escaped = escape_html(name);
    let html = title.replace(template, |_: &regex::Captures<'_>| {
        format!("<title>{escaped}</title>")
    });
    meta.replace_all(&html, |c: &regex::Captures<'_>| {
        let tag = &c[0];
        if NAME_METADATA
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&c["key"]))
        {
            content
                .replace(tag, |_: &regex::Captures<'_>| {
                    format!(r#"content="{escaped}""#)
                })
                .into_owned()
        } else {
            tag.to_owned()
        }
    })
    .into_owned()
}

/// A strong validator of a rendered shell: it changes with the template and with the name.
pub fn etag(body: &str) -> String {
    let digest = Sha256::digest(body.as_bytes());
    let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// The display name of this instance, read for every shell so that a rename shows on the next
/// page load. A database that cannot answer gives the default name.
pub async fn display_name(state: &AppState) -> String {
    let stored: Option<Option<String>> =
        sqlx::query_scalar("SELECT instance_name FROM instance_settings WHERE id = 0")
            .fetch_optional(state.db.pool())
            .await
            .ok()
            .flatten();
    coolify_domain::product::display_name(stored.flatten().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATE: &str = r##"<!doctype html>
<html><head>
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <meta name="application-name" content="Coolify" />
    <meta name="apple-mobile-web-app-title" content="Coolify" />
    <meta property="og:site_name" content="Coolify" />
    <meta property="og:title" content="Coolify" />
    <meta name="twitter:title" content="Coolify" />
    <meta name="theme-color" content="#101010" id="theme-color-meta" />
    <title>Coolify</title>
</head><body><title>not this one</title></body></html>"##;

    #[test]
    fn the_name_goes_into_the_title_and_the_site_metadata_only() {
        let html = render(TEMPLATE, "My Instance");
        assert!(html.contains("<title>My Instance</title>"), "{html}");
        assert_eq!(
            html.matches(r#"content="My Instance""#).count(),
            5,
            "{html}"
        );
        assert!(html.contains(r##"<meta name="theme-color" content="#101010""##));
        assert!(html.contains("width=device-width, initial-scale=1.0"));
        // Only the first title is the document's.
        assert!(html.contains("<title>not this one</title>"));
        assert_eq!(html.matches("<title>").count(), 2);
    }

    #[test]
    fn markup_and_quotes_in_the_name_stay_text() {
        let html = render(TEMPLATE, r#"</title><script>alert("x")</script> & 'q'"#);
        assert!(!html.contains("<script>"), "{html}");
        assert!(
            html.contains(
                "<title>&lt;/title&gt;&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; &#39;q&#39;</title>"
            ),
            "{html}"
        );
        assert!(html.contains(r#"content="&lt;/title&gt;&lt;script&gt;alert(&quot;x&quot;)"#));
        let unicode = render(TEMPLATE, "Prod «Zürich» 🚀");
        assert!(unicode.contains("<title>Prod «Zürich» 🚀</title>"));
    }

    #[test]
    fn a_long_name_is_kept_whole() {
        let name = "n".repeat(255);
        assert!(render(TEMPLATE, &name).contains(&format!("<title>{name}</title>")));
    }

    #[test]
    fn the_validator_follows_the_name() {
        assert_ne!(etag(&render(TEMPLATE, "A")), etag(&render(TEMPLATE, "B")));
        assert_eq!(etag("x"), etag("x"));
        assert!(etag("x").starts_with('"') && etag("x").ends_with('"'));
    }
}
