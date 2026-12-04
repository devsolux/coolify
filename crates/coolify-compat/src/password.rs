//! Verification of upstream password hashes (Laravel `Hash::check`, bcrypt).

use std::sync::LazyLock;

/// A syntactically valid bcrypt hash of a random string, used to keep the
/// timing of "unknown user" equal to "wrong password".
const DUMMY_HASH: &str = "$2y$10$Kqq2Sl7jiC./d2ulhasekOuxTRH1BvPABOJteAkjbJxdJdhftCMqe";

/// Checks `password` against a stored `$2y$`/`$2b$`/`$2a$` hash.
/// Malformed hashes verify as false (fail closed).
pub fn verify(password: &str, hash: &str) -> bool {
    bcrypt::verify(password, hash).unwrap_or(false)
}

/// `Hash::make`: bcrypt at upstream's cost (see [`rounds`]) with the `$2y$` prefix.
pub fn hash(password: &str) -> Option<String> {
    hash_bcrypt(password, rounds()?)
}

/// Upstream's `hashing.bcrypt.rounds`: `env('BCRYPT_ROUNDS', 10)`, read once. A value that is not a cost leaves
/// `None`, and every hash then fails, as upstream's `password_hash()` throws on it.
fn rounds() -> Option<u32> {
    static ROUNDS: LazyLock<Option<u32>> =
        LazyLock::new(|| rounds_from(std::env::var("BCRYPT_ROUNDS").ok().as_deref()));
    *ROUNDS
}

fn rounds_from(value: Option<&str>) -> Option<u32> {
    match value {
        None => Some(10),
        Some(v) => v.trim().parse().ok().filter(|cost| (4..=31).contains(cost)),
    }
}

/// Spends the same time as a real verification and always returns false.
pub fn verify_dummy(password: &str) -> bool {
    let _ = bcrypt::verify(password, DUMMY_HASH);
    false
}

/// `password_hash($password, PASSWORD_BCRYPT, ['cost' => $cost])`: a `$2y$` hash.
pub fn hash_bcrypt(password: &str, cost: u32) -> Option<String> {
    bcrypt::hash_with_result(password, cost)
        .ok()
        .map(|h| h.format_for_version(bcrypt::Version::TwoY))
}

/// `password_hash($password, PASSWORD_ARGON2ID, ['memory_cost' => .., 'time_cost' => ..])`
/// (one thread, 16 byte salt, 32 byte output: PHP's defaults).
pub fn hash_argon2id(password: &str, memory_cost: u32, time_cost: u32) -> Option<String> {
    use argon2::password_hash::PasswordHasher;
    let params = argon2::Params::new(memory_cost, time_cost, 1, Some(32)).ok()?;
    let hasher = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    // A 16-byte salt from the operating system's random source, as PHP's `random_bytes`.
    hasher
        .hash_password(password.as_bytes())
        .ok()
        .map(|h| h.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_like_php() {
        let bcrypt = hash_bcrypt("secret-password", 4).unwrap();
        assert!(bcrypt.starts_with("$2y$04$"));
        assert!(verify("secret-password", &bcrypt));
        let argon = hash_argon2id("secret-password", 8192, 1).unwrap();
        assert!(argon.starts_with("$argon2id$v=19$m=8192,t=1,p=1$"));
    }

    #[test]
    fn verifies_laravel_hashes() {
        // php -r 'echo password_hash("secret-password", PASSWORD_BCRYPT, ["cost" => 4]);'
        let hash = "$2y$04$3EUJ/TMAepQkPElj6gMovusWMWBd2XclldAGdQYIBGuB7QCBai9jK";
        assert!(verify("secret-password", hash));
        assert!(!verify("Secret-password", hash));
        assert!(!verify("x", "not-a-hash"));
        assert!(!verify_dummy("anything"));
    }

    /// `env('BCRYPT_ROUNDS', 10)`: the default, a set cost, and values bcrypt refuses.
    #[test]
    fn rounds_come_from_bcrypt_rounds() {
        assert_eq!(rounds_from(None), Some(10));
        assert_eq!(rounds_from(Some("12")), Some(12));
        for bad in ["", "abc", "3", "32", "-1"] {
            assert_eq!(rounds_from(Some(bad)), None, "{bad:?}");
        }
        if std::env::var_os("BCRYPT_ROUNDS").is_none() {
            assert!(hash("secret-password").is_some_and(|h| h.starts_with("$2y$10$")));
        }
    }
}
