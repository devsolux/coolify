//! Quoting for values placed into remote POSIX shell scripts.

/// PHP `escapeshellarg` on Unix: wraps in single quotes and turns each `'` into `'\''`.
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// `remoteCommandWithTimeout($command, $seconds)` (v4.7.9): bounds one remote command with
/// `timeout` (GNU coreutils or BusyBox). Without a bound, a command that waits on a hung or slow
/// dockerd keeps running on the server after the local wait ends, and each periodic check adds
/// one more process. The local wait must be longer than `seconds` plus the 5s kill-after.
/// Upstream's default is 20 seconds.
pub fn with_timeout(command: &str, seconds: u64) -> String {
    format!("timeout -k 5s {seconds}s {command}")
}

#[cfg(test)]
mod tests {
    use super::quote;

    #[test]
    fn quotes() {
        assert_eq!(quote("plain"), "'plain'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote("$(rm -rf /); `x`"), "'$(rm -rf /); `x`'");
    }

    #[test]
    fn round_trips_through_sh() {
        let nasty = "a'b\"c$d`e\\f\ng ; | & * ?";
        let Ok(out) = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("printf %s {}", quote(nasty)))
            .output()
        else {
            return;
        };
        assert_eq!(String::from_utf8_lossy(&out.stdout), nasty);
    }
}
