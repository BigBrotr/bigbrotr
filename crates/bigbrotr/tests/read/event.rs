//! `event <ref> --relays` page after page, and for one relay (docs/spec/cli.md#event, #output).

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::record::{self, DAY, Ev, HOUR};
use super::{bigbrotr, pages, problem, text};

/// A closed `ok` history session of each of the relays 1 to `n` that covered the seconds `[from, to)`.
async fn sessions_of_each(db: &TempDb, n: u32, (from, to): (u64, u64), ended: i64) {
    let filter = format!(
        "{{\"since\":{from},\"until\":{},\"skipped\":[],\"saturated\":[]}}",
        to - 1
    );
    record::ch(
        db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, missing, \
               status) \
             SELECT 1000 + number, toUInt32(number + 1), 'anon', 'req', {}, {from}, {to}, \
                    fromUnixTimestamp64Milli(toInt64({})), fromUnixTimestamp64Milli(toInt64({ended})), 12, 0, 'ok' \
             FROM numbers({n})",
            record::quote(&filter),
            ended - HOUR
        ),
    )
    .await;
}

// Property: no run of `event` sends a statement twice, but the read of the levels before and after the count of the
// references (docs/spec/api.md#res-event). `event <ref>` asks for the presence once, its longest read, and prints the
// counts of its document and the row of the relay that served the event, and no row of one without it; `--raw` prints the
// signed event and asks for no presence. Source of truth: the statements that ClickHouse logged, and the rows written here.
#[tokio::test]
async fn event_asks_nothing_twice() {
    let now = record::now_ms();
    let (db, env) = pages::installed(3, now).await;
    let e = Ev {
        id: record::hex_of(1, 1),
        pubkey: record::hex_of(2, 1),
        kind: 1,
        created_at: u64::try_from((now - 2 * DAY) / 1000).unwrap(),
        tags: Vec::new(),
        content: "first light".into(),
    };
    record::event(&db, &e).await;
    record::sighting(&db, &e, 3, now - 2 * DAY + 1_500).await;
    let covered = (e.created_at - 3_600, e.created_at + 3_600);
    sessions_of_each(&db, 3, covered, now - DAY).await;
    let mark = "SELECT 'the next run'";
    let runs = [
        (&["event", &e.id][..], 1),
        (&["event", &e.id, "--relays"], 1),
        (&["event", &e.id, "--raw"], 0),
    ];
    for (args, _) in runs {
        db.clickhouse().query(mark).execute().await.unwrap();
        let out = bigbrotr(args, &env, "");
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let shown = text(&out.stdout);
        if !args.contains(&"--relays") {
            assert!(shown.contains("first light"), "{shown}");
        }
        if args.len() == 2 {
            let rows: Vec<&str> = shown.lines().filter(|l| l.starts_with("wss://")).collect();
            assert_eq!(rows.len(), 1, "{shown}");
            assert!(rows[0].contains("\tserved\t"), "{shown}");
            assert!(shown.contains("absent\t2"), "{shown}");
        }
    }
    let sent: Vec<String> = db
        .query_log(
            "SELECT query FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
             AND query_kind = 'Select' AND query NOT LIKE '%query_log%' \
             ORDER BY query_start_time_microseconds",
            20,
        )
        .await;
    let of_runs: Vec<&[String]> = sent.split(|sql| sql.starts_with(mark)).skip(1).collect();
    assert_eq!(of_runs.len(), runs.len());
    for ((args, presence), sent) in runs.iter().zip(of_runs) {
        let asked = sent.iter().filter(|sql| sql.contains("AS removed_by"));
        assert_eq!(asked.count(), *presence, "{args:?}: {sent:#?}");
        for sql in sent {
            let times = sent.iter().filter(|other| *other == sql).count();
            let is_beside = sql.starts_with("SELECT 'config', levels");
            assert_eq!(times, if is_beside { 2 } else { 1 }, "{args:?}: {sql}");
        }
    }
}

