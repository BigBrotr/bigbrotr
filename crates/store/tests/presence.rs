//! What a relay has, from the write to the answer: the two tables `copy_changes` and `readings`, written by the chain
//! and stopped at each of its steps, and the views that say of an event where it is.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{
    Access, Event, EventId, Kind, KindPolicy, KindRuns, Level, Method, Received, RelayId, Window,
};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::migrations::Target;
use bigbrotr_store::presence::{self, Copy};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{
    Epoch, Judged, Looked, LookedAt, PresenceChange, Reading, ReadingRows, Stop, What,
};
use bigbrotr_store::{Error, Store};
use futures_util::{Stream, TryStreamExt};

/// 2026-12-09 12:00:00 UTC.
const NOON: i64 = 1_796_817_600_000;
const HOUR: i64 = 3_600_000;
/// The hours from `NOON` to the last one of 2299, the end of a loss that is still open: the engine knows no later time.
const OPEN: i64 = 2_393_603;

/// The tables of one epoch in the order in which the chain writes them, and the transaction that ends it.
const STEPS: [&str; 7] = [
    "relay_urls",
    "by_arrival",
    "events",
    "copy_changes",
    "ids",
    "readings",
    "batch",
];

fn copy(e: &Event, relay: RelayId, method: Method, recv_ms: i64) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let permit = Pool::new(len, 0, 0).try_take(PoolKind::Live, len);
    let received = Received {
        relay,
        method,
        access: Access::Anon,
        raw: raw.into(),
        recv_ms,
        permit: permit.unwrap(),
    };
    admit(&received, &KindPolicy::all(Level::Full), 1 << 20, |_| None).unwrap()
}

/// The copies of `relay` in `window`, the newest first.
fn copies_in(
    store: &Store,
    relay: RelayId,
    window: Window,
    kinds: &KindRuns,
) -> impl Stream<Item = Result<Copy, Error>> + use<> {
    let below = (window.t_to, EventId([0; 32]));
    presence::copies(store, relay, window.t_from, below, kinds)
}

async fn relays(db: &TempDb, n: usize) -> Vec<RelayId> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("wss://relay{i}.example.com")).unwrap();
        out.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    out
}

fn around(events: &[Event]) -> Window {
    let times = || events.iter().map(|e| e.created_at);
    Window {
        t_from: times().min().unwrap(),
        t_to: times().max().unwrap() + 1,
    }
}

fn reading(relay: RelayId, window: Window, end: End, started_ms: i64) -> Reading {
    Reading {
        relay,
        started_ms,
        ended_ms: started_ms + 60_000,
        of: What::past(window, end, None, Judged::default()),
        access: Access::Anon,
        kinds: KindRuns::all(),
        received: 0,
        rejected: vec![("bad_sig".to_owned(), 1)],
        bytes: 1_000,
    }
}

fn change(e: &Event, seq: u16, noticed_ms: i64) -> PresenceChange {
    PresenceChange {
        created_at: e.created_at,
        id: e.id,
        kind: e.kind,
        pubkey: Some(e.pubkey),
        seq,
        method: Method::Req,
        noticed_ms,
    }
}

fn seal(mut epoch: Epoch, at_ms: i64) -> Epoch {
    testkit::seal(&mut epoch, at_ms, at_ms);
    epoch
}

