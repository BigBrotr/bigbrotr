//! The logs of `bigbrotr collect` as a process (docs/spec/code.md#logs, docs/spec/security.md#logs,
//! docs/spec/cli.md#output): JSON lines on stderr off a terminal, text on one, nothing on stdout, and no byte that a
//! relay sent. The relays are replay relays on loopback; the record is read with the SQL of this file.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bigbrotr_core::{Event, Kind};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_replay::{At, Rate};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

mod common;

use common::role::{
    CLEAN_STOP, Collect, count, env, epochs, live_open, replay, replay_at, urls, wait_until,
};

/// A marker no log line holds by chance: 16 random hex digits after a prefix.
fn marker(prefix: &str) -> String {
    format!("{prefix}{:016x}", RandomState::new().hash_one(prefix))
}

/// The forms in which a log line could hold `text`: as it is, JSON-escaped, and hex-encoded (both cases).
fn forms(text: &str) -> Vec<String> {
    let json = serde_json::to_string(text).unwrap();
    let hex = hex::encode(text.as_bytes());
    vec![
        text.to_owned(),
        json[1..json.len() - 1].to_owned(),
        hex.clone(),
        hex.to_uppercase(),
    ]
}

/// An event whose content and tags are `content` and `tags`, with the id of those bytes and the signature of another
/// event: the actor reads and parses all of it, and the signature check refuses it.
fn forged(base: &Event, content: &str, tags: Vec<Vec<String>>) -> Event {
    let mut e = base.clone();
    e.kind = Kind(1);
    e.content = content.to_owned();
    e.tags = tags;
    e.id = e.computed_id();
    e
}

/// The live sightings, one per (event, relay).
async fn live_copies(db: &TempDb) -> u64 {
    count(
        db,
        "SELECT count() FROM (SELECT DISTINCT id, relay FROM sightings WHERE method = 'live')",
    )
    .await
}

// Property: after a run in which the relays send markers in event content and tags, in their URL paths, in `NOTICE`
// and in `CLOSED`, no log line of collect at its most verbose level holds a marker, raw, JSON-escaped or hex-encoded.
// The valid events carry their own relay bytes: the text "synthetic event" of their content and the tag
// ["t","replay"], which reach the admission stage and the writer.
// Source of truth: docs/spec/code.md#logs and docs/spec/security.md#logs (no Nostr bytes in logs); the markers are
// made here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logs_hold_no_relay_bytes() {
    const RELAYS: usize = 2;
    const RELAYS_U64: u64 = 2;
    let path = marker("path");
    // The bare marker is searched too: Debug formatting rewrites ESC and U+2028 as `\u{..}` escapes, so no form of the
    // whole string matches a `?`-formatted content.
    let content_bare = marker("content");
    let content = format!("{content_bare}\"\\\u{1b}[31m\u{2028}");
    let tag = marker("tag");
    let notice = marker("notice");
    let closed = marker("closed");
    let db = TempDb::new().await;
    let ports = vec![
        (0..RELAYS)
            .map(|i| (At::Exact(format!("/{path}{i}")), i))
            .collect(),
    ];
    let net = replay_at(RELAYS, Vec::new(), Rate::off(), ports).await;
    let relay_urls = urls(&net);
    assert!(
        relay_urls.iter().all(|u| u.contains(&path)),
        "{relay_urls:?}"
    );
    let c = Collect::start_with(&db, &relay_urls, &["-vv"], Stdio::null());
    live_open(&db, &c, RELAYS_U64).await;

    let valid = synthetic(100);
    // Under the 10 refused copies after which a session ends as a violation: the session goes on.
    let fakes: Vec<Event> = (0..5)
        .map(|i| {
            forged(
                &valid[i],
                &format!("{content}{i}"),
                vec![vec!["t".into(), tag.clone()], vec!["e".into(), tag.clone()]],
            )
        })
        .collect();
    for r in 0..RELAYS {
        for e in &fakes {
            net.publish(r, e.clone());
        }
        net.notice(r, &notice);
        for e in &valid {
            net.publish(r, e.clone());
        }
    }
    // One socket per relay carries its frames in order: once the valid copies are in the record, the forged ones and
    // the NOTICE were read before them.
    let want = u64::try_from(RELAYS * valid.len()).unwrap();
    wait_until("the valid copies are in the record", &c, || async {
        live_copies(&db).await >= want
    })
    .await;
    for r in 0..RELAYS {
        net.closed(r, &format!("error: {closed}"));
    }
    wait_until("each live session ended by CLOSED", &c, || async {
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE method = 'live' AND status != 'open'",
        )
        .await
            >= RELAYS_U64
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(
        log.lines().any(|l| l.contains("session end")),
        "the run logs at debug level: {log}"
    );

    let mut markers = vec![path, content_bare, content, tag, notice, closed];
    markers.extend(fakes.iter().map(|e| e.content.clone()));
    markers.extend(["synthetic event".into(), "[\"t\",\"replay\"]".into()]);
    for (k, m) in markers.iter().enumerate() {
        for form in forms(m) {
            // The lines by number only: the failure message holds no relay byte either.
            let hit: Vec<usize> = (1..)
                .zip(log.lines())
                .filter(|(_, l)| l.contains(&form))
                .map(|(n, _)| n)
                .collect();
            assert!(
                hit.is_empty(),
                "marker {k} (a form of {} bytes) in log lines {hit:?}",
                form.len()
            );
        }
    }
}

