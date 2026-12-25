//! deploy/staging/install and a run on the staging stack (docs/EXIT.md, "Runs": the run's build replaces the soak
//! for the time of the run). Each test runs the real script on a staging folder of its own under CARGO_TARGET_TMPDIR,
//! with the run folders of the 65-minute runs in it, and the commit of a build folder that the test made (never HEAD,
//! which can move while the test runs); a test that starts a stack starts a real Compose project of its own, never
//! bigbrotr-staging.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_store::testkit::fresh_name;

use super::generated::{BASE, BIN};
use super::stack::{PINNED, VERSION, edge_subnet, release_files, text};
use super::{Removed, read, root, until};

/// A new, empty staging folder, removed when the first value goes; its name is also a Compose project name of its own
/// (t_UNIXSECONDS_RANDOM). Bind the first value before the guards of the stacks in the folder, so it goes after them.
fn staging(test: &str) -> (Removed, PathBuf, String) {
    let name = fresh_name();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("staging")
        .join(test)
        .join(&name);
    std::fs::create_dir_all(&dir).unwrap();
    (Removed(dir.clone()), dir, name)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

/// deploy/staging/install of the repository `repo`, with the staging folder `staging`, for the commit `sha`. A test
/// passes the SHA of its build folder, never HEAD: install reads HEAD again, and a commit in the worktree between the
/// two reads makes it build the real folder of the new HEAD, whose .env names the project bigbrotr-staging (#1959).
fn install(repo: &Path, staging: &Path, sha: &str) -> Output {
    install_command(repo, staging, &[sha]).output().unwrap()
}

/// deploy/staging/install of the repository `repo` with the words `args` (an option and the SHA of a build folder).
fn install_command(repo: &Path, staging: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(repo.join("deploy/staging/install"));
    c.args(args)
        .env("STAGING", staging)
        .env_remove("RUN_LOG")
        .env_remove("COMPOSE_PROJECT_NAME")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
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

/// The commit of HEAD in the repository `repo`. A test reads it once and passes it to install.
fn head(repo: &Path) -> String {
    let out = git(repo, &["rev-parse", "HEAD^{commit}"]);
    assert!(out.status.success(), "{}", stderr(&out));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// `git <args>` in `repo`, with no repository from the caller's environment (a hook of git sets GIT_DIR).
fn git(repo: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(repo)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap()
}

// Property: while RUN_START is under 65 minutes (3,900 s) old, in the future, or not a Unix time in ms (empty, half
// written, words, more digits than a time), install exits 1 with one line that names RUN_START, and touches nothing:
// no build folder, no `current`, RUN_START and the oracle folder as they were. Source of truth: docs/EXIT.md "Runs"
// (the run's build holds the stack for the time of the run; the run is 65 min, docs/EXIT.md#v0.1 row 1).
#[test]
fn install_refuses_during_a_run() {
    let sha = head(&root());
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
    // The run folders of v0.1-collect.sh and v0.2-run.sh: a run of either holds the stack.
    for folder in ["run65m", "run-v0.2"] {
        for (value, want) in &young {
            let (_folder, dir, _) = staging("refuse");
            let run = dir.join(folder);
            std::fs::create_dir_all(run.join("oracle")).unwrap();
            std::fs::write(run.join("RUN_START"), value).unwrap();
            let out = install(&root(), &dir, &sha);
            assert_eq!(
                out.status.code(),
                Some(1),
                "{folder} RUN_START {value:?}: {}",
                stderr(&out)
            );
            let err = stderr(&out);
            assert!(
                err.contains(want)
                    && err.contains(&format!("{folder}/RUN_START"))
                    && err.lines().count() == 1,
                "{folder} RUN_START {value:?}: {err}"
            );
            assert_eq!(
                names(&dir),
                [".install.lock", folder],
                "{folder} RUN_START {value:?}"
            );
            assert_eq!(
                &std::fs::read_to_string(run.join("RUN_START")).unwrap(),
                value
            );
            assert_eq!(names(&run), ["RUN_START", "oracle"]);
        }
    }
}

// Property: a v0.2 run that started while an earlier v0.1 run is over still holds the stack: install reads every run
// folder, not only the first, so a stale RUN_START of 4,000 s beside a young one refuses, names the young one and
// touches neither. Source of truth: docs/EXIT.md "Runs" (the run's build holds the stack for the time of the run).
#[test]
fn install_refuses_while_a_second_run_holds() {
    let (_folder, dir, _) = staging("second");
    let sha = head(&root());
    let now = now_ms();
    for (folder, start) in [("run65m", now - 4_000_000), ("run-v0.2", now - 60_000)] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
        std::fs::write(dir.join(folder).join("RUN_START"), start.to_string()).unwrap();
    }
    let out = install(&root(), &dir, &sha);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("run-v0.2/RUN_START"),
        "{}",
        stderr(&out)
    );
    assert_eq!(names(&dir), [".install.lock", "run-v0.2", "run65m"]);
    assert_eq!(names(&dir.join("run65m")), ["RUN_START"]);
}

// Property: a second install while one holds $STAGING/.install.lock exits 1 with one line and touches nothing.
// Source of truth: the lock rule of deploy/staging/install (two installs at once would remove each other's folder).
#[test]
fn install_one_at_a_time() {
    let (_folder, dir, _) = staging("lock");
    let out = Command::new("sh")
        .args([
            "-c",
            r#"exec 8> "$1/.install.lock" && flock -n 8 && STAGING=$1 "$2" "$3""#,
            "sh",
        ])
        .arg(&dir)
        .arg(root().join("deploy/staging/install"))
        .arg(head(&root()))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("another install"), "{}", stderr(&out));
    assert_eq!(names(&dir), [".install.lock"]);
}

