#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::doc::{VerdictState, schema_of};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::role_status::Role;
use bigbrotr_store::testkit::TempDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::alerts::tests::{asked, calm, with_others};
use crate::alerts::{Backup, Beside, Evaluation, Inputs, Previous, RULES, evaluate, inputs};
use crate::status::read;
use crate::status::tests::{NOW, derived, governor, hostile_relay, part, stopped};

/// One request that the receiver got: method, path, `User-Agent`, body.
#[derive(Debug)]
pub(crate) struct Got {
    pub(crate) method: String,
    path: String,
    user_agent: String,
    pub(crate) body: Vec<u8>,
}

/// How the receiver answers each request.
#[derive(Clone)]
pub(crate) enum Answering {
    Status(u16),
    /// Reads the request and never answers.
    Never,
    /// 503 to the first `n` requests, then 200.
    FailFirst(usize),
    /// 200 once the test adds a permit: a request in flight for as long as the test wants.
    Gate(Arc<tokio::sync::Semaphore>),
}

/// A day: the wait for an answer of a local receiver in a test, which waits for the answer, never for a time.
const NO_BOUND: Duration = Duration::from_secs(86_400);

/// A local HTTP/1 receiver on a port of its own: each request it reads goes to the channel. The URL has a secret in
/// its path and query, as a webhook URL does.
pub(crate) async fn receiver(answering: Answering) -> (Uri, mpsc::UnboundedReceiver<Got>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::unbounded_channel();
    let read = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let tx = tx.clone();
            let answering = answering.clone();
            let read = Arc::clone(&read);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0_u8; 4096];
                let (head, length) = loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "the request ended early");
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8(buf[..end].to_vec()).unwrap();
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(str::to_owned)
                            })
                            .map_or(0, |n| n.trim().parse::<usize>().unwrap());
                        buf.drain(..end + 4);
                        break (head, length);
                    }
                };
                while buf.len() < length {
                    let n = socket.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                }
                let mut first = head.lines().next().unwrap().split(' ');
                let header = |name: &str| {
                    head.lines()
                        .find_map(|l| {
                            l.split_once(": ")
                                .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                        })
                        .map_or(String::new(), |(_, v)| v.to_owned())
                };
                let _ = tx.send(Got {
                    method: first.next().unwrap().to_owned(),
                    path: first.next().unwrap().to_owned(),
                    user_agent: header("user-agent"),
                    body: buf,
                });
                let index = read.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let code = match answering {
                    Answering::Status(code) => code,
                    Answering::Never => std::future::pending().await,
                    Answering::FailFirst(n) => {
                        if index < n {
                            503
                        } else {
                            200
                        }
                    }
                    Answering::Gate(permits) => {
                        permits.acquire().await.unwrap().forget();
                        200
                    }
                };
                let answer =
                    format!("HTTP/1.1 {code} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                socket.write_all(answer.as_bytes()).await.unwrap();
            });
        }
    });
    let url = format!("http://127.0.0.1:{port}/hook/secret-path-7f3a?token=secret-query-9c1e")
        .parse()
        .unwrap();
    (url, rx)
}

/// Nothing waits to go out and no post is on its way.
pub(crate) fn idle(c: &Courier) -> bool {
    c.queue.is_empty() && c.in_flight.is_empty()
}

/// No request is on its way; a post that failed can wait for its next attempt.
pub(crate) fn all_answered(c: &Courier) -> bool {
    c.in_flight.is_empty()
}

/// A courier with `notify` and `heartbeat` as its targets.
pub(crate) fn courier(notify: Option<Uri>, heartbeat: Option<Uri>) -> Courier {
    sending(Notify::Action, notify, heartbeat)
}

/// The same with `[alerts] notify = "all"`.
pub(crate) fn courier_of_all(notify: Option<Uri>, heartbeat: Option<Uri>) -> Courier {
    sending(Notify::All, notify, heartbeat)
}

fn sending(sends: Notify, notify: Option<Uri>, heartbeat: Option<Uri>) -> Courier {
    let targets = Targets {
        notify: notify.map(|url| Target { name: NOTIFY, url }),
        heartbeat: heartbeat.map(|url| Target {
            name: HEARTBEAT,
            url,
        }),
    };
    Courier::new(
        targets,
        "attic".to_owned(),
        sends,
        NO_BOUND,
        AlertMetrics::default(),
    )
    .unwrap()
}

/// One tick of maintain on the courier: the answers first, then what goes out. The answers that it took.
fn tick(c: &mut Courier, evaluated: Option<(&[Change], &Verdict)>, now_ms: i64) -> Vec<Answer> {
    let taken = c.answers();
    let beat = c.beats(evaluated.map(|(_, verdict)| verdict), now_ms);
    c.send(evaluated, beat, now_ms);
    taken
}

