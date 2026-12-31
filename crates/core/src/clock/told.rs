//! The time that a test tells: `BB_TEST_CLOCK` names a file, which every process of an installation reads at each call,
//! so the test moves the time of roles that run, and a world lives many days in minutes. With no such variable a test
//! build has the time of the host. A new time comes by a rename, so no call reads half of one.
#![allow(
    clippy::panic,
    reason = "a test build that cannot read its time must not go on with another one"
)]

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static FILE: LazyLock<Option<PathBuf>> =
    LazyLock::new(|| std::env::var_os("BB_TEST_CLOCK").map(PathBuf::from));

/// `at <Unix ms>`: the time stands there. `behind <ms>`: it runs, so many ms behind that of the host.
pub(super) fn now() -> Option<SystemTime> {
    let file = FILE.as_deref()?;
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{file:?}: {e}"));
    let (how, ms) = text.trim_end().split_once(' ').unwrap_or_default();
    match (how, ms.parse().map(Duration::from_millis)) {
        ("at", Ok(since_1970)) => Some(UNIX_EPOCH + since_1970),
        ("behind", Ok(by)) => Some(SystemTime::now() - by),
        _ => panic!("{file:?} tells no time: {text:?}"),
    }
}

/// As long before the told time as `then` is before that of the host.
pub(super) fn of_host(then: SystemTime) -> Option<SystemTime> {
    let ago = SystemTime::now().duration_since(then).unwrap_or_default();
    now().map(|now| now - ago)
}