async fn number(db: &TempDb, sql: &str) -> u64 {
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

/// `None`: the view has no row for the relay.
async fn answer(
    db: &TempDb,
    relay: usize,
    e: &Event,
    at_ms: i64,
) -> Option<(String, String, String)> {
    let url = canonical(&format!("wss://relay{relay}.example.com")).unwrap();
    let id = hex::encode(e.id.0);
    let sql = format!(
        "SELECT state, ifNull(reason, ''), ifNull(cause, '') FROM bigbrotr.event_copies(relay = '{}', id = '{id}', \
         at = fromUnixTimestamp64Milli({at_ms}, 'UTC'), event = (SELECT facts FROM bigbrotr.event_facts(id = '{id}')))",
        url.as_str()
    );
    let sql = Target {
        database: db.name().to_owned(),
    }
    .statement(&sql);
    db.clickhouse().query(&sql).fetch_optional().await.unwrap()
}

// Property: whatever step a kill stops the chain at, the disk never says more than was written: no copy without its
// body, and no reading before the copies that it speaks for. The next start and the same work once more give the record
// of a run with no kill. Source of truth: the rows that were sent, counted here.
#[tokio::test]
async fn a_kill_at_each_write_leaves_nothing_that_is_not_true() {
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 2).await;
    let all = synthetic(20 * STEPS.len());
    for (n, (step, events)) in (1..).zip(STEPS.into_iter().zip(all.chunks(20))) {
        let window = around(events);
        let vanished = &events[0];
        let work = |number: u64| {
            let mut epoch = testkit::epoch(number);
            for e in events {
                epoch.push(copy(e, relays[0], Method::Req, NOON), Seen::New);
            }
            let read = reading(relays[0], window, End::Complete, NOON + HOUR);
            let gone = change(vanished, 1, NOON + HOUR);
            epoch.push_reading(ReadingRows::new(&read, &[gone]).unwrap());
            seal(epoch, NOON + 2 * HOUR)
        };
        let ids: Vec<String> = events
            .iter()
            .map(|e| format!("unhex('{}')", hex::encode(e.id.0)))
            .collect();
        let ids = format!("id IN ({})", ids.join(","));
        let lone = format!(
            "SELECT count() FROM copy_changes WHERE {ids} AND (created_at, id) NOT IN (SELECT created_at, id FROM events)"
        );
        let read = format!(
            "SELECT count() FROM readings FINAL WHERE created_from = {} AND created_to = {}",
            window.t_from, window.t_to
        );
        let copies = format!("SELECT uniqExact(id, change_number) FROM copy_changes WHERE {ids}");

        match step {
            "batch" => db.refuse_insert_postgres(step).await,
            "relay_urls" if n > 1 => {}
            _ => db.revoke_insert(step).await,
        }
        let mut writer = db.writers().await.bulk;
        let mut epoch = work(0);
        let done = testkit::commit(&mut writer, &mut epoch).await;
        assert!(done.is_err(), "{step}: the commit passed");
        drop(writer);
        assert_eq!(number(&db, &lone).await, 0, "{step}: a copy with no body");
        if number(&db, &read).await > 0 {
            assert_eq!(number(&db, &copies).await, 21, "{step}: a reading alone");
        }

        match step {
            "batch" => db.allow_insert_postgres(step).await,
            _ => db.grant_insert(step).await,
        }
        let mut writer = db.writers().await.bulk;
        writer.complete_journal().await.unwrap();
        assert_eq!(
            number(&db, &lone).await,
            0,
            "{step}: a copy after the start"
        );
        testkit::commit(&mut writer, &mut work(0)).await.unwrap();
        let got = (number(&db, &copies).await, number(&db, &read).await);
        assert_eq!(got, (21, 1), "{step}: after the same work once more");
        let known = copies_in(db.store(), relays[0], window, &KindRuns::all());
        let mut known: Vec<Copy> = known.try_collect().await.unwrap();
        known.retain(|c| events.iter().any(|e| e.id == c.id));
        let gone: Vec<&Copy> = known.iter().filter(|c| c.seq % 2 == 1).collect();
        assert_eq!(known.len(), 20, "{step}");
        assert_eq!((gone.len(), gone[0].id), (1, vanished.id), "{step}");
    }
}

// Property: a copy that vanished where the reading did not look is refused: below where it got to, at the edge of its
// window, in a second that the relay did not show whole, of a kind that it did not ask, and by one that heard live. What is
// there again needs no proof. Source of truth: the cases by hand.
#[test]
fn only_a_reading_that_looked_says_that_a_copy_vanished() {
    let e = &synthetic(1)[0];
    let at = e.created_at;
    let window = |t_from, t_to| Window { t_from, t_to };
    let of = |window, end| reading(RelayId(7), window, end, NOON);
    let short = |reached| End::Short {
        reached,
        reason: Reason::TurnOver,
    };
    let unread = |second| {
        let mut r = of(window(0, at + 1), End::Complete);
        if let What::Past { judged, .. } = &mut r.of {
            judged.unread = vec![second];
        }
        r
    };
    let kind = |first: u16| Reading {
        kinds: [Kind(first)].into_iter().collect(),
        ..of(window(at, at + 1), End::Complete)
    };
    let gone = change(e, 1, NOON);
    for (reading, is_taken, case) in [
        (of(window(at, at + 1), End::Complete), true, "whole"),
        (of(window(0, at + 1), short(at)), true, "as far as it got"),
        (of(window(0, at + 1), short(at + 1)), false, "below that"),
        (of(window(0, at), End::Complete), false, "at the edge"),
        (unread(at - 1), true, "beside a second not shown whole"),
        (unread(at), false, "in that second"),
        (kind(e.kind.0), true, "its kind"),
        (kind(e.kind.0 + 1), false, "another kind"),
        (live(), false, "live"),
    ] {
        assert_eq!(
            ReadingRows::new(&reading, &[gone]).is_ok(),
            is_taken,
            "{case}"
        );
        let again = PresenceChange { seq: 2, ..gone };
        assert!(ReadingRows::new(&reading, &[again]).is_ok(), "{case}");
    }
}

