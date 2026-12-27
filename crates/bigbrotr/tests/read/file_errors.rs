//! A command that only reads the databases beside a `bigbrotr.toml` with an error
//! (docs/spec/cli.md#file-with-an-error).

use std::path::Path;

use serde_json::Value;

use super::pages::{self, Env};
use super::record::{self, Ev, HOUR, hex_of};
use super::{bigbrotr_in, text};

/// The exit code of `args --json`, its document without the instants and the cost of the read, and its warnings about
/// the file.
fn read(dir: &Path, args: &[&str], env: &Env) -> (Option<i32>, Value, Vec<String>) {
    fn still(doc: &mut Value) {
        match doc {
            Value::Object(keys) => {
                for key in ["as_of_ms", "at_ms", "cost"] {
                    keys.remove(key);
                }
                keys.values_mut().for_each(still);
            }
            Value::Array(items) => items.iter_mut().for_each(still),
            _ => {}
        }
    }
    let out = bigbrotr_in(dir, &[args, &["--json"]].concat(), env, "");
    let mut doc = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{args:?}: {e}: {}{}", text(&out.stdout), text(&out.stderr)));
    still(&mut doc);
    let said = text(&out.stderr);
    let of_file = said.lines().filter(|l| l.contains("the file has an error"));
    (out.status.code(), doc, of_file.map(str::to_owned).collect())
}

// Property (#2774): `query`, `stats`, `author`, `event`, `coverage`, `rank`, `meta`, `relay list` and `relay show` answer
// beside a file with an error as beside the same file without it, with one warning that names the error: with a memory
// below the need by the keys of the file, and in an install folder whose file is no TOML by the copy of the last
// `config env`. With no copy they answer by the defaults, with the same exit code. `kinds`, whose answer is the file, and
// `prune`, which writes, exit 2. Source of truth: the answers of the good file, docs/spec/cli.md#file-with-an-error.
#[tokio::test]
async fn no_read_stops_at_the_file() {
    let now = record::now_ms();
    let (db, good) = pages::installed(3, now).await;
    let e = Ev {
        id: hex_of(0xe1, 1),
        pubkey: hex_of(0xa1, 1),
        kind: 1,
        created_at: u64::try_from((now - HOUR) / 1_000).unwrap(),
        tags: Vec::new(),
        content: "a note".to_owned(),
    };
    record::event(&db, &e).await;
    record::sighting(&db, &e, 1, now - HOUR).await;
    let file = std::fs::read_to_string(&good[0].1).unwrap();
    assert_eq!(good[0].0, "BIGBROTR_CONFIG");

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}-file", db.name()));
    let made = |name: &str, toml: &str| {
        let dir = folder.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bigbrotr.toml"), toml).unwrap();
        let mut env = good.clone();
        env[0].1 = "bigbrotr.toml".to_owned();
        (dir, env)
    };
    let small = made("small", &file.replace("\"8GB\"", "\"1GB\""));
    let broken = file.replace("[collect]", "[collect");
    let copied = made("copied", &broken);
    std::fs::write(copied.0.join(".env"), "BIGBROTR_DATA=./data\n").unwrap();
    std::fs::create_dir_all(copied.0.join("deploy/config")).unwrap();
    std::fs::write(copied.0.join("deploy/config/bigbrotr.toml"), &file).unwrap();
    let alone = made("alone", &broken);

    // With no `until` the answer names the end of the minute of its read.
    let notes = format!(r#"{{"kinds":[1],"until":{}}}"#, now / 1_000);

    for args in [
        &["query", &notes][..],
        &["stats", "events"],
        &["stats"],
        &["author", &e.pubkey],
        &["event", &e.id],
        &["coverage"],
        &["rank"],
        &["meta"],
        &["relay", "list"],
        &["relay", "show", "wss://r001.example"],
    ] {
        let (code, doc, said) = read(Path::new("."), args, &good);
        assert_eq!(said, Vec::<String>::new(), "{args:?}");
        assert!(code.is_some_and(|c| c != 2), "{args:?}: {doc}");
        for ((dir, env), by, error) in [
            (&small, "its other keys", "is below the"),
            (
                &copied,
                "the copy that the installation runs on",
                "expected",
            ),
        ] {
            let (exit, other, said) = read(dir, args, env);
            assert_eq!((exit, &other), (code, &doc), "{args:?}: {by}");
            let [said] = &said[..] else {
                panic!("{args:?}: {said:?}");
            };
            assert!(
                said.contains(by) && said.contains(error),
                "{args:?}: {said}"
            );
        }
        let (exit, _, said) = read(&alone.0, args, &alone.1);
        assert_eq!(exit, code, "{args:?}");
        assert!(
            said.len() == 1 && said[0].contains("the defaults"),
            "{args:?}: {said:?}"
        );
    }
    for args in [
        &["kinds"][..],
        &["prune", "--before", "2020-01", "--dry-run"],
    ] {
        let (exit, _, _) = read(&small.0, args, &small.1);
        assert_eq!(exit, Some(2), "{args:?}");
    }
}
