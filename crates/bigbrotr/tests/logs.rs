//! The log of `bigbrotr collect` as a process (docs/spec/code.md#logs, docs/spec/security.md#logs, docs/spec/cli.md#output):
//! JSON lines on stderr off a terminal, text on one, nothing on stdout, and no byte that a relay sent. The relays are
//! replay relays on loopback.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bigbrotr_core::{Event, Kind};
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_replay::{At, Rate};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

mod common;

use common::role::{
    Collect, DEADLINE, count, env, live_open, recent, replay, replay_at, urls, wait_until,
};

/// A marker no log line holds by chance: 16 random hex digits after a prefix.
fn marker(prefix: &str) -> String {
    format!("{prefix}{:016x}", RandomState::new().hash_one(prefix))
}

/// The forms in which a log line could hold `text`: as it is, JSON-escaped, and hex-encoded (both cases).
fn forms(text: &str) -> [String; 4] {
    let json = serde_json::to_string(text).unwrap();
    let hex = hex::encode(text.as_bytes());
    let json = json[1..json.len() - 1].to_owned();
    [text.to_owned(), json, hex.to_uppercase(), hex]
}

/// The lines of a JSON log, each parsed; a line that does not parse, or that does not begin with the time, the level and
/// the message, fails the test.
fn json_lines(log: &str) -> Vec<Value> {
    log.lines()
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"));
            let first = ["ts", "level", "msg"].map(|key| format!("\"{key}\":{}", v[key]));
            assert!(l.starts_with(&format!("{{{},", first.join(","))), "{l}");
            v
        })
        .collect()
}

/// The message of the line of an acknowledged epoch.
const ACKNOWLEDGED: &str = "epoch acknowledged";

/// The epochs of the lines of an acknowledgement, in order.
fn acknowledged(lines: &[Value]) -> Vec<u64> {
    let lines = lines.iter().filter(|l| l["msg"] == ACKNOWLEDGED);
    let mut ids: Vec<u64> = lines.map(|l| l["epoch.id"].as_u64().unwrap()).collect();
    ids.sort_unstable();
    ids
}

/// The epoch numbers of the `batch` rows of both lanes of collect.
async fn collect_epochs(db: &TempDb) -> Vec<u64> {
    let sql = "SELECT epoch FROM batch WHERE writer IN ('live', 'bulk') ORDER BY epoch";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    let ids = rows.iter().map(|r| r.get::<_, i64>(0));
    ids.map(|id| u64::try_from(id).unwrap()).collect()
}

