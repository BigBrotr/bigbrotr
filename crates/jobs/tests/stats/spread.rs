//! The count of `core::questions::arrival_spread`: an event counts once, whatever happens between two statements.

use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::Level;
use bigbrotr_core::doc::CountOfAll;
use bigbrotr_core::questions::{COUNTS, Count, Source};
use bigbrotr_jobs::count::{Counter, Piece};
use bigbrotr_store::Store;
use bigbrotr_store::canon::{self, Daily};
use bigbrotr_store::counted::{self, Counts};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::Turns;
use bigbrotr_store::ops::prune::{self, Action, KindList};

use crate::rebuild::prune_before;
use crate::rig::{D, DAY, Ev, Rig, T, hex32};
use crate::run::{limited, memory, sent};

/// The day on which the events of the tests came first, so that they count with the closed day `D`.
const FIRST: i32 = D - 8;
/// Its noon, in Unix seconds.
const NOON: u64 = T - 8 * DAY + DAY / 2;
const WEEK_MS: u64 = 7 * DAY * 1_000;

/// What a reader sees.
const ROWS: &str = "SELECT month, kind, relays_from, under_ms, toUInt16(day) AS first, sum(events) AS n FROM bb_arrival_spread \
                    GROUP BY ALL HAVING n != 0 ORDER BY ALL";

fn count() -> &'static Count {
    COUNTS
        .iter()
        .find(|count| count.table == "arrival_spread")
        .unwrap()
}

fn counter(store: &Store, closed: i32) -> Counter<'_> {
    Counter {
        store,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
        closed: u16::try_from(closed).unwrap(),
    }
}

/// A rig where nothing of the table is counted yet.
async fn uncounted() -> Rig {
    let rig = Rig::new().await;
    rig.ch("TRUNCATE TABLE counted").await;
    rig
}

/// Does all that the table lacks with the closed day of `counter`, and says what each piece did.
async fn bring(counter: Counter<'_>) -> Vec<Piece> {
    bring_by(counter, count()).await
}

async fn bring_by(counter: Counter<'_>, count: &Count) -> Vec<Piece> {
    let mut did = Vec::new();
    loop {
        match counter.piece(count).await.unwrap() {
            Piece::Nothing => return did,
            piece => did.push(piece),
        }
    }
}

/// The table from `sightings`: per event the first live arrival of this installation on each relay, 3 as its canonical
/// 1; of those within 7 days of the earliest one, how many there are and how long after it the last one came. The end of
/// a step of the time is one more than the largest number of its binary length.
const DIRECT: &str = "
    WITH arrived AS (
      SELECT created_at, id, any(kind) AS kind, if(relay = 3, 1, relay) AS r, min(first_seen) AS t
      FROM sightings WHERE startsWith(toString(method), 'live') AND src = 0 AND relay != 4
      GROUP BY created_at, id, r),
    earliest AS (SELECT created_at, id, min(t) AS t0 FROM arrived GROUP BY created_at, id),
    spread AS (
      SELECT a.created_at AS created_at, a.id AS id, any(a.kind) AS kind, count() AS k,
             max(dateDiff('millisecond', e.t0, a.t)) AS s, toUInt32(toDate(any(e.t0))) AS day
      FROM arrived AS a INNER JOIN earliest AS e ON e.created_at = a.created_at AND e.id = a.id
      WHERE a.t <= e.t0 + INTERVAL 7 DAY GROUP BY a.created_at, a.id)
    SELECT toDate(formatDateTime(toDateTime(least(created_at, 4294967295)), '%Y-%m-01')) AS month, kind,
           arrayMax(arrayFilter(low -> low <= k, [2, 3, 5, 10, 20, 50])) AS relays,
           if(s = 0, 1, bitShiftLeft(toUInt32(1), length(trim(LEADING '0' FROM bin(s))))) AS under, day, count()
    FROM spread WHERE k >= 2 AND day <= {last} GROUP BY ALL ORDER BY month, kind, relays, under, day";

