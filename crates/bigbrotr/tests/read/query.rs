//! `query` with a NIP-01 filter and with its fields as flags (docs/spec/cli.md#author-coverage-query), and the forms of
//! a time value (docs/spec/api.md#time-values).

use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::{EventId, PubKey};
use bigbrotr_store::pg::rows::open_epoch::{self, BodyWriter};
use bigbrotr_store::testkit::{TempDb, without_cost};
use bigbrotr_store::writer::Lane;
use serde_json::Value;

use super::common::terminal;
use super::pages::{self, Env};
use super::record::{self, Chk, Ev};
use super::{bigbrotr, problem, text};

/// 2026-11-01T00:00:00Z and 2026-11-30T23:59:59Z.
const NOVEMBER: (u64, u64) = (1_793_491_200, 1_796_083_199);

const HOSTILE: &str = "\u{1b}[31mred\u{202e}txet\nsecond\tline";

fn note(n: u64, author: u64, kind: u16, created_at: u64, content: &str) -> Ev {
    Ev {
        id: record::hex_of(1, n),
        pubkey: record::hex_of(2, author),
        kind,
        created_at,
        tags: vec![vec!["t".into(), "salt, pepper=2".into()]],
        content: content.into(),
    }
}

/// Six events of three kinds: four of kind 1 in November on relay 1, one of them the last second of the month, and
/// the neighbours that a filter on the month, the kind or the relay leaves out. Newest first, as a page gives them.
async fn events(db: &TempDb) -> Vec<Ev> {
    let (first, last) = NOVEMBER;
    let events = vec![
        note(1, 1, 1, last + 1, "december"),
        note(2, 1, 1, last, HOSTILE),
        note(3, 2, 1, last - 1, "relay two"),
        note(4, 2, 7, first + 7_200, "+"),
        note(5, 2, 1, first + 3_600, ""),
        note(6, 1, 1, first, "one"),
    ];
    for e in &events {
        record::event(db, e).await;
        let relay = if e.content == "relay two" { 2 } else { 1 };
        let seen = i64::try_from(e.created_at).unwrap() * 1000 + 250;
        record::sighting(db, e, relay, seen).await;
    }
    events
}

/// The one document of `args`, without the time of its answer and what the answer took.
fn document(args: &[&str], env: &Env) -> Value {
    let mut doc: Value =
        serde_json::from_str(&pages::printed(&[args, &["--json"]].concat(), env)).unwrap();
    assert!(doc["as_of_ms"].take().is_i64(), "{doc}");
    without_cost(doc)
}

/// The 32 bytes of 64 hex digits.
fn bytes(hex: &str) -> [u8; 32] {
    std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
}

fn ids(doc: &Value) -> Vec<&str> {
    let items = doc["items"].as_array().unwrap();
    items
        .iter()
        .map(|i| i["event"]["id"].as_str().unwrap())
        .collect()
}