// Property: `event <ref> --relays --presence absent --all` gives each of the 250 relays whose session covered the event
// without it, and not the relay that served it: 250 rows, 3 page documents with `--json`. A cursor holds in the next
// command although the record grew between the two: with no `--at` each page is at the newest instant, and with a span
// as `--at` at the instant of page 1. A cursor of another event exits 2 as one of another list, never as a wrong
// reference. Source of truth: docs/spec/data.md#presence, docs/spec/api.md#pagination, and the rows written here.
#[tokio::test]
async fn absent_relays_all() {
    let now = record::now_ms();
    let (db, env) = pages::installed(251, now).await;
    let created = u64::try_from((now - 2 * DAY) / 1000).unwrap();
    let events = [1, 2].map(|n| Ev {
        id: record::hex_of(1, n),
        pubkey: record::hex_of(2, 1),
        kind: 1,
        created_at: created,
        tags: Vec::new(),
        content: "first light".into(),
    });
    for e in &events {
        record::event(&db, e).await;
        record::sighting(&db, e, 251, now - 2 * DAY + 1_500).await;
    }
    let covered = (created - 3_600, created + 3_600);
    sessions_of_each(&db, 250, covered, now - DAY).await;

    let args = [
        "event",
        events[0].id.as_str(),
        "--relays",
        "--presence",
        "absent",
    ];
    let walk = pages::pages(&args, &env, "bigbrotr.event_relays/1");
    assert_eq!(pages::sizes(&walk), [100, 100, 50]);
    let absent: Vec<Value> = pages::items(&walk)
        .iter()
        .map(|i| i["relay"].clone())
        .collect();
    let urls: Vec<String> = pages::relays(250).into_iter().map(|r| r.url).collect();
    assert_eq!(absent, urls);
    let rows = pages::printed(&[&args[..], &["--all"]].concat(), &env);
    assert_eq!(rows.lines().count(), 250, "{rows}");

    // Page 2 is a command of its own, later than page 1: the span as written is the filter of the cursor, and the instant
    // that it had on page 1 is the instant of page 2.
    let at_12h = |more: &[&str]| -> Value {
        let page = [&args[..], &["--at", "12h", "--json"], more].concat();
        serde_json::from_str(&pages::printed(&page, &env)).unwrap()
    };
    let first = at_12h(&[]);
    let second = at_12h(&["--cursor", first["next"].as_str().unwrap()]);
    assert_eq!(second["at_ms"], first["at_ms"]);
    assert_eq!(first["items"], walk[0]["items"]);
    assert_eq!(second["items"], walk[1]["items"]);

    let at = now - HOUR;
    record::pg(
        &db,
        &format!(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
             VALUES (1, 'live', to_timestamp({at} / 1000.0), 0, 1, 0)"
        ),
    )
    .await;
    let next = walk[0]["next"].as_str().unwrap();
    let second = pages::printed(&[&args[..], &["--json", "--cursor", next]].concat(), &env);
    let second: Value = serde_json::from_str(&second).unwrap();
    assert_eq!(second["items"], walk[1]["items"]);
    assert_eq!(second["at_ms"], at);

    // the event is here, and it is not
    for other in [&events[1].id, &"0".repeat(64)] {
        let other = [
            "event",
            other,
            "--relays",
            "--presence",
            "absent",
            "--json",
            "--cursor",
            next,
        ];
        let out = bigbrotr(&other, &env, "");
        assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
        assert_eq!(problem(&out), "/docs/problems#cursor-filter-mismatch");
    }
}

mod event_relays {
    use super::*;