/// `DIRECT` of the events that count with the closed day `closed`.
fn direct(closed: i32) -> String {
    DIRECT.replace("{last}", &(closed - 8).to_string())
}

/// An event of `kind` with one live row per `(relay, ms)`: it came on `relay` at `ms` after the noon of `FIRST`, and its
/// row was written on that day.
async fn live(rig: &Rig, kind: u16, n: u64, at: u64, arrivals: &[(u32, u64)]) {
    live_on(rig, kind, n, at, 0, arrivals).await;
}

/// `live`, `days` later.
async fn live_on(rig: &Rig, kind: u16, n: u64, at: u64, days: u64, arrivals: &[(u32, u64)]) {
    let ins = FIRST + i32::try_from(days).unwrap();
    let ev = Ev::new(kind, &hex32(1, 1), at, &hex32(0x50, n), ins).unseen();
    rig.write(&[ev]).await;
    let rows: Vec<String> = arrivals
        .iter()
        .map(|(relay, ms)| {
            let seen = (NOON + days * DAY) * 1_000 + ms;
            row(kind, n, at, *relay, "live", 0, seen, seen / 1_000 / DAY)
        })
        .collect();
    sightings(rig, &rows).await;
}

#[expect(clippy::too_many_arguments, reason = "one value per column of the row")]
fn row(
    kind: u16,
    n: u64,
    at: u64,
    relay: u32,
    method: &str,
    src: u16,
    ms: u64,
    ins: u64,
) -> String {
    let id = hex32(0x50, n);
    format!(
        "({at}, unhex('{id}'), {relay}, '{method}', {src}, fromUnixTimestamp64Milli({ms}, 'UTC'), {ins}, {kind})"
    )
}

async fn sightings(rig: &Rig, rows: &[String]) {
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
        rows.join(", ")
    ))
    .await;
}

/// `k` relays, the last one `ms` after the first.
fn on(k: u32, ms: u64) -> Vec<(u32, u64)> {
    (0..k)
        .map(|r| (10 + r, if r + 1 == k { ms } else { 0 }))
        .collect()
}