/// The lines of a JSON log, each parsed; a line that does not parse fails the test.
fn json_lines(log: &str) -> Vec<Value> {
    log.lines()
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"));
            for key in ["ts", "level", "msg"] {
                assert!(v[key].is_string(), "no {key}: {l}");
            }
            v
        })
        .collect()
}

// Property: off a terminal every stderr line of collect is a JSON object with `ts`, `level` and `msg`; a line in a
// session span carries `session.id` and `session.relay` as numbers and `session.method` as text; a line in an epoch
// span carries `epoch.id` as a number; nothing goes to stdout.
// Source of truth: docs/spec/code.md#logs (the spans), docs/spec/cli.md#output (roles: nothing on stdout, JSON log
// lines on stderr); the session ids and relay ids of the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roles_write_json_lines() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let out = std::fs::File::create(stdout_file(&db)).unwrap();
    let c = Collect::start_with(&db, &urls(&net), &["-v"], Stdio::from(out));
    live_open(&db, &c, 1).await;
    for e in synthetic(50) {
        net.publish(0, e);
    }
    wait_until("the copies are in the record", &c, || async {
        live_copies(&db).await >= 50
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(std::fs::read(stdout_file(&db)).unwrap(), b"");

    let lines = json_lines(&log);
    let relay: u64 = count(&db, "SELECT toUInt64(any(relay)) FROM sessions").await;
    let sessions: Vec<u64> = db
        .clickhouse()
        .query("SELECT DISTINCT id FROM sessions")
        .fetch_all()
        .await
        .unwrap();
    let in_session: Vec<&Value> = lines
        .iter()
        .filter(|l| l.get("session.id").is_some())
        .collect();
    assert!(in_session.len() >= 2, "session open and end: {log}");
    for l in in_session {
        assert!(sessions.contains(&l["session.id"].as_u64().unwrap()), "{l}");
        assert_eq!(l["session.relay"].as_u64(), Some(relay), "{l}");
        assert_eq!(l["session.method"], "live", "{l}");
    }
    for l in lines.iter().filter(|l| l.get("epoch.id").is_some()) {
        assert!(l["epoch.id"].is_u64(), "{l}");
    }
}

fn stdout_file(db: &TempDb) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("logs");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(format!("{}.stdout", db.name()))
}

// Property: with stderr on a pseudo-terminal, collect writes text lines, none of them JSON, and nothing on stdout.
// Source of truth: docs/spec/cli.md#output (terminal: compact text logs; roles: nothing on stdout); the pseudo-terminal
// of util-linux `script`.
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
        assert!(
            first.elapsed() < common::role::DEADLINE,
            "{:?}",
            text.lock().unwrap()
        );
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
        assert!(first.elapsed() < CLEAN_STOP, "no exit after SIGTERM");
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

// Property: 2,000 live events give no more log lines than the lines of their sessions (open and end), their epochs
// and the start and stop of the role: never one line per Nostr event.
// Source of truth: docs/spec/code.md#logs (an event is at most its id prefix, at debug level); the session and epoch
// counts of the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_line_per_status_event() {
    const EVENTS: usize = 2_000;
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = Collect::start_with(&db, &urls(&net), &["-v"], Stdio::null());
    live_open(&db, &c, 2).await;
    for (i, e) in synthetic(EVENTS).into_iter().enumerate() {
        net.publish(i % 2, e);
    }
    wait_until("the copies are in the record", &c, || async {
        live_copies(&db).await >= u64::try_from(EVENTS).unwrap()
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let lines = u64::try_from(json_lines(&log).len()).unwrap();
    let sessions: u64 = count(&db, "SELECT uniqExact(id) FROM sessions").await;
    let epochs = u64::try_from(epochs(&db).await).unwrap();
    // Per session: open, end, the socket close; per epoch: one line; the role: its start and stop.
    let bound = 3 * sessions + epochs + 2;
    assert!(
        lines <= bound,
        "{lines} lines for {EVENTS} events, {sessions} sessions, {epochs} epochs:\n{log}"
    );
}
