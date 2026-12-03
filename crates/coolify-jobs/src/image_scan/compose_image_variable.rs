//! `App\Services\ImageScan\ComposeImageVariable`: an image of a compose file that a variable
//! sets, in one of the two forms that a security update can change through the Coolify
//! environment variable: the whole image (`${N8N_IMAGE}`, `${N8N_IMAGE:-n8nio/n8n:1.0}`) or the
//! tag only (`n8nio/n8n:${N8N_VERSION:-1.0}`). Other forms (two variables, a variable in the
//! name) cannot be changed, but [`ComposeImageVariable::interpolate`] resolves them for scans
//! (v4.7.10).

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::LazyLock;

use coolify_remote::text::php_trim;
use regex::Regex;

const VARIABLE: &str = r"\$\{(?P<key>[A-Za-z_][A-Za-z0-9_]*)(?:(?P<op>:?[-?+])(?P<default>[^}]*))?\}|\$(?P<bare>[A-Za-z_][A-Za-z0-9_]*)";

static ANY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(VARIABLE).unwrap_or_else(|_| unreachable!()));
static ESCAPED_OR_ANY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\$\$|{VARIABLE}")).unwrap_or_else(|_| unreachable!()));

static WHOLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"\A(?:{VARIABLE})\z")).unwrap_or_else(|_| unreachable!())
});
static TAG_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\A(?P<prefix>[^$:@\s]+(?::[0-9]+)?(?:/[^$:@\s]+)*):(?:{VARIABLE})\z"
    ))
    .unwrap_or_else(|_| unreachable!())
});

/// A compose image set by one variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeImageVariable {
    /// The name of the variable.
    pub key: String,
    /// The variable sets only the tag; `prefix` is the image name before it.
    pub tag_only: bool,
    pub prefix: String,
    /// The default of `${KEY:-default}` or `${KEY-default}`.
    pub default: Option<String>,
}

impl ComposeImageVariable {
    /// `ComposeImageVariable::parse($image)`: `None` for an image without a variable, or with a
    /// variable in a form that Coolify cannot change.
    pub fn parse(image: &str) -> Option<Self> {
        let image = php_trim(image);
        let (c, variable) = if let Some(c) = WHOLE.captures(image) {
            let variable = Self::from(&c, false, "");
            (c, variable)
        } else {
            let c = TAG_ONLY.captures(image)?;
            let prefix = c.name("prefix").map_or("", |m| m.as_str());
            let variable = Self::from(&c, true, prefix);
            (c, variable)
        };
        // v4.7.10: `${TAG:+value}` sets no value that Coolify can change.
        (!c.name("op").is_some_and(|op| op.as_str().ends_with('+'))).then_some(variable)
    }