// Property: install run by root (uid 0) exits 1 with a line that names root and the user to run it as, and touches
// nothing: no lock file, no build folder. As root it would write BIGBROTR_UID=0 into .env, so migrate would run as
// root. The script runs as root in a container of its own (busybox, no network), on the staging folder of the test.
// Source of truth: the uid of the container's user, root by the image, and the folder as the test made it.
#[test]
fn install_refuses_root() {
    let (_folder, dir, _) = staging("root");
    let script = root().join("deploy/staging/install");
    let out = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--quiet",
            "--network",
            "none",
            "--user",
            "0:0",
        ])
        .arg("--volume")
        .arg(format!(
            "{}:/repo/deploy/staging/install:ro",
            script.display()
        ))
        .arg("--volume")
        .arg(format!("{}:/staging", dir.display()))
        .args(["--env", "STAGING=/staging", "busybox:1.37"])
        .args(["/repo/deploy/staging/install", &head(&root())])
        .output()
        .unwrap();
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert_eq!(
        err,
        "deploy/staging/install: runs as root: the stack would run as uid 0; run it as the user that owns the checkout\n"
    );
    assert_eq!(names(&dir), Vec::<String>::new());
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
// new build, the folder of the old build is gone, and every old RUN_START (v0.1 and v0.2) is removed, so the check of
// a run fails and cannot count the rows of two builds; the oracle folder stays. Source of truth: docs/EXIT.md "Runs"
// (a run counts the rows of one build since RUN_START) and docs/spec/deploy.md#staging (a new build replaces the old one).
#[test]
fn install_switch_ends_the_run() {
    let (_folder, dir, project) = staging("switch");
    let sha = head(&root());
    // The new build: one container of an engine image of compose.yaml that waits, so `up -d --wait` returns.
    let service =
        "{probe: {image: 'postgres:18', entrypoint: [sleep, infinity], stop_signal: SIGKILL}}";
    build(&dir.join(&sha), &project, service);
    // Down with every volume, also the anonymous one of the VOLUME of the image, when the test ends or fails.
    let _cleanup = Cleanup {
        dir: dir.join(&sha),
    };
    let (run, run2) = (dir.join("run65m"), dir.join("run-v0.2"));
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
            std::fs::create_dir_all(&run2).unwrap();
            if !v.is_empty() {
                std::fs::write(run.join("RUN_START"), v).unwrap();
                std::fs::write(run2.join("RUN_START"), v).unwrap();
            }
        }
        let out = install(&root(), &dir, &sha);
        assert!(out.status.success(), "{case}: {}", stderr(&out));
        assert_eq!(
            std::fs::read_link(dir.join("current")).unwrap(),
            PathBuf::from(&sha),
            "{case}"
        );
        assert!(!dir.join("old").exists(), "{case}: the old build folder");
        assert!(!run.join("RUN_START").exists(), "{case}: RUN_START");
        assert!(
            !run2.join("RUN_START").exists(),
            "{case}: RUN_START of v0.2"
        );
        if run_start.is_some() {
            assert_eq!(names(&run), ["oracle"], "{case}");
        }
        // The old build has no container: no file of its logs, not even an empty one.
        let logs = dir.join("logs");
        assert!(
            !logs.exists() || names(&logs).is_empty(),
            "{case}: {:?}",
            names(&logs)
        );
        std::fs::remove_file(dir.join("current")).unwrap();
    }
}

/// The lines of each file of `$STAGING/logs` in the staging folder `dir`, by name, as gzip gives them back.
fn kept_logs(dir: &Path) -> Vec<(String, String)> {
    let logs = dir.join("logs");
    names(&logs)
        .into_iter()
        .map(|name| {
            let out = Command::new("gzip")
                .arg("-dc")
                .arg(logs.join(&name))
                .output()
                .unwrap();
            assert!(out.status.success(), "{name}: {}", stderr(&out));
            (name, String::from_utf8(out.stdout).unwrap())
        })
        .collect()
}