fn live() -> Reading {
    live_from(RelayId(7), NOON)
}

fn live_from(relay: RelayId, started_ms: i64) -> Reading {
    Reading {
        of: What::Live(Stop::Open),
        ..reading(relay, Window::EMPTY, End::Complete, started_ms)
    }
}

// Property: a reading says an end only when one was seen. One that goes on is `open`, without a reason, and so it stays after
// a kill; one that read all is complete, whatever stopped it there. Source of truth: the cases by hand.
#[tokio::test]
async fn a_reading_says_only_the_end_that_was_seen() {
    let db = TempDb::new().await;
    let relay = relays(&db, 1).await[0];
    let window = Window {
        t_from: 1_000,
        t_to: 9_000,
    };
    let past = |reached, stop| What::Past {
        listed: None,
        window,
        reached,
        stop,
        judged: Judged::default(),
    };
    let lost = Stop::Short(Reason::ConnectionLost);
    let cases = [
        (What::Live(Stop::Open), "open", ""),
        (What::Live(lost), "interrupted", "connection-lost"),
        (What::Live(Stop::Whole), "complete", ""),
        (past(5_000, Stop::Open), "open", ""),
        (past(5_000, lost), "interrupted", "connection-lost"),
        (past(1_000, Stop::Open), "complete", ""),
        (past(1_000, lost), "complete", ""),
    ];
    let mut epoch = testkit::epoch(0);
    for (n, (of, ..)) in (0..).zip(&cases) {
        let r = Reading {
            of: of.clone(),
            ..live_from(relay, NOON + n * HOUR)
        };
        epoch.push_reading(ReadingRows::new(&r, &[]).unwrap());
    }
    let mut writer = db.writers().await.bulk;
    testkit::commit(&mut writer, &mut seal(epoch, NOON + 9 * HOUR))
        .await
        .unwrap();
    let sql = "SELECT toString(outcome), toString(reason) FROM readings ORDER BY started_at";
    let rows: Vec<(String, String)> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    let said = cases.map(|(_, outcome, reason)| (outcome.to_owned(), reason.to_owned()));
    assert_eq!(rows, said);
}

// Property: an event that comes from a relay needs a row when it vanished there before, when it was only announced and is
// served now, and when a login was needed and is not now; else the record says it already. Source of truth: the cases by hand.
#[test]
fn what_comes_again_needs_a_row_only_when_it_is_news() {
    use Access::{Anon, Auth};
    use Method::{Live, Neg, Req};
    let e = &synthetic(1)[0];
    for (seq, had, is_only_announced, method, access, want) in [
        (0, Anon, false, Live, Anon, None),
        (0, Anon, false, Neg, Auth, None),
        (2, Anon, true, Neg, Anon, None),
        (2, Anon, true, Req, Anon, Some(2)),
        (0, Auth, false, Req, Auth, None),
        (0, Auth, false, Live, Anon, Some(0)),
        (1, Anon, false, Neg, Anon, Some(2)),
        (3, Auth, true, Live, Auth, Some(4)),
        (u16::MAX, Anon, false, Live, Anon, None),
    ] {
        let copy = Copy {
            created_at: e.created_at,
            id: e.id,
            kind: e.kind,
            seq,
            noticed_ms: NOON,
            access: had,
            is_only_announced,
        };
        assert_eq!(
            copy.came(method, access),
            want,
            "{copy:?} {method:?} {access:?}"
        );
    }
}