// alerts::notify_delivers. Property: a local webhook receives one `bigbrotr.notify/1` POST with `firing` when a rule
// starts and one with `resolved` when it ends, each with the rule's severity, what it says, its fix commands and its
// anchor, the verdict of the tick, the installation name, `since` in RFC 3339 UTC and the `User-Agent` of
// docs/spec/collect.md#user-agent; the body is valid under the committed schema of the document. A webhook that answers
// 503 gets the first attempt and 3 retries, at 1, 5 and 15 min of injected time and at no tick before each, every
// failure counted and the error "HTTP 503"; then nothing more. A webhook that never answers does not hold the tick: the
// tick is no `async fn`, the next tick runs, and the request stays in its task. Source of truth: docs/spec/flow.md#alerts
// ("Where alerts go"), docs/spec/deploy.md#monitoring (the body), the requests the receiver read.
#[tokio::test]
async fn notify_delivers() {
    let (url, mut got) = receiver(Answering::Status(200)).await;
    let mut c = courier(Some(url), None);
    let mut i = calm();
    i.record_parts_broken = Some(1);
    let e = evaluate(&i, &Previous::default(), NOW);
    assert_eq!(
        tick(&mut c, Some((&e.changes, &e.verdict)), NOW),
        Vec::new()
    );
    assert_eq!(c.answer().await.error, None);
    let firing = got.recv().await.unwrap();
    assert_eq!(
        (firing.method.as_str(), firing.path.as_str()),
        ("POST", "/hook/secret-path-7f3a?token=secret-query-9c1e")
    );
    assert_eq!(firing.user_agent, bigbrotr_net::USER_AGENT);
    let doc: NotifyDoc = serde_json::from_slice(&firing.body).unwrap();
    let rule = super::super::rule("RecordPartBroken").unwrap();
    let line = format!(
        "[attic] critical · RecordPartBroken: 1 broken or unexpected parts of record tables · \
         fix: bigbrotr doctor --report · {}",
        anchor("RecordPartBroken")
    );
    assert_eq!(
        doc,
        NotifyDoc {
            format: NotifyFormat::V1,
            kind: Kind::Firing,
            alert: "RecordPartBroken".into(),
            severity: "critical".into(),
            verdict: VerdictState::Fail,
            instance: "attic".into(),
            bigbrotr: env!("CARGO_PKG_VERSION").into(),
            since: Some("2027-05-12T08:54:03Z".into()),
            at: "2027-05-12T08:54:03Z".into(),
            value: "1 broken or unexpected parts of record tables".into(),
            says: rule.says.into(),
            text: line.clone(),
            content: line,
            fix: vec!["bigbrotr doctor --report".into()],
            doc: anchor("RecordPartBroken"),
        }
    );
    let schema: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/schemas/notify-1.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let printed = serde_json::to_value(schema_of::<NotifyDoc>()).unwrap();
    assert_eq!(
        schema, printed,
        "schemas/notify-1.json is not the schema of the body"
    );

    i.record_parts_broken = Some(0);
    let e = evaluate(&i, &e.next, NOW + 10_000);
    tick(&mut c, Some((&e.changes, &e.verdict)), NOW + 10_000);
    assert_eq!(c.answer().await.error, None);
    let resolved: NotifyDoc = serde_json::from_slice(&got.recv().await.unwrap().body).unwrap();
    assert_eq!(
        (
            resolved.kind,
            resolved.verdict,
            resolved.since.as_deref(),
            resolved.at.as_str()
        ),
        (
            Kind::Resolved,
            VerdictState::Ok,
            Some("2027-05-12T08:54:03Z"),
            "2027-05-12T08:54:13Z"
        )
    );
    assert_eq!(c.metrics.notify_failed.get(), 0);

    // A dead webhook: the first attempt, then 3 retries at 1, 5 and 15 min.
    let (dead, mut seen) = receiver(Answering::Status(503)).await;
    let mut c = courier(Some(dead), None);
    let mut i = calm();
    i.record_parts_broken = Some(1);
    let e = evaluate(&i, &Previous::default(), NOW);
    tick(&mut c, Some((&e.changes, &e.verdict)), NOW);
    let mut sent = Vec::new();
    for due in [60_000, 300_000, 900_000] {
        let a = c.answer().await;
        assert_eq!(a.error.as_deref(), Some("HTTP 503"));
        sent.push(a.at_ms - NOW);
        // No tick before the due time sends it again.
        tick(&mut c, Some((&[], &e.verdict)), NOW + due - 1);
        assert_eq!(c.queue.len(), 1);
        assert_eq!(c.queue[0].0, NOW + due);
        tick(&mut c, Some((&[], &e.verdict)), NOW + due);
        assert!(c.queue.is_empty());
    }
    let last = c.answer().await;
    sent.push(last.at_ms - NOW);
    assert_eq!(sent, [0, 60_000, 300_000, 900_000]);
    assert!(matches!(last.sent, Sent::Notify { tries: 3, .. }));
    assert_eq!(c.metrics.notify_failed.get(), 4);
    assert!(c.queue.is_empty(), "a fourth retry");
    tick(&mut c, Some((&[], &e.verdict)), NOW + 3_600_000);
    for _ in 0..4 {
        assert_eq!(seen.recv().await.unwrap().method, "POST");
    }
    assert!(seen.try_recv().is_err());

    // A webhook that never answers: two ticks go by while the request waits in its task.
    let (hung, mut held) = receiver(Answering::Never).await;
    let mut c = courier(Some(hung), None);
    tick(&mut c, Some((&e.changes, &e.verdict)), NOW);
    held.recv().await.unwrap();
    assert_eq!(
        tick(&mut c, Some((&[], &e.verdict)), NOW + 10_000),
        Vec::new()
    );
    assert_eq!(
        tick(&mut c, Some((&[], &e.verdict)), NOW + 20_000),
        Vec::new()
    );
}

/// The bodies that the receiver got so far, as (type, `at`), in the order it read them.
fn bodies(got: &mut mpsc::UnboundedReceiver<Got>) -> Vec<(Kind, String)> {
    let mut out = Vec::new();
    while let Ok(g) = got.try_recv() {
        let doc: NotifyDoc = serde_json::from_slice(&g.body).unwrap();
        out.push((doc.kind, doc.at));
    }
    out
}

