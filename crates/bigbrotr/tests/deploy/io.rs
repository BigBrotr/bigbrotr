//! `import` and `export` in the `cli` service of an install folder (docs/spec/cli.md#import, "Which path"): a container
//! that ends with the command and sees the install folder alone.

use std::path::{Path, PathBuf};
use std::process::Command;

use bigbrotr_core::Kind;
use bigbrotr_core::sign::{Signer, Template};
use bigbrotr_store::migrations::users::USERS;
use serde_json::Value;

use super::cli::{bb, ended, password, secret, test_cli, write_wrapper};
use super::{Project, read, root};

/// A folder of the host outside the install folder, as a second disk of a person; removed at the end.
struct OtherDisk(PathBuf);

impl Drop for OtherDisk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every path below `dir` but the files of the test itself.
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
    let project = Project::new("services: {}\n");
    let dir = project.overrides.with_file_name("install");
    std::fs::create_dir_all(dir.join("inside")).unwrap();
    std::fs::create_dir(dir.join("secrets")).unwrap();
    for user in USERS {
        secret(&dir, &format!("ch_{user}"), &format!("{}\n", password()));
    }
    std::fs::write(dir.join("bigbrotr.toml"), read("config/tracer.toml")).unwrap();
    // The path of a disk must be free in the container too: this folder is not below /work, where the service has the
    // install folder, and not below /tmp.
    let other = OtherDisk(Path::new("/var/tmp").join(&project.name));
    std::fs::create_dir(&other.0).unwrap();
    let disk = other.0.to_str().unwrap();
    std::os::unix::fs::symlink("/mnt/other", dir.join("link")).unwrap();
    std::os::unix::fs::symlink("inside", dir.join("june")).unwrap();
    project.set_overrides(&format!(
        "services:
  clickhouse: {{ports: !override [], volumes: !override [], tmpfs: [/var/lib/clickhouse:size=64g]}}
  postgres: {{ports: !override [], volumes: !override [], tmpfs: [/var/lib/postgresql]}}
  cli: {}
",
        test_cli(&dir)
    ));
    write_wrapper(&project, &dir);
    let run = |args: &[&str]| ended(&bb(&dir, args).output().unwrap());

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
    project.up(&["clickhouse", "postgres"]);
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

    // The steps as they are printed. `config env` is not in this build, and its part is to name the file in `.env`
    // (docs/spec/deploy.md#compose-override).
    // Some releases of Compose (5.1.3) end a run that failed with an empty line of their own.
    let printed: Vec<&str> = text
        .lines()
        .skip_while(|l| !l.contains("compose.override.yaml"))
        .skip(1)
        .filter(|l| !l.is_empty())
        .collect();
    let [volume, "then:", "  bigbrotr config env", again] = printed[..] else {
        panic!("{text}")
    };
    std::fs::write(dir.join("compose.override.yaml"), volume.trim()).unwrap();
    let env = std::fs::read_to_string(dir.join(".env")).unwrap();
    let file = dir.join("compose.override.yaml");
    std::fs::write(
        dir.join(".env"),
        format!("{}:{}\n", env.trim_end(), file.display()),
    )
    .unwrap();
    // The shell splits the line as it does for a person.
    let typed = |line: &str| {
        let script = format!("bigbrotr() {{ printf '%s\\n' \"$@\"; }}\n{line}");
        let words = Command::new("sh").args(["-c", &script]).output().unwrap();
        let words = String::from_utf8(words.stdout).unwrap();
        run(&words.lines().collect::<Vec<_>>())
    };
    let (code, text) = typed(again);
    assert_eq!(code, Some(0), "{text}");
    let stored = "SELECT lower(hex(id)) FROM bigbrotr.events";
    let id = format!("{}\n", hex::encode(event.id.0));
    assert_eq!(project.query(stored), id);
    let report: Value =
        serde_json::from_slice(&std::fs::read(dir.join("imports/1.json")).unwrap()).unwrap();
    assert_eq!(report["events"]["new"], 1);

    // The release compose file defines the user of the relay map, and the dev one does not.
    project.query(
        "CREATE USER canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'; \
         GRANT SELECT ON bigbrotr.relay_canon TO canon_loader",
    );
    // The statistics job closes an insert day; here its marks are written.
    for table in [
        "kind_day",
        "replication",
        "relay_day",
        "tags",
        "relay_health_day",
    ] {
        project.query(&format!(
            "INSERT INTO bigbrotr.derived_state SELECT '{table}', toUInt16(toDate(now(), 'UTC')) + 1, 1, 1, NULL, [], 'ok', now64(3)"
        ));
        let done = project.exec(&[
            "postgres",
            "psql",
            "-U",
            "bigbrotr",
            "-d",
            "bigbrotr",
            "-c",
            &format!(
                "INSERT INTO derived (tbl, done_ins, epoch, canon, kept_months, state, updated) \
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
        .env("BIGBROTR_CLICKHOUSE_URL", "http://127.0.0.1:1/none")
        .env("BIGBROTR_POSTGRES_URL", "postgres://127.0.0.1:1/none")
        .env("BIGBROTR_SEEDS", root().join("config/tracer-seeds.txt"))
        .output()
        .unwrap();
    let (code, text) = ended(&out);
    assert_eq!(code, Some(1), "{text}");
    assert!(!text.contains("container"), "{text}");
}
