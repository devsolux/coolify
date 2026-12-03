//! Data changes of upstream migrations that SQL cannot make as the PHP does: they decrypt values
//! with `APP_KEY`, or rewrite text with PHP's regular expressions and `json_encode`.

use std::sync::LazyLock;

use coolify_compat::encrypter::Encrypter;
use coolify_compat::{php_json, php_serialize};
use regex::Regex;
use serde_json::Value;
use sqlx::{PgConnection, Row};

/// The [`Migration::step`](super::Migration::step) of one upstream migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// `2026_11_15_140000_remove_duplicate_environment_variables`
    RemoveDuplicateEnvironmentVariables,
    /// `2026_11_15_150000_rewrite_websocket_schemes_of_domains`
    RewriteWebsocketSchemesOfDomains,
}

impl Step {
    pub(crate) async fn run(
        self,
        conn: &mut PgConnection,
        encrypter: Option<&Encrypter>,
    ) -> Result<(), sqlx::Error> {
        match self {
            Self::RemoveDuplicateEnvironmentVariables => {
                remove_duplicate_environment_variables(conn, encrypter).await
            }
            Self::RewriteWebsocketSchemesOfDomains => {
                rewrite_websocket_schemes_of_domains(conn).await
            }
        }
    }
}

type DuplicateKey = (String, i64, bool, String);

/// `remove_duplicate_environment_variables::up()`: of each key of a resource and preview flag,
/// keep the most recently changed variable that has a value, else the most recently changed one
/// (`orderByDesc('updated_at')->orderByDesc('id')`: Postgres sorts a missing `updated_at` first).
async fn remove_duplicate_environment_variables(
    conn: &mut PgConnection,
    encrypter: Option<&Encrypter>,
) -> Result<(), sqlx::Error> {
    let duplicates: Vec<DuplicateKey> = sqlx::query_as(
        "SELECT resourceable_type, resourceable_id, is_preview, key FROM public.environment_variables \
         WHERE resourceable_type IS NOT NULL AND resourceable_id IS NOT NULL \
         GROUP BY resourceable_type, resourceable_id, is_preview, key \
         HAVING count(*) > 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    for (resourceable_type, resourceable_id, is_preview, key) in duplicates {
        let variables: Vec<(i64, Option<String>)> = sqlx::query_as(
            "SELECT id, value FROM public.environment_variables \
             WHERE resourceable_type = $1 AND resourceable_id = $2 AND is_preview = $3 AND key = $4 \
             ORDER BY updated_at DESC, id DESC",
        )
        .bind(&resourceable_type)
        .bind(resourceable_id)
        .bind(is_preview)
        .bind(&key)
        .fetch_all(&mut *conn)
        .await?;
        let kept = variables
            .iter()
            .find(|(_, value)| has_value(value.as_deref(), encrypter))
            .or_else(|| variables.first())
            .map(|(id, _)| *id);
        let Some(kept) = kept else {
            continue;
        };
        let removed: Vec<i64> = variables
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| *id != kept)
            .collect();
        if removed.is_empty() {
            continue;
        }
        sqlx::query("DELETE FROM public.environment_variables WHERE id = ANY($1)")
            .bind(removed)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// `hasValue()`: `trim((string) decrypt($value)) !== ''`, and a value the key cannot read is not
/// known to be empty. `decrypt()` unserializes: `unserialize('')` is `false` (an empty string),
/// and text that is not serialized PHP makes `unserialize()` warn, which Laravel turns into an
/// exception, so it counts as a value too.
pub(crate) fn has_value(value: Option<&str>, encrypter: Option<&Encrypter>) -> bool {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return false;
    };
    // No `APP_KEY`: `decrypt()` throws `MissingAppKeyException`.
    let Some(encrypter) = encrypter else {
        return true;
    };
    let Ok(plain) = encrypter.decrypt_string(value) else {
        return true;
    };
    let text = match plain.as_str() {
        "" | "N;" | "b:0;" => String::new(),
        "b:1;" => "1".to_owned(),
        _ => match php_serialize::unserialize_string(&plain) {
            Some(text) => text,
            None => return true,
        },
    };
    !php_trim(&text).is_empty()
}