// alerts::notify_keeps_the_order. Property: the posts of one alert reach the webhook in the order of their changes, and
// each body carries the time of its change (`at`). `ClockOffset` fires at t and ends at t+10 s; the webhook answers
// 503 to the first post and 200 after: the `resolved` post goes at t+10 s and the waiting retry of `firing` is dropped,
// so no tick at 1, 5 or 15 min sends `firing` again and the receiver's last word is `resolved`; the answer of the old
// post keeps its own time in the row, before the end, so a process that dies now posts the end after its start. With
// the `firing` post still in flight (a webhook that holds it), the `resolved` post waits at its tick and goes at the
// first tick after the answer. Source of truth: docs/spec/flow.md#alerts (a post when an alert starts and when it ends;
// retries after 1, 5 and 15 min), the bodies the receiver read.
#[tokio::test]
async fn notify_keeps_the_order() {
    let with = |offset: i64| Inputs {
        clock_offset_s: Some(offset),
        ..calm()
    };
    let (url, mut got) = receiver(Answering::FailFirst(1)).await;
    let mut c = courier(Some(url), None);
    let base = evaluate(&with(0), &Previous::default(), NOW - 10_000).next;
    let fired = evaluate(&with(120), &base, NOW);
    tick(&mut c, Some((&fired.changes, &fired.verdict)), NOW);
    let a = c.answer().await;
    assert_eq!(a.error.as_deref(), Some("HTTP 503"));
    let ended = evaluate(&with(0), &fired.next, NOW + 10_000);
    assert_eq!(ended.changes.len(), 1);
    let mut prev = ended.next.clone();
    prev.delivered("ClockOffset", NOW, a.at_ms, a.error.clone());
    let row = |p: &Previous| {
        p.rows()
            .into_iter()
            .find(|r| r.alert == "ClockOffset")
            .cloned()
            .unwrap()
    };
    assert_eq!(
        (row(&prev).notified_at, row(&prev).notify_error),
        (
            Some(crate::status::tests::at(NOW)),
            Some("HTTP 503".to_owned())
        )
    );
    let again = Previous::restore(vec![row(&prev)]).undelivered();
    assert_eq!(
        again.iter().map(Change::at_ms).collect::<Vec<_>>(),
        [NOW + 10_000],
        "the old answer taken as the delivery of the end"
    );
    tick(&mut c, Some((&ended.changes, &ended.verdict)), NOW + 10_000);
    let a = c.answer().await;
    assert_eq!(a.error, None);
    prev.delivered("ClockOffset", NOW + 10_000, a.at_ms, None);
    assert_eq!(
        row(&prev).notified_at,
        Some(crate::status::tests::at(NOW + 10_000))
    );
    for later in [60_000, 300_000, 900_000] {
        tick(&mut c, Some((&[], &ended.verdict)), NOW + later);
    }
    assert!(c.queue.is_empty() && c.in_flight.is_empty());
    assert_eq!(c.metrics.notify_failed.get(), 1);
    assert_eq!(
        bodies(&mut got),
        [
            (Kind::Firing, "2027-05-12T08:54:03Z".to_owned()),
            (Kind::Resolved, "2027-05-12T08:54:13Z".to_owned())
        ]
    );

    // The `firing` post in flight: `resolved` waits for its answer.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (url, mut got) = receiver(Answering::Gate(Arc::clone(&gate))).await;
    let mut c = courier(Some(url), None);
    tick(&mut c, Some((&fired.changes, &fired.verdict)), NOW);
    let first = got.recv().await.unwrap();
    tick(&mut c, Some((&ended.changes, &ended.verdict)), NOW + 10_000);
    assert_eq!(
        c.queue.len(),
        1,
        "resolved went out while firing was in flight"
    );
    gate.add_permits(1);
    assert_eq!(c.answer().await.error, None);
    tick(&mut c, Some((&[], &ended.verdict)), NOW + 20_000);
    assert!(c.queue.is_empty());
    let second = got.recv().await.unwrap();
    gate.add_permits(1);
    assert_eq!(c.answer().await.error, None);
    let kinds: Vec<Kind> = [first, second]
        .iter()
        .map(|g| serde_json::from_slice::<NotifyDoc>(&g.body).unwrap().kind)
        .collect();
    assert_eq!(kinds, [Kind::Firing, Kind::Resolved]);
}

