//! deploy/staging/install and a run on the staging stack (docs/EXIT.md, "Runs": the run's build replaces the soak
//! for the time of the run). Each test runs the real script on a staging folder of its own under CARGO_TARGET_TMPDIR,
//! with the run folders of the 65-minute runs in it, and the commit of a build folder that the test made (never HEAD,
//! which can move while the test runs); a test that starts a stack starts a real Compose project of its own, never
//! bigbrotr-staging.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_store::testkit::fresh_name;

use super::{Removed, root, staging_kb, until};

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
        "deploy/staging/install: runs as root: migrate would run as uid 0; run it as the user that owns the checkout\n"
    );
    assert_eq!(names(&dir), Vec::<String>::new());
}

/// The build folder of the commit `sha` that install makes in the staging folder `dir`, and nothing else: a compose
/// file that is not there ends install at its first Compose command, after it made the folder, before any image,
/// builder or container.
fn build_folder_of(dir: &Path, sha: &str) -> PathBuf {
    let out = install_command(&root(), dir, &[sha])
        .env("COMPOSE_FILE", dir.join("none.yaml"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("docker compose config"),
        "{}",
        stderr(&out)
    );
    let build = dir.join(sha);
    assert!(
        build.join(".done").exists(),
        "install made the build folder"
    );
    build
}

// Property: the build folder that install makes keeps the file rules for the secret files of migrate: each
// config/dev-secrets/ch_<user> is a regular file of mode 0600 owned by the uid that runs install, and the stack of the
// folder (its compose.yaml, compose.override.yaml and .env, as Compose reads them) runs migrate as that uid and gid.
// Source of truth: the file rules of docs/spec/security.md#secrets, the owner of /proc/self (the uid and gid of this
// process, which install inherits), USERS of the user step, and the stack as Compose resolves it.
#[test]
fn install_gives_migrate_its_secret_files() {
    use bigbrotr_store::migrations::users::USERS;
    use std::os::unix::fs::MetadataExt;
    let (_folder, dir, _) = staging("secrets");
    let build = build_folder_of(&dir, &head(&root()));

    let me = std::fs::metadata("/proc/self").unwrap();
    for user in USERS {
        let file = build.join(format!("config/dev-secrets/ch_{user}"));
        let meta =
            std::fs::symlink_metadata(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        assert!(
            meta.file_type().is_file(),
            "{}: not a regular file",
            file.display()
        );
        assert_eq!(meta.mode() & 0o7777, 0o600, "{}: the mode", file.display());
        assert_eq!(meta.uid(), me.uid(), "{}: the owner", file.display());
    }
    let out = Command::new("docker")
        .args(["compose", "config", "--format", "json"])
        .current_dir(&build)
        .env_remove("COMPOSE_FILE")
        .env_remove("COMPOSE_PROJECT_NAME")
        .env_remove("BIGBROTR_UID")
        .env_remove("BIGBROTR_GID")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        doc["services"]["migrate"]["user"],
        format!("{}:{}", me.uid(), me.gid()),
        "migrate runs as the owner of its secret files"
    );
    // The .env names both, so the default of compose.yaml (1000, the owner on the development VM) plays no part.
    let env = std::fs::read_to_string(build.join(".env")).unwrap();
    for line in [
        format!("BIGBROTR_UID={}", me.uid()),
        format!("BIGBROTR_GID={}", me.gid()),
    ] {
        assert!(env.lines().any(|l| l == line), ".env has no line {line}");
    }
}

/// A container and an image of a test, removed when the test ends, also when it fails.
struct Built {
    container: String,
    image: String,
}

impl Drop for Built {
    fn drop(&mut self) {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        docker(&dir, &["rm", "--force", &self.container]);
        docker(&dir, &["image", "rm", "--force", &self.image]);
    }
}

// Property: the image that the stack of an install folder builds (its compose.yaml, compose.override.yaml and .env as
// install writes them) has the label org.opencontainers.image.revision equal to the installed commit, and a container
// of it shows the label where the start of a run reads it (docker inspect, .Config.Labels). The build argument that
// the Dockerfile of the folder declares holds the same commit, so the binary names it (docs/spec/collect.md#user-agent;
// image::image_names_its_commit reads the binary of a real build). The build uses a Dockerfile of the test, with that
// ARG line, in place of the folder's and a tag of the test's project in place of bigbrotr-staging/bigbrotr:<SHA>, so
// no image of the staging stack is built or tagged here. Source of truth: RUN_COMMIT of docs/spec/code.md#acceptance,
// the label of the release image (ci.yml, docs/spec/code.md#artefacts), the commit that install was given (git
// rev-parse), and the labels that Docker reports.
#[test]
fn install_labels_the_image_with_its_commit() {
    let (_folder, dir, project) = staging("label");
    let sha = head(&root());
    let build = build_folder_of(&dir, &sha);
    let dockerfile = std::fs::read_to_string(build.join("Dockerfile")).unwrap();
    let args: Vec<&str> = dockerfile
        .lines()
        .filter_map(|l| l.strip_prefix("ARG "))
        .collect();
    let [arg] = args[..] else {
        panic!("one build argument, the commit: {args:?}")
    };
    std::fs::write(
        build.join("Dockerfile"),
        format!("FROM busybox:1.37\nARG {arg}\nLABEL test.argument=${arg}\n"),
    )
    .unwrap();
    let built = Built {
        container: format!("{project}-label"),
        image: format!("{project}/bigbrotr:label"),
    };
    let tag = dir.join("tag.yaml");
    std::fs::write(
        &tag,
        format!("services: {{collect: {{image: \"{}\"}}}}\n", built.image),
    )
    .unwrap();
    let out = Command::new("docker")
        .args(["compose", "-p", &project, "build", "collect"])
        .current_dir(&build)
        .env(
            "COMPOSE_FILE",
            format!("compose.yaml:compose.override.yaml:{}", tag.display()),
        )
        .env_remove("COMPOSE_PROJECT_NAME")
        .env_remove("BIGBROTR_STAGING_SHA")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let create = docker(
        &build,
        &["create", "--name", &built.container, &built.image, "true"],
    );
    assert!(create.status.success(), "{}", stderr(&create));
    for name in ["org.opencontainers.image.revision", "test.argument"] {
        let label = docker(
            &build,
            &[
                "inspect",
                "-f",
                &format!("{{{{index .Config.Labels \"{name}\"}}}}"),
                &built.container,
            ],
        );
        assert_eq!(
            String::from_utf8_lossy(&label.stdout).trim(),
            sha,
            "{name}: {}",
            stderr(&label)
        );
    }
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
        project: project.clone(),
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
    let _cleanup = Cleanup {
        dir: new.clone(),
        project: project.clone(),
    };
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

// Property: install builds the commit it is given, not the HEAD of its repository when it runs. HEAD moves to a second
// commit after the test read the first; install of the first exits 0, `current` names the test's build folder of the
// first, its project runs, install makes no folder of the second, and no container of the project bigbrotr-staging
// has a folder of this test. The repository is a scratch one with the real script, so the test can move its HEAD; its
// second commit has no compose.yaml, so even an install of HEAD there starts no stack. Source of truth: the SHA
// argument of deploy/staging/install, git rev-parse of the scratch repository, and the Compose labels that Docker
// reports (#1959: a commit between the two reads of HEAD started the real staging stack from a test folder).
#[test]
fn install_builds_the_given_commit_when_head_moves() {
    let (_folder, dir, project) = staging("head");
    let (repo, stage) = (dir.join("repo"), dir.join("staging"));
    std::fs::create_dir_all(repo.join("deploy/staging")).unwrap();
    std::fs::copy(
        root().join("deploy/staging/install"),
        repo.join("deploy/staging/install"),
    )
    .unwrap();
    let commit = |message: &str| {
        let out = git(
            &repo,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                message,
            ],
        );
        assert!(out.status.success(), "{}", stderr(&out));
    };
    assert!(git(&repo, &["init", "-q"]).status.success());
    assert!(git(&repo, &["add", "deploy"]).status.success());
    commit("first");
    let sha = head(&repo);
    let service =
        "{probe: {image: 'busybox:1.37', entrypoint: [sleep, '86400'], stop_signal: SIGKILL}}";
    build(&stage.join(&sha), &project, service);
    let _cleanup = Cleanup {
        dir: stage.join(&sha),
        project: project.clone(),
    };
    commit("second");
    let moved = head(&repo);
    assert_ne!(moved, sha, "HEAD moved");

    let out = install(&repo, &stage, &sha);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_link(stage.join("current")).unwrap(),
        PathBuf::from(&sha)
    );
    assert_eq!(running(&dir, &project), "probe");
    assert!(!stage.join(&moved).exists(), "a folder of the moved HEAD");
    let staging_dirs = docker(
        &dir,
        &[
            "ps",
            "--all",
            "--filter",
            "label=com.docker.compose.project=bigbrotr-staging",
            "--format",
            "{{.Label \"com.docker.compose.project.working_dir\"}}",
        ],
    );
    assert!(staging_dirs.status.success(), "{}", stderr(&staging_dirs));
    let staging_dirs = String::from_utf8_lossy(&staging_dirs.stdout).into_owned();
    assert!(
        !staging_dirs.lines().any(|d| Path::new(d).starts_with(&dir)),
        "bigbrotr-staging runs from a folder of this test: {staging_dirs}"
    );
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

/// Removes the stack, the builder and the image of a build test, also when the test fails.
struct Cleanup {
    dir: PathBuf,
    project: String,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let image = format!("{}/probe:1", self.project);
        docker(
            &self.dir,
            &["compose", "down", "--volumes", "--remove-orphans"],
        );
        docker(&self.dir, &["buildx", "rm", "--force", &self.project]);
        docker(&self.dir, &["image", "rm", "--force", &image]);
    }
}

