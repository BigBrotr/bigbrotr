//! The ranking (docs/spec/api.md#res-rank): the newest converged run with its keys, and an estimate from one key.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::num::NonZeroUsize;

use bigbrotr_core::doc::{Cost, MissingWord, RankDoc, RankedKey};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::rank::{self, Edge, OutGraph, WALKS};
use bigbrotr_core::{Kind, Level, PubKey, nip19};
use bigbrotr_query::{By, CoverageFilter, Query, RankAsk, ReadError, walk};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{CUT, Ranked, Ranking};
use serde_json::{Value, json};

use common::fixture::quote;
use common::{
    ANSWER, INS, T0, anonymous, budget, database, done, maintain_says, query, query_storing, run,
    too_broad,
};

/// A key of the second fixture: in another byte order than `key`.
fn other(n: u8) -> [u8; 32] {
    [200 - n; 32]
}

/// `cursor` with another key in it, as a person who changes one by hand makes it.
async fn forged(db: &TempDb, cursor: &str, run: u32, position: u32) -> String {
    let base64 = async |sql: String| -> String {
        let made = db.clickhouse().query(&sql).fetch_one().await;
        made.unwrap()
    };
    let text = base64(format!("SELECT base64URLDecode('{cursor}')")).await;
    let mut json: Value = serde_json::from_str(&text).unwrap();
    assert!(json["k"].is_array(), "{json}");
    json["k"] = json!([run, position]);
    let text = base64(format!("SELECT base64URLEncode('{json}')")).await;
    text.trim_end_matches('=').to_owned()
}

fn key(n: u8) -> [u8; 32] {
    let mut key = [n.wrapping_mul(37); 32];
    key[31] = n;
    key
}

/// 12 keys of a graph where 5 score above 1 / 12, two pairs of them with one score each. The rank of a key is made up:
/// it falls with the position and is 0 below the floor.
fn small(run: u32) -> Ranking {
    let scores = [
        (0.30, 100),
        (0.17, 61),
        (0.17, 61),
        (0.10, 16),
        (0.10, 16),
        (0.03, 0),
        (0.03, 0),
        (0.03, 0),
        (0.02, 0),
        (0.02, 0),
        (0.02, 0),
        (0.01, 0),
    ];
    let keys = (1..).zip(scores);
    let keys: Vec<Ranked> = keys
        .map(|(n, (score, rank))| Ranked {
            pubkey: key(n),
            score,
            rank,
        })
        .collect();
    let edges = (2..=12)
        .map(|n| (key(n), key(1)))
        .chain([(key(1), key(2)), (key(3), key(2))]);
    Ranking::of(run, keys, edges.collect())
}

/// The items that a direct order of the rows of the fixture gives.
fn items(ranking: &Ranking) -> Vec<RankedKey> {
    let edges = &ranking.edges;
    let followers = |key: [u8; 32]| edges.iter().filter(|(_, to)| *to == key).count();
    let of = |(position, key): (u32, Ranked)| RankedKey {
        pubkey: hex::encode(key.pubkey),
        name: None,
        position,
        rank: key.rank,
        score: key.score,
        followers: Some(u32::try_from(followers(key.pubkey)).unwrap()),
    };
    (1..).zip(ranking.by_position()).map(of).collect()
}

async fn page(q: &Query, ask: &RankAsk, limit: u16, after: Option<&str>) -> RankDoc {
    q.rank(ask, limit, after, ANSWER).await.unwrap()
}

async fn refusal(q: &Query, ask: &RankAsk, after: Option<&str>) -> (u16, u8, Value) {
    let e = q.rank(ask, 5, after, ANSWER).await.unwrap_err();
    let problem = serde_json::to_value(e.problem()).unwrap();
    (e.problem().status, e.exit_code(), problem)
}