// Property: before a down removes the containers of a stack, install stops it and keeps their log lines with their
// times in $STAGING/logs/<UTC time>-<SHA of that stack>.log.gz, the lines of the stop included: at a switch the lines
// of the old build, at --fresh of the same SHA the lines of the running build; a file older than 7 days goes, one of
// 6 days stays. When the folder refuses the file (mode 0500), install exits 1 with no down: the old stack runs again
// and `current` names it. (No container, no file: install_switch_ends_the_run.) Sources of truth: the line that each
// service writes at its start (`docker compose logs` shows it before the install) and the line that it writes when
// SIGTERM stops it, docker ps of the project, and the times of the files that the test sets.
#[test]
fn install_keeps_the_logs_of_the_old_stack() {
    let (_folder, dir, project) = staging("logs");
    let sha = head(&root());
    let (old, new) = (dir.join("old"), dir.join(&sha));
    let _cleanup = Cleanup { dir: new.clone() };
    // A line at the start, one more at the stop (SIGTERM, which `docker compose stop` sends).
    let talk = |line: &str| {
        format!(
            "{{talk: {{image: 'busybox:1.37', entrypoint: [sh, -c, 'trap \"echo {line}-stop; exit 0\" TERM; \
             echo {line}; sleep 86400 & wait'], stop_signal: SIGTERM}}}}"
        )
    };
    // A stack that runs and has written its line: the logs of Compose show it.
    let start = |folder: &Path, line: &str| {
        let up = docker(folder, &["compose", "up", "-d", "--wait"]);
        assert!(up.status.success(), "{}", stderr(&up));
        until(line, || {
            let logs = docker(folder, &["compose", "logs", "--no-color", "talk"]);
            String::from_utf8_lossy(&logs.stdout).contains(line)
        });
    };
    build(&old, &project, &talk("bb-old-line"));
    build(&new, &project, &talk("bb-new-line"));
    std::os::unix::fs::symlink("old", dir.join("current")).unwrap();
    start(&old, "bb-old-line");

    // The folder refuses the file: no down, the stopped stack starts again.
    let logs = dir.join("logs");
    std::fs::create_dir(&logs).unwrap();
    let mode = |m: u32| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(m)).unwrap();
    };
    mode(0o500);
    let out = install(&root(), &dir, &sha);
    mode(0o700);
    // The shell names the cause in a line of its own before it.
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    let last = err.lines().last().unwrap_or("");
    assert!(
        last.contains("were not kept") && last.ends_with("; old runs again"),
        "{err}"
    );
    assert_eq!(running(&dir, &project), "talk", "the old stack runs again");
    assert_eq!(
        std::fs::read_link(dir.join("current")).unwrap(),
        PathBuf::from("old")
    );
    assert_eq!(names(&logs), Vec::<String>::new());

    // Two files of earlier installs: of 8 days and of 6 days.
    let aged = |name: &str, days: u64| {
        let path = logs.join(name);
        let plain = path.with_extension("");
        std::fs::write(&plain, "an earlier line\n").unwrap();
        let gzip = Command::new("gzip").arg(&plain).output().unwrap();
        assert!(gzip.status.success(), "{}", stderr(&gzip));
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        let at = SystemTime::now() - std::time::Duration::from_secs(days * 86_400);
        file.set_modified(at).unwrap();
    };
    aged("20261201T000000Z-gone.log.gz", 8);
    aged("20261203T000000Z-kept.log.gz", 6);

    let out = install(&root(), &dir, &sha);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(running(&dir, &project), "talk");
    let kept = kept_logs(&dir);
    let files: Vec<&str> = kept.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(files.contains(&"20261203T000000Z-kept.log.gz"), "{files:?}");
    let (_, text) = kept
        .iter()
        .find(|(name, _)| name.ends_with("Z-old.log.gz"))
        .unwrap_or_else(|| panic!("no file of the old stack: {files:?}"));
    let line = text
        .lines()
        .find(|l| l.contains("bb-old-line"))
        .unwrap_or_else(|| panic!("no line of the old stack: {text}"));
    // `talk-1  | 2026-12-21T20:43:00.123456789Z bb-old-line`: the container and the time of the line.
    let (container, rest) = line.split_once(" | ").unwrap();
    assert_eq!(container.trim(), "talk-1", "{line}");
    let time = rest.split(' ').next().unwrap();
    assert!(time.ends_with('Z') && time.contains('T'), "{line}");
    // The old stack stopped twice (the refused install, then this one): its last stop line is in the file too.
    assert!(
        text.contains("bb-old-line-stop"),
        "no line of the stop: {text}"
    );

    // --fresh of the same SHA: the running build goes, its lines stay. First the folder refuses the file: no down,
    // the stopped build (the one that ran) starts again.
    start(&new, "bb-new-line");
    let fresh = || {
        install_command(&root(), &dir, &["--fresh", &sha])
            .output()
            .unwrap()
    };
    mode(0o500);
    let out = fresh();
    mode(0o700);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    let last = err.lines().last().unwrap_or("");
    assert!(
        last.contains("were not kept") && last.ends_with(&format!("; {sha} runs again")),
        "{err}"
    );
    assert_eq!(running(&dir, &project), "talk", "the build runs again");
    assert_eq!(kept_logs(&dir).len(), 2, "{:?}", names(&logs));
    let out = fresh();
    assert!(out.status.success(), "{}", stderr(&out));
    let kept = kept_logs(&dir);
    let ours: Vec<&(String, String)> = kept
        .iter()
        .filter(|(name, _)| name.ends_with(&format!("-{sha}.log.gz")))
        .collect();
    assert_eq!(ours.len(), 1, "{kept:?}");
    for line in ["bb-new-line", "bb-new-line-stop"] {
        assert!(ours[0].1.contains(line), "no {line}: {}", ours[0].1);
    }
}