    // Property: `--relays --relay <relay>` gives one item, whatever the word of the relay: for a relay of each of the
    // four words, by its URL, by its host and by its number, on a terminal and in a pipe one row. A relay that collect
    // does not read, and one that the registry does not know, exit 4 with a problem that names a relay, never an event;
    // an event that the record does not hold exits 4 as an event. Source of truth: the rows written here,
    // docs/spec/api.md#res-event-relays and docs/spec/cli.md#exit-codes.
    #[tokio::test]
    async fn one_relay() {
        let now = record::now_ms();
        let (db, env) = pages::installed(4, now).await;
        let created = u64::try_from((now - 2 * DAY) / 1000).unwrap();
        let e = Ev {
            id: record::hex_of(1, 1),
            pubkey: record::hex_of(2, 1),
            kind: 1,
            created_at: created,
            tags: Vec::new(),
            content: "first light".into(),
        };
        record::event(&db, &e).await;
        record::sighting(&db, &e, 1, now - 2 * DAY + 1_500).await;
        let announced = "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                         SELECT created_at, id, 2, 'neg', src, first_seen, ins, kind FROM sightings WHERE relay = 1";
        record::ch(&db, announced).await;
        // the relays 1 to 3 asked the time of the event, the relay 4 another one
        sessions_of_each(&db, 3, (created - 3_600, created + 3_600), now - DAY).await;
        record::session(&db, 9, 4, (created + 7_200, created + 7_300), now - DAY).await;
        let of = |relay: &str, more: &[&str]| {
            let args = [
                &["event", e.id.as_str(), "--relays", "--relay", relay],
                more,
            ]
            .concat();
            bigbrotr(&args, &env, "")
        };
        for (n, word) in [
            (1, "served"),
            (2, "announced"),
            (3, "absent"),
            (4, "unknown"),
        ] {
            let url = format!("wss://r00{n}.example");
            for relay in [url.clone(), format!("r00{n}.example"), n.to_string()] {
                let out = of(&relay, &["--json"]);
                assert_eq!(out.status.code(), Some(0), "{relay}: {}", text(&out.stderr));
                let page: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
                assert_eq!(page["items"].as_array().unwrap().len(), 1, "{page}");
                assert_eq!(page["items"][0]["relay"], *url);
                assert_eq!(page["items"][0]["presence"], word);
                assert_eq!(page["next"], Value::Null);
            }
            let row = text(&of(&url, &[]).stdout);
            assert!(row.starts_with(&format!("{url}\t{word}\t")), "{row}");
            assert_eq!(row.lines().count(), 1, "{row}");
        }
        for relay in ["wss://nobody.example", "wss://r001.example/other", "77"] {
            let out = of(relay, &["--json"]);
            assert_eq!(out.status.code(), Some(4), "{relay}: {}", text(&out.stderr));
            assert_eq!(problem(&out), "/docs/problems#not-found");
            assert!(text(&out.stderr).contains("relay"), "{}", text(&out.stderr));
        }
        let missing = [
            "event",
            &record::hex_of(1, 9),
            "--relays",
            "--relay",
            "r001.example",
        ];
        let out = bigbrotr(&missing, &env, "");
        assert_eq!(out.status.code(), Some(4));
        assert!(
            text(&out.stderr).contains("no event with this id"),
            "{}",
            text(&out.stderr)
        );
    }
}

// Property: `event` reads the file, because it says which counts and marks this installation can know; with none it goes
// by the defaults, and one warning names the file. The signed event (`--raw`) and the relays (`--relays`) hold nothing of
// the file, so they are printed without one and with no warning. The document has the counts of the core. Source of
// truth: docs/spec/api.md#res-event (`references`, `marks`), docs/spec/cli.md#file-with-an-error, and the rows written
// here.
#[tokio::test]
async fn the_document_goes_on_without_the_file() {
    let (db, env) = pages::installed(1, record::now_ms()).await;
    let now = u64::try_from(record::now_ms() / 1000).unwrap();
    let ev = |n: u64, kind: u16, tags: Vec<Vec<String>>| Ev {
        id: record::hex_of(1, n),
        pubkey: record::hex_of(2, n),
        kind,
        created_at: now - 7_200 + n,
        tags,
        content: String::new(),
    };
    let old = vec![vec!["expiration".into(), (now - 60).to_string()]];
    let cited = ev(1, 1, old);
    let reaction = ev(2, 7, vec![vec!["e".into(), cited.id.clone()]]);
    for e in [&cited, &reaction] {
        record::event(&db, e).await;
        record::sighting(&db, e, 1, record::now_ms() - 2 * HOUR).await;
    }
    sessions_of_each(&db, 1, (now - 86_400, now), record::now_ms() - HOUR).await;
    let doc: Value =
        serde_json::from_str(&pages::printed(&["event", &cited.id, "--json"], &env)).unwrap();
    assert_eq!(doc["marks"]["expired"], true, "{doc}");
    assert_eq!(doc["references"]["reactions"], 1, "{doc}");
    assert_eq!(doc["references"]["cited_by_notes"], 0, "{doc}");

    let missing = "/work/no-such-folder/bigbrotr.toml";
    let without: pages::Env = env
        .iter()
        .map(|(name, value)| match *name {
            "BIGBROTR_CONFIG" => (*name, missing.to_owned()),
            _ => (*name, value.clone()),
        })
        .collect();
    let out = bigbrotr(&["event", &cited.id, "--json"], &without, "");
    let said = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{said}");
    let by_default: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(by_default["marks"], doc["marks"]);
    assert_eq!(by_default["references"], doc["references"]);
    assert!(
        said.lines().count() == 1 && said.contains(missing) && said.contains("the defaults"),
        "{said}"
    );
    // no epoch of collect is here, whose end is the default instant
    let at = now.to_string();
    for (args, holds) in [
        (&["--raw"][..], cited.pubkey.as_str()),
        (&["--relays", "--at", &at], "wss://r001.example"),
    ] {
        let out = bigbrotr(&[&["event", &cited.id], args].concat(), &without, "");
        let (shown, said) = (text(&out.stdout), text(&out.stderr));
        assert_eq!(
            (out.status.code(), said.as_str()),
            (Some(0), ""),
            "{args:?}"
        );
        assert!(shown.contains(holds), "{args:?}: {shown}");
    }
}

