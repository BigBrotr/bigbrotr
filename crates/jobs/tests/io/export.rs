//! `bigbrotr export` on real engines (docs/spec/cli.md#export, docs/spec/data.md#export): what a folder holds, which
//! rows a filter and a cut select, and what is left when an export does not end.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use bigbrotr_core::Level;
use bigbrotr_core::sign::Signer;
use bigbrotr_jobs::io::export::{Done, ExportCmd, Said};
use bigbrotr_jobs::io::folder::{self, By, Form, Gone, Manifest};
use bigbrotr_jobs::io::{Error, Name};
use bigbrotr_jobs::stats::rebuild::{self as counted, Removed};
use bigbrotr_jobs::stats::run::{InTurns, Job};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::Turns;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::prune::{self, Action, History, KindList, Month, Poorer, PruneDoc};
use bigbrotr_store::ops::rebuild::{self, Step};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error as StoreError, Store};
use clap::Parser;
use futures_util::future::join_all;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use crate::fixture::{
    self, CUT, CUT_END, Dir, EVENT_LINE, Installation, NOON, NOV, NPUB, OCT, OLD, SECRET, SPANS,
    Seen, Stored, TODAY, beside_collect, close_day, command, day, duckdb, exec, export,
    export_beside, export_of, files, observatory, put_events, put_sightings, rows, sorted, stored,
    sums_hold,
};
use crate::import;
use crate::rig::{B, DAY, Ev, ONE, Rig, T, after as end_of};
use crate::schema;
use crate::views::{self, DEC, LAST, author, every, id, read, record_of};

/// The exit code and the text of a refusal: the reason, then the way on. Its problem has the type and the status that
/// docs/spec/api.md#errors gives to the exit code, and `what` only for the relay that is not there.
fn refusal(done: Result<(Option<Manifest>, String), Error>) -> (u8, String) {
    let e = done.expect_err("a refusal");
    let problem = serde_json::to_value(e.problem(Name::Export)).unwrap();
    let (name, status, what) = match e.exit_code() {
        2 => ("export-refused", 400, None),
        4 => ("not-found", 404, Some("relay")),
        1 => ("export-failed", 503, None),
        code => panic!("exit {code}: {e}"),
    };
    assert_eq!(problem["type"], format!("/docs/problems#{name}"));
    assert_eq!(problem["status"], status);
    assert_eq!(problem.get("what").and_then(|w| w.as_str()), what);
    (
        e.exit_code(),
        format!("{e}\n{}", e.fix().unwrap_or_default()),
    )
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap()
}

/// A manifest on the disk against the committed schema.
fn valid(folder: &Path) {
    let manifest =
        serde_json::from_slice(&std::fs::read(folder.join("MANIFEST.json")).unwrap()).unwrap();
    let schema = schema::manifest();
    assert_eq!(
        schema::errors(&schema, &schema, &manifest, ""),
        Vec::<String>::new()
    );
}

/// The events of a folder by id, from the files.
fn ids(folder: &Path) -> Vec<String> {
    rows(folder, IDS)
}

const IDS: &str = "SELECT id FROM read_parquet('events/**/*.parquet')";

/// The rows of a file of sightings, one line each.
const SEEN_LINE: &str = "concat_ws('|', id, url, relay, method, access, coalesce(CAST(import_id AS VARCHAR), '-'), \
     epoch_ms(first_seen), insert_day)";

fn seen_line(event: &Stored, s: &Seen) -> String {
    let (method, access) = fixture::access(s.method);
    let (url, relay) = fixture::urls(s.relay);
    let import = if s.src == 0 {
        "-".to_owned()
    } else {
        s.src.to_string()
    };
    format!(
        "{}|{url}|{relay}|{method}|{access}|{import}|{}|{}",
        event.id(),
        s.at,
        day(s.ins)
    )
}

// Property: two exports of one filter and one cut have the same files with the same bytes, in both forms, although
// between them the parts of the tables merge, a replay writes the rows again, a relay changes its state and new rows
// enter. A month fills more than one file and more than one step of the cut into files; each Parquet file with a row
// is one row group; the events of one relay come in spans of `created_at`. Source of truth: `sha256sum` over the
// first folder, read back in the second, and DuckDB for the rows and the row groups; a sighting weighs 200 bytes, so
// its file ends with the row 671,089 (128 MiB / 200, up).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn byte_identical() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    for table in ["events", "sightings"] {
        exec(&db, &format!("SYSTEM STOP MERGES {}.{table}", db.name())).await;
    }
    // Many parts: ranges of the key that do not touch, then one over all of them.
    let events = |from: u64, n: u64, only: &str| {
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT number % 3, unhex(repeat(hex(sipHash64(intDiv(number, 40))), 4)) AS author, {NOV} + number % 80000, \
                    unhex(repeat(hex(sipHash64(number, 1)), 4)), unhex(repeat('ab', 64)), [['t', 'x']], \
                    repeat('ab', sipHash64(number) % 90) AS body, length(body), 'full', {CUT} \
             FROM numbers({from}, {n}) WHERE {only}"
        )
    };
    for quarter in 0..4 {
        let only = format!("intDiv(reinterpretAsUInt8(substring(author, 1, 1)), 64) = {quarter}");
        exec(&db, &events(0, 300_000, &only)).await;
    }
    exec(&db, &events(300_000, 40_000, "1")).await;
    let sightings = |from: u64, n: u64| {
        format!(
            "INSERT INTO sightings SELECT {NOV} + number % 80000, unhex(repeat(hex(sipHash64(number, 1)), 4)), 1, \
             'live', 0, fromUnixTimestamp64Milli({NOON}), {CUT}, number % 3 FROM numbers({from}, {n})"
        )
    };
    for from in [0, 340_000, 680_000] {
        exec(&db, &sightings(from, 340_000)).await;
    }
    // An address known first without its tags, then whole, and a request for the address with an empty `d`: it names
    // neither version once the row is whole, also while the parts still hold both.
    let whole = stored(9, NOV + 5, 30_023, &[&["d", "x"]], "known later", CUT);
    let bare = whole.clone().at_meta(&[]);
    let address = format!("30023:{}:", hex::encode(whole.event.pubkey.0));
    let request = stored(9, NOV + 6, 5, &[&["a", &address]], "", CUT);
    put_events(&db, &[bare]).await;
    put_events(&db, &[whole.clone(), request]).await;
    fixture::put_graph(&db, &SPANS, CUT).await;
    fixture::ranking(41, CUT).write(&db).await;
    let jsonl = |out: &str| ExportCmd {
        format: Form::Jsonl,
        kinds: vec![1, 0, 1],
        relay: Some("wss://a.example".to_owned()),
        ..command(&dir.join(out))
    };
    // The two forms of one cut do not wait for each other: most of an export is its statements, one after the other.
    let both = async |whole: &str, lines: &str| {
        let whole = export(&db, command(&dir.join(whole)));
        let both = async { tokio::join!(whole, export(&db, jsonl(lines))) };
        let (whole, lines) = fixture::beside_collect(&db, both).await;
        [whole, lines].map(|done| done.unwrap().0.unwrap())
    };
    let first = both("a", "a-lines").await;

    for table in ["events", "sightings"] {
        exec(&db, &format!("SYSTEM START MERGES {}.{table}", db.name())).await;
    }
    exec(&db, &events(100_000, 50_000, "1")).await;
    exec(&db, &sightings(100_000, 50_000)).await;
    exec(&db, "OPTIMIZE TABLE events FINAL").await;
    exec(&db, "OPTIMIZE TABLE sightings FINAL").await;
    exec(&db, "OPTIMIZE TABLE list_span FINAL").await;
    fixture::put_graph(&db, &SPANS, CUT).await;
    fixture::ranking(42, TODAY).write(&db).await;
    exec(&db, &sightings(200_000, 20_000)).await;
    let entered = stored(9, NOV, 1, &[], "entered between the exports", TODAY);
    put_events(&db, std::slice::from_ref(&entered)).await;
    exec(
        &db,
        &format!("INSERT INTO relay_state_log VALUES (1, fromUnixTimestamp64Milli({NOON}), 'dormant', 'active', 'up', 'answered', 0, 'validated', 10)"),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects, families, vantage) \
             SELECT 10, 1, fromUnixTimestamp64Milli({NOON}) AS at, at, 'ok', 'ok', 3, 'v4', 'ez'"
        ),
    )
    .await;

    for (one, two) in first.into_iter().zip(both("b", "b-lines").await) {
        let other: Vec<_> = one
            .files
            .iter()
            .zip(&two.files)
            .filter(|(a, b)| a != b)
            .collect();
        assert!(other.is_empty(), "{other:?}");
        assert_eq!(one, two);
    }
    for (a, b) in [("a", "b"), ("a-lines", "b-lines")] {
        let (a, b) = (dir.join(a), dir.join(b));
        assert_eq!(files(&a), files(&b));
        let sums = |d: &Path| std::fs::read_to_string(d.join("SHA256SUMS")).unwrap();
        assert_eq!(sums(&a), sums(&b));
        sums_hold(&a);
        sums_hold(&b);
        valid(&b);
    }
    let a = dir.join("a");
    let fixture = fixture::events();
    let old: Vec<&Stored> = fixture.iter().filter(|e| e.ins <= CUT).collect();
    let copies: usize = fixture
        .iter()
        .enumerate()
        .map(|(n, e)| {
            fixture::sightings(n, e)
                .iter()
                .filter(|s| s.ins <= CUT)
                .count()
        })
        .sum();
    for (table, key, rows) in [
        (
            "events",
            "(kind, pubkey, created_at, id)",
            340_000 + old.len() + 2,
        ),
        ("sightings", "(created_at, id)", 1_020_000 + copies),
    ] {
        let read = format!("SELECT count(*) FROM read_parquet('{table}/**/*.parquet')");
        assert_eq!(duckdb(&a, &read), [rows.to_string()], "{table}");
        // each file goes on in the order of the store key where the one before it ended
        let broken = format!(
            "SELECT count(*) FROM (SELECT {key} AS k, lag({key}) OVER (ORDER BY filename, file_row_number) AS before \
             FROM read_parquet('{table}/month=2026-11/*.parquet', filename = true, file_row_number = true)) \
             WHERE before > k"
        );
        assert_eq!(duckdb(&a, &broken), ["0"], "{table}");
        let month = files(&a);
        let month = month
            .iter()
            .filter(|f| f.starts_with(&format!("{table}/month=2026-11/")));
        assert_eq!(month.count(), 2, "{table}");
    }
    let groups = "SELECT file_name, num_row_groups FROM parquet_file_metadata('**/*.parquet') WHERE num_row_groups <> least(num_rows, 1)";
    assert_eq!(duckdb(&a, groups), Vec::<String>::new());
    let first =
        "SELECT num_rows FROM parquet_file_metadata('sightings/month=2026-11/part-0000.parquet')";
    assert_eq!(duckdb(&a, first), ["671089"]);
    // the relay has 1.02 M ids in the month, so its events are read in three spans of `created_at`: each event once
    let lines = dir.join("a-lines/events/**/*.jsonl.zst");
    let lines = lines.display();
    let same = format!(
        "SELECT (SELECT count(*) FROM read_json('{lines}')) - count(*), \
         count(*) FILTER (id NOT IN (SELECT id FROM read_json('{lines}'))), count(*) > 200000 \
         FROM read_parquet('events/**/*.parquet') WHERE kind IN (0, 1) AND level = 'full' \
         AND id IN (SELECT id FROM read_parquet('sightings/**/*.parquet') WHERE relay = 'wss://a.example')"
    );
    assert_eq!(duckdb(&a, &same), ["0,0,true"]);
    let month = files(&dir.join("a-lines"));
    let month = month
        .iter()
        .filter(|f| f.starts_with("events/month=2026-11/"));
    assert_eq!(month.count(), 3);
    let marks = format!(
        "SELECT level, deletion_requested FROM read_parquet('events/**/*.parquet') WHERE id = '{}'",
        whole.id()
    );
    assert_eq!(duckdb(&a, &marks), ["full,false"]);
}

// Property: an export at noon, new rows on that day and on the next (one an old event that enters late), then
// `--after` its manifest once the next day is closed: the two folders together hold every row once, with a filter on
// a relay too, where an old event enters with its first copy there. Source of truth: the fixture and the rows added
// here; `sha256sum` for the base.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_is_a_delta() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let on_relay = |out: &str| ExportCmd {
        relay: Some(SECRET.to_owned()),
        ..command(&dir.join(out))
    };
    export(&db, command(&dir.join("base"))).await.unwrap();
    export(&db, on_relay("relay-base")).await.unwrap();

    let mut events = fixture::events();
    let mut seen: Vec<(usize, Seen)> = events
        .iter()
        .enumerate()
        .flat_map(|(n, e)| fixture::sightings(n, e).into_iter().map(move |s| (n, s)))
        .collect();
    let old = events.len();
    events.push(stored(1, NOV + 100, 1, &[], "the same day", TODAY));
    events.push(stored(1, NOV + 101, 1, &[], "the next day", TODAY + 1));
    events.push(stored(
        1,
        OCT + 101,
        1,
        &[],
        "an old event, the next day",
        TODAY + 1,
    ));
    put_events(&db, &events[old..]).await;
    let mut new: Vec<(usize, Seen)> = (old..events.len())
        .flat_map(|n| {
            fixture::sightings(n, &events[n])
                .into_iter()
                .map(move |s| (n, s))
        })
        .collect();
    // the first copy on the relay 3 of an event that the base folder holds from relay 1 alone
    let known = 1;
    new.push((
        known,
        Seen {
            relay: 3,
            method: "req",
            src: 0,
            at: NOON,
            ins: TODAY,
        },
    ));
    put_sightings(
        &db,
        &new.iter()
            .map(|(n, s)| (&events[*n], *s))
            .collect::<Vec<_>>(),
    )
    .await;
    seen.extend(new);

    // the day of the new rows is not closed: nothing can follow the base yet
    let after = |out: &str, base: &str, relay: Option<&str>| ExportCmd {
        after: Some(dir.join(base).join("MANIFEST.json")),
        relay: relay.map(str::to_owned),
        ..command(&dir.join(out))
    };
    let (code, text) = refusal(export(&db, after("delta", "base", None)).await);
    assert_eq!(code, 2);
    assert!(
        text.contains(&format!("the first, {}", day(TODAY))),
        "{text}"
    );
    assert!(!dir.join("delta").exists());

    close_day(&db, TODAY + 1).await;
    let (manifest, said) = export(&db, after("delta", "base", None)).await.unwrap();
    let cut = manifest.unwrap().cut;
    assert_eq!((cut.as_of, cut.after), (day(TODAY + 1), Some(day(CUT))));
    let sum = Command::new("sha256sum")
        .arg(dir.join("base/MANIFEST.json"))
        .output()
        .unwrap();
    assert_eq!(
        cut.base_sha256.unwrap(),
        String::from_utf8(sum.stdout).unwrap()[..64]
    );
    assert!(!said.contains("another filter"), "{said}");
    valid(&dir.join("delta"));
    let (_, said) = export(&db, after("other", "relay-base", None))
        .await
        .unwrap();
    assert!(said.contains("another filter"), "{said}");
    export(&db, after("relay-delta", "relay-base", Some(SECRET)))
        .await
        .unwrap();
    let both = |table: &str, a: &str, b: &str, line: &str| {
        rows(
            &dir.join("base"),
            &format!(
                "SELECT {line} FROM read_parquet(['../{a}/{table}/**/*.parquet', '../{b}/{table}/**/*.parquet'])"
            ),
        )
    };
    assert_eq!(
        both("events", "base", "delta", "id"),
        sorted(events.iter().map(Stored::id).collect())
    );
    let lines = |of: &dyn Fn(&Seen) -> bool| {
        sorted(
            seen.iter()
                .filter(|(_, s)| of(s))
                .map(|(n, s)| seen_line(&events[*n], s))
                .collect(),
        )
    };
    assert_eq!(
        both("sightings", "base", "delta", SEEN_LINE),
        lines(&|_| true)
    );
    // with a delta of no row, over which a view gives a key once too
    close_day(&db, TODAY + 2).await;
    let none = export(&db, after("none", "delta", None)).await.unwrap().0;
    let none = none.unwrap();
    assert_eq!(
        (none.tables["events"].rows, none.tables["sightings"].rows),
        (0, 0)
    );
    let three = ["../base", "../delta", "../none"];
    for (view, key) in [
        ("bb.event", "id"),
        ("bb.session", "id"),
        ("bb.relay", "url"),
    ] {
        let sql = format!("SELECT count(*) = count(DISTINCT {key}), count(*) > 0 FROM {view}");
        assert_eq!(
            over(&dir.join("none"), &three, &sql),
            ["true,true"],
            "{view}"
        );
    }
    let read = "SELECT count(*) FROM bb.event UNION ALL \
                SELECT DISTINCT CAST(epoch(as_of) AS BIGINT) // 86400 FROM bb.relay_day('')";
    assert_eq!(
        over(&dir.join("base"), &three, read),
        sorted(vec![events.len().to_string(), (TODAY + 2).to_string()])
    );
    let there: BTreeSet<String> = seen
        .iter()
        .filter(|(_, s)| s.relay == 3)
        .map(|(n, _)| events[*n].id())
        .collect();
    assert!(
        there.contains(&events[known].id())
            && !ids(&dir.join("relay-base")).contains(&events[known].id())
    );
    assert_eq!(
        both("events", "relay-base", "relay-delta", "id"),
        there.into_iter().collect::<Vec<_>>()
    );
    assert_eq!(
        both("sightings", "relay-base", "relay-delta", SEEN_LINE),
        lines(&|s| s.relay == 3)
    );
}

/// The lines of the files of a table in a JSONL folder, with the folder of each.
fn lines(folder: &Path, table: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for path in files(folder)
        .iter()
        .filter(|f| f.starts_with(&format!("{table}/")))
    {
        let text = Command::new("zstd")
            .args(["-dc", folder.join(path).to_str().unwrap()])
            .output()
            .unwrap();
        assert!(text.status.success());
        let month = path.rsplit_once('/').unwrap().0.to_owned();
        out.extend(
            String::from_utf8(text.stdout)
                .unwrap()
                .lines()
                .map(|l| (month.clone(), l.to_owned())),
        );
    }
    out
}

// Property: a JSONL export writes each event at level full as its author signed it, in the folder of its month, and
// says how many it left out at each other level; a line of the sightings has its nine keys and every value of the
// copy, a copy of an event that was left out too. Source of truth: the event check of the crate `nostr` for the
// signed events, `zstd` for the files, and the fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jsonl_full_only() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let out = dir.join("lines");
    let (manifest, said) = export(
        &db,
        ExportCmd {
            format: Form::Jsonl,
            ..command(&out)
        },
    )
    .await
    .unwrap();
    let tables = manifest.unwrap().tables;
    let events: Vec<(usize, Stored)> = fixture::events()
        .into_iter()
        .enumerate()
        .filter(|(_, e)| e.ins <= CUT)
        .collect();
    let full: BTreeMap<String, &Stored> = events
        .iter()
        .filter(|(_, e)| e.level == "full")
        .map(|(_, e)| (e.id(), e))
        .collect();
    let written = lines(&out, "events");
    assert_eq!(
        (written.len(), tables["events"].rows),
        (full.len(), count(full.len()))
    );
    for (month, line) in &written {
        let json: serde_json::Value = serde_json::from_str(line).unwrap();
        let keys: BTreeSet<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "id",
                "pubkey",
                "created_at",
                "kind",
                "tags",
                "content",
                "sig"
            ])
        );
        let e = &full[json["id"].as_str().unwrap()].event;
        let signed = bigbrotr_core::parse(line.as_bytes()).unwrap().event;
        assert_eq!(&signed, e);
        // that crate takes no tag with no value, which NIP-01 allows
        if e.tags.iter().all(|t| !t.is_empty()) {
            nostr::prelude::Event::from_json(line)
                .unwrap()
                .verify()
                .unwrap();
        } else {
            bigbrotr_core::verify::stored(&signed).unwrap();
        }
        let of = match e.created_at {
            0..1_577_836_800 => "1970-01",
            u64::MAX => "2040-01",
            NOV.. => "2026-11",
            _ => "2026-10",
        };
        assert_eq!(*month, format!("events/month={of}"));
    }
    assert!(said.contains("left out  events 1 lean, 1 meta:"), "{said}");
    let next = format!(
        "next time:\n  bigbrotr export --after {}/MANIFEST.json \\\n      --out <DIR> --format jsonl\n",
        out.display()
    );
    assert!(said.ends_with(&next), "{said}");

    let mut seen: Vec<String> = Vec::new();
    for (n, event) in &events {
        for s in fixture::sightings(*n, event) {
            let (method, access) = fixture::access(s.method);
            let (url, relay) = fixture::urls(s.relay);
            let import = if s.src == 0 {
                "null".to_owned()
            } else {
                s.src.to_string()
            };
            seen.push(format!(
                "{{\"id\":\"{}\",\"created_at\":{},\"kind\":{},\"url\":\"{url}\",\"relay\":\"{relay}\",\
                 \"method\":\"{method}\",\"access\":\"{access}\",\"import_id\":{import},\"first_seen_ms\":{}}}",
                event.id(),
                event.event.created_at,
                event.event.kind.0,
                s.at
            ));
        }
    }
    let written: Vec<String> = lines(&out, "sightings")
        .into_iter()
        .map(|(_, l)| l)
        .collect();
    assert_eq!(sorted(written), sorted(seen));
}

