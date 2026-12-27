//! `rank` of the binary on real engines (docs/spec/cli.md#rank).

use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use serde_json::{Value, json};

use super::common::terminal;
use super::pages::{self, Env, printed};
use super::{bigbrotr, config, env, problem, record, text};

const SEED: &str = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";

/// A record with no event, and the command of an installation with the seeds of `seeds`.
async fn installed(seeds: &[&str]) -> (TempDb, Env) {
    let db = record::database().await;
    let file = config(&db, "rank", &["wss://listed.example.net"], None);
    let seeds = json!(seeds);
    let text = std::fs::read_to_string(&file).unwrap() + &format!("[rank]\nseeds = {seeds}\n");
    std::fs::write(&file, text).unwrap();
    let env = env(&db, &file).await;
    (db, env)
}

/// What `args` shows on a terminal of 120 columns.
fn on_terminal(args: &[&str], env: &Env) -> String {
    let (code, said) = terminal::run(args, "", |command| {
        command
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .env("COLUMNS", "120");
    });
    assert_eq!(code, Some(0), "{args:?}: {said}");
    said
}

fn key(n: u8) -> [u8; 32] {
    [n; 32]
}

/// Four keys: 1 follows 2 and 3, 2 follows 3, 3 follows 1, and 4 follows 1.
fn four(run: u32) -> Ranking {
    let of = |n, score, rank| Ranked {
        pubkey: key(n),
        score,
        rank,
    };
    let keys = vec![
        of(1, 0.4, 100),
        of(3, 0.35, 87),
        of(2, 0.15, 0),
        of(4, 0.1, 0),
    ];
    let edges = [(1, 2), (1, 3), (2, 3), (3, 1), (4, 1)];
    Ranking::of(run, keys, edges.map(|(a, b)| (key(a), key(b))).to_vec())
}

