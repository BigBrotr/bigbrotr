//! The clock of a test build and that of a release, each compiled here from its source: in a run of all tests every
//! crate has the feature `test-clock`, so the build that a user gets is not among them.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const MINUTE_MS: u128 = 60_000;
const HOUR_MS: u128 = 60 * MINUTE_MS;
const TOLD_MS: u128 = 1_772_366_400_000;

/// The crate root that the clock is compiled in. It prints `now_ms`, and what a time of the host one hour ago is on the
/// clock, both in Unix ms.
const MAIN: &str = r#"
use std::time::{Duration, SystemTime, UNIX_EPOCH};
fn main() {
    let an_hour_ago = clock::of_host(SystemTime::now() - Duration::from_hours(1));
    println!("{}\n{}", clock::now_ms(), unix_ms(an_hour_ago));
}
fn unix_ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}
"#;

fn build(dir: &Path, name: &str, more: &[&str]) -> PathBuf {
    let source = concat!(env!("CARGO_MANIFEST_DIR"), "/src/clock/mod.rs");
    let (main, program) = (dir.join("main.rs"), dir.join(name));
    std::fs::write(&main, format!("#[path = {source:?}] mod clock;{MAIN}")).unwrap();
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let mut rustc = Command::new(rustc);
    rustc.args(["--edition", "2024", "-o"]);
    let built = rustc.args([&program, &main]).args(more).status();
    assert!(built.unwrap().success());
    program
}

/// `ms` is now on the clock of this process, to the time that a program takes.
fn is_of_the_host(ms: u128) -> bool {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    ms.abs_diff(now.as_millis()) < MINUTE_MS
}

// Property: a build without the feature has the time of the host, whatever a file tells; a test build has the told time,
// standing or running, and that of the host with no file. In each, an hour ago is an hour before now. Source of truth:
// the clock of this process.
#[test]
fn only_a_test_build_is_told_the_time() {
    let dir = format!("clock-{}", std::process::id());
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("time");
    let release = build(&dir, "release", &[]);
    let test = build(&dir, "test", &["--cfg", "feature=\"test-clock\""]);
    let now = |program: &Path, told: Option<&str>| -> u128 {
        let mut run = Command::new(program);
        run.env_remove("BB_TEST_CLOCK");
        if let Some(told) = told {
            std::fs::write(&file, told).unwrap();
            run.env("BB_TEST_CLOCK", &file);
        }
        let printed = String::from_utf8(run.output().unwrap().stdout).unwrap();
        let ms: Vec<u128> = printed.lines().map(|l| l.parse().unwrap()).collect();
        assert!((ms[1] + HOUR_MS).abs_diff(ms[0]) < MINUTE_MS, "{ms:?}");
        ms[0]
    };
    let at = format!("at {TOLD_MS}\n");
    let behind = format!("behind {}\n", 24 * HOUR_MS);
    for told in [None, Some(at.as_str()), Some(&behind), Some("no time")] {
        assert!(is_of_the_host(now(&release, told)), "{told:?}");
    }
    assert!(is_of_the_host(now(&test, None)));
    assert_eq!(now(&test, Some(&at)), TOLD_MS);
    assert!(is_of_the_host(now(&test, Some(&behind)) + 24 * HOUR_MS));
    std::fs::remove_dir_all(&dir).unwrap();
}