// Property: an event that vanished from a relay and comes back by live is there again from that moment; one that was there
// all the time gets no second row; another relay says nothing of this one. Source of truth: the script, by hand.
#[tokio::test]
async fn live_brings_back_what_had_vanished() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 2).await;
    let events = synthetic(4);
    let [back, there, new, elsewhere] = &events[..] else {
        unreachable!()
    };
    let mut writers = db.writers().await;
    let mut past = testkit::epoch(0);
    for e in [back, there] {
        past.push(copy(e, relay[0], Method::Req, NOON), Seen::New);
    }
    past.push(copy(elsewhere, relay[1], Method::Req, NOON), Seen::New);
    let gone = |e, of| {
        let r = reading(of, around(&events), End::Complete, NOON + HOUR);
        ReadingRows::new(&r, &[change(e, 1, NOON + HOUR)]).unwrap()
    };
    let mut looked = testkit::epoch(0);
    looked.push_reading(gone(back, relay[0]));
    looked.push_reading(gone(elsewhere, relay[1]));
    for (epoch, at_ms) in [(past, NOON), (looked, NOON + 2 * HOUR)] {
        testkit::commit(&mut writers.bulk, &mut seal(epoch, at_ms))
            .await
            .unwrap();
    }

    let mut live = testkit::epoch(0);
    for e in &events {
        live.push(
            copy(e, relay[0], Method::Live, NOON + 3 * HOUR),
            Seen::Unsure,
        );
    }
    testkit::commit(&mut writers.live, &mut seal(live, NOON + 3 * HOUR))
        .await
        .unwrap();

    let copies = copies_in(db.store(), relay[0], around(&events), &KindRuns::all());
    let copies: Vec<Copy> = copies.try_collect().await.unwrap();
    let of = |e: &Event| {
        let copy = copies.iter().find(|c| c.id == e.id).unwrap();
        (copy.seq, copy.noticed_ms)
    };
    assert_eq!(of(back), (2, NOON + 3 * HOUR));
    assert_eq!(of(there), (0, NOON));
    assert_eq!(
        (of(new), of(elsewhere)),
        ((0, NOON + 3 * HOUR), (0, NOON + 3 * HOUR))
    );
    // Three came by the past, two of them vanished, and live brought one back and two that are new on this relay.
    let rows = number(&db, "SELECT count() FROM copy_changes").await;
    assert_eq!(rows, 3 + 2 + 3);
}

// Property: the answer for one event at one instant follows the last change up to then; with no change, the readings that
// looked; with none, nobody knows. Source of truth: the script of five relays, by hand.
#[tokio::test]
async fn an_event_is_where_its_last_change_says() {
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 5).await;
    let events = synthetic(3);
    let (e, window) = (&events[0], around(&events));
    let mut epoch = testkit::epoch(1);
    epoch.push(copy(e, relays[0], Method::Live, NOON), Seen::New);
    // Vanished, then there again.
    for (seq, hours) in [(1, 1), (2, 2), (3, 4)] {
        let r = reading(relays[0], window, End::Complete, NOON + hours * HOUR);
        let c = change(e, seq, NOON + hours * HOUR);
        epoch.push_reading(ReadingRows::new(&r, &[c]).unwrap());
    }
    // Never there; refused; not that far.
    let ends = [
        End::Complete,
        End::Short {
            reached: window.t_to,
            reason: Reason::Said(Closed::AuthRequired),
        },
        End::Short {
            reached: window.t_to,
            reason: Reason::ConnectionLost,
        },
    ];
    for (&relay, end) in relays[1..].iter().zip(ends) {
        let r = reading(relay, window, end, NOON + HOUR);
        epoch.push_reading(ReadingRows::new(&r, &[]).unwrap());
    }
    let mut writer = db.writers().await.bulk;
    testkit::commit(&mut writer, &mut seal(epoch, NOON + 5 * HOUR))
        .await
        .unwrap();

    let word = |state: &str, reason: &str, cause: &str| {
        Some((state.to_owned(), reason.to_owned(), cause.to_owned()))
    };
    let later = NOON + 5 * HOUR;
    let cases = [
        (0, NOON + HOUR / 2, word("found", "", "")),
        (
            0,
            NOON + HOUR + HOUR / 2,
            word("no_longer_found", "", "unexplained"),
        ),
        (0, NOON + 3 * HOUR, word("found", "", "")),
        (0, later, word("no_longer_found", "", "unexplained")),
        (1, NOON + HOUR / 2, word("not_checked", "not_asked", "")),
        (1, later, word("not_found", "", "")),
        (2, later, word("not_checked", "refused", "")),
        (3, later, word("not_checked", "not_asked", "")),
        // Nobody ever read it.
        (4, later, None),
    ];
    for (relay, at_ms, want) in cases {
        assert_eq!(
            answer(&db, relay, e, at_ms).await,
            want,
            "relay {relay} at {at_ms}"
        );
    }

    // The record lost that time, and the loss is open: no reading says anything of it, and a change still does.
    let lost = format!(
        "INSERT INTO not_read VALUES ({}, {}, [(0, 65535)], 0, fromUnixTimestamp64Milli({}), 'part lost', now64(3))",
        window.t_from,
        window.t_to,
        NOON + OPEN * HOUR
    );
    db.clickhouse().query(&lost).execute().await.unwrap();
    for (relay, want) in [
        (0, word("no_longer_found", "", "unexplained")),
        (1, word("not_checked", "not_provable", "")),
    ] {
        assert_eq!(answer(&db, relay, e, later).await, want, "relay {relay}");
    }
}

