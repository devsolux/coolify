//! Minimal reader for PHP `serialize()` output.
//!
//! Only string values (`s:<len>:"...";`) are supported: that is the only shape
//! the upstream `encrypt()` helper produces for the values coolify-rs reads.
//! Anything else is reported as unsupported rather than guessed at.

/// Returns the inner string if `input` is exactly one serialized PHP string.
/// The length prefix counts bytes, as PHP does.
pub fn unserialize_string(input: &str) -> Option<String> {
    let rest = input.strip_prefix("s:")?;
    let (len, rest) = rest.split_once(':')?;
    let len: usize = len.parse().ok()?;
    let rest = rest.strip_prefix('"')?;
    let bytes = rest.as_bytes();
    if bytes.len() != len.checked_add(2)? || bytes.get(len..)? != b"\";" {
        return None;
    }
    String::from_utf8(bytes.get(..len)?.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_strings() {
        assert_eq!(
            unserialize_string("s:5:\"hello\";").as_deref(),
            Some("hello")
        );
        assert_eq!(unserialize_string("s:0:\"\";").as_deref(), Some(""));
        // Multibyte: the length is in bytes.
        assert_eq!(unserialize_string("s:3:\"✓\";").as_deref(), Some("✓"));
        // Embedded quotes are fine because the length is authoritative.
        assert_eq!(unserialize_string("s:3:\"a\"b\";").as_deref(), Some("a\"b"));
    }

    /// A length near `usize::MAX` must not overflow into a panic: anyone who stores such a value
    /// would otherwise break every request that reads it.
    #[test]
    fn rejects_lengths_that_overflow() {
        assert_eq!(unserialize_string("s:18446744073709551615:\"x"), None);
        assert_eq!(unserialize_string("s:18446744073709551614:\""), None);
        assert_eq!(unserialize_string(&format!("s:{}:\"\";", usize::MAX)), None);
    }

    #[test]
    fn rejects_other_shapes() {
        assert_eq!(unserialize_string("hello"), None);
        assert_eq!(unserialize_string("i:5;"), None);
        assert_eq!(unserialize_string("s:4:\"hello\";"), None);
        assert_eq!(unserialize_string("s:5:\"hello\""), None);
    }
}
