//! The logs of `bigbrotr collect` as a process (docs/spec/code.md#logs, docs/spec/security.md#logs,
//! docs/spec/cli.md#output): JSON lines on stderr off a terminal, text on one, nothing on stdout, and no byte that a
//! relay sent. The relays are replay relays on loopback; the record is read with the SQL of this file.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bigbrotr_core::{Event, Kind};
use bigbrotr_replay::{At, Rate};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

mod common;
#[path = "common/record.rs"]
mod record;

use common::role::{
    Collect, DEADLINE, count, env, epochs, live_open, recent, replay, replay_at, urls, wait_until,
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
    let db = TempDb::with_views().await;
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

    let valid = recent(100);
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

/// The lines of a JSON log, each parsed; a line that does not parse, or that does not begin with the time, the level and
/// the message, fails the test.
fn json_lines(log: &str) -> Vec<Value> {
    log.lines()
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"));
            let first = ["ts", "level", "msg"].map(|key| format!("\"{key}\":{}", v[key]));
            assert!(l.starts_with(&format!("{{{},", first.join(","))), "{l}");
            assert!(
                ["error", "warn", "info", "debug", "trace"].contains(&v["level"].as_str().unwrap()),
                "{l}"
            );
            v
        })
        .collect()
}

/// The message of the line of an acknowledged epoch.
const ACKNOWLEDGED: &str = "epoch acknowledged";

/// The message of the line that counts what the relays did.
const SESSIONS: &str = "sessions with relays in the last minute";

/// The epoch numbers of the `batch` rows of both lanes of collect.
async fn collect_epochs(db: &TempDb) -> Vec<u64> {
    db.postgres()
        .query(
            "SELECT epoch FROM batch WHERE writer IN ('live', 'bulk') ORDER BY epoch",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| u64::try_from(r.get::<_, i64>(0)).unwrap())
        .collect()
}

/// The check of the epoch lines of a run of collect at debug level whose `batch` rows of writer `collect` are
/// `epochs`: at least one line has `epoch.id`; each `epoch.id` is a number and the epoch of one of those rows; each
/// row has one line of its acknowledgement, whose other fields are numbers. `Err` names what fails.
fn check_epoch_lines(lines: &[Value], epochs: &[u64]) -> Result<(), String> {
    let in_epoch: Vec<&Value> = lines
        .iter()
        .filter(|l| l.get("epoch.id").is_some())
        .collect();
    if in_epoch.is_empty() {
        return Err("no line has epoch.id".to_owned());
    }
    let mut acked = Vec::new();
    for l in in_epoch {
        let Some(id) = l["epoch.id"].as_u64() else {
            return Err(format!("epoch.id is not a number: {l}"));
        };
        if !epochs.contains(&id) {
            return Err(format!(
                "epoch.id {id} is no batch row of collect: {epochs:?}"
            ));
        }
        if l["msg"] == ACKNOWLEDGED {
            let fields: Vec<&String> = l.as_object().unwrap().keys().collect();
            if fields
                != [
                    "chain_ms", "epoch.id", "level", "msg", "rows", "target", "ts",
                ]
                || !l["rows"].is_u64()
                || !l["chain_ms"].is_u64()
            {
                return Err(format!(
                    "epoch.id {id}: an acknowledged line with other fields: {l}"
                ));
            }
            acked.push(id);
        }
    }
    acked.sort_unstable();
    if acked != epochs {
        return Err(format!(
            "epoch.id of the acknowledged lines {acked:?}, batch rows of collect {epochs:?}"
        ));
    }
    Ok(())
}

// Property: off a terminal every stderr line of collect is a JSON object that begins with `ts`, `level` and `msg`; a
// line in a session span carries `session.id` and `session.relay_id` as numbers and `session.method` as text; at least one line is
// in an epoch span, each `epoch.id` is a number and the epoch of a `batch` row of collect, and each such row has one
// line of its acknowledgement; nothing goes to stdout. The epoch check, given the same lines without those in an
// epoch span, fails and names `epoch.id`.
// Source of truth: docs/spec/code.md#logs (the spans), docs/spec/cli.md#output (roles: nothing on stdout, JSON log
// lines on stderr); the session ids and relay ids of the record and the `batch` rows of writer `collect`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roles_write_json_lines() {
    let db = TempDb::with_views().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let out = std::fs::File::create(stdout_file(&db)).unwrap();
    let c = Collect::start_with(&db, &urls(&net), &["-v"], Stdio::from(out));
    live_open(&db, &c, 1).await;
    for e in recent(50) {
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
        assert_eq!(l["session.relay_id"].as_u64(), Some(relay), "{l}");
        assert_eq!(l["session.method"], "live", "{l}");
    }
    let epochs = collect_epochs(&db).await;
    if let Err(e) = check_epoch_lines(&lines, &epochs) {
        panic!("{e}; log:\n{log}");
    }
    let planted: Vec<Value> = lines
        .into_iter()
        .filter(|l| l.get("epoch.id").is_none())
        .collect();
    let e = check_epoch_lines(&planted, &epochs).unwrap_err();
    assert!(e.contains("epoch.id"), "{e}");
}