// Property: an event below the horizon that a later audit found is gone from the relay that served it and absent from
// the one that never did: `event --relays --presence absent` has a row for each with the words of the horizon, the text
// says what the document holds, and the summary of `event` counts the first as gone, for retention, and not the second.
// Source of truth: docs/spec/cli.md#event (its text for these times), docs/spec/data.md#presence, and the rows written
// here.
#[tokio::test]
async fn absent_below_a_horizon() {
    let first_seen = 1_795_885_502_118;
    let (db, env) = pages::installed(2, first_seen).await;
    let e = Ev {
        id: record::hex_of(1, 1),
        pubkey: record::hex_of(2, 1),
        kind: 1,
        created_at: 1_795_885_500,
        tags: Vec::new(),
        content: "first light".into(),
    };
    record::event(&db, &e).await;
    record::sighting(&db, &e, 1, first_seen).await;
    let covered = (e.created_at - 3_600, e.created_at + 3_600);
    sessions_of_each(&db, 2, covered, first_seen + DAY).await;
    let horizon = |relay: u32| {
        format!(
            "({relay}, {}, {}, 'anon', 1793491200, 1795910400, 5)",
            record::ch_ms(1_796_480_412_000),
            81_711_501 + u64::from(relay)
        )
    };
    let rows = [1, 2].map(horizon).join(", ");
    record::ch(
        &db,
        &format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) VALUES {rows}"
        ),
    )
    .await;

    let args = ["event", &e.id, "--relays", "--presence", "absent"];
    let page = pages::printed(&[&args[..], &["--json"]].concat(), &env);
    let page: Value = serde_json::from_str(&page).unwrap();
    let below = |item: &Value| {
        format!(
            "below the horizon 2026-11-29 00:00:00 of session {} ({})",
            item["proof"]["retention"]["session"],
            item["proof"]["retention"]["cause"].as_str().unwrap()
        )
    };
    let items = page["items"].as_array().unwrap();
    let relays: Vec<String> = pages::relays(2).into_iter().map(|r| r.url).collect();
    let [served, never] = &items[..] else {
        panic!("{page}")
    };
    assert_eq!(
        (&served["relay"], &never["relay"]),
        (&relays[0].as_str().into(), &relays[1].as_str().into())
    );
    assert_eq!(
        (below(served), below(never)),
        (
            "below the horizon 2026-11-29 00:00:00 of session 81711502 (retention)".to_owned(),
            "below the horizon 2026-11-29 00:00:00 of session 81711503 (retention)".to_owned()
        )
    );
    let text = pages::printed(&args, &env);
    let at = "absent\t2026-12-05 14:20";
    let want = [
        format!(
            "{}\t{at}\tserved live 2026-11-28 17:05:02.118, {}",
            relays[0],
            below(served)
        ),
        format!("{}\t{at}\t{}", relays[1], below(never)),
    ];
    assert_eq!(text.lines().collect::<Vec<_>>(), want);

    let summary = pages::printed(&["event", &e.id], &env);
    let line = "absent\t2\tat the last check\tgone 1: retention 1\n";
    assert!(summary.contains(line), "{summary}");
}
