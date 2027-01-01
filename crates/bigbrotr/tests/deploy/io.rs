//! `import` and `export` in the `cli` service of an install folder (docs/spec/cli.md#import, "Which path"): a container
//! that ends with the command and sees the install folder alone.

use std::path::Path;
use std::process::{Command, Output};

use bigbrotr_core::Kind;
use bigbrotr_core::sign::{Signer, Template};
use serde_json::Value;

use super::generated::{BASE, PASSWORD, Stack};
use super::{Removed, read, root};

/// The install folder of `Stack` with its Compose in one file, so `compose.override.yaml` is free for the person of the
/// test. The `cli` has the users of the engines in its URLs: this binary takes the password from there.
fn install() -> Stack {
    let stack = Stack::new();
    let whole = stack.compose(&["--profile", "*", "config", "--format", "json"]);
    let mut whole: Value = serde_json::from_slice(&whole.stdout).unwrap();
    whole["services"]["postgres"]["image"] = BASE.into();
    let env = &mut whole["services"]["cli"]["environment"];
    let password = PASSWORD.replace(' ', "%20");
    env["BIGBROTR_CLICKHOUSE_URL"] =
        format!("http://admin:{password}@clickhouse:8123/bigbrotr").into();
    env["BIGBROTR_POSTGRES_URL"] =
        format!("postgres://bigbrotr:{password}@postgres:5432/bigbrotr").into();
    stack.install.write("compose.yaml", &whole.to_string());
    std::fs::remove_file(stack.install.dir.join("compose.override.yaml")).unwrap();
    stack.install.config_env();
    stack
}

/// The exit code and the text (stdout, then stderr) of a run.
fn ended(out: &Output) -> (Option<i32>, String) {
    let [stdout, stderr] = [&out.stdout, &out.stderr].map(|text| String::from_utf8_lossy(text));
    (out.status.code(), format!("{stdout}{stderr}"))
}

/// Every path below `dir`, sorted.
fn listed(dir: &Path) -> Vec<String> {
    let out = Command::new("find").arg(dir).output().unwrap();
    let mut paths: Vec<String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    paths.sort();
    paths
}