/// A build folder of project `project` whose service probe builds `{project}/probe:1` with the step `run`, on the
/// cores `cpuset`; `other` adds a service with no build.
fn build_folder(dir: &Path, project: &str, run: &str, cpuset: &str, other: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(".done"), "").unwrap();
    std::fs::write(
        dir.join("compose.yaml"),
        format!(
            "name: {project}\nservices:\n  probe:\n    build: {{context: ., dockerfile_inline: \"FROM busybox:1.37\\n\
             RUN {run}\"}}\n    image: {project}/probe:1\n    cpuset: \"{cpuset}\"\n    entrypoint: [sleep, \"86400\"]\n    \
             stop_signal: SIGKILL\n{other}"
        ),
    )
    .unwrap();
}

// Property: install builds the image of a stack in a BuildKit builder of the project's name whose container has the one
// cpuset of the stack's services and STAGING_KB as its memory and swap limit, so each build step sees only those cores;
// the builder is stopped before the stack starts. Services with two cpusets: exit 1 with one line, no builder, no
// `current`. A build that fails: exit 1, no `current`; the next install builds again and switches. The same build again
// with its image present makes no builder. Source of truth: docs/spec/code.md#ci ("Staging and the measurement jobs get
// separate cores"), the cores of docs/spec/deploy.md#staging, STAGING_KB of tools/longrun (the host-budget row of
// DECISIONS.md), and the kernel's Cpus_allowed_list of a build step. The cores here are "0", which every host has.
#[test]
fn install_builds_on_the_staging_cores() {
    let (_folder, dir, project) = staging("build");
    let sha = head(&root());
    let build = dir.join(&sha);
    let _cleanup = Cleanup {
        dir: build.clone(),
        project: project.clone(),
    };
    let builder = |dir: &Path| {
        docker(dir, &["buildx", "inspect", &project])
            .status
            .success()
    };

    let other = "  other: {image: 'busybox:1.37', cpuset: \"1\"}\n";
    build_folder(&build, &project, "true", "0", other);
    let out = install(&root(), &dir, &sha);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(
        err.contains("do not share one cpuset") && err.lines().count() == 1,
        "{err}"
    );
    assert!(!builder(&dir), "two cpusets: no builder");
    assert!(!dir.join("current").exists(), "two cpusets: no current");

    build_folder(&build, &project, "false", "0", "");
    let out = install(&root(), &dir, &sha);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("docker compose build"),
        "{}",
        stderr(&out)
    );
    assert!(!dir.join("current").exists(), "a failed build: no current");

    build_folder(
        &build,
        &project,
        "grep Cpus_allowed_list /proc/self/status > /cpus",
        "0",
        "",
    );
    let out = install(&root(), &dir, &sha);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_link(dir.join("current")).unwrap(),
        PathBuf::from(&sha)
    );
    let cpus = docker(
        &dir,
        &[
            "run",
            "--rm",
            "--entrypoint",
            "cat",
            &format!("{project}/probe:1"),
            "/cpus",
        ],
    );
    assert_eq!(
        String::from_utf8_lossy(&cpus.stdout),
        "Cpus_allowed_list:\t0\n",
        "{}",
        stderr(&cpus)
    );
    let limits = docker(
        &dir,
        &[
            "inspect",
            &format!("buildx_buildkit_{project}0"),
            "--format",
            "{{.HostConfig.CpusetCpus}} {{.HostConfig.Memory}} {{.HostConfig.MemorySwap}} {{.State.Running}}",
        ],
    );
    let bytes = staging_kb() * 1024;
    assert_eq!(
        String::from_utf8_lossy(&limits.stdout).trim(),
        format!("0 {bytes} {bytes} false"),
        "{}",
        stderr(&limits)
    );
    // The builder stopped before the stack started: its end is not after the start of the stack's container.
    let stopped = docker(
        &dir,
        &[
            "inspect",
            &format!("buildx_buildkit_{project}0"),
            "--format",
            "{{.State.FinishedAt}}",
        ],
    );
    let started = docker(
        &dir,
        &[
            "inspect",
            &format!("{project}-probe-1"),
            "--format",
            "{{.State.StartedAt}}",
        ],
    );
    let (stopped, started) = (
        String::from_utf8_lossy(&stopped.stdout).into_owned(),
        String::from_utf8_lossy(&started.stdout).into_owned(),
    );
    assert!(
        instant(&stopped) <= instant(&started),
        "builder stopped {stopped}, stack started {started}"
    );

    assert!(docker(&dir, &["buildx", "rm", &project]).status.success());
    let out = install(&root(), &dir, &sha);
    assert!(
        out.status.success(),
        "the same build again: {}",
        stderr(&out)
    );
    assert!(!builder(&dir), "the image is there: no builder");
}