// Property: while no insert day is closed, whatever the checkpoints of a locator and of the checks say, `export`
// exits 2, names the first insert day and the time from which it can be exported, and makes no folder; a record with
// no event has none. With a closed day, the plan counts the rows that entered after it, and a plan makes no folder.
// Source of truth: the days of the fixture, and the counts of this test over the raw tables.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_closed_day() {
    let db = fixture::empty().await;
    let dir = Dir::new(&db);
    let out = dir.join("out");
    let (code, text) = refusal(export(&db, command(&out)).await);
    assert_eq!(
        (code, text.contains("the record holds no event yet")),
        (2, true),
        "{text}"
    );

    let db = fixture::record().await;
    exec(&db, "TRUNCATE TABLE derived_state").await;
    exec(
        &db,
        &format!(
            "INSERT INTO derived_state VALUES ('tags', {CUT}, 1, 1, 0, [], [], 'ok', now64(3)), \
             ('relay_health_day', {CUT}, 1, 1, 0, [], [], 'ok', now64(3)), \
             ('kind_day', {CUT}, 1, 1, 0, [], [], 'failed', now64(3))"
        ),
    )
    .await;
    for closed in [None, Some(OLD - 1)] {
        if let Some(day) = closed {
            close_day(&db, day).await;
        }
        let (code, text) = refusal(export(&db, command(&out)).await);
        assert_eq!(code, 2);
        let says = format!(
            "no insert day can be exported yet: the first, {}, is counted from {} 00:30 UTC on",
            day(OLD),
            day(OLD + 1)
        );
        assert!(text.starts_with(&says), "{text}");
        assert!(!out.exists());
    }

    close_day(&db, CUT).await;
    let mut after = 0;
    for (table, key, when) in [
        ("events", "id", "ins"),
        ("sightings", "(id, relay, method, src)", "ins"),
        ("transitions", "(created_at, id, relay, at)", "ins"),
        ("retention", "(relay, at, session)", "ins"),
        ("samples", "(relay, session, id)", "ins"),
        ("sessions", "id", "ins"),
        ("checks", "(type, relay, at)", "toUInt16(toDate(at, 'UTC'))"),
    ] {
        let n: u64 = db
            .clickhouse()
            .query(&format!(
                "SELECT uniqExact({key}) FROM {table} WHERE {when} > {CUT}"
            ))
            .fetch_one()
            .await
            .unwrap();
        assert!(n > 0, "{table}");
        after += n;
    }
    let (manifest, said) = export(
        &db,
        ExportCmd {
            dry_run: true,
            ..command(&out)
        },
    )
    .await
    .unwrap();
    assert!(manifest.is_none());
    let line = format!(
        "cut rows inserted up to insert day {}\n          {after} rows entered after it and are in no folder:\n          \
         export --after this manifest once {} is closed\n",
        day(CUT),
        day(CUT + 1)
    );
    assert!(said.contains(&line), "{said}");
    assert!(!out.exists());
}

/// The export of the process that `manifest_last` and `no_room` start: the child of this test binary writes the folder of
/// `BB_EXPORT_OUT`, prints each table when it is written, and with `BB_EXPORT_HOLD` stays there after the first.
#[allow(clippy::print_stdout)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child() {
    let Ok(out) = std::env::var("BB_EXPORT_OUT") else {
        return;
    };
    let var = |name: &str| std::env::var(name).unwrap();
    let store = Store::connect(&var("BB_EXPORT_CLICKHOUSE"), &var("BB_EXPORT_POSTGRES"))
        .await
        .unwrap();
    let hold = std::env::var_os("BB_EXPORT_HOLD").is_some();
    let of = observatory();
    let postgres_url = var("BB_EXPORT_POSTGRES");
    let run = of.run(
        Job {
            store: &store,
            postgres_url: &postgres_url,
            disk_free_min: DiskFreeMin::Bytes(1),
            turns: None,
        },
        NOON,
    );
    let done = command(Path::new(&out))
        .run(run, &mut |said| {
            if let Said::Table { name, .. } = said {
                println!("written {name}");
                if hold {
                    loop {
                        std::thread::park();
                    }
                }
            }
        })
        .await;
    let error = done.expect_err("the export of a child does not end");
    println!(
        "exit {} {error} {}",
        error.exit_code(),
        error.fix().unwrap_or_default()
    );
    println!("files {}", files(Path::new(&out)).join(" "));
}

/// The child on the database of `db`, as the last arguments of `program`.
fn in_child(db: &TempDb, program: &str, args: &[&str], out: &Path) -> Command {
    let clickhouse = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let mut command = Command::new(program);
    command
        .args(args)
        .args(["--exact", "export::child", "--nocapture"])
        .env("BB_EXPORT_OUT", out)
        .env(
            "BB_EXPORT_CLICKHOUSE",
            format!("{}/{}", clickhouse.trim_end_matches('/'), db.name()),
        )
        .env("BB_EXPORT_POSTGRES", db.postgres_url())
        .stdout(Stdio::piped());
    command
}

// Property: a killed export leaves files and no manifest; a second run into its folder exits 2, names the folder and
// changes nothing there; a plan of `--dry-run` into it is refused too, and into a new folder writes nothing. Source of
// truth: the file system after `SIGKILL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_last() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let out = dir.join("out");
    let this = std::env::current_exe().unwrap();
    let mut child = in_child(&db, this.to_str().unwrap(), &[], &out)
        .env("BB_EXPORT_HOLD", "1")
        .spawn()
        .unwrap();
    let written = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(Result::unwrap)
        .find(|l| l.contains("written "))
        .expect("the child writes a table");
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(written.ends_with("written stats"), "{written}");
    let left = files(&out);
    assert!(
        !left.is_empty() && left.iter().all(|f| f.starts_with("stats/")),
        "{left:?}"
    );
    for dry_run in [false, true] {
        let (code, text) = refusal(
            export(
                &db,
                ExportCmd {
                    dry_run,
                    ..command(&out)
                },
            )
            .await,
        );
        assert_eq!(code, 2);
        assert!(
            text.contains(&format!("the folder {} is not empty", out.display()))
                && !text.contains("delete"),
            "{text}"
        );
        assert_eq!(files(&out), left);
    }
    // an empty folder is taken, and a complete one is not
    let new = dir.join("new");
    std::fs::create_dir(&new).unwrap();
    export(
        &db,
        ExportCmd {
            dry_run: true,
            ..command(&new)
        },
    )
    .await
    .unwrap();
    assert_eq!(files(&new), Vec::<String>::new());
    export(&db, command(&new)).await.unwrap();
    let sums = std::fs::read_to_string(new.join("SHA256SUMS")).unwrap();
    assert_eq!(refusal(export(&db, command(&new)).await).0, 2);
    assert_eq!(
        std::fs::read_to_string(new.join("SHA256SUMS")).unwrap(),
        sums
    );
}

// Property: an export on a full disk exits 1, names the cause and the folder to delete, and leaves no manifest there.
// Source of truth: a file system of 48 KiB in a mount namespace of the child, and its list of files.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_room() {
    let namespace = Command::new("unshare").args(["-Urm", "true"]).status();
    assert!(
        namespace.is_ok_and(|s| s.success()),
        "unshare makes no mount namespace"
    );
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let small = dir.join("small");
    std::fs::create_dir(&small).unwrap();
    let mount = format!(
        "mount -t tmpfs -o size=48k tmpfs '{}' && exec \"$0\" \"$@\"",
        small.display()
    );
    let this = std::env::current_exe().unwrap();
    let out = small.join("out");
    let done = in_child(
        &db,
        "unshare",
        &["-Urm", "sh", "-c", &mount, this.to_str().unwrap()],
        &out,
    )
    .output()
    .unwrap();
    let said = String::from_utf8(done.stdout).unwrap();
    assert!(done.status.success(), "{said}");
    let exit = said.lines().find(|l| l.contains("exit ")).unwrap();
    assert!(
        exit.contains("exit 1 export stopped: ") && exit.contains("No space left on device"),
        "{exit}"
    );
    assert!(
        exit.contains(&format!("{} has no MANIFEST.json", out.display())),
        "{exit}"
    );
    let left = said.lines().find(|l| l.starts_with("files ")).unwrap();
    assert!(
        left.contains("relays/part-0000.parquet") && !left.contains("MANIFEST"),
        "{left}"
    );
}

// Property: a target that this user cannot write exits 2 and names it; each wrong value of a flag exits 2 with its
// name, and a relay that the registry does not hold exits 4 without its URL, which can hold a secret; none makes a
// folder. Source of truth: the file system, and docs/spec/cli.md#exit-codes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refusals() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let locked = dir.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = locked.join("out");
    let (code, text) = refusal(export(&db, command(&out)).await);
    assert_eq!(code, 2);
    assert!(
        text.contains(&format!("cannot make the folder {}", out.display())),
        "{text}"
    );
    // an empty folder that is there and takes no file
    let (code, text) = refusal(export(&db, command(&locked)).await);
    assert_eq!(code, 2);
    assert!(
        text.contains(&format!("cannot make the folder {}", locked.display()))
            && !text.contains("delete"),
        "{text}"
    );
    let file = dir.join("file");
    std::fs::write(&file, "{\"format\":\"bigbrotr.export/1\"}").unwrap();
    assert_eq!(refusal(export(&db, command(&file)).await).0, 2);

    let out = dir.join("out");
    let some = |text: &str| Some(text.to_owned());
    let base = || command(&out);
    for (cmd, code, says) in [
        (
            ExportCmd {
                since: some("yesterday"),
                ..base()
            },
            2,
            "--since: \"yesterday\" is not a time",
        ),
        (
            ExportCmd {
                until: some("2026-02-30"),
                ..base()
            },
            2,
            "--until: \"2026-02-30\" is not a time",
        ),
        (
            ExportCmd {
                since: some("2026-11-02"),
                until: some("2026-11-01"),
                ..base()
            },
            2,
            "--since is after --until",
        ),
        (
            ExportCmd {
                relay: some("https://a.example"),
                ..base()
            },
            2,
            "--relay: ",
        ),
        (
            ExportCmd {
                relay: some("wss://a.example/0a1b2c3d4e5f"),
                ..base()
            },
            4,
            "the registry does not hold this URL",
        ),
        (
            ExportCmd {
                after: Some(dir.join("none.json")),
                ..base()
            },
            2,
            "none.json: ",
        ),
        (
            ExportCmd {
                after: Some(file.clone()),
                ..base()
            },
            2,
            "file: not a manifest",
        ),
    ] {
        let (exit, text) = refusal(export(&db, cmd).await);
        assert_eq!(exit, code, "{text}");
        assert!(
            text.contains(says) && !text.contains("0a1b2c3d4e5f"),
            "{text}"
        );
        assert!(!out.exists());
    }
}

// Property: a filter selects the events of its kinds in its window, both ends included, and of a relay under each of
// its URLs; the sightings follow it, the sessions that overlap it too, and the manifest names it. A filter that no row
// meets gives a complete folder whose views read and hold nothing. The exports run at once, beside a collect. Source of
// truth: the fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filters() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let events: Vec<(usize, Stored)> = fixture::events()
        .into_iter()
        .enumerate()
        .filter(|(_, e)| e.ins <= CUT)
        .collect();
    let some = |text: &str| Some(text.to_owned());
    let base = |out: &str| command(&dir.join(out));
    type Holds = fn(usize, &Stored) -> bool;
    let cases: [(&str, ExportCmd, Holds, &str); 6] = [
        (
            "window",
            ExportCmd {
                kinds: vec![5, 1],
                since: Some((NOV + 1).to_string()),
                until: Some((NOV + 10).to_string()),
                ..base("window")
            },
            |_, e| {
                [1, 5].contains(&e.event.kind.0)
                    && (NOV + 1..=NOV + 10).contains(&e.event.created_at)
            },
            "2",
        ),
        (
            "month",
            ExportCmd {
                since: some("2026-10"),
                until: some("2026-10"),
                ..base("month")
            },
            |_, e| (OCT..NOV - 10_000).contains(&e.event.created_at),
            "3,4",
        ),
        (
            "ends",
            ExportCmd {
                since: some("18446744073709551615"),
                ..base("ends")
            },
            |_, e| e.event.created_at == u64::MAX,
            "-",
        ),
        (
            "alias",
            ExportCmd {
                relay: some("ws://a.example"),
                ..base("alias")
            },
            |_, _| true,
            "1,2,4",
        ),
        (
            "secret",
            ExportCmd {
                relay: some(SECRET),
                ..base("secret")
            },
            |n, _| n % 4 == 0,
            "3",
        ),
        (
            "none",
            ExportCmd {
                kinds: vec![9],
                ..base("none")
            },
            |_, _| false,
            "1,2,3,4",
        ),
    ];
    let exports = cases.iter().map(|(_, cmd, ..)| export(&db, cmd.clone()));
    let done = beside_collect(&db, join_all(exports)).await;
    for ((name, cmd, holds, sessions), done) in cases.into_iter().zip(done) {
        let (manifest, said) = done.unwrap();
        let manifest = manifest.unwrap();
        let folder = dir.join(name);
        valid(&folder);
        sums_hold(&folder);
        let held: Vec<&(usize, Stored)> = events.iter().filter(|(n, e)| holds(*n, e)).collect();
        assert_eq!(manifest.tables["events"].rows, count(held.len()), "{name}");
        match name {
            "window" => {
                assert_eq!(manifest.filter.kinds, Some(vec![1, 5]));
                // NOV is 2026-11-01T02:26:40Z (`date -u`)
                let next = format!(
                    "next time:\n  bigbrotr export --after {}/MANIFEST.json \\\n      --out <DIR> --kinds 1,5 \
                     --since 2026-11-01T02:26:41Z --until 2026-11-01T02:26:50Z\n",
                    folder.display()
                );
                assert!(said.contains(&next), "{said}");
                assert_eq!(
                    (manifest.filter.since, manifest.filter.until),
                    (Some(NOV + 1), Some(NOV + 10))
                );
            }
            "month" => assert_eq!(
                (manifest.filter.since, manifest.filter.until),
                (Some(1_790_812_800), Some(1_793_491_199))
            ),
            "alias" => assert_eq!(manifest.filter.relay.as_deref(), Some("wss://a.example")),
            "secret" => assert_eq!(manifest.filter.relay.as_deref(), Some(SECRET)),
            _ => {}
        }
        let views = [
            ("bb.event", held.is_empty()),
            ("bb.sighting", held.is_empty()),
            ("bb.relay", false),
            ("bb.relay_check_latest", false),
            // the counts of the whole installation
            ("bb.kind_day", false),
            ("bb.relay_day('')", false),
            ("bb.relay_first", false),
            ("bb.restricted_served", false),
            ("bb.relay_kind_month('')", false),
            ("bb.delay_first", false),
            ("bb.relay_lag", false),
            ("bb.relay_removal_month", false),
            ("bb.replication", false),
            ("bb.relay_span", held.is_empty()),
            ("bb.author_kind", held.is_empty()),
            ("bb.author_day", held.is_empty()),
            ("bb.active_authors", held.is_empty()),
            ("bb.author_relay", held.is_empty()),
        ];
        let mut asked = vec![
            IDS.to_owned(),
            format!("SELECT {SEEN_LINE} FROM read_parquet('sightings/**/*.parquet')"),
            "SELECT coalesce(string_agg(id, ',' ORDER BY id), '-') FROM bb.session".to_owned(),
        ];
        asked.extend(views.map(|(view, _)| format!("SELECT count(*) = 0 FROM {view}")));
        let mut answers = fixture::answers(&folder, &asked).into_iter();
        let mut answer = || answers.next().unwrap();
        assert_eq!(
            sorted(answer()),
            sorted(held.iter().map(|(_, e)| e.id()).collect()),
            "{name}"
        );
        let of_relay = |s: &Seen| match cmd.relay.as_deref() {
            None => true,
            Some(SECRET) => s.relay == 3,
            Some(_) => [1, 2].contains(&s.relay),
        };
        let seen: Vec<String> = held
            .iter()
            .flat_map(|(n, e)| {
                fixture::sightings(*n, e)
                    .into_iter()
                    .filter(of_relay)
                    .map(move |s| seen_line(e, &s))
            })
            .collect();
        assert_eq!(sorted(answer()), sorted(seen), "{name}");
        assert_eq!(
            answer(),
            [if sessions.contains(',') {
                format!("\"{sessions}\"")
            } else {
                sessions.to_owned()
            }],
            "{name}"
        );
        for (view, empty) in views {
            assert_eq!(answer(), [empty.to_string()], "{name} {view}");
        }
    }
}

/// The second of a UTC day, by coreutils.
fn second(day: &str) -> u64 {
    let out = Command::new("date")
        .args(["-u", "-d", day, "+%s"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

// Property: the folder of a month holds each session whose window meets the month: the window that a history session
// covered, or the one that it asked when it covered nothing, so a refusal is in the month that was refused and not in
// the one after, where `t_from = t_to` lies; and the arrival window of a live session. The end of a window is not in
// it. A session with no window at all is in the month of its instant, and every session is in the folder with no
// filter. Source of truth: the months in the comments of this test, from docs/spec/data.md#sessions and
// docs/spec/collect.md#sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_of_a_month() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    exec(&db, "TRUNCATE TABLE sessions").await;
    let [oct, nov, dec] = ["2026-10-01", "2026-11-01", "2026-12-01"].map(second);
    let row = |id: u64,
               method: &str,
               status: &str,
               filter: &str,
               [t_from, t_to]: [u64; 2],
               ms: [u64; 2]| {
        let [started, ended] = ms.map(|ms| format!("fromUnixTimestamp64Milli({ms}, 'UTC')"));
        format!(
            "({id}, 1, 'anon', '{method}', '{filter}', {t_from}, {t_to}, {started}, {ended}, 'verified', '{status}')"
        )
    };
    let asked = |since: u64, end: u64| format!("{{\"since\":{since},\"until\":{}}}", end - 1);
    let walk = |id, status, [since, end]: [u64; 2], covered| {
        let later = (dec + 86_400) * 1000;
        row(
            id,
            "req",
            status,
            &asked(since, end),
            covered,
            [later, later + 60_000],
        )
    };
    let live = |id, ms| row(id, "live", "ok", "{}", [0, 0], ms);
    let rows = [
        // October
        walk(101, "ok", [oct, nov], [oct, nov]),
        walk(102, "refused_auth", [oct, nov], [nov, nov]),
        live(103, [(nov - 3600) * 1000, nov * 1000]),
        // November: the third walk stopped, and covered its last eleven days
        walk(111, "ok", [nov, dec], [nov, dec]),
        walk(112, "refused_auth", [nov, dec], [dec, dec]),
        walk(113, "interrupted", [nov, dec], [dec - 11 * 86_400, dec]),
        live(114, [nov * 1000, nov * 1000]),
        row(
            115,
            "neg",
            "violation",
            "{}",
            [dec - 1, dec - 1],
            [(dec + 60) * 1000, (dec + 61) * 1000],
        ),
        // both: a live session that ended in the first second of November, and the recovery of a gap
        live(121, [(nov - 3600) * 1000, nov * 1000 + 1]),
        row(
            122,
            "req",
            "interrupted",
            &asked(nov - 600, nov + 100),
            [nov + 100, nov + 100],
            [(nov + 99) * 1000, (nov + 101) * 1000],
        ),
    ];
    exec(
        &db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, tls, status) \
             VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
    for (name, since, until, holds) in [
        (
            "october",
            Some("2026-10"),
            Some("2026-10"),
            "101,102,103,121,122",
        ),
        (
            "november",
            Some("2026-11"),
            Some("2026-11"),
            "111,112,113,114,115,121,122",
        ),
        (
            "ten-days",
            Some("2026-11-01"),
            Some("2026-11-10"),
            "111,112,114,121,122",
        ),
        ("all", None, None, "101,102,103,111,112,113,114,115,121,122"),
    ] {
        let out = dir.join(name);
        let cmd = ExportCmd {
            since: since.map(str::to_owned),
            until: until.map(str::to_owned),
            ..command(&out)
        };
        let manifest = export(&db, cmd).await.unwrap().0.unwrap();
        let ids = "SELECT string_agg(id, ' ' ORDER BY id) FROM bb.session";
        assert_eq!(duckdb(&out, ids), [holds.replace(',', " ")], "{name}");
        assert_eq!(
            manifest.tables["sessions"].rows,
            count(holds.split(',').count()),
            "{name}"
        );
    }
}

// Property: two exports to one target never spoil each other: one writes the whole folder, the other exits 2, whether
// the folder was complete before it wrote or both run at one time, and its text tells nobody to delete the folder.
// Source of truth: `sha256sum` and the list of the files of the export that ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_exports_one_target() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let refused = |done, out: &Path| {
        let (code, text) = refusal(done);
        assert_eq!(code, 2, "{text}");
        let says = format!("the folder {} is not empty", out.display());
        assert!(text.contains(&says) && !text.contains("delete"), "{text}");
    };

    // the second one starts and ends between the plan of the first and its first file
    let out = dir.join("in-turn");
    let of = observatory();
    let postgres_url = db.postgres_url();
    let run = of.run(
        Job {
            store: db.store(),
            postgres_url: &postgres_url,
            disk_free_min: DiskFreeMin::Bytes(1),
            turns: None,
        },
        NOON,
    );
    let mut complete = Vec::new();
    let first = command(&out)
        .run(run, &mut |said| {
            if matches!(said, Said::Plan(_)) {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current()
                        .block_on(export(&db, command(&out)))
                        .unwrap();
                });
                complete = files(&out);
            }
        })
        .await;
    refused(
        first.map(|done| (fixture::manifest(done), String::new())),
        &out,
    );
    assert!(complete.contains(&"MANIFEST.json".to_owned()));
    assert_eq!(files(&out), complete);
    sums_hold(&out);
    valid(&out);

    let out = dir.join("at-once");
    let (a, b) = tokio::join!(export(&db, command(&out)), export(&db, command(&out)));
    let (won, lost) = if a.is_ok() { (a, b) } else { (b, a) };
    won.unwrap();
    refused(lost, &out);
    assert_eq!(files(&out), complete);
    sums_hold(&out);
}