// Property: an event counts once, on the day of its first live arrival here and once 8 days are closed after it, by the
// relays with a live arrival within 7 days of it and by the time from the first to the last. Events on 2, 4, 9, 10, 20 and
// 50 relays are from 2, 3, 5, 10, 20 and 50; a time under 1 ms is under 1, and a step of the time has its lower end. An
// event with a live arrival on one relay is in no row, whatever else it has: a second address of that relay, a `req`, a live
// row of an import or of a pseudo relay. An arrival at 7 days counts, one a millisecond later not, and a row written after
// midnight does. The days one by one and all at once give the same rows, and a run with nothing new writes none. A count of all says how
// many months it has. Source of
// truth: the rows written here, and the direct query over `sightings`.
#[tokio::test]
async fn an_event_counts_once_by_its_relays_and_its_time() {
    let rig = uncounted().await;
    let november = T - 20 * DAY;
    for (n, k) in (1..).zip([2, 4, 9, 10, 20, 50]) {
        live(&rig, 1, n, november, &on(k, 0)).await;
    }
    for (n, ms) in (11..).zip([1, 1_023, 1_024, WEEK_MS]) {
        live(&rig, 7, n, NOON, &on(2, ms)).await;
    }
    // The third arrival is a millisecond too late, so the time is that of the two others.
    live(&rig, 7, 15, NOON, &[(10, 0), (11, 1), (12, WEEK_MS + 1)]).await;
    // A relay and its other address: the earlier of the two counts, and the relay once.
    live(&rig, 6, 21, NOON, &[(3, 0), (1, 500), (2, 700)]).await;
    live(&rig, 6, 22, NOON, &[(3, 0), (1, 500)]).await;
    live(&rig, 6, 23, NOON, &[(1, 0), (2, WEEK_MS + 1)]).await;
    live(&rig, 6, 24, NOON, &[(1, 0)]).await;
    // The clocks of strangers: the first second that there is, and one long after the last month.
    live(&rig, 3, 25, 0, &on(2, 0)).await;
    live(&rig, 3, 26, u64::MAX, &on(2, 0)).await;
    let [noon, first] = [NOON * 1_000, u64::try_from(FIRST).unwrap()];
    let midnight = (first + 1) * DAY * 1_000;
    sightings(
        &rig,
        &[
            row(6, 24, NOON, 2, "req", 0, noon + 5, first),
            row(6, 24, NOON, 5, "neg", 0, noon + 5, first),
            row(6, 24, NOON, 6, "live", 9, noon + 5, first),
            row(6, 24, NOON, 4, "live", 0, noon + 5, first),
            // Two rows of the last second of the day, written after midnight; one relay asks for a login.
            row(16, 31, NOON, 1, "live", 0, midnight - 2, first + 1),
            row(16, 31, NOON, 2, "live_auth", 0, midnight - 1, first + 1),
            row(16, 32, NOON, 1, "live", 0, noon - DAY * 1_000, first - 1),
            row(16, 32, NOON, 2, "live", 0, noon, first),
            row(16, 33, NOON, 1, "live", 0, midnight, first + 1),
            row(16, 33, NOON, 2, "live", 0, midnight + 1, first + 1),
        ],
    )
    .await;
    let store = rig.db.store();
    let mut months = [0, 1, 202_611, 202_612].map(Piece::Month).to_vec();
    months.push(Piece::All);
    assert_eq!(bring(counter(store, D - 1)).await, months);
    let of_the_day_before = rig.read(ROWS).await;
    assert_eq!(of_the_day_before, rig.read(&direct(D - 1)).await);
    assert_eq!(bring(counter(store, D)).await, [Piece::Days]);
    assert_eq!(bring(counter(store, D)).await, []);

    let line = |month: &str, kind: u16, relays: u8, under: u32, day: i32, n: u8| {
        format!("{month} {kind} {relays} {under} {day} {n}")
    };
    let (nov, dec) = ("2026-11-01", "2026-12-01");
    let mut expected: Vec<String> = [2, 3, 5, 10, 20, 50]
        .map(|relays| line(nov, 1, relays, 1, FIRST, 1))
        .to_vec();
    expected.insert(0, line("1970-01-01", 3, 2, 1, FIRST, 1));
    expected.extend([
        line(dec, 6, 2, 1 << 10, FIRST, 1),
        line(dec, 7, 2, 2, FIRST, 2),
        line(dec, 7, 2, 1 << 10, FIRST, 1),
        line(dec, 7, 2, 1 << 11, FIRST, 1),
        line(dec, 7, 2, 1 << 30, FIRST, 1),
        line(dec, 16, 2, 2, FIRST, 1),
        line(dec, 16, 2, 1 << 27, FIRST - 1, 1),
        line("2106-02-01", 3, 2, 1, FIRST, 1),
    ]);
    assert_eq!(rig.read(ROWS).await, expected);
    assert_eq!(rig.read(&direct(D)).await, expected);

    Counts::ask(store, count(), &[]).await.unwrap();
    let first = counter(store, D).piece(count()).await.unwrap();
    assert_eq!(first, months[0]);
    let on_its_way = CountOfAll {
        table: "arrival_spread".to_owned(),
        done: 1,
        months: 4,
    };
    assert_eq!(counted::counting(store).await.unwrap(), [on_its_way]);
    assert_eq!(bring(counter(store, D)).await, months[1..]);
    assert_eq!(counted::counting(store).await.unwrap(), []);
    assert_eq!(rig.read(ROWS).await, expected);
}