/// `docker <args>` in `dir`, with no project name from the caller's environment.
fn docker(dir: &Path, args: &[&str]) -> Output {
    Command::new("docker")
        .args(args)
        .env_remove("COMPOSE_PROJECT_NAME")
        .current_dir(dir)
        .output()
        .unwrap()
}

/// Removes the stack of a test, also when the test fails.
struct Cleanup {
    dir: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        docker(
            &self.dir,
            &["compose", "down", "--volumes", "--remove-orphans"],
        );
    }
}

/// The services of `project` whose container runs.
fn running(dir: &Path, project: &str) -> String {
    let out = docker(
        dir,
        &[
            "ps",
            "--filter",
            &format!("label=com.docker.compose.project={project}"),
            "--filter",
            "status=running",
            "--format",
            "{{.Label \"com.docker.compose.service\"}}",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A service that waits, and leaves what the test writes in the folder `data` beside the build folders, as the uid of
/// the test: that of the engines of an installation.
fn keep(more: &str) -> String {
    let own = std::fs::metadata(root()).unwrap();
    format!(
        "{{keep: {{image: 'busybox:1.37', entrypoint: [sleep, '86400'], stop_signal: SIGKILL, user: '{}:{}', \
         volumes: ['../data:/data'], {more}}}}}",
        own.uid(),
        own.gid()
    )
}

/// The key that publishes a port that `port` holds, so no container with it starts.
fn taken(port: &std::net::TcpListener) -> String {
    let port = port.local_addr().unwrap().port();
    format!("ports: ['127.0.0.1:{port}:80']")
}

// Property: an install that fails leaves the old stack running on its data and `current` on it. A compose file that
// does not parse and a commit with no image are refused before the old stack stops. After a start that fails (a
// published port that another process holds) the old build starts again. When migrate says that another build made the
// database, its words are printed, the data and the RUN_START of a run that is over go, and the new build starts on
// empty engines; when that start fails too, the old build does not start again: it has no data. Any other end of
// migrate with the same exit code drops nothing. Old and new are one Compose project, as on staging. Source of truth:
// docs/spec/deploy.md#staging (the stack runs the build of `current`; the data goes when the schema changed) and
// #upgrade (the words of migrate), and docs/EXIT.md "Runs" (the check counts only the rows since RUN_START).
#[test]
fn install_failure_keeps_the_old_stack() {
    let (_folder, dir, project) = staging("keep");
    let sha = head(&root());
    let (old, new) = (dir.join("old"), dir.join(&sha));
    let _cleanup = Cleanup { dir: old.clone() };
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let run = dir.join("run-v0.2");
    std::fs::create_dir_all(&run).unwrap();
    // A migrate that finds the mark of the test in the data, says `why` and ends with exit code 2.
    let migrate = |why: &str, more: &str| {
        let own = std::fs::metadata(root()).unwrap();
        let say = format!("test ! -e /data/mark || {{ echo \"{why}\" >&2; exit 2; }}");
        let depends = "depends_on: {migrate: {condition: service_completed_successfully}}";
        let service = keep(&format!("{depends}, {more}"));
        format!(
            "{}, migrate: {{image: 'busybox:1.37', entrypoint: [sh, -c, '{say}'], user: '{}:{}', \
             volumes: ['../data:/data']}}}}",
            service.strip_suffix('}').unwrap(),
            own.uid(),
            own.gid()
        )
    };
    let words = "0001_record.sql: another build made this database: stop the installation, delete the folder \
                 BIGBROTR_DATA (./data by default) and start again";
    let no_image = "f".repeat(12);
    // (case, the services of the new build, the words of the error, the old stack was stopped, runs again)
    let cases = [
        (
            "a compose file that does not parse",
            "[",
            "docker compose config",
            false,
            true,
        ),
        (
            "a port that another process holds",
            &keep(&taken(&port)),
            "docker compose up",
            true,
            true,
        ),
        (
            "a migrate that fails",
            &migrate("a secret file is missing", ""),
            "docker compose up",
            true,
            true,
        ),
        (
            "another schema, and a port",
            &migrate(words, &taken(&port)),
            "docker compose up",
            true,
            false,
        ),
    ];
    for (case, services, want, stopped, again) in cases {
        build(&old, &project, &keep(""));
        std::os::unix::fs::symlink("old", dir.join("current")).unwrap();
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("data/mark"), "").unwrap();
        std::fs::write(run.join("RUN_START"), (now_ms() - 4_000_000).to_string()).unwrap();
        let up = docker(&old, &["compose", "up", "-d", "--wait"]);
        assert!(up.status.success(), "{case}: {}", stderr(&up));
        build(&new, &project, services);
        let out = install(&root(), &dir, &sha);
        let err = stderr(&out);
        assert_eq!(out.status.code(), Some(1), "{case}: {err}");
        assert!(err.contains(want), "{case}: {err}");
        assert_eq!(
            err.ends_with("old runs again\n"),
            stopped && again,
            "{case}: {err}"
        );
        assert_eq!(
            running(&dir, &project),
            if again { "keep" } else { "" },
            "{case}"
        );
        assert_eq!(dir.join("data/mark").exists(), again, "{case}: the data");
        assert_eq!(run.join("RUN_START").exists(), again, "{case}: RUN_START");
        assert_eq!(err.contains(words), !again, "{case}: {err}");
        assert_eq!(
            std::fs::read_link(dir.join("current")).unwrap(),
            PathBuf::from("old"),
            "{case}"
        );
        std::fs::remove_file(dir.join("current")).unwrap();
    }
    drop(port);

    // The same schema change on a host where the new build starts: it runs on empty engines.
    std::fs::write(dir.join("data/mark"), "").unwrap();
    build(&new, &project, &migrate(words, ""));
    let out = install(&root(), &dir, &sha);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains(words), "{}", stderr(&out));
    assert_eq!(running(&dir, &project), "keep");
    assert!(!dir.join("data/mark").exists());

    // A commit that no image is of: refused with the name of the image, the stack runs.
    std::fs::remove_file(new.join(".done")).unwrap();
    let mut refused = install_command(&root(), &dir, &[&sha]);
    let out = refused
        .env("IMAGE", format!("127.0.0.1:1/{no_image}"))
        .output()
        .unwrap();
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains(&format!("no image 127.0.0.1:1/{no_image}:dev-{sha}")),
        "{err}"
    );
    assert_eq!(running(&dir, &project), "keep");
}