// Property: `--month` is the first to the last second of a month (UTC): the event at each end is in the folder, and the
// ones a second outside are not; the plan prints both days. February has its days, and a month with no event gives a
// complete folder with none. `--month` beside `--since` or `--until`, and a text that is no month, are exit 2. Source
// of truth: the four events of this test, and `date -u -d` for their seconds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn month_is_both_ends() {
    let db = fixture::empty().await;
    let dir = Dir::new(&db);
    // 2027-05-01T00:00:00Z and 2027-05-31T23:59:59Z
    let (first, last) = (1_809_129_600, 1_811_807_999);
    let events = [first - 1, first, last, last + 1].map(|at| stored(1, at, 1, &[], "", CUT));
    put_events(&db, &events).await;
    let seen: Vec<(&Stored, Seen)> = events
        .iter()
        .enumerate()
        .map(|(n, e)| (e, fixture::sightings(n + 1, e)[0]))
        .collect();
    put_sightings(&db, &seen).await;
    close_day(&db, CUT).await;
    let of = |month: &str, out: &str| ExportCmd {
        month: Some(month.to_owned()),
        ..command(&dir.join(out))
    };

    let (manifest, said) = export(&db, of("2027-05", "may")).await.unwrap();
    let manifest = manifest.unwrap();
    let line = "created_at 2027-05-01 → 2027-05-31 (UTC), both days included\n";
    assert!(said.contains(line), "{said}");
    assert!(said.ends_with(" --month 2027-05\n"), "{said}");
    assert_eq!(
        (manifest.filter.since, manifest.filter.until),
        (Some(first), Some(last))
    );
    let held: u64 = manifest.tables["events"].rows;
    assert_eq!((held, manifest.tables["sightings"].rows), (2, 2));
    let file = manifest
        .files
        .iter()
        .find(|f| f.path.starts_with("events/"));
    assert_eq!(file.unwrap().created_at, Some([first, last]));
    assert_eq!(
        ids(&dir.join("may")),
        sorted(events[1..3].iter().map(Stored::id).collect())
    );

    let (manifest, said) = export(&db, of("2028-02", "none")).await.unwrap();
    let line = "created_at 2028-02-01 → 2028-02-29 (UTC), both days included\n";
    assert!(said.contains(line), "{said}");
    assert_eq!(manifest.unwrap().tables["events"].rows, 0);
    valid(&dir.join("none"));
    sums_hold(&dir.join("none"));

    for month in ["2027-13", "2027-05-01", "may", ""] {
        let (code, text) = refusal(export(&db, of(month, "refused")).await);
        assert_eq!(code, 2);
        assert!(text.contains("is not a month"), "{text}");
        assert!(!dir.join("refused").exists());
    }
    for other in ["--since", "--until"] {
        let words = [
            "export", "--out", "x", "--month", "2027-05", other, "2027-05",
        ];
        let e = Pasted::try_parse_from(words).err().unwrap();
        assert_eq!(e.kind(), clap::error::ErrorKind::ArgumentConflict);
        assert_eq!(e.exit_code(), 2);
    }
}

/// The words of a command of `export`, read as the binary reads them.
#[derive(Parser)]
struct Pasted {
    #[command(flatten)]
    export: ExportCmd,
}

/// The options of the command `text`, as `sh` splits it and the binary reads it.
fn pasted(text: &str) -> ExportCmd {
    let script = format!("bigbrotr() {{ printf '%s\\n' \"$@\"; }}\n{text}");
    let words = Command::new("sh").args(["-c", &script]).output().unwrap();
    let words = String::from_utf8(words.stdout).unwrap();
    Pasted::try_parse_from(words.lines()).unwrap().export
}

// Property: a person can paste the command that `next time` prints: it is the same export again, with each option of
// the run, after the folder of the run; and the shell runs nothing that stands in the path or in the URL. The command
// that an export with no folder prints is the one of the run. Source of truth: `sh`, which splits the text, and the
// options of the command.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn next_time_is_pasted() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let url = "wss://h.example/$(id);x&y";
    exec(
        &db,
        &format!(
            "INSERT INTO relays VALUES (9, '{url}', 'clearnet', 1, 1, 0, fromUnixTimestamp64Milli({}), 'seed')",
            i64::from(CUT) * 86_400_000
        ),
    )
    .await;
    for (name, format) in [("it's a folder", Form::Parquet), ("lines", Form::Jsonl)] {
        let run = ExportCmd {
            kinds: vec![1, 5],
            since: Some("2026-10-01T00:00:00Z".to_owned()),
            until: Some("2026-11-30T23:59:59Z".to_owned()),
            relay: Some(url.to_owned()),
            format,
            public: format == Form::Jsonl,
            ..command(&dir.join(name))
        };
        let (_, said) = export(&db, run.clone()).await.unwrap();
        let next = said.split_once("next time:\n").unwrap().1;
        // with no `..`: an option that is added later has to be judged here too
        let ExportCmd {
            out,
            kinds,
            since,
            until,
            month,
            relay,
            format,
            after,
            graph,
            public,
            dry_run,
        } = pasted(&next.replace("<DIR>", "new"));
        assert_eq!(
            (kinds, since, until, relay, format, graph, public),
            (
                run.kinds, run.since, run.until, run.relay, run.format, run.graph, run.public
            ),
            "{next}"
        );
        assert_eq!(after, Some(run.out.join("MANIFEST.json")));
        assert_eq!((out, dry_run, month), (PathBuf::from("new"), false, None));
    }

    close_day(&db, TODAY).await;
    exec(
        &db,
        "INSERT INTO prune_log VALUES (1, now64(3), 'keep', '[202610]', ['events'], 'running', 0, 0, now64(3))",
    )
    .await;
    let run = ExportCmd {
        kinds: vec![1, 5],
        since: Some("2026-10-01T00:00:00Z".to_owned()),
        relay: Some(url.to_owned()),
        format: Form::Jsonl,
        after: Some(dir.join("it's a folder").join("MANIFEST.json")),
        public: true,
        dry_run: true,
        ..command(&dir.join("it's new"))
    };
    let (code, text) = refusal(export(&db, run.clone()).await);
    assert!(
        code == 1 && text.starts_with("prune 1 (keep 2026-10) has not ended"),
        "{text}"
    );
    let again = pasted(text.split_once("Then run: ").unwrap().1);
    assert_eq!(format!("{again:?}"), format!("{run:?}"));
}

// Property: the cut of a folder is the one of its plan: a day that closes while the export runs, with rows of that
// day, a request to delete and a new relay state, changes no file of it. Source of truth: the folder of the same cut
// that was written before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_day_closes_while_it_runs() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let before = export(&db, command(&dir.join("before")))
        .await
        .unwrap()
        .0
        .unwrap();
    let events = fixture::events();
    let request = stored(2, NOV + 200, 5, &[&["e", &events[0].id()]], "", TODAY);
    let of = observatory();
    let postgres_url = db.postgres_url();
    let run = of.run(
        Job {
            store: db.store(),
            postgres_url: &postgres_url,
            disk_free_min: DiskFreeMin::Bytes(1),
            turns: None,
        },
        NOON,
    );
    let mut closed = false;
    let during = command(&dir.join("during"))
        .run(run, &mut |said| {
            if matches!(said, Said::Plan(_)) {
                closed = true;
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        put_events(&db, std::slice::from_ref(&request)).await;
                        close_day(&db, TODAY).await;
                    });
                });
            }
        })
        .await
        .unwrap();
    assert!(closed);
    assert_eq!(fixture::manifest(during).unwrap(), before);
    let next = export(&db, command(&dir.join("next")))
        .await
        .unwrap()
        .0
        .unwrap();
    assert_eq!(next.cut.as_of, day(TODAY));
    assert_ne!(next.files, before.files);
}

// Property: an event of the largest size goes through both forms with every byte, beside a value that JSON escapes
// everywhere and a tag with a zero byte. Source of truth: DuckDB on the folder against the event that was signed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_largest_event() {
    let db = fixture::empty().await;
    let dir = Dir::new(&db);
    // docs/spec/config.md: max_event_size is at most 512 KiB of the canonical form, where a quote takes two bytes
    let big = stored(1, NOV, 1, &[&["t", "\0"]], &"\"".repeat(261_900), CUT);
    assert!(
        (520_000..=524_288).contains(&big.event.canonical_size()),
        "{}",
        big.event.canonical_size()
    );
    put_events(&db, std::slice::from_ref(&big)).await;
    close_day(&db, CUT).await;
    let expected = big.line();
    for format in [Form::Parquet, Form::Jsonl] {
        let out = dir.join(format.as_str());
        let manifest = export(
            &db,
            ExportCmd {
                format,
                ..command(&out)
            },
        )
        .await
        .unwrap()
        .0
        .unwrap();
        assert_eq!(manifest.tables["events"].rows, 1);
        assert_eq!(manifest.tables["sightings"].rows, 0);
        let same = match format {
            Form::Parquet => format!("SELECT {EVENT_LINE} FROM bb.event"),
            // the lines hold the signed event alone
            Form::Jsonl => format!(
                "SELECT {} FROM (SELECT * REPLACE (DATE '{}' AS insert_day, false AS deletion_requested, \
                 false AS expired, false AS vanish_requested) FROM bb.event)",
                EVENT_LINE,
                day(CUT)
            ),
        };
        assert!(
            duckdb(&out, &same) == [expected.clone()],
            "other bytes in {}",
            out.display()
        );
    }
}

// Property: an event at level meta keeps its marks and its address in a folder: an article that has expired, and one
// that a request names by its address; the same request for the empty `d` names neither. Source of truth:
// docs/spec/data.md#levels for the tags that stay, docs/spec/data.md#current-state for the marks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn meta_keeps_two_tags() {
    let db = fixture::empty().await;
    let dir = Dir::new(&db);
    let end = CUT_END.to_string();
    let article = |at, tags: &[&[&str]]| stored(5, at, 30_023, tags, "an article", CUT);
    let dated = article(
        NOV,
        &[&["t", "x"], &["d", "a", "more"], &["expiration", &end]],
    )
    .at_meta(&[&["d", "a"], &["expiration", &end]])
    .expired();
    let named = article(NOV + 1, &[&["d", "b"], &["t", "x"]])
        .at_meta(&[&["d", "b"]])
        .deleted();
    let author = hex::encode(named.event.pubkey.0);
    let [b, empty] = ["b", ""].map(|d| format!("30023:{author}:{d}"));
    let request = stored(5, NOV + 2, 5, &[&["a", &b], &["a", &empty]], "", CUT);
    let events = [dated, named, request];
    put_events(&db, &events).await;
    close_day(&db, CUT).await;
    let out = dir.join("out");
    let manifest = export(&db, command(&out)).await.unwrap().0.unwrap();
    assert_eq!(manifest.tables["events"].rows, 3);
    assert_eq!(
        rows(&out, &format!("SELECT {EVENT_LINE} FROM bb.event")),
        sorted(events.iter().map(Stored::line).collect())
    );
}

// Property: while collect needs the machine the export waits, says so, and starts when the go-ahead is there. Source
// of truth: the collect lock of docs/spec/data.md#postgresql, held with no row of the governor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waits_for_the_go_ahead() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let (pg, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let lock = "x'6262636f6c6c6563'::bigint";
    pg.batch_execute(&format!("SELECT pg_advisory_lock({lock})"))
        .await
        .unwrap();
    let of = observatory();
    let postgres_url = db.postgres_url();
    let run = of.run(
        Job {
            store: db.store(),
            postgres_url: &postgres_url,
            disk_free_min: DiskFreeMin::Bytes(1),
            turns: None,
        },
        NOON,
    );
    let mut said = Vec::new();
    let out = dir.join("out");
    command(&out)
        .run(run, &mut |line| {
            if matches!(line, Said::Waits) {
                assert!(!out.exists());
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current()
                        .block_on(pg.batch_execute(&format!("SELECT pg_advisory_unlock({lock})")))
                        .unwrap();
                });
            }
            said.push(line.to_string());
        })
        .await
        .unwrap();
    assert!(said[0].starts_with("waits "), "{said:?}");
    assert_eq!(said.iter().filter(|l| l.starts_with("waits ")).count(), 1);
    assert!(out.join("MANIFEST.json").exists());
}

/// `bigbrotr prune --before month`, confirmed, with the hooks of a test.
async fn drop_before(db: &TempDb, month: &str, hooks: Hooks<'_, u8>) {
    let month = Month::parse(month).unwrap();
    prune::before_with(db.store(), month, History::LiveOnly, hooks)
        .await
        .unwrap();
}

/// The folder of a whole export of the fixture holds each event from `kept` on with each of its sightings, and of the
/// time before it only the newest profile, which a removal leaves (docs/spec/data.md#present-state): the fixture has two
/// versions of one profile, no contact list and no relay list, and no request that names the newest version. Source of
/// truth: the fixture.
fn holds_from(out: &Path, manifest: &Manifest, kept: u64) {
    let profiles = fixture::events()
        .into_iter()
        .filter(|e| e.event.kind.0 == 0);
    let newest = profiles.map(|e| e.event.created_at).max().unwrap();
    let is_left = |at: u64| at >= kept || at == newest;
    let events: Vec<(usize, Stored)> = fixture::events()
        .into_iter()
        .enumerate()
        .filter(|(_, e)| {
            let stays = e.event.kind.0 == 0 && e.event.created_at == newest;
            e.ins <= CUT && (e.event.created_at >= kept || stays)
        })
        .collect();
    let seen: Vec<String> = events
        .iter()
        .flat_map(|(n, e)| fixture::sightings(*n, e).into_iter().map(move |s| (e, s)))
        .map(|(e, s)| seen_line(e, &s))
        .collect();
    assert_eq!(manifest.tables["events"].rows, count(events.len()));
    assert_eq!(manifest.tables["sightings"].rows, count(seen.len()));
    for file in &manifest.files {
        let [_, last] = file.created_at.unwrap_or([u64::MAX; 2]);
        assert!(is_left(last), "{}", file.path);
    }
    sums_hold(out);
    valid(out);
    assert_eq!(
        sorted(ids(out)),
        sorted(events.iter().map(|(_, e)| e.id()).collect())
    );
    let read = format!("SELECT {SEEN_LINE} FROM read_parquet('sightings/**/*.parquet')");
    assert_eq!(rows(out, &read), sorted(seen));
}

// Property: a month that `prune` removes while an export runs is never in the folder in part. It goes before
// the first file of `events`, or after `events` and before `sightings`: exit 1, no manifest, the text names the prune
// and the command to run again. It goes after the last file: the folder is the one of the record before. An export
// after each is complete, without the month. Source of truth: the fixture, and the folder written before the prune.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_month_goes_while_it_runs() {
    let db = fixture::record().await;
    db.make_views().await;
    let dir = Dir::new(&db);
    let mut whole = export(&db, command(&dir.join("whole")))
        .await
        .unwrap()
        .0
        .unwrap();
    holds_from(&dir.join("whole"), &whole, 0);
    for (at, month, stopped_by) in [
        (
            "checks",
            "2026-10",
            Some("prune 1 (months 1970-01 → 2026-09)"),
        ),
        ("events", "2026-11", Some("prune 2 (months 2026-10)")),
        ("sightings", "2026-12", None),
    ] {
        let out = dir.join(at);
        let goes = drop_before(&db, month, Hooks::default());
        let done = export_beside(&db, command(&out), at, goes).await;
        if let Some(prune) = stopped_by {
            let (code, text) = refusal(done);
            assert_eq!(code, 1, "{text}");
            assert!(
                text.starts_with(&format!("export stopped: {prune} began while export ran")),
                "{text}"
            );
            let again = format!("run again: bigbrotr export --out {}", out.display());
            assert!(text.ends_with(&again), "{text}");
            assert!(!out.join("MANIFEST.json").exists());
        } else {
            assert_eq!(done.unwrap().0.unwrap(), whole);
            sums_hold(&out);
        }
        let after = dir.join(&format!("after-{at}"));
        whole = export(&db, command(&after)).await.unwrap().0.unwrap();
        holds_from(&after, &whole, Month::parse(month).unwrap().start_s());
    }
}

// Property: a JSONL export says what it left out also when these events go after its last file: nothing is read after
// the last look at the prunes. Source of truth: the levels of the fixture, and the export before the prune.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_month_goes_after_the_last_line() {
    let db = fixture::record().await;
    db.make_views().await;
    let dir = Dir::new(&db);
    let lines = |out: &Path| ExportCmd {
        format: Form::Jsonl,
        ..command(out)
    };
    let [before, during] = ["lines", "lines-during"].map(|name| dir.join(name));
    let (whole, said) = export(&db, lines(&before)).await.unwrap();
    assert!(said.contains("left out  events 1 lean, 1 meta:"), "{said}");
    let goes = drop_before(&db, "2026-12", Hooks::default());
    let done = export_beside(&db, lines(&during), "sightings", goes).await;
    let said = said.replace(before.to_str().unwrap(), during.to_str().unwrap());
    assert_eq!(done.unwrap(), (whole, said));
}

// Property: an event that leaves the level full (`prune --marked`) between the cut into files and the write of its file
// ends no JSONL export: the file has the others, also when none is left, and the manifest counts the lines that are
// there. Source of truth: `zstd` over the files, and the events of the test, the only ones before 2020 but one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_leaves_full_before_its_line() {
    let old = [1_000, 2_000].map(|at| stored(6, at, 1, &[], "before 2020", CUT));
    let first = fixture::events()
        .into_iter()
        .find(|e| e.event.created_at == 1);
    let all = [&first.unwrap(), &old[0], &old[1]].map(|e| e.event.id);
    for lowered in [&all[2..], &all[..]] {
        let db = fixture::record().await;
        put_events(&db, &old).await;
        let dir = Dir::new(&db);
        let out = dir.join("lines");
        let (turns, of, postgres_url) = (Turns::default(), observatory(), db.postgres_url());
        let job = Job {
            store: db.store(),
            postgres_url: &postgres_url,
            disk_free_min: DiskFreeMin::Bytes(1),
            turns: Some(InTurns {
                of: &turns,
                days: false,
            }),
        };
        let lines_of = ExportCmd {
            format: Form::Jsonl,
            ..command(&out)
        };
        let (next, events) = oneshot::channel();
        let mut next = Some(next);
        let mut said = |line: Said<'_>| {
            if matches!(line, Said::Table { name: "checks", .. })
                && let Some(next) = next.take()
            {
                next.send(()).unwrap();
            }
        };
        // Each statement of the export has a turn, and a turn goes to the one that waits longest: the test has the one
        // after the cut into files, before the first file.
        let lowers = async {
            events.await.unwrap();
            loop {
                let _turn = turns.take().await;
                let cut: Vec<String> = db
                    .query_log(
                        "SELECT query_id FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
                         AND query_id LIKE '%export.events.files%'",
                        0,
                    )
                    .await;
                if !cut.is_empty() {
                    assert_eq!(cut.len(), 1);
                    return db.lower_to(lowered, Poorer::Lean).await;
                }
            }
        };
        let export = Box::pin(lines_of.run(of.run(job, NOON), &mut said));
        let (done, ()) = tokio::join!(export, lowers);
        let manifest = fixture::manifest(done.unwrap()).unwrap();
        sums_hold(&out);
        let ids: Vec<String> = lines(&out, "events")
            .into_iter()
            .filter(|(month, _)| month == "events/month=1970-01")
            .map(|(_, line)| {
                let event: serde_json::Value = serde_json::from_str(&line).unwrap();
                event["id"].as_str().unwrap().to_owned()
            })
            .collect();
        let left = &all[..all.len() - lowered.len()];
        let left: Vec<String> = left.iter().map(|id| hex::encode(id.0)).collect();
        assert_eq!(sorted(ids), sorted(left.clone()));
        let files = manifest.files.iter();
        let file: Vec<_> = files
            .filter(|f| f.path.starts_with("events/month=1970-01/"))
            .map(|f| (f.rows, f.created_at))
            .collect();
        let created_at = (!left.is_empty()).then_some([1, 2_000]);
        assert_eq!(file, [(Some(count(left.len())), created_at)]);
        assert_eq!(
            manifest.tables["events"].rows,
            count(lines(&out, "events").len())
        );
    }
}