/// An RFC 3339 time of the Docker daemon (UTC, `Z`, 0 to 9 digits of fraction) as a pair that sorts in time order.
fn instant(time: &str) -> (String, u32) {
    let time = time.trim().trim_end_matches('Z');
    let (secs, frac) = time.split_once('.').unwrap_or((time, ""));
    let nanos = format!("{frac:0<9}").parse().unwrap();
    (secs.to_owned(), nanos)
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

/// Writes the folder of the new build.
type NewBuild<'a> = &'a dyn Fn(&Path);

// Property: an install that fails leaves the old stack running and `current` on it. A refusal that needs no change of
// the running stack (a compose file that does not parse, services with two cpusets) comes before the old stack stops.
// A failure after the stop (a build step that fails, a published port that another process holds) starts the old
// build again when its migrations are those of the new one, so its volumes are still there; the builder is stopped.
// With other migrations the volumes are gone (`down -v`), the old build does not start again, and the RUN_START of a
// run that is over is gone too. Old and new are one Compose project, as on staging. Source of truth:
// docs/spec/deploy.md#staging (the stack runs the build of `current`), the finding lines of #941 (a failed install
// left staging with no stack) and docs/EXIT.md "Runs" (the check counts only the rows since RUN_START).
#[test]
fn install_failure_keeps_the_old_stack() {
    let (_folder, dir, project) = staging("keep");
    let sha = head(&root());
    let new_dir = dir.join(&sha);
    // A name of the commit that is not the folder of the new build: the same migrations.
    let old = dir.join(&sha[..12]);
    let _cleanup = Cleanup {
        dir: old.clone(),
        project: project.clone(),
    };
    let keep =
        "{keep: {image: 'busybox:1.37', entrypoint: [sleep, '86400'], stop_signal: SIGKILL}}";
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = format!(
        "    ports: [\"127.0.0.1:{}:80\"]\n",
        port.local_addr().unwrap().port()
    );
    // (case, the new build folder, the words of the error, refused before the down)
    let cases: [(&str, NewBuild, &str, bool); 4] = [
        (
            "a compose file that does not parse",
            &|d| {
                std::fs::create_dir_all(d).unwrap();
                std::fs::write(d.join(".done"), "").unwrap();
                std::fs::write(d.join("compose.yaml"), "services: [\n").unwrap();
            },
            "docker compose config",
            true,
        ),
        (
            "two cpusets",
            &|d| {
                let other = "  other: {image: 'busybox:1.37', cpuset: \"1\"}\n";
                build_folder(d, &project, "true", "0", other);
            },
            "do not share one cpuset",
            true,
        ),
        (
            "a build step that fails",
            &|d| build_folder(d, &project, "false", "0", ""),
            "docker compose build",
            false,
        ),
        (
            "a published port that another process holds",
            &|d| build_folder(d, &project, "true", "0", &taken),
            "docker compose up",
            false,
        ),
    ];
    for (case, new, want, before) in cases {
        build(&old, &project, keep);
        std::os::unix::fs::symlink(&sha[..12], dir.join("current")).unwrap();
        let up = docker(&old, &["compose", "up", "-d", "--wait"]);
        assert!(up.status.success(), "{case}: {}", stderr(&up));
        new(&new_dir);
        let out = install(&root(), &dir, &sha);
        assert_eq!(out.status.code(), Some(1), "{case}: {}", stderr(&out));
        let err = stderr(&out);
        assert!(err.contains(want), "{case}: {err}");
        if before {
            // Refused before the down: nothing to start again.
            assert!(!err.contains("again"), "{case}: {err}");
        } else {
            assert!(err.ends_with("runs again\n"), "{case}: {err}");
            let limits = docker(
                &dir,
                &[
                    "inspect",
                    &format!("buildx_buildkit_{project}0"),
                    "--format",
                    "{{.State.Running}}",
                ],
            );
            assert_eq!(
                String::from_utf8_lossy(&limits.stdout).trim(),
                "false",
                "{case}: the builder"
            );
        }
        assert_eq!(running(&dir, &project), "keep", "{case}");
        assert_eq!(
            std::fs::read_link(dir.join("current")).unwrap(),
            PathBuf::from(&sha[..12]),
            "{case}"
        );
        std::fs::remove_file(dir.join("current")).unwrap();
        std::fs::remove_dir_all(&new_dir).unwrap();
    }

    // Other migrations: the old folder is no commit, so its volumes are dropped and it does not start again; the
    // RUN_START of a run that is over goes before the drop, also when the start fails after it.
    let run = dir.join("run-v0.2");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("RUN_START"), (now_ms() - 4_000_000).to_string()).unwrap();
    let other = dir.join("old");
    let _cleanup_other = Cleanup {
        dir: other.clone(),
        project: project.clone(),
    };
    build(&other, &project, keep);
    std::os::unix::fs::symlink("old", dir.join("current")).unwrap();
    let up = docker(&other, &["compose", "up", "-d", "--wait"]);
    assert!(up.status.success(), "{}", stderr(&up));
    // The image of the new build is there from the last case: no build, `up` fails on the port.
    build_folder(&new_dir, &project, "true", "0", &taken);
    let out = install(&root(), &dir, &sha);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(!stderr(&out).contains("again"), "{}", stderr(&out));
    assert_eq!(running(&dir, &project), "", "other migrations");
    assert!(
        !run.join("RUN_START").exists(),
        "other migrations: RUN_START"
    );
    drop(port);
}