// Property: of a copy that is written twice the row that came first stands, whole, on both sides of a merge: what the
// record says of a past moment does not change. Source of truth: the two writes, by hand. The second one knows the author
// and an earlier time, as a copy that waited while the same one came again.
#[tokio::test]
async fn a_copy_written_twice_is_the_first() {
    const DAY: i64 = 24 * HOUR;
    let db = TempDb::without_fsync().await;
    let relays = relays(&db, 2).await;
    let e = &synthetic(1)[0];
    let mut writer = db.writers().await.bulk;
    let first = PresenceChange {
        pubkey: None,
        ..change(e, 0, NOON + 2 * HOUR)
    };
    for (number, c, day) in [(1, first, 0), (2, change(e, 0, NOON + HOUR), 3)] {
        let mut epoch = testkit::epoch(number);
        epoch.push(copy(e, relays[1], Method::Live, NOON), Seen::New);
        epoch.push_change(c, relays[0], Access::Anon);
        testkit::commit(&mut writer, &mut seal(epoch, NOON + 3 * HOUR + day * DAY))
            .await
            .unwrap();
    }
    let rows = "SELECT count() FROM copy_changes WHERE relay_url_id = 1";
    assert_eq!(number(&db, rows).await, 2);
    for when in ["before the merge", "after it"] {
        let row = "SELECT toString((toDate(f.insert_day), dateDiff('hour', toDateTime64('2026-12-09 12:00:00', 3, 'UTC'), \
                     f.noticed_at), hex(f.pubkey8))) \
                   FROM (SELECT min(first) AS f FROM copy_changes WHERE relay_url_id = 1 GROUP BY id)";
        let row: String = db.clickhouse().query(row).fetch_one().await.unwrap();
        assert_eq!(row, "('2026-12-09',2,'0000000000000000')", "{when}");
        for (at_ms, want) in [
            (NOON + HOUR + HOUR / 2, "not_checked"),
            (NOON + 3 * HOUR, "found"),
        ] {
            let (said, ..) = answer(&db, 0, e, at_ms).await.unwrap();
            assert_eq!(said, want, "{when}, at {at_ms}");
        }
        let merge = "OPTIMIZE TABLE copy_changes FINAL";
        db.clickhouse().query(merge).execute().await.unwrap();
    }
    assert_eq!(number(&db, rows).await, 1);
}