// Property: a prune that stopped in the middle, or whose row waits before its first change, holds back every export,
// a plan too, until it has ended: exit 1, its name, and no folder. One that stops while an export runs stops that
// export. Source of truth: the steps of docs/spec/data.md#prune-restart, and the fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_has_not_ended() {
    let db = fixture::record().await;
    db.make_views().await;
    let dir = Dir::new(&db);
    let out = dir.join("out");
    let killed = drop_before(&db, "2026-11", Hooks::killed(2));
    let (code, text) = refusal(export_beside(&db, command(&out), "events", killed).await);
    assert_eq!(code, 1);
    assert!(
        text.contains("prune 1 (months 1970-01 → 2026-10) began while export ran"),
        "{text}"
    );
    assert!(!out.join("MANIFEST.json").exists());

    let held = async |name: &str| {
        let out = dir.join("held");
        for dry_run in [false, true] {
            let cmd = ExportCmd {
                dry_run,
                ..command(&out)
            };
            let (code, text) = refusal(export(&db, cmd).await);
            assert_eq!(code, 1);
            assert!(text.starts_with(&format!("{name} has not ended")), "{text}");
            assert!(
                text.contains("One that stopped goes on with: docker compose restart maintain."),
                "{text}"
            );
            assert!(!out.exists());
        }
    };
    held("prune 1 (months 1970-01 → 2026-10)").await;
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
    let after = dir.join("after");
    let manifest = export(&db, command(&after)).await.unwrap().0.unwrap();
    holds_from(
        &after,
        &manifest,
        Month::parse("2026-11").unwrap().start_s(),
    );

    let requests = Action::Kinds {
        list: KindList::parse("5").unwrap(),
        to: None,
        before: None,
        stores: vec![Level::Skip],
    };
    prune::apply_with(db.store(), requests, Hooks::killed(0))
        .await
        .unwrap();
    held("prune 2 (kind {\"kinds\":[5]})").await;
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), [2]);
}

// Property: beside a prune whose row waits, the refusal tells a way on that works, for each of the two causes: no room,
// and an `id_index` that hides the event of `--id`. A start of maintain does not finish the row; the same prune, run
// again, says what it waits for; with that there it finishes the row, and the export is complete. Source of truth: the
// prune and the rebuild of the store, stopped between two steps, and the fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_waits() {
    let db = fixture::record().await;
    db.make_views().await;
    let dir = Dir::new(&db);
    let room = async |refuse: u64| {
        let set = format!(
            "ALTER TABLE events MODIFY SETTING min_free_disk_bytes_to_perform_insert = {refuse}"
        );
        exec(&db, &set).await;
    };
    let index = async |hooks| {
        let mut months = |_: &_| {};
        let room = DiskFreeMin::Bytes(1);
        let run = rebuild::run_with(db.store(), Locator::IdIndex, room, &mut months, hooks);
        Box::pin(run).await.unwrap();
    };
    index(Hooks::default()).await;
    let mut kept = fixture::events();
    kept.retain(|e| e.ins <= CUT && e.event.kind.0 != 1);
    let one = kept.pop().unwrap();

    let notes = Action::Kinds {
        list: KindList::parse("1").unwrap(),
        to: None,
        before: None,
        stores: vec![Level::Skip],
    };
    let fills = Hooks::awaiting(2, room(u64::MAX / 2));
    prune::apply_with(db.store(), notes.clone(), fills)
        .await
        .unwrap_err();
    let kind = "prune 1 (kind {\"kinds\":[1]})";
    let StoreError::PruneNoRoom { fix, .. } = held_by(&db, &dir, &notes, kind).await else {
        panic!("another cause than the room");
    };
    assert!(fix.starts_with("free space first"), "{fix}");
    room(1).await;
    assert_eq!(again(&db, &notes).await.unwrap().finished, [1]);

    let event = Action::Id(one.event.id);
    let empties = Hooks::awaiting(0, index(Hooks::killed(Step::Truncated)));
    prune::apply_with(db.store(), event.clone(), empties)
        .await
        .unwrap_err();
    let id = format!("prune 2 (id [\"{}\"])", one.id());
    let StoreError::PruneIndexIncomplete { fix, .. } = held_by(&db, &dir, &event, &id).await else {
        panic!("another cause than the index");
    };
    assert!(fix.starts_with("bigbrotr rebuild id_index"), "{fix}");
    index(Hooks::default()).await;
    assert_eq!(again(&db, &event).await.unwrap().finished, [2]);

    let out = dir.join("after");
    let manifest = export(&db, command(&out)).await.unwrap().0.unwrap();
    assert_eq!(manifest.tables["events"].rows, count(kept.len()));
}

/// The same prune again, confirmed, as a person runs it.
async fn again(db: &TempDb, action: &Action) -> Result<PruneDoc, StoreError> {
    let name = action.name();
    prune::apply(db.store(), action.clone(), Some(&name), false).await
}

/// An export is refused beside the waiting row `name` of `action`, which a start of maintain leaves there; gives what
/// the same prune says.
async fn held_by(db: &TempDb, dir: &Dir, action: &Action, name: &str) -> StoreError {
    assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
    let out = dir.join("held");
    let (code, text) = refusal(export(db, command(&out)).await);
    assert_eq!(code, 1);
    assert!(text.starts_with(&format!("{name} has not ended")), "{text}");
    let says = "One that waits for room or for id_index goes on only when that is there: the same prune, run again, \
                says what it waits for and what to do. Then run: bigbrotr export";
    assert!(text.contains(says) && !out.exists(), "{text}");
    again(db, action).await.unwrap_err()
}

// Property: an export goes on beside a prune that writes no row, because the file still collects the month or because
// collect does not stop, beside one that found no event of its author, whose row names no table, and beside the lowering of
// the marked events, whose row is as `prune --marked` writes it
// (docs/spec/data.md#small-record). Source of truth: the folder that was written before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_takes_nothing() {
    let db = fixture::record().await;
    db.make_views().await;
    let dir = Dir::new(&db);
    let before = export(&db, command(&dir.join("before"))).await.unwrap().0;
    let (pg, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let lock = "x'6262636f6c6c6563'::bigint";
    let lowers = |id: u64, state: &str| {
        format!(
            "INSERT INTO prune_log VALUES ({id}, now64(3), 'level', '{{\"marked\":true,\"to\":\"lean\"}}', \
             ['events'], '{state}', 1, 0, now64(3))"
        )
    };
    exec(&db, &lowers(1, "running")).await;
    let refused = async {
        exec(&db, &lowers(1, "done")).await;
        let month = Month::parse("2026-11").unwrap();
        let name = Some("2026-11");
        let asked = prune::before(db.store(), month, History::All, name, false).await;
        assert_eq!(asked.unwrap_err().exit_code(), 2);
        pg.batch_execute(&format!("SELECT pg_advisory_lock({lock})"))
            .await
            .unwrap();
        let bound = Hooks::bounded(Duration::ZERO);
        let waited = prune::before_with(db.store(), month, History::LiveOnly, bound).await;
        assert_eq!(waited.unwrap_err().exit_code(), 1);
        pg.batch_execute(&format!("SELECT pg_advisory_unlock({lock})"))
            .await
            .unwrap();
        exec(&db, &lowers(2, "done")).await;
        let found_nothing = format!(
            "INSERT INTO prune_log VALUES (3, now64(3), 'author', '\"{}\"', [], 'done', 3, 0, now64(3))",
            "ab".repeat(32)
        );
        exec(&db, &found_nothing).await;
    };
    let during = export_beside(&db, command(&dir.join("during")), "events", refused).await;
    assert_eq!(during.unwrap().0, before);
}

// Property: a month outside the filter stops the export too, because a mark in the window can rest on a request of any
// month. Source of truth: the mark of an event of November before and after its request, which is dated in October,
// goes with the month.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_month_outside_the_filter() {
    let db = fixture::record().await;
    db.make_views().await;
    let dir = Dir::new(&db);
    let named = stored(6, NOV + 60, 1, &[], "named by an earlier request", CUT);
    let request = stored(6, OCT + 60, 5, &[&["e", &named.id()]], "", CUT);
    put_events(&db, &[named.clone(), request]).await;
    let november = |out: &Path| ExportCmd {
        since: Some("2026-11".to_owned()),
        until: Some("2026-11".to_owned()),
        ..command(out)
    };
    let [before, during, after] = ["before", "during", "after"].map(|name| dir.join(name));
    let first = export(&db, november(&before)).await.unwrap().0.unwrap();
    let goes = drop_before(&db, "2026-11", Hooks::default());
    let (code, text) = refusal(export_beside(&db, november(&during), "checks", goes).await);
    assert_eq!(code, 1);
    assert!(text.ends_with(" --month 2026-11"), "{text}");
    assert!(!during.join("MANIFEST.json").exists());
    let last = export(&db, november(&after)).await.unwrap().0.unwrap();
    assert_eq!(last.tables["events"].rows, first.tables["events"].rows);
    assert_ne!(last.files, first.files);
    let mark = format!(
        "SELECT deletion_requested FROM bb.event WHERE id = '{}'",
        named.id()
    );
    assert_eq!(
        [duckdb(&before, &mark), duckdb(&after, &mark)],
        [["true"], ["false"]]
    );
}

/// Runs the statements that `README.md` shows, after `views.sql`: the three queries, and for a delta of `base` the list
/// of the two folders, over which the first query then has more rows.
fn readme_runs(folder: &Path, base: Option<&Path>) {
    let text = std::fs::read_to_string(folder.join("README.md")).unwrap();
    let queries: Vec<&str> = text
        .split("```sql\n")
        .skip(1)
        .map(|rest| rest.split("```").next().unwrap())
        .collect();
    assert_eq!(queries.len(), 3 + usize::from(base.is_some()), "{text}");
    for query in &queries[..3] {
        assert!(!duckdb(folder, query).is_empty(), "{query}");
    }
    if let Some(base) = base {
        let list = queries[3].replace("../the-folder-before", base.to_str().unwrap());
        assert_ne!(list, queries[3]);
        let both = duckdb(folder, &format!("{list}{}", queries[0]));
        assert!(both.len() > duckdb(folder, queries[0]).len(), "{both:?}");
    }
}

// Property: the manifest says who made the folder, from where, what it covers and what each column is, at the cut: a
// census round after it says nothing, and an ok session that covers no time gives no month. Source of truth: the SQL of
// this test over `sessions`, DuckDB for the columns, and the `[identity]`, the rounds and the config_log of the fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_is_a_dataset() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    exec(
        &db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             SELECT 7, 1, 'anon', 'req', '{{}}', 0, 0, toDateTime64(toDate({CUT}), 3, 'UTC') AS at, at, 'ok'"
        ),
    )
    .await;
    let out = dir.join("whole");
    let whole = export(&db, command(&out)).await.unwrap().0.unwrap();
    let source = whole.source.clone().unwrap();
    assert_eq!(source.named.name.as_deref(), Some("observatory"));
    assert_eq!(source.named.npub.as_deref(), Some(NPUB));
    assert_eq!(source.vantage.as_deref(), Some("u0"));
    assert_eq!(source.networks, ["clearnet"]);
    assert_eq!(whole.licence.as_deref(), Some("CC0-1.0"));

    let closed = format!(
        "SELECT status = 'ok' AS ok, if(method = 'live', toUnixTimestamp(started), t_from) AS a, \
         if(method = 'live', toUnixTimestamp(ended), t_to) AS b \
         FROM sessions FINAL WHERE status != 'open' AND ins <= {CUT}"
    );
    let own: (u64, u64, String, String) = db
        .clickhouse()
        .query(&format!(
            "SELECT countIf(ok), countIf(NOT ok), \
             formatDateTime(minIf(toDateTime(a, 'UTC'), ok AND a < b), '%Y-%m'), \
             formatDateTime(maxIf(toDateTime(b, 'UTC'), ok AND a < b), '%Y-%m') FROM ({closed})"
        ))
        .fetch_one()
        .await
        .unwrap();
    let coverage = whole.coverage.clone().unwrap();
    assert_eq!(
        (coverage.sessions.ok, coverage.sessions.other),
        (own.0, own.1)
    );
    assert_eq!(coverage.months, Some([own.2, own.3]));
    // the live bucket of December, the walk of November, and the one that covers nothing
    assert_eq!((own.0, own.1), (3, 2));
    let sessions = whole.tables["sessions"].rows;
    assert_eq!(sessions, own.0 + own.1);

    // a filter that no ok session overlaps, and both kinds of a `cite`
    let october = export(
        &db,
        ExportCmd {
            month: Some("2026-10".to_owned()),
            kinds: vec![7, 1],
            relay: Some("ws://a.example".to_owned()),
            ..command(&dir.join("october"))
        },
    )
    .await
    .unwrap()
    .0
    .unwrap();
    let coverage = october.coverage.unwrap();
    assert_eq!((coverage.sessions.ok, coverage.months), (0, None));
    let maker = format!("observatory ({NPUB}) · bigbrotr 0.4.0");
    let day = day(CUT);
    assert_eq!(
        october.cite.unwrap(),
        format!(
            "{maker} · export kinds 1, 7 · relay wss://a.example · created_at 2026-10-01..2026-10-31 · as of insert day \
             {day} · map 1 · config b2b2b2b2b2b2"
        )
    );
    assert_eq!(
        whole.cite.unwrap(),
        format!(
            "{maker} · export all kinds · every created_at · as of insert day {day} · map 1 · config b2b2b2b2b2b2"
        )
    );

    for file in files(&out).iter().filter(|f| f.ends_with(".parquet")) {
        let read = duckdb(
            &out,
            &format!(
                "SELECT column_name || ' ' || column_type FROM \
                 (DESCRIBE FROM read_parquet('{file}', hive_partitioning = false))"
            ),
        );
        let table = whole
            .tables
            .keys()
            .find(|table| file.starts_with(&format!("{table}/")))
            .unwrap();
        let says: Vec<String> = whole.tables[table]
            .columns
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| {
                assert!(!c.meaning.is_empty(), "{table}.{}", c.name);
                format!("{} {}", c.name, c.kind)
            })
            .collect();
        let read: Vec<String> = read.iter().map(|line| line.replace('"', "")).collect();
        assert_eq!(says, read, "{file}");
    }
}

// Property: the README of a folder, of both forms, of a delta and of a folder with no row, says the source, the cut, the
// filter and the licence of its manifest, its three queries run, in a delta also over the folder before it, and no text
// of the folder names a path of the machine. Source of truth: the manifest, and DuckDB for the queries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readme_from_manifest() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    export(&db, command(&dir.join("base"))).await.unwrap();
    close_day(&db, TODAY).await;
    let base = dir.join("base/MANIFEST.json");
    for (name, cmd) in [
        ("whole", command(&dir.join("whole"))),
        (
            "lines",
            ExportCmd {
                format: Form::Jsonl,
                kinds: vec![1],
                ..command(&dir.join("lines"))
            },
        ),
        (
            "delta",
            ExportCmd {
                after: Some(base.clone()),
                ..command(&dir.join("delta"))
            },
        ),
        (
            "nothing",
            ExportCmd {
                kinds: vec![65_535],
                since: Some("2020-01-02".to_owned()),
                until: Some("2020-01-03".to_owned()),
                ..command(&dir.join("nothing"))
            },
        ),
    ] {
        let out = dir.join(name);
        let manifest = export(&db, cmd).await.unwrap().0.unwrap();
        let text = std::fs::read_to_string(out.join("README.md")).unwrap();
        let kinds = match name {
            "lines" => "- Filter: kinds 1 · all relays · every created_at",
            "nothing" => {
                "- Filter: kinds 65535 · all relays · created_at 2020-01-02 → 2020-01-03 (UTC), both days included"
            }
            _ => "- Filter: all kinds · all relays · every created_at",
        };
        for says in [
            &format!("- Made by: observatory ({NPUB})"),
            "- Observed from: the geohash cell gc, over clearnet",
            kinds,
            &format!("- Cut: insert day {}: ", day(TODAY)),
            "- Licence: CC0-1.0, ",
            &format!("```text\n{}\n```", manifest.cite.unwrap()),
        ] {
            assert!(text.contains(says), "{name}: no {says:?} in\n{text}");
        }
        assert_eq!(
            text.contains(&format!("after insert day {}", day(CUT))),
            name == "delta"
        );
        assert_eq!(text.contains("below the level `full`"), name == "lines");
        for file in ["README.md", "MANIFEST.json", "SCHEMA.md", "views.sql"] {
            let text = std::fs::read_to_string(out.join(file)).unwrap();
            assert!(!text.contains(&*dir.join("").to_string_lossy()), "{file}");
        }
        let listed = manifest.files.iter().any(|f| f.path == "README.md");
        assert!(listed, "{name}");
        sums_hold(&out);
        valid(&out);
        if name != "nothing" {
            readme_runs(&out, (name == "delta").then(|| base.parent().unwrap()));
        }
    }
}

// Property: with no `[identity]` the name and the licence are null, the README says so, and the line to cite starts with
// the npub; with no key file either, with the words of docs/spec/api.md#cut. Source of truth: that section.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_name_no_licence() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    for (name, signer, npub, starts) in [
        ("key", Some(fixture::key()), Some(NPUB), NPUB),
        ("nothing", None, None, "unnamed installation"),
    ] {
        let out = dir.join(name);
        let of = Installation::of(None, signer, None);
        let manifest = export_of(&db, command(&out), &of).await.unwrap().0.unwrap();
        let text = std::fs::read_to_string(out.join("MANIFEST.json")).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(json["source"]["name"].is_null() && json["licence"].is_null());
        assert_eq!(json["source"]["npub"].as_str(), npub);
        let cite = manifest.cite.unwrap();
        assert!(cite.starts_with(&format!("{starts} · bigbrotr ")), "{cite}");
        let readme = std::fs::read_to_string(out.join("README.md")).unwrap();
        assert!(readme.contains("- Licence: no licence stated"), "{readme}");
        assert!(
            readme.contains(&format!("- Made by: {starts}\n")),
            "{readme}"
        );
        valid(&out);
    }
}

// Property: `MANIFEST.sig` is the BIP-340 signature of the SHA-256 of `MANIFEST.json` by the key that `source.npub`
// names, in both forms of a folder; it is no signature of a manifest with one other byte. `SHA256SUMS` does not list it.
// With no key file there is no `MANIFEST.sig` and `npub` is null. Source of truth: BIP-340 by its text (`sig_holds`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_signature_verifies() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    for format in [Form::Parquet, Form::Jsonl] {
        let out = dir.join(format.as_str());
        let cmd = ExportCmd {
            format,
            ..command(&out)
        };
        let manifest = export(&db, cmd).await.unwrap().0.unwrap();
        assert_eq!(manifest.source.unwrap().named.npub.as_deref(), Some(NPUB));
        assert!(fixture::sig_holds(&out, NPUB));
        sums_hold(&out);
        let sums = std::fs::read_to_string(out.join("SHA256SUMS")).unwrap();
        assert!(!sums.contains("MANIFEST"), "{sums}");

        let at = out.join("MANIFEST.json");
        let text = std::fs::read_to_string(&at).unwrap();
        std::fs::write(&at, text.replacen("0.4.0", "0.4.1", 1)).unwrap();
        assert!(!fixture::sig_holds(&out, NPUB));
    }
    let out = dir.join("none");
    let of = Installation::of(Some("observatory"), None, None);
    let manifest = export_of(&db, command(&out), &of).await.unwrap().0.unwrap();
    assert_eq!(manifest.source.unwrap().named.npub, None);
    assert!(!out.join("MANIFEST.sig").exists());
}

// Property: two exports of one cut at one instant have the same bytes of `MANIFEST.json` and of `MANIFEST.sig`: one
// manifest has one signature. The key that signs is the one that names the installation: another key gives another npub
// and a signature that this one verifies. Source of truth: `sig_holds`, and the npub of the secret 7 by the `nostr` crate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signature_of_the_key_that_names() {
    use nostr::prelude::{Keys, SecretKey, ToBech32 as _};

    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let bytes = |name: &str| {
        let folder = dir.join(name);
        ["MANIFEST.json", "MANIFEST.sig"].map(|file| std::fs::read(folder.join(file)).unwrap())
    };
    for name in ["one", "two"] {
        export(&db, command(&dir.join(name))).await.unwrap();
    }
    assert_eq!(bytes("one"), bytes("two"));

    let secret = [7; 32];
    let npub = Keys::new(SecretKey::from_slice(&secret).unwrap()).public_key();
    let npub = npub.to_bech32().unwrap();
    let signer = Signer::from_secret(secret).unwrap();
    let of = Installation::of(Some("observatory"), Some(signer), Some("CC0-1.0"));
    let out = dir.join("other");
    let manifest = export_of(&db, command(&out), &of).await.unwrap().0.unwrap();
    assert_eq!(manifest.source.unwrap().named.npub, Some(npub.clone()));
    assert!(fixture::sig_holds(&out, &npub) && !fixture::sig_holds(&out, NPUB));
}