    /// `ComposeImageVariable::keys($image)` (v4.7.10): the names of the variables in the image, each
    /// once, in the order they appear.
    pub fn keys(image: &str) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        for c in ANY.captures_iter(image) {
            let key = c
                .name("bare")
                .filter(|m| !m.as_str().is_empty())
                .or_else(|| c.name("key"))
                .map_or("", |m| m.as_str());
            if !keys.iter().any(|k| k == key) {
                keys.push(key.to_owned());
            }
        }
        keys
    }

    /// `ComposeImageVariable::interpolate($image, $values)` (v4.7.10): the image that Compose
    /// starts with these variable values, with every variable of the image resolved
    /// (`${REPO:-ghcr.io/org/app}:${TAG:-1.0}`). An empty value counts as not set, as in
    /// [`Self::resolve`]. `None` when a variable has no value and no default, or requires one
    /// (`${TAG:?}`).
    pub fn interpolate(image: &str, values: &HashMap<String, Option<String>>) -> Option<String> {
        let unresolved = Cell::new(false);
        let reference = ESCAPED_OR_ANY.replace_all(php_trim(image), |c: &regex::Captures<'_>| {
            if &c[0] == "$$" {
                return "$".to_owned();
            }
            let group = |name: &str| c.name(name).map_or("", |m| m.as_str());
            let key = if group("bare").is_empty() {
                group("key")
            } else {
                group("bare")
            };
            let op = group("op");
            let value = values
                .get(key)
                .and_then(Option::as_deref)
                .filter(|v| !v.is_empty());
            if op.ends_with('+') {
                return if value.is_some() {
                    group("default").to_owned()
                } else {
                    String::new()
                };
            }
            if let Some(value) = value {
                return value.to_owned();
            }
            if op.ends_with('-') {
                return group("default").to_owned();
            }
            unresolved.set(true);
            String::new()
        });
        (!unresolved.get()).then(|| reference.into_owned())
    }

    /// `ComposeImageVariable::hasVariable($image)`: whether the image names a variable at all
    /// (supported or not).
    pub fn has_variable(image: &str) -> bool {
        image.contains('$')
    }

    /// `resolve($value)`: the image that Compose starts when the variable has this value (`None`:
    /// not set, so the default applies).
    pub fn resolve(&self, value: Option<&str>) -> Option<String> {
        let value = value
            .filter(|v| !v.is_empty())
            .or(self.default.as_deref())
            .filter(|v| !v.is_empty())?;
        Some(if self.tag_only {
            format!("{}:{value}", self.prefix)
        } else {
            value.to_owned()
        })
    }

    /// `valueFor($current, $tag)`: the value of the variable that starts the image with this tag.
    /// `current` is the image it starts now.
    pub fn value_for(&self, current: &str, tag: &str) -> String {
        if self.tag_only {
            return tag.to_owned();
        }
        let name = match current.rfind(':') {
            Some(colon) if current.rfind('/').is_none_or(|slash| colon > slash) => {
                &current[..colon]
            }
            _ => current,
        };
        format!("{name}:{tag}")
    }

    fn from(c: &regex::Captures<'_>, tag_only: bool, prefix: &str) -> Self {
        let group = |name: &str| c.name(name).map_or("", |m| m.as_str());
        let key = if group("bare").is_empty() {
            group("key")
        } else {
            group("bare")
        };
        let op = group("op");
        Self {
            key: key.to_owned(),
            tag_only,
            prefix: prefix.to_owned(),
            default: (!op.is_empty() && op.ends_with('-')).then(|| group("default").to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_whole_image_variable() {
        let v = ComposeImageVariable::parse(" ${N8N_IMAGE} ").unwrap();
        assert_eq!(v.key, "N8N_IMAGE");
        assert!(!v.tag_only);
        assert_eq!(v.prefix, "");
        assert_eq!(v.default, None);
        assert_eq!(v.resolve(None), None);
        assert_eq!(v.resolve(Some("")), None);
        assert_eq!(
            v.resolve(Some("n8nio/n8n:1.1")).as_deref(),
            Some("n8nio/n8n:1.1")
        );
        assert_eq!(v.value_for("n8nio/n8n:1.1", "1.2"), "n8nio/n8n:1.2");
        assert_eq!(
            v.value_for("localhost:5000/n8n", "1.2"),
            "localhost:5000/n8n:1.2"
        );

        let bare = ComposeImageVariable::parse("$N8N_IMAGE").unwrap();
        assert_eq!(bare.key, "N8N_IMAGE");
        assert_eq!(bare.default, None);

        let with_default = ComposeImageVariable::parse("${N8N_IMAGE:-n8nio/n8n:1.0}").unwrap();
        assert_eq!(with_default.default.as_deref(), Some("n8nio/n8n:1.0"));
        assert_eq!(with_default.resolve(None).as_deref(), Some("n8nio/n8n:1.0"));
        assert_eq!(
            with_default.resolve(Some("n8nio/n8n:2")).as_deref(),
            Some("n8nio/n8n:2")
        );
        assert_eq!(
            ComposeImageVariable::parse("${N8N_IMAGE-n8nio/n8n:1.0}")
                .unwrap()
                .default
                .as_deref(),
            Some("n8nio/n8n:1.0")
        );
        // `:?` is an error message, not a default.
        assert_eq!(
            ComposeImageVariable::parse("${N8N_IMAGE:?required}")
                .unwrap()
                .default,
            None
        );
    }

    #[test]
    fn parses_a_tag_variable() {
        let v = ComposeImageVariable::parse("n8nio/n8n:${N8N_VERSION:-1.0}").unwrap();
        assert_eq!(v.key, "N8N_VERSION");
        assert!(v.tag_only);
        assert_eq!(v.prefix, "n8nio/n8n");
        assert_eq!(v.default.as_deref(), Some("1.0"));
        assert_eq!(v.resolve(None).as_deref(), Some("n8nio/n8n:1.0"));
        assert_eq!(v.resolve(Some("1.5")).as_deref(), Some("n8nio/n8n:1.5"));
        assert_eq!(v.value_for("n8nio/n8n:1.5", "1.6"), "1.6");

        let port = ComposeImageVariable::parse("localhost:5000/team/app:$TAG").unwrap();
        assert_eq!(port.prefix, "localhost:5000/team/app");
        assert_eq!(port.key, "TAG");
    }

    #[test]
    fn refuses_other_forms() {
        for image in [
            "nginx:1.27",
            "",
            "${REGISTRY}/app:${TAG}",
            "${REGISTRY}/app",
            "app-${NAME}:1",
            "nginx@${DIGEST}",
            "nginx:1.${MINOR}",
            "nginx:${TAG}-alpine",
        ] {
            assert_eq!(ComposeImageVariable::parse(image), None, "{image}");
        }
        assert!(ComposeImageVariable::has_variable("app-${NAME}:1"));
        assert!(!ComposeImageVariable::has_variable("nginx:1.27"));
        // v4.7.10: an alternative value is not a value Coolify can change.
        assert_eq!(ComposeImageVariable::parse("nginx:${TAG:+1.27}"), None);
    }

    /// v4.7.10 `ComposeImageVariableTest`: every variable resolves as Docker Compose does.
    #[test]
    fn resolves_every_variable_of_an_image() {
        let values = |pairs: &[(&str, &str)]| -> HashMap<String, Option<String>> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), Some((*v).to_owned())))
                .collect()
        };
        for (image, given, resolved) in [
            (
                "${IMAGE_REPO:-ghcr.io/zammad/zammad}:${VERSION:-7.2.2-0000}",
                values(&[]),
                Some("ghcr.io/zammad/zammad:7.2.2-0000"),
            ),
            (
                "${IMAGE_REPO:-ghcr.io/zammad/zammad}:${VERSION:-7.2.2-0000}",
                values(&[("VERSION", "7.3.0-0001")]),
                Some("ghcr.io/zammad/zammad:7.3.0-0001"),
            ),
            (
                "ghcr.io/${ORG}/app:1.0",
                values(&[("ORG", "acme")]),
                Some("ghcr.io/acme/app:1.0"),
            ),
            (
                "nginx:${VERSION:-1.27}-alpine",
                values(&[]),
                Some("nginx:1.27-alpine"),
            ),
            ("$REPO:1.0", values(&[("REPO", "nginx")]), Some("nginx:1.0")),
            (
                "nginx:${VERSION:-1.27}",
                values(&[("VERSION", "")]),
                Some("nginx:1.27"),
            ),
            (
                "nginx:1.27${SUFFIX:+-alpine}",
                values(&[("SUFFIX", "1")]),
                Some("nginx:1.27-alpine"),
            ),
            (
                "nginx:1.27${SUFFIX:+-alpine}",
                values(&[]),
                Some("nginx:1.27"),
            ),
            ("nginx:1.27", values(&[]), Some("nginx:1.27")),
            ("${REGISTRY}/app:${TAG:-1.0}", values(&[]), None),
            ("nginx:${VERSION:?set the version}", values(&[]), None),
            ("app:$$1", values(&[]), Some("app:$1")),
        ] {
            assert_eq!(
                ComposeImageVariable::interpolate(image, &given).as_deref(),
                resolved,
                "{image}"
            );
        }
        let none: HashMap<String, Option<String>> = [("TAG".to_owned(), None)].into();
        assert_eq!(
            ComposeImageVariable::interpolate("nginx:${TAG:-1}", &none).as_deref(),
            Some("nginx:1")
        );
    }

    #[test]
    fn lists_the_variables_of_an_image() {
        assert_eq!(
            ComposeImageVariable::keys(
                "${IMAGE_REPO:-ghcr.io/zammad/zammad}:${VERSION:-7.2.2-0000}"
            ),
            ["IMAGE_REPO", "VERSION"]
        );
        assert_eq!(ComposeImageVariable::keys("$REPO:${REPO}"), ["REPO"]);
        assert!(ComposeImageVariable::keys("nginx:1.27").is_empty());
    }
}