// Property: what a start reads back is what was written: each stretch once, as far as it got, and what live heard. A row
// written again as its reading goes on replaces the one before. Source of truth: the readings of the test.
#[tokio::test]
async fn a_start_reads_back_what_was_looked_at() {
    let db = TempDb::without_fsync().await;
    let relay = relays(&db, 1).await[0];
    let window = Window {
        t_from: 1_000,
        t_to: 9_000,
    };
    let mut writer = db.writers().await.bulk;
    let short = |reached| End::Short {
        reached,
        reason: Reason::TurnOver,
    };
    for (n, end) in (1..).zip([short(9_000), short(6_000), short(2_000)]) {
        let mut r = reading(relay, window, end, NOON);
        r.ended_ms = NOON + n * 60_000;
        if let What::Past { judged, .. } = &mut r.of {
            judged.unserved = u32::try_from(n).unwrap();
        }
        let mut epoch = testkit::epoch(0);
        epoch.push_reading(ReadingRows::new(&r, &[]).unwrap());
        testkit::commit(&mut writer, &mut seal(epoch, NOON + HOUR))
            .await
            .unwrap();
    }
    let nothing = reading(relay, window, short(9_000), NOON + HOUR);
    let live = Reading {
        of: What::Live(Stop::Short(Reason::ConnectionLost)),
        ..reading(relay, window, End::Complete, NOON + 2 * HOUR)
    };
    let begins = Reading {
        ended_ms: NOON + 4 * HOUR,
        ..live_from(relay, NOON + 4 * HOUR)
    };
    let mut epoch = testkit::epoch(0);
    for r in [&nothing, &live, &begins] {
        epoch.push_reading(ReadingRows::new(r, &[]).unwrap());
    }
    testkit::commit(&mut writer, &mut seal(epoch, NOON + 3 * HOUR))
        .await
        .unwrap();

    let looked: Vec<Looked> = presence::looked(db.store()).try_collect().await.unwrap();
    let at: Vec<LookedAt> = looked.iter().map(|l| l.at).collect();
    let read = Window {
        t_from: 2_000,
        t_to: 9_000,
    };
    let (from_ms, until_ms) = (live.started_ms, live.ended_ms);
    let want = [
        LookedAt::Read {
            window: read,
            started_ms: NOON,
            ended_ms: NOON + 3 * 60_000,
            not_given: 3,
        },
        LookedAt::Heard { from_ms, until_ms },
    ];
    assert_eq!(at, want);
    let of: BTreeSet<RelayId> = looked.iter().map(|l| l.relay).collect();
    assert_eq!(of, BTreeSet::from([relay]));
}