// Property: the flags of `query` ask what the same filter asks as JSON: one document, its cursor and its `not_found`
// with it, for each flag; a value of `--tag` and of `--coordinates` keeps its comma. `--limit`, `--cursor`, `--all` and
// `--count` go with both forms, and a cursor of one form holds in the other; a filter flag beside the JSON exits 2.
// Source of truth: the events written here and docs/spec/api.md#query-encoding.
#[tokio::test]
async fn query_flags_equal_filter() {
    let (db, env) = pages::installed(2, record::now_ms()).await;
    let events = events(&db).await;
    let id = |n: usize| events[n - 1].id.as_str();
    let author = nip19::encode(&Input::Author(PubKey(bytes(&events[4].pubkey))));
    let reference = nip19::encode(&Input::Event(EventId(bytes(id(4)))));
    let unknown = [record::hex_of(9, 1), record::hex_of(9, 2)];
    let coordinate = format!("30023:{}:a,b", events[0].pubkey);

    let batch = format!("{},{}", unknown[1], id(6));
    let refs = format!("{reference},{}", unknown[0]);
    let ids_json = format!(
        r#"{{"ids":["{}","{}","{reference}","{}"]}}"#,
        unknown[1],
        id(6),
        unknown[0]
    );
    for (flags, json, want, absent) in [
        (
            &[
                "--kinds",
                "1",
                "--month",
                "2026-11",
                "--relay",
                "wss://r001.example",
            ][..],
            r#"{"kinds":[1],"month":"2026-11","relay":"wss://r001.example"}"#.to_owned(),
            &[2, 5, 6][..],
            None,
        ),
        (
            &[
                "--kinds",
                "7",
                "--kinds",
                "1,3",
                "--since",
                "2026-11-30",
                "--until",
                "2026-11-30",
            ],
            r##"{"kinds":[1,3,7],"since":"2026-11-30","until":"2026-11-30"}"##.to_owned(),
            &[2, 3],
            None,
        ),
        (
            // with an end: the one that a list gets without it moves with each minute, between two commands too
            &[
                "--authors",
                &author,
                "--tag",
                "t=salt, pepper=2",
                "--until",
                "2100-01-01",
            ],
            format!(r##"{{"authors":["{author}"],"#t":["salt, pepper=2"],"until":"2100-01-01"}}"##),
            &[3, 4, 5],
            None,
        ),
        (
            &["--ids", &batch, "--ids", &refs],
            ids_json,
            &[4, 6],
            Some(vec![unknown[1].clone(), unknown[0].clone()]),
        ),
        (
            &["--coordinates", &coordinate],
            format!(r#"{{"coordinates":["{coordinate}"]}}"#),
            &[],
            Some(vec![coordinate.clone()]),
        ),
    ] {
        let by_flags = document(&[&["query"][..], flags].concat(), &env);
        assert_eq!(by_flags, document(&["query", &json], &env), "{flags:?}");
        let want: Vec<&str> = want.iter().map(|n| id(*n)).collect();
        assert_eq!(ids(&by_flags), want, "{flags:?}");
        let not_found: Option<Vec<String>> = by_flags
            .get("not_found")
            .map(|v| serde_json::from_value(v.clone()).unwrap());
        assert_eq!(not_found, absent, "{flags:?}");
    }

    let flags = ["query", "--kinds", "1", "--month", "2026-11"];
    let json = ["query", r#"{"kinds":[1],"month":"2026-11"}"#];
    let page = ["--limit", "2"];
    let first = document(&[&flags[..], &page].concat(), &env);
    assert_eq!(ids(&first), [id(2), id(3)]);
    let next = ["--limit", "2", "--cursor", first["next"].as_str().unwrap()];
    let second = document(&[&json[..], &next].concat(), &env);
    assert_eq!(ids(&second), [id(5), id(6)]);
    assert_eq!(document(&[&flags[..], &next].concat(), &env), second);
    for form in [&flags[..], &json] {
        let args = [form, &page].concat();
        let walked = pages::items(&pages::pages(&args, &env, "bigbrotr.events/1"));
        assert_eq!(walked, pages::by_hand(&args, &env));
        assert_eq!(walked.len(), 4);
        assert_eq!(document(&[form, &["--count"]].concat(), &env)["count"], 4);
        assert_eq!(pages::printed(&[form, &["--count"]].concat(), &env), "4\n");
        let by_kind = [form, &["--count", "--by", "kind"]].concat();
        let groups = serde_json::json!([{ "kind": 1, "count": 4 }]);
        assert_eq!(document(&by_kind, &env)["items"], groups);
        assert_eq!(pages::printed(&by_kind, &env), "1\t4\n");
    }

    for (name, value) in [
        ("--kinds", "1"),
        ("--ids", id(1)),
        ("--authors", &author),
        ("--coordinates", &coordinate),
        ("--tag", "t=nostr"),
        ("--since", "24h"),
        ("--until", "24h"),
        ("--month", "2026-11"),
        ("--relay", "wss://r001.example"),
    ] {
        let out = bigbrotr(&["query", json[1], name, value, "--json"], &env, "");
        assert_eq!(out.status.code(), Some(2), "{name}");
        assert_eq!(problem(&out), "/docs/problems#usage", "{name}");
    }
    // A cursor of another filter, and a value that the one parser refuses, name what is wrong.
    let cursor = first["next"].as_str().unwrap();
    for (args, want) in [
        (
            &["query", "--kinds", "7", "--cursor", cursor][..],
            "cursor-filter-mismatch",
        ),
        (&["query", "--kinds", "65536"], "invalid-filter"),
        (&["query", "--ids", "x"], "invalid-filter"),
        (&["query", "--month", "2026-13"], "invalid-filter"),
        (
            &["query", "--relay", "https://r001.example"],
            "invalid-filter",
        ),
        (&["query", "--tag", "topic=nostr"], "invalid-filter"),
        (&["query", r#"{"addresses":[]}"#], "invalid-filter"),
        (
            &[
                "query",
                "--kinds",
                "1",
                "--limit",
                "2",
                "--sort",
                "created_at",
                "--since",
                "2026-12",
                "--until",
                "2026-11",
            ],
            "invalid-filter",
        ),
    ] {
        let out = bigbrotr(&[args, &["--json"]].concat(), &env, "");
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(problem(&out), format!("/docs/problems#{want}"), "{args:?}");
    }
}

// Property: the text of `query` holds one line for an event and no control or direction character of its content, in a
// pipe, where the whole content is, and on a terminal, where its first line is. Source of truth:
// docs/spec/security.md (stranger text) and the content written here.
#[tokio::test]
async fn query_escapes_the_content() {
    let (db, env) = pages::installed(2, record::now_ms()).await;
    let events = events(&db).await;
    let args = ["query", "--ids", &events[1].id];
    let shown = pages::printed(&args, &env);
    assert_eq!(shown.lines().count(), 1, "{shown:?}");
    let author = nip19::encode(&Input::Author(PubKey(bytes(&events[1].pubkey))));
    let row = format!("{}\t{author}\t2026-11-30 23:59:59\t1\tfull\t", events[1].id);
    assert!(shown.starts_with(&row), "{shown:?}");
    let (_, on_terminal) = terminal::run(&args, "", |command| {
        command.envs(env.iter().map(|(k, v)| (*k, v)));
    });
    for text in [&shown, &on_terminal] {
        assert!(
            text.contains("red") && !text.contains("\u{1b}[31m"),
            "{text:?}"
        );
        assert!(!text.contains('\u{202e}'), "{text:?}");
    }
    assert!(shown.contains("second"), "{shown:?}");
    assert!(on_terminal.contains("…"), "{on_terminal:?}");
}

// Property: a row of `query` begins with the event and its author, and what stands there is what `event` takes: the whole
// id in a pipe, its short form on a terminal of 80 columns, where the content is cut first. A short id of two events
// names both, exit 2, and one of no event is not found, exit 4. Source of truth: docs/spec/cli.md#author-coverage-query
// and the ids written here.
#[tokio::test]
async fn row_leads_to_event() {
    let (db, env) = pages::installed(2, record::now_ms()).await;
    let mut events = events(&db).await;
    let twin = Ev {
        // the ends of the short form of the last event, and another middle
        id: format!("{}7{}", &events[5].id[..20], &events[5].id[21..]),
        ..note(7, 1, 1, NOVEMBER.1 + 60, "a twin")
    };
    record::event(&db, &twin).await;
    let filter = ["query", "--kinds", "1", "--month", "2026-11"];

    let shown = pages::printed(&filter, &env);
    let first = shown.split('\t').next().unwrap();
    assert_eq!(first, events[1].id);
    let named = |reference: &str| -> Value {
        serde_json::from_str(&pages::printed(&["event", reference, "--json"], &env)).unwrap()
    };
    assert_eq!(named(first)["event"]["id"], events[1].id.as_str());

    let (_, on_terminal) = terminal::run(&filter, "", |command| {
        command
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .env("COLUMNS", "80");
    });
    let lines: Vec<&str> = on_terminal.lines().map(str::trim_end).collect();
    assert!(
        lines[0].contains("ID") && lines[0].contains("AUTHOR"),
        "{on_terminal}"
    );
    for line in &lines {
        assert!(line.chars().count() <= 80, "{line}");
    }
    let row = lines.iter().find(|l| l.contains("relay two")).unwrap();
    let short = row.split_whitespace().next().unwrap();
    assert!(short.contains('…') && row.contains("npub1"), "{row}");
    assert_eq!(named(short)["event"]["id"], events[2].id.as_str());

    let refused = |reference: &str| {
        let out = bigbrotr(&["event", reference], &env, "");
        (out.status.code(), text(&out.stderr))
    };
    let last = events.pop().unwrap().id;
    let (code, said) = refused(&nip19::short(&last));
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains(&last) && said.contains(&twin.id), "{said}");
    let (code, said) = refused("fffffff0…0001");
    assert_eq!(code, Some(4), "{said}");
}

// Property: `query` with no `--until` ends at now: an event of 2100 is not in it, a line on stderr counts it, and the
// flags of that line show it and nothing else; `--quiet` has no such line, and an `--until` asks for its own end. On a
// terminal the line fits. Source of truth: the events written here; docs/spec/cli.md#author-coverage-query.
#[tokio::test]
async fn query_ends_at_now() {
    let (db, env) = pages::installed(1, record::now_ms()).await;
    let ahead = note(1, 1, 1, 4_102_444_800, "2100");
    let today = note(2, 1, 1, record::now_ms().unsigned_abs() / 1000, "today");
    for e in [&ahead, &today] {
        record::event(&db, e).await;
    }
    let shown = |args: &[&str]| {
        let out = bigbrotr(args, &env, "");
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        (text(&out.stdout), text(&out.stderr))
    };
    let (list, said) = shown(&["query", "--kinds", "1"]);
    assert!(
        list.contains("\ttoday") && !list.contains("2100"),
        "{list:?}"
    );
    let words: Vec<&str> = said.split_whitespace().collect();
    assert_eq!(
        words[..6].join(" "),
        "1 event is dated later than",
        "{said}"
    );
    let flags = words.iter().position(|w| *w == "--since").unwrap();
    let (later, said) = shown(&[&["query"], &words[flags..flags + 4]].concat());
    assert!(later.contains("\t2100-01-01 00:00:00\t"), "{later:?}");
    assert_eq!((later.lines().count(), said.as_str()), (1, ""));
    assert_eq!(shown(&["query", "--kinds", "1", "--quiet"]).1, "");
    let (_, on_terminal) = terminal::run(&["query", "--kinds", "1"], "", |command| {
        command.envs(env.iter().map(|(k, v)| (*k, v)));
    });
    assert!(
        on_terminal.contains("1 event is dated later"),
        "{on_terminal:?}"
    );
    for line in on_terminal.lines() {
        assert!(line.trim_end().chars().count() <= 80, "{line:?}");
    }
}

// Property: each form of a time value gives one instant as a flag of `query`, in a JSON filter and as a flag of `relay
// show --checks`: the first one of the form as a start and the last one as an end, both included, to the second on
// `created_at` and to the millisecond on the clock. Source of truth: docs/spec/api.md#time-values, the epoch seconds
// computed by hand, and the rows on each side of each instant.
#[tokio::test]
async fn time_values_one_grammar() {
    let now = record::now_ms();
    let (db, env) = pages::installed(1, now).await;
    // A span is measured from the clock of each command, so its rows stand an hour from the instant.
    let (day, slack) = ((now - record::DAY) / 1000, 3_600);
    let forms = [
        ("1795874591", (1_795_874_591, 1_795_874_591), 1),
        ("2026-11-28T14:03:11Z", (1_795_874_591, 1_795_874_591), 1),
        ("2026-11-30", (1_796_083_200 - 86_400, 1_796_083_199), 1),
        ("2026-11", (1_793_491_200, 1_796_083_199), 1),
        ("24h", (day, day), slack),
        ("1d", (day, day), slack),
        ("now", (now / 1000, now / 1000), slack),
    ];
    let mut seconds: Vec<i64> = Vec::new();
    let mut instants: Vec<i64> = Vec::new();
    for (_, (first, last), apart) in forms {
        seconds.extend([first - apart, first, last, last + apart]);
        let ms = if apart == 1 { 1 } else { apart * 1000 };
        instants.extend([
            first * 1000 - ms,
            first * 1000,
            last * 1000 + 999,
            last * 1000 + 999 + ms,
        ]);
    }
    for list in [&mut seconds, &mut instants] {
        list.sort_unstable();
        list.dedup();
    }
    for (n, at) in (1..).zip(&seconds) {
        record::event(&db, &note(n, 1, 1, u64::try_from(*at).unwrap(), "x")).await;
    }
    let rows: Vec<Chk> = instants
        .iter()
        .map(|at| Chk::census("open", 1, 1, *at, "ok"))
        .collect();
    record::checks(&db, &rows).await;

    for (form, (first, last), apart) in forms {
        for (name, by_flag) in [("since", "--since"), ("until", "--until")] {
            let inside = |at: i64, first: i64, last: i64| match name {
                "since" => at >= first,
                _ => at <= last,
            };
            let json = format!(r#"{{"kinds":[1],"{name}":"{form}"}}"#);
            let number = format!(r#"{{"kinds":[1],"{name}":{form}}}"#);
            let mut asked = vec![
                vec!["query", "--kinds", "1", by_flag, form],
                vec!["query", &json],
            ];
            if form.bytes().all(|b| b.is_ascii_digit()) {
                asked.push(vec!["query", &number]);
            }
            // The row at the instant of a span itself is on one side or the other of the clock of the command.
            let sharp = |at: i64, instant: i64| apart == 1 || (at - instant).abs() > slack / 2;
            // A list with no end ends at now (docs/spec/api.md#newest).
            let want: Vec<i64> = seconds
                .iter()
                .rev()
                .copied()
                .filter(|at| sharp(*at, first) && inside(*at, first, last))
                .filter(|at| name == "until" || *at <= now / 1000)
                .collect();
            for args in asked {
                let got: Vec<i64> = document(&args, &env)["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["event"]["created_at"].as_i64().unwrap())
                    .filter(|at| sharp(*at, first))
                    .collect();
                assert_eq!(got, want, "{args:?}");
            }
            let args = ["relay", "show", "1", "--checks", by_flag, form];
            let want: Vec<i64> = instants
                .iter()
                .rev()
                .copied()
                .filter(|at| sharp(*at / 1000, first))
                .filter(|at| inside(*at, first * 1000, last * 1000 + 999))
                .collect();
            let got: Vec<i64> = document(&args, &env)["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["at_ms"].as_i64().unwrap())
                .filter(|at| sharp(*at / 1000, first))
                .collect();
            assert_eq!(got, want, "{args:?}");
        }
    }
    // A fraction names an instant of the clock, and none of `created_at`.
    let fraction = "2026-11-28T14:03:11.999Z";
    let args = [
        "relay", "show", "1", "--checks", "--since", fraction, "--until", fraction,
    ];
    let checks = document(&args, &env);
    assert_eq!(checks["items"].as_array().unwrap().len(), 1, "{checks}");
    assert_eq!(checks["items"][0]["at_ms"], 1_795_874_591_999_i64);
    let checks = ["relay", "show", "1", "--checks"];
    for (command, form, want) in [
        (&["query"][..], fraction, "invalid-filter"),
        (&["query"], "all", "invalid-filter"),
        (&checks, "all", "usage"),
        (&checks, "1795874591250", "usage"),
        (&["stats", "events"], "1795874591", "usage"),
        (&["stats", "events"], "2026-11-28T14:03:11Z", "usage"),
        (&["stats", "events"], "24h", "usage"),
        (&["stats", "events"], "now", "usage"),
    ] {
        let out = bigbrotr(&[command, &["--since", form, "--json"]].concat(), &env, "");
        assert_eq!(out.status.code(), Some(2), "{command:?} {form}");
        assert_eq!(
            problem(&out),
            format!("/docs/problems#{want}"),
            "{command:?} {form}"
        );
    }
}

/// The rows of `events` in `by_arrival` under the number `epoch`, and the `batch` row of `writer`, which acknowledges it.
async fn acknowledged(db: &TempDb, writer: BodyWriter, epoch: u64, events: &[Ev]) {
    for e in events {
        record::event(db, e).await;
        let sql = format!(
            "INSERT INTO by_arrival SELECT {epoch}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) \
             FROM events WHERE id = unhex('{}')",
            e.id
        );
        record::ch(db, &sql).await;
    }
    let sql = format!(
        "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
         VALUES ({epoch}, '{writer}', to_timestamp({epoch} / 1000.0), 0, {}, 1)",
        events.len()
    );
    record::pg(db, &sql).await;
    open_epoch::acknowledged(db.postgres(), epoch)
        .await
        .unwrap();
}

// Property: while an import holds an open number, `query --sort arrived_ms` gives no row above it, also of epochs that
// collect acknowledged; once the block is written and acknowledged, the walk goes on from its cursor with the rows of
// the block, then those of the two epochs, each id once, and `--arrived-until` ends it. Source of truth:
// docs/spec/flow.md#epoch-number, docs/spec/api.md#arrival, the numbers that `open_epoch::take` gave and the events
// written here.
#[tokio::test]
async fn arrival_waits_for_an_open_epoch() {
    let now = record::now_ms();
    let (db, env) = pages::installed(1, now).await;
    let import = BodyWriter::Import(7.try_into().unwrap());
    let created = u64::try_from(now / 1000).unwrap() - 7_200;
    let of = |n: u64| note(n, n, 1, created - n, "gm");
    let take = async |writer, seal_ms| {
        open_epoch::take(db.postgres(), writer, seal_ms, &[])
            .await
            .unwrap()
    };

    let first = take(BodyWriter::Collect(Lane::Live), now - 60_000).await;
    acknowledged(&db, BodyWriter::Collect(Lane::Live), first, &[of(1)]).await;
    let open = take(import, now - 50_000).await;
    for (n, seal_ms) in [(4, now - 40_000), (5, now - 30_000)] {
        let epoch = take(BodyWriter::Collect(Lane::Live), seal_ms).await;
        assert!(epoch > open);
        acknowledged(&db, BodyWriter::Collect(Lane::Live), epoch, &[of(n)]).await;
    }

    let walk = |cursor: Option<&str>| {
        // `--all` goes to the end of the data; it starts a walk and takes no cursor
        let rest = cursor.map_or(vec!["--all"], |c| vec!["--cursor", c]);
        let args = [
            "query",
            "--sort",
            "arrived_ms",
            "--arrived-since",
            "24h",
            "--json",
        ];
        let shown = pages::printed(&[&args[..], &rest].concat(), &env);
        let docs: Vec<Value> = shown
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let items = pages::items(&docs);
        let id = |i: &Value| i["event"]["id"].as_str().unwrap().to_owned();
        (
            items.iter().map(id).collect::<Vec<_>>(),
            docs.last().unwrap()["next"].as_str().unwrap().to_owned(),
        )
    };
    let (got, next) = walk(None);
    assert_eq!(got, [of(1).id]);
    assert_eq!(walk(Some(&next)), (vec![], next.clone()));

    acknowledged(&db, import, open, &[of(2), of(3)]).await;
    let (got, _) = walk(Some(&next));
    let mut block = [of(2).id, of(3).id];
    block.sort();
    let [two, three] = block;
    assert_eq!(got, [two.clone(), three.clone(), of(4).id, of(5).id]);

    let second = (open / 1_000).to_string();
    let bounded = ["query", "--sort", "arrived_ms", "--arrived-until", &second];
    let ended = document(&bounded, &env);
    assert_eq!(ids(&ended), [&of(1).id, &two, &three]);
    assert_eq!(ended["next"], Value::Null);
}