// Property: with a removal before each statement of a count of all, of a month or of a kind, the count ends: no piece is
// done again more often than there are removals, and each event counts once, those that went too. When they come again they
// count no second time, on a new day and in a count of all; and with no row left, as after a restore, the removed months
// come back from the copies of the removals. Source of truth: the rows before the removals, which took nothing that had not
// counted.
#[tokio::test]
async fn removals_during_a_long_count() {
    const KINDS: [u16; 5] = [1, 6, 7, 16, 9_735];
    let rig = uncounted().await;
    let months = [90, 45, 20, 0].map(|days| NOON - days * DAY);
    let write = async |days: u64| {
        for (m, at) in (0..).zip(months) {
            for (n, kind) in (0..).zip(KINDS) {
                live_on(&rig, kind, 100 * m + n, at, days, &on(2, 5)).await;
            }
        }
    };
    write(0).await;
    let store = rig.db.store();
    bring(counter(store, D)).await;
    rig.checkpoint("arrival_spread", D, "ok").await;
    let before = rig.read(ROWS).await;
    assert_eq!(before.len(), months.len() * KINDS.len());

    let turns = Turns::default();
    let counting = Counter {
        turns: Some(&turns),
        ..counter(store, D + 1)
    };
    Counts::ask(store, count(), &[]).await.unwrap();
    let removals = async {
        for kind in [6, 7, 16] {
            let _turn = turns.take().await;
            prune_kind(&rig, kind).await;
        }
        for month in ["2026-10", "2026-11"] {
            let _turn = turns.take().await;
            prune_before(&rig, month).await;
        }
    };
    let (did, ()) = tokio::join!(bring(counting), removals);
    assert_eq!(rig.read(ROWS).await, before, "{did:?}");
    let again = did.iter().filter(|piece| **piece == Piece::Again).count();
    assert!((1..=5).contains(&again), "{did:?}");

    write(9).await;
    assert_eq!(bring(counter(store, D + 9)).await, [Piece::Days]);
    assert_eq!(rig.read(ROWS).await, before);
    Counts::ask(store, count(), &[]).await.unwrap();
    bring(counter(store, D + 9)).await;
    assert_eq!(rig.read(ROWS).await, before);

    rig.ch("TRUNCATE TABLE counted").await;
    rig.ch("TRUNCATE TABLE arrival_spread").await;
    // The copies of the other tables stand beside those of this one.
    rig.ch("INSERT INTO prune_stats (month, tbl, at, row) VALUES (202610, 'kind_day', 1, '(1,2)'), (202610, 'kind_day', 1, '')")
        .await;
    bring(counter(store, D + 9)).await;
    let kept: Vec<String> = before
        .into_iter()
        .filter(|row| {
            row.as_str() < "2026-11" || !["6", "7", "16"].contains(&row.split(' ').nth(1).unwrap())
        })
        .collect();
    assert_eq!(rig.read(ROWS).await, kept);
}

/// `prune --kinds`, of a kind that the file does not collect any more.
async fn prune_kind(rig: &Rig, kind: u16) {
    let list = KindList::parse(&kind.to_string()).unwrap();
    let removal = Action::Kinds {
        list,
        to: None,
        before: None,
        stores: vec![Level::Skip],
    };
    let pruned = prune::apply(rig.db.store(), removal, Some(&kind.to_string()), false).await;
    pruned.unwrap();
}