/// The columns of the statistics files, a Float64 as both engines print it.
const STATS: [(&str, &str, &str); 9] = [
    (
        "delay_first",
        "month, kind, from_s, to_s, late, events, as_of",
        "",
    ),
    (
        "kind_day",
        "day, kind, name, nip, family, events, received_bytes, as_of",
        "",
    ),
    ("relay_day", "relay, day, events, as_of", ""),
    (
        "relay_first",
        "relay, month, declared, arrived_first, arrived_live, as_of",
        "",
    ),
    ("relay_kind_month", "relay, month, kind, events, as_of", ""),
    (
        "relay_lag",
        "relay, month, from_ms, to_ms, events, as_of",
        "",
    ),
    (
        "relay_removal_month",
        "relay, month, retention, superseded, deleted, expired, unexplained, back, audited, as_of",
        "unexplained_share",
    ),
    (
        "replication",
        "month, kind, relays, events, relays_collected, relays_covered, low_coverage, as_of",
        "weighted_share",
    ),
    ("restricted_served", "relay, month, kind, events, as_of", ""),
];

/// The rows of these statistics views of the installation, in the order of `STATS`.
async fn statistics(rig: &Rig) -> Vec<Vec<String>> {
    let mut views = Vec::new();
    for (view, columns, share) in STATS {
        let share = if share.is_empty() {
            String::new()
        } else {
            format!(", {share}")
        };
        let view = every(view, "=");
        views.push(read(rig, &format!("SELECT {columns}{share} FROM bb.{view}")).await);
    }
    views
}

/// The same rows in DuckDB over `folders`, seen from the folder `dir`.
fn statistics_of(dir: &Path, folders: &[&str]) -> Vec<Vec<String>> {
    STATS
        .iter()
        .map(|(view, columns, share)| {
            let mut cells: Vec<String> = columns
                .split(", ")
                .map(|c| format!(r"coalesce(CAST({c} AS VARCHAR), '\N')"))
                .collect();
            if !share.is_empty() {
                cells.push(format!(
                    r"coalesce(regexp_replace(CAST({share} AS VARCHAR), '\.0$', ''), '\N')"
                ));
            }
            let (cells, view) = (cells.join(", "), every(view, ":="));
            over(
                dir,
                folders,
                &format!("SELECT concat_ws(' ', {cells}) FROM bb.{view}"),
            )
        })
        .collect()
}

/// The rows of `sql` in DuckDB, started in `dir`, over `folders`.
fn over(dir: &Path, folders: &[&str], sql: &str) -> Vec<String> {
    let folders = folders.join("', '");
    rows(dir, &format!("SET VARIABLE folders = ['{folders}']; {sql}"))
}

/// Gives `table` another state in ClickHouse, where an export reads it.
async fn put_state(rig: &Rig, table: &str, done: i32, state: &str) {
    rig.ch(&format!(
        "INSERT INTO derived_state SELECT * REPLACE ({done} AS done_ins, '{state}' AS state, now64(3) AS updated) \
         FROM derived_state FINAL WHERE tbl = '{table}'"
    ))
    .await;
}

/// Noon of the day after the insert day `day`, ms.
fn noon_after(day: i32) -> i64 {
    (i64::from(day) + 1) * 86_400_000 + 43_200_000
}

// Property: each file of `stats/` holds the rows of its `bb.*` view at the cut of the folder, the denominators of
// `replication` too, when its tables, the sessions and the coverage are already a day ahead of the cut; for the whole
// installation in a folder with a filter and in a JSONL folder; no other view has a file there, so none of `overlap`.
// Source of truth: the views of the installation, read by `reader` when its tables ended at that cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stats_files_equal_views() {
    let mut events = views::events();
    // a share that no short number is: B had events of the months before, and covered October alone
    for n in 0..4 {
        let old = Ev::new(1, &author(2), DEC - 50 * DAY + n, &id(70 + n), LAST - 1);
        events.push(old.unseen().seen(2, "req", T, LAST - 1));
    }
    let rig = record_of(&events).await;
    // an audit of the relay A on `day` that compared `compared` ids, and what it found on the event `of`
    let audit = async |day: i32, of: &Ev, change: &str, compared: u64| {
        let at = i64::from(day) * 86_400 + 60;
        rig.ch(&format!(
            "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status, compared) VALUES \
             (cityHash64({at}), 1, 'anon', 'neg', {}, {DEC}, {at} - 9, {at}, 'ok', {compared})",
            views::NOV
        ))
        .await;
        rig.ch(&format!(
            "INSERT INTO transitions (created_at, id, relay, at, state, session) \
             VALUES ({}, unhex('{}'), 1, toDateTime64({at}, 3, 'UTC'), '{change}', cityHash64({at}))",
            of.at, of.id
        ))
        .await;
    };
    audit(LAST, &events[1], "gone", 3).await;
    let removals = &["relay_removal_month"];
    let ran = counted::run(rig.job(), removals, Removed::Keep, end_of(LAST), ONE).await;
    assert!(ran.unwrap().unwrap().failed.is_empty());
    let at_cut = statistics(&rig).await;
    assert!(at_cut.iter().all(|rows| !rows.is_empty()), "{at_cut:?}");
    let shares = read(
        &rig,
        "SELECT DISTINCT weighted_share FROM bb.replication WHERE length(toString(weighted_share)) > 5",
    )
    .await;
    assert!(!shares.is_empty(), "{at_cut:?}");

    let next = LAST + 1;
    rig.write(&[
        Ev::new(1, &author(2), DEC, &id(50), next),
        Ev::new(1, &author(1), DEC + 1, &id(51), next),
        events[1].clone().seen(2, "req", T + 2 * DAY, next),
    ])
    .await;
    audit(next, &events[1], "back", 5).await;
    // B covers the rest of November too, on the next day
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
         (90, 2, 'anon', 'req', '{{\"since\":{from},\"until\":{until}}}', {from}, {DEC}, {start}, {start} + 5, 'ok')",
        from = views::NOV + 15 * DAY,
        until = DEC - 1,
        start = T + 2 * DAY,
    ))
    .await;
    rig.run(next).await;
    let ahead = statistics(&rig).await;
    for (now, before) in ahead.iter().zip(&at_cut) {
        assert_ne!(now, before);
    }
    // the step of one table waits, so the cut stays, with every table of the files a day ahead of it
    put_state(&rig, "author_day", LAST, "ok").await;
    let dir = Dir::new(&rig.db);
    let of = |out: &str, kinds: Vec<u16>, format| ExportCmd {
        kinds,
        format,
        ..command(&dir.join(out))
    };
    for cmd in [
        of("whole", Vec::new(), Form::Parquet),
        of("profiles", vec![0], Form::Parquet),
        of("lines", Vec::new(), Form::Jsonl),
    ] {
        let (manifest, _) = fixture::export_at(&rig.db, cmd, noon_after(next))
            .await
            .unwrap();
        assert_eq!(manifest.unwrap().cut.as_of, views::AS_OF);
    }
    for out in ["whole", "profiles", "lines"] {
        let there: BTreeSet<String> = files(&dir.join(out).join("stats")).into_iter().collect();
        let want = STATS.map(|(view, ..)| format!("{view}/part-0000.parquet"));
        assert_eq!(there, BTreeSet::from(want), "{out}");
        valid(&dir.join(out));
        assert_eq!(statistics_of(&dir.join(out), &["."]), at_cut, "{out}");
    }
}

// Property: a rebuild of a table of the statistics files that puts it in place between the plan and the last of them
// stops the export with the name of the table and no manifest, and no export begins while one runs. Source of truth: a
// rebuild by the job itself, and the state that it writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rebuild_while_it_runs() {
    let rig = record_of(&views::events()).await;
    let dir = Dir::new(&rig.db);
    let rebuild = Box::pin(async {
        let ran = counted::run(rig.job(), &["relay_day"], Removed::Keep, end_of(LAST), ONE).await;
        assert!(ran.unwrap().unwrap().failed.is_empty());
    });
    let out = dir.join("out");
    let (code, text) = refusal(export_beside(&rig.db, command(&out), "plan", rebuild).await);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("relay_day was built again while export ran"),
        "{text}"
    );
    assert!(!out.join("MANIFEST.json").exists());

    put_state(&rig, "relay_kind_month", LAST, "rebuilding").await;
    let again = dir.join("again");
    let (code, text) = refusal(export(&rig.db, command(&again)).await);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("relay_kind_month is built again now"),
        "{text}"
    );
    assert!(!again.exists());
    // one whose last step failed holds every day before it
    put_state(&rig, "relay_kind_month", LAST, "failed").await;
    export(&rig.db, command(&again)).await.unwrap();
}

/// The columns of `bb.event` and of `bb.sighting` as both engines print them; `{json}` is their function of the tags.
const EVENT: &str = "id, pubkey, kind, created_at, {json}(tags) AS tags, coalesce(content, 'none') AS content, level, \
                     received_bytes, insert_day, deletion_requested, vanish_requested, expired";
const SIGHTING: &str = "id, created_at, kind, relay, method, access, coalesce(import_id, 0) AS import_id, \
                        {ms}(first_seen) AS first_seen, insert_day";

/// The rows of `bb.event` and of `bb.sighting` on the installation.
async fn of_instance(rig: &Rig) -> [Vec<String>; 2] {
    let event = EVENT.replace(
        "{json}(tags)",
        "replaceAll(toJSONString(tags), '\\\\/', '/')",
    );
    let sighting = SIGHTING.replace("{ms}", "toUnixTimestamp64Milli");
    [
        read(rig, &format!("SELECT {event} FROM bb.event")).await,
        read(rig, &format!("SELECT {sighting} FROM bb.sighting")).await,
    ]
}

/// The same rows in DuckDB over `folders`.
fn of_folders(dir: &Path, folders: &[&str]) -> [Vec<String>; 2] {
    let event = EVENT.replace("{json}", "to_json");
    let sighting = SIGHTING.replace("{ms}", "epoch_ms");
    [("event", event), ("sighting", sighting)].map(|(view, columns)| {
        // as ClickHouse prints them: no cell is quoted
        let sql = format!(
            "COPY (SELECT {columns} FROM bb.{view}) TO '/dev/stdout' (HEADER false, QUOTE '', ESCAPE '', DELIMITER ' ')"
        );
        over(dir, folders, &sql)
    })
}

// Property: a folder and its deltas read as one. After an export at noon come rows on the same day and on the next: an
// old event, one more relay and one more address of a known event, a relay that becomes an alias, and requests that
// name events of the first folder by id, by coordinate and by a vanish; an expiration ends between two cuts. Over the
// three folders `bb.event` and `bb.sighting` hold every row once and equal the views of the installation at the last
// cut, marks included, in any order of the list and with a folder named twice or by two paths; a statistics view counts
// once. So do the changes and the horizons that audits found on that relay, one of them in each of two folders, and with
// a folder of the whole time beside them. Source of truth: the views of the installation, and for one expiration after the last cut, which is in the past now, this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delta_reads_as_one() {
    let [x, y] = [6, 7].map(author);
    let ev =
        |kind: u16, author: &str, at: u64, n: u64, ins: i32| Ev::new(kind, author, at, &id(n), ins);
    let last_second = |day: i32| (u64::try_from(day).unwrap() + 1) * DAY - 1;
    let (one, two) = (LAST + 1, LAST + 2);
    let known = ev(1, &x, views::NOV + 200, 81, LAST);
    let mut base = views::events();
    base.extend([
        ev(1, &x, views::NOV + 100, 80, LAST),
        known.clone(),
        ev(30_023, &x, views::NOV + 300, 82, LAST).tag(&["d", "a:b"]),
        ev(30_023, &x, DEC, 83, LAST).tag(&["d", "a:b"]),
        ev(1, &y, views::NOV, 84, LAST),
        ev(1, &y, DEC, 85, LAST),
        ev(1, &x, DEC, 86, LAST).tag(&["expiration", &format!("000{}", last_second(two))]),
        ev(1, &x, DEC, 87, LAST).tag(&["expiration", &(last_second(two) + 1).to_string()]),
    ]);
    let rig = record_of(&base).await;
    let dir = Dir::new(&rig.db);
    let export_of = async |out: &str, after: Option<&str>, day: i32| {
        let cmd = ExportCmd {
            after: after.map(|base| dir.join(base).join("MANIFEST.json")),
            ..command(&dir.join(out))
        };
        let (manifest, _) = fixture::export_at(&rig.db, cmd, noon_after(day))
            .await
            .unwrap();
        manifest.unwrap()
    };
    // an audit of the day `day` on the address 5, a relay of its own here and an alias of B at the last cut
    let audit = async |day: i32, change: &str, session: u64| {
        let at = format!(
            "fromUnixTimestamp64Milli({})",
            i64::from(day) * 86_400_000 + 7
        );
        rig.ch(&format!(
            "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) \
             VALUES ({}, unhex('{}'), 5, {at}, {at} + toIntervalSecond(90), '{change}', {session})",
            views::NOV + 200,
            id(81)
        ))
        .await;
        rig.ch(&format!(
            "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n, skipped) \
             VALUES (5, {at}, {at} + toIntervalSecond(90), {session}, 'anon', {DEC} - 9, {DEC}, {session}, [(4, 4)])"
        ))
        .await;
    };
    audit(LAST, "gone", 21).await;
    export_of("base", None, LAST).await;

    audit(one, "back", 22).await;
    rig.write(&[
        ev(1, &x, views::NOV + 1, 90, one),
        // from B, from the alias of the address that it came from, and on that address again
        known
            .clone()
            .unseen()
            .seen(2, "req", T + 2 * DAY, one)
            .seen(3, "live", T + 2 * DAY, one),
        known.seen(1, "live", T + 2 * DAY, one),
        ev(5, &x, DEC + 1, 91, one).tag(&["e", &id(80)]),
        // no id: the rule of a mark takes 64 lower-case hex digits, and this one has an `A`
        ev(5, &x, DEC + 1, 95, one).tag(&["e", &id(90).to_uppercase()]),
        // another author, and a coordinate up to the second of the request
        ev(5, &y, DEC + 1, 92, one).tag(&["e", &id(81)]),
        ev(5, &x, DEC - 1, 93, one).tag(&["a", &format!("30023:{x}:a:b")]),
    ])
    .await;
    rig.run(one).await;
    export_of("one", Some("base"), one).await;

    rig.write(&[ev(62, &y, DEC - 1, 94, two).tag(&["relay", "ALL_RELAYS"])])
        .await;
    // the relay of an import in the first folder turns out to be an address of B
    rig.ch("INSERT INTO relay_canon VALUES (3, 1, 2, now64(3), 'alias-test'), (5, 2, 2, now64(3), 'alias-test')").await;
    rig.ch(&format!("SYSTEM RELOAD DICTIONARY {}.canon", rig.db.name()))
        .await;
    rig.run(two).await;
    export_of("two", Some("one"), two).await;
    export_of("again", None, two).await;
    let [mut events, sightings] = of_instance(&rig).await;
    let audits = [
        (
            "transition",
            "id, created_at, relay, change, {ms}(observed_at), {ms}(ended), session",
        ),
        (
            "retention",
            "relay, access, {ms}(observed_at), {ms}(ended), session, t_from, t_min, gone_events, length(kinds_skipped)",
        ),
    ];
    let mut audited = Vec::new();
    for (view, columns) in audits {
        let columns = columns.replace("{ms}", "toUnixTimestamp64Milli");
        audited.push(read(&rig, &format!("SELECT {columns} FROM bb.{view}")).await);
    }
    // on the installation `expired` is true now, and in a folder at its cut
    let later = events.iter_mut().find(|l| l.starts_with(&id(87))).unwrap();
    *later = later.replace(" true", " false");
    let counts = statistics(&rig).await;

    let three = ["../base", "../one", "../two"];
    let twice = ["../two", "../one/", "../base", "../two", "../one"];
    for folders in [&three[..], &twice[..]] {
        let [got_events, got_sightings] = of_folders(&dir.join("one"), folders);
        assert_eq!(got_events, events, "{folders:?}");
        assert_eq!(got_sightings, sightings, "{folders:?}");
        assert_eq!(
            statistics_of(&dir.join("one"), folders),
            counts,
            "{folders:?}"
        );
    }
    for folders in [&three[..], &twice[..], &["../base", "../again", "../one"]] {
        for ((view, columns), want) in audits.iter().zip(&audited) {
            assert!(
                want.len() == 2 && want.iter().all(|row| row.contains(B)),
                "{want:?}"
            );
            let columns = columns.replace("{ms}", "epoch_ms");
            let sql = format!("SELECT concat_ws(' ', {columns}) FROM bb.{view}");
            assert_eq!(
                over(&dir.join("one"), folders, &sql),
                *want,
                "{view} {folders:?}"
            );
        }
    }
    // the marks and the alias are those of the last cut, not of the folder of the row
    let marked = |folders: &[&str]| {
        let sql = format!(
            "SELECT concat(mark, ' ', id) FROM (UNPIVOT (FROM bb.event) ON deletion_requested, vanish_requested, expired \
             INTO NAME mark VALUE yes) WHERE yes AND pubkey IN ('{x}', '{y}')"
        );
        over(&dir.join("base"), folders, &sql)
    };
    assert_eq!(marked(&["."]), Vec::<String>::new());
    let ids = [
        ("deletion_requested", 80),
        ("deletion_requested", 82),
        ("expired", 86),
        ("vanish_requested", 84),
        ("vanish_requested", 94),
    ];
    assert_eq!(
        marked(&three),
        ids.map(|(mark, n)| format!("{mark} {}", id(n)))
    );
    let sql = format!(
        "SELECT DISTINCT relay FROM bb.sighting WHERE id = '{}'",
        id(6)
    );
    assert_eq!(over(&dir.join("base"), &three, &sql), [B]);
}

// Property: the two limits of a delta hold and are said. A body that became whole after the first cut is in no delta, so
// the two folders keep the event as the first has it; with `--kinds 1` no folder has the request, so the event shows no
// mark. The README of the delta says both, one of a delta with the kinds 5 and 62 the first alone, and one of a whole
// folder none; the plan names the kinds that the filter leaves out. Source of truth: the rows written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delta_limits_are_said() {
    let author = author(6);
    let text = |n: u64, level| {
        Ev::new(1, &author, views::NOV + n, &id(n), LAST)
            .text("a body")
            .level(level)
    };
    let rig = record_of(&[text(80, "meta"), text(81, "full")]).await;
    let dir = Dir::new(&rig.db);
    let of = |out: &str, base: Option<&str>, kinds: &[u16]| ExportCmd {
        after: base.map(|base| dir.join(base).join("MANIFEST.json")),
        kinds: kinds.to_vec(),
        ..command(&dir.join(out))
    };
    let filters: [(&str, &[u16]); 3] = [("all", &[]), ("notes", &[1]), ("marks", &[1, 5, 62])];
    for (name, kinds) in filters {
        let cmd = of(&format!("{name}-base"), None, kinds);
        fixture::export_at(&rig.db, cmd, noon_after(LAST))
            .await
            .unwrap();
    }
    let request = Ev::new(5, &author, DEC, &id(82), LAST + 1).tag(&["e", &id(81)]);
    rig.write(&[text(80, "full"), request]).await;
    rig.run(LAST + 1).await;
    let mut said = BTreeMap::new();
    for (name, kinds) in filters {
        let cmd = of(name, Some(&format!("{name}-base")), kinds);
        let (_, text) = fixture::export_at(&rig.db, cmd, noon_after(LAST + 1))
            .await
            .unwrap();
        said.insert(name, text);
    }

    let readme = |out: &str| std::fs::read_to_string(dir.join(out).join("README.md")).unwrap();
    let [body, kinds] = [
        "got in full only after that cut is not in this folder",
        "leaves out kinds 5 and 62",
    ];
    for (out, limits) in [
        ("all-base", [false, false]),
        ("notes-base", [false, false]),
        ("all", [true, false]),
        ("marks", [true, false]),
        ("notes", [true, true]),
    ] {
        let text = readme(out);
        assert_eq!(
            [body, kinds].map(|limit| text.contains(limit)),
            limits,
            "{out}: {text}"
        );
        let base = format!("{out}-base/MANIFEST.json");
        if limits[0] {
            let sum = Command::new("sha256sum")
                .arg(dir.join(&base))
                .output()
                .unwrap();
            assert!(
                text.contains(&String::from_utf8(sum.stdout).unwrap()[..64]),
                "{text}"
            );
        }
    }
    for (name, text) in &said {
        assert_eq!(
            text.contains("kinds 5 and 62 left out: read with a later folder"),
            *name == "notes",
            "{text}"
        );
    }
    for (name, marked) in [("all", true), ("marks", true), ("notes", false)] {
        let base = format!("../{name}-base");
        let sql = "SELECT id, level, content, deletion_requested FROM bb.event WHERE kind = 1";
        assert_eq!(
            over(&dir.join(name), &[&base, "."], sql),
            sorted(vec![
                format!("{},meta,NULL,false", id(80)),
                format!("{},full,a body,{marked}", id(81))
            ]),
            "{name}"
        );
    }
}