// Property: install --fresh starts the stack on empty engines: after it the file that the old stack left in the data
// folder is gone, for another build (which install alone starts on the kept data) and for the same SHA (which install
// alone leaves as it is), and every RUN_START goes, because the rows of that run are gone. A start that fails after the
// drop starts no old build on the empty folder, and the data that it set aside goes with the next install that ends
// well. Hostile words (an unknown option, the option after the SHA, the option
// twice, two SHAs) exit 1 with one line that gives the usage and touch nothing; a run that holds the stack refuses
// --fresh before anything is dropped. Source of truth: the file in the data folder, docs/spec/deploy.md#staging (the
// data stays when the schema is the same) and docs/EXIT.md "Runs" (a run holds the stack; its check counts only the
// rows since RUN_START).
#[test]
fn install_fresh_starts_on_empty_engines() {
    let (_folder, dir, project) = staging("fresh");
    let sha = head(&root());
    let (old, new) = (dir.join("old"), dir.join(&sha));
    let _cleanup = Cleanup { dir: new.clone() };
    let (run, mark) = (dir.join("run-v0.2/RUN_START"), dir.join("data/mark"));
    std::fs::create_dir_all(dir.join("run-v0.2")).unwrap();
    let over = (now_ms() - 4_000_000).to_string();
    let used = || {
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(&mark, "").unwrap();
        std::fs::write(&run, &over).unwrap();
    };
    // The old build runs and has written its file; a run is over.
    let start_old = || {
        used();
        build(&old, &project, &keep(""));
        let _ = std::fs::remove_file(dir.join("current"));
        std::os::unix::fs::symlink("old", dir.join("current")).unwrap();
        let up = docker(&old, &["compose", "up", "-d", "--wait"]);
        assert!(up.status.success(), "{}", stderr(&up));
    };
    let fresh = || {
        let out = install_command(&root(), &dir, &["--fresh", &sha]).output();
        out.unwrap()
    };
    // The folders of dropped data that wait for the sweep.
    let aside = || {
        names(&dir)
            .iter()
            .filter(|n| n.starts_with("gone-"))
            .count()
    };
    start_old();
    build(&new, &project, &keep(""));

    let before = names(&dir);
    for args in [
        vec!["--frsh", sha.as_str()],
        vec![sha.as_str(), "--fresh"],
        vec!["--fresh", "--fresh", sha.as_str()],
        vec!["--fresh", sha.as_str(), "old"],
    ] {
        let out = install_command(&root(), &dir, &args).output().unwrap();
        let err = stderr(&out);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {err}");
        assert!(
            err.contains("usage: deploy/staging/install [--fresh] [SHA]")
                && err.lines().count() == 1,
            "{args:?}: {err}"
        );
        assert_eq!(names(&dir), before, "{args:?}");
        assert!(mark.exists(), "{args:?}: the data");
    }

    // A run that holds the stack: refused before the down.
    std::fs::write(&run, now_ms().to_string()).unwrap();
    let out = fresh();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("a run started"), "{}", stderr(&out));
    assert!(mark.exists(), "a run holds the stack: the data");
    std::fs::write(&run, &over).unwrap();

    // The start fails after the drop: the old build has no data left, so it does not start again.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    build(&new, &project, &keep(&taken(&port)));
    let out = fresh();
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("docker compose up") && !err.contains("again"),
        "{err}"
    );
    assert!(!run.exists() && !mark.exists(), "a failed start");
    assert_eq!(running(&dir, &project), "", "a failed start");
    assert_eq!(aside(), 1, "a failed start: the data is set aside");
    drop(port);
    build(&new, &project, &keep(""));

    // Without --fresh another build keeps the data, and the same SHA changes nothing.
    start_old();
    let out = install(&root(), &dir, &sha);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(mark.exists(), "another build: the data stays");
    assert!(!old.exists() && !run.exists());
    assert_eq!(aside(), 0, "what the failed install left goes");
    std::fs::write(&run, &over).unwrap();
    let out = install(&root(), &dir, &sha);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(mark.exists() && run.exists(), "the same SHA");

    // --fresh with the same SHA, with another build, and with no `current`: empty engines, no RUN_START.
    for case in ["the same SHA", "another build", "no current"] {
        match case {
            "another build" => start_old(),
            "no current" => {
                used();
                std::fs::remove_file(dir.join("current")).unwrap();
            }
            _ => used(),
        }
        let out = fresh();
        assert!(out.status.success(), "{case}: {}", stderr(&out));
        assert!(!mark.exists() && !run.exists(), "{case}");
        assert!(new.join(".done").exists() && !old.exists(), "{case}");
        assert_eq!(aside(), 0, "{case}: the old data goes");
        assert_eq!(running(&dir, &project), "keep", "{case}");
        assert_eq!(
            std::fs::read_link(dir.join("current")).unwrap(),
            PathBuf::from(&sha),
            "{case}"
        );
    }
}

