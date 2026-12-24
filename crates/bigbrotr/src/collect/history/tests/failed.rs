//! A window whose session failed its check, through the role (docs/spec/collect.md#history-wait).

use super::super::Revisit;
use super::asks::{next_report, rows, runner_alone, whole_step, write_class};
use super::*;

const SEP_1: u64 = OCT_1 - 30 * 86_400;

/// The closed NEG sessions of `relay` in order, each with the second that it asked from.
async fn asked(db: &TempDb, relay: RelayId) -> Vec<(String, u64)> {
    db.clickhouse()
        .query(
            "SELECT toString(status), JSONExtractUInt(filter, 'since') FROM sessions FINAL \
             WHERE relay = ? AND method = 'neg' AND status != 'open' ORDER BY id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap()
}

/// The history cursor of `relay`.
async fn cursor(db: &TempDb, relay: RelayId) -> Option<i64> {
    db.postgres()
        .query_opt(
            "SELECT pos FROM cursor WHERE relay = $1 AND stream = 'history'",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .and_then(|r| r.get(0))
}

// failed::other_windows_first (#2513). Property: a relay whose session of 2023-11 fails its check twice finishes its
// other months first, and the failed month is asked again only after them; its cursor stays above the failed month, so
// a role that starts again asks that month and nothing else, and then moves the cursor below it. The tap gives the
// first two ends of 2023-11, the one month with a need list, as `inconsistent`. Restart: a clean stop after the second
// failure loses the wait, which is in RAM, and not the window. Oracles: `sessions FINAL` and `cursor` read with SQL of
// this test; docs/spec/collect.md#history-wait, #recovery-windows (the cursor).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_windows_first() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(1),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let r = relays[0].0;
    let wiring = Wiring {
        step_s: 60,
        fail_first: vec![(r, Status::Inconsistent), (r, Status::Inconsistent)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, SEP_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the second failed session", || async {
        let ended = &tapped.lock().unwrap().ended;
        ended.iter().filter(|e| e.1 == Status::Inconsistent).count() == 2
    })
    .await;
    let steps = role.steps();
    role.stop().await;
    let row = |status: &str, month| (status.to_owned(), month);
    let mut want = vec![
        row("ok", DEC_1),
        row("inconsistent", NOV_1),
        row("ok", OCT_1),
        row("ok", SEP_1),
        row("inconsistent", NOV_1),
    ];
    assert_eq!(asked(&db, r).await, want);
    assert_eq!(cursor(&db, r).await, i64::try_from(DEC_1).ok());

    let wiring = Wiring {
        step_s: 60,
        first_step: steps,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, SEP_1, wiring).await;
    role.until("2023-11 covered", || async {
        cursor(&db, r).await == i64::try_from(NOV_1).ok()
    })
    .await;
    role.stop().await;
    want.push(row("ok", NOV_1));
    assert_eq!(asked(&db, r).await, want);
}

// failed::refused_size_window_waits_too. Property: the paged walk of a `refused_size` window that fails its check makes
// that window a failed one of the NIP-77 relay: its older months get their NIP-77 sessions first, and the window its
// second walk after them, which covers it. A NIP-77 replay relay with `max_sync` 0 refuses every set that is not empty;
// all its events are of 2023-12, and the tap gives its first walk as `violation`. Oracles: `sessions FINAL` read with
// SQL; docs/spec/collect.md#history-wait, #history-asks; the windows by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_size_window_waits_too() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(10, START_S - 660),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77 {
            max_sync: 0,
            ..Nip77::default()
        })],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let r = relays[0].0;
    write_class(&db, r, Class::Nip77).await;
    let wiring = Wiring {
        plan_net: true,
        step_s: 60,
        fail_walk: vec![(r, Status::Violation)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, OCT_1, wiring).await;
    role.until("2023-12 covered", || async {
        rows(&db, r)
            .await
            .iter()
            .any(|(method, status, ..)| method == "req" && status == "ok")
    })
    .await;
    role.stop().await;
    let got: Vec<(String, String)> = rows(&db, r)
        .await
        .into_iter()
        .map(|(method, status, ..)| (method, status))
        .collect();
    let want = [
        ("neg", "refused_size"),
        ("req", "violation"),
        ("neg", "ok"),
        ("neg", "ok"),
        ("req", "ok"),
    ];
    assert_eq!(got, want.map(|(m, s)| (m.to_owned(), s.to_owned())));
}

/// The row of a closed session of `relay` that asked from `since`.
fn closed(
    id: u64,
    relay: RelayId,
    method: SessionMethod,
    (since, t_from, t_to): (u64, u64, u64),
    started_ms: u64,
    status: Status,
) -> SessionRow {
    let started_ms = i64::try_from(started_ms).unwrap();
    SessionRow {
        id: SessionId(id),
        relay,
        access: bigbrotr_core::Access::Anon,
        method,
        filter: format!("{{\"since\":{since}}}"),
        t_from,
        t_to,
        started_ms,
        ended_ms: started_ms + 1_000,
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 0,
        rejected: Vec::new(),
        unserved: Vec::new(),
        tls: false,
        status,
        compared: 0,
        missing_known: 0,
    }
}

