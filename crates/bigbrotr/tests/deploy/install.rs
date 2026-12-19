//! deploy/staging/install and a run on the staging stack (docs/EXIT.md, "Runs": the run's build replaces the soak
//! for the time of the run). Each test runs the real script on a staging folder of its own under CARGO_TARGET_TMPDIR,
//! with the run folders of the 65-minute runs in it; the switch test starts a real Compose project of its own, never
//! bigbrotr-staging.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{root, staging_kb};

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
    // The run folders of v0.1-collect.sh and v0.2-run.sh: a run of either holds the stack.
    for folder in ["run65m", "run-v0.2"] {
        for (value, want) in &young {
            let (dir, _) = staging("refuse");
            let run = dir.join(folder);
            std::fs::create_dir_all(run.join("oracle")).unwrap();
            std::fs::write(run.join("RUN_START"), value).unwrap();
            let out = install(&dir);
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
    let (dir, _) = staging("second");
    let now = now_ms();
    for (folder, start) in [("run65m", now - 4_000_000), ("run-v0.2", now - 60_000)] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
        std::fs::write(dir.join(folder).join("RUN_START"), start.to_string()).unwrap();
    }
    let out = install(&dir);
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

/// The build folder of HEAD that install makes in the staging folder `dir`, and nothing else: a compose file that is
/// not there ends install at its first Compose command, after it made the folder, before any image, builder or
/// container.
fn build_folder_of_head(dir: &Path) -> PathBuf {
    let out = Command::new(root().join("deploy/staging/install"))
        .arg("HEAD")
        .env("STAGING", dir)
        .env("COMPOSE_FILE", dir.join("none.yaml"))
        .env_remove("RUN_LOG")
        .env_remove("COMPOSE_PROJECT_NAME")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("docker compose config"),
        "{}",
        stderr(&out)
    );
    let build = dir.join(head());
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
    let (dir, _) = staging("secrets");
    let build = build_folder_of_head(&dir);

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

// Property: the image that the stack of an install folder builds (its compose.yaml and compose.override.yaml as install
// puts them) has the label org.opencontainers.image.revision, the commit BIGBROTR_STAGING_SHA that also tags it, and a
// container of it shows the label where the start of a run reads it (docker inspect, .Config.Labels); the .env of the
// folder names the commit that install built. The build uses a one-line Dockerfile in place of the folder's, and a
// commit of its own in place of the one of .env, so no image of the staging stack is built or tagged here. Source of
// truth: RUN_COMMIT of docs/spec/code.md#acceptance, the label of the release image (ci.yml, docs/spec/code.md#artefacts),
// and the labels that Docker reports.
#[test]
fn install_labels_the_image_with_its_commit() {
    let (dir, project) = staging("label");
    let build = build_folder_of_head(&dir);
    let env = std::fs::read_to_string(build.join(".env")).unwrap();
    let line = format!("BIGBROTR_STAGING_SHA={}", head());
    assert!(env.lines().any(|l| l == line), ".env has no line {line}");

    std::fs::write(build.join("Dockerfile"), "FROM busybox:1.37\n").unwrap();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sha = format!("{:024x}{:016x}", nanos, std::process::id());
    let built = Built {
        container: format!("{project}-label"),
        image: format!("bigbrotr-staging/bigbrotr:{sha}"),
    };
    let out = Command::new("docker")
        .args(["compose", "-p", &project, "build", "collect"])
        .current_dir(&build)
        .env("BIGBROTR_STAGING_SHA", &sha)
        .env_remove("COMPOSE_FILE")
        .env_remove("COMPOSE_PROJECT_NAME")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let create = docker(
        &build,
        &["create", "--name", &built.container, &built.image, "true"],
    );
    assert!(create.status.success(), "{}", stderr(&create));
    let label = docker(
        &build,
        &[
            "inspect",
            "-f",
            "{{index .Config.Labels \"org.opencontainers.image.revision\"}}",
            &built.container,
        ],
    );
    assert_eq!(
        String::from_utf8_lossy(&label.stdout).trim(),
        sha,
        "{}",
        stderr(&label)
    );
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
    let (dir, project) = staging("switch");
    let sha = head();
    // The new build: one container of an engine image of compose.yaml that waits, so `up -d --wait` returns.
    let service =
        "{probe: {image: 'postgres:18', entrypoint: [sleep, infinity], stop_signal: SIGKILL}}";
    build(&dir.join(&sha), &project, service);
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
        let out = install(&dir);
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
        docker(&self.dir, &["compose", "down", "--remove-orphans"]);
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
    let (dir, project) = staging("build");
    let sha = head();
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
    let out = install(&dir);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(
        err.contains("do not share one cpuset") && err.lines().count() == 1,
        "{err}"
    );
    assert!(!builder(&dir), "two cpusets: no builder");
    assert!(!dir.join("current").exists(), "two cpusets: no current");

    build_folder(&build, &project, "false", "0", "");
    let out = install(&dir);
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
    let out = install(&dir);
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
    let out = install(&dir);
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
// With other migrations the volumes are gone (`down -v`) and the old build does not start again. Old and new are one
// Compose project, as on staging. Source of truth: docs/spec/deploy.md#staging (the stack runs the build of
// `current`) and the finding lines of #941 (a failed install left staging with no stack).
#[test]
fn install_failure_keeps_the_old_stack() {
    let (dir, project) = staging("keep");
    let sha = head();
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
        let out = install(&dir);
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

    // Other migrations: the old folder is no commit, so its volumes are dropped and it does not start again.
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
    let out = install(&dir);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(!stderr(&out).contains("again"), "{}", stderr(&out));
    assert_eq!(running(&dir, &project), "", "other migrations");
    drop(port);
}