/// The containers, networks and images of the staging project `name` and of its restore drill, removed when it goes.
struct Project(String);

impl Drop for Project {
    fn drop(&mut self) {
        let at = Path::new("/");
        for project in [format!("{}-restore", self.0), self.0.clone()] {
            docker(at, &["compose", "-p", &project, "down", "--volumes"]);
        }
        let of = format!("{}/bigbrotr", self.0);
        let images = docker(
            at,
            &["image", "ls", &of, "--format", "{{.Repository}}:{{.Tag}}"],
        );
        for image in String::from_utf8_lossy(&images.stdout).lines() {
            docker(at, &["image", "rm", image]);
        }
    }
}

/// `text` with each pair replaced; every first part has to be there.
fn changed(mut text: String, pairs: &[(&str, &str)]) -> String {
    for (from, to) in pairs {
        assert!(text.contains(from), "no {from}");
        text = text.replace(from, to);
    }
    text
}

/// A repository with the staging scripts for a project of the test: its name, a free port, the first two cores, health
/// checks each second; the census is healthy at once, because its first round can take 5 minutes. Two commits, each
/// with the seed list `seeds`, and the image `dev-<commit>` of each: the binary of this build and the release Compose
/// file, with the images of the test host in place of the pinned ones.
fn staging_repo(at: &Path, project: &str, seeds: &str) -> [String; 2] {
    let of = format!("{project}/bigbrotr");
    let names = [
        ("bigbrotr-staging", project),
        ("ghcr.io/bigbrotr/bigbrotr", of.as_str()),
    ];
    let quick = "healthcheck: {interval: 1s, timeout: 10s, retries: 90}";
    let role = |name: &str, check: &str| {
        let line = format!("  {name}: *role\n");
        (line, format!("  {name}: {{<<: *role, {check}}}\n"))
    };
    let [collect, maintain, serve] = ["collect", "maintain", "serve"].map(|name| role(name, quick));
    let census = role(
        "census",
        "healthcheck: {test: [CMD, \"true\"], interval: 1s, start_period: 1s}",
    );
    let staging = at.join("deploy/staging");
    std::fs::create_dir_all(&staging).unwrap();
    // The ports and the networks of the host are for the real staging stack.
    let (edge, edge_of_drill) = (edge_subnet(), edge_subnet());
    let install = [
        ("HTTP_PORT=27070", "HTTP_PORT=0"),
        ("172.31.254.0/28", edge.as_str()),
    ];
    let drill = [("172.31.253.0/28", edge_of_drill.as_str())];
    for (name, own) in [("install", &install[..]), ("restore-drill", &drill)] {
        let file = staging.join(name);
        std::fs::copy(root().join("deploy/staging").join(name), &file).unwrap();
        std::fs::write(
            &file,
            changed(
                read(&format!("deploy/staging/{name}")),
                &[&names[..], own].concat(),
            ),
        )
        .unwrap();
    }
    let engine = format!("clickhouse: {{{quick}, ");
    let added = changed(
        read("deploy/staging/compose.override.yaml"),
        &[
            names[0],
            ("cpuset: \"24-27\"", "cpuset: \"0-1\""),
            ("127.0.0.1:28123:8123", "127.0.0.1::8123"),
            ("clickhouse: {", &engine),
            (&collect.0, &collect.1),
            (&maintain.0, &maintain.1),
            (&serve.0, &serve.1),
            (&census.0, &census.1),
        ],
    );
    std::fs::write(staging.join("compose.override.yaml"), added).unwrap();
    std::fs::create_dir_all(at.join("config")).unwrap();
    std::fs::write(at.join("config/seeds.txt"), seeds).unwrap();

    let image = at.join("image");
    std::fs::create_dir_all(&image).unwrap();
    text(&release_files(&image, PINNED, VERSION), "release-files");
    let compose = std::fs::read_to_string(image.join("compose.yaml")).unwrap();
    let compose: Vec<String> = compose
        .replace(PINNED, &format!("{of}:runtime"))
        .lines()
        .map(|l| match l.trim_start().strip_prefix("image: ") {
            Some(i) if i.starts_with("clickhouse/") => {
                "    image: clickhouse/clickhouse-server:26.8".into()
            }
            Some(i) if i.starts_with("postgres:") => format!("    image: {BASE}"),
            _ => l.to_owned(),
        })
        .collect();
    std::fs::write(image.join("compose.yaml"), compose.join("\n") + "\n").unwrap();
    // No link: the build folder can be on another file system.
    std::fs::copy(env!("CARGO_BIN_EXE_bigbrotr"), image.join("bigbrotr")).unwrap();
    std::fs::write(
        image.join("Dockerfile"),
        format!(
            "FROM {BASE}\nCOPY bigbrotr {BIN}\nCOPY compose.yaml /usr/share/bigbrotr/compose.yaml\n\
             STOPSIGNAL SIGTERM\nENTRYPOINT [\"{BIN}\"]\n"
        ),
    )
    .unwrap();
    text(
        &docker(
            &image,
            &["build", "-q", "-t", &format!("{of}:runtime"), "."],
        ),
        "build",
    );

    text(&git(at, &["init", "-q"]), "git init");
    text(&git(at, &["add", "deploy", "config"]), "git add");
    ["one", "two"].map(|message| {
        let commit = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
        ];
        let commit = [
            &commit[..],
            &["-q", "--allow-empty", "--no-verify", "-m", message],
        ]
        .concat();
        text(&git(at, &commit), "git commit");
        let sha = head(at);
        let tag = format!("{of}:dev-{sha}");
        text(
            &docker(at, &["tag", &format!("{of}:runtime"), &tag]),
            "docker tag",
        );
        sha
    })
}