// Property: at the start level of a role, with no `-v`, collect acknowledges epochs and writes no line with
// `epoch.id`: the line of an acknowledged epoch is at debug level.
// Source of truth: docs/spec/code.md#logs (an epoch line at debug level, issue #1223); the `batch` rows of collect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn epoch_line_is_debug() {
    let db = TempDb::with_views().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let c = Collect::start(&db, &urls(&net));
    live_open(&db, &c, 1).await;
    for e in recent(20) {
        net.publish(0, e);
    }
    wait_until("the copies are in the record", &c, || async {
        live_copies(&db).await >= 20
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(!collect_epochs(&db).await.is_empty(), "no epoch: {log}");
    let lines = json_lines(&log);
    assert!(
        lines.iter().any(|l| l["msg"] == "collect starts"),
        "the run logs at info level: {log}"
    );
    assert!(lines.iter().all(|l| l.get("epoch.id").is_none()), "{log}");
}

// Property: what one relay does is at `debug`: 50 history sessions, then 10 relays that close their socket and 10 whose
// live session a clean stop ends, give no line at `info` or above but the one of each minute, and the counts of these
// lines, with that of the stop, are the sessions of the run: started, ended by the status of their row, live ones that
// broke off by cause. Each session has its row in the record, but one that the stop ended before its first request.
// Source of truth: docs/spec/code.md#logs, collect.md#sessions; the `sessions` rows of the record, and the `debug` lines
// of the same run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_events_are_debug() {
    const RELAYS: usize = 20;
    const CLOSED: usize = 10;
    // With the relay map, as an installation has it: a read that fails is a line of the role.
    let db = record::database().await;
    let net = replay(RELAYS, Vec::new(), Rate::off()).await;
    let c = Collect::spawn(&env(&db, &urls(&net)), &["-v"], Stdio::null());
    live_open(&db, &c, 20).await;
    wait_until("50 history sessions have ended", &c, || async {
        c.count("history session ends") >= 50
    })
    .await;
    for relay in 0..CLOSED {
        net.kill(relay).await;
    }
    const BROKE: &str = "live session interrupted";
    wait_until(
        "the session of each closed socket has ended",
        &c,
        || async { c.count(BROKE) >= CLOSED },
    )
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let lines = json_lines(&log);
    let role = [
        "metrics endpoints listen",
        "collect starts",
        "governor",
        SESSIONS,
        "collect stopped: the last epoch is acknowledged",
    ];
    for l in &lines {
        let loud = l["level"] != "debug" && !text(l, "target").starts_with("hickory_resolver::");
        assert!(!loud || role.contains(&text(l, "msg")), "{l}");
    }
    let of = |msg: &str, key: &str, live: bool| -> BTreeMap<String, u64> {
        let mut n = BTreeMap::new();
        let of = |l: &&Value| l["msg"] == msg && (!live || l["session.method"] == "live");
        for l in lines.iter().filter(of) {
            *n.entry(text(l, key).to_owned()).or_default() += 1;
        }
        n
    };
    let told = |key: &str| -> BTreeMap<String, u64> {
        let mut n = BTreeMap::new();
        for l in lines.iter().filter(|l| l["msg"] == SESSIONS) {
            for part in text(l, key).split(", ").filter(|p| *p != "none") {
                let (name, count) = part.rsplit_once(' ').unwrap();
                *n.entry(name.to_owned()).or_default() += count.parse::<u64>().unwrap();
            }
        }
        n
    };
    let started: u64 = lines.iter().filter_map(|l| l["started"].as_u64()).sum();
    let ids = |msg: &str| -> BTreeMap<u64, &Value> {
        let of = lines.iter().filter(|l| l["msg"] == msg);
        of.map(|l| (l["session.id"].as_u64().unwrap(), l)).collect()
    };
    let (opens, ends) = (ids("session open"), ids("session end"));
    assert_eq!(started, u64::try_from(opens.len()).unwrap());
    assert!(ends.keys().eq(opens.keys()), "{opens:?} {ends:?}");
    let rows = "SELECT id, toString(status) FROM sessions FINAL";
    let rows: Vec<(u64, String)> = db.clickhouse().query(rows).fetch_all().await.unwrap();
    let rows = BTreeMap::from_iter(rows);
    assert!(rows.keys().all(|id| opens.contains_key(id)), "{rows:?}");
    let mut statuses = BTreeMap::new();
    for id in opens.keys() {
        let end = ends[id];
        let line = text(end, "status");
        let status = rows.get(id).cloned().unwrap_or_else(|| {
            // The stop comes while history runs: a session that it ends before its first request says nothing of its
            // relay.
            assert_eq!(end["messages"], 0, "{end}");
            "interrupted".to_owned()
        });
        // The line says how the relay answered. The row of a history session that the relay answered whole can say
        // less: one that waited for its bodies at the stop covers nothing.
        let less = line == "ok" && end["session.method"] != "live";
        assert!(status == line || less, "row {status}: {end}");
        *statuses.entry(status).or_default() += 1;
    }
    assert_eq!(told("ended"), statuses);
    let want = [("interrupted", 10), ("ok", 10)].map(|(s, n)| (s.to_owned(), n));
    assert_eq!(of("session end", "status", true), BTreeMap::from(want));
    let broke = told("live_interrupted");
    assert_eq!(broke, of(BROKE, "cause", false));
    assert_eq!(broke.values().sum::<u64>(), 10, "{broke:?}");
}

