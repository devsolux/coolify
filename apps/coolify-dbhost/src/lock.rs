//! The deployer's locks (`flock` on `/run/lock/coolify-dbhost-{setup,data}.lock`). A job that finds a lock taken waits
//! for it, in the state `waiting`, instead of failing as a second `deploy.sh` would.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::time::{Duration, Instant};

/// How long a job waits for another one before it gives up.
pub const MAX_WAIT: Duration = Duration::from_secs(6 * 3600);
const POLL: Duration = Duration::from_secs(2);

/// Held until dropped.
#[derive(Debug)]
pub struct Held {
    _file: File,
}

/// Takes the lock at `path`. `waiting` runs once, when the lock is taken by someone else.
pub fn acquire(path: &str, max_wait: Duration, waiting: &mut dyn FnMut()) -> io::Result<Held> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    let started = Instant::now();
    let mut told = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Held { _file: file }),
            Err(TryLockError::WouldBlock) => {
                if !told {
                    waiting();
                    told = true;
                }
                if started.elapsed() >= max_wait {
                    return Err(io::Error::other(format!("another operation holds {path}")));
                }
                std::thread::sleep(POLL);
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn a_second_holder_waits_and_gives_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("setup.lock");
        let path = path.to_str().unwrap();
        let first = acquire(path, Duration::ZERO, &mut || {}).unwrap();
        let mut waited = 0;
        let second = acquire(path, Duration::ZERO, &mut || waited += 1);
        assert_eq!(waited, 1);
        assert!(
            second
                .unwrap_err()
                .to_string()
                .contains("another operation holds")
        );
        drop(first);
        acquire(path, Duration::ZERO, &mut || panic!("free")).unwrap();
    }
}