/// PHP's `trim()` with its default characters.
fn php_trim(s: &str) -> &str {
    s.trim_matches(&[' ', '\t', '\n', '\r', '\0', '\u{0B}'][..])
}

/// The tables and domain columns `rewrite_websocket_schemes_of_domains` rewrites.
const DOMAIN_COLUMNS: [(&str, &[&str]); 3] = [
    ("applications", &["fqdn", "docker_compose_domains"]),
    ("application_previews", &["fqdn", "docker_compose_domains"]),
    ("service_applications", &["fqdn"]),
];

/// `rewrite_websocket_schemes_of_domains::up()`
async fn rewrite_websocket_schemes_of_domains(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    for (table, columns) in DOMAIN_COLUMNS {
        rewrite_domains(conn, table, columns).await?;
    }
    Ok(())
}

/// `rewrite()`: the rows with `ws:` or `wss:` in a column, `chunkById(100)`, each changed column
/// written with `DB::table()->update()` (which does not touch `updated_at`).
async fn rewrite_domains(
    conn: &mut PgConnection,
    table: &str,
    columns: &[&str],
) -> Result<(), sqlx::Error> {
    let filter = columns
        .iter()
        .map(|c| format!("lower({c}) like '%ws:%' or lower({c}) like '%wss:%'"))
        .collect::<Vec<_>>()
        .join(" or ");
    let select = format!(
        "SELECT id, {} FROM public.{table} WHERE ({filter}) AND id > $1 ORDER BY id LIMIT 100",
        columns.join(", ")
    );
    let mut last_id = i64::MIN;
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(select.as_str()))
            .bind(last_id)
            .fetch_all(&mut *conn)
            .await?;
        let Some(last) = rows.last() else {
            break;
        };
        last_id = last.try_get::<i64, _>(0usize)?;
        let count = rows.len();
        for row in rows {
            let id: i64 = row.try_get(0usize)?;
            for (i, column) in columns.iter().enumerate() {
                let Some(value) = row.try_get::<Option<String>, _>(i + 1)? else {
                    continue;
                };
                let rewritten = if *column == "docker_compose_domains" {
                    rewrite_compose_domains(&value)
                } else {
                    rewrite_urls(&value)
                };
                if rewritten != value {
                    sqlx::query(sqlx::AssertSqlSafe(format!(
                        "UPDATE public.{table} SET {column} = $1 WHERE id = $2"
                    )))
                    .bind(rewritten)
                    .bind(id)
                    .execute(&mut *conn)
                    .await?;
                }
            }
        }
        if count < 100 {
            break;
        }
    }
    Ok(())
}

/// `~(^|,)(\s*)ws(s?)://~i`. PCRE's `\s` without the `u` modifier is ASCII whitespace.
static WS_SCHEME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^|,)([ \t\n\x0B\x0C\r]*)ws(s?)://").unwrap_or_else(|_| unreachable!())
});

/// `rewriteUrls()`: `ws://` becomes `http://` and `wss://` `https://`, at the start of each
/// comma-separated domain.
pub(crate) fn rewrite_urls(urls: &str) -> String {
    WS_SCHEME
        .replace_all(urls, |c: &regex::Captures<'_>| {
            let scheme = if c[3].is_empty() { "http" } else { "https" };
            format!("{}{}{scheme}://", &c[1], &c[2])
        })
        .into_owned()
}

/// `rewriteComposeDomains()`: [`rewrite_urls`] on every string of the decoded JSON
/// (`array_walk_recursive`), written back with `json_encode` only when one changed.
pub(crate) fn rewrite_compose_domains(json: &str) -> String {
    let Ok(mut domains) = serde_json::from_str::<Value>(json) else {
        return json.to_owned();
    };
    // `json_decode($json, true)` gives an array for JSON objects and arrays only.
    if !matches!(domains, Value::Array(_) | Value::Object(_)) {
        return json.to_owned();
    }
    let mut changed = false;
    rewrite_strings(&mut domains, &mut changed);
    if changed {
        php_json::encode(&as_php_array(domains))
    } else {
        json.to_owned()
    }
}

