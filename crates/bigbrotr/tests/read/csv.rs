//! `--format csv` of the binary (docs/spec/api.md#res-stats, "As a file, and against another period"). The form of a cell
//! and of the header is tested in `core` (`csv::equals_json`).

use serde_json::Value;

use super::pages::{self, Env};
use super::record;
use super::{bigbrotr, problem, text};

/// The lines of the file of `args`, and what the command says on stderr of the rest of the list.
fn file(args: &[&str], env: &Env) -> (Vec<String>, Vec<String>) {
    let out = bigbrotr(&[args, &["--format", "csv"]].concat(), env, "");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{args:?}: {}",
        text(&out.stderr)
    );
    let shown = text(&out.stdout);
    assert!(shown.ends_with("\r\n"), "{args:?}: {shown}");
    let said = text(&out.stderr);
    let more = said.lines().filter(|line| line.starts_with("more:"));
    (
        shown.split_terminator("\r\n").map(str::to_owned).collect(),
        more.map(str::to_owned).collect(),
    )
}

// Property: a file of a list with more items than the page has one row per item of the JSON page and says on stderr that
// more follow, with the cursor of the next page; that page has the rest and says nothing; `--all` writes every row once
// under one header. Source of truth: the 120 relays and the 120 kinds written here, and the JSON of the same page.
#[tokio::test]
async fn says_when_more_follows() {
    let (db, env) = pages::installed(120, record::now_ms()).await;
    let day = record::now_ms().unsigned_abs() / 86_400_000;
    record::closed(&db, day).await;
    let kinds = format!(
        "INSERT INTO kind_day SELECT toDate('2026-11-28'), number, {day}, number + 1, 9, 0 FROM numbers(120)"
    );
    record::ch(&db, &kinds).await;
    for args in [
        &["relay", "list", "--sort", "url"][..],
        &[
            "stats",
            "events",
            "--since",
            "2026-11-28",
            "--until",
            "2026-11-28",
        ],
    ] {
        let (first, more) = file(&[args, &["--limit", "100"]].concat(), &env);
        assert_eq!(first.len(), 101, "{args:?}");
        let page = pages::printed(&[args, &["--limit", "100", "--json"]].concat(), &env);
        let page: Value = serde_json::from_str(&page).unwrap();
        for (row, item) in first[1..].iter().zip(page["items"].as_array().unwrap()) {
            let named = item["url"].as_str().map(|url| format!("\"{url}\","));
            let kind = || format!("\"2026-11-28\",{},{},9", item["kind"], item["events"]);
            assert!(
                row.starts_with(&named.unwrap_or_else(kind)),
                "{row}\n{item}"
            );
        }
        let cursor = page["next"].as_str().unwrap();
        assert_eq!(
            more,
            [format!(
                "more: 100 rows printed; next page: --cursor {cursor}"
            )]
        );

        let (rest, more) = file(&[args, &["--cursor", cursor]].concat(), &env);
        assert_eq!((rest.len(), more.len()), (21, 0), "{args:?}");
        assert_eq!(rest[0], first[0]);
        let (all, more) = file(&[args, &["--all"]].concat(), &env);
        assert!(more.is_empty(), "{args:?}: {more:?}");
        assert_eq!(all, [&first[..], &rest[1..]].concat(), "{args:?}");
        let (_, more) = file(&[args, &["--limit", "100", "-q"]].concat(), &env);
        assert!(more.is_empty(), "{args:?}: {more:?}");
    }
    for refused in [
        &["stats", "events", "--format", "csv", "--json"][..],
        &["relay", "list", "--candidates", "--format", "csv", "--json"],
        &[
            "stats",
            "relay",
            "wss://r001.example",
            "--format",
            "csv",
            "--json",
        ],
        &["stats", "events", "--format", "tsv", "--json"],
    ] {
        let out = bigbrotr(refused, &env, "");
        assert_eq!(
            out.status.code(),
            Some(2),
            "{refused:?}: {}",
            text(&out.stdout)
        );
        assert_eq!(problem(&out), "/docs/problems#usage", "{refused:?}");
    }
}