/// The text of `key` in the line `l`.
fn text<'a>(l: &'a Value, key: &str) -> &'a str {
    l[key].as_str().unwrap()
}

// Property: across a SIGKILL and a restart of collect, each line of an acknowledged epoch of either run names a
// `batch` row of collect, and no epoch has two: an epoch whose transaction ended before the kill is never
// acknowledged again by the next process, whether its line was written or not.
// Source of truth: the `batch` rows of writer `collect`, read by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn epoch_line_once_across_a_kill() {
    let db = TempDb::with_views().await;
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
    let acked = |text: &str| -> Vec<u64> {
        json_lines(text)
            .iter()
            .filter(|l| l["msg"] == ACKNOWLEDGED)
            .map(|l| l["epoch.id"].as_u64().unwrap())
            .collect()
    };
    let (one, two) = (acked(&before), acked(&after));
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
    let db = TempDb::with_views().await;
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

/// The check of the lines of a run of collect with `sessions` sessions and `epochs` epochs. Each line of the role is a
/// status event, named by its target and message, with its own bound: per session one open, one end and one socket
/// close; one line per epoch; one start, stop, metrics and disk line; one probe per relay, and each relay has a session (the
/// probe of a relay with no class runs at the first plan step of history, also with `since = "none"`: its result
/// holds the broad-filters flag of the live subscription, docs/spec/collect.md#class). A line that depends on the
/// runner is named by its target: a warning of the DNS resolver (at most one per lookup, one per session) and a
/// governor line (at most one state change per tick, a tick per epoch and one more). Any other line fails, so a line
/// that grows with the event count fails at its first copy. `Err` names the line or the event over its bound.
fn check_status_lines(lines: &[Value], sessions: u64, epochs: u64) -> Result<(), String> {
    let role = [
        ("bigbrotr_net::actor", "session open", sessions),
        ("bigbrotr_net::actor", "session end", sessions),
        ("bigbrotr_net::actor", "socket closed", sessions),
        ("bigbrotr_store::writer", "epoch acknowledged", epochs),
        ("bigbrotr::collect", "collect starts", 1),
        (
            "bigbrotr::collect",
            "collect stopped: the last epoch is acknowledged",
            1,
        ),
        ("bigbrotr::metrics::serve", "metrics endpoints listen", 1),
        ("bigbrotr_store::disk_sync", "how rows get onto the disk", 1),
        // One a minute and one at the stop; an epoch takes at least 2 s.
        ("bigbrotr::collect::stages", SESSIONS, epochs + 1),
        ("bigbrotr::collect::history", "relay probed", sessions),
    ];
    let mut counts = BTreeMap::<&str, (u64, u64)>::new();
    for l in lines {
        let (target, msg) = (
            l["target"].as_str().unwrap_or(""),
            l["msg"].as_str().unwrap(),
        );
        let (name, bound) =
            if let Some((_, m, b)) = role.iter().find(|(t, m, _)| *t == target && *m == msg) {
                (*m, *b)
            } else if target.starts_with("hickory_resolver::") && l["level"] == "warn" {
                ("hickory_resolver warn", sessions)
            } else if target == "bigbrotr_store::governor" {
                ("bigbrotr_store::governor", epochs + 1)
            } else {
                return Err(format!("a line of no status event: {l}"));
            };
        counts.entry(name).or_insert((0, bound)).0 += 1;
    }
    match counts.into_iter().find(|(_, (n, bound))| n > bound) {
        Some((name, (n, bound))) => Err(format!(
            "{n} lines of {name}, bound {bound} for {sessions} sessions and {epochs} epochs"
        )),
        None => Ok(()),
    }
}