fn rewrite_strings(value: &mut Value, changed: &mut bool) {
    match value {
        Value::String(s) => {
            let rewritten = rewrite_urls(s);
            if rewritten != *s {
                *changed = true;
                *s = rewritten;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| rewrite_strings(v, changed)),
        Value::Object(map) => map.values_mut().for_each(|v| rewrite_strings(v, changed)),
        _ => {}
    }
}

/// What `json_encode` makes of `json_decode($json, true)`: an object whose keys are `0..n` in
/// order (and an empty one) is a PHP list, written as a JSON array.
fn as_php_array(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(as_php_array).collect()),
        Value::Object(map) => {
            let is_list = map.keys().enumerate().all(|(i, k)| *k == i.to_string());
            if is_list {
                Value::Array(map.into_iter().map(|(_, v)| as_php_array(v)).collect())
            } else {
                Value::Object(map.into_iter().map(|(k, v)| (k, as_php_array(v))).collect())
            }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "base64:hPAFGDXpvHW0ZnwoP/YKkC1WJ+9Bv2jZCwc1hGGaI3s=";

    #[test]
    fn websocket_schemes_become_http_schemes() {
        assert_eq!(rewrite_urls("ws://a.test"), "http://a.test");
        assert_eq!(rewrite_urls("wss://a.test:3000"), "https://a.test:3000");
        assert_eq!(
            rewrite_urls("https://a.test,WSS://b.test, ws://c.test"),
            "https://a.test,https://b.test, http://c.test"
        );
        // Only a scheme at the start of a domain.
        assert_eq!(
            rewrite_urls("https://a.test/ws://x"),
            "https://a.test/ws://x"
        );
        assert_eq!(rewrite_urls("https://news://a"), "https://news://a");
        assert_eq!(rewrite_urls(""), "");
    }

    #[test]
    fn compose_domains_are_rewritten_inside_the_json() {
        assert_eq!(
            rewrite_compose_domains(r#"{"web":{"domain":"wss://a.test,https://b.test"}}"#),
            r#"{"web":{"domain":"https:\/\/a.test,https:\/\/b.test"}}"#
        );
        // Unchanged JSON is left byte for byte.
        let unchanged = r#"{"web": {"domain": "https://a.test"}}"#;
        assert_eq!(rewrite_compose_domains(unchanged), unchanged);
        assert_eq!(rewrite_compose_domains("not json ws://"), "not json ws://");
        assert_eq!(rewrite_compose_domains(r#""ws://a""#), r#""ws://a""#);
        // PHP lists and empty arrays.
        assert_eq!(
            rewrite_compose_domains(r#"{"a":{"domain":"ws://x"},"b":{}}"#),
            r#"{"a":{"domain":"http:\/\/x"},"b":[]}"#
        );
        // `json_encode()` without flags escapes non-ASCII characters as `\uXXXX`.
        assert_eq!(
            rewrite_compose_domains(r#"{"0":"ws://x","1":"é"}"#),
            r#"["http:\/\/x","\u00e9"]"#
        );
    }

    #[test]
    fn a_value_is_what_decrypts_to_text() {
        let e = Encrypter::new(KEY).unwrap_or_else(|_| unreachable!());
        assert!(!has_value(None, Some(&e)));
        assert!(!has_value(Some(""), Some(&e)));
        assert!(!has_value(Some(&e.encrypt_string("")), Some(&e)));
        assert!(!has_value(Some(&e.encrypt_serialized("  ")), Some(&e)));
        assert!(has_value(Some(&e.encrypt_serialized("x")), Some(&e)));
        // `unserialize()` of text that is not serialized warns: upstream counts it as a value.
        assert!(has_value(Some(&e.encrypt_string("secret")), Some(&e)));
        assert!(has_value(Some(&e.encrypt_string("  ")), Some(&e)));
        // A value the key cannot read, or no key.
        assert!(has_value(Some("plain"), Some(&e)));
        assert!(has_value(Some(&e.encrypt_string("")), None));
    }
}