// Property: what a relay has is, for each event of the window, its last change, by `created_at` and id: when it was
// noticed first, `auth` only when no row of it came without auth, and announced only when no row of it was served; an
// import and another relay say nothing of it, in parts that no merge has joined. Only the rows of the relay leave
// ClickHouse. Source of truth: the same rows judged one by one here.
#[tokio::test]
async fn what_a_relay_has_is_the_last_change_of_each_event() {
    const FROM: u64 = 1_796_688_000;
    let db = TempDb::without_fsync().await;
    let stop = "SYSTEM STOP MERGES copy_changes";
    db.clickhouse().query(stop).execute().await.unwrap();
    // Per row: the event, its relay, `seq`, whether it was announced, whether behind a login, the run of an import.
    type Row = (u64, u32, u16, bool, bool, u16);
    let mut seed = 0x3023_u64;
    let mut draw = |n: u64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % n
    };
    let rows: Vec<Row> = (0..4_000)
        .map(|_| {
            let seq = u16::try_from(draw(3)).unwrap();
            let run = if draw(8) == 0 { 5 } else { 0 };
            (
                draw(400),
                1 + u32::from(draw(3) > 0),
                seq,
                draw(2) == 0,
                draw(2) == 0,
                run,
            )
        })
        .collect();
    let id = |n: u64| {
        let mut id = [0; 32];
        // The order of the ids is not that of the times.
        id[..8].copy_from_slice(&n.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_be_bytes());
        id
    };
    let (at, kind) = (
        |n: u64| FROM + n % 50,
        |n: u64| u16::try_from(n % 3).unwrap(),
    );
    for (part, rows) in rows.chunks(500).enumerate() {
        let values: Vec<String> = rows
            .iter()
            .zip(500 * part..)
            .map(|(&(n, relay, seq, is_neg, is_auth, run), ms)| {
                let method = match (run, is_neg) {
                    (1.., _) => "import",
                    (0, true) => "neg",
                    (0, false) => "req",
                };
                format!(
                    "({}, unhex('{}'), {relay}, {seq}, '{method}', {is_auth}, {run}, \
                     (20796, fromUnixTimestamp64Milli({NOON} + {ms}), ''), {})",
                    at(n),
                    hex::encode(id(n)),
                    kind(n)
                )
            })
            .collect();
        let sql = format!(
            "INSERT INTO copy_changes \
             (created_at, id, relay_url_id, change_number, method, with_auth, import_id, first, kind) VALUES {}",
            values.join(", ")
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }

    let window = Window {
        t_from: FROM + 5,
        t_to: FROM + 40,
    };
    let collect = db.store_as("collect").await;
    for (relay, kinds) in [
        (1, KindRuns::all()),
        (2, KindRuns::all()),
        (2, [Kind(0), Kind(2)].into_iter().collect()),
        (3, KindRuns::all()),
    ] {
        let mut want: BTreeMap<(u64, [u8; 32]), Copy> = BTreeMap::new();
        for (&(n, of, seq, is_neg, is_auth, run), ms) in rows.iter().zip(NOON..) {
            let asked = kinds.contains(Kind(kind(n)));
            if of != relay || run != 0 || !window.contains(at(n)) || !asked {
                continue;
            }
            let row = Copy {
                created_at: at(n),
                id: EventId(id(n)),
                kind: Kind(kind(n)),
                seq,
                noticed_ms: ms,
                access: if is_auth { Access::Auth } else { Access::Anon },
                is_only_announced: is_neg,
            };
            let last = want.entry((at(n), id(n))).or_insert(row);
            if seq > last.seq {
                *last = row;
            } else if seq == last.seq {
                last.is_only_announced &= is_neg;
                last.access = if is_auth { last.access } else { Access::Anon };
            }
        }
        let want: Vec<Copy> = want.into_values().rev().collect();
        assert_eq!(want.is_empty(), relay == 3);
        let got = copies_in(&collect, RelayId(relay), window, &kinds);
        let got: Vec<Copy> = got.try_collect().await.unwrap();
        assert_eq!(got, want, "{relay} {kinds:?}");
        // The same in pieces, each from under the last copy of the one before.
        for rows in [50, 211, 10_000] {
            let (mut got, mut below) = (Vec::new(), (window.t_to, EventId([0; 32])));
            loop {
                let span = (window.t_from, below);
                let (piece, is_cut) =
                    presence::newest(&collect, RelayId(relay), span, &kinds, rows)
                        .await
                        .unwrap();
                got.extend(piece);
                let Some(last) = got.last().filter(|_| is_cut) else {
                    break;
                };
                below = (last.created_at, last.id);
            }
            assert_eq!(got, want, "{relay} {kinds:?} by {rows}");
        }
    }
}

/// A row of `read_pieces`, as far as the test reads it.
#[derive(clickhouse::Row, serde::Deserialize)]
struct Piece {
    relay_url_id: u32,
    created_from: u64,
    created_to: u64,
    kinds: KindRuns,
}