/// The 12 lines of collect in hosted run 50124449220 (issue #1592): 2 sessions, 3 epochs, a hosts-file warning of the
/// DNS resolver and a governor line; the host name of the warning is replaced.
const HOSTED_LOG: &str = r#"{"addr":"127.0.0.1:35385","level":"info","msg":"metrics endpoints listen","target":"bigbrotr::metrics::serve","ts":"2026-12-17T18:23:19.839Z"}
{"level":"warn","msg":"could not parse an IP from hosts file (\"runner.internal\")","target":"hickory_resolver::hosts","ts":"2026-12-17T18:23:19.861Z"}
{"level":"info","msg":"collect starts","relays":2,"target":"bigbrotr::collect","ts":"2026-12-17T18:23:19.919Z"}
{"level":"debug","msg":"session open","session.id":1000,"session.method":"live","session.relay":1,"target":"bigbrotr_net::actor","ts":"2026-12-17T18:23:19.926Z"}
{"level":"debug","msg":"session open","session.id":1001,"session.method":"live","session.relay":2,"target":"bigbrotr_net::actor","ts":"2026-12-17T18:23:19.927Z"}
{"bulk":"may_start","credit":5828327,"disk":"none","epoch_ms":"2000","level":"info","live":"reading","msg":"governor","reason":"+5% (calm: parts 4, merges 0.00, chain 0.00)","target":"bigbrotr_store::governor","ts":"2026-12-17T18:23:19.946Z"}
{"chain_ms":14,"epoch.id":1,"level":"debug","msg":"epoch acknowledged","rows":2,"target":"bigbrotr_store::writer","ts":"2026-12-17T18:23:21.936Z"}
{"chain_ms":39,"epoch.id":2,"level":"debug","msg":"epoch acknowledged","rows":4000,"target":"bigbrotr_store::writer","ts":"2026-12-17T18:23:23.963Z"}
{"found":1000,"level":"debug","messages":1000,"msg":"session end","session.id":1001,"session.method":"live","session.relay":2,"status":"ok","target":"bigbrotr_net::actor","ts":"2026-12-17T18:23:24.060Z"}
{"found":1000,"level":"debug","messages":1000,"msg":"session end","session.id":1000,"session.method":"live","session.relay":1,"status":"ok","target":"bigbrotr_net::actor","ts":"2026-12-17T18:23:24.061Z"}
{"chain_ms":4,"epoch.id":3,"level":"debug","msg":"epoch acknowledged","rows":2,"target":"bigbrotr_store::writer","ts":"2026-12-17T18:23:24.067Z"}
{"level":"info","msg":"collect stopped: the last epoch is acknowledged","target":"bigbrotr::collect","ts":"2026-12-17T18:23:24.067Z"}"#;

/// `HOSTED_LOG` with `extra` lines after it.
fn hosted_with(extra: impl Iterator<Item = String>) -> Vec<Value> {
    let mut log = HOSTED_LOG.to_owned();
    for l in extra {
        log.push('\n');
        log.push_str(&l);
    }
    let parsed = log.lines().map(|l| serde_json::from_str(l).unwrap());
    parsed.collect()
}