// alerts::heartbeat_stops_when_unhealthy. Property: over 20 min of 10 s ticks of injected time with the verdict `ok`,
// and then with a firing `warn` rule, the receiver gets one GET with no body every 5 min, the first at the first tick;
// for 5 min of a forced `RoleDown` and 5 min of `CollectionPaused` (verdict `fail`), and at ticks that could not
// evaluate the rules, it gets none; at the first tick back to `ok` it gets one; a stopped maintain sends none. A failed
// heartbeat is not retried and not counted as a failed post. Source of truth: docs/spec/flow.md#alerts
// (`heartbeat_url`: one GET every 5 min while the verdict is not `fail`; a `warn` alert keeps it; a missed heartbeat is
// not retried), the requests the receiver read.
#[tokio::test]
async fn heartbeat_stops_when_unhealthy() {
    let (url, mut got) = receiver(Answering::Status(200)).await;
    let mut c = courier(None, Some(url));
    let ok = calm();
    let mut warn = calm();
    warn.clock_offset_s = Some(120);
    let mut fail = calm();
    fail.roles = vec![crate::alerts::tests::role("collect", 31_000)];
    let mut paused = calm();
    paused.paused = Some(true);
    let mut beats = Vec::new();
    let mut prev = Previous::default();
    for k in 0..=240 {
        let now = NOW + k * 10_000;
        let i = match k {
            0..60 => Some(&ok),
            60..120 => Some(&warn),
            120..150 => Some(&fail),
            150..180 => Some(&paused),
            180..200 => None,
            _ => Some(&ok),
        };
        let e = i.map(|i| evaluate(i, &prev, now));
        if let Some(e) = &e {
            prev = e.next.clone();
            assert_eq!(
                e.verdict.state == VerdictState::Fail,
                (120..180).contains(&k),
                "tick {k}"
            );
        }
        let before = c.beat.clone();
        tick(
            &mut c,
            e.as_ref().map(|e| (&e.changes[..], &e.verdict)),
            now,
        );
        if c.beat != before {
            let a = c.answer().await;
            assert_eq!((a.sent, a.error), (Sent::Heartbeat, None));
            let g = got.recv().await.unwrap();
            assert_eq!((g.method.as_str(), g.body.len()), ("GET", 0));
            assert_eq!(g.user_agent, bigbrotr_net::USER_AGENT);
            beats.push(k);
        }
    }
    // Every 5 min (30 ticks) through ok and warn; none in fail or unread; one at the first ok tick (200), then 230.
    assert_eq!(beats, [0, 30, 60, 90, 200, 230]);
    assert_eq!(c.metrics.notify_failed.get(), 0);
    drop(c);
    assert!(got.try_recv().is_err());

    // A failed heartbeat: no retry, no count of failed posts.
    let (dead, mut seen) = receiver(Answering::Status(500)).await;
    let mut c = courier(None, Some(dead));
    let e = evaluate(&ok, &Previous::default(), NOW);
    tick(&mut c, Some((&e.changes, &e.verdict)), NOW);
    assert_eq!(c.answer().await.error.as_deref(), Some("HTTP 500"));
    seen.recv().await.unwrap();
    tick(&mut c, Some((&e.changes, &e.verdict)), NOW + 10_000);
    assert!(c.queue.is_empty());
    assert_eq!(c.metrics.notify_failed.get(), 0);
}

// alerts::heartbeat_row. Property: the row `heartbeat` of `alert_state` holds the last request from the tick that sends
// it, before any answer: a process that dies then sends no second one after its start. It keeps the error of the last
// answer until the next one: HTTP 503, then none. After a start the next request goes 5 min after the stored one and
// not 1 ms before; a stored request in the future (the clock of the host was set back) holds back none; the row of
// another rule is no request. With no target, no request goes and no row is written. Source of truth:
// docs/spec/flow.md#alerts (the row `heartbeat`: the time and error of the last request; one every 5 min).
#[tokio::test]
async fn heartbeat_row() {
    let ok = evaluate(&calm(), &Previous::default(), NOW).verdict;
    let (dead, _seen) = receiver(Answering::FailFirst(1)).await;
    let mut c = courier(None, Some(dead.clone()));
    assert_eq!(c.heartbeat_row(), None);
    let row = |c: &Courier| {
        let r = c.heartbeat_row().unwrap();
        (r.alert, r.notified_at.map(unix_ms), r.notify_error)
    };
    let of = |at_ms: i64, error: Option<&str>| {
        (
            "heartbeat".to_owned(),
            Some(at_ms),
            error.map(str::to_owned),
        )
    };
    assert!(c.beats(Some(&ok), NOW));
    assert_eq!(row(&c), of(NOW, None));
    c.send(None, true, NOW);
    c.answer().await;
    assert_eq!(row(&c), of(NOW, Some("HTTP 503")));
    let next = NOW + HEARTBEAT_MS;
    tick(&mut c, Some((&[], &ok)), next);
    assert_eq!(row(&c), of(next, Some("HTTP 503")));
    c.answer().await;
    assert_eq!(row(&c), of(next, None));

    let stored = c.heartbeat_row().unwrap();
    let other = Alert {
        alert: "DiskLow".to_owned(),
        ..stored.clone()
    };
    for (rows, now_ms, beats) in [
        (vec![stored.clone()], next + HEARTBEAT_MS - 1, false),
        (vec![stored.clone()], next + HEARTBEAT_MS, true),
        (vec![stored.clone()], next - 1, true),
        (vec![other], next + 1, true),
        (Vec::new(), next + 1, true),
    ] {
        let mut c = courier(None, Some(dead.clone()));
        c.restore(&rows);
        assert_eq!(c.beats(Some(&ok), now_ms), beats, "{rows:?} at {now_ms}");
    }
    let mut off = courier(None, None);
    assert!(!off.beats(Some(&ok), NOW));
    assert_eq!(off.heartbeat_row(), None);
}