// Property: a look says nothing of what was lost since, by kind and by time, and says all the rest: to whoever asks how much was
// read, and to collect, which reads it again, but for a month that an operator removed. One that began behind the loss says
// all. Source of truth: each loss and each look asked for each day and kind here.
#[tokio::test]
async fn a_look_says_nothing_of_what_was_lost() {
    type Runs = &'static [(u16, u16)];
    /// The days, the kinds, the hours between which a look was under way that says no more.
    type Loss = ((u64, u64), Runs, (i64, i64));
    const ALL: Runs = &[(0, 65_535)];
    const AGES: Runs = &[(1, 2), (4, 4), (6, 61), (63, 10_001), (10_003, 65_535)];
    const KINDS: [u16; 6] = [0, 1, 7, 8, 62, 30_000];
    // May 2020, in days since January 2020.
    const MAY: (u64, u64) = (121, 152);
    let day = |n: u64| 1_577_836_800 + n * 86_400;
    let at = |hour: i64| NOON + hour * HOUR;
    let losses: [Loss; 6] = [
        ((0, 100), AGES, (-900_000, 1)),
        // The floor rose.
        ((0, 200), AGES, (-900_000, 3)),
        ((0, 9_000), &[(7, 7), (9, 10_002)], (-900_000, 5)),
        // A part of one month was lost, with what was read of it from the second hour on.
        ((210, 220), ALL, (2, 4)),
        ((205, 300), &[(0, 1)], (4, 4)),
        // What nothing ended yet.
        ((140, 150), &[(62, 62)], (3, OPEN)),
    ];
    let windows = [(0, 90), (80, 215), (130, 400), (212, 218)];
    let asked: [Runs; 3] = [ALL, &[(0, 7)], &[(1, 1), (7, 8), (62, 62)]];
    let mut looks = Vec::new();
    for window in windows {
        for kinds in asked {
            looks.extend((0..7).map(|hour| (window, kinds, hour)));
        }
    }
    let db = TempDb::without_fsync().await;
    let rows = (1..).zip(&looks).map(|(relay, ((a, b), kinds, hour))| {
        let [from, to, started] = [day(*a), day(*b), at(*hour).unsigned_abs()];
        format!(
            "({relay}, fromUnixTimestamp64Milli({started}), 'past', {kinds:?}, {from}, {to}, {from}, \
             fromUnixTimestamp64Milli({}), 'complete')",
            started + 60_000
        )
    });
    let sql = format!(
        "INSERT INTO readings (relay_url_id, started_at, looks_at, kinds, created_from, created_to, read_back_to, ended_at, \
         outcome) VALUES {}",
        rows.collect::<Vec<_>>().join(", ")
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
    let rows = losses.iter().map(|((a, b), kinds, (from, until))| {
        let [from, until] = [at(*from).max(0), at(*until)];
        format!(
            "({}, {}, {kinds:?}, fromUnixTimestamp64Milli({from}), fromUnixTimestamp64Milli({until}), 'rule', now64(3))",
            day(*a),
            day(*b)
        )
    });
    let sql = format!(
        "INSERT INTO not_read VALUES {}",
        rows.collect::<Vec<_>>().join(", ")
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
    let by_hand = format!(
        "INSERT INTO prune_log (id, at, what, arg, state, updated) VALUES \
         (1, now64(3), 'months', '[202005]', 'done', fromUnixTimestamp64Milli({}))",
        at(3)
    );
    db.clickhouse().query(&by_hand).execute().await.unwrap();

    let is_in = |runs: Runs, kind: u16| runs.iter().any(|(a, b)| (*a..=*b).contains(&kind));
    let says = |with_hand: bool| {
        let mut says = BTreeSet::new();
        for (relay, ((a, b), kinds, hour)) in (1_u32..).zip(&looks) {
            for (day, kind) in (*a..*b).flat_map(|d| KINDS.map(|k| (d, k))) {
                let lost = losses.iter().any(|((a, b), kinds, (from, until))| {
                    (*a..*b).contains(&day) && is_in(kinds, kind) && from <= hour && hour <= until
                });
                let removed = (MAY.0..MAY.1).contains(&day) && is_in(AGES, kind) && *hour <= 3;
                if is_in(kinds, kind) && !lost && !(with_hand && removed) {
                    says.insert((relay, day, kind));
                }
            }
        }
        says
    };
    let days = |pieces: Vec<(u32, u64, u64, KindRuns)>| {
        let mut says = BTreeSet::new();
        for (relay, from, to, kinds) in pieces {
            for day in (from - day(0)) / 86_400..(to - day(0)) / 86_400 {
                for kind in KINDS.into_iter().filter(|k| kinds.contains(Kind(*k))) {
                    assert!(says.insert((relay, day, kind)), "said twice");
                }
            }
        }
        says
    };
    let sql = "SELECT relay_url_id, created_from, created_to, kinds FROM read_pieces";
    let rows: Vec<Piece> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    let rows = rows.into_iter();
    let rows = rows.map(|p| (p.relay_url_id, p.created_from, p.created_to, p.kinds));
    assert_eq!(days(rows.collect()), says(true));

    let lost = presence::lost(db.store()).await.unwrap();
    assert_eq!(lost.len(), 5, "the floor is one row: {lost:?}");
    let looked: Vec<Looked> = presence::looked(db.store()).try_collect().await.unwrap();
    let pieces = looked.into_iter().flat_map(|l| l.left(&lost));
    let pieces = pieces.map(|l| match l.at {
        LookedAt::Read { window, .. } => (l.relay.0, window.t_from, window.t_to, l.kinds),
        LookedAt::Heard { .. } => panic!("no live look is here"),
    });
    assert_eq!(days(pieces.collect()), says(false));
}