/// Whether the marker file of a fresh test is in the volume of the stack of `dir`.
fn marked(dir: &Path) -> bool {
    let out = docker(
        dir,
        &["compose", "exec", "-T", "keep", "test", "-e", "/data/mark"],
    );
    assert!(matches!(out.status.code(), Some(0 | 1)), "{}", stderr(&out));
    out.status.success()
}

// Property: install --fresh starts the stack on empty volumes: after it the file that the old stack wrote into its
// named volume is gone, for another build with the same migrations (which install alone starts on the kept volumes),
// for the same SHA (which install alone leaves as it is) and with no `current`, and every RUN_START goes, because the
// rows of that run are gone. A build that fails drops nothing: the old build runs again on its volume. A start that
// fails after the drop (a published port that another process holds) starts no old build on the empty volume, and
// RUN_START is gone. Hostile words (an unknown option, the option after the SHA, the option twice, two SHAs) exit 1
// with one line that gives the usage and touch nothing; a run that holds the stack refuses --fresh before anything is
// dropped. Source of truth: docker
// compose exec in the running container (the file in the volume), docs/spec/deploy.md#staging (the data stays when the
// schema is the same) and docs/EXIT.md "Runs" (a run holds the stack; its check counts only the rows since RUN_START).
#[test]
fn install_fresh_starts_on_empty_engines() {
    let (_folder, dir, project) = staging("fresh");
    let sha = head(&root());
    let short = &sha[..12];
    // A name of the commit that is not the folder of the new build: the same migrations.
    let (old, new) = (dir.join(short), dir.join(&sha));
    let _cleanup = Cleanup {
        dir: new.clone(),
        project: project.clone(),
    };
    let keep = "{keep: {image: 'busybox:1.37', entrypoint: [sleep, '86400'], stop_signal: SIGKILL, \
                volumes: ['data:/data']}}\nvolumes: {data: {}}";
    let run = dir.join("run-v0.2");
    std::fs::create_dir_all(&run).unwrap();
    let over = (now_ms() - 4_000_000).to_string();
    // The old build runs and has written its file; a run is over.
    let start_old = || {
        build(&old, &project, keep);
        std::os::unix::fs::symlink(short, dir.join("current")).unwrap();
        let up = docker(&old, &["compose", "up", "-d", "--wait"]);
        assert!(up.status.success(), "{}", stderr(&up));
        let mark = docker(
            &old,
            &["compose", "exec", "-T", "keep", "touch", "/data/mark"],
        );
        assert!(mark.status.success(), "{}", stderr(&mark));
        std::fs::write(run.join("RUN_START"), &over).unwrap();
    };
    start_old();
    build(&new, &project, keep);

    let before = names(&dir);
    for args in [
        vec!["--frsh", sha.as_str()],
        vec![sha.as_str(), "--fresh"],
        vec!["--fresh", "--fresh", sha.as_str()],
        vec!["--fresh", sha.as_str(), short],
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
        assert!(marked(&old), "{args:?}: the file in the volume");
    }

    // A run that holds the stack: refused before the down.
    std::fs::write(run.join("RUN_START"), now_ms().to_string()).unwrap();
    let out = install_command(&root(), &dir, &["--fresh", &sha])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("a run started"), "{}", stderr(&out));
    assert!(
        marked(&old),
        "a run holds the stack: the file in the volume"
    );
    std::fs::write(run.join("RUN_START"), &over).unwrap();

    // --fresh with another build whose build step fails: the volumes go only after a build, so the old build runs again
    // on its volume, and its run stays.
    build_folder(&new, &project, "false", "0", "");
    let out = install_command(&root(), &dir, &["--fresh", &sha])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains(&format!("{short} runs again")),
        "{}",
        stderr(&out)
    );
    assert!(
        marked(&old),
        "--fresh, a failed build: the file in the volume"
    );
    assert!(
        run.join("RUN_START").exists(),
        "--fresh, a failed build: RUN_START"
    );

    // --fresh with another build whose start fails after the drop: the old build has no data left, so it does not
    // start again, and RUN_START is gone with the rows of its run.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = format!(
        "    ports: [\"127.0.0.1:{}:80\"]\n",
        port.local_addr().unwrap().port()
    );
    build_folder(&new, &project, "true", "0", &taken);
    let out = install_command(&root(), &dir, &["--fresh", &sha])
        .output()
        .unwrap();
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("docker compose up") && !err.contains("again"),
        "{err}"
    );
    assert!(
        !run.join("RUN_START").exists(),
        "--fresh, a failed start: RUN_START"
    );
    assert_eq!(running(&dir, &project), "", "--fresh, a failed start");
    drop(port);
    std::fs::remove_file(dir.join("current")).unwrap();
    start_old();
    build(&new, &project, keep);

    // Without --fresh, another build with the same migrations keeps the volume.
    let out = install(&root(), &dir, &sha);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(marked(&new), "the same migrations: the volume stays");
    assert!(!old.exists() && !run.join("RUN_START").exists());
    // Without --fresh, the same SHA changes nothing.
    std::fs::write(run.join("RUN_START"), &over).unwrap();
    let out = install(&root(), &dir, &sha);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(marked(&new), "the same SHA: the volume stays");
    assert!(
        run.join("RUN_START").exists(),
        "the same SHA: RUN_START stays"
    );

    // --fresh with the same SHA: empty volume, no RUN_START, the build folder stays.
    let out = install_command(&root(), &dir, &["--fresh", &sha])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        !marked(&new),
        "--fresh, the same SHA: the file in the volume"
    );
    assert!(
        !run.join("RUN_START").exists(),
        "--fresh, the same SHA: RUN_START"
    );
    assert!(new.join(".done").exists());
    assert_eq!(running(&dir, &project), "keep");

    // --fresh with another build of the same migrations: empty volume, the old folder gone.
    std::fs::remove_file(dir.join("current")).unwrap();
    start_old();
    let out = install_command(&root(), &dir, &["--fresh", &sha])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        !marked(&new),
        "--fresh, another build: the file in the volume"
    );
    assert!(!old.exists() && !run.join("RUN_START").exists());
    assert_eq!(
        std::fs::read_link(dir.join("current")).unwrap(),
        PathBuf::from(&sha)
    );

    // --fresh with no `current` (no old build to take down): the volume of the project and RUN_START go all the same.
    std::fs::remove_file(dir.join("current")).unwrap();
    let mark = docker(
        &new,
        &["compose", "exec", "-T", "keep", "touch", "/data/mark"],
    );
    assert!(mark.status.success(), "{}", stderr(&mark));
    std::fs::write(run.join("RUN_START"), &over).unwrap();
    let out = install_command(&root(), &dir, &["--fresh", &sha])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!marked(&new), "--fresh, no current: the file in the volume");
    assert!(
        !run.join("RUN_START").exists(),
        "--fresh, no current: RUN_START"
    );
}