// Property: the views refuse, with a text, a folder with no manifest, one whose manifest is cut off, one of a later
// format, one that the list names in two ways, one that goes on from a folder that is not in the list, and folders of two
// installations; none of them reads as an empty folder, counts twice or leaves out rows in silence. The folder that goes
// on from another one gives its own rows alone. Source of truth: the files changed here.
#[test]
fn a_broken_manifest_is_no_folder() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/io/golden/parquet");
    let text = std::fs::read_to_string(golden.join("MANIFEST.json")).unwrap();
    let dir =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("manifest-{}", std::process::id()));
    let copy = dir.join("copy");
    std::fs::create_dir_all(&dir).unwrap();
    let copied = Command::new("cp").arg("-r").args([&golden, &copy]).status();
    assert!(copied.unwrap().success());
    let read = |sql: &str| {
        let out = Command::new("duckdb")
            .current_dir(&copy)
            .args([
                "-no-agent",
                "-csv",
                "-noheader",
                "-init",
                "views.sql",
                "-c",
                sql,
            ])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    for view in ["kind_day", "event", "sighting", "relay", "session"] {
        let sql =
            format!("SET VARIABLE folders = ['../copy', '.']; SELECT count(*) FROM bb.{view}");
        let err = read(&sql);
        assert!(!err.contains("rror"), "{view}: {err}");
        let sql = format!(
            "SET VARIABLE folders = ['../copy', '../copy/../copy']; SELECT count(*) FROM bb.{view}"
        );
        let err = read(&sql);
        assert!(
            err.contains("copy/MANIFEST.json in two ways"),
            "{view}: {err}"
        );
    }
    let mut other: serde_json::Value = serde_json::from_str(&text).unwrap();
    other["source"]["npub"] = "npub1other".into();
    let mut later: serde_json::Value = serde_json::from_str(&text).unwrap();
    later["cut"]["after"] = "2026-12-08".into();
    later["cut"]["base_sha256"] = "5f".repeat(32).into();
    for (manifest, says) in [
        (&other, "folders of two installations"),
        (&later, "copy/MANIFEST.json holds the rows after 2026-12-08"),
    ] {
        std::fs::write(copy.join("MANIFEST.json"), manifest.to_string()).unwrap();
        for view in ["kind_day", "event", "sighting", "relay", "session"] {
            let err = read(&format!("SELECT count(*) FROM bb.{view}"));
            assert!(!err.contains("rror"), "{view}: {err}");
            let sql = format!(
                "SET VARIABLE folders = ['{}', '../copy']; SELECT count(*) FROM bb.{view}",
                golden.display()
            );
            let err = read(&sql);
            assert!(err.contains(says), "{says}: {view}: {err}");
        }
    }
    let with_golden = format!(
        "SET VARIABLE folders = ['{}', '.']; SELECT count(*) FROM bb.event",
        golden.display()
    );
    for (manifest, says) in [
        (
            Some(text.replace("bigbrotr.export/1", "bigbrotr.export/2")),
            "these views read bigbrotr.export/1",
        ),
        (Some(text[..text.len() / 2].to_owned()), "Malformed JSON"),
        (None, "No files found that match the pattern"),
    ] {
        match manifest {
            Some(manifest) => std::fs::write(copy.join("MANIFEST.json"), manifest).unwrap(),
            None => std::fs::remove_file(copy.join("MANIFEST.json")).unwrap(),
        }
        for sql in ["SELECT count(*) FROM bb.kind_day", &with_golden] {
            let err = read(sql);
            assert!(err.contains(says), "{says}: {sql}: {err}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The relay of `SECRET` and of its other secret paths in a public folder.
const HIDDEN: &str = "wss://b.example/…";

/// The record of the fixture with a second secret path on the host of `SECRET`, of which `SECRET` is a prefix and which
/// holds as much of each day, and with a third one, an alias of the first relay; and one more event of the first relay
/// and of the second secret path, whose level is lean. Relays name the secret in the texts of their checks: as a path
/// with no scheme, alone, in capitals, cut at the end, and from a host with no secret, which also wrote texts without it;
/// and in their NIP-11 documents, one of them of that host, whose relay the operator called an alias of `SECRET` after the
/// relay map of the record. An audit found each of the three paths changed, with a horizon.
pub(crate) async fn with_secret_paths() -> TempDb {
    let db = fixture::record().await;
    let event = Stored {
        level: "lean",
        ..stored(1, NOV + 60, 4, &[&["p", &"aa".repeat(32)]], "?iv=", CUT)
    };
    put_events(&db, std::slice::from_ref(&event)).await;
    let token = secret_of_the_path();
    let first = &fixture::events()[0];
    let seen = |relay, at| Seen {
        relay,
        method: "req",
        src: 0,
        at: i64::from(CUT) * 86_400_000 + at,
        ins: CUT,
    };
    put_sightings(
        &db,
        &[
            (first, seen(6, 1)),
            (first, seen(3, 2)),
            (first, seen(7, 3)),
            (&event, seen(1, 4)),
            (&event, seen(6, 5)),
        ],
    )
    .await;
    let known = format!("fromUnixTimestamp64Milli({})", i64::from(OLD) * 86_400_000);
    for sql in [
        format!(
            "INSERT INTO relays VALUES (6, '{SECRET}/inbox', 'clearnet', 2, 1, 1, {known}, 'seed'), \
             (7, '{}', 'clearnet', 1, 1, 1, {known}, 'seed'), \
             (8, 'wss://c.example', 'clearnet', 3, 1, 0, {known}, 'seed')",
            SECRET.replace("b.example", "a.example")
        ),
        format!("INSERT INTO relay_canon VALUES (7, 1, 1, {known}, 'alias-test')"),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
        format!(
            "INSERT INTO relay_state_log VALUES (7, {known}, 'active', 'alias', 'unknown', '', 1, 'alias-test', 0), \
             (8, {known}, 'active', 'alias', 'unknown', '', 3, 'operator', 0)"
        ),
        "INSERT INTO relay_day SELECT 6, * EXCEPT relay FROM relay_day FINAL WHERE relay = 3".to_owned(),
        "INSERT INTO relay_kind_month SELECT 6, * EXCEPT relay FROM relay_kind_month FINAL WHERE relay = 3".to_owned(),
        "INSERT INTO relay_lag SELECT 6, * EXCEPT relay FROM relay_lag FINAL WHERE relay = 3".to_owned(),
        "INSERT INTO relay_first SELECT 6, * EXCEPT relay FROM relay_first FINAL WHERE relay = 3".to_owned(),
        "INSERT INTO restricted_served SELECT 6, * EXCEPT relay FROM restricted_served FINAL WHERE relay = 3".to_owned(),
        "INSERT INTO relay_removal_month SELECT 6, * EXCEPT relay FROM relay_removal_month FINAL WHERE relay = 3"
            .to_owned(),
        "INSERT INTO sessions SELECT id + 10, 6, * EXCEPT (id, relay) FROM sessions FINAL WHERE relay = 3".to_owned(),
        "INSERT INTO samples SELECT 6, * EXCEPT relay FROM samples FINAL WHERE relay = 2".to_owned(),
        "INSERT INTO transitions (created_at, id, relay, at, state, session) \
         SELECT created_at, id, other, at, state, 20 + other FROM transitions FINAL ARRAY JOIN [6, 7] AS other \
         WHERE relay = 3"
            .to_owned(),
        "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) \
         SELECT other, at, 20 + other, access, t_from, t_min, n FROM retention ARRAY JOIN [6, 7] AS other \
         WHERE relay = 3"
            .to_owned(),
        "INSERT INTO checks SELECT * REPLACE (6 AS relay) FROM checks WHERE relay = 3".to_owned(),
        "INSERT INTO hosts VALUES (3, 'c.example', 'clearnet')".to_owned(),
        format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, reason_text, server, \
             via, retry_after, cf_mitigated) VALUES \
             ('open', 2, 3, {at}, 4, 1, 1, 'fail', 'http', 'use b.example/{token}', '{token}', '1.1 {token}', \
              '{token}', '{token}'), \
             ('open', 2, 6, {at}, 4, 1, 1, 'fail', 'http', '{}', 'nginx {}', 'proxy', '60', 'challenge'), \
             ('open', 3, 0, {at}, 4, 1, 1, 'fail', 'http', 'b.example/{token} is full', 'x-{token}', NULL, \
              '{token}', NULL), \
             ('open', 3, 0, {at}, 5, 1, 1, 'fail', 'http', 'too many connections from here', 'nginx/1.24.0 (Ubuntu)', \
              '1.1 varnish (Varnish/6.0)', 'Wed, 21 Oct 2026 07:28:00 GMT', 'challenge')",
            token.to_uppercase(),
            &token[..18],
            at = format_args!("fromUnixTimestamp64Milli({})", i64::from(CUT) * 86_400_000 + 9),
        ),
        format!(
            "INSERT INTO docs VALUES \
             (unhex(repeat('d3', 32)), '{{}}', {known}, '{{\"software\":\"b.example/{token}\",\"version\":\"1.0.4\"}}', 1), \
             (unhex(repeat('d4', 32)), '{{}}', {known}, '{{\"software\":\"strfry\",\"version\":\"{token}\"}}', 1)"
        ),
        format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, doc) VALUES \
             ('nip11', 2, 3, {at}, 4, 1, 1, 'ok', unhex(repeat('d4', 32))), \
             ('nip11', 3, 8, {at}, 4, 1, 1, 'ok', unhex(repeat('d3', 32)))",
            at = format_args!("fromUnixTimestamp64Milli({})", i64::from(CUT) * 86_400_000 + 9),
        ),
        // it did not run, so the document before it stands
        format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason) VALUES \
             ('nip11', 2, 3, {at}, 5, 1, 1, 'skip', 'monitor')",
            at = format_args!("fromUnixTimestamp64Milli({})", i64::from(CUT) * 86_400_000 + 10),
        ),
    ] {
        exec(&db, &sql).await;
    }
    db
}

/// Each column of text of a folder with what keeps a secret path out of it in a public one: the columns that name a relay
/// have `/…` for it (`sql/urls.sql`), and the words of a relay are NULL where they can name one (`sql/texts.sql`). In the
/// third list no relay writes a word: closed lists, ids, hashes, addresses and names of the DNS; and, of `events` and
/// `requests`, what an author signed, which stays (docs/spec/data.md#export).
const TEXTS: [(&str, &str, &str, &str); 21] = [
    (
        "relays",
        "url relay alias_of",
        "software version",
        "network state state_reason health round_outcome discovered_source",
    ),
    (
        "sessions",
        "url",
        "",
        "access method filter rejected unserved tls status",
    ),
    ("transitions", "relay", "", "id change"),
    ("retention", "relay", "", "access"),
    ("samples", "relay", "", "id claim outcome"),
    (
        "checks",
        "url relay",
        "reason_text retry_after cf_mitigated via server",
        "type host status reason family ip tcp_v4 tcp_v6 cdn doc doc_norm a aaaa cname ns ptr cert verify tls_version \
         ip_edition probe_event conformance",
    ),
    ("events", "", "", "id pubkey tags content sig level"),
    ("requests", "", "", "id pubkey tags content sig level"),
    ("sightings", "url relay", "", "id method access"),
    ("stats/delay_first", "", "", "late"),
    ("stats/kind_day", "", "", "name nip family"),
    ("stats/relay_day", "relay", "", ""),
    ("stats/relay_first", "relay", "", "declared"),
    ("stats/restricted_served", "relay", "", ""),
    ("stats/relay_kind_month", "relay", "", ""),
    ("stats/relay_lag", "relay", "", ""),
    ("stats/relay_removal_month", "relay", "", ""),
    ("follows", "", "", "followed follower"),
    ("follow_span", "", "", "followed follower list_id"),
    ("rank", "", "", "pubkey"),
    ("rank_runs", "", "", "seeds seeds_hash service_key"),
];

// Property: every column of text that a folder has is in `TEXTS`, so a new one is red until somebody says what keeps a
// secret path out of it, and `public_leaves_out` then asks for a row that has one. Source of truth: the columns that
// `export` writes.
#[test]
fn every_text_has_its_rule_in_a_public_folder() {
    let tables = folder::TABLES.iter().chain(&folder::STATS);
    let of_the_folder: BTreeSet<String> = (tables.chain(&folder::GRAPH))
        .flat_map(|t| {
            let texts = t.parquet.iter().filter(|c| c.kind.contains("VARCHAR"));
            texts.map(|c| format!("{}.{}", t.name, c.name))
        })
        .collect();
    let mut decided = BTreeSet::new();
    for (table, urls, words, others) in TEXTS {
        for column in [urls, words, others].iter().flat_map(|l| l.split(' ')) {
            if !column.is_empty() {
                assert!(
                    decided.insert(format!("{table}.{column}")),
                    "{column} twice"
                );
            }
        }
    }
    assert_eq!(of_the_folder, decided);
}

/// The path of `SECRET`.
fn secret_of_the_path() -> &'static str {
    SECRET.rsplit_once('/').unwrap().1
}

/// Every file of a folder as text, by its path: a Parquet file as one JSON line per row. One start of DuckDB reads them
/// all, each line after the path of its file.
fn texts(folder: &Path) -> Vec<(String, String)> {
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    let files = files(folder);
    let parquet = files.iter().filter(|path| path.ends_with(".parquet"));
    let rows: Vec<String> = parquet
        .map(|path| format!("SELECT '{path} ' || to_json(t) FROM '{path}' AS t"))
        .collect();
    let sql = format!(
        "COPY ({}) TO '/dev/stdout' (HEADER false, QUOTE '', ESCAPE '', DELIMITER '\t')",
        rows.join(" UNION ALL ")
    );
    let mut lines: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in duckdb(folder, &sql) {
        let (path, row) = line.split_once(' ').unwrap();
        lines
            .entry(path.to_owned())
            .or_default()
            .push(row.to_owned());
    }
    files
        .into_iter()
        .map(|path| {
            let content = match path.rsplit_once('.').map(|(_, end)| end) {
                Some("parquet") => lines.remove(&path).unwrap_or_default().join("\n"),
                Some("zst") => {
                    let out = Command::new("zstd")
                        .arg("-dc")
                        .arg(folder.join(&path))
                        .output();
                    text(out.unwrap().stdout)
                }
                _ => text(std::fs::read(folder.join(&path)).unwrap()),
            };
            (path, content)
        })
        .collect()
}

// Property: a public folder holds a secret path in no file, in no file name and in no line of its command, in both
// forms and also when it is the relay of the filter, one being the start of another; the two of one host read as one
// relay, with one row a day in the statistics, and an alias stays under its canonical relay. The manifest counts the
// paths that it replaced. The folder of a complete export has them, so the search finds them. Source of truth: the text
// of every file, read with `zstd` and DuckDB, and the rows written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_leaves_out() {
    let db = with_secret_paths().await;
    let dir = Dir::new(&db);
    let token = secret_of_the_path();
    let of = |out: &str, relay: Option<&str>, format: Form| ExportCmd {
        relay: relay.map(str::to_owned),
        format,
        public: true,
        ..command(&dir.join(out))
    };
    let inbox = format!("{SECRET}/inbox");
    let publics = [
        ("one", Some(SECRET), Form::Parquet, 2),
        ("lines", Some(inbox.as_str()), Form::Jsonl, 2),
        // with the alias
        ("all", None, Form::Parquet, 3),
    ];
    let whole = ExportCmd {
        public: false,
        ..of("whole", None, Form::Parquet)
    };
    let cmds = publics.map(|(out, relay, form, _)| of(out, relay, form));
    let exports = cmds.into_iter().chain([whole]).map(|cmd| export(&db, cmd));
    let mut done = beside_collect(&db, join_all(exports)).await.into_iter();
    for (out, relay, _, replaced) in publics {
        let (manifest, said) = done.next().unwrap().unwrap();
        let manifest = manifest.unwrap();
        let folder = dir.join(out);
        valid(&folder);
        assert_eq!(manifest.access_mode, "public");
        assert_eq!(manifest.left_out.secret_paths, replaced, "{out}");
        assert_eq!(manifest.filter.relay.as_deref(), relay.map(|_| HIDDEN));
        let cite = manifest.cite.unwrap();
        assert_eq!(
            cite.contains(&format!("relay {HIDDEN}")),
            relay.is_some(),
            "{cite}"
        );
        assert!(!said.contains(token), "{said}");
        assert!(
            said.contains(&format!(
                "the secret path of {replaced} relay URLs is written as /…"
            )),
            "{said}"
        );
        assert!(said.contains(" --public\n"), "{said}");
        let readme = std::fs::read_to_string(folder.join("README.md")).unwrap();
        assert!(
            readme.contains(&format!(
                "Here {replaced} URLs with such a path end in `/…`"
            )),
            "{readme}"
        );
        // as much of it as the shortest text that names it
        let part = &token[..18];
        let raw = files(&folder).into_iter().filter(|path| {
            let bytes = std::fs::read(folder.join(path))
                .unwrap()
                .to_ascii_lowercase();
            path.contains(part) || bytes.windows(part.len()).any(|w| w == part.as_bytes())
        });
        let mut named: BTreeSet<String> = raw.collect();
        let read = texts(&folder).into_iter();
        named.extend(
            read.filter(|(_, text)| text.to_lowercase().contains(part))
                .map(|(path, _)| path),
        );
        assert_eq!(named, BTreeSet::new(), "{out}");
    }
    done.next().unwrap().unwrap();
    let [whole, all] = ["whole", "all"].map(|out| dir.join(out));
    let named: BTreeSet<String> = texts(&whole)
        .into_iter()
        .filter(|(_, text)| text.contains(token))
        .map(|(path, _)| path.split('/').rev().nth(1).unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        named,
        [
            "checks",
            "month=2026-10",
            "month=2026-11",
            "month=2040-01",
            "relay_day",
            "relay_first",
            "relay_kind_month",
            "relay_lag",
            "relay_removal_month",
            "relays",
            "restricted_served",
            "retention",
            "samples",
            "sessions",
            "transitions"
        ]
        .map(str::to_owned)
        .into()
    );

    // The search of the public folders proves a column only when the record has the path in it.
    let columns: Vec<(&str, &str)> = (TEXTS.iter())
        .flat_map(|(table, urls, words, _)| {
            let columns = [*urls, *words].into_iter().flat_map(|l| l.split(' '));
            columns.map(|column| (*table, column))
        })
        .filter(|(_, column)| !column.is_empty())
        .collect();
    let found = columns.iter().map(|(table, column)| {
        format!(
            "SELECT '{table}.{column}', count(*) > 0 FROM '{table}/**/*.parquet' \
             WHERE contains(lower({column}), '{token}')"
        )
    });
    let found = found.collect::<Vec<_>>().join(" UNION ALL ");
    let each = |is_there: bool| {
        let each = columns.iter();
        sorted(each.map(|(t, c)| format!("{t}.{c},{is_there}")).collect())
    };
    assert_eq!(rows(&whole, &found), each(true));
    assert_eq!(rows(&all, &found), each(false));

    // DuckDB quotes a cell that holds `…`
    let rows = |folder: &Path, sql: &str| -> Vec<String> {
        rows(folder, sql)
            .iter()
            .map(|l| l.replace('"', ""))
            .collect()
    };
    // of the texts of relays those stay that can name no secret path
    let told = "SELECT reason_text, server, via, retry_after, cf_mitigated FROM 'checks/*.parquet' \
                WHERE coalesce(reason_text, server, via, retry_after, cf_mitigated) IS NOT NULL";
    assert_eq!(
        rows(&all, told),
        [
            "too many connections from here,nginx/1.24.0 (Ubuntu),1.1 varnish (Varnish/6.0),Wed, 21 Oct 2026 07:28:00 \
          GMT,challenge"
        ]
    );
    assert_eq!(rows(&whole, told).len(), 4);
    let stated = "SELECT concat_ws(' ', relay_id, coalesce(software, '-'), coalesce(version, '-')) FROM bb.relay \
                  WHERE relay_id IN (1, 3, 8)";
    assert_eq!(rows(&all, stated), ["1 - -", "3 - -", "8 - 1.0.4"]);
    assert_eq!(
        rows(&whole, stated),
        [
            "1 https://a.example/relay 1.0".to_owned(),
            format!("3 strfry {token}"),
            format!("8 b.example/{token} 1.0.4")
        ]
    );
    // the audits of the two paths of one host under one name, that of the alias under its canonical relay
    for view in ["bb.transition", "bb.retention"] {
        let sql = format!(
            "SELECT session, relay FROM {view} WHERE session > 20 OR relay LIKE 'wss://b.%'"
        );
        let own = format!("3,{HIDDEN}");
        let of_view = if view == "bb.transition" {
            format!("4,{HIDDEN}")
        } else {
            own
        };
        assert_eq!(
            rows(&all, &sql),
            [
                format!("26,{HIDDEN}"),
                "27,wss://a.example".to_owned(),
                of_view
            ],
            "{view}"
        );
    }

    let first = fixture::events()[0].id();
    // the first secret path served it with and with no AUTH, the second with none
    let served = format!(
        "SELECT relay, access, method FROM bb.sighting WHERE id = '{first}' AND relay LIKE 'wss://b.%'"
    );
    let [anon, auth] = ["anon", "auth"].map(|access| format!("{HIDDEN},{access},req"));
    for (out, copies) in [
        ("one", vec![anon.clone(), auth.clone()]),
        ("lines", vec![anon.clone()]),
        ("all", vec![anon, auth]),
    ] {
        let folder = dir.join(out);
        let one = "SELECT url, relay, state FROM bb.relay WHERE url LIKE 'wss://b.%'";
        assert_eq!(rows(&folder, one), [format!("{HIDDEN},{HIDDEN},NULL")]);
        assert_eq!(rows(&folder, &served), copies, "{out}");
    }
    // the copy from the alias counts for its canonical relay
    let on_a = format!(
        "SELECT count(*) FROM bb.sighting WHERE id = '{first}' AND relay = 'wss://a.example' AND method = 'req'"
    );
    assert_eq!(duckdb(&all, &on_a), ["1"]);
    let counts = [
        ("bb.relay_day('')", "relay, day", "events"),
        ("bb.relay_kind_month('')", "relay, month, kind", "events"),
        ("bb.relay_lag", "relay, month, from_ms, to_ms", "events"),
        ("bb.relay_first", "relay, month, declared", "arrived_live"),
        ("bb.restricted_served", "relay, month, kind", "events"),
        // two relays under one name have twice the copies gone, and one share
        (
            "bb.relay_removal_month",
            "relay, month, unexplained_share",
            "unexplained",
        ),
        ("bb.relay_removal_month", "relay, month", "audited"),
    ];
    let secret = |folder: &Path, url: &str, times: u8| {
        let asked = counts.map(|(view, key, count)| {
            format!("SELECT {key}, {times} * {count} FROM {view} WHERE relay = '{url}'")
        });
        fixture::answers(folder, &asked)
    };
    let shown = |rows: Vec<String>| {
        let shown = rows
            .iter()
            .map(|l| l.replace('"', "").replace(SECRET, HIDDEN));
        sorted(shown.collect())
    };
    let of_whole = secret(&whole, SECRET, 2);
    for (((view, ..), all), whole) in counts.iter().zip(secret(&all, HIDDEN, 1)).zip(of_whole) {
        assert!(!all.is_empty());
        assert_eq!(shown(all), shown(whole), "{view}");
    }
}