/// The staging folder of one test: `staging_repo`, and the calls that its tests make on the installed build.
struct Staging {
    dir: PathBuf,
    name: String,
    repo: PathBuf,
    /// On another file system than the folder of the test, one that every Linux host lets a user write to.
    backup: PathBuf,
    /// The commits of the repository.
    commits: [String; 2],
    _project: Project,
    _removed: [Removed; 3],
}

impl Staging {
    fn new(test: &str) -> Staging {
        let (folder, dir, name) = staging(test);
        let repo = dir.with_file_name(format!("{name}_repo"));
        let backup = Path::new("/dev/shm").join(&name);
        let removed = [folder, Removed(repo.clone()), Removed(backup.clone())];
        let _project = Project(name.clone());
        let seeds = "# date: 2026-12-14\n# network_rate: 3000000\n# relays_per_event: 9.69\n\
                     wss://seed1.example.net  # 0.178 1\n";
        Staging {
            commits: staging_repo(&repo, &name, seeds),
            dir,
            name,
            repo,
            backup,
            _project,
            _removed: removed,
        }
    }

    /// `deploy/staging/install SHA`, which has to end well with every service up and healthy. Its stderr.
    fn install(&self, sha: &str) -> String {
        let mut run = install_command(&self.repo, &self.dir, &[sha]);
        let out = run.env("BACKUP", &self.backup).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        self.healthy();
        assert_eq!(
            std::fs::read_link(self.current()).unwrap(),
            PathBuf::from(sha)
        );
        stderr(&out)
    }

    fn current(&self) -> PathBuf {
        self.dir.join("current")
    }

    fn compose(&self, args: &[&str]) -> String {
        text(
            &docker(&self.current(), &[&["compose"], args].concat()),
            "compose",
        )
    }

    /// `./bigbrotr ARGS` of the installed build, which prints a document.
    fn document(&self, args: &[&str]) -> serde_json::Value {
        let mut run = Command::new("./bigbrotr");
        let out = run.args(args).current_dir(self.current()).output().unwrap();
        serde_json::from_str(&text(&out, args[0])).unwrap()
    }