// Property (`rank::followers_that_are_not_known`): with the follow lists at `meta` or at `skip`, or stored at `meta` in
// an earlier period, no key of the list has a number of followers, and the document has the word; the position, the
// rank and the score stand. Source of truth: docs/spec/statistics.md#not-known, and the levels written here.
#[tokio::test]
async fn followers_that_are_not_known() {
    let db = database().await;
    let ranking = small(7);
    ranking.write(&db).await;
    let of = |level| KindPolicy::new(&[(Selector::Kind(Kind(3)), level)], Level::Full).unwrap();
    let was_meta = "INSERT INTO config_log (at, provenance, levels, since) VALUES \
                    (1, 'all', '{\"default\":\"full\",\"3\":\"meta\"}', 0), (2, 'all', '{\"default\":\"full\"}', 0)";
    for (level, period, word) in [
        (Level::Meta, None, MissingWord::NotMeasured),
        (Level::Skip, None, MissingWord::NotCollected),
        (Level::Full, Some(was_meta), MissingWord::NotMeasured),
    ] {
        if let Some(period) = period {
            run(&db, period).await;
        }
        let q = query_storing(&db, of(level)).await.ranking(true);
        let doc = page(&q, &RankAsk::default(), 100, None).await;
        // no profile is stored, and the statistics of the day are not there
        let words = [
            ("items.followers", word),
            ("seed_names", MissingWord::NotYet),
            ("items.name", MissingWord::NotYet),
        ];
        assert_eq!(
            doc.missing.0,
            words.map(|(path, word)| (path.to_owned(), word))
        );
        let mut want = items(&ranking);
        want.iter_mut().for_each(|item| item.followers = None);
        assert_eq!(doc.items, want, "{level:?}");
    }
}

// Property (`rank::list_document`): with an older converged run and a newer one that did not converge, the document has
// the fields of the older run and its keys by position, equal scores by key; `pubkey` and `min_rank` take their part of
// it and `as_of` is refused with the page on the method; a caller without a token reads the same document. Source of
// truth: the rows of the fixture, ordered here, and docs/spec/api.md#res-rank.
#[tokio::test]
async fn list_document() {
    let db = database().await;
    let run = small(7);
    run.write(&db).await;
    Ranking {
        converged: false,
        as_of: CUT + 1,
        ..small(8)
    }
    .write(&db)
    .await;
    let q = query(&db).await.ranking(true);

    let all = RankAsk::default();
    let doc = page(&q, &all, 100, None).await;
    assert_eq!(doc.items, items(&run));
    assert_eq!(doc.page.next, None);
    let mut head = serde_json::to_value(&doc).unwrap();
    for left in [
        "items",
        "seeds_hash",
        "as_of_ms",
        "started_ms",
        "ended_ms",
        "l1",
        "cost",
    ] {
        assert!(
            head.as_object_mut().unwrap().remove(left).is_some(),
            "{left}"
        );
    }
    let seed = nip19::encode(&nip19::Input::Author(PubKey(key(1))));
    let expected = json!({
        "format": "bigbrotr.rank/1", "run": 7, "as_of": "2026-12-09", "seeds": [seed], "seed_names": [null],
        "missing": { "seed_names": "not_yet", "items.name": "not_yet" }, "failed": null, "algorithm": 1, "nodes": 12,
        "listed": 12, "dangling": 0, "edges": 13, "aged_lists": 2, "passes": 41, "converged": true, "floor": 5,
        "max_score": 0.3, "next": null, "plan": "rank", "links": { "self": "/v1/rank" }
    });
    assert_eq!(head, expected);

    let one = RankAsk {
        pubkey: Some(PubKey(key(6))),
        ..all.clone()
    };
    let doc = page(&q, &one, 100, None).await;
    let six = items(&run)
        .into_iter()
        .find(|item| item.pubkey == hex::encode(key(6)));
    assert_eq!(
        (doc.run, doc.items, doc.page.next),
        (7, Vec::from_iter(six), None)
    );
    for (least, n) in [
        (0, 12),
        (1, 5),
        (16, 5),
        (17, 3),
        (61, 3),
        (62, 1),
        (100, 1),
    ] {
        let ask = RankAsk {
            min_rank: Some(least),
            ..all.clone()
        };
        assert_eq!(
            page(&q, &ask, 100, None).await.items,
            items(&run)[..n],
            "{least}"
        );
        let both = RankAsk {
            min_rank: Some(least),
            ..one.clone()
        };
        let n = usize::from(least == 0);
        assert_eq!(page(&q, &both, 100, None).await.items.len(), n, "{least}");
    }

    let (status, exit, problem) = refusal(
        &q,
        &RankAsk {
            as_of: Some(CUT),
            ..all.clone()
        },
        None,
    )
    .await;
    assert_eq!((status, exit), (422, 2));
    assert_eq!(
        (&problem["type"], &problem["as_of"], &problem["methods"]),
        (
            &json!("/docs/problems#cut-not-kept"),
            &json!("2026-12-09"),
            &json!("/docs/methods#rank")
        ),
        "{problem}"
    );
    let (status, exit, problem) = refusal(
        &q,
        &RankAsk {
            pubkey: Some(PubKey([9; 32])),
            ..all.clone()
        },
        None,
    )
    .await;
    assert_eq!((status, exit, &problem["what"]), (404, 4, &json!("author")));
    assert!(
        problem["detail"]
            .as_str()
            .unwrap()
            .starts_with("not in the graph of run 7")
    );

    let visitor = anonymous(&db).await.ranking(true);
    let mut both = [
        page(&q, &all, 5, None).await,
        page(&visitor, &all, 5, None).await,
    ];
    for doc in &mut both {
        doc.page.as_of_ms = 0;
        doc.page.cost = Cost::default();
    }
    assert_eq!(both[0], both[1]);
}

