//! The two versions of a build. A coolify-rs release has its own version ([`RELEASE`]) and
//! implements exactly one Coolify release ([`COOLIFY_VERSION`]), the newest it takes over.

/// This coolify-rs release: the workspace version in `Cargo.toml`. The dashboard,
/// `coolify-rs --version` and the upgrade checks against coolify-rs's own `versions.json` use it.
pub const RELEASE: &str = env!("CARGO_PKG_VERSION");

/// The Coolify release whose API contract, schema and behaviour this build implements:
/// `config('constants.coolify.version')`. `/api/v1/version`, the `version` column of
/// environment variables, notification footers, server transfer bundles and the Compose parser
/// use it, because API clients, Coolify instances and upstream's own rules compare it with Coolify
/// releases. Porting a newer Coolify release changes it.
pub const COOLIFY_VERSION: &str = "4.7.10";

/// The Coolify releases whose databases this build takes over, oldest first; the last is
/// [`COOLIFY_VERSION`]. Their `migrations` tables list the same names
/// (`compat/baseline/supported-migrations.txt`): v4.7.10 adds no migration to v4.7.9, so a 4.7.9
/// database is taken over as it is, as Coolify 4.7.10 itself takes it over. The schema guard
/// serves a database of an older release read-only.
pub const TAKES_OVER: &[&str] = &["4.7.9", "4.7.10"];

/// [`TAKES_OVER`] in words: "v4.7.9 or v4.7.10".
pub fn takes_over() -> String {
    let names: Vec<String> = TAKES_OVER.iter().map(|v| format!("v{v}")).collect();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        Some((last, _)) => last.clone(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_over_ends_at_the_ported_release() {
        assert_eq!(TAKES_OVER.last(), Some(&COOLIFY_VERSION));
        assert_eq!(takes_over(), "v4.7.9 or v4.7.10");
    }

    #[test]
    fn release_is_semver() {
        let core = RELEASE.split(['-', '+']).next().unwrap_or_default();
        let parts: Vec<&str> = core.split('.').collect();
        assert_eq!(parts.len(), 3, "{RELEASE}");
        assert!(
            parts
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())),
            "{RELEASE}"
        );
    }
}