// failed::no_cursor_after_a_restart (#2513). Property: a relay whose first session, on its newest window, failed its
// check has no cursor, whatever it covered below; a start then asks the newest window again, also when an older window
// was refused. A relay with the same rows whose covered window is that of two live recoveries, which overlap, had its
// first session refused: it gets nothing above the refused window. Both covered 2023-11 and were refused at its bottom.
// Oracles: the rows written here; docs/spec/collect.md#history-wait, #recovery-windows (the top of a range with no
// cursor).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_cursor_after_a_restart() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77::default()); 2],
        served_log: None,
    })
    .await
    .unwrap();
    let (mut runner, _reports, relays) = runner_alone(&db, &net, Some(OCT_1)).await;
    let (failed, recovered) = (relays[0], relays[1]);
    let start_ms = START_S * 1_000;
    let mut epoch = testkit::epoch(1);
    let mut id = 1 << 40;
    let mut push = |relay, method, window, started_ms, status| {
        id += 1;
        epoch.push_session(closed(id, relay, method, window, started_ms, status));
    };
    for relay in [failed, recovered] {
        write_class(&db, relay, Class::Nip77).await;
        push(
            relay,
            SessionMethod::Neg,
            (NOV_1, NOV_1, DEC_1),
            start_ms - 60_000,
            Status::Ok,
        );
        push(
            relay,
            SessionMethod::Neg,
            (OCT_1, NOV_1, NOV_1),
            start_ms - 30_000,
            Status::RefusedAge,
        );
    }
    let middle = NOV_1 + 15 * 86_400;
    for (since, t_to) in [(NOV_1, middle + 120), (middle, DEC_1)] {
        // A live recovery starts inside the second of its `t_to`.
        push(
            recovered,
            SessionMethod::Req,
            (since, t_to, t_to),
            t_to * 1_000 - 500,
            Status::Interrupted,
        );
    }
    let mut writer = db.writer().await;
    let start_ms = i64::try_from(start_ms).unwrap();
    testkit::seal(&mut epoch, start_ms, start_ms);
    writer.commit(&epoch).await.unwrap();

    runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
    runner.parts.credit.set(64 << 20);
    whole_step(&mut runner).await;
    // The recent window of the other relay is a revisit, which is no part of the range.
    let history = runner.runs.values().filter(|r| r.revisit.is_none());
    let runs: Vec<(RelayId, Window)> = history.map(|r| (r.relay, r.window)).collect();
    // By NIP-77 up to 10 minutes before the clock (docs/spec/collect.md#settled-top).
    let newest = Window {
        t_from: DEC_1,
        t_to: SETTLED,
    };
    assert_eq!(runs, [(failed, newest)]);
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// Property: the runner gives the wait an `ok` revisit as a revisit, so the wait that a failed month gave before it goes on.
// The two sessions are of the actor, and the test gives the first one the end of a failed check. Oracles:
// docs/spec/collect.md#history-wait; the first wait of `core::retry::violation`, 15 min ± 20%.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ok_revisit_ends_no_wait() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let (mut runner, mut reports, relays) = runner_alone(&db, &net, Some(OCT_1)).await;
    let r = relays[0];
    runner.now = UNIX_EPOCH + Duration::from_secs(START_S);
    runner.parts.credit.set(64 << 20);
    let november = Window {
        t_from: NOV_1,
        t_to: DEC_1,
    };
    let recent = Window {
        t_from: START_S - 48 * 3_600,
        t_to: START_S,
    };
    let revisit = Revisit {
        window: recent,
        at: START_S,
        walks: None,
        pages: 0,
    };
    for (window, revisit) in [(november, None), (recent, Some(revisit))] {
        let failed = revisit.is_none();
        let class = (Class::Nip77, Class::Nip77);
        let local = Some(Vec::new());
        let charge = Charge::default();
        assert!(
            runner
                .launch(r, window, class, local, charge, revisit)
                .await
        );
        let mut end = loop {
            if let Report::SessionEnd(e) = next_report(&mut reports).await
                && e.method == Method::Neg
            {
                break e;
            }
        };
        assert_eq!((end.status, end.window), (Status::Ok, window));
        if failed {
            end.status = Status::Violation;
            end.window.t_from = end.window.t_to;
        }
        runner.finish(end.session, end).await;
        let minutes = |m: u64| START_S * 1_000 + m * 60_000;
        assert!(runner.ladder.waits(r, minutes(12) - 1), "failed: {failed}");
        assert!(!runner.ladder.waits(r, minutes(18)));
    }
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}