// Property (`cli::v010_exit_codes`): with no seeds `rank` and `rank --from` exit 4 with the way to set them and the page
// of the guide on it; with seeds and no converged run they exit 1 with the state and the seconds to wait; an insert day,
// a key that is none, and `--from` beside what it does not take exit 2, each before any engine; a key outside the graph
// exits 4. Source of truth: docs/spec/cli.md#rank and #exit-codes, docs/spec/api.md#errors.
#[tokio::test]
async fn v010_exit_codes() {
    let from = ["rank", "--from", SEED];
    let (db, seedless) = installed(&[]).await;
    // What an earlier file with seeds left says nothing now.
    four(41).write(&db).await;
    let link = format!(
        "https://bigbrotr.com/docs/{}/setup#rank",
        env!("CARGO_PKG_VERSION").rsplit_once('.').unwrap().0
    );
    for args in [&["rank"][..], &from] {
        let out = bigbrotr(args, &seedless, "");
        let said = text(&out.stderr);
        assert_eq!((out.status.code(), &*text(&out.stdout)), (Some(4), ""));
        let words = "no ranking: set [rank] seeds, for example your own key";
        assert!(said.contains(words) && said.contains(&link), "{said}");
        let out = bigbrotr(&[args, &["--json"]].concat(), &seedless, "");
        assert_eq!(problem(&out), "/docs/problems#not-found");
    }

    let (db, env) = installed(&[SEED]).await;
    for args in [&["rank"][..], &from] {
        let out = bigbrotr(&[args, &["--json"]].concat(), &env, "");
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["type"], "/docs/problems#rank-unavailable");
        assert_eq!(doc["state"], "no_converged_run");
        // the first ranking comes with the first counted day: a text says when, and nothing is wrong
        let wait = doc["first_count"]["in_s"].as_u64().unwrap();
        assert_eq!(doc["retry_after_s"], wait);
        let said = text(&out.stderr);
        assert!(
            said.contains("ask again in ") && !said.contains("300 s"),
            "{said}"
        );
        let out = bigbrotr(args, &env, "");
        assert_eq!((out.status.code(), &*text(&out.stdout)), (Some(0), ""));
        let said = text(&out.stderr);
        assert!(said.starts_with("The first ranking"), "{said}");
    }
    // every read of a pipe says when; with `-q` nothing could say it, so a question without its answer is no success
    for args in [
        &["stats"][..],
        &["stats", "events"],
        &["coverage", "--by", "month"],
    ] {
        let out = bigbrotr(args, &env, "");
        let said = text(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {said}");
        assert_eq!(
            said.matches("query '{}' --count --by kind").count(),
            1,
            "{args:?}: {said}"
        );
    }
    // nothing was counted, so no word says that nothing matches
    let mut wrong = Vec::new();
    for args in [&["coverage"][..], &["coverage", "--by", "month"]] {
        let out = bigbrotr(args, &env, "");
        let said = text(&out.stderr);
        if said.contains("no relay and no month matches") {
            wrong.push(format!("{args:?}: {said}"));
        }
    }
    let out = bigbrotr(&["-q", "coverage"], &env, "");
    if out.status.code() == Some(0) {
        wrong.push(format!("-q coverage: exit 0, {:?}", text(&out.stderr)));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // the command that they name runs, also on a record with no event
    let out = bigbrotr(&["query", "{}", "--count", "--by", "kind"], &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    for args in [
        &["-q", "stats", "events"][..],
        &["-q", "coverage", "--by", "month"],
    ] {
        let out = bigbrotr(args, &env, "");
        assert_eq!((out.status.code(), &*text(&out.stdout)), (Some(1), ""));
        let said = text(&out.stderr);
        assert!(
            said.contains("the first full day is counted at ")
                && said.contains("query '{}' --count --by kind"),
            "{args:?}: {said}"
        );
    }
    // a terminal has the text that says it
    for args in [
        &["-q", "stats", "events"][..],
        &["-q", "coverage", "--by", "month"],
    ] {
        let said = on_terminal(args, &env);
        assert!(
            said.contains("query '{}' --count --by kind"),
            "{args:?}: {said}"
        );
    }
    let day = record::now_ms() / 86_400_000 - 1;
    record::closed(&db, day.unsigned_abs()).await;
    for args in [&["rank"][..], &from] {
        let out = bigbrotr(&[args, &["--json"]].concat(), &env, "");
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            (&doc["first_count"], &doc["retry_after_s"]),
            (&Value::Null, &json!(300))
        );
        assert!(text(&out.stderr).contains("ask again in 300 s"), "{doc}");
    }
    four(41).write(&db).await;
    let out = bigbrotr(&["rank", SEED], &env, "");
    assert_eq!(out.status.code(), Some(4));
    assert!(text(&out.stderr).contains("not in the graph of run 41"));
    let out = bigbrotr(&from, &env, "");
    assert_eq!(out.status.code(), Some(4));

    // no engine answers here
    let mut nowhere = env.clone();
    for (_, url) in nowhere.iter_mut().filter(|(k, _)| k.ends_with("_URL")) {
        *url = "http://127.0.0.1:1".to_owned();
    }
    for (args, of) in [
        (vec!["rank", "--as-of", "2026-12-09"], "cut-not-kept"),
        (
            vec!["rank", "--from", SEED, "--as-of", "2026-12-09"],
            "cut-not-kept",
        ),
        (vec!["rank", "notakey"], "usage"),
        (vec!["rank", "--from", "notakey"], "usage"),
        (vec!["rank", SEED, "--from", SEED], "usage"),
        (vec!["rank", "--from", SEED, "--all"], "usage"),
        (vec!["rank", "--from", SEED, "--limit", "1001"], "usage"),
        (vec!["rank", "--min-rank", "101"], "usage"),
        (vec!["rank", "--limit", "0"], "usage"),
    ] {
        let out = bigbrotr(&[&args[..], &["--json"]].concat(), &nowhere, "");
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(problem(&out), format!("/docs/problems#{of}"), "{args:?}");
    }
    let out = bigbrotr(&["rank", "--limit", "501", "--json"], &env, "");
    assert_eq!(
        (out.status.code(), &*problem(&out)),
        (Some(2), "/docs/problems#invalid-filter")
    );
}

// Property (`cli::rank_from_same_text`): two estimates from one key over one run print the same bytes, as text and as
// JSON; the text has the run, the walks and the meaning, and the keys are those that a walk from the key reaches, each
// with its share of the visits. A pipe has the rows alone. Source of truth: the reachable keys of the graph written
// here, and the documents.
#[tokio::test]
async fn rank_from_same_text() {
    let (db, env) = installed(&[SEED]).await;
    four(41).write(&db).await;
    let from = hex::encode(key(4));
    let args = ["rank", "--from", &from];
    let shown = printed(&args, &env);
    assert_eq!(shown, printed(&args, &env));
    let json = [&args[..], &["--json"]].concat();
    let text_of_doc = printed(&json, &env);
    assert_eq!(text_of_doc, printed(&json, &env));
    let doc: Value = serde_json::from_str(&text_of_doc).unwrap();
    let items = doc["items"].as_array().unwrap();
    assert_eq!((&doc["run"]["run"], items.len()), (&json!(41), 4));
    let total: f64 = items.iter().map(|i| i["score"].as_f64().unwrap()).sum();
    assert!((total - 1.0).abs() < 1e-9, "{doc}");
    // nobody follows the key 4, so a walk is there only when it begins: at 1 of 1 / (1 - 0.85) visits
    let own = items.iter().find(|i| i["pubkey"] == from).unwrap();
    assert!(
        (own["score"].as_f64().unwrap() - 0.15).abs() < 0.001,
        "{own}"
    );
    // as printed: a reader of JSON can lose the last digit of a number
    let rows = shown.lines().map(|line| {
        let cells: Vec<&str> = line.split('\t').collect();
        let [position, rank, pubkey, score] = cells[..] else {
            panic!("{line}")
        };
        format!(
            "{{\"pubkey\":\"{pubkey}\",\"position\":{position},\"rank\":{rank},\"score\":{score}}}"
        )
    });
    let rows = rows.collect::<Vec<_>>().join(",");
    assert!(
        text_of_doc.contains(&format!("\"items\":[{rows}]")),
        "{text_of_doc}"
    );
    let out = bigbrotr(&args, &env, "");
    let said = text(&out.stderr);
    for part in [
        "meaning\tThe personalized PageRank",
        "run\t41 of insert day 2026-12-09",
        "walks\t1000000\t",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert_eq!(printed(&["rank", "--from", &from, "-q"], &env), shown);

    let said = on_terminal(&args, &env);
    let at = |words: &str| {
        said.find(words)
            .unwrap_or_else(|| panic!("{words}: {said}"))
    };
    assert!(at("personalized PageRank") < at("41 of insert day 2026-12-09"));
    assert!(at("41 of insert day 2026-12-09") < at("1,000,000"));
    assert!(
        at("1,000,000") < at(items[0]["pubkey"].as_str().unwrap()),
        "{said}"
    );
}

// Property: the text of `rank` has the run before any key, `--all` walks every key once, `--min-rank` keeps those with
// the rank, and a pipe has the rows alone, the run on stderr once. Source of truth: the run written here.
#[tokio::test]
async fn the_run_before_any_key() {
    let (db, env) = installed(&[SEED]).await;
    four(41).write(&db).await;
    let all = ["rank", "--limit", "3", "--all"];
    let pages = pages::pages(&all[..3], &env, "bigbrotr.rank/1");
    assert_eq!(pages::sizes(&pages), [3, 1]);
    let by_position = [1, 3, 2, 4].map(|n| hex::encode(key(n)));
    let keys: Vec<Value> = pages::items(&pages)
        .iter()
        .map(|i| i["pubkey"].clone())
        .collect();
    assert_eq!(keys, by_position.each_ref().map(|k| json!(k)));
    let out = bigbrotr(&all, &env, "");
    let shown = text(&out.stdout);
    assert_eq!(shown.lines().count(), 4, "{shown}");
    let said = text(&out.stderr);
    let run = "run\t41 of insert day 2026-12-09\t";
    assert_eq!(said.matches(run).count(), 1, "{said}");
    assert!(
        said.contains("graph\t4 nodes\t4 with a stored list\t0 with no out-edge\t5 edges"),
        "{said}"
    );
    let some = printed(&["rank", "--min-rank", "80"], &env);
    let keys: Vec<&str> = some
        .lines()
        .map(|l| l.split('\t').nth(2).unwrap())
        .collect();
    assert_eq!(keys, by_position[..2]);
    let one = printed(&["rank", &by_position[1]], &env);
    assert!(
        one.starts_with(&format!("2\t87\t{}\t0.35\t", by_position[1])),
        "{one}"
    );

    let screen = on_terminal(&["rank"], &env);
    let at = |words: &str| {
        screen
            .find(words)
            .unwrap_or_else(|| panic!("{words}: {screen}"))
    };
    for part in [
        "41 of insert day 2026-12-09",
        "4 nodes",
        "4 with a stored list",
        "0 with no out-edge",
        "5 edges",
    ] {
        assert!(at(part) < at(&by_position[0]), "{part}: {screen}");
    }
}