// Property: but for the secret paths a public folder is the complete one of its cut: the files that name no relay have
// the same bytes, so a deleted event keeps its content and its mark, a kind 4 event its level and an event that names a
// secret path its text; every other row is the row of the complete folder with that path as `/…`, a check and a relay
// less the texts of relays (`public_leaves_out`). Two public exports of one cut are byte-identical. Source of truth: the complete folder, with the paths replaced by this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_keeps_the_record() {
    let db = with_secret_paths().await;
    let dir = Dir::new(&db);
    let names_it = stored(1, NOV + 61, 1, &[&["r", SECRET]], SECRET, CUT);
    put_events(&db, std::slice::from_ref(&names_it)).await;
    for (out, public) in [("whole", false), ("public", true), ("again", true)] {
        let cmd = ExportCmd {
            public,
            ..command(&dir.join(out))
        };
        export(&db, cmd).await.unwrap();
    }
    let [whole, public, again] = ["whole", "public", "again"].map(|out| dir.join(out));
    let sums = |folder: &Path| -> BTreeMap<String, String> {
        let text = std::fs::read_to_string(folder.join("SHA256SUMS")).unwrap();
        let line = |l: &str| {
            l.split_once("  ")
                .map(|(sum, path)| (path.to_owned(), sum.to_owned()))
        };
        text.lines().map(|l| line(l).unwrap()).collect()
    };
    let [sums_whole, sums_public] = [&whole, &public].map(|f| sums(f));
    assert_eq!(sums_public, sums(&again));
    assert_eq!(
        sums_public.keys().collect::<Vec<_>>(),
        sums_whole.keys().collect::<Vec<_>>()
    );
    let of_events = |path: &&String| {
        ["events/", "stats/kind_day/", "stats/replication/"]
            .iter()
            .any(|name| path.starts_with(name))
    };
    // four months of events, and a file of each of the two statistics
    assert_eq!(sums_whole.keys().filter(of_events).count(), 6);
    for path in sums_whole.keys().filter(of_events) {
        assert_eq!(sums_whole[path], sums_public[path], "{path}");
    }
    let of = |sql: &str| duckdb(&public, sql);
    let deleted =
        "SELECT count(*) > 0 FROM bb.event WHERE deletion_requested AND content = 'taken back'";
    assert_eq!(of(deleted), ["true"]);
    assert_eq!(
        of("SELECT level, content FROM bb.event WHERE kind = 4"),
        ["lean,NULL"]
    );
    assert_eq!(
        of(&format!(
            "SELECT content, tags[1][2] FROM bb.event WHERE id = '{}'",
            names_it.id()
        )),
        [format!("{SECRET},{SECRET}")]
    );
    // the longer path first: the other one is its start
    let hidden = |text: &str| {
        text.replace(&format!("{SECRET}/inbox"), HIDDEN)
            .replace(SECRET, HIDDEN)
            .replace(
                &SECRET.replace("b.example", "a.example"),
                "wss://a.example/…",
            )
    };
    let texts_whole = texts(&whole);
    for ((path, text), (_, got)) in texts_whole.iter().zip(texts(&public)) {
        if !path.ends_with(".parquet") || path.starts_with("events/") {
            continue;
        }
        let lines = |text: &str| sorted(text.lines().map(str::to_owned).collect());
        if ["stats/relay_", "stats/restricted_served/"]
            .iter()
            .any(|of_relays| path.starts_with(of_relays))
        {
            // one row for the two relays: `public_leaves_out`
            let others = |text: &str| -> Vec<String> {
                lines(text)
                    .into_iter()
                    .filter(|l| !l.contains(HIDDEN))
                    .collect()
            };
            assert_eq!(others(&got), others(&hidden(text)), "{path}");
        } else if path.starts_with("checks/") || path.starts_with("relays/") {
            let names: &[&str] = if path.starts_with("relays/") {
                &["software", "version"]
            } else {
                &[
                    "reason_text",
                    "server",
                    "via",
                    "retry_after",
                    "cf_mitigated",
                ]
            };
            let less = |text: &str| -> Vec<String> {
                let of = |line: &str| {
                    let mut row: serde_json::Value = serde_json::from_str(line).unwrap();
                    for name in names {
                        assert!(row.as_object_mut().unwrap().remove(*name).is_some());
                    }
                    row.to_string()
                };
                sorted(text.lines().map(of).collect())
            };
            assert_eq!(less(&got), less(&hidden(text)), "{path}");
        } else {
            assert_eq!(lines(&got), lines(&hidden(text)), "{path}");
        }
    }
}

// Property: the plan of a complete export says how many relay URLs with a secret path the folder will name, and the flag
// that leaves the paths out; its manifest counts none as replaced. The screen shows no such path, the documents do. A
// path that was replaced is no `--relay`. A delta of the other form of folder is said. With no secret path a public
// folder differs from the complete one in its manifest and its README alone, also where a relay wrote a long word. Source of truth: the registry written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_plan_names_public() {
    let db = with_secret_paths().await;
    let dir = Dir::new(&db);
    let names = |n: &str| {
        format!("holds {n} relay URLs with a secret path · --public replaces their paths\n")
    };
    let (manifest, said) = export(&db, command(&dir.join("whole"))).await.unwrap();
    assert!(said.contains(&names("3")), "{said}");
    let manifest = manifest.unwrap();
    assert_eq!(
        (
            manifest.access_mode.as_str(),
            manifest.left_out.secret_paths
        ),
        ("private", 0)
    );

    let plan = |relay: Option<&str>, public: bool| ExportCmd {
        relay: relay.map(str::to_owned),
        public,
        after: Some(dir.join("whole").join("MANIFEST.json")),
        dry_run: true,
        ..command(&dir.join("plan"))
    };
    let doc = async |cmd: ExportCmd| match fixture::run(&db, cmd).await.unwrap() {
        (Done::Plan(doc), said) => (serde_json::to_value(*doc).unwrap(), said),
        (done, _) => panic!("no plan: {done:?}"),
    };
    let (_, said) = refusal(export(&db, plan(Some(HIDDEN), false)).await);
    assert!(said.contains("/… stands for a secret path"), "{said}");
    exec(&db, &format!("INSERT INTO derived_state SELECT * REPLACE ({TODAY} AS done_ins) FROM derived_state FINAL")).await;
    let (json, said) = doc(plan(Some(SECRET), false)).await;
    assert_eq!(json["filter"]["relay"], SECRET);
    assert_eq!(
        (&json["access_mode"], &json["secret_paths"]),
        (&json!("private"), &json!(2))
    );
    assert!(
        said.contains(&names("2")) && said.contains(HIDDEN) && !said.contains(SECRET),
        "{said}"
    );
    assert!(!said.contains("the folder of --after is"), "{said}");
    let (json, said) = doc(plan(Some(SECRET), true)).await;
    assert_eq!(json["filter"]["relay"], HIDDEN);
    assert_eq!(json["access_mode"], "public");
    assert!(
        said.contains("the folder of --after is private and this one public"),
        "{said}"
    );

    exec(
        &db,
        "ALTER TABLE relays UPDATE secret_path = 0 WHERE 1 SETTINGS mutations_sync = 2",
    )
    .await;
    for (out, public) in [("no-secret", false), ("no-secret-public", true)] {
        let cmd = ExportCmd {
            public,
            ..command(&dir.join(out))
        };
        let (manifest, said) = export(&db, cmd).await.unwrap();
        assert_eq!(manifest.unwrap().left_out.secret_paths, 0);
        assert_eq!(
            said.contains("public: no relay URL has a secret path\n"),
            public,
            "{said}"
        );
        assert!(!said.contains("replaces their paths"), "{said}");
    }
    let [one, other] = ["no-secret", "no-secret-public"].map(|out| {
        let sums = std::fs::read_to_string(dir.join(out).join("SHA256SUMS")).unwrap();
        let but_readme = |l: &&str| !l.ends_with("  README.md");
        sums.lines()
            .filter(but_readme)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    assert_eq!(one, other);
}

// Property: a folder holds, beside the events of its filter, each request of the record that a mark of these events rests
// on and that the filter leaves out: by id, by address, to vanish from every relay or from some; of another month, or of
// a kind that the filter does not name. Not one by another author, one before the version or the event, one about an event
// outside the filter or on another relay, or one that entered after the cut. So an import into an empty installation has
// each mark of the source once its first day is closed. A delta has the requests of its own events. Source of truth: the rules of docs/spec/data.md#current-state on the rows
// that this test writes, each with what it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requests_of_its_marks() {
    let db = fixture::empty().await;
    db.make_views().await;
    let dir = Dir::new(&db);
    let later = OCT + 62 * 86_400;
    let address = |key: u8, d: &str| {
        let author = hex::encode(stored(key, 0, 1, &[], "", CUT).event.pubkey.0);
        format!("30023:{author}:{d}")
    };
    let note = stored(1, NOV, 1, &[], "by id", CUT).deleted();
    let article = stored(1, NOV + 3, 30_023, &[&["d", "x"]], "by address", CUT).deleted();
    let newer = stored(1, NOV + 4, 30_023, &[&["d", "y"]], "after the request", CUT);
    let gone = Stored {
        vanish_requested: true,
        ..stored(2, NOV + 5, 1, &[], "from every relay", CUT)
    };
    let from_one = stored(3, NOV + 6, 1, &[], "from one relay", CUT);
    let kept = stored(4, NOV + 7, 1, &[], "asked by nobody", CUT);
    let elsewhere = stored(6, NOV + 8, 1, &[], "on another relay", CUT).deleted();
    let of_october = stored(1, OCT, 1, &[], "outside the window", CUT);
    let events = [&note, &article, &newer, &gone, &from_one, &kept, &elsewhere];

    let request = |key, at, tags: &[&[&str]], ins| stored(key, at, 5, tags, "", ins);
    let all: &[&[&str]] = &[&["relay", "ALL_RELAYS"]];
    let by_id = request(1, later, &[&["e", &note.id()]], CUT);
    let of_another_kind = request(1, NOV + 9, &[&["e", &note.id()]], CUT);
    let by_address = request(1, later + 1, &[&["a", &address(1, "x")]], CUT);
    let of_elsewhere = request(6, later + 2, &[&["e", &elsewhere.id()]], CUT);
    let vanish = stored(2, later + 3, 62, all, "", CUT);
    let vanish_from = stored(3, later + 4, 62, &[&["relay", "wss://a.example"]], "", CUT);
    let after_the_cut = request(4, later + 5, &[&["e", &kept.id()]], TODAY);
    let late = stored(4, NOV + 20, 1, &[], "entered after its request", TODAY).deleted();
    let of_late = request(4, later + 6, &[&["e", &late.id()]], CUT);
    let named = [
        &by_id,
        &of_another_kind,
        &by_address,
        &of_elsewhere,
        &vanish,
        &vanish_from,
    ];
    let others = [
        &request(5, later, &[&["e", &kept.id()]], CUT),
        &request(1, OCT, &[&["a", &address(1, "y")]], CUT),
        &request(
            1,
            later,
            &[&["e", &of_october.id()], &["e", "no id"], &["a"], &[]],
            CUT,
        ),
        &stored(4, OCT, 62, all, "", CUT),
        &after_the_cut,
        &of_october,
        &late,
        &of_late,
    ];
    let record: Vec<Stored> = [&events[..], &named[..], &others[..]]
        .concat()
        .into_iter()
        .cloned()
        .collect();
    put_events(&db, &record).await;
    let seen: Vec<(&Stored, Seen)> = record
        .iter()
        .map(|e| {
            let relay = if e.id() == elsewhere.id() { 3 } else { 1 };
            let at = i64::from(e.ins) * 86_400_000;
            (
                e,
                Seen {
                    relay,
                    method: "req",
                    src: 0,
                    at,
                    ins: e.ins,
                },
            )
        })
        .collect();
    put_sightings(&db, &seen).await;
    close_day(&db, CUT).await;
    let ids = |of: &[&Stored]| sorted(of.iter().map(|e| e.id()).collect());
    let holds = |folder: &Path, table: &str, of: &[&Stored]| {
        let sql = format!(
            "SELECT id FROM read_parquet('{table}/**/*.parquet', hive_partitioning = false)"
        );
        assert_eq!(sorted(rows(folder, &sql)), ids(of), "{table}");
    };
    let export_to = async |name: &str, relay: Option<&str>, format: Form| {
        let out = dir.join(name);
        let cmd = ExportCmd {
            kinds: vec![1, 30_023],
            month: Some("2026-11".to_owned()),
            relay: relay.map(str::to_owned),
            format,
            ..command(&out)
        };
        let (manifest, said) = export(&db, cmd).await.unwrap();
        let manifest = manifest.unwrap();
        valid(&out);
        (out, manifest, said)
    };

    let (base, manifest, said) = export_to("base", None, Form::Parquet).await;
    holds(&base, "events", &events);
    holds(&base, "requests", &named);
    assert_eq!(manifest.tables["requests"].rows, count(named.len()));
    assert!(
        said.contains(&format!("requests  {} rows · ", named.len())),
        "{said}"
    );
    let (one, ..) = export_to("one", Some("wss://a.example"), Form::Parquet).await;
    let on_a: Vec<&Stored> = named
        .into_iter()
        .filter(|e| e.id() != of_elsewhere.id())
        .collect();
    holds(&one, "requests", &on_a);
    let (as_lines, ..) = export_to("lines", None, Form::Jsonl).await;
    let lines = lines(&as_lines, "requests").into_iter().map(|(_, line)| {
        let line: serde_json::Value = serde_json::from_str(&line).unwrap();
        line["id"].as_str().unwrap().to_owned()
    });
    assert_eq!(sorted(lines.collect()), ids(&named));

    // the marks of the source, by hand, on the installation that imports, once its first day is closed
    let marks = |of: &Stored| {
        format!(
            "{} {} {}",
            of.id(),
            of.deletion_requested,
            of.vanish_requested
        )
    };
    let expected = sorted(events.map(marks).to_vec());
    let sql = "SELECT concat(id, ' ', ifNull(toString(deletion_requested), '-'), ' ', ifNull(toString(vanish_requested), '-')) FROM bb_event \
               WHERE kind IN (1, 30023)";
    for folder in [&base, &as_lines] {
        let here = import::Here::new().await;
        let (report, _) = here.import(folder, None).await.unwrap();
        assert!(report.ok, "{report:?}");
        assert!(here.ch(sql).await.iter().all(|line| line.ends_with("- -")));
        here.close_today().await;
        assert_eq!(here.ch(sql).await, expected, "{}", folder.display());
    }

    // a delta has the request of an event that entered since, also one that is older than the event; the one that names
    // an event of the folder before is in neither, which the README says
    close_day(&db, TODAY).await;
    let cmd = ExportCmd {
        kinds: vec![1, 30_023],
        month: Some("2026-11".to_owned()),
        after: Some(base.join("MANIFEST.json")),
        ..command(&dir.join("delta"))
    };
    let (_, said) = fixture::export_at(&db, cmd, NOON + 86_400_000)
        .await
        .unwrap();
    let says = "kinds 5 and 62 left out: read with a later folder,";
    assert!(said.contains(says), "{said}");
    let readme = std::fs::read_to_string(dir.join("delta/README.md")).unwrap();
    assert!(
        readme.contains("an event of theirs does not show a deletion"),
        "{readme}"
    );
    holds(&dir.join("delta"), "events", &[&late]);
    holds(&dir.join("delta"), "requests", &[&of_late]);
    let both = "SELECT concat(id, ' ', deletion_requested, ' ', vanish_requested) FROM bb.event";
    let mut expected: Vec<String> = events.map(marks).to_vec();
    expected.push(marks(&late));
    let found = over(&dir.join("delta"), &["../base", "."], both);
    assert_eq!(sorted(found), sorted(expected));
}

// Property: the manifest, the plan and `README.md` say what the installation removed on purpose from the rows of the
// filter: a month, a kind, the content of a kind that was lowered, one event; and nothing that the filter does not name.
// Source of truth: the removals that this test makes, by the commands of `prune`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pruned_month_says_removed() {
    let db = fixture::empty().await;
    db.make_views().await;
    let dir = Dir::new(&db);
    let of = |at, kind, content| stored(1, at, kind, &[], content, CUT);
    let one = of(NOV + 5, 1, "one event");
    let record = [
        of(OCT, 1, "of the month that goes"),
        of(NOV, 1, "stays"),
        of(NOV + 1, 4, "of the kind that goes"),
        of(NOV + 2, 7, "content that goes"),
        one.clone(),
    ];
    put_events(&db, &record).await;
    let seen = |e| {
        let at = i64::from(CUT) * 86_400_000;
        let (relay, method, src, ins) = (1, "req", 0, CUT);
        (
            e,
            Seen {
                relay,
                method,
                src,
                at,
                ins,
            },
        )
    };
    put_sightings(&db, &record.iter().map(seen).collect::<Vec<_>>()).await;
    // `--id` finds its event through this locator
    exec(
        &db,
        "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events",
    )
    .await;
    close_day(&db, CUT).await;
    let folder = async |name: &str, kinds: Vec<u16>, month: Option<&str>| {
        let out = dir.join(name);
        let cmd = ExportCmd {
            kinds,
            month: month.map(str::to_owned),
            ..command(&out)
        };
        let (manifest, said) = export(&db, cmd).await.unwrap();
        valid(&out);
        let readme = std::fs::read_to_string(out.join("README.md")).unwrap();
        (manifest.unwrap().removed, said, readme)
    };
    let (none, said, readme) = folder("before", Vec::new(), None).await;
    assert_eq!(none, []);
    assert!(!said.contains("removed ") && !readme.contains("removed on purpose"));

    let started = bigbrotr_core::unix_ms(std::time::SystemTime::now());
    drop_before(&db, "2026-11", Hooks::default()).await;
    let kind = |list: &str, to, level| Action::Kinds {
        list: KindList::parse(list).unwrap(),
        to,
        before: None,
        stores: vec![level],
    };
    for action in [
        kind("4", None, Level::Skip),
        kind("7", Some(prune::Poorer::Lean), Level::Lean),
        Action::Id(one.event.id),
    ] {
        again(&db, &action).await.unwrap();
    }
    close_day(&db, CUT).await;

    let (all, said, readme) = folder("after", Vec::new(), None).await;
    let texts = [
        "the events of 2026-10, with their sightings",
        "the events of kind 4, with their sightings",
        "the events named one by one, with their sightings",
        "the content of the events of kind 7",
    ];
    let what = |gone, by, months: Option<&[&str]>, kinds: Option<&[u16]>, to: Option<&str>| {
        let months = months.map(|of| of.iter().map(|m| (*m).to_owned()).collect());
        let kinds = kinds.map(<[u16]>::to_vec);
        (gone, by, months, kinds, to.map(str::to_owned))
    };
    let removed: Vec<_> = all
        .iter()
        .map(|r| {
            (
                r.gone,
                r.by,
                r.months.clone(),
                r.kinds.clone(),
                r.to.clone(),
            )
        })
        .collect();
    let expected = [
        what(Gone::Events, By::Month, Some(&["2026-10"]), None, None),
        what(Gone::Events, By::Kind, None, Some(&[4]), None),
        what(Gone::Events, By::Id, None, None, None),
        what(Gone::Content, By::Kind, None, Some(&[7]), Some("lean")),
    ];
    assert_eq!(removed, expected);
    assert!(all.iter().all(|r| r.last_ms >= started), "{all:?}");
    let flat = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = format!(
        "removed on purpose here, so in it only where an import brought it back: {} format",
        texts.join("; ")
    );
    assert!(flat.contains(&line), "{said}");
    assert!(readme.contains(&texts.join("; ")), "{readme}");
    assert!(!readme.contains(&one.id()) && !said.contains(&one.id()));

    // a filter that names no removed row but the ones by their ids
    let (of_november, ..) = folder("november", vec![1], Some("2026-11")).await;
    let by: Vec<By> = of_november.iter().map(|r| r.by).collect();
    assert_eq!(by, [By::Id]);
}

