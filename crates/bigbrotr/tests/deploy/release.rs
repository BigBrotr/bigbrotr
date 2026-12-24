//! The release tests and their guard (docs/spec/code.md#release-build-tests). A release test needs the release image
//! or the release binary, so it never runs in the full gate: it has the release reason on its ignore attribute, builds
//! nothing, and reads what the `release-build` job of ci.yml built from `RELEASE_IMAGE`, `RELEASE_BINARY` and
//! `RELEASE_FILES`. The
//! guard holds every ignored test in a tier: a release test in this target, which that job runs with `--ignored`, or a
//! quarantined flaky test outside it.

use std::path::Path;
use std::process::{Command, Output, Stdio};

use bigbrotr_store::testkit::fresh_name;
use serde_json::{Value, json};

use super::stack::{Release, text};
use super::{read, root};

/// The tag of the release image.
pub(super) const IMAGE: &str = "RELEASE_IMAGE";
/// The path of the binary of the Dockerfile target `binary`.
pub(super) const BINARY: &str = "RELEASE_BINARY";
/// The folder with the compose.yaml and the SHA256SUMS of the build.
const FILES: &str = "RELEASE_FILES";

/// The start of an ignore attribute. Split, so this file's own text holds none but its real attributes.
const IGNORE: &str = concat!("#[", "ignore");
/// The one attribute of a release test.
const RELEASE: &str = concat!("#[", "ignore = \"release build: ci.yml release-build\"]");
/// The files of the target `deploy`.
const DEPLOY: &str = "crates/bigbrotr/tests/deploy/";
/// The command of the release tests in the `release-build` job.
const COMMAND: &str = "cargo test --locked --workspace --test deploy -- --ignored";

/// The value of a release variable. Unset or empty, the test fails and names it: it never skips and never builds.
pub(super) fn var(name: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            panic!(
                "{name} is unset: a release test runs only in the release-build job of ci.yml, against the image \
                 and the binary that it builds (docs/spec/code.md#release-build-tests)"
            )
        })
}

/// Each ignore attribute of `text` (a file at `path`, relative to the root) with the name of the function after it.
fn attributes<'a>(path: &str, text: &'a str) -> Vec<(&'a str, String)> {
    text.match_indices(IGNORE)
        .map(|(at, _)| {
            let rest = &text[at..];
            let attr = &rest[..rest.find(']').map_or(rest.len(), |end| end + 1)];
            let name = rest.find("fn ").map_or_else(
                || format!("{path}: no function after {attr}"),
                |f| {
                    rest[f + 3..]
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .collect()
                },
            );
            (attr, name)
        })
        .collect()
}

/// The `--exact` name of a test of the target `deploy`: its module path from main.rs.
fn test_name(path: &str, function: &str) -> String {
    let module = path.strip_prefix(DEPLOY).unwrap().trim_end_matches(".rs");
    let mut parts: Vec<&str> = module.split('/').collect();
    if matches!(parts.last(), Some(&("main" | "mod"))) {
        parts.pop();
    }
    parts.push(function);
    parts.join("::")
}

/// The release tests of `files` (path relative to the root, text), or each ignore attribute out of its tier: a
/// release test outside the target `deploy`, a quarantine inside it (`--ignored` would run it in `release-build`),
/// and any other form.
fn release_tests(files: &[(String, String)]) -> Result<Vec<String>, Vec<String>> {
    let (mut tests, mut faults) = (Vec::new(), Vec::new());
    for (path, text) in files {
        let deploy = path.starts_with(DEPLOY);
        for (attr, function) in attributes(path, text) {
            let quarantine = attr
                .strip_prefix(concat!("#[", "ignore = \"quarantine #"))
                .and_then(|n| n.strip_suffix("\"]"))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            match (attr == RELEASE, quarantine, deploy) {
                (true, _, true) => tests.push(test_name(path, &function)),
                (false, true, false) => {}
                _ => faults.push(format!("{path}: {function}: {attr}")),
            }
        }
    }
    if faults.is_empty() {
        Ok(tests)
    } else {
        Err(faults)
    }
}