// Property: a request for a count of all stands until a count has answered it. It comes in the middle of a piece, whose
// writer then says what counts by what it had read before, and a second request comes behind it: the removed month that it
// takes away is gone for good, and what other removals took still counts. Until the end the numbers of before stand. Source
// of truth: the rows before, without those of that month.
#[tokio::test]
async fn a_request_stands_until_it_is_answered() {
    let rig = uncounted().await;
    for (n, kind, at) in [(1, 1, NOON - 45 * DAY), (6, 6, NOON), (7, 7, NOON)] {
        live(&rig, kind, n, at, &on(2, 5)).await;
    }
    let store = rig.db.store();
    bring(counter(store, D)).await;
    rig.checkpoint("arrival_spread", D, "ok").await;
    let before = rig.read(ROWS).await;
    prune_kind(&rig, 6).await;
    prune_before(&rig, "2026-11").await;

    let turns = Turns::default();
    let counting = Counter {
        turns: Some(&turns),
        ..counter(store, D)
    };
    Counts::ask(store, count(), &[]).await.unwrap();
    let request = async {
        loop {
            // With the turn held no statement of a piece runs: a row that nothing names is of one that is half done.
            let _turn = turns.take().await;
            let half = "SELECT count() FROM arrival_spread WHERE fill NOT IN (SELECT arrayJoin(fills) FROM counted FINAL)";
            if rig.read(half).await != ["0"] {
                let mut read = Counts::read(store, count()).await.unwrap();
                Counts::ask(store, count(), &[202_610]).await.unwrap();
                Counts::ask(store, count(), &[]).await.unwrap();
                read.write(store, count()).await.unwrap();
                return assert_eq!(rig.read(ROWS).await, before);
            }
        }
    };
    let (did, ()) = tokio::join!(bring(counting), request);
    assert_eq!(rig.read(ROWS).await, before[1..], "{did:?}");
}

// Property: a new relay map counts all again when it gives another relay to an address with a live arrival, and is only
// named when it does not. The addresses that turn out to be second ones in the days before it come in one map, so they cost
// one count together. Source of truth: the events written here, whose relays are counted by hand.
#[tokio::test]
async fn the_addresses_that_move_in_a_week_cost_one_count() {
    let rig = uncounted().await;
    rig.pg(
        "INSERT INTO relay (id, url, norm_version, network, state, state_at, alias_of, discovered_at, discovered_source) \
         OVERRIDING SYSTEM VALUE SELECT n, 'wss://r' || n || '.example', 1, 'clearnet', CASE n WHEN 3 THEN 'alias' ELSE 'active' END, now(), \
                CASE n WHEN 3 THEN 1 END, now(), 'nip66' FROM generate_series(1, 30) AS n",
    )
    .await;
    rig.load_map().await;
    live(&rig, 1, 1, NOON, &[(10, 0), (11, 5)]).await;
    live(&rig, 1, 2, NOON, &[(10, 0), (12, 5), (13, 7)]).await;
    let first = u64::try_from(FIRST).unwrap();
    let asked = row(1, 1, NOON, 20, "req", 0, NOON * 1_000 + 5, first);
    sightings(&rig, &[asked]).await;
    let store = rig.db.store();
    let becomes = async |relay: u32, of: u32, day: u64| {
        let at = (T + day * DAY) * 1_000;
        let alias = format!(
            "UPDATE relay SET state = 'alias', alias_of = {of}, state_at = to_timestamp({at} / 1000) WHERE id = {relay}"
        );
        rig.pg(&alias).await;
        let now = UNIX_EPOCH + Duration::from_millis(at);
        canon::daily(store, now).await.unwrap()
    };
    let months = bring(counter(store, D)).await;
    let line = |relays: u8, n: u8| format!("2026-12-01 1 {relays} 8 {FIRST} {n}");
    assert_eq!(rig.read(ROWS).await, [line(2, 1), line(3, 1)]);
    let named = "SELECT toString(fills) FROM counted FINAL WHERE state = 'stands'";
    let of_all = rig.read(named).await;

    // An address that only gave what it was asked for.
    let loaded = becomes(20, 10, 0).await;
    assert!(matches!(loaded, Daily::Reloaded { .. }), "{loaded:?}");
    assert_eq!(bring(counter(store, D)).await, [Piece::Map]);
    assert_eq!(rig.read(named).await, of_all);
    // One more each day: 13 is 12, 11 is 10, and others that nobody heard.
    for (day, (relay, of)) in
        (1..).zip([(13, 12), (21, 10), (11, 10), (22, 10), (23, 10), (24, 10)])
    {
        let waits = becomes(relay, of, day).await;
        assert!(matches!(waits, Daily::Pending { .. }), "{waits:?}");
        assert_eq!(bring(counter(store, D)).await, []);
    }
    let loaded = becomes(25, 10, 7).await;
    assert!(matches!(loaded, Daily::Reloaded { .. }), "{loaded:?}");
    let did = bring(counter(store, D)).await;
    assert_eq!(did, [vec![Piece::Map], months].concat());
    assert_eq!(rig.read(ROWS).await, [line(2, 1)]);
}