// Property: a folder with rows of an import counts what the installation saw itself apart from what others state, in the
// manifest and in `README.md`, and names the import; one with no such row says that every sighting is its own. Source of
// truth: the copies of the fixture, counted here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readme_counts_imported_apart() {
    let db = fixture::empty().await;
    let dir = Dir::new(&db);
    let events: Vec<Stored> = [(NOV, 1), (NOV + 1, 1), (NOV + 2, 7), (OCT, 1)]
        .map(|(at, kind)| stored(1, at, kind, &[], "an event", CUT))
        .to_vec();
    put_events(&db, &events).await;
    let seen = |n: usize, relay, src| {
        let (method, at) = (
            if src == 0 { "live" } else { "import" },
            i64::from(CUT) * 86_400_000,
        );
        let ins = CUT;
        (
            &events[n],
            Seen {
                relay,
                method,
                src,
                at,
                ins,
            },
        )
    };
    // event 0: seen here twice and imported; 1: seen here; 2 and 3: imported alone, one of them by two imports
    let rows = [
        seen(0, 1, 0),
        seen(0, 3, 0),
        seen(0, 4, 7),
        seen(1, 1, 0),
        seen(2, 4, 7),
        seen(3, 4, 7),
        seen(3, 4, 8),
    ];
    put_sightings(&db, &rows).await;
    exec(
        &db,
        "INSERT INTO imports (id, job, source, format, relay, started) VALUES \
         (7, 1, 'export:a `lab`', 'export', 4, now64(3)), (8, 2, 'jsonl:dump', 'jsonl', 4, now64(3))",
    )
    .await;
    close_day(&db, CUT).await;
    let folder = async |name: &str, kinds: Vec<u16>, month: Option<&str>| {
        let out = dir.join(name);
        let cmd = ExportCmd {
            kinds,
            month: month.map(str::to_owned),
            ..command(&out)
        };
        let manifest = export(&db, cmd).await.unwrap().0.unwrap();
        valid(&out);
        let readme = std::fs::read_to_string(out.join("README.md")).unwrap();
        (manifest, readme)
    };
    let (manifest, readme) = folder("all", Vec::new(), None).await;
    let of = |manifest: &Manifest| serde_json::to_value(&manifest.evidence).unwrap();
    let expected = json!({
        "own": {"events": 2, "sightings": 3},
        "imported": {"events": 2, "sightings": 4},
        "sources": [
            {"import_id": 7, "source": "export:a `lab`"},
            {"import_id": 8, "source": "jsonl:dump"},
        ],
    });
    assert_eq!(of(&manifest), expected);
    let line = "- Seen by: this installation 2 events, 3 sightings; imported, so others state it: 2 more events, 4 \
                sightings (import 7, `export:a 'lab'`; import 8, `jsonl:dump`)\n";
    assert!(readme.contains(line), "{readme}");

    exec(&db, "DELETE FROM sightings WHERE src != 0").await;
    let (manifest, readme) = folder("own", Vec::new(), None).await;
    assert!(of(&manifest).is_null());
    let line = "- Seen by: this installation: every sighting is its own\n";
    assert!(readme.contains(line), "{readme}");
}

// Property: the plan gives the size of the months that the filter names: a month of long notes is not counted at the
// mean of a record of short ones. Source of truth: the bytes of the parts of the month in `system.parts`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn size_of_the_asked_months() {
    let db = fixture::empty().await;
    let dir = Dir::new(&db);
    // hexadecimal digits of a hash, which no codec packs to less than half
    let noise = |n: u64| {
        let part = |i: u64| hex::encode(Sha256::digest(format!("{n} {i}")));
        (0..200).map(part).collect::<String>()
    };
    let short = (0..400).map(|n| stored(1, OCT + n, 1, &[], "short", CUT));
    let long = (0..40).map(|n| stored(1, NOV + n, 1, &[], &noise(n), CUT));
    put_events(&db, &short.chain(long).collect::<Vec<_>>()).await;
    close_day(&db, CUT).await;
    let plan = async |month: Option<&str>| {
        let cmd = ExportCmd {
            month: month.map(str::to_owned),
            dry_run: true,
            ..command(&dir.join("plan"))
        };
        match fixture::run(&db, cmd).await.unwrap().0 {
            Done::Plan(plan) => plan,
            Done::Folder(_) => panic!("a plan writes no folder"),
        }
    };
    let on_disk = |month: &str| {
        format!(
            "SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = currentDatabase() \
             AND table = 'events' AND partition_id = '{month}'"
        )
    };
    for (month, id) in [("2026-10", "202610"), ("2026-11", "202611")] {
        let query = db.store().clickhouse().query(&on_disk(id));
        let events: u64 = query.fetch_one().await.unwrap();
        let bytes = plan(Some(month)).await.bytes;
        assert!(
            (events..events + 50_000).contains(&bytes),
            "{month}: {bytes}, {events}"
        );
    }
}

/// The files of a folder that belong to the follow graph, by table with their number.
fn graph_of(manifest: &Manifest) -> Vec<(&str, u64, u64)> {
    let of = manifest
        .tables
        .iter()
        .filter(|(name, _)| folder::GRAPH.iter().any(|t| t.name == **name));
    of.map(|(name, t)| (name.as_str(), t.rows, t.files))
        .collect()
}

/// The rows that the files of `SPANS` hold, one line each: of `follow_span`, and of `follows`.
fn lines_of_spans() -> [Vec<String>; 2] {
    let key = |n: u8| format!("{n:02x}").repeat(32);
    let null = || "NULL".to_owned();
    let spans = SPANS.iter().map(|s| {
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}",
            s.followed.map_or_else(null, key),
            key(s.follower),
            s.from,
            s.to.map_or_else(null, |to| to.to_string()),
            key(s.list),
            day(OLD),
            s.known,
            day(CUT)
        )
    });
    let open = SPANS.iter().filter(|s| s.to.is_none());
    let follows = open.filter_map(|s| Some(format!("{}|{}", key(s.followed?), key(s.follower))));
    [sorted(spans.collect()), sorted(follows.collect())]
}

/// Every column of a file, one line a row: a missing value is `NULL`.
fn all_columns(folder: &Path, table: &str) -> Vec<String> {
    let columns = folder::GRAPH
        .iter()
        .find(|t| t.name == table)
        .unwrap()
        .parquet;
    let texts: Vec<String> = columns
        .iter()
        .map(|c| format!("coalesce(CAST({} AS VARCHAR), 'NULL')", c.name))
        .collect();
    let line = texts.join(" || '|' || ");
    rows(
        folder,
        &format!("SELECT {line} FROM read_parquet('{table}/*.parquet')"),
    )
}

// Property (`export::edge_tables`): DuckDB reads the four tables of the graph with no join: every span and every list of
// the follow history, the current follows, the keys of the newest converged run with its counts, and each run up to the
// cut; keys as 64 lower-case hex, no mute and no older state of a row. JSONL has them whole. A folder with a filter has
// none of them, and its plan says their size and the flag that adds them, whole, with the line for the next folder. A
// folder of an installation with no seeds has no rank, and one with no list whose follows are known has no graph at all.
// Source of truth: the rows of the fixture, written out here, and `system.parts`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edge_tables() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    let bare = export(&db, command(&dir.join("bare")))
        .await
        .unwrap()
        .0
        .unwrap();
    assert_eq!(graph_of(&bare), []);
    assert!(
        !std::fs::read_to_string(dir.join("bare/SCHEMA.md"))
            .unwrap()
            .contains("follow")
    );

    fixture::put_graph(&db, &SPANS, CUT).await;
    fixture::ranking(40, OLD).write(&db).await;
    fixture::ranking(41, CUT).write(&db).await;
    let stopped = fixture::ranking(42, CUT);
    bigbrotr_store::testkit::ranking::Ranking {
        converged: false,
        ..stopped
    }
    .write(&db)
    .await;
    fixture::ranking(43, TODAY).write(&db).await;
    let four = vec![
        ("follow_span", 11, 1),
        ("follows", 2, 1),
        ("rank", 3, 1),
        ("rank_runs", 3, 1),
    ];
    let (manifest, said) = export(&db, command(&dir.join("all"))).await.unwrap();
    assert_eq!(graph_of(&manifest.unwrap()), four);
    // The plan has the rows of the table, those of an older state too.
    for (most, (table, rows, _)) in [22, 22, 3, 3].iter().zip(&four) {
        assert!(said.contains(&format!("{most} {table}\n")), "{said}");
        assert!(said.contains(&format!("{rows} rows · 1 file\n")), "{said}");
    }
    valid(&dir.join("all"));
    sums_hold(&dir.join("all"));
    let few = |name: &str, graph: bool| ExportCmd {
        format: Form::Jsonl,
        kinds: vec![1],
        graph,
        ..command(&dir.join(name))
    };
    let (manifest, said) = export(&db, few("few", true)).await.unwrap();
    assert_eq!(graph_of(&manifest.unwrap()), four);
    let flat = |said: &str| said.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(!said.contains("without the follow graph"), "{said}");
    assert!(
        flat(&said).ends_with("--kinds 1 --format jsonl --graph"),
        "{said}"
    );
    let sql = "SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = currentDatabase() \
               AND table IN ('list_span', 'rank', 'rank_runs')";
    let on_disk: u64 = db.clickhouse().query(sql).fetch_one().await.unwrap();
    for month in [None, Some("2026-11")] {
        let cmd = ExportCmd {
            month: month.map(str::to_owned),
            kinds: month.map_or(vec![1], |_| Vec::new()),
            dry_run: true,
            ..command(&dir.join("plan"))
        };
        let Done::Plan(plan) = fixture::run(&db, cmd).await.unwrap().0 else {
            panic!("a plan writes no folder")
        };
        let left_out = plan.without_graph_bytes.unwrap();
        assert!(
            (1..=2 * on_disk).contains(&left_out),
            "{left_out}, {on_disk}"
        );
    }
    let (manifest, said) = export(&db, few("lone", false)).await.unwrap();
    assert_eq!(graph_of(&manifest.unwrap()), []);
    assert!(!dir.join("lone/follows").exists() && !dir.join("lone/follow_span").exists());
    let said = flat(&said);
    assert!(
        said.contains("without the follow graph and the ranking of the whole installation, about")
            && said.contains(": --graph adds them")
            && said.ends_with("--kinds 1 --format jsonl"),
        "{said}"
    );

    let seedless = Installation {
        ranks: false,
        ..observatory()
    };
    let none = export_of(&db, command(&dir.join("seedless")), &seedless)
        .await
        .unwrap()
        .0
        .unwrap();
    assert_eq!(graph_of(&none), four[..2]);
    let [spans, follows] = lines_of_spans();
    let [key_1, key_2, key_3] = ["01", "02", "03"].map(|n| n.repeat(32));
    for folder in [dir.join("all"), dir.join("few")] {
        assert_eq!(all_columns(&folder, "follow_span"), spans);
        assert_eq!(all_columns(&folder, "follows"), follows);
        let counts = "0|0|0|0|0|NULL|41";
        let expected = sorted(vec![
            format!("{key_3}|1|100|0.5|1|{counts}"),
            format!("{key_1}|2|0|0.25|1|{counts}"),
            format!("{key_2}|3|0|0.25|0|{counts}"),
        ]);
        assert_eq!(all_columns(&folder, "rank"), expected);
        let runs = "SELECT concat_ws('|', run, as_of, converged, nodes, edges, seeds[1], len(seeds), service_key IS NULL) \
                    FROM read_parquet('rank_runs/*.parquet')";
        let run = |n, at, converged| format!("{n}|{}|{converged}|3|2|{key_1}|1|true", day(at));
        let expected = [run(40, OLD, true), run(41, CUT, true), run(42, CUT, false)];
        assert_eq!(rows(&folder, runs), expected);
    }
    // the three questions of docs/guide/graph.md, as they are printed
    let page = crate::recipes::page("graph.md");
    let asked = |followed: &str, at: &str| {
        let sql = page["1"].replace("1793491200", at);
        let key = "74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742";
        fixture::duckdb(&dir.join("few"), &sql.replace(key, followed))
    };
    let first = format!("{key_1},100,200");
    let both = format!("{key_2},150,NULL");
    assert_eq!(asked(&key_3, "150"), [first, both.clone()]);
    assert_eq!(asked(&key_3, "200"), [both]);
    assert_eq!(asked(&"04".repeat(32), "150"), Vec::<String>::new());
    fixture::duckdb(&dir.join("few"), &page["2"]);
    let edges = std::fs::read_to_string(dir.join("few/edges.csv")).unwrap();
    assert_eq!(
        edges,
        format!("source,target\n{key_2},{key_1}\n{key_2},{key_3}\n")
    );
    assert_eq!(fixture::duckdb(&dir.join("few"), &page["3"]), ["0"]);
    assert_eq!(page.len(), 3);
}

// Property: a folder whose cut is not the day of the follow lists has no follows, says why, and has the rest; so has one
// whose follow lists are built again, and it names no other day; an export whose follow lists move on while
// it reads them stops and leaves no manifest. Source of truth: the state of the table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn follow_lists_of_another_day() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    fixture::put_graph(&db, &SPANS, TODAY).await;
    fixture::ranking(41, CUT).write(&db).await;
    let (manifest, said) = export(&db, command(&dir.join("ahead"))).await.unwrap();
    let manifest = manifest.unwrap();
    assert_eq!(manifest.cut.as_of, day(CUT));
    assert_eq!(graph_of(&manifest), [("rank", 3, 1), ("rank_runs", 1, 1)]);
    assert!(
        said.contains(&format!(
            "no follows: their table is of insert day {}",
            day(TODAY)
        )),
        "{said}"
    );

    exec(
        &db,
        &format!(
            "INSERT INTO derived_state VALUES ('list_span', {CUT}, 1, 1, NULL, [], [], 'rebuilding', now64(3))"
        ),
    )
    .await;
    let (manifest, said) = export(&db, command(&dir.join("rebuilt"))).await.unwrap();
    assert_eq!(graph_of(&manifest.unwrap()).len(), 2);
    assert!(
        said.contains("no follows: their table is not whole now")
            && !said.contains("not of the cut"),
        "{said}"
    );

    fixture::lists_at(&db, CUT, 2).await;
    let moves = fixture::lists_at(&db, TODAY, 2);
    let done = export_beside(&db, command(&dir.join("moved")), "follows", moves).await;
    let (code, text) = refusal(done);
    assert_eq!(code, 1);
    assert!(
        text.contains("follow lists were written while export read them"),
        "{text}"
    );
    assert!(!dir.join("moved/MANIFEST.json").exists());
}

// Property: a folder never has a ranking with no key: `rank` holds the keys of two runs, and when both are of later cuts,
// as while a statistics table holds the cut back, the folder has no ranking. Source of truth: the tables here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_whose_keys_are_gone() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    for (run, day) in [(40, OLD), (41, CUT), (42, TODAY), (43, TODAY)] {
        fixture::ranking(run, day).write(&db).await;
    }
    for run in [40, 41] {
        exec(&db, &format!("ALTER TABLE rank DROP PARTITION {run}")).await;
    }
    let (manifest, _) = export(&db, command(&dir.join("a"))).await.unwrap();
    assert_eq!(graph_of(&manifest.unwrap()), []);
}

// Property (`export::follow_span_split`): 2,500,000 spans fill files of 128 MiB before compression, 5 of them, in the
// order of the key and each with the SHA-256 that the manifest gives, and no file has a row of another one. Source of
// truth: a row weighs 235 bytes, and a file ends with the row that reaches a multiple of 128 MiB.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn follow_span_split() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    exec(
        &db,
        &format!(
            "INSERT INTO list_span SELECT 3, unhex(leftPad(hex(intDiv(number, 50)), 64, '0')), \
             unhex(leftPad(hex(number), 64, '0')), 100, unhex(leftPad(hex(number), 64, '0')), 18446744073709551615, \
             {OLD}, 1, {CUT}, 0 FROM numbers(2500000)"
        ),
    )
    .await;
    fixture::lists_at(&db, CUT, 1).await;
    let manifest = export(&db, command(&dir.join("a")))
        .await
        .unwrap()
        .0
        .unwrap();
    let table = &manifest.tables["follow_span"];
    assert_eq!((table.rows, table.files), (2_500_000, 5));
    let files = manifest
        .files
        .iter()
        .filter(|f| f.path.starts_with("follow_span/"));
    let files: Vec<(&str, u64)> = files.map(|f| (f.path.as_str(), f.rows.unwrap())).collect();
    let end = |file: u64| (file << 27).div_ceil(235).min(2_500_000);
    let rows_of = (1..=5).map(|file| end(file) - end(file - 1));
    let expected: Vec<(String, u64)> = (0..)
        .zip(rows_of)
        .map(|(n, r)| (format!("follow_span/part-{n:04}.parquet"), r))
        .collect();
    let expected: Vec<(&str, u64)> = expected
        .iter()
        .map(|(path, r)| (path.as_str(), *r))
        .collect();
    assert_eq!(files, expected);
    sums_hold(&dir.join("a"));
    let ends = duckdb(
        &dir.join("a"),
        "SELECT min(followed || follower), max(followed || follower), count(DISTINCT follower) \
         FROM read_parquet('follow_span/*.parquet', filename = true) GROUP BY filename ORDER BY filename",
    );
    let ends: Vec<Vec<&str>> = ends.iter().map(|line| line.split(',').collect()).collect();
    assert!(ends.windows(2).all(|two| two[0][1] < two[1][0]), "{ends:?}");
    let distinct: u64 = ends.iter().map(|end| end[2].parse::<u64>().unwrap()).sum();
    // the row 0 is that of a list itself: its key is 32 zero bytes, as those of the 49 after it
    assert_eq!(distinct, 2_500_000);
}

// Property (`export::after_rewrites_edge_tables`): an export with `--after` has the follow history and the follows in
// full, also the rows of the days before the base, and of the ranking the newest converged run alone. Source of truth:
// the rows of the fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_rewrites_edge_tables() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    fixture::put_graph(&db, &SPANS, CUT).await;
    fixture::ranking(41, CUT).write(&db).await;
    export(&db, command(&dir.join("base"))).await.unwrap();
    close_day(&db, TODAY).await;
    fixture::lists_at(&db, TODAY, 1).await;
    fixture::ranking(42, TODAY).write(&db).await;
    let after = ExportCmd {
        after: Some(dir.join("base/MANIFEST.json")),
        ..command(&dir.join("delta"))
    };
    let manifest = export(&db, after).await.unwrap().0.unwrap();
    assert_eq!(
        (manifest.cut.as_of.clone(), manifest.cut.after.clone()),
        (day(TODAY), Some(day(CUT)))
    );
    let four = [
        ("follow_span", 11, 1),
        ("follows", 2, 1),
        ("rank", 3, 1),
        ("rank_runs", 2, 1),
    ];
    assert_eq!(graph_of(&manifest), four);
    let delta = dir.join("delta");
    let [_, follows] = lines_of_spans();
    assert_eq!(all_columns(&delta, "follows"), follows);
    let same = |folder: &Path| {
        let sql = "SELECT concat_ws('|', followed, follower, t_from, t_to, list_id) FROM read_parquet('follow_span/*.parquet')";
        rows(folder, sql)
    };
    assert_eq!(same(&delta), same(&dir.join("base")));
    let run = "SELECT DISTINCT run FROM read_parquet('rank/*.parquet')";
    assert_eq!(rows(&delta, run), ["42"]);
}