    fn healthy(&self) {
        let ps = self.compose(&["ps", "--format", "{{.Service}} {{.Health}}"]);
        let mut ps: Vec<&str> = ps.lines().collect();
        ps.sort_unstable();
        let services = [
            "census",
            "clickhouse",
            "collect",
            "maintain",
            "postgres",
            "serve",
        ];
        let mut want = services.map(|s| format!("{s} healthy")).to_vec();
        want.push("reader ".to_owned()); // it runs, with no check of its own
        want.sort_unstable();
        assert_eq!(ps, want);
    }

    fn sql(&self, sql: &str) -> String {
        let psql = [
            "exec",
            "-T",
            "--interactive=false",
            "postgres",
            "psql",
            "-U",
            "bigbrotr",
            "-Atc",
        ];
        self.compose(&[&psql[..], &[sql]].concat())
            .trim()
            .to_owned()
    }
}

// Property: install makes the installation of a user from the image of a commit, and the stack is healthy: memory is
// the need of `config check` x 1.25 in whole GB, every published port is of 127.0.0.1, every container has the cores of
// staging; a backup folder beside the data is refused before anything starts. The drill restores the backup of maintain
// into a second project, where `doctor` exits 0, and leaves nothing of it, and the stack stays healthy. Sources of
// truth: `config check --json` of the written file, `docker compose config`, docs/spec/deploy.md#staging and #restore.
#[test]
fn install_runs_each_build_as_a_user_does() {
    let at = Staging::new("user");
    let sha = &at.commits[0];
    let out = install(&at.repo, &at.dir, sha);
    assert!(
        stderr(&out).contains("is on the file system of the data"),
        "{}",
        stderr(&out)
    );
    assert!(!out.status.success() && running(&at.dir, &at.name).is_empty());

    at.install(sha);
    let check = at.document(&["config", "check", "--json"]);
    let need = check["collect"]["need_bytes"].as_u64().unwrap();
    let toml: toml::Table = std::fs::read_to_string(at.current().join("bigbrotr.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let gb = (need * 5).div_ceil(4_000_000_000);
    assert_eq!(
        toml["resources"]["memory"].as_str(),
        Some(format!("{gb}GB").as_str())
    );
    assert_eq!(toml["resources"]["bandwidth"].as_str(), Some("20MB/s"));
    assert_eq!(toml["resources"]["cores"].as_integer(), Some(2));
    let doc: serde_json::Value =
        serde_json::from_str(&at.compose(&["config", "--format", "json"])).unwrap();
    assert_eq!(doc["name"], at.name.as_str());
    for (service, set) in doc["services"].as_object().unwrap() {
        assert_eq!(set["cpuset"], "0-1", "{service}");
        for port in set["ports"].as_array().into_iter().flatten() {
            assert_eq!(port["host_ip"], "127.0.0.1", "{service}");
        }
    }

    until("a backup", || {
        let list = at.document(&["backup", "list", "--json"]);
        !list["items"].as_array().unwrap().is_empty()
    });
    let mut drill = Command::new(at.repo.join("deploy/staging/restore-drill"));
    let out = drill.env("STAGING", &at.dir).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{said}{}", stderr(&out));
    assert!(
        said.ends_with("is restored, and doctor exits 0\n"),
        "{said}"
    );
    assert!(!at.dir.join("restore").exists());
    assert_eq!(running(&at.dir, &format!("{}-restore", at.name)), "");
    at.healthy();
}

// Property: the next build runs on the data and with the passwords of the one before, whose folder goes. A build that
// finds the database of another schema prints the words of migrate and starts on empty engines. Sources of truth: a mark
// that the test makes in the database, docs/spec/deploy.md#staging and #upgrade.
#[test]
fn install_keeps_the_data_of_the_same_schema() {
    let at = Staging::new("schema");
    let [one, two] = &at.commits;
    let secret = || std::fs::read_to_string(at.current().join("secrets/pg_bigbrotr")).unwrap();
    let mark = "SELECT obj_description('schema_migrations'::regclass)";
    at.install(one);
    let password = secret();
    at.sql("COMMENT ON TABLE schema_migrations IS 'mark'");
    at.install(two);
    assert!(!at.dir.join(one).exists());
    assert_eq!(at.sql(mark), "mark");
    assert_eq!(secret(), password);

    at.sql("UPDATE schema_migrations SET sha256 = repeat('0', 64)");
    let said = at.install(one);
    assert!(said.contains("another build made this database"), "{said}");
    assert_eq!(at.sql(mark), "");
}

/// Property: an installation takes the next release by the commands of docs/spec/deploy.md#upgrade, with its record, a
/// backup from before it and the old `compose.yaml`.
#[test]
fn upgrade() {
    super::moves::upgrade();
}

/// Property: with the backups and the kept identity key of a host that is gone, the commands of
/// docs/spec/deploy.md#restore make the installation again: the same events, key and `bigbrotr.toml`. It makes no backup
/// before a person says that the old host is gone: the first daily backup comes with the first ticks of maintain, is
/// refused, and `status` says that the backup is off and how to go on; `backup run --take-over` ends that.
#[test]
fn restore_on_another_host() {
    super::moves::restore_on_another_host();
}