// Property: the line check passes the log of hosted run 50124449220 (2 sessions, 3 epochs, 12 lines), that log with
// a hosts-file warning for each DNS lookup (one per session), with a governor line for each 10 s tick of a slow run
// and with a probe of each relay, and fails that log with one debug line per copy, whether the copy is in a field or
// in the message text, with one line per 200 copies (fewer lines than any bound of the run) and with a status event
// of the role per copy.
// Source of truth: the log of issue #1592; docs/spec/code.md#logs (never one line per Nostr event); the lines made
// here.
#[test]
fn status_line_check() {
    let (sessions, epochs) = (2, 3);
    check_status_lines(&hosted_with(std::iter::empty()), sessions, epochs).unwrap();
    let warn = |i: u64| {
        format!(
            r#"{{"level":"warn","msg":"could not parse an IP from hosts file (\"host{i}\")","target":"hickory_resolver::hosts","ts":"2026-12-17T18:23:20Z"}}"#
        )
    };
    let governor = |i: u64| {
        format!(
            r#"{{"bulk":"may_start","credit":{i},"disk":"none","epoch_ms":"2000","level":"info","live":"reading","msg":"governor","reason":"+5% (calm)","target":"bigbrotr_store::governor","ts":"2026-12-17T18:23:2{i}Z"}}"#
        )
    };
    // With the one of the hosted log: a warning per lookup, one per session, and a governor line per tick.
    let lookups = (1..sessions).map(warn);
    let ticks = (1..=epochs).map(governor);
    check_status_lines(&hosted_with(lookups.chain(ticks)), sessions, epochs).unwrap();
    // The probe of each of the 2 relays, as the history runner logs it.
    let probed = |i: u64| {
        format!(
            r#"{{"class":"Nip77","level":"info","msg":"relay probed","relay":{i},"target":"bigbrotr::collect::history","ts":"2026-12-17T18:23:22Z"}}"#
        )
    };
    check_status_lines(&hosted_with((1..=sessions).map(probed)), sessions, epochs).unwrap();

    let in_field = |i: u64| {
        format!(
            r#"{{"id":"{i:016x}","level":"debug","msg":"copy","session.id":1000,"session.method":"live","session.relay":1,"target":"bigbrotr_net::actor","ts":"2026-12-17T18:23:22Z"}}"#
        )
    };
    let in_msg = |i: u64| {
        format!(
            r#"{{"level":"debug","msg":"copy {i:016x}","target":"bigbrotr_store::writer","ts":"2026-12-17T18:23:22Z"}}"#
        )
    };
    // The sparse mutant of the review of #1594: one line per 200 copies, 10 lines, under every bound of the run.
    let sparse = |i: u64| {
        format!(
            r#"{{"level":"debug","msg":"copies so far","received":{i},"target":"bigbrotr_net::actor","ts":"2026-12-17T18:23:22Z"}}"#
        )
    };
    // A status event of the role logged once per copy.
    let session_end = |i: u64| {
        format!(
            r#"{{"found":{i},"level":"debug","msg":"session end","session.id":1000,"target":"bigbrotr_net::actor","ts":"2026-12-17T18:23:22Z"}}"#
        )
    };
    for (bad, want) in [
        (hosted_with((0..2_000).map(in_field)), "no status event"),
        (hosted_with((0..2_000).map(in_msg)), "no status event"),
        (
            hosted_with((1..=10).map(|n| sparse(200 * n))),
            "no status event",
        ),
        (
            hosted_with((0..2_000).map(session_end)),
            "2002 lines of session end",
        ),
        (
            hosted_with((0..2_000).map(probed)),
            "2000 lines of relay probed",
        ),
    ] {
        let e = check_status_lines(&bad, sessions, epochs).unwrap_err();
        assert!(e.contains(want), "{e}");
    }
}

// Property: 2,000 live events give only the lines of the status events of the run, each within its own bound (its
// sessions, its epochs, the start and stop of the role), and the runner-dependent lines of the DNS resolver and the
// governor within theirs: never one line per Nostr event, nor one per N events (`check_status_lines`).
// Source of truth: docs/spec/code.md#logs (an event is at most its id prefix, at debug level); the session and epoch
// counts of the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_line_per_status_event() {
    const EVENTS: usize = 2_000;
    let db = TempDb::with_views().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = Collect::start_with(&db, &urls(&net), &["-v"], Stdio::null());
    live_open(&db, &c, 2).await;
    for (i, e) in recent(EVENTS).into_iter().enumerate() {
        net.publish(i % 2, e);
    }
    wait_until("the copies are in the record", &c, || async {
        live_copies(&db).await >= u64::try_from(EVENTS).unwrap()
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let sessions: u64 = count(&db, "SELECT uniqExact(id) FROM sessions").await;
    let epochs = u64::try_from(epochs(&db).await).unwrap();
    if let Err(e) = check_status_lines(&json_lines(&log), sessions, epochs) {
        panic!("{e}; {EVENTS} events, log:\n{log}");
    }
}
