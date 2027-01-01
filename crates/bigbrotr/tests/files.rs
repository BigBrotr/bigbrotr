//! `bigbrotr import` and `bigbrotr export` through the binary on the engines of compose.yaml (docs/spec/cli.md#import,
//! #export).
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
#[path = "files/recipes.rs"]
mod recipes;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use bigbrotr_core::clock;
use bigbrotr_core::{Event, Kind};
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_replay::{At, Handle, Rate};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use common::role::{
    Collect, DEADLINE, clickhouse_admin_url, env, live_open, postgres_url, recent, replay,
    replay_at, urls, wait_until,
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
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[machine]\nmemory = \"8GB\"\n";
        fs::write(folder.join("bigbrotr.toml"), file).unwrap();
        Installation { db, folder }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.plain(args);
        command.arg("--json");
        command
    }

    fn plain(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
        command
            .args(["-c", "bigbrotr.toml"])
            .args(args)
            .current_dir(&self.folder)
            .env("BIGBROTR_SECRETS_DIR", "secrets")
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

    /// What `export` writes to standard output, in the order of the ids, and what it says beside it.
    fn lines(&self, args: &[&str]) -> (Vec<Value>, String) {
        let out = self.plain(&[&["export"], args].concat()).output().unwrap();
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{args:?}: {said}");
        let text = String::from_utf8(out.stdout).unwrap();
        let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
        (by_id(lines.collect()), said)
    }

    /// The rows of `from`, each as JSON.
    async fn rows(&self, from: &str) -> Vec<String> {
        let sql = format!("SELECT * FROM {from}");
        let mut answer = self
            .db
            .clickhouse()
            .query(&sql)
            .fetch_bytes("JSONEachRow")
            .unwrap();
        let text = String::from_utf8(answer.collect().await.unwrap().to_vec()).unwrap();
        let mut rows: Vec<String> = text.lines().map(str::to_owned).collect();
        rows.sort();
        rows
    }

    /// The rows of the Parquet files of the table `name` in the folder `of`, each as JSON.
    async fn parquet(&self, of: &str, name: &str) -> Vec<String> {
        let mut files = vec![self.folder.join(of).join(format!("{name}.parquet"))];
        if !files[0].exists() {
            let months = fs::read_dir(self.folder.join(of).join(name)).unwrap();
            files = months.map(|file| file.unwrap().path()).collect();
        }
        let ch = self.db.clickhouse();
        let table = format!("out_{name}");
        let sql =
            format!("CREATE TABLE {table} ENGINE = Memory AS SELECT * FROM bb_{name} LIMIT 0");
        ch.query(&sql).execute().await.unwrap();
        for file in files {
            let sql = format!("INSERT INTO {table} FORMAT Parquet");
            let mut insert = ch.insert_formatted_with(sql);
            insert.send(fs::read(file).unwrap().into()).await.unwrap();
            insert.end().await.unwrap();
        }
        self.rows(&table).await
    }
}

fn by_id(mut lines: Vec<Value>) -> Vec<Value> {
    lines.sort_by_key(|line| line["id"].as_str().unwrap().to_owned());
    lines
}

