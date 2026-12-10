//! What the web UI calls the product, and where this project publishes its releases (ADR 0020).
//!
//! The repository, the binary, the crates, the image path and the `COOLIFY_RS_*` settings keep the
//! name coolify-rs; the web UI shows the instance's name, or "Coolify".

/// The name the web UI shows when the instance has none (`instance_settings.instance_name`).
pub const DEFAULT_DISPLAY_NAME: &str = "Coolify";

/// The GitHub repository whose releases installations upgrade to, as `owner/name`.
pub const REPOSITORY: &str = "devsolux/coolify";

/// The repository's address on GitHub.
pub const REPOSITORY_URL: &str = "https://github.com/devsolux/coolify";

/// The image the release workflow publishes, without a tag.
pub const IMAGE: &str = "ghcr.io/devsolux/coolify-rs";

/// The name the web UI shows for an instance: `instance_name` trimmed, or "Coolify" when it is
/// missing or blank. Zero-width characters at either end are trimmed too, so a name that shows
/// nothing is blank. The web UI shows this string as it is.
pub fn display_name(instance_name: Option<&str>) -> String {
    instance_name
        .map(|name| name.trim_matches(invisible))
        .filter(|name| !name.is_empty())
        .unwrap_or(DEFAULT_DISPLAY_NAME)
        .to_owned()
}

/// White space, and the zero-width characters (U+200B to U+200D, U+2060, U+FEFF) that `trim` keeps.
fn invisible(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{200B}'..='\u{200D}' | '\u{2060}' | '\u{FEFF}')
}

/// The page of a release on GitHub: `…/releases/tag/<tag>`.
pub fn release_page(tag: &str) -> String {
    format!("{REPOSITORY_URL}/releases/tag/{tag}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_display_name_is_the_trimmed_instance_name_or_coolify() {
        assert_eq!(display_name(None), "Coolify");
        assert_eq!(display_name(Some("")), "Coolify");
        assert_eq!(display_name(Some(" \t\n")), "Coolify");
        assert_eq!(display_name(Some("  My Instance ")), "My Instance");
        assert_eq!(display_name(Some("Prod «east» \"1\"")), "Prod «east» \"1\"");
        assert_eq!(display_name(Some("<b>x</b>")), "<b>x</b>");
        // Nothing visible is blank; zero-width characters inside a name stay.
        assert_eq!(display_name(Some("\u{200B}\u{FEFF} \u{2060}")), "Coolify");
        assert_eq!(
            display_name(Some("\u{FEFF}Prod\u{200D}1\u{200B}")),
            "Prod\u{200D}1"
        );
    }

    #[test]
    fn release_pages_are_in_this_repository() {
        assert_eq!(
            release_page("v1.0.1"),
            "https://github.com/devsolux/coolify/releases/tag/v1.0.1"
        );
    }
}