// alerts::notify_text_for_chat. Property: with a relay in the registry whose URL and last error hold markers, `text` and
// `content` of the post that `BackupLate` starts with and of the one that it ends with are one line, equal to each
// other: the instance, the severity or `resolved`, the alert with its value, the first fix and the page, and no byte of
// the relay. Source of truth: docs/spec/deploy.md#monitoring, the lines written here.
#[tokio::test]
async fn notify_text_for_chat() {
    let db = TempDb::new().await;
    let hostile = hostile_relay(&db).await;
    row::upsert(db.postgres(), &governor(NOW, Some(part(NOW))))
        .await
        .unwrap();
    let mut coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let rows = read(&mut coordination, at(NOW)).await.unwrap();
    let relays = coordination.relay_statuses().await.unwrap();
    let mut previous = Previous::default();
    let mut posts = Vec::new();
    for (hours, now) in [(31, NOW), (1, NOW + 10_000)] {
        let beside = Beside {
            backup: Some(Backup {
                age_ms: Some(hours * 3_600_000),
                none_done: false,
                moves: false,
                chain_bad: None,
                record_bad: 0,
                late_proof: None,
            }),
            ..asked(&relays)
        };
        let i = inputs(&rows, &relays, &derived(), &beside, now).unwrap();
        let e = evaluate(&i, &previous, now);
        let change = e.changes.iter().find(|c| c.rule.name == "BackupLate");
        posts.push(NotifyDoc::of(change.unwrap(), &e.verdict, "attic"));
        previous = e.next;
    }
    let page = anchor("BackupLate");
    assert!(!posts[0].fix.is_empty());
    assert_eq!(
        posts[1].fix,
        Vec::<String>::new(),
        "a fix for what has ended"
    );
    for (post, word) in posts
        .iter()
        .zip(["warn · BackupLate", "resolved · BackupLate"])
    {
        let fix = if word.starts_with("warn") {
            " · fix: bigbrotr backup run"
        } else {
            ""
        };
        let line = format!("[attic] {word}: last backup 31 h ago{fix} · {page}");
        assert_eq!((&post.text, &post.content), (&line, &line));
        for marker in [hostile.host(), "a%20b", "x=1", "\u{1b}", "\u{202e}"] {
            assert!(!line.contains(marker), "{marker:?} in {line}");
        }
    }
}

// Property: the line for a chat has 2,000 characters at most, the most that a Discord webhook takes in `content`: a
// longer value is cut, with `…` at its end, and the first fix and the page stand; `value` has the whole. A short value
// is not cut. Source of truth: docs/spec/deploy.md#monitoring, the limit of `content` in the webhook reference of
// Discord, the lines written here.
#[test]
fn a_long_value_fits_a_chat() {
    let mut i = calm();
    i.record_parts_broken = Some(1);
    let e = evaluate(&i, &Previous::default(), NOW);
    let post = |value: &str| {
        let mut change = e.changes[0].clone();
        change.row.value = Some(value.to_owned());
        NotifyDoc::of(&change, &e.verdict, "attic")
    };
    let head = "[attic] critical · RecordPartBroken: ";
    let tail = format!(
        " · fix: bigbrotr doctor --report · {}",
        anchor("RecordPartBroken")
    );
    assert_eq!(post("short").text, format!("{head}short{tail}"));
    let value = "é".repeat(2_000);
    let long = post(&value);
    assert_eq!(long.text.chars().count(), 2_000);
    assert_eq!(long.text, long.content);
    assert!(long.text.starts_with(&format!("{head}éé")));
    assert!(long.text.ends_with(&format!("é…{tail}")), "{}", long.text);
    assert_eq!(long.value, value);
}

// alerts::only_what_needs_a_person. Property: a live lag that ends by itself sends no message, at its start and at its
// end, while its row says that it fires, as `status` reads it; a role that is down and a late backup send one each, and
// one each when they end; so does the one relay of an installation that does not answer, a `warn`. With
// `[alerts] notify = "all"` each rule sends. Source of truth: docs/spec/flow.md#sent, the posts
// that wait in the courier.
#[tokio::test]
async fn only_what_needs_a_person() {
    let target = || Some("http://127.0.0.1:9/".parse().unwrap());
    let sent = |c: &mut Courier, e: &Evaluation, now: i64| -> Vec<(String, Kind)> {
        c.queue.clear();
        // a post in flight holds the next one of its alert in the queue
        c.in_flight = RULES.iter().map(|r| r.name.to_owned()).collect();
        tick(c, Some((&e.changes, &e.verdict)), now);
        let of = |(_, sent): &(i64, Sent)| match sent {
            Sent::Notify { doc, .. } => Some((doc.alert.clone(), doc.kind)),
            Sent::Heartbeat => None,
        };
        c.queue.iter().filter_map(of).collect()
    };
    let one = |name: &str, kind| vec![(name.to_owned(), kind)];
    type Edit = fn(&mut Inputs);
    let cases: [(&str, Edit, bool); 4] = [
        ("LiveLagHigh", |i| i.live_lag_p95_s = Some(9.0), false),
        ("NothingLive", |i| i.live = Some((0, 1)), true),
        ("NothingLive", |i| i.live = Some((0, 2)), true),
        (
            "BackupLate",
            |i| {
                i.backup = Some(Backup {
                    age_ms: Some(27 * 3_600_000),
                    chain_bad: Some(0),
                    ..Backup::default()
                });
            },
            true,
        ),
    ];
    for (name, edit, is_message) in cases {
        let (mut quiet, mut all) = (courier(target(), None), courier_of_all(target(), None));
        let mut i = calm();
        edit(&mut i);
        let held = evaluate(&i, &Previous::default(), NOW - 3_600_000).next;
        let first = evaluate(&i, &Previous::default(), NOW - 3_600_000);
        let start = if first.changes.is_empty() {
            evaluate(&i, &held, NOW)
        } else {
            first
        };
        assert_eq!(start.next.firing(), [name]);
        let mut calm = calm();
        if name == "BackupLate" {
            calm.backup = Some(Backup {
                age_ms: Some(0),
                chain_bad: Some(0),
                ..Backup::default()
            });
        }
        let end = evaluate(&calm, &start.next, NOW + 10_000);
        for (e, kind) in [(&start, Kind::Firing), (&end, Kind::Resolved)] {
            assert_eq!(sent(&mut all, e, NOW), one(name, kind));
            let want = if is_message {
                one(name, kind)
            } else {
                Vec::new()
            };
            assert_eq!(sent(&mut quiet, e, NOW), want, "{name}");
        }
    }

    // every rule, by its row alone
    let mut e = evaluate(&calm(), &Previous::default(), NOW);
    let row = e.next.rows()[0].clone();
    e.changes = RULES
        .iter()
        .map(|rule| Change {
            rule,
            row: Alert {
                alert: rule.name.to_owned(),
                severity: match rule.severity {
                    Severity::Critical => alert_state::Severity::Critical,
                    _ => alert_state::Severity::Warn,
                },
                since: Some(at(NOW)),
                ..row.clone()
            },
        })
        .collect();
    let names =
        |sent: Vec<(String, Kind)>| sent.into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    let every = names(sent(&mut courier_of_all(target(), None), &e, NOW));
    assert_eq!(every, RULES.iter().map(|r| r.name).collect::<Vec<_>>());
    let down = names(sent(&mut courier(target(), None), &e, NOW));
    assert!(down.contains(&"RoleDown".to_owned()) && !down.contains(&"RoleLate".to_owned()));
}