// Property: with another text of the view that says what a live arrival is, all is counted again, so no number of the old
// text is added to one of the new. Source of truth: the two events written here, of which the old text has one.
#[tokio::test]
async fn another_text_of_the_view_counts_all_again() {
    let rig = uncounted().await;
    live(&rig, 1, 1, NOON, &on(2, 5)).await;
    live(&rig, 1, 2, NOON, &on(1, 0)).await;
    let first = u64::try_from(FIRST).unwrap();
    let asked = row(1, 2, NOON, 11, "req", 0, NOON * 1_000 + 5, first);
    sightings(&rig, &[asked]).await;
    let store = rig.db.store();
    let months = bring(counter(store, D)).await;
    let line = |n: u8| [format!("2026-12-01 1 2 8 {FIRST} {n}")];
    assert_eq!(rig.read(ROWS).await, line(1));

    let live_alone = "('live', 'live_auth')";
    let with_req = "('live', 'live_auth', 'req')";
    let view = count().reads.view.replace(live_alone, with_req);
    rig.ch(&view.replace("bigbrotr.", "")).await;
    let reads = Box::leak(Box::new(Source {
        view: view.leak(),
        ..*count().reads
    }));
    let other = Count { reads, ..*count() };
    assert_eq!(bring_by(counter(store, D), &other).await, months);
    assert_eq!(rig.read(ROWS).await, line(2));
}

// Property: 60,000 events of one second, beside ten times as many of other days, do not fit one statement of the memory
// that this engine user has: the statement is cut until each part fits, by the events of the day and not by those beside
// them, and the rows are those of a run with no limit. Source of truth: that run, the direct query, and `system.query_log`.
#[tokio::test]
async fn a_second_that_does_not_fit_is_cut() {
    const EVENTS: u64 = 60_000;
    let rig = uncounted().await;
    let write = async |first: u64, n: u64, came: i32, at: &str| {
        rig.ch(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {at}, toFixedString(unhex(hex(sipHash128(number))), 32) AS id, arrayJoin([1, 2]) AS r, 'live', 0, \
                    fromUnixTimestamp64Milli(toInt64({came}) * 86400000 + cityHash64(id, r) % 36000000, 'UTC'), {came}, 1 \
             FROM numbers({first}, {n}) SETTINGS max_insert_threads = 1, max_memory_usage = 1000000000"
        ))
        .await;
    };
    write(0, EVENTS, FIRST, &NOON.to_string()).await;
    write(
        EVENTS,
        10 * EVENTS,
        FIRST - 12,
        &format!("{NOON} - number % 3600"),
    )
    .await;
    let store = rig.db.store();
    bring(counter(store, D - 1)).await;
    let before = rig
        .read("SELECT toString(tuple(*)) FROM counted FINAL")
        .await;
    let without = rig.read(ROWS).await;
    assert_eq!(bring(counter(store, D)).await, [Piece::Days]);
    let whole = rig.read(ROWS).await;
    assert_eq!(whole, rig.read(&direct(D)).await);
    assert_ne!(whole, without);
    assert!(!before.is_empty());

    // The last day goes: what counted before it is what counts again.
    rig.ch("DELETE FROM counted WHERE day >= toDate(20796)")
        .await;
    let store = limited(&rig, &memory(14_000_000)).await;
    assert_eq!(rig.read(ROWS).await, without);
    assert_eq!(bring(counter(&store, D)).await, [Piece::Days]);
    assert_eq!(rig.read(ROWS).await, whole);
    let sent = sent(&rig, "arrival_spread", 4).await;
    assert!(sent.iter().any(|statement| statement.code == 241));
    assert!(sent.len() < 40, "{} statements", sent.len());
}
