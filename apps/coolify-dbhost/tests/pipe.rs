//! `Host::pipe` with real programs. A binary of its own: the processes it starts must not share a moment with the lock
//! tests, whose `flock` a forked child would hold until it execs.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use coolify_dbhost_agent::host::{Host as _, System};

#[test]
fn a_pipe_streams_one_program_into_the_other_and_reports_both() {
    let (made, taken) = System
        .pipe(("printf", &["a\\nb\\nc\\n"]), ("wc", &["-l"]))
        .unwrap();
    assert!(made.ok() && made.stdout.is_empty());
    assert_eq!(taken.stdout.trim(), "3");
    let (made, taken) = System
        .pipe(
            ("sh", &["-c", "echo partial; echo broken >&2; exit 3"]),
            ("cat", &[]),
        )
        .unwrap();
    assert_eq!(made.code, Some(3));
    assert_eq!(made.stderr.trim(), "broken");
    assert_eq!(taken.stdout.trim(), "partial");
    assert!(
        System
            .pipe(("no-such-program-here", &[]), ("cat", &[]))
            .is_err()
    );
}

#[test]
fn a_large_stream_does_not_stall() {
    let (made, taken) = System
        .pipe(("head", &["-c", "8000000", "/dev/zero"]), ("wc", &["-c"]))
        .unwrap();
    assert!(made.ok());
    assert_eq!(taken.stdout.trim(), "8000000");
}
