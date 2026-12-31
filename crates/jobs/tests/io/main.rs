//! The commands of lane data-io on real engines: the export folder read by DuckDB, by ClickHouse, by `sha256sum` and by
//! the Nostr event check, each against the rows that the fixture wrote; what an import writes from such a folder and
//! from a dump, read from the tables; and the round of `keep`.
// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod export;
mod fixture;
mod format;
mod import;
mod keep;
mod pages;
mod presence;
mod prune;
mod recipes;
mod refetch;
// The record as the statistics tests write it.
#[path = "../stats/rig.rs"]
#[allow(dead_code)]
mod rig;
#[path = "../../../bigbrotr/tests/common/s3.rs"]
mod s3;
mod schema;
mod views;

use bigbrotr_jobs::io::export::{Done, ExportCmd};

use crate::fixture::{Dir, command, record};

/// The text of a section of docs/spec/cli.md.
fn section(name: &str) -> String {
    let spec = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/spec/cli.md");
    let spec = std::fs::read_to_string(spec).unwrap();
    let (_, text) = spec.split_once(&format!("\n## {name}\n")).unwrap();
    text.split_once("\n## ").unwrap().0.to_owned()
}

/// The lines of a key in the examples of a section of docs/spec/cli.md.
fn example(of: &str, key: &str) -> String {
    let text = section(of);
    let mut lines = text.lines().skip_while(|l| !l.starts_with(key));
    let first = lines.next().unwrap();
    let rest = lines.take_while(|l| l.starts_with("          "));
    [first]
        .into_iter()
        .chain(rest)
        .map(|l| format!("{l}\n"))
        .collect()
}

// Property: the plan of `export` and of `import` says whether a person may stop the command and what a stop leaves, as
// the lines of docs/spec/cli.md, and each document has it as `stop`. Source of truth: the examples of that page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plans_say_stop() {
    let words = |lines: &str| {
        let (_, text) = lines.split_once("safe: ").unwrap();
        serde_json::json!({
            "state": "safe",
            "detail": text.split_whitespace().collect::<Vec<_>>().join(" "),
        })
    };
    let db = record().await;
    let dir = Dir::new(&db);
    let stop = example("export", "stop ");
    for dry_run in [true, false] {
        let run = ExportCmd {
            dry_run,
            ..command(&dir.join("out"))
        };
        let (done, said) = fixture::run(&db, run).await.unwrap();
        assert!(said.contains(&stop), "{said}");
        let document = match done {
            Done::Plan(plan) => {
                let text = serde_json::to_string(&plan).unwrap();
                let start = "{\"format\":\"bigbrotr.export.plan/1\",\"ok\":true,";
                assert!(text.starts_with(start), "{text}");
                serde_json::to_value(plan)
            }
            Done::Folder(folder) => serde_json::to_value(folder),
        };
        assert_eq!(document.unwrap()["stop"], words(&stop));
    }

    let stop = example("import", "stop ");
    let here = import::Here::new().await;
    let dump = here.file("dump.jsonl");
    import::write_dump(
        &dump,
        &[import::line(&fixture::stored(1, 1, 1, &[], "one", 0))],
    );
    let (report, said) = here.import(&dump, Some("x")).await.unwrap();
    assert!(said.contains(&stop), "{said}");
    assert_eq!(serde_json::to_value(report).unwrap()["stop"], words(&stop));
}