/// Every `.rs` file under `crates/` and `gates/` (path relative to the root, text), but build outputs.
fn sources() -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, files: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy();
            if path.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    walk(root, &path, files);
                }
            } else if name.ends_with(".rs") {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                files.push((relative, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let root = root().canonicalize().unwrap();
    let mut files = Vec::new();
    for dir in ["crates", "gates"] {
        walk(&root, &root.join(dir), &mut files);
    }
    files
}

/// Whether the `release-build` job of `ci` runs the release tests: one step with the command and the three variables, before
/// the step that hands the image over to the job which publishes it.
fn release_step(ci: &str) -> Result<(), String> {
    let job: Vec<&str> = ci
        .lines()
        .skip_while(|l| *l != "  release-build:")
        .skip(1)
        .take_while(|l| l.is_empty() || l.starts_with("   ") || l.trim_start().starts_with('#'))
        .collect();
    let mut steps: Vec<String> = Vec::new();
    for line in job {
        if line.starts_with("      - ") {
            steps.push(String::new());
        }
        if let Some(step) = steps.last_mut() {
            step.push_str(line);
            step.push('\n');
        }
    }
    let command: Vec<&str> = COMMAND.split_whitespace().collect();
    let test = steps
        .iter()
        .position(|s| {
            s.lines().any(|l| {
                let words: Vec<&str> = l.split_whitespace().collect();
                words.windows(command.len()).any(|w| w == command)
            })
        })
        .ok_or_else(|| format!("no step of release-build runs `{COMMAND}`"))?;
    for name in [IMAGE, BINARY, FILES] {
        if !steps[test]
            .lines()
            .any(|l| l.trim_start().starts_with(&format!("{name}:")))
        {
            return Err(format!("the step of `{COMMAND}` does not set {name}"));
        }
    }
    let save = steps
        .iter()
        .position(|s| s.contains("docker save"))
        .ok_or("no step of release-build hands the image over")?;
    if test > save {
        return Err(format!("`{COMMAND}` runs after the image was handed over"));
    }
    Ok(())
}

/// Runs the test `name` of this test binary alone, as `release-build` runs it (`--ignored --exact`), with `RELEASE_IMAGE`
/// and `RELEASE_BINARY` as `env` gives them (a missing one is unset). Started, not waited for.
fn spawn(name: &str, flags: &[&str], env: &[(&str, &str)]) -> std::process::Child {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.arg(name)
        .args(flags)
        .env_remove(IMAGE)
        .env_remove(BINARY)
        .env_remove(FILES)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.spawn().unwrap()
}

/// Whether a run of one test failed and named `unset` as unset: no pass, no skip (no test run), and no failure for
/// another reason (a build, a missing image).
fn names_unset(out: &Output, unset: &[&str]) -> bool {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    !out.status.success()
        && text.contains("running 1 test")
        && unset
            .iter()
            .any(|name| text.contains(&format!("{name} is unset")))
}

// Property: every ignored test of crates/ and gates/ runs in one tier: a release test of the target deploy, which the
// release-build job runs with --ignored before it hands the image over, or a quarantined test outside it. Each release
// test, run from this test binary as that job runs it but with both variables unset, fails and names one of them;
// with one variable set and the other unset, it names the unset one (the restricted case), and the runs go at once
// (the race case: the variables are each child's own, never set in this process). Source of truth:
// docs/spec/code.md#release-build-tests and the ci.yml of this checkout.
#[test]
fn release_tests_run_in_release_build_only() {
    let tests =
        release_tests(&sources()).unwrap_or_else(|f| panic!("ignored out of a tier: {f:#?}"));
    for known in [
        "image::image_runs_as_non_root",
        "image::image_holds_only_the_binary",
        "image::static_binary",
    ] {
        assert!(
            tests.iter().any(|t| t == known),
            "{known} is not a release test: {tests:?}"
        );
    }
    release_step(&read(".github/workflows/ci.yml")).unwrap();

    let exact = ["--ignored", "--exact"];
    let absent = "bigbrotr-test:absent-i548";
    let mut runs = Vec::new();
    for test in &tests {
        runs.push((
            test.clone(),
            vec![IMAGE, BINARY, FILES],
            spawn(test, &exact, &[]),
        ));
    }
    for (test, set, unset) in [
        ("image::static_binary", (IMAGE, absent), BINARY),
        ("image::static_binary", (BINARY, "/nonexistent"), IMAGE),
        (
            "image::image_runs_as_non_root",
            (BINARY, "/nonexistent"),
            IMAGE,
        ),
        (
            "image::image_holds_only_the_binary",
            (BINARY, "/nonexistent"),
            IMAGE,
        ),
    ] {
        runs.push((test.to_owned(), vec![unset], spawn(test, &exact, &[set])));
    }
    for (test, unset, child) in runs {
        let out = child.wait_with_output().unwrap();
        assert!(
            names_unset(&out, &unset),
            "{test} with {unset:?} unset: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

// Property: the guard finds each hostile case: a bare ignore or another reason outside deploy, a release test in another
// target, a quarantine inside deploy, the release-build step without --ignored, without a variable, in another job or
// after the image is handed over; and a test that reads neither variable (a real one of this binary) or a name that runs no test is not
// a named failure. Source of truth: docs/spec/code.md#release-build-tests.
#[test]
fn release_guard_finds_each_hostile_case() {
    let file =
        |path: &str, attr: &str| (path.to_owned(), format!("#[test]\n{attr}\nfn t() {{}}\n"));
    let bare = format!("{IGNORE}]");
    let slow = format!("{IGNORE} = \"slow\"]");
    let quarantine = format!("{IGNORE} = \"quarantine #12\"]");
    let no_number = format!("{IGNORE} = \"quarantine #\"]");
    assert_eq!(
        release_tests(&[
            file("crates/bigbrotr/tests/deploy/image.rs", RELEASE),
            file("crates/bigbrotr/tests/deploy/main.rs", RELEASE),
            file("crates/store/tests/x.rs", &quarantine),
        ]),
        Ok(vec!["image::t".to_owned(), "t".to_owned()])
    );
    for (hostile, files) in [
        (
            "a bare ignore",
            vec![file("crates/store/tests/x.rs", &bare)],
        ),
        (
            "another reason",
            vec![file("crates/store/tests/x.rs", &slow)],
        ),
        (
            "a quarantine with no issue",
            vec![file("crates/store/tests/x.rs", &no_number)],
        ),
        (
            "a release test in another target",
            vec![file("crates/bigbrotr/tests/cli/main.rs", RELEASE)],
        ),
        (
            "a release test in another crate",
            vec![file("crates/store/tests/x.rs", RELEASE)],
        ),
        (
            "a release test in gates/",
            vec![file("gates/alias/src/main.rs", RELEASE)],
        ),
        (
            "a quarantine in deploy",
            vec![file("crates/bigbrotr/tests/deploy/image.rs", &quarantine)],
        ),
    ] {
        assert_eq!(
            release_tests(&files).map_err(|f| f.len()),
            Err(1),
            "{hostile}"
        );
    }

    // A fixture of ci.yml: release-build runs the release tests between its build and the step that hands the image over.
    let step = format!(
        "      - env:\n          {IMAGE}: i\n          {BINARY}: b\n          {FILES}: f\n        run: {COMMAND}\n"
    );
    let save = "      - run: docker save i\n";
    let ci = format!(
        "jobs:\n  gate:\n    steps:\n      - run: cargo build\n  release-build:\n    steps:\n      - run: docker build\n\
         {step}{save}  long:\n    steps:\n      - run: cargo audit\n"
    );
    assert_eq!(release_step(&ci), Ok(()));
    let moved = ci.replacen(&step, "", 1);
    for (hostile, text) in [
        ("no --ignored", ci.replacen(" --ignored", "", 1)),
        (
            "--include-ignored",
            ci.replacen("--ignored", "--include-ignored", 1),
        ),
        ("no image", ci.replacen(&format!("{IMAGE}:"), "IMAGE:", 1)),
        (
            "no binary",
            ci.replacen(&format!("{BINARY}:"), "BINARY:", 1),
        ),
        ("no files", ci.replacen(&format!("{FILES}:"), "FILES:", 1)),
        (
            "in another job",
            moved.replacen("  release-build:", &format!("{step}  release-build:"), 1),
        ),
        (
            "after the image is handed over",
            moved.replacen(save, &format!("{save}{step}"), 1),
        ),
        ("no image handed over", ci.replacen(save, "", 1)),
    ] {
        assert!(release_step(&text).is_err(), "{hostile}: {text}");
    }

    // Real runs of this binary: a test that reads neither variable passes; a name with no ignored test runs none.
    let neither = spawn("image::image_inputs_are_pinned", &["--exact"], &[]);
    let none = spawn("image::no_such_test", &["--ignored", "--exact"], &[]);
    for (hostile, child) in [("reads neither variable", neither), ("runs no test", none)] {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{hostile}");
        assert!(!names_unset(&out, &[IMAGE, BINARY, FILES]), "{hostile}");
    }
}

/// `docker image inspect` of `image`, one field as JSON.
fn inspect(image: &str, field: &str) -> Value {
    let format = format!("{{{{json {field}}}}}");
    let out = Command::new("docker")
        .args(["image", "inspect", "--format", &format, image])
        .output()
        .unwrap();
    serde_json::from_str(&text(&out, image)).unwrap()
}

/// The images that the services of the binary run in the compose.yaml of the build.
fn service_images() -> Vec<String> {
    let file = std::fs::read_to_string(Path::new(&var(FILES)).join("compose.yaml")).unwrap();
    let images = file
        .lines()
        .filter_map(|l| l.trim().strip_prefix("image: "));
    let image = var(IMAGE);
    let repository = image.rsplit_once(':').unwrap().0;
    let mut own: Vec<String> = images
        .filter(|image| image.starts_with(repository))
        .map(|image| image.split(' ').next().unwrap().to_owned())
        .collect();
    own.dedup();
    own
}

// Property: the compose.yaml in the image of the tag is the file that the release attaches, byte for byte, and that
// file fits its SHA256SUMS. Sources of truth: `docker cp` out of the image, and sha256sum(1).
#[test]
#[ignore = "release build: ci.yml release-build"]
fn tag_image_holds_the_release_compose() {
    let (image, files) = (var(IMAGE), var(FILES));
    let run = |cmd: &mut Command| text(&cmd.output().unwrap(), "the file of the image");
    let made = run(Command::new("docker").args(["create", &image]));
    let from = format!("{}:/usr/share/bigbrotr/compose.yaml", made.trim_end());
    let copy = Path::new(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    let out = Command::new("docker")
        .args(["cp", &from])
        .arg(&copy)
        .output();
    run(Command::new("docker").args(["rm", made.trim_end()]));
    text(&out.unwrap(), "docker cp");
    let held = std::fs::read(&copy).unwrap();
    std::fs::remove_file(&copy).unwrap();
    let attached = std::fs::read(Path::new(&files).join("compose.yaml")).unwrap();
    assert!(
        held == attached,
        "the image of the tag holds another compose.yaml"
    );
    run(Command::new("sha256sum")
        .args(["-c", "SHA256SUMS"])
        .current_dir(&files));
}

// Property: every service of the binary runs the runtime image, pinned by its digest, and the image of the tag is that
// image plus one layer. Source of truth: the digest that the registry gave to the runtime image at its push, and the
// layers of the two images as Docker lists them.
#[test]
#[ignore = "release build: ci.yml release-build"]
fn compose_pins_the_runtime_image() {
    let (image, own) = (var(IMAGE), service_images());
    let runtime = format!("{image}-runtime");
    let [pinned] = &own[..] else {
        panic!("more than one image of the binary: {own:?}")
    };
    let digest = pinned.strip_prefix(&format!("{runtime}@")).expect(pinned);
    let repository = image.rsplit_once(':').unwrap().0;
    let known = inspect(&runtime, ".RepoDigests");
    assert!(
        known
            .as_array()
            .unwrap()
            .contains(&json!(format!("{repository}@{digest}"))),
        "{known}"
    );
    let layers = |image: &str| inspect(image, ".RootFS.Layers").as_array().unwrap().clone();
    let (of_tag, of_runtime) = (layers(&image), layers(&runtime));
    assert_eq!(of_tag.len(), of_runtime.len() + 1);
    assert_eq!(of_tag[..of_runtime.len()], of_runtime[..]);
}

// Property: `init --yes` from the image of the tag, then `docker compose up`, starts every role on the runtime image:
// each container of a role runs, was never started again, and collect and maintain are healthy (the census is so only
// after its first round of 5 minutes). Source of truth: the state of the containers as Docker keeps it.
#[test]
#[ignore = "release build: ci.yml release-build"]
fn init_from_the_tag_image() {
    let (_image, own) = (var(IMAGE), service_images());
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    let written = std::fs::read(release.dir.join("compose.yaml")).unwrap();
    let attached = std::fs::read(Path::new(&var(FILES)).join("compose.yaml")).unwrap();
    assert!(written == attached, "init wrote another compose.yaml");
    release.up();
    for role in ["collect", "census", "maintain"] {
        let state = release.inspect(role);
        assert_eq!(state["State"]["Status"], "running", "{role}");
        assert_eq!(state["RestartCount"], 0, "{role}");
        assert_eq!(state["Config"]["Image"], own[0], "{role}");
    }
}

/// The block of the job `name` in a workflow, comments left out.
fn job(ci: &str, name: &str) -> String {
    let head = format!("  {name}:");
    ci.lines()
        .skip_while(|l| *l != head)
        .skip(1)
        .take_while(|l| l.is_empty() || l.starts_with("   ") || l.trim_start().starts_with('#'))
        .filter(|l| !l.trim_start().starts_with('#'))
        .fold(String::new(), |all, l| all + l + "\n")
}

// Property: the two test builds, the build for aarch64, the image of both machines and the run of the release Compose are
// jobs of a push run alone, each writes or reads what docs/spec/code.md#artefacts names, a failed one is reported, and no
// job of a train waits for one. The image of a push is published by the job that takes the two images that passed. Sources of
// truth: that section, and the ci.yml of this checkout. (`gate` is the status that tools/merge-train writes: no job.)
#[test]
fn candidate_jobs() {
    let ci = read(".github/workflows/ci.yml");
    let report = job(&ci, "report");
    for (name, needs) in [
        (
            "test-dial",
            &[
                "FEATURES=bigbrotr-net/test-dial",
                "loopback-check \"$IMAGE-runtime\" test-dial",
                "name: candidate-test-dial",
            ][..],
        ),
        (
            "next",
            &[
                "tests/upgrade/next \"$RUNNER_TEMP/next\"",
                "tests/upgrade/next-check \"$IMAGE-runtime\"",
                "name: candidate-next",
            ],
        ),
        (
            "arm64",
            &[
                "runs-on: ubuntu-26.04-arm",
                "loopback-check \"$IMAGE\"",
                "install-check \"$IMAGE\" candidate release/bigbrotr",
                "name: image-arm64",
                "name: bigbrotr-linux-arm64",
            ],
        ),
        (
            "candidate",
            &[
                "needs: [release-build, arm64]",
                "pattern: image-*",
                "release-index \"$STORE\" \"$REPOSITORY\" \"$TAG\"",
                "release-publish \"$STORE\" \"$REPOSITORY\" \"$TAG\"",
                "name: candidate\n",
            ],
        ),
        (
            "release-compose",
            &[
                "needs: candidate",
                "stack::secrets_readable_under_compose",
                "stack::backup_to_an_object_store",
            ],
        ),
    ] {
        let own = job(&ci, name);
        assert!(
            own.contains("\n    if: github.event_name == 'push'\n")
                || own.starts_with("    if: github.event_name == 'push'\n"),
            "{name}: {own}"
        );
        for part in needs {
            assert!(own.contains(part), "{name} has no {part}");
        }
        assert!(
            report.contains(&format!(" {name},")),
            "report does not need {name}"
        );
        for train in ["tests", "checks", "release-build"] {
            let block = job(&ci, train);
            let waits = block
                .lines()
                .find(|l| l.starts_with("    needs:"))
                .unwrap_or_default();
            assert!(!waits.contains(name), "{train} waits for {name}");
        }
    }
    let build = job(&ci, "release-build");
    assert!(build.contains("name: image-amd64\n"));
    assert!(!build.contains("ghcr.io"), "release-build publishes");
    let (every_job, _) = ci.split_once("\njobs:\n").unwrap();
    assert!(
        !every_job.contains("packages: write"),
        "a job that runs the code of every dependency can write an image"
    );
}

// Property: of release.yml only the job "release" can publish and sign, and it compiles nothing: the jobs that run the code
// of every dependency have a token that reads. Each action is pinned by its commit, and the last job checks the files
// with the commit that they were made from. Source of truth: docs/spec/security.md#supply-chain.
#[test]
fn release_jobs() {
    let release = read(".github/workflows/release.yml");
    assert!(
        release.contains("\npermissions: {}\n"),
        "a permission of every job"
    );
    let writes = |name: &str| -> Vec<String> {
        job(&release, name)
            .lines()
            .filter_map(|l| {
                l.split('#')
                    .next()?
                    .trim()
                    .strip_suffix(": write")
                    .map(str::to_owned)
            })
            .collect()
    };
    assert_eq!(writes("check"), Vec::<String>::new());
    assert_eq!(writes("build"), Vec::<String>::new());
    assert_eq!(
        writes("release"),
        ["contents", "packages", "id-token", "attestations"]
    );
    // GitHub shows a draft release only to a token that writes.
    assert_eq!(writes("verify"), ["contents"]);
    let compiles = |name: &str| {
        ["docker build ", "cargo "]
            .iter()
            .any(|tool| job(&release, name).contains(tool))
    };
    assert!(compiles("build"));
    assert!(!compiles("release") && !compiles("verify"));
    for line in release.lines().filter_map(|l| l.split("uses: ").nth(1)) {
        let commit = line
            .split_once('@')
            .map(|(_, c)| c.split(' ').next().unwrap());
        assert!(
            commit.is_some_and(|c| c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit())),
            "an action with no commit: {line}"
        );
    }
    assert!(job(&release, "verify").contains("release-verify files \"$VERSION\" \"${commit[@]}\""));
}