// Property: two relays give a thousand events, some of them forged, a notice, a document and a refusal, then one goes away.
// The log of it, as loud as it goes, holds nothing that they sent and nothing of their paths; it has a line for each state
// and none for each event; what one relay did is at `debug`, and the lines at `info` count it as the record does; stdout
// stays empty. Source of truth: the markers that are made here, the rows of the record, docs/spec/code.md#logs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logs_hold_no_relay_bytes() {
    const EVENTS: usize = 1_000;
    let [path, word, tag, notice, closed, name] =
        ["path", "word", "tag", "notice", "closed", "name"].map(marker);
    // The word is searched alone too: `{:?}` writes ESC and U+2028 in a form of its own.
    let content = format!("{word}\"\\\u{1b}[31m\u{2028}");
    let marked = recent(EVENTS).into_iter().enumerate().map(|(n, e)| {
        // some of them share a second: the number makes each one its own
        let tags = vec![vec!["t".to_owned(), tag.clone(), n.to_string()]];
        signed(&keys()[0], e.created_at, Kind(1), tags, content.clone())
    });
    let marked: Vec<Event> = marked.collect();
    let (past, new) = marked.split_at(EVENTS / 2);

    let db = TempDb::new().await;
    let paths = (0..2).map(|i| (At::Exact(format!("/{path}{i}")), i));
    let net = replay_at(2, past.to_vec(), Rate::off(), vec![paths.collect()]).await;
    (0..2).for_each(|relay| net.set_nip11(relay, Some(json!({"name": name}))));
    let stdout = stdout_file(&db);
    let out = std::fs::File::create(&stdout).unwrap();
    let c = Collect::spawn(&env(&db, &urls(&net)), &["-vv"], Stdio::from(out));
    live_open(&db, &c, 2).await;
    for relay in 0..2 {
        // Fewer than the bad events in a row that end a reading.
        for e in &new[..5] {
            let mut forged = e.clone();
            forged.content.push('!');
            forged.id = forged.computed_id();
            net.publish(relay, forged);
        }
        net.notice(relay, &notice);
        new.iter().for_each(|e| net.publish(relay, e.clone()));
    }
    wait_until("all that the relays gave is in the record", &c, || async {
        let copies = "SELECT uniqExact(id, relay_url_id) FROM copy_changes";
        let documents = "SELECT uniqExact(relay_url_id) FROM relay_facts WHERE name = 'document'";
        count(&db, copies).await == 2_000 && count(&db, documents).await == 2
    })
    .await;
    net.closed(0, &format!("error: {closed}"));
    net.kill(1).await;
    wait_until("both live readings ended", &c, || async {
        c.count("live reading ended") >= 2
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(std::fs::read(&stdout).unwrap(), b"");

    for (k, marker) in [path, word, content, tag, notice, closed, name]
        .iter()
        .enumerate()
    {
        let forms = forms(marker);
        let has = |l: &str| forms.iter().any(|form| l.contains(form));
        // Their numbers only: what the test says holds no byte of a relay either.
        let lines = (1..).zip(log.lines()).filter(|(_, l)| has(l));
        let lines: Vec<usize> = lines.map(|(n, _)| n).collect();
        assert!(lines.is_empty(), "marker {k} in the lines {lines:?}");
    }

    let lines = json_lines(&log);
    assert!(lines.len() < EVENTS / 4, "{} lines:\n{log}", lines.len());
    let (quiet, loud): (Vec<&Value>, Vec<&Value>) = lines
        .iter()
        .partition(|l| l["level"] == "debug" || l["level"] == "trace");
    assert!(quiet.iter().any(|l| l["relay_id"].is_u64()), "{log}");
    for l in &loud {
        assert!(l["relay_id"].is_null() && l["msg"] != ACKNOWLEDGED, "{l}");
    }
    assert_eq!(acknowledged(&lines), collect_epochs(&db).await, "{log}");

    let mut told = BTreeMap::<String, u64>::new();
    for l in loud.iter().filter(|l| l["whole"].is_u64()) {
        *told.entry(String::new()).or_default() += l["whole"].as_u64().unwrap();
        let short = l["short"].as_str().unwrap();
        for part in short.split(", ").filter(|part| *part != "none") {
            let (reason, n) = part.rsplit_once(' ').unwrap();
            *told.entry(reason.to_owned()).or_default() += n.parse::<u64>().unwrap();
        }
    }
    let rows = "SELECT toString(reason), count() FROM readings FINAL WHERE outcome != 'open' GROUP BY reason";
    let rows = db.clickhouse().query(rows).fetch_all::<(String, u64)>();
    assert_eq!(told, rows.await.unwrap().into_iter().collect(), "{log}");
}

// Property: across a SIGKILL and a restart of collect, each line of an acknowledged epoch of either run names a
// `batch` row of collect, and no epoch has two: an epoch whose transaction ended before the kill is never
// acknowledged again by the next process, whether its line was written or not.
// Source of truth: the `batch` rows of writer `collect`, read by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn epoch_line_once_across_a_kill() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let first = Collect::start_with(&db, &urls(&net), &["-v"], Stdio::null());
    live_open(&db, &first, 1).await;
    for e in recent(50) {
        net.publish(0, e);
    }
    wait_until(
        "the first collect acknowledges an epoch",
        &first,
        || async { first.count(ACKNOWLEDGED) >= 1 },
    )
    .await;
    // The lines read before the kill: a line written after this read is missing, never doubled.
    let before = first.log();
    first.kill();
    // The next writer numbers its epochs after the last `batch` row: it starts once no transaction of the killed
    // process can still commit one.
    let killed = Instant::now();
    while pg_others(&db).await > 0 {
        assert!(
            killed.elapsed() < DEADLINE,
            "the killed process's connections stay"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let second = Collect::start_with(&db, &urls(&net), &["-v"], Stdio::null());
    wait_until(
        "the second collect acknowledges an epoch",
        &second,
        || async { second.count(ACKNOWLEDGED) >= 1 },
    )
    .await;
    let (status, after) = second.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{after}");

    let epochs = collect_epochs(&db).await;
    let (one, two) = (
        acknowledged(&json_lines(&before)),
        acknowledged(&json_lines(&after)),
    );
    assert!(!one.is_empty() && !two.is_empty(), "{one:?} {two:?}");
    let mut all = [one, two].concat();
    let lines = all.len();
    all.sort_unstable();
    all.dedup();
    assert_eq!(
        all.len(),
        lines,
        "an epoch acknowledged twice: {before}\n{after}"
    );
    assert!(
        all.iter().all(|id| epochs.contains(id)),
        "{all:?} {epochs:?}"
    );
}

/// The PostgreSQL connections to the database of `db` but the test's own.
async fn pg_others(db: &TempDb) -> i64 {
    db.postgres()
        .query_one(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

fn stdout_file(db: &TempDb) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("logs");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(format!("{}.stdout", db.name()))
}

// Property: with stderr on a pseudo-terminal, collect writes the one line that says what it is, then text log lines, none
// of them JSON, and nothing on stdout. Source of truth: docs/spec/cli.md#output (terminal: compact text logs; roles:
// nothing on stdout) and #command-tree (the line of a role); the pseudo-terminal of util-linux `script`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_is_compact() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let stdout = stdout_file(&db);
    let pid_file = stdout.with_extension("pid");
    // The shell writes its pid, then becomes collect: stderr stays the terminal of `script`, stdout goes to a file.
    let line = format!(
        "echo $$ > '{}'; exec '{}' collect > '{}'",
        pid_file.display(),
        env!("CARGO_BIN_EXE_bigbrotr"),
        stdout.display()
    );
    let mut child = Command::new("script")
        .args(["-qfec", &line, "/dev/null"])
        .envs(env(&db, &urls(&net)))
        .env_remove("NO_COLOR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let text = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&text);
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let reader = std::thread::spawn(move || {
        for l in lines.map_while(Result::ok) {
            sink.lock().unwrap().push(l);
        }
    });

    let first = Instant::now();
    while !text
        .lock()
        .unwrap()
        .iter()
        .any(|l| l.contains("collect starts"))
    {
        assert!(
            child.try_wait().unwrap().is_none(),
            "{:?}",
            text.lock().unwrap()
        );
        assert!(first.elapsed() < DEADLINE, "{:?}", text.lock().unwrap());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    let sent = Command::new("kill")
        .args(["-TERM", pid.trim()])
        .status()
        .unwrap();
    assert!(sent.success());
    let first = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(first.elapsed() < DEADLINE, "no exit after SIGTERM");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    reader.join().unwrap();
    let text = text.lock().unwrap();
    assert_eq!(status.code(), Some(0), "{text:?}");
    assert_eq!(std::fs::read(&stdout).unwrap(), b"");
    let lines: Vec<&str> = text
        .iter()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty())
        .collect();
    let (role, lines) = lines.split_first().unwrap();
    assert_eq!(
        *role,
        "this runs the collect role until Ctrl-C; in an installation Compose runs it"
    );
    assert!(lines.len() >= 2, "start and stop lines: {lines:?}");
    for l in lines {
        assert!(
            serde_json::from_str::<Value>(l).is_err(),
            "a JSON line on a terminal: {l}"
        );
        assert!(
            l.contains("INFO") || l.contains("WARN"),
            "not a log line: {l}"
        );
    }
}