/// An installation whose maintain goes on, or starts again with another `[alerts] notify`: its courier, the state of its
/// rules and the requests that the target got.
struct Host {
    courier: Courier,
    previous: Previous,
    undelivered: Vec<Change>,
    got: mpsc::UnboundedReceiver<Got>,
    url: Uri,
}

impl Host {
    async fn new(sends: Notify) -> Host {
        let (url, got) = receiver(Answering::Status(200)).await;
        Host {
            courier: sending(sends, Some(url.clone()), None),
            previous: Previous::default(),
            undelivered: Vec::new(),
            got,
            url,
        }
    }

    fn starts_again(&mut self, sends: Notify) {
        let stored = self.previous.rows().into_iter().cloned().collect();
        self.previous = Previous::restore(stored);
        self.undelivered = self.previous.undelivered();
        self.courier = sending(sends, Some(self.url.clone()), None);
    }

    /// The posts of the tick on `i` at `now`, each answered: the alert and the type.
    async fn posts(&mut self, i: &Inputs, now: i64) -> Vec<(String, Kind)> {
        let e = evaluate(i, &self.previous, now);
        self.previous = e.next.clone();
        let mut changes = std::mem::take(&mut self.undelivered);
        changes.extend(e.changes.iter().cloned());
        tick(&mut self.courier, Some((&changes, &e.verdict)), now);
        while !self.courier.in_flight.is_empty() {
            let a = self.courier.answer().await;
            if let Sent::Notify { doc, change_ms, .. } = a.sent {
                self.previous
                    .delivered(&doc.alert, change_ms, a.at_ms, a.error);
            }
        }
        let mut posts = Vec::new();
        while let Ok(g) = self.got.try_recv() {
            let doc: NotifyDoc = serde_json::from_slice(&g.body).unwrap();
            posts.push((doc.alert, doc.kind));
        }
        posts
    }
}

// alerts::nothing_live_is_told. Property: no live relay for 10 min is one message, and its end is one, whatever the
// number of relays to ask: with one relay, and with a relay that is blocked or added while the alert fires. Source of
// truth: docs/spec/flow.md#sent, the requests that the receiver read.
#[tokio::test]
async fn nothing_live_is_told() {
    let live = |live| Inputs {
        live: Some(live),
        ..calm()
    };
    let one = |kind| vec![("NothingLive".to_owned(), kind)];
    let mut seen = Vec::new();
    let cases = [(2, 2), (1, 1), (2, 1), (1, 2)];
    for (first, then) in cases {
        let mut host = Host::new(Notify::Action).await;
        let mut posts = Vec::new();
        for (minute, relays) in [
            (0, (0, first)),
            (10, (0, first)),
            (11, (0, then)),
            (12, (1, then)),
        ] {
            posts.push(host.posts(&live(relays), NOW + minute * 60_000).await);
        }
        seen.push(posts);
    }
    let want = [
        Vec::new(),
        one(Kind::Firing),
        Vec::new(),
        one(Kind::Resolved),
    ];
    assert_eq!(seen, cases.map(|_| want.to_vec()), "{cases:?}");
}