/// Stores a profile of `author` with this content, whose id is `id` 32 times, and puts it into `current`.
async fn profile(db: &TempDb, author: [u8; 32], (at, id): (u64, u8), level: &str, content: &str) {
    let (author, id) = (hex::encode(author), hex::encode([id; 32]));
    let content = quote(content);
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
             (0, unhex('{author}'), {at}, unhex('{id}'), unhex(repeat('00', 64)), [], {content}, 1, '{level}', {INS})"
        ),
        format!(
            "INSERT INTO current SELECT 0, unhex('{author}'), '', ({at}, bitNot(toFixedString(unhex('{id}'), 32))), 1"
        ),
    ] {
        run(db, &sql).await;
    }
}

// Property: each key has the name of its current profile, the newest one and at one time that with the lowest id, on one
// line of 64 characters and as its author wrote it, and so have the seeds and the keys of an estimate; a key with no
// profile, and with one that is no JSON object or has no name, has none; the name in one stored without its content is not
// known. An author whom a person removes has no name from the start of the removal on, but by a later profile. The word of
// a name that is not known says why, and a read of the names that does not fit leaves the ranking whole. Source of truth:
// the profiles written here, docs/spec/api.md#declared-name and docs/spec/data.md#stays-removed.
#[tokio::test]
async fn declared_names() {
    let db = database().await;
    small(7).write(&db).await;
    let hostile = "<b>x</b> \\u202ey \\u001b[31m \\n z";
    let long = "é".repeat(65);
    for (n, version, level, content) in [
        (1, (T0, 0x10), "full", r#"{"name":"old"}"#.to_owned()),
        (1, (T0 + 1, 0x11), "full", r#"{"name":"mara"}"#.to_owned()),
        (2, (T0, 0x20), "full", format!(r#"{{"name":"{hostile}"}}"#)),
        (3, (T0, 0x30), "full", r#"{"about":"no name"}"#.to_owned()),
        (5, (T0, 0x50), "full", format!(r#"{{"name":"{long}"}}"#)),
        (6, (T0, 0x60), "full", r#"{"name":"gone"}"#.to_owned()),
        (7, (T0, 0x70), "full", "mara".to_owned()),
        (8, (T0, 0x81), "full", r#"{"name":"higher"}"#.to_owned()),
        (8, (T0, 0x80), "full", r#"{"name":"lower"}"#.to_owned()),
        (9, (T0, 0x90), "lean", String::new()),
    ] {
        profile(&db, key(n), version, level, &content).await;
    }
    let q = query(&db).await.ranking(true);
    let all = RankAsk::default();
    let names = async |q: &Query| {
        let doc = page(q, &all, 100, None).await;
        assert_eq!(doc.seed_names, [Some("mara".to_owned())]);
        assert_eq!(doc.items.len(), 12);
        // of the keys 1 to 12, whatever their positions are
        let of = (1..=12).map(|n| {
            let own = hex::encode(key(n));
            let item = doc.items.iter().find(|item| item.pubkey == own);
            item.unwrap().name.clone()
        });
        (
            of.collect::<Vec<_>>(),
            serde_json::to_value(&doc.missing).unwrap(),
        )
    };
    let cut = "é".repeat(64) + "…";
    let want = |sixth: Option<&str>| {
        let first = [
            Some("mara"),
            Some("<b>x</b> \u{202e}y \u{1b}[31m z"),
            None,
            None,
            Some(&*cut),
            sixth,
            None,
            Some("lower"),
        ];
        let of = first.into_iter().chain([None; 4]);
        of.map(|name| name.map(str::to_owned)).collect::<Vec<_>>()
    };
    let not_yet = json!({ "items.name": "not_yet" });
    assert_eq!(names(&q).await, (want(Some("gone")), not_yet));
    done(&db, "current", INS, "ok").await;
    // the profile of 9 came while the kind was at `lean`: its name is not known, whatever the level is now
    let bare = json!({ "items.name": "not_measured" });
    assert_eq!(names(&q).await, (want(Some("gone")), bare));
    profile(&db, key(9), (T0 + 1, 0x91), "full", r#"{"about":"none"}"#).await;
    assert_eq!(names(&q).await, (want(Some("gone")), json!({})));

    let walked = q.walked(ANSWER).await.unwrap()[0];
    let graph = q.out_graph(walked).await.unwrap();
    let source = q.walk_source(walked, PubKey(key(3)), ANSWER).await.unwrap();
    let walks = walk(graph, walked, source, 100).await.unwrap();
    let doc = q.estimated(&walks, ANSWER).await.unwrap();
    // the walks from 3 reach 1, 2 and 3 (`small`)
    let mut found: Vec<Option<String>> = doc.items.into_iter().map(|item| item.name).collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [None, want(None)[1].clone(), Some("mara".to_owned())]
    );
    assert!(doc.missing.0.is_empty());

    let removed = format!(
        "INSERT INTO prune_log (id, at, what, arg, state, updated) \
         VALUES (1, fromUnixTimestamp({}), 'author', '\"{}\"', 'running', now64(3))",
        T0 + 10,
        hex::encode(key(6))
    );
    run(&db, &removed).await;
    assert_eq!(names(&q).await, (want(None), json!({})));
    profile(&db, key(6), (T0 + 11, 0x61), "full", r#"{"name":"back"}"#).await;
    assert_eq!(names(&q).await, (want(Some("back")), json!({})));

    let skipped = json!({ "items.followers": "not_collected", "items.name": "not_collected" });
    for (level, words) in [
        (Level::Skip, skipped),
        (Level::Lean, json!({ "items.name": "not_measured" })),
    ] {
        let of = query_storing(&db, KindPolicy::all(level)).await;
        let (_, missing) = names(&of.ranking(true)).await;
        assert_eq!(missing, words);
    }

    // so many other profiles that a look for these keys reads more rows than the request may
    run(
        &db,
        "INSERT INTO current SELECT 0, SHA256(toString(number)), '', (1, toFixedString(repeat('x', 32), 32)), 1 \
         FROM numbers(20000)",
    )
    .await;
    let doc = q.rank(&all, 100, None, budget(2_000)).await.unwrap();
    assert_eq!((doc.items.len(), &doc.seed_names), (12, &vec![None]));
    assert!(doc.items.iter().all(|item| item.name.is_none()));
    let over = json!({ "seed_names": "over_budget", "items.name": "over_budget" });
    assert_eq!(serde_json::to_value(&doc.missing).unwrap(), over);
}

// Property: a page passes over the position of an author who was removed and whom nobody follows, and the walk goes on
// after it, also where a page would have no other key. Source of truth: the rows of the fixture without that key.
#[tokio::test]
async fn a_walk_passes_over_a_removed_key() {
    let db = database().await;
    let run_7 = small(7);
    run_7.write(&db).await;
    let mut left = items(&run_7);
    left.retain(|key| ![8, 11].contains(&key.position));
    run(&db, "DELETE FROM rank WHERE position IN (8, 11)").await;
    let q = query(&db).await.ranking(true);
    for limit in [1, 2, 3, 7, 10, 12] {
        let (mut found, mut after) = (Vec::new(), None);
        loop {
            let doc = page(&q, &RankAsk::default(), limit, after.as_deref()).await;
            found.extend(doc.items);
            after = doc.page.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(found, left, "{limit}");
    }
}

// Property: a walk of every page size gives each key once, over the end of the keys above 1 / nodes too. A walk that
// began before a newer run came ends in its own run, and is refused when that run is gone; so are a cursor whose
// position no page gave, one cut by hand and one of another filter. Source of truth: the rows of the fixtures.
#[tokio::test]
async fn a_walk_stays_in_its_run() {
    let db = database().await;
    let old = small(7);
    old.write(&db).await;
    let q = query(&db).await.ranking(true);
    let all = RankAsk::default();
    let walk = async |ask: &RankAsk, limit: u16, first: Option<String>| {
        let (mut found, mut runs, mut after) = (Vec::new(), Vec::new(), first);
        loop {
            let doc = page(&q, ask, limit, after.as_deref()).await;
            assert!(doc.items.len() <= usize::from(limit));
            found.extend(doc.items);
            runs.push(doc.run);
            after = doc.page.next;
            if after.is_none() {
                runs.dedup();
                return (found, runs);
            }
        }
    };
    for limit in [1, 2, 4, 5, 6, 11, 12] {
        assert_eq!(
            walk(&all, limit, None).await,
            (items(&old), vec![7]),
            "{limit}"
        );
    }
    let above = RankAsk {
        min_rank: Some(16),
        ..all.clone()
    };
    assert_eq!(
        walk(&above, 2, None).await,
        (items(&old)[..5].to_vec(), vec![7])
    );

    let next = page(&q, &all, 5, None).await.page.next.unwrap();
    let mut new = small(9);
    new.keys.reverse();
    for (n, key) in (1..).zip(&mut new.keys) {
        key.pubkey = other(n);
    }
    new.edges = Vec::new();
    new.write(&db).await;
    assert_eq!(walk(&all, 5, None).await, (items(&new), vec![9]));
    assert_eq!(
        walk(&all, 5, Some(next.clone())).await,
        (items(&old)[5..].to_vec(), vec![7])
    );

    let mismatch = json!("/docs/problems#cursor-filter-mismatch");
    let (status, _, problem) = refusal(&q, &above, Some(&next)).await;
    assert_eq!((status, &problem["type"]), (400, &mismatch));
    // a cut cursor, and one that says a position after the last
    let cut = &next[..next.len() - 3];
    let far = forged(&db, &next, 9, 40).await;
    let zero = forged(&db, &next, 9, 0).await;
    for bad in [cut, "", "é", &far, &zero] {
        let (status, exit, problem) = refusal(&q, &all, Some(bad)).await;
        assert_eq!((status, exit), (400, 2), "{bad}: {problem}");
    }
    run(
        &db,
        "ALTER TABLE rank_runs DELETE WHERE run = 7 SETTINGS mutations_sync = 2",
    )
    .await;
    let (status, _, problem) = refusal(&q, &all, Some(&next)).await;
    assert_eq!((status, &problem["type"]), (400, &mismatch));
}

// Property (`rank::states`): with no seeds, also where an earlier file had some and left its run, the answer is
// `404 not-found` with the text and the steps that set them; with seeds and no converged run it is
// `503 rank-unavailable` with the state, the last run of the record, whatever maintain says of it, and the seconds to wait:
// before the first counted day the whole
// time to it, 300 s while it is being counted and once a day is counted; with a graph over the bound it names its
// nodes, its edges, the need and the bound; after a run whose keys are gone it says that the ranking is computed anew and
// after what. Source of truth: docs/spec/api.md#res-rank and the rows written here.
#[tokio::test]
async fn states() {
    let db = database().await;
    let q = query(&db).await.ranking(true);
    let all = RankAsk::default();
    // A record of a day to come, one of a day that has ended, then a counted day. `date -u -d "2099-03-01 00:30" +%s`
    // gives 4,076,008,200.
    let began = async |at: &str| {
        run(&db, "TRUNCATE TABLE config_log").await;
        let values = format!("('{at}', unhex(repeat('00', 32)), 'all', '{{}}')");
        run(
            &db,
            &format!(
                "INSERT INTO config_log (at, config_hash, provenance, levels) VALUES {values}"
            ),
        )
        .await;
    };
    for (record, at_ms) in [
        ("2099-02-28 13:00:00", json!(4_076_008_200_000_i64)),
        ("2026-12-01 13:00:00", Value::Null),
    ] {
        began(record).await;
        let (status, exit, problem) = refusal(&q, &all, None).await;
        assert_eq!((status, exit), (503, 1));
        assert_eq!(
            (&problem["type"], &problem["state"], &problem["last"]),
            (
                &json!("/docs/problems#rank-unavailable"),
                &json!("no_converged_run"),
                &Value::Null
            ),
            "{problem}"
        );
        assert!(problem.get("over").is_none(), "{problem}");
        let first = &problem["first_count"];
        assert_eq!(first["at_ms"], at_ms, "{problem}");
        assert_eq!(problem["retry_after_s"], first["in_s"], "{problem}");
        if at_ms.is_null() {
            assert_eq!(first["in_s"], 300, "{problem}");
        }
    }
    let counted = "INSERT INTO derived_state (tbl, done_ins, epoch, canon, canon_removed, kept_months, state, updated) \
                   VALUES ('kind_day', 20788, 1, 0, NULL, [], 'ok', now64(3))";
    run(&db, counted).await;
    let (_, _, problem) = refusal(&q, &all, None).await;
    assert!(problem.get("first_count").is_none(), "{problem}");
    assert_eq!(problem["retry_after_s"], 300, "{problem}");

    // a run says that days were counted: with none now, as after a restore, it is no first day
    run(&db, "TRUNCATE TABLE derived_state").await;
    let cut = "INSERT INTO rank_runs (run, as_of, passes, converged) VALUES (2, toUInt16(toDate('2026-12-09')), 500, 0)";
    run(&db, cut).await;
    let last = json!({"run": 2, "as_of": "2026-12-09", "passes": 500, "converged": false});
    // before maintain has read the runs, and after
    for row in [
        Value::Null,
        json!({"state": "no_converged_run", "in_force": null, "last": last, "over": null}),
    ] {
        maintain_says(&db, &row).await;
        let (status, _, problem) = refusal(&q, &all, None).await;
        assert_eq!(
            (status, &problem["state"], &problem["last"]),
            (503, &json!("no_converged_run"), &last),
            "{problem}"
        );
        assert_eq!(problem["retry_after_s"], 3600);
        assert!(problem.get("first_count").is_none(), "{problem}");
    }

    let over = json!({"as_of": "2026-12-10", "nodes": 600, "edges": 900, "need_bytes": 18000, "bound_bytes": 17999});
    maintain_says(
        &db,
        &json!({"state": "over_memory_bound", "in_force": null, "last": last, "over": over}),
    )
    .await;
    let (status, _, problem) = refusal(&q, &all, None).await;
    assert_eq!(
        (status, &problem["state"], &problem["over"]),
        (503, &json!("over_memory_bound"), &over)
    );
    let detail = problem["detail"].as_str().unwrap();
    for number in ["600", "900", "18000", "17999", "2026-12-10"] {
        assert!(detail.contains(number), "{number}: {detail}");
    }
    // The same answer to a request for one key.
    let one = RankAsk {
        pubkey: Some(PubKey(key(1))),
        ..all.clone()
    };
    assert_eq!(refusal(&q, &one, None).await.0, 503);

    // A run whose keys are gone, as after a restore; the row of maintain is from before it until its first tick, or says
    // nothing yet.
    small(3).write(&db).await;
    run(&db, "ALTER TABLE rank DROP PARTITION 3").await;
    let run_3 =
        |passes: u16| json!({"run": 3, "as_of": "2026-12-09", "passes": passes, "converged": true});
    // the fixture has 41 passes
    let (last, said) = (run_3(41), run_3(80));
    let row = |state: &str, in_force: Value| json!({"state": state, "in_force": in_force, "last": said, "over": null, "due_ms": null});
    for row in [
        row("ready", json!(3)),
        row("computed_anew", Value::Null),
        Value::Null,
    ] {
        maintain_says(&db, &row).await;
        for ask in [&all, &one] {
            let (status, exit, problem) = refusal(&q, ask, None).await;
            assert_eq!((status, exit), (503, 1));
            assert_eq!(
                (
                    &problem["state"],
                    &problem["last"],
                    &problem["retry_after_s"]
                ),
                (&json!("computed_anew"), &last, &json!(300)),
                "{problem}"
            );
            let detail = problem["detail"].as_str().unwrap();
            assert!(
                detail.contains("computed anew: the keys of run 3"),
                "{detail}"
            );
        }
    }

    small(4).write(&db).await;
    assert_eq!(page(&q, &all, 5, None).await.run, 4);
    let none = query(&db).await;
    for ask in [&all, &one] {
        let (status, exit, problem) = refusal(&none, ask, None).await;
        assert_eq!(
            (status, exit, &problem["what"]),
            (404, 4, &json!("ranking"))
        );
        let detail = problem["detail"].as_str().unwrap();
        assert_eq!(
            detail,
            "no ranking: set [rank] seeds, for example your own key"
        );
        let fix = problem["fix"].as_array().unwrap();
        assert!(
            fix.iter().any(|step| step == "bigbrotr config env"),
            "{fix:?}"
        );
    }
}

// Property: a page of the first keys of a large run reads the keys above 1 / nodes and no other, one key and the keys of
// an estimate from it read a few granules, and a page that does not fit the budget of the caller is refused with a way out.
// Source of truth: `read_rows` of the statements, and the number of rows written here.
#[tokio::test]
async fn a_page_reads_its_part() {
    let db = database().await;
    // 100,000 keys in the order of their nodes, of which each hundredth scores above 1 / 100,000
    run(&db, "INSERT INTO rank WITH number % 100 = 0 AS is_above \
              SELECT 5, NOT is_above, toFixedString(unhex(leftPad(hex(number), 8, '0')), 32), \
              number, if(is_above, 0.0005, 0.000005), if(is_above, 40, 0), \
              if(is_above, intDiv(number, 100) + 1, 1000 + number - intDiv(number, 100)), 0, 0, 0, 0, 0, 0, 0 \
              FROM numbers(100000)").await;
    run(&db, "INSERT INTO rank_runs SELECT 5, 20796, now64(3), now64(3), [], toFixedString('', 32), 1, 100000, 100000, 0, \
              2, 0, 9, 0, 1, 1000, 0.0005, toFixedString('', 32)").await;
    run(
        &db,
        "INSERT INTO rank_edges VALUES (5, 7700, 60001), (5, 60001, 60002)",
    )
    .await;
    let q = query(&db).await.ranking(true);
    let all = RankAsk::default();
    let few = budget(3 * 1024);
    let doc = q.rank(&all, 500, None, few).await.unwrap();
    let doc = q
        .rank(&all, 499, doc.page.next.as_deref(), few)
        .await
        .unwrap();
    assert_eq!(doc.items.last().unwrap().position, 999);
    let mut one = [0; 32];
    one[..4].copy_from_slice(&7_700_u32.to_be_bytes());
    let one = RankAsk {
        pubkey: Some(PubKey(one)),
        ..all.clone()
    };
    assert_eq!(
        q.rank(&one, 1, None, few).await.unwrap().items[0].position,
        78
    );
    let walked = q.walked(few).await.unwrap()[0];
    let source = q
        .walk_source(walked, one.pubkey.unwrap(), few)
        .await
        .unwrap();
    let graph = q.out_graph(walked).await.unwrap();
    let walks = walk(graph, walked, source, 100).await.unwrap();
    assert_eq!(q.estimated(&walks, few).await.unwrap().items.len(), 3);
    let deep = q
        .rank(&all, 5, doc.page.next.as_deref(), few)
        .await
        .unwrap_err();
    assert_eq!(too_broad(&deep).1[0], "add min_rank");
}

// Property: the graph of a run in memory has the edges of the run, and the document of the walks over it is that of
// `core::rank::walks` over the pairs of the fixture, by visits and then by key. A key outside the graph is refused with
// the run. Source of truth: the pairs of the fixture, and the scale of docs/spec/statistics.md#rank computed here.
#[tokio::test]
async fn estimate_document() {
    let db = database().await;
    let fixture = small(7);
    fixture.write(&db).await;
    let q = query(&db).await.ranking(true);
    let walked = q.walked(ANSWER).await.unwrap()[0];
    let graph = q.out_graph(walked).await.unwrap();
    let source = q.walk_source(walked, PubKey(key(3)), ANSWER).await.unwrap();
    let walks = walk(graph, walked, source, 100).await.unwrap();
    let doc = q.estimated(&walks, ANSWER).await.unwrap();

    let pairs = fixture
        .pairs()
        .into_iter()
        .map(|(source, target)| Edge { source, target });
    let direct = OutGraph::from_pairs(12, pairs).unwrap();
    let one = NonZeroUsize::MIN;
    let direct = rank::walks(&direct, source, 7, WALKS, one, || true)
        .unwrap()
        .unwrap();
    let nodes = fixture.by_node();
    let mut expected: Vec<(f64, [u8; 32])> = (0..12)
        .map(|node| (direct.score(node), nodes[usize::try_from(node).unwrap()]))
        .filter(|(score, _)| *score > 0.0)
        .collect();
    expected.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap().then(a.1.cmp(&b.1)));
    let max = expected[0].0;
    let items: Vec<(String, f64)> = doc
        .items
        .iter()
        .map(|i| (i.pubkey.clone(), i.score))
        .collect();
    let as_items: Vec<(String, f64)> = expected.iter().map(|(s, k)| (hex::encode(k), *s)).collect();
    assert_eq!(items, as_items);
    // 3 follows 1 and 2, and these two follow each other: no walk leaves the three
    assert_eq!(items.len(), 3);
    for (position, item) in (1..).zip(&doc.items) {
        assert_eq!(item.position, position);
        let scaled = 100.0 * (12.0 * item.score).ln() / (12.0 * max).ln();
        let distance = scaled - f64::from(item.rank);
        assert!((0.0..=1.0).contains(&distance), "{item:?}: {scaled}");
    }
    assert_eq!(doc.items[0].rank, 100);
    assert_eq!(
        (doc.run.run, doc.run.nodes, doc.run.edges, doc.walks),
        (7, 12, 13, WALKS.get())
    );
    assert_eq!(doc.from, hex::encode(key(3)));

    let e = q
        .walk_source(walked, PubKey([9; 32]), ANSWER)
        .await
        .unwrap_err();
    assert!(matches!(e, ReadError::NotInTheGraph { run: 7 }), "{e:?}");
    let e = query(&db).await.walked(ANSWER).await.unwrap_err();
    assert_eq!((e.problem().status, e.exit_code()), (404, 4));
}

/// The row of maintain with `state` of the ranking and the table `failed`, which failed three times or waits for the table
/// `waits_for`; none: every statistic is made.
async fn maintain_says_failed(db: &TempDb, state: &str, failed: Option<(&str, Value)>) -> Value {
    maintain_says(
        db,
        &json!({"state": state, "in_force": null, "last": null, "over": null}),
    )
    .await;
    let failed = failed.map(|(table, waits_for)| {
        json!({ "table": table, "waits_for": waits_for, "why": "memory", "reason": "there was not enough memory for it",
                "months": [], "since_ms": 1_796_785_200_000_i64, "tries": 3, "tried_ms": 1_796_792_820_000_i64,
                "next_ms": 4_076_008_200_000_i64 })
    });
    let list = Value::from_iter(failed.clone());
    let sql = format!(
        "UPDATE role_status SET fields = fields || jsonb_build_object('failed', '{list}'::jsonb)"
    );
    db.postgres().batch_execute(&sql).await.unwrap();
    failed.unwrap_or_default()
}

// Property: the wait for the first count names a failed table only where the answer reads it: `kind_day` for the coverage
// and for the first ranking, and never a table of another question. Source of truth: docs/spec/api.md#first-count, the
// failures written here.
#[tokio::test]
async fn a_wait_names_what_it_waits_for() {
    let db = database().await;
    let q = query(&db).await.ranking(true);
    let every = CoverageFilter::default();
    for (table, is_read) in [("zap_month", false), ("kind_day", true)] {
        let of = Some((table, Value::Null));
        let failed = maintain_says_failed(&db, "no_converged_run", of).await;
        let want = if is_read { &failed } else { &Value::Null };
        let coverage = q.coverage(By::Relay, &every, 5, None, ANSWER);
        let coverage = serde_json::to_value(coverage.await.unwrap()).unwrap();
        assert_eq!(&coverage["first_count"]["failed"], want, "{coverage}");
        let (_, _, problem) = refusal(&q, &RankAsk::default(), None).await;
        assert_eq!(&problem["first_count"]["failed"], want, "{problem}");
    }
}

// Property: with no run that has its keys a run that failed is why there is no ranking, before a last run that did not
// converge, with its reason, its tries and the next one, for the problem and for the page of a key; a table that the
// ranking waits for is named. With a run in force its keys stay, and the document has the failure beside them; a `null` that nobody read has the word
// of it. Source of
// truth: docs/spec/statistics.md#failed, docs/spec/api.md#res-rank, the failure written here.
#[tokio::test]
async fn a_run_that_failed() {
    let db = database().await;
    let q = query(&db).await.ranking(true);
    let all = RankAsk::default();
    let not_converged = "INSERT INTO rank_runs (run, as_of, passes, converged) VALUES (2, toUInt16(toDate('2026-12-09')), 500, 0)";
    run(&db, not_converged).await;
    for (waits_for, says) in [
        (
            Value::Null,
            "rank failed: there was not enough memory for it; 3 tries since 2026-12-09 03:00 UTC",
        ),
        (
            json!("author_kind"),
            "rank waits for author_kind, which failed: there was not enough memory for it",
        ),
    ] {
        let failed = maintain_says_failed(&db, "failed", Some(("rank", waits_for))).await;
        let (status, exit, problem) = refusal(&q, &all, None).await;
        assert_eq!((status, exit), (503, 1));
        assert_eq!(
            (&problem["state"], &problem["failed"]),
            (&json!("failed"), &failed),
            "{problem}"
        );
        assert_eq!(
            (&problem["title"], &problem["last"]["run"]),
            (&json!("The count of the ranking failed"), &json!(2))
        );
        let detail = problem["detail"].as_str().unwrap();
        assert!(
            detail.starts_with(says)
                && detail.contains("; the next try is at 2099-03-01 00:30 UTC"),
            "{detail}"
        );
    }
    small(4).write(&db).await;
    let doc = page(&q, &all, 5, None).await;
    assert_eq!((doc.run, doc.failed.unwrap().table.as_str()), (4, "rank"));
    let said = async || {
        let doc = page(&q, &all, 5, None).await;
        let word = doc.missing.0.into_iter().find(|(of, _)| of == "failed");
        (doc.failed, word.map(|(_, word)| word))
    };
    maintain_says_failed(&db, "ready", None).await;
    assert_eq!(said().await, (None, None));
    // a tick that could not read the failures says none, and the answer says that it does not know
    maintain_says(
        &db,
        &json!({"state": "ready", "in_force": 4, "last": null, "over": null}),
    )
    .await;
    assert_eq!(said().await, (None, Some(MissingWord::NotRead)));
}
