//! Semantic Versioning 2.0.0 for this project's releases (`1.0.1`, `1.1.0-rc.1`), as the release
//! workflow tags them and the update check compares them (ADR 0020).
//!
//! Upstream's `version_compare` (PHP) puts `1.1.0-rc.1` above `1.1.0`; SemVer puts a pre-release
//! below its release, so an instance on `1.1.0-rc.1` is offered `1.1.0` once it is out.

use std::cmp::Ordering;
use std::fmt;

/// One parsed version. Build metadata (`+…`) is kept for display only and never compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// The dot-separated identifiers after `-`; empty for a release.
    pub pre: Vec<String>,
    pub build: Option<String>,
}

impl Version {
    /// A version as SemVer 2.0.0 writes it: no leading `v`, no leading zeros, no empty identifier.
    pub fn parse(text: &str) -> Option<Version> {
        let (rest, build) = match text.split_once('+') {
            Some((rest, build)) => (rest, Some(build)),
            None => (text, None),
        };
        if let Some(build) = build
            && (build.is_empty() || !build.split('.').all(identifier))
        {
            return None;
        }
        let (core, pre) = match rest.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (rest, None),
        };
        let mut parts = core.split('.');
        let (Some(major), Some(minor), Some(patch), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        let pre = match pre {
            None => Vec::new(),
            Some(pre) => {
                let ids: Vec<&str> = pre.split('.').collect();
                if ids
                    .iter()
                    .any(|id| !identifier(id) || (numeric(id) && has_leading_zero(id)))
                {
                    return None;
                }
                ids.into_iter().map(str::to_owned).collect()
            }
        };
        Some(Version {
            major: number(major)?,
            minor: number(minor)?,
            patch: number(patch)?,
            pre,
            build: build.map(str::to_owned),
        })
    }

    /// A release tag of this project: `v` and the version (`v1.0.1`, `v1.1.0-rc.1`).
    pub fn parse_tag(tag: &str) -> Option<Version> {
        tag.strip_prefix('v').and_then(Version::parse)
    }

    /// A release, as opposed to a pre-release (`-rc.1`) or a build with metadata (`+abc`).
    pub fn is_stable(&self) -> bool {
        self.pre.is_empty() && self.build.is_none()
    }

    /// The release tag: `v<version>`.
    pub fn tag(&self) -> String {
        format!("v{self}")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        if let Some(build) = &self.build {
            write!(f, "+{build}")?;
        }
        Ok(())
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// SemVer precedence (section 11). Two versions that differ only in build metadata are equal in
/// precedence; `Ord` still tells them apart by the metadata so that sorting is total.
impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.precedence(other)
            .then_with(|| self.build.cmp(&other.build))
    }
}

impl Version {
    /// SemVer precedence alone: build metadata does not count.
    pub fn precedence(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => compare_pre(&self.pre, &other.pre),
            })
    }
}

fn compare_pre(a: &[String], b: &[String]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let order = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => x.cmp(y),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

fn identifier(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn numeric(id: &str) -> bool {
    id.bytes().all(|b| b.is_ascii_digit())
}

fn has_leading_zero(id: &str) -> bool {
    id.len() > 1 && id.starts_with('0')
}

fn number(part: &str) -> Option<u64> {
    if part.is_empty() || !numeric(part) || has_leading_zero(part) {
        return None;
    }
    part.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap_or_else(|| panic!("{text}"))
    }

    #[test]
    fn parses_releases_and_pre_releases() {
        assert_eq!(v("1.0.1").to_string(), "1.0.1");
        assert_eq!(v("1.1.0-rc.1").pre, ["rc", "1"]);
        assert_eq!(v("1.1.0-rc.1+abc.5").build.as_deref(), Some("abc.5"));
        assert!(v("1.0.1").is_stable());
        assert!(!v("1.1.0-rc.1").is_stable());
        assert!(!v("1.0.1+local").is_stable());
        assert_eq!(Version::parse_tag("v1.0.1"), Some(v("1.0.1")));
        assert_eq!(v("2.3.4").tag(), "v2.3.4");
    }

    #[test]
    fn refuses_what_semver_does_not_allow() {
        for bad in [
            "",
            "1",
            "1.0",
            "1.0.0.0",
            "v1.0.0",
            "01.0.0",
            "1.00.0",
            "1.0.0-",
            "1.0.0-01",
            "1.0.0-rc..1",
            "1.0.0+",
            "1.0.0-rc_1",
            " 1.0.0",
            "1.0.0 ",
            "1.0.x",
            "-1.0.0",
            "4.0.0-beta.400\n",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad:?}");
        }
        assert_eq!(Version::parse_tag("1.0.0"), None);
        assert_eq!(Version::parse_tag("V1.0.0"), None);
    }

    /// The example of SemVer 2.0.0, section 11.
    #[test]
    fn precedence_follows_the_specification() {
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1",
            "1.1.0-rc.1",
            "1.1.0",
            "1.10.0",
            "2.0.0",
        ];
        for pair in ordered.windows(2) {
            assert_eq!(v(pair[0]).cmp(&v(pair[1])), Ordering::Less, "{pair:?}");
        }
        assert_eq!(v("1.0.0+a").precedence(&v("1.0.0+b")), Ordering::Equal);
    }
}
