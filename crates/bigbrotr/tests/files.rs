//! `bigbrotr import` through the binary on the engines of compose.yaml (docs/spec/cli.md#import).
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use bigbrotr_core::clock;
use bigbrotr_core::{Event, Kind};
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_replay::{Handle, Rate};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use common::role::{
    Collect, DEADLINE, clickhouse_admin_url, live_open, postgres_url, replay, urls, wait_until,
};

/// The commands of an installation: its folder, and its file.
struct Installation {
    db: TempDb,
    folder: PathBuf,
}

impl Installation {
    async fn new() -> Installation {
        let db = TempDb::new().await;
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(db.name());
        fs::create_dir_all(&folder).unwrap();
        let file =
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"8GB\"\n";
        fs::write(folder.join("bigbrotr.toml"), file).unwrap();
        Installation { db, folder }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
        command
            .args(["-c", "bigbrotr.toml", "--json"])
            .args(args)
            .current_dir(&self.folder)
            .env("BIGBROTR_SEEDS", common::seeds(3_000_000))
            .env("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(&self.db))
            .env("BIGBROTR_POSTGRES_URL", postgres_url(&self.db));
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// The document that the command prints, and its exit code.
    fn doc(&self, args: &[&str]) -> (Value, Option<i32>) {
        let out = self.run(args);
        let said = String::from_utf8_lossy(&out.stderr);
        let doc = serde_json::from_slice(&out.stdout);
        (
            doc.unwrap_or_else(|e| panic!("{e}: {said}")),
            out.status.code(),
        )
    }

    /// A packed file of `lines`, each with so many spaces that few of them fill a block.
    fn file(&self, name: &str, lines: &[String], spaces: usize) {
        let file = File::create(self.folder.join(name)).unwrap();
        let mut file = zstd::Encoder::new(file, 1).unwrap().auto_finish();
        for line in lines {
            writeln!(file, "{line}{}", " ".repeat(spaces)).unwrap();
        }
    }

    /// The copies, in the order of their rows.
    async fn copies(&self) -> Vec<Copied> {
        let mut rows: Vec<Copied> = self
            .db
            .clickhouse()
            .query(COPIES)
            .fetch_all()
            .await
            .unwrap();
        rows.sort();
        rows
    }

    async fn count(&self, sql: &str) -> u64 {
        self.db.clickhouse().query(sql).fetch_one().await.unwrap()
    }
}

/// A row of `copy_changes`: the id, the relay, the change, when it was noticed, and the import.
type Copied = (String, String, u16, i64, u16);

const COPIES: &str = "SELECT lower(hex(c.id)), r.url, c.change_number, toUnixTimestamp64Milli(c.noticed_at), c.import_id \
     FROM (SELECT id, relay_url_id, change_number, noticed_at, import_id FROM copy_changes FINAL) AS c \
     JOIN (SELECT DISTINCT id, url FROM relay_urls) AS r ON r.id = c.relay_url_id";

fn note(n: u64) -> Event {
    let tags = vec![vec!["t".to_owned(), "ferry".to_owned()]];
    signed(
        &keys()[0],
        1_700_000_000 + n * 86_400,
        Kind(1),
        tags,
        format!("note {n}"),
    )
}

/// The line of `e` with `relays` beside its fields.
fn line(e: &Event, relays: &Value) -> String {
    let mut line: Value = serde_json::from_slice(&e.to_json()).unwrap();
    line["relays"] = relays.clone();
    line.to_string()
}

async fn wait_for(mut run: Child, mut until: impl AsyncFnMut() -> bool) -> Child {
    let began = Instant::now();
    while !until().await {
        assert!(began.elapsed() < DEADLINE, "nothing came");
        assert!(
            run.try_wait().unwrap().is_none(),
            "it ended before the kill"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    run
}

// Property: an import that is killed three times in the middle and goes on leaves the same record as one that was not:
// each right event once, with a copy on the relay of the import and one on each relay that its line names, at the times
// that the line says, all under the number of the import; and each wrong line once in the file of the refused ones.
// Read once more it adds nothing. An event that another import had brought counts as known, and has the copies of both.
// Source of truth: the lines that this test writes, each of 1 MB, so a block has 64 of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_killed_import_goes_on() {
    let here = Installation::new().await;
    let events: Vec<Event> = (0..600).map(note).collect();
    let (near, far, secret) = (
        "wss://near.example.com",
        "wss://far.example.com",
        "wss://far.example.com/titan-whiskey-lima",
    );
    let (first, last) = (1_750_000_000_000_i64, 1_760_000_000_000_i64);
    let relays = json!([
        {"url": near, "first_seen_ms": first, "last_seen_ms": last},
        {"url": format!("{far}/"), "first_seen_ms": first},
        {"url": secret, "first_seen_ms": first},
        // No address, a last time before the first, and a time to come.
        {"url": "wss://far.example.com/\u{2026}", "first_seen_ms": first},
        {"url": near, "first_seen_ms": last, "last_seen_ms": first},
        {"url": near, "first_seen_ms": 4_000_000_000_000_i64},
    ]);
    let mut lines: Vec<String> = events.iter().map(|e| line(e, &relays)).collect();
    let changed = line(&events[1], &relays).replace("note 1", "note 2");
    let forged = line(
        &Event {
            sig: events[3].sig,
            ..events[2].clone()
        },
        &relays,
    );
    for (at, wrong) in [(590, changed), (300, forged), (70, "{no event".to_owned())] {
        lines.insert(at, wrong);
    }
    lines.push(lines[0].clone());
    here.file("large.jsonl.zst", &lines, 1 << 20);
    here.file("few.jsonl", &lines[..2], 0);
    let (few, code) = here.doc(&["import", "few.jsonl"]);
    assert_eq!(
        (&few["new"], &few["import_id"], code),
        (&json!(2), &json!(1), Some(0)),
        "{few}"
    );

    let written = "SELECT count() FROM copy_changes WHERE import_id = 2";
    for _ in 0..3 {
        let run = here
            .command(&["import", "large.jsonl.zst"])
            .stderr(Stdio::null())
            .stdout(Stdio::null())
            .spawn();
        let before = here.count(written).await;
        let mut run = wait_for(run.unwrap(), async || here.count(written).await > before).await;
        run.kill().unwrap();
        run.wait().unwrap();
    }
    let (doc, code) = here.doc(&["import", "large.jsonl.zst"]);
    let refused = json!({"bad_id": 1, "bad_json": 1, "bad_sig": 1});
    assert_eq!((&doc["refused"], code), (&refused, Some(3)), "{doc}");
    let counts =
        ["lines", "new", "known", "on_relays", "no_relay"].map(|key| doc[key].as_u64().unwrap());
    assert_eq!(counts, [604, 598, 3, 601 * 3, 601 * 3], "{doc}");

    let mut want: Vec<Copied> = Vec::new();
    let now = here.copies().await;
    let of = |import: u16, name: &str, events: &[Event], want: &mut Vec<Copied>| {
        for e in events {
            let id = hex::encode(e.id.0);
            for (url, change, ms) in [
                (near, 0, first),
                (near, 2, last),
                (far, 0, first),
                (secret, 0, first),
            ] {
                want.push((id.clone(), url.to_owned(), change, ms, import));
            }
            // The one time that is ours: when the import says it.
            let own = now
                .iter()
                .find(|row| row.0 == id && row.1 == format!("import:{name}"));
            want.push((id, format!("import:{name}"), 0, own.unwrap().3, import));
        }
    };
    of(1, "few", &events[..2], &mut want);
    of(2, "large", &events, &mut want);
    want.sort();
    assert_eq!(now, want);
    assert_eq!(here.count("SELECT count() FROM events FINAL").await, 600);

    let rejects = fs::read_to_string(here.folder.join("rejects/2.jsonl")).unwrap();
    let rejects: Vec<Value> = rejects
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let rejects: Vec<_> = rejects
        .iter()
        .map(|r| (r["line"].as_u64().unwrap(), r["reason"].as_str().unwrap()))
        .collect();
    assert_eq!(
        rejects,
        [(71, "bad_json"), (302, "bad_sig"), (593, "bad_id")]
    );

    let (again, _) = here.doc(&["import", "large.jsonl.zst"]);
    assert_eq!(
        (&again["files_read"], &again["new"]),
        (&json!(0), &json!(598)),
        "{again}"
    );
    let (again, _) = here.doc(&["import", "large.jsonl.zst", "--again"]);
    assert_eq!(
        (&again["new"], &again["known"]),
        (&json!(0), &json!(601)),
        "{again}"
    );
    assert_eq!(here.copies().await, want);
}

// Property: lines come from standard input, packed or not, under a name that the person gives; files that come later
// under one name are the same import, and a file that it has read is not read again. What cannot be read, or has no name,
// is refused before the engines.
#[tokio::test]
async fn names_and_files() {
    let here = Installation::new().await;
    let lines: Vec<String> = (0..6)
        .map(|n| String::from_utf8(note(n).to_json()).unwrap())
        .collect();
    fs::create_dir_all(here.folder.join("Old Relay")).unwrap();
    here.file("Old Relay/b.jsonl.zst", &lines[..2], 0);
    fs::write(here.folder.join("Old Relay/a.ndjson"), &lines[2]).unwrap();
    fs::write(
        here.folder.join("Old Relay/notes.txt"),
        "no lines of events",
    )
    .unwrap();
    let read = |doc: &Value| {
        ["import_id", "files", "files_read", "new", "known"].map(|key| doc[key].as_u64().unwrap())
    };
    let (doc, code) = here.doc(&["import", "Old Relay"]);
    assert_eq!(
        (&doc["name"], read(&doc), code),
        (&json!("old-relay"), [1, 2, 2, 3, 0], Some(0))
    );
    here.file("Old Relay/c.jsonl", &lines[1..5], 0);
    let (doc, _) = here.doc(&["import", "Old Relay"]);
    assert_eq!(read(&doc), [1, 3, 1, 5, 2]);
    // The screen counts what came in once, also after a second reading of it all.
    for args in [
        &["import", "Old Relay"][..],
        &["import", "Old Relay", "--again"],
    ] {
        here.doc(args);
        let (status, _) = here.doc(&["status"]);
        let last = &status["imported"];
        let of = (
            &last["source"],
            &last["events"],
            &last["ok"],
            &status["stored"],
        );
        assert_eq!(
            of,
            (
                &json!("jsonl:old-relay"),
                &json!(5),
                &json!(true),
                &json!(5)
            )
        );
        assert!(last["ended_ms"].is_i64(), "{status}");
    }

    let piped = |args: &[&str]| {
        let file = File::open(here.folder.join("Old Relay/b.jsonl.zst")).unwrap();
        here.command(args).stdin(file).output().unwrap()
    };
    let out = piped(&["import", "-", "--name", "piped"]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((&doc["name"], &doc["known"]), (&json!("piped"), &json!(2)));
    let own =
        "SELECT count() FROM relay_urls FINAL WHERE url IN ('import:old-relay', 'import:piped')";
    assert_eq!(here.count(own).await, 2);

    for (args, said) in [
        (&["import", "-"][..], "this import has no name"),
        (
            &["import", "Old Relay", "--name", "../up"],
            "cannot name an import",
        ),
        (&["import", "missing.jsonl"], "cannot read missing.jsonl"),
        (&["import", "rejects"], "cannot read rejects"),
    ] {
        let out = piped(args);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {doc}");
        assert!(
            doc["title"].as_str().unwrap().contains(said),
            "{args:?}: {doc}"
        );
    }
}

/// Publishes `event(n)` for each `n`, `per_s` a second, on two of the three relays of `net`, until `until` ends. Gives the
/// copies: the event and the relay.
async fn publish(
    net: &Handle,
    per_s: u32,
    event: impl Fn(u64) -> Event,
    until: impl Future<Output = ()>,
) -> Vec<(Event, usize)> {
    let mut sent = Vec::new();
    let mut ticks = tokio::time::interval(Duration::from_secs(1) / per_s);
    let mut until = std::pin::pin!(until);
    for n in 0.. {
        tokio::select! {
            () = &mut until => break,
            _ = ticks.tick() => {}
        }
        let event = event(n);
        let first = usize::try_from(n % 3).unwrap();
        for relay in [first, (first + 1) % 3] {
            net.publish(relay, event.clone());
            sent.push((event.clone(), relay));
        }
    }
    sent
}

// Property: collecting goes on whole beside an import. Each event that three relays send while the import runs is in the
// record, with its copy on each of the relays that sent it, under no import; also an event that the file holds too, which
// then has the copies of both and is one event. Source of truth: what the made relays sent, and the file of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn collecting_goes_on_beside_an_import() {
    let here = Installation::new().await;
    let fresh = |n: u64| {
        let now = u64::try_from(clock::now_ms() / 1_000).unwrap();
        signed(&keys()[1], now, Kind(1), Vec::new(), format!("fresh {n}"))
    };
    // A live reading asks for what is new: the events that both have are of now.
    let both: Vec<Event> = (1_000_000..1_000_100).map(fresh).collect();
    let in_file: Vec<Event> = (0..200).map(note).chain(both.iter().cloned()).collect();
    let none = json!([]);
    let lines: Vec<String> = in_file.iter().map(|e| line(e, &none)).collect();
    here.file("large.jsonl.zst", &lines, 1 << 20);

    let net = replay(3, Vec::new(), Rate::off()).await;
    let relays = urls(&net);
    let c = Collect::start(&here.db, &relays);
    live_open(&here.db, &c, 3).await;
    let mixed = |n: u64| {
        let of_both = usize::try_from(n / 2).unwrap();
        both.get(of_both)
            .filter(|_| n % 2 == 0)
            .cloned()
            .unwrap_or_else(|| fresh(n))
    };
    let mut import = here
        .command(&["import", "large.jsonl.zst"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let ended = async {
        while import.try_wait().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let sent = publish(&net, 50, mixed, ended).await;
    let out = import.wait_with_output().unwrap();
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();

    let sql = "SELECT DISTINCT lower(hex(id)), url FROM copy_changes AS c \
         JOIN (SELECT DISTINCT id AS relay_url_id, url FROM relay_urls) AS r USING (relay_url_id) \
         WHERE import_id = 0 AND change_number = 0";
    let mut want: Vec<(String, String)> = (sent.iter())
        .map(|(event, relay)| (hex::encode(event.id.0), relays[*relay].clone()))
        .collect();
    want.sort();
    want.dedup();
    let copies = async || -> Vec<(String, String)> {
        here.db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    wait_until("each copy that a relay sent", &c, || async {
        copies().await.len() >= want.len()
    })
    .await;
    let copies = copies().await;
    let mut got: Vec<(String, String)> = copies
        .iter()
        .map(|c| (c.0.clone(), c.1.trim_end_matches('/').to_owned()))
        .collect();
    got.sort();
    assert!(got == want, "{} copies, {} sent", got.len(), want.len());
    assert_eq!(doc["lines"], 300, "{doc}");
    // What both had is one event, with the copies of both.
    let sent: HashSet<[u8; 32]> = sent.iter().map(|(event, _)| event.id.0).collect();
    let twice = both.iter().filter(|e| sent.contains(&e.id.0)).count();
    assert!(twice > 0);
    let all = u64::try_from(sent.len() + 300 - twice).unwrap();
    assert_eq!(here.count("SELECT count() FROM events FINAL").await, all);
    let of_import = "SELECT count() FROM copy_changes FINAL WHERE import_id = 1";
    assert_eq!(here.count(of_import).await, 300);
    assert!(c.term().await.0.success());
}