// alerts::live_that_stands_still_is_told. Property: when every write of live is refused while the engine answers, the lag
// grows by a minute in each minute: one message goes out once it was above 30 min for 5 min, one at its end, and the
// heartbeat stops between the two; a tick that did not read the lag ends nothing. A lag that comes back before 30 min
// gives no message, and an engine that was down for 40 min gives its own alone, although the copies that waited for it
// are as old when it answers again. Source of truth: docs/spec/flow.md#alerts (`LiveStopped`) and #one-message, the
// requests that the receivers read.
#[tokio::test]
async fn live_that_stands_still_is_told() {
    type At = fn(i32) -> Inputs;
    let refused: At = |minute| Inputs {
        live_lag_p95_s: match minute {
            50 => None,
            0..60 => Some(60.0 * f64::from(minute)),
            _ => Some(0.3),
        },
        ..calm()
    };
    let slow: At = |minute| Inputs {
        live_lag_p95_s: Some(if minute < 30 {
            60.0 * f64::from(minute)
        } else {
            0.3
        }),
        ..calm()
    };
    let engine_down: At = |minute| Inputs {
        engine_silent_ms: if minute < 41 {
            i64::from(minute) * 60_000
        } else {
            0
        },
        live_lag_p95_s: Some(if minute < 44 {
            60.0 * f64::from(minute)
        } else {
            0.3
        }),
        ..calm()
    };
    let (firing, resolved) = (Kind::Firing, Kind::Resolved);
    let to = |last: i32| (0..=last).step_by(5);
    for (at, told, beats) in [
        (
            refused,
            vec![(36, "LiveStopped", firing), (60, "LiveStopped", resolved)],
            to(35).chain([60, 65]).collect::<Vec<i32>>(),
        ),
        (slow, vec![], to(65).collect()),
        (
            engine_down,
            vec![(2, "EngineDown", firing), (41, "EngineDown", resolved)],
            [0].into_iter().chain((41..=65).step_by(5)).collect(),
        ),
    ] {
        let (heartbeat, _seen) = receiver(Answering::Status(200)).await;
        let mut host = Host::new(Notify::Action).await;
        host.courier = sending(Notify::Action, Some(host.url.clone()), Some(heartbeat));
        let (mut posts, mut beat) = (Vec::new(), Vec::new());
        for minute in 0..=65 {
            let now = NOW + i64::from(minute) * 60_000;
            let sent = host.posts(&at(minute), now).await;
            posts.extend(sent.into_iter().map(|(alert, kind)| (minute, alert, kind)));
            let last = host.courier.beat.as_ref().unwrap();
            beat.extend((last.at_ms == now).then_some(minute));
        }
        let told = told
            .into_iter()
            .map(|(at, name, kind)| (at, name.to_owned(), kind));
        assert_eq!(posts, told.collect::<Vec<_>>());
        assert_eq!(beat, beats);
    }
}

// alerts::the_end_goes_where_the_start_went. Property: the end of an alert is a message exactly when its start was one,
// also when maintain starts again with another `[alerts] notify`: `LiveLagHigh`, no message by itself, fires through that
// start. Source of truth: docs/spec/flow.md#sent, the requests that the receiver read.
#[tokio::test]
async fn the_end_goes_where_the_start_went() {
    let lag = |s| Inputs {
        live_lag_p95_s: Some(s),
        ..calm()
    };
    let one = |kind| vec![("LiveLagHigh".to_owned(), kind)];
    let none = Vec::new;
    let mut seen = Vec::new();
    let cases = [
        (Notify::All, Notify::Action),
        (Notify::Action, Notify::All),
        (Notify::Action, Notify::Action),
        (Notify::All, Notify::All),
    ];
    for (before, after) in cases {
        let mut host = Host::new(before).await;
        assert_eq!(host.posts(&lag(9.0), NOW).await, none());
        let start = host.posts(&lag(9.0), NOW + 300_000).await;
        host.starts_again(after);
        let again = host.posts(&lag(9.0), NOW + 310_000).await;
        seen.push([start, again, host.posts(&lag(1.0), NOW + 320_000).await]);
    }
    let (start, end) = (|| one(Kind::Firing), || one(Kind::Resolved));
    let want = [
        [start(), none(), end()],
        [none(), start(), end()],
        [none(), none(), none()],
        [start(), none(), end()],
    ];
    assert_eq!(seen, want, "{cases:?}");
}

// notify_has_no_relay_bytes. Property: with secret markers in the path and the query of a relay URL, in its last error (a
// NOTICE text with control and bidirectional characters) and in its invalid counts, the bodies of a forced
// `SeenOnNoOtherHigh` (that relay at 61%) and a forced `BackupLate`, read from the rows in PostgreSQL, hold no byte of
// any of them and name the relay by its host and its id; nor does the answer of each request, nor the `Debug` of the targets, hold a byte of
// the target URL. Source of truth: docs/spec/security.md#outbound (a relay by id and host only, no Nostr bytes), the
// markers written here.
#[tokio::test]
async fn notify_has_no_relay_bytes() {
    let db = TempDb::new().await;
    stopped(&db, Role::Census).await;
    stopped(&db, Role::Maintain).await;
    stopped(&db, Role::Serve).await;
    let hostile = hostile_relay(&db).await;
    let marked = canonical_relay(
        &db,
        "wss://chosen.example.net/marker-path-81e0?marker-query=1",
    )
    .await;
    row::upsert(db.postgres(), &governor(NOW, Some(part(NOW))))
        .await
        .unwrap();
    let mut coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let rows = read(&mut coordination, at(NOW)).await.unwrap();
    let relays = coordination.relay_statuses().await.unwrap();
    let beside = Beside {
        backup: Some(Backup {
            age_ms: Some(27 * 3_600_000),
            none_done: false,
            moves: false,
            chain_bad: None,
            record_bad: 0,
            late_proof: None,
        }),
        ..with_others(asked(&relays))
    };
    let i = inputs(&rows, &relays, &derived(), &beside, NOW).unwrap();
    let e = evaluate(&i, &Previous::default(), NOW);
    let names: Vec<&str> = e.changes.iter().map(|c| c.rule.name).collect();
    assert_eq!(names, ["SeenOnNoOtherHigh", "BackupLate"]);
    let (url, mut got) = receiver(Answering::Status(503)).await;
    let mut c = courier_of_all(Some(url.clone()), Some(url));
    tick(&mut c, Some((&e.changes, &e.verdict)), NOW);
    let mut texts = vec![format!("{:?}", c.targets)];
    for _ in 0..3 {
        let a = c.answer().await;
        texts.push(format!("{a:?}"));
        let g = got.recv().await.unwrap();
        texts.push(String::from_utf8(g.body).unwrap());
    }
    let text = texts
        .iter()
        .find(|t| t.contains("SeenOnNoOtherHigh") && t.contains("format"))
        .unwrap();
    assert!(
        text.contains(&format!(
            "chosen.example.net (relay {marked}): seen on no other 61.0%"
        )),
        "{text}"
    );
    let markers = [
        hostile.host(),
        "a%20b",
        "x=1",
        "\u{1b}[31mred",
        "\u{202e}",
        "bad\u{7}sig",
        "marker-path-81e0",
        "marker-query",
        "secret-path-7f3a",
        "secret-query-9c1e",
        "127.0.0.1",
    ];
    for t in &texts {
        for m in markers {
            assert!(!t.contains(m), "{m:?} in {t}");
        }
    }
}