/// The lines that `events` are in an export.
fn lines_of<'a>(events: impl IntoIterator<Item = &'a Event>) -> Vec<Value> {
    let lines = events
        .into_iter()
        .map(|e| serde_json::from_slice(&e.to_json()).unwrap());
    by_id(lines.collect())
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
            .filter(|_| n.is_multiple_of(2))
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

/// The path of a relay that is a secret (docs/spec/data.md#url-rules, R11).
const SECRET: &str = "/0123456789abcdef0123456789abcdef";

// Property: an export is what the record says, and nothing more. Lines are the signed events as their authors wrote them,
// of the question alone; an event whose text was removed is in none, also by a tag that it once had, and is counted. The
// tables are those of `bb`, row by row. Nowhere stands the secret path of a relay or the address of a host of the user. The
// same command writes the months that changed, and deletes one that the record has no more. Another installation has the
// same events after it read the lines.
// Source of truth: what the made relays sent, the lines of a file, and the tables of `bb`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_export_is_the_record() {
    let here = Installation::new().await;
    let now = u64::try_from(clock::now_ms() / 1_000).unwrap();
    let tags = |value: &str| vec![vec!["t".to_owned(), value.to_owned()]];
    let odd = "a/b \\/ \"c\" \n\t\r\u{1}\u{8}\u{7f}\u{2028} \u{1f6a2}";
    let mut sent = recent(40);
    sent.push(signed(
        &keys()[2],
        now - 90,
        Kind(1),
        tags(odd),
        odd.to_owned(),
    ));
    let quoted = "it's \\ a? question";
    sent.push(signed(
        &keys()[2],
        now - 80,
        Kind(1),
        tags(quoted),
        String::new(),
    ));
    let net = replay_at(
        3,
        sent.clone(),
        Rate::off(),
        vec![vec![(At::Exact(SECRET.to_owned()), 0)]],
    );
    let net = net.await;
    let relays = urls(&net);
    assert!(relays[0].ends_with(SECRET), "{relays:?}");
    let env = env(&here.db, &relays);
    let file = env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap();
    let text = fs::read_to_string(&file.1).unwrap();
    fs::write(&file.1, text + "own_hosts = [\"r1.replay.test\"]\n").unwrap();
    let c = Collect::spawn(&env, &[], Stdio::null());
    let copies = "SELECT uniqExact(id, relay_url_id) FROM copy_changes";
    let all = 3 * u64::try_from(sent.len()).unwrap();
    wait_until("each copy, and a row of each relay", &c, || async {
        here.count(copies).await == all
            && here
                .count("SELECT uniqExact(relay_url_id) FROM relay_checks")
                .await
                == 3
    })
    .await;
    assert!(c.term().await.0.success());

    // What others say of two events of older months.
    let old = [
        note(0),
        signed(
            &keys()[3],
            1_530_000_000,
            Kind(1),
            Vec::new(),
            "old".to_owned(),
        ),
    ];
    let said = json!([{"url": "wss://near.example.com", "first_seen_ms": 1_750_000_000_000_i64}]);
    let lines: Vec<String> = old.iter().map(|e| line(e, &said)).collect();
    here.file("old.jsonl", &lines, 0);
    assert_eq!(here.doc(&["import", "old.jsonl"]).0["new"], 2);
    // The text of one was removed, and a relay wrote its own address.
    let removed = sent.iter().find(|e| !e.tags.is_empty()).unwrap().id;
    here.db.without_text(&removed).await;
    let sql = format!(
        "INSERT INTO relay_checks SELECT * REPLACE(now64(3) AS at, 'see r0.replay.test{SECRET}' AS text) \
         FROM relay_checks WHERE relay_url_id IN (SELECT id FROM relay_urls WHERE secret_path = 1) LIMIT 1"
    );
    here.db.clickhouse().query(&sql).execute().await.unwrap();
    let sql = format!(
        "INSERT INTO relay_facts SELECT DISTINCT id, 'document', now64(3), \
         '{{\"doc\":{{\"icon\":\"http://r0.replay.test{SECRET}/icon.png\"}}}}' FROM relay_urls WHERE secret_path = 1"
    );
    here.db.clickhouse().query(&sql).execute().await.unwrap();

    let kept = || sent.iter().chain(&old).filter(|e| e.id != removed);
    let (got, beside) = here.lines(&[]);
    assert_eq!(got, lines_of(kept()));
    assert!(beside.contains("1 event is not in it"), "{beside}");
    assert!(beside.contains("all that the record held at "), "{beside}");
    let (since, until) = (now - 30, now - 10);
    let asked = [since, until].map(|t| t.to_string());
    let author = hex::encode(keys()[2].x_only_public_key().0.to_byte_array());
    type Of<'a> = &'a dyn Fn(&&Event) -> bool;
    let tag = format!("t={quoted}");
    let questions: [(&[&str], Of); 7] = [
        (&["--tag", "t=replay"], &|e| e.tags == tags("replay")),
        (&["--tag", &tag], &|e| e.tags == tags(quoted)),
        (&["--kind", "0,1"], &|e| e.kind.0 < 2),
        (&["--since", &asked[0], "--until", &asked[1]], &|e| {
            (since..=until).contains(&e.created_at)
        }),
        (&["--author", &author], &|e| {
            hex::encode(e.pubkey.0) == author
        }),
        (&["--relay", &relays[0]], &|e| e.created_at > now - 1_000),
        (
            &["--relay", "wss://near.example.com", "--kind", "1"],
            &|e| e.created_at < now - 1_000,
        ),
    ];
    for (question, is_asked) in questions {
        let want = lines_of(kept().filter(is_asked));
        assert!(!want.is_empty(), "{question:?}");
        assert_eq!(here.lines(question).0, want, "{question:?}");
    }

    fs::create_dir(here.folder.join("secrets")).unwrap();
    let key = here.folder.join("secrets/identity_key");
    fs::write(&key, format!("{:064x}\n", 3)).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let began = clock::now_ms();
    let (first, code) = here.doc(&["export", "--to", "tables"]);
    let whole_to = first["whole_to_ms"].as_i64().unwrap();
    assert!((began..clock::now_ms()).contains(&whole_to), "{first}");
    assert_eq!(
        (code, &first["files_written"]),
        (Some(0), &first["files"]),
        "{first}"
    );
    let shown = |rows: Vec<String>| {
        let rows = rows.iter().map(|row| row.replace(SECRET, "/\u{2026}"));
        let mut rows: Vec<String> = rows.collect();
        rows.sort();
        rows
    };
    for name in [
        "events",
        "copy_changes",
        "readings",
        "relay_checks",
        "relay_facts",
        "relay_urls",
        "current_follows",
    ] {
        let want = here.rows(&format!("bb_{name}")).await;
        assert_eq!(here.parquet("tables", name).await, shown(want), "{name}");
    }
    here.doc(&["export", "--to", "asked", "--tag", &tag]);
    let of_tag = hex::encode(sent.last().unwrap().id.0);
    for name in ["events", "copy_changes"] {
        let drop = format!("DROP TABLE out_{name}");
        here.db.clickhouse().query(&drop).execute().await.unwrap();
        let mut want = here.rows(&format!("bb_{name}")).await;
        want.retain(|row| row.contains(&of_tag));
        assert_eq!(here.parquet("asked", name).await, shown(want), "{name}");
    }
    let of_checks = "SELECT count() FROM out_relay_checks WHERE ";
    for (of, want) in [
        ("url LIKE '%r1.replay.test%' AND ip IS NOT NULL", false),
        ("url LIKE '%r2.replay.test%' AND ip IS NOT NULL", true),
        ("text = 'see r0.replay.test/\u{2026}'", true),
    ] {
        assert_eq!(
            here.count(&format!("{of_checks}{of}")).await > 0,
            want,
            "{of}"
        );
    }
    let sums = fs::read_to_string(here.folder.join("tables/checksums.txt")).unwrap();
    assert!(sums.lines().count() > 10, "{sums}");
    for line in sums.lines() {
        let (sum, name) = line.split_once("  ").unwrap();
        let bytes = fs::read(here.folder.join("tables").join(name)).unwrap();
        assert_eq!(hex::encode(Sha256::digest(bytes)), sum, "{name}");
    }
    let signed = fs::read(here.folder.join("tables/checksums.signed.json")).unwrap();
    let event: Value = serde_json::from_slice(&signed).unwrap();
    assert_eq!(
        event["tags"][1],
        json!(["x", hex::encode(Sha256::digest(&sums))])
    );
    fs::write(here.folder.join("signed.jsonl"), &signed).unwrap();

    let (again, _) = here.doc(&["export", "--to", "tables"]);
    let months = ["events", "copy_changes", "readings", "relay_checks"].map(|name| {
        let files = fs::read_dir(here.folder.join("tables").join(name));
        u64::try_from(files.unwrap().count()).unwrap()
    });
    let anew = first["files"].as_u64().unwrap() - months.iter().sum::<u64>();
    assert_eq!(again["files_written"], anew, "{again}");
    for table in ["events", "copy_changes"] {
        let sql = format!("ALTER TABLE {table} DROP PARTITION 202311");
        here.db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let (less, _) = here.doc(&["export", "--to", "tables"]);
    assert_eq!(
        (&less["files_written"], &less["files_removed"]),
        (&json!(anew), &json!(2))
    );
    assert!(!here.folder.join("tables/events/2023-11.parquet").exists());

    let args = [
        "export",
        "--relay",
        &relays[0],
        "--jsonl",
        "--with-relays",
        "--to",
        "lines",
    ];
    let (doc, _) = here.doc(&args);
    assert_eq!(
        (&doc["events"], &doc["left_out"]),
        (&json!(sent.len() - 1), &json!(1))
    );
    for name in ["README.md", ".export.json"] {
        let text = fs::read_to_string(here.folder.join("lines").join(name)).unwrap();
        assert!(!text.contains(&SECRET[1..]), "{text}");
        assert!(!text.contains(env!("CARGO_TARGET_TMPDIR")), "{text}");
    }
    let there = Installation::new().await;
    let lines = here.folder.join("lines");
    let (doc, code) = there.doc(&["import", lines.to_str().unwrap()]);
    assert_eq!(
        (&doc["new"], code),
        (&json!(sent.len() - 1), Some(0)),
        "{doc}"
    );
    // The relay with the secret path has no address in the lines.
    assert_eq!(doc["no_relay"], json!(sent.len() - 1), "{doc}");
    let of_sent = sent.iter().filter(|e| e.id != removed);
    assert_eq!(there.lines(&[]).0, lines_of(of_sent));
    let first_seen = "SELECT lower(hex(c.id)), r.url, toUnixTimestamp64Milli(min(c.noticed_at)) FROM copy_changes AS c \
         JOIN (SELECT DISTINCT id, url FROM relay_urls) AS r ON r.id = c.relay_url_id \
         WHERE c.change_number = 0 AND r.url LIKE 'ws://%' AND lower(hex(c.id)) != ? AND r.url NOT LIKE ? GROUP BY ALL ORDER BY ALL";
    let mut seen = Vec::new();
    for of in [&here, &there] {
        let rows = of.db.clickhouse().query(first_seen);
        let rows = rows.bind(hex::encode(removed.0)).bind(format!("%{SECRET}"));
        let rows: Vec<(String, String, i64)> = rows.fetch_all().await.unwrap();
        seen.push(rows);
    }
    assert_eq!(seen[0].len(), 2 * (sent.len() - 1));
    assert_eq!(seen[0], seen[1]);
    // The signature of the checksums is an event as any other.
    let (doc, _) = there.doc(&["import", here.folder.join("signed.jsonl").to_str().unwrap()]);
    assert_eq!(doc["new"], 1, "{doc}");
}

// Property: what an export cannot do is refused before it writes anything, with words that say why.
#[tokio::test]
async fn an_export_is_refused() {
    let here = Installation::new().await;
    fs::create_dir(here.folder.join("other")).unwrap();
    fs::write(here.folder.join("other/mine.txt"), "mine").unwrap();
    for (args, said) in [
        (&["--limit", "3"][..], "unexpected argument"),
        (&["{\"kinds\":[1],\"limit\":3}"], "limit"),
        (
            &["--with-relays", "--to", "out"],
            "the tables have the relays",
        ),
        (&["--jsonl"], "--to"),
        (&["--json"], "--json has no place"),
        (&["--to", "other"], "this folder holds something else"),
        (
            &["--to", "out", "--table", "sheep"],
            "bb has no table sheep",
        ),
        (
            &["--to", "out", "--table", "rank", "--kind", "1"],
            "chooses no rows of rank",
        ),
    ] {
        let out = here.plain(&[&["export"], args].concat()).output().unwrap();
        let text = [out.stdout, out.stderr].concat();
        let text = String::from_utf8(text).unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {text}");
        assert!(text.contains(said), "{args:?}: {text}");
    }
    assert!(here.folder.join("other/mine.txt").exists());
}
