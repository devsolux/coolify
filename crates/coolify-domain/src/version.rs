//! The two versions of a build. A coolify-rs release has its own version ([`RELEASE`]) and takes
//! over exactly one Coolify release ([`COOLIFY_VERSION`]).

/// This coolify-rs release: the workspace version in `Cargo.toml`. The dashboard,
/// `coolify-rs --version` and the upgrade checks against coolify-rs's own `versions.json` use it.
pub const RELEASE: &str = env!("CARGO_PKG_VERSION");

/// The Coolify release whose API contract, schema and behaviour this build implements:
/// `config('constants.coolify.version')`. `/api/v1/version`, the `version` column of
/// environment variables, notification footers, server transfer bundles and the Compose parser
/// use it, because API clients, Coolify instances and upstream's own rules compare it with Coolify
/// releases. Porting a newer Coolify release changes it.
pub const COOLIFY_VERSION: &str = "4.7.9";

#[cfg(test)]
mod tests {
    use super::*;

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