/// A relay of the registry at `url` with a seen-on-no-other share of 61%; its id.
async fn canonical_relay(db: &TempDb, url: &str) -> i32 {
    use bigbrotr_store::pg::rows::relay_status::{self, Tick};
    let id = db
        .store()
        .relay_id(&bigbrotr_core::url::canonical(url).unwrap(), "operator")
        .await
        .unwrap()
        .0;
    let id = i32::try_from(id).unwrap();
    let tick = Tick {
        seen_on_no_other: Some(0.61),
        ..Tick::new(id)
    };
    relay_status::upsert_changed(
        db.postgres(),
        crate::status::tests::at(NOW - 5_000),
        &[tick],
    )
    .await
    .unwrap();
    id
}

// key_file_rules (in process; the exit 2 of the role: tests/config.rs). Property: a target file that is missing, or
// holds no line, is a target that is off; a file with one http:// or https:// URL is on; a line that is no such URL (a
// scheme of its own, two words, no host), a group-readable file, a FIFO and a file over 4 KiB are refused, with a
// reason that names the variable and the file and holds no byte of the line. Source of truth:
// docs/spec/security.md#secrets (one `http://` or `https://` URL, the file rules), the files written here.
#[test]
fn targets_load_under_the_file_rules() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("bigbrotr-alert-targets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, text: &str, mode: u32| {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
        path
    };
    let load = |path: &std::path::Path| {
        let path = path.to_str().unwrap().to_owned();
        Targets::load(move |v| (v == NOTIFY_FILE).then(|| path.clone()))
    };
    let on = load(&write("on", "https://hooks.example.com/marker-on\n", 0o600)).unwrap();
    assert!(on.notify.is_some() && on.heartbeat.is_none());
    assert_eq!(
        format!("{on:?}"),
        "Targets { notify: Some(notify), heartbeat: None }"
    );
    for off in [dir.join("missing"), write("empty", "\n", 0o600)] {
        assert!(load(&off).unwrap().notify.is_none(), "{}", off.display());
    }
    let fifo = dir.join("fifo");
    if !fifo.exists() {
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::set_permissions(&fifo, PermissionsExt::from_mode(0o600)).unwrap();
    for path in [
        write("scheme", "ftp://marker.example.com/x\n", 0o600),
        write("words", "https://marker.example.com/a https://b\n", 0o600),
        write("nohost", "https:///marker\n", 0o600),
        write("group", "https://marker.example.com/x\n", 0o640),
        write(
            "large",
            &format!("https://marker.example.com/{}\n", "x".repeat(4100)),
            0o600,
        ),
        fifo,
    ] {
        let why = load(&path).unwrap_err();
        assert!(
            why.contains(NOTIFY_FILE) && why.contains(path.to_str().unwrap()),
            "{why}"
        );
        assert!(!why.contains("marker"), "{why}");
    }
}

// notify_has_no_secrets. Property: a target URL with a secret in its path, its query and its user info never shows in
// the `Debug` of the targets or of the courier's answers, nor in the error of a request that a target answers with 503,
// that a closed port refuses, or that no URL file allows (a target that is off sends nothing); a body carries no byte
// of either URL. Source of truth: docs/spec/security.md#secrets (a failed request names the target and the HTTP status
// only; `notify_url` is a credential), the URLs written here.
#[tokio::test]
async fn notify_has_no_secrets() {
    let (answering, mut got) = receiver(Answering::Status(503)).await;
    let closed = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let secret = |port: u16| -> Uri {
        format!(
            "http://user-7c1d:pass-4e2a@127.0.0.1:{port}/secret-path-7f3a?token=secret-query-9c1e"
        )
        .parse()
        .unwrap()
    };
    let mut i = calm();
    i.scrub_failed = Some(1);
    let e = evaluate(&i, &Previous::default(), NOW);
    let mut texts = Vec::new();
    for (notify, heartbeat) in [
        (Some(secret(answering.port_u16().unwrap())), None),
        (Some(secret(closed)), Some(secret(closed))),
    ] {
        let mut c = courier(notify, heartbeat);
        texts.push(format!("{:?}", c.targets));
        tick(&mut c, Some((&e.changes, &e.verdict)), NOW);
        let a = c.answer().await;
        assert!(a.error.is_some());
        texts.push(format!("{a:?}"));
    }
    texts.push(String::from_utf8(got.recv().await.unwrap().body).unwrap());
    let off = courier(None, None);
    assert_eq!(
        format!("{:?}", off.targets),
        "Targets { notify: None, heartbeat: None }"
    );
    assert!(
        texts.iter().any(|t| t.contains("HTTP 503"))
            && texts.iter().any(|t| t.contains("no answer"))
    );
    for t in &texts {
        for m in [
            "user-7c1d",
            "pass-4e2a",
            "secret-path-7f3a",
            "secret-query-9c1e",
            "127.0.0.1",
        ] {
            assert!(!t.contains(m), "{m:?} in {t}");
        }
    }
}