// Property: in the `cli` service of docs/spec/deploy.md#compose-yaml `export --out` and `import` refuse a path whose
// files would end with the container, exit 2 with the text of docs/spec/cli.md#import, and write nothing: `/tmp/x`, a
// folder of a disk that is not mounted, and a link of the install folder to it. A folder in the install folder that is
// not there yet, and a link to a folder inside, are taken. After the printed steps, typed as printed, both commands run
// on the other disk: its files are on the host. Outside the service the same binary refuses no path for its place.
// Sources of truth: the block of cli.md, the listing of both folders, and the rows of ClickHouse.
#[test]
fn path_that_ends_with_the_container() {
    let stack = install();
    let dir = stack.install.dir.clone();
    std::fs::create_dir(dir.join("inside")).unwrap();
    // The path of a disk must be free in the container too: this folder is not below /run/bigbrotr, where the service has the
    // install folder, and not below /tmp.
    let other = Removed(Path::new("/var/tmp").join(&stack.project));
    std::fs::create_dir(&other.0).unwrap();
    let disk = other.0.to_str().unwrap();
    std::os::unix::fs::symlink("/mnt/other", dir.join("link")).unwrap();
    std::os::unix::fs::symlink("inside", dir.join("june")).unwrap();
    // The line of `./bigbrotr`, the wrapper of `init`.
    let run =
        |args: &[&str]| ended(&stack.compose(&[&["run", "--rm", "-T", "cli"][..], args].concat()));

    let before = listed(&dir);
    let spec = read("docs/spec/cli.md");
    let (_, example) = spec
        .split_once("$ ./bigbrotr import /mnt/big/archive\n")
        .unwrap();
    let example = example.split_once("$ echo").unwrap().0;
    // The steps of a refusal: the lines of the example with the disk and the command of this one.
    let steps = |disk: &str, path: &str, command: &str| {
        example
            .replace("/mnt/big/archive is", &format!("{path} is"))
            .replace("bigbrotr import /mnt/big/archive", command)
            .replace("/mnt/big", disk)
    };
    let alone = "this command runs in a container that sees only the install folder\nput the folder there\n";
    for (args, path, disk) in [
        (["export", "--out", "/tmp/x"].as_slice(), "/tmp/x", None),
        (&["export", "--out", "/x"], "/x", None),
        (
            &["export", "--out", "/mnt/other/x"],
            "/mnt/other/x",
            Some("/mnt/other"),
        ),
        (
            &["import", "/mnt/other/x"],
            "/mnt/other/x",
            Some("/mnt/other"),
        ),
        (
            &["export", "--out", "link/x"],
            "/mnt/other/x",
            Some("/mnt/other"),
        ),
        (
            &["import", "link/x", "--source", "y"],
            "/mnt/other/x",
            Some("/mnt/other"),
        ),
    ] {
        let (code, text) = run(args);
        assert_eq!(code, Some(2), "{args:?}: {text}");
        let says = match disk {
            Some(disk) => steps(disk, path, &format!("bigbrotr {}", args.join(" "))),
            None => format!("error: {path} is not on a disk that this command sees\n{alone}"),
        };
        assert!(text.contains(&says), "{args:?}: {text}\nnot:\n{says}");
    }
    assert_eq!(listed(&dir), before);

    // The engines, and an event to import, on the other disk.
    let (code, text) = ended(&stack.compose(&["up", "-d", "--wait", "clickhouse", "postgres"]));
    assert_eq!(code, Some(0), "{text}");
    let (code, text) = run(&["migrate"]);
    assert_eq!(code, Some(0), "{text}");
    let event = Signer::from_secret([7; 32]).unwrap().sign(
        Template {
            created_at: 1_793_500_000,
            kind: Kind(1),
            tags: Vec::new(),
            content: "on another disk".to_owned(),
        },
        [0; 32],
    );
    std::fs::write(other.0.join("dump.jsonl"), event.to_json()).unwrap();
    let dump = format!("{disk}/dump.jsonl");
    let (code, text) = run(&["import", &dump, "--source", "disk"]);
    assert_eq!(code, Some(2), "{text}");
    let command = format!("bigbrotr import {dump} --source disk");
    assert!(text.contains(&steps(disk, &dump, &command)), "{text}");

    // The steps as they are printed. Some releases of Compose (5.1.3) end a run that failed with an empty line of their
    // own.
    let printed: Vec<&str> = text
        .lines()
        .skip_while(|l| !l.contains("compose.override.yaml"))
        .skip(1)
        .filter(|l| !l.is_empty())
        .collect();
    let [volume, "then:", "ways forward:", env, again] = printed[..] else {
        panic!("{text}")
    };
    std::fs::write(dir.join("compose.override.yaml"), volume.trim()).unwrap();
    // The shell splits the line as it does for a person.
    let typed = |line: &str| {
        let script = format!("bigbrotr() {{ printf '%s\\n' \"$@\"; }}\n{line}");
        let words = Command::new("sh").args(["-c", &script]).output().unwrap();
        let words = String::from_utf8(words.stdout).unwrap();
        run(&words.lines().collect::<Vec<_>>())
    };
    for step in [env, again] {
        let (code, text) = typed(step);
        assert_eq!(code, Some(0), "{step}: {text}");
    }
    let stored = "SELECT lower(hex(id)) FROM bigbrotr.events";
    let id = format!("{}\n", hex::encode(event.id.0));
    assert_eq!(stack.admin(stored), id);
    let report: Value =
        serde_json::from_slice(&std::fs::read(dir.join("imports/1.json")).unwrap()).unwrap();
    assert_eq!(report["events"]["new"], 1);

    // The statistics job closes an insert day; here its marks are written.
    for table in [
        "kind_day",
        "replication",
        "relay_day",
        "relay_first",
        "restricted_served",
        "relay_kind_month",
        "delay_first",
        "relay_lag",
        "relay_removal_month",
        "coverage_month",
        "relay_span",
        "tags",
        "relay_health_day",
    ] {
        stack.admin(&format!(
            "INSERT INTO bigbrotr.derived_state SELECT '{table}', toUInt16(toDate(now(), 'UTC')) + 1, 1, 1, NULL, [], [], 'ok', now64(3)"
        ));
        let done = stack.compose(&[
            "exec",
            "-T",
            "postgres",
            "psql",
            "-U",
            "bigbrotr",
            "-d",
            "bigbrotr",
            "-c",
            &format!(
                "INSERT INTO derived (tbl, done_insert_day, epoch, map_version, kept_months, state, updated) \
                 VALUES ('{table}', extract(epoch FROM now())::integer / 86400 + 1, 1, 1, '{{}}', 'ok', now())"
            ),
        ]);
        assert!(done.status.success(), "{:?}", ended(&done));
    }
    for (out, there) in [
        (format!("{disk}/x"), other.0.join("x")),
        ("./exports/new/may".to_owned(), dir.join("exports/new/may")),
        ("june/x".to_owned(), dir.join("inside/x")),
    ] {
        let (code, text) = typed(&format!("bigbrotr export --month 2026-11 --out {out}"));
        assert_eq!(code, Some(0), "{out}: {text}");
        assert!(there.join("MANIFEST.json").is_file(), "{out}: {text}");
    }

    // Outside the service /tmp is a folder as any other: the command goes on, to engines that are not there.
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["-c", "bigbrotr.toml", "export", "--out", "/tmp/x"])
        .current_dir(&dir)
        .env("BIGBROTR_CLICKHOUSE_URL", "http://admin:x@127.0.0.1:1/none")
        .env(
            "BIGBROTR_POSTGRES_URL",
            "postgres://bigbrotr:x@127.0.0.1:1/none",
        )
        .env("BIGBROTR_SEEDS", root().join("config/tracer-seeds.txt"))
        .output()
        .unwrap();
    let (code, text) = ended(&out);
    assert_eq!(code, Some(1), "{text}");
    assert!(!text.contains("container"), "{text}");
}
