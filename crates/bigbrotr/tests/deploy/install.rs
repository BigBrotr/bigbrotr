//! deploy/staging/install and a run on the staging stack (docs/EXIT.md, "Runs": the run's build replaces the soak
//! for the time of the run). Each test runs the real script on a staging folder of its own under CARGO_TARGET_TMPDIR,
//! with the run folder of tests/acceptance/v0.1-collect.sh in it; the switch test starts a real Compose project of
//! its own, never bigbrotr-staging.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use super::root;

/// A new, empty staging folder; its name is also a Compose project name of its own (t_UNIXSECONDS_RANDOM).
fn staging(test: &str) -> (PathBuf, String) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let name = format!(
        "t_{}_{}{}",
        now.as_secs(),
        std::process::id(),
        now.subsec_nanos()
    );
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("staging")
        .join(test)
        .join(&name);
    std::fs::create_dir_all(&dir).unwrap();
    (dir, name)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

fn install(staging: &Path) -> Output {
    Command::new(root().join("deploy/staging/install"))
        .arg("HEAD")
        .env("STAGING", staging)
        .env_remove("RUN_LOG")
        .env_remove("COMPOSE_PROJECT_NAME")
        .output()
        .unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The names in a folder, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

fn head() -> String {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD^{commit}"])
        .current_dir(root())
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

// Property: while RUN_START is under 65 minutes (3,900 s) old, in the future, or not a Unix time in ms (empty, half
// written, words, more digits than a time), install exits 1 with one line that names RUN_START, and touches nothing:
// no build folder, no `current`, RUN_START and the oracle folder as they were. Source of truth: docs/EXIT.md "Runs"
// (the run's build holds the stack for the time of the run; the run is 65 min, docs/EXIT.md#v0.1 row 1).
#[test]
fn install_refuses_during_a_run() {
    let now = now_ms();
    let young = [
        (now.to_string(), "a run started"),
        ((now - 3_000_000).to_string(), "a run started"),
        ((now + 3_600_000).to_string(), "a run started"),
        (String::new(), "not a Unix time"),
        ("17972521".to_owned() + "\n17972521", "not a Unix time"),
        ("abc".to_owned(), "not a Unix time"),
        ("0".to_owned() + &now.to_string(), "not a Unix time"),
        ("-1797252117008".to_owned(), "not a Unix time"),
        ("1797252117008x".to_owned(), "not a Unix time"),
        ("9".repeat(30), "not a Unix time"),
    ];
    for (value, want) in young {
        let (dir, _) = staging("refuse");
        let run = dir.join("run65m");
        std::fs::create_dir_all(run.join("oracle")).unwrap();
        std::fs::write(run.join("RUN_START"), &value).unwrap();
        let out = install(&dir);
        assert_eq!(
            out.status.code(),
            Some(1),
            "RUN_START {value:?}: {}",
            stderr(&out)
        );
        let err = stderr(&out);
        assert!(
            err.contains(want) && err.contains("RUN_START") && err.lines().count() == 1,
            "RUN_START {value:?}: {err}"
        );
        assert_eq!(
            names(&dir),
            [".install.lock", "run65m"],
            "RUN_START {value:?}"
        );
        assert_eq!(
            std::fs::read_to_string(run.join("RUN_START")).unwrap(),
            value
        );
        assert_eq!(names(&run), ["RUN_START", "oracle"]);
    }
}

// Property: a second install while one holds $STAGING/.install.lock exits 1 with one line and touches nothing.
// Source of truth: the lock rule of deploy/staging/install (two installs at once would remove each other's folder).
#[test]
fn install_one_at_a_time() {
    let (dir, _) = staging("lock");
    let out = Command::new("sh")
        .args([
            "-c",
            r#"exec 8> "$1/.install.lock" && flock -n 8 && STAGING=$1 "$2" HEAD"#,
            "sh",
        ])
        .arg(&dir)
        .arg(root().join("deploy/staging/install"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("another install"), "{}", stderr(&out));
    assert_eq!(names(&dir), [".install.lock"]);
}

/// A build folder that install takes as done: its compose.yaml runs project `project` with `services`.
fn build(dir: &Path, project: &str, services: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(".done"), "").unwrap();
    std::fs::write(
        dir.join("compose.yaml"),
        format!("name: {project}\nservices: {services}\n"),
    )
    .unwrap();
}

// Property: with no run (no run folder; a run folder with no RUN_START, as the start mode leaves it before its first
// write) or with a run that is over (RUN_START 4,000 s old), install switches the build: exit 0, `current` names the
// new build, the folder of the old build is gone, and the old RUN_START is removed, so the check of that run fails
// and cannot count the rows of two builds; the oracle folder stays. Source of truth: docs/EXIT.md "Runs" (a run counts
// the rows of one build since RUN_START) and docs/spec/deploy.md#staging (a new build replaces the old one).
#[test]
fn install_switch_ends_the_run() {
    let (dir, project) = staging("switch");
    let sha = head();
    // The new build: one container of an engine image of compose.yaml that waits, so `up -d --wait` returns.
    let service =
        "{probe: {image: 'postgres:18', entrypoint: [sleep, infinity], stop_signal: SIGKILL}}";
    build(&dir.join(&sha), &project, service);
    let run = dir.join("run65m");
    let start = (now_ms() - 4_000_000).to_string();
    let cases: [(&str, Option<&str>); 3] = [
        ("no run folder", None),
        ("a run folder, no RUN_START", Some("")),
        ("a run that is over", Some(&start)),
    ];
    for (case, run_start) in cases {
        build(&dir.join("old"), &format!("{project}_old"), "{}");
        std::os::unix::fs::symlink("old", dir.join("current")).unwrap();
        if let Some(v) = run_start {
            std::fs::create_dir_all(run.join("oracle")).unwrap();
            if !v.is_empty() {
                std::fs::write(run.join("RUN_START"), v).unwrap();
            }
        }
        let out = install(&dir);
        assert!(out.status.success(), "{case}: {}", stderr(&out));
        assert_eq!(
            std::fs::read_link(dir.join("current")).unwrap(),
            PathBuf::from(&sha),
            "{case}"
        );
        assert!(!dir.join("old").exists(), "{case}: the old build folder");
        assert!(!run.join("RUN_START").exists(), "{case}: RUN_START");
        if run_start.is_some() {
            assert_eq!(names(&run), ["oracle"], "{case}");
        }
        std::fs::remove_file(dir.join("current")).unwrap();
    }
    let down = Command::new("docker")
        .args(["compose", "down", "--remove-orphans"])
        .env_remove("COMPOSE_PROJECT_NAME")
        .current_dir(dir.join(&sha))
        .output()
        .unwrap();
    assert!(down.status.success(), "{}", stderr(&down));
}
