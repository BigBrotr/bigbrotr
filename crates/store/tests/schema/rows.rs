//! The coordination row functions of `store::pg::rows` on a migrated `TempDb` (docs/spec/data.md#postgresql).

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::asks::{Asked, Asks};
use bigbrotr_core::refusal::{RateWord, Refusal};
use bigbrotr_store::Error;
use bigbrotr_store::pg::rows::epoch_journal::{self, Entry, Held, Journal, PART, Sample};
use bigbrotr_store::pg::rows::governor::{self, Bulk, Governor, Guard, Live};
use bigbrotr_store::pg::rows::level_raise::{State, Table};
use bigbrotr_store::pg::rows::marked_day::{self, Locator, Mark};
use bigbrotr_store::pg::rows::own_events::{self, OwnEvent, Publication, Send, Try};
use bigbrotr_store::pg::rows::rank_run;
use bigbrotr_store::pg::rows::relay_status::{
    self, Class, LiveFilter, Outcome, RevisitReason, Socket, Tick,
};
use bigbrotr_store::pg::rows::wanted::{self, Key, Wanted};
use bigbrotr_store::testkit::TempDb;
use serde_json::json;

use crate::pg::second;

/// 2026-12-09 00:00:00 UTC: insert day 20796, the day of the epoch example of docs/spec/data.md#postgresql.
const DAY: i32 = 20796;
pub(crate) const DAY_START: u64 = 1_796_774_400;

pub(crate) fn t(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn ms(secs: u64) -> i64 {
    i64::try_from(secs * 1_000).unwrap()
}

pub(crate) fn id_of(relay: i32) -> RelayId {
    RelayId(u32::try_from(relay).unwrap())
}

/// A host with `n` relays: (host id, relay ids). The registry rows are census rows, written here by hand.
pub(crate) async fn host(db: &TempDb, name: &str, n: usize) -> (i32, Vec<i32>) {
    let pg = db.postgres();
    let host: i32 = pg
        .query_one(
            "INSERT INTO host (name, network) VALUES ($1, 'clearnet') RETURNING id",
            &[&name],
        )
        .await
        .unwrap()
        .get(0);
    let mut relays = Vec::new();
    for i in 0..n {
        let url = format!("wss://{name}/{i}");
        let id: i32 = pg
            .query_one(
                "INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, \
                   discovered_source) \
                 VALUES ($1, 1, $2, 'clearnet', 'active', now(), now(), 'seed') RETURNING id",
                &[&url, &host],
            )
            .await
            .unwrap()
            .get(0);
        relays.push(id);
    }
    (host, relays)
}

fn id(b: u8) -> [u8; 32] {
    [b; 32]
}

/// The `wanted` rows of `relay` by SQL, in id order.
async fn wanted_of(pg: &tokio_postgres::Client, relay: i32) -> Vec<Wanted> {
    pg.query(
        "SELECT id, at, attempts FROM wanted WHERE relay = $1 ORDER BY id",
        &[&relay],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| Wanted {
        key: Key {
            id: r.get::<_, Vec<u8>>(0).try_into().unwrap(),
            relay,
        },
        at: r.get(1),
        attempts: r.get(2),
    })
    .collect()
}

// Property: wanted rows come back as written; a second announcement keeps the first row; set_attempts writes the
// attempts of exactly the named pairs, and delete_in removes exactly the named pairs. Source of truth: the rows written
// here.
#[tokio::test]
async fn wanted_round_trip() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let (_, r) = host(&db, "wanted.example", 2).await;
    let (a, b) = (r[0], r[1]);

    assert_eq!(
        wanted::insert(pg, a, t(DAY_START), &[id(1), id(2), id(3)])
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        wanted::insert(pg, b, t(DAY_START + 5), &[id(1), id(4)])
            .await
            .unwrap(),
        2
    );
    // A second announcement of a wanted id keeps its row: its time and its attempts.
    assert_eq!(
        wanted::insert(pg, a, t(DAY_START + 9), &[id(1)])
            .await
            .unwrap(),
        0
    );
    let row = |b: u8, relay: i32, at: u64, attempts: i16| Wanted {
        key: Key { id: id(b), relay },
        at: t(at),
        attempts,
    };
    assert_eq!(
        wanted_of(pg, a).await,
        [
            row(1, a, DAY_START, 0),
            row(2, a, DAY_START, 0),
            row(3, a, DAY_START, 0)
        ]
    );
    assert_eq!(wanted::count(pg).await.unwrap(), 5);
    assert_eq!(wanted::count_relay(pg, a).await.unwrap(), 3);
    assert_eq!(wanted::count_relay(pg, b).await.unwrap(), 2);

    let a1 = Key {
        id: id(1),
        relay: a,
    };
    let b1 = Key {
        id: id(1),
        relay: b,
    };
    // The pair (id 9, relay a) is no row.
    let none = Key {
        id: id(9),
        relay: a,
    };
    wanted::set_attempts(pg, &[(a1, 2), (none, 1), (b1, 1)])
        .await
        .unwrap();
    assert_eq!(
        wanted_of(pg, a).await,
        [
            row(1, a, DAY_START, 2),
            row(2, a, DAY_START, 0),
            row(3, a, DAY_START, 0)
        ]
    );
    assert_eq!(
        wanted_of(pg, b).await,
        [row(1, b, DAY_START + 5, 1), row(4, b, DAY_START + 5, 0)]
    );

    // The pair (id 2, relay b) is no row: only the three named rows go.
    let gone = [
        a1,
        Key {
            id: id(2),
            relay: a,
        },
        Key {
            id: id(2),
            relay: b,
        },
        Key {
            id: id(4),
            relay: b,
        },
    ];
    assert_eq!(wanted::delete_in(pg, &gone).await.unwrap(), 3);
    assert_eq!(wanted_of(pg, a).await, [row(3, a, DAY_START, 0)]);
    assert_eq!(wanted_of(pg, b).await, [row(1, b, DAY_START + 5, 1)]);
    assert_eq!(wanted::count(pg).await.unwrap(), 2);
}

// Property: a new count of the `wanted` rows (`recount`) that meets a `fold` of another connection still open waits for
// it and is then refused whole (40001): the counts stay as the fold left them, the connection of the refused count
// goes on, and the next count passes. Without the one snapshot it would delete the rows that the fold folded and keep
// the sum, and count the rows of the relay twice. Source of truth: the three rows written here.
#[tokio::test]
async fn wanted_recount_beside_a_fold() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let (_, r) = host(&db, "counts.example", 1).await;
    for n in 1..=3 {
        wanted::insert(pg, r[0], t(DAY_START), &[id(n)])
            .await
            .unwrap();
    }
    let (other, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    other.batch_execute("BEGIN").await.unwrap();
    wanted::fold(&other).await.unwrap();
    let release = async {
        let waits = "SELECT count(*) FROM pg_stat_activity \
                     WHERE datname = current_database() AND wait_event_type = 'Lock'";
        while other.query_one(waits, &[]).await.unwrap().get::<_, i64>(0) == 0 {
            tokio::task::yield_now().await;
        }
        other.batch_execute("COMMIT").await.unwrap();
    };
    let (refused, ()) = tokio::join!(wanted::recount(pg), release);
    let Err(bigbrotr_store::Error::Postgres { source, .. }) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(
        source.code(),
        Some(&tokio_postgres::error::SqlState::T_R_SERIALIZATION_FAILURE)
    );
    assert_eq!(wanted::count(pg).await.unwrap(), 3);
    wanted::recount(pg).await.unwrap();
    assert_eq!(wanted::count(pg).await.unwrap(), 3);
}

pub(crate) fn gov(at: u64) -> Governor {
    Governor {
        at: t(at),
        credit: 1 << 30,
        cap: 1 << 31,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(0.25),
        m: Some(0.5),
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 500 << 30,
        wanted: 12_408,
        reason: "start".to_owned(),
        stages: json!({"chain": {"p95_ms": 352}, "wanted": 12408}),
    }
}

// Property: the governor table holds one row: each upsert replaces every column, a read gives the last upsert back,
// and a second row cannot exist. Source of truth: the CHECK (id = 1) of docs/spec/data.md#postgresql and the values
// written here.
#[tokio::test]
async fn governor_upsert_keeps_one_row() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    assert_eq!(governor::read(pg).await.unwrap(), None);

    let first = gov(DAY_START);
    governor::upsert(pg, &first).await.unwrap();
    assert_eq!(governor::read(pg).await.unwrap(), Some(first));

    let second = Governor {
        at: t(DAY_START + 10),
        credit: 0,
        cap: 1,
        live: Live::NoOtherClosed,
        bulk: Bulk::Stop,
        guard: Guard::Collection,
        p: None,
        m: None,
        l: Some(0.75),
        delayed: 7,
        rejected: 3,
        disk_free: 1,
        wanted: 5_000_001,
        reason: "disk guard".to_owned(),
        stages: json!([]),
    };
    governor::upsert(pg, &second).await.unwrap();
    assert_eq!(governor::read(pg).await.unwrap(), Some(second));
    let rows: i64 = pg
        .query_one("SELECT count(*) FROM governor", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 1);
    let e = pg
        .execute(
            "INSERT INTO governor SELECT 2, at, credit, cap, live, bulk, guard, p, m, l, delayed, rejected, disk_free, \
               wanted, reason, stages FROM governor",
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(
        e.code(),
        Some(&tokio_postgres::error::SqlState::CHECK_VIOLATION),
        "{e}"
    );
}

// Property: a clean stop of collect puts one word into its part of the governor row, and the start after it one time in
// the place of that word; every other value stays as the last tick wrote it. A start changes no part without the word: a
// collect that runs, or that a crash ended, keeps its age, and so does the second of two starts that fail. A row with no
// part of collect stays as it is. Source of truth: the JSON written here, read back with SQL.
#[tokio::test]
async fn collect_part_says_its_stop_and_start() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let stages = async || -> serde_json::Value {
        let row = pg.query_one("SELECT stages::text FROM governor", &[]).await;
        serde_json::from_str(row.unwrap().get(0)).unwrap()
    };
    let of = |collect: serde_json::Value| json!({"store": {"x": 1}, "collect": collect});
    let no_part = json!({"store": {"x": 1}});
    governor::stop_collect(pg).await.unwrap();
    for (written, stopped, started) in [
        (no_part.clone(), no_part.clone(), no_part),
        (
            of(json!({"at_ms": 5, "lag": {"admit_s": 1}})),
            of(json!({"at_ms": 5, "lag": {"admit_s": 1}, "stopped": true})),
            of(json!({"at_ms": 5, "lag": {"admit_s": 1}, "started_ms": 9})),
        ),
    ] {
        let g = Governor {
            stages: written.clone(),
            ..gov(DAY_START)
        };
        governor::upsert(pg, &g).await.unwrap();
        governor::start_collect(pg, 7, true).await.unwrap();
        assert_eq!(stages().await, written);
        governor::stop_collect(pg).await.unwrap();
        assert_eq!(stages().await, stopped);
        governor::start_collect(pg, 9, true).await.unwrap();
        assert_eq!(stages().await, started);
        governor::start_collect(pg, 11, true).await.unwrap();
        assert_eq!(stages().await, started);
    }
}

// Property: a mark of a marked day changes nothing, its first time stays; marks of other tables or days are kept
// apart; a mark of `by_arrival`, which no one writes, is refused on read. Source of truth: the key (tbl, ins) of
// docs/spec/data.md#postgresql and the marks written here.
#[tokio::test]
async fn marked_day_is_idempotent() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    assert!(
        marked_day::mark(pg, Locator::Tags, DAY, t(DAY_START))
            .await
            .unwrap()
    );
    assert!(
        !marked_day::mark(pg, Locator::Tags, DAY, t(DAY_START + 60))
            .await
            .unwrap()
    );
    assert!(
        marked_day::mark(pg, Locator::IdIndex, DAY, t(DAY_START + 60))
            .await
            .unwrap()
    );
    assert!(
        marked_day::mark(pg, Locator::Tags, DAY - 1, t(DAY_START + 60))
            .await
            .unwrap()
    );
    let mark = |tbl, ins, since| Mark {
        tbl,
        ins,
        since: t(since),
    };
    assert_eq!(
        marked_day::list(pg).await.unwrap(),
        [
            mark(Locator::IdIndex, DAY, DAY_START + 60),
            mark(Locator::Tags, DAY - 1, DAY_START + 60),
            mark(Locator::Tags, DAY, DAY_START),
        ]
    );

    pg.execute(
        "INSERT INTO marked_day (tbl, ins, since) VALUES ('by_arrival', 1, now())",
        &[],
    )
    .await
    .unwrap();
    assert!(marked_day::list(pg).await.is_err());
}

// Property: a pause written for one host is read back from each of its 3 relays, also those without a row before,
// and from no relay of another host; conns_day of a host is the sum over its relays and starts again at 0 when the
// UTC day changes, with the other day counters; a count with an older time never resets a newer day. The budgets of the
// relay and of its host move on by 5 min and by 1 min for each connection, from the time of the first one that is not
// back; one given back moves them back, and leaves the day; and they are never more than an hour ahead of the newest count.
// Source of truth: the counts made here, summed by hand, and the day counter rule of docs/spec/data.md#postgresql.
#[tokio::test]
async fn host_pause_reaches_every_relay() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let (h1, r) = host(&db, "paused.example", 3).await;
    let (h2, other) = host(&db, "other.example", 2).await;
    let noon = DAY_START + 12 * 3600;

    // One relay of each host has a tick row already.
    relay_status::upsert_changed(pg, t(noon), &[Tick::new(r[0]), Tick::new(other[0])])
        .await
        .unwrap();
    let until = t(noon + 60);
    assert_eq!(
        relay_status::pause_host(pg, h1, t(noon), until, 60)
            .await
            .unwrap(),
        3
    );
    for &relay in &r {
        let s = relay_status::read(pg, relay).await.unwrap().unwrap();
        assert_eq!(
            (s.refused_until, s.refused_wait),
            (Some(until), Some(60)),
            "relay {relay}"
        );
    }
    let s = relay_status::read(pg, other[0]).await.unwrap().unwrap();
    assert_eq!((s.refused_until, s.refused_wait), (None, None));
    assert_eq!(relay_status::read(pg, other[1]).await.unwrap(), None);

    // A tick never writes over the pause.
    let ticked = Tick {
        socket: Socket::Refused,
        ..Tick::new(r[0])
    };
    relay_status::upsert_changed(pg, t(noon + 10), &[ticked])
        .await
        .unwrap();
    let s = relay_status::read(pg, r[0]).await.unwrap().unwrap();
    assert_eq!(
        (s.tick.socket, s.refused_until),
        (Socket::Refused, Some(until))
    );

    // Day D: relay 0 two connections, relay 1 one, relay 2 none; the other host one.
    for relay in [r[0], r[0], r[1], other[1]] {
        relay_status::count_connection(pg, relay, t(noon))
            .await
            .unwrap();
    }
    let asks = Asks::default();
    asks.request(id_of(r[2]), ms(noon));
    asks.refusal(id_of(r[0]), ms(noon), Refusal::Http(429));
    asks.refusal(id_of(r[0]), ms(noon), Refusal::Http(403));
    asks.refusal(id_of(r[1]), ms(noon), Refusal::Notice(RateWord::Slow));
    let written = relay_status::add_asked(pg, t(noon), &asks.take()).await;
    assert_eq!(written.unwrap(), 3);

    let h = relay_status::read_host(pg, h1, t(noon)).await.unwrap();
    assert_eq!(
        h,
        relay_status::HostStatus {
            refused_until: Some(until),
            refused_wait: Some(60),
            conns_full: Some(t(noon + 3 * 60)),
            pace: None,
            conns_day: 3,
            requests_day: 1,
            refusals_day: 3,
            sockets: 0,
        }
    );
    let h = relay_status::read_host(pg, h2, t(noon)).await.unwrap();
    assert_eq!((h.refused_until, h.conns_day, h.requests_day), (None, 1, 0));
    let s = relay_status::read(pg, r[0]).await.unwrap().unwrap();
    assert_eq!(
        (s.day, s.conns_day, s.conns_full, s.refusals_day),
        (
            Some(DAY),
            2,
            Some(t(noon + 2 * 300)),
            Some(json!({"429": 1, "403": 1}))
        )
    );
    // Beside a connection that is not back yet, 2 min later.
    relay_status::count_connection(pg, r[0], t(noon + 120))
        .await
        .unwrap();
    relay_status::give_back(pg, r[0]).await.unwrap();
    relay_status::give_back(pg, r[0]).await.unwrap();
    let s = relay_status::read(pg, r[0]).await.unwrap().unwrap();
    assert_eq!((s.conns_day, s.conns_full), (3, Some(t(noon + 300))));
    let h = relay_status::read_host(pg, h1, t(noon)).await.unwrap();
    assert_eq!((h.conns_day, h.conns_full), (4, Some(t(noon + 2 * 60))));

    // An hour later all are back: the next one starts from its own time, and the day goes on.
    let later = noon + 3600;
    relay_status::count_connection(pg, r[1], t(later))
        .await
        .unwrap();
    let h = relay_status::read_host(pg, h1, t(later)).await.unwrap();
    assert_eq!((h.conns_full, h.conns_day), (Some(t(later + 60)), 5));

    // Day D + 1: nothing counted yet, so the host counts 0; one count starts the day of its relay again.
    let next = noon + 86_400;
    let h = relay_status::read_host(pg, h1, t(next)).await.unwrap();
    assert_eq!((h.conns_day, h.requests_day, h.refusals_day), (0, 0, 0));
    relay_status::count_connection(pg, r[0], t(next))
        .await
        .unwrap();
    let s = relay_status::read(pg, r[0]).await.unwrap().unwrap();
    assert_eq!(
        (
            s.day,
            s.conns_full,
            s.conns_day,
            s.requests_day,
            s.refusals_day
        ),
        (Some(DAY + 1), Some(t(next + 300)), 1, 0, None)
    );
    // A role whose clock is a day behind counts into the newer day of the row; the budget is an hour ahead of that clock.
    relay_status::count_connection(pg, r[0], t(later))
        .await
        .unwrap();
    let s = relay_status::read(pg, r[0]).await.unwrap().unwrap();
    assert_eq!(
        (s.day, s.conns_day, s.conns_full),
        (Some(DAY + 1), 2, Some(t(later + 3600)))
    );
    for _ in 0..70 {
        relay_status::count_connection(pg, r[2], t(next))
            .await
            .unwrap();
    }
    let s = relay_status::read(pg, r[2]).await.unwrap().unwrap();
    let h = relay_status::read_host(pg, h1, t(next)).await.unwrap();
    let whole = Some(t(next + 3600));
    assert_eq!((s.conns_full, h.conns_full), (whole, whole));
    assert_eq!(
        relay_status::read_host(pg, h1, t(next))
            .await
            .unwrap()
            .conns_day,
        72
    );
}

pub(crate) fn full_tick(relay: i32) -> Tick {
    Tick {
        relay,
        socket: Socket::Connected,
        class: Some(Class::Nip77),
        probed_at: Some(t(DAY_START - 3600)),
        page: Some(500),
        depth_limit: Some(1_600_000_000),
        auth_required: Some(false),
        outcome: Some(Outcome::Answered),
        outcome_reason: Some("ok".to_owned()),
        outcome_at: Some(t(DAY_START - 1)),
        failed_run: 2,
        spot_checks_day: Some(json!({"have": {"pass": 3}})),
        broad_filters_refused: Some(true),
        attempts: 4,
        next_attempt: Some(t(DAY_START + 300)),
        last_error: Some("tls: certificate expired".to_owned()),
        live_rate: Some(12.5),
        live_event_at: Some(t(DAY_START - 2)),
        live_filter: Some(LiveFilter::Known),
        bucket: Some(0.5),
        read_pause_ms: Some(250),
        credit_bytes: Some(1 << 20),
        served_today: Some(1 << 24),
        cold_bytes: Some(1 << 10),
        pinned: Some(1_796_000_000),
        wanted: Some(3634),
        invalid: Some(json!({"bad_sig": 1})),
        silence_closes: Some(1),
        seen_on_no_other: Some(0.125),
        revisit_reason: Some(RevisitReason::AddressCap),
    }
}

// Property: the tick writes every one of its columns and reads them back; it writes a row only when a value other
// than `at` changed; it never touches the counters. Source of truth: the values written here.
#[tokio::test]
async fn tick_writes_only_changed_rows() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let (_, r) = host(&db, "tick.example", 2).await;
    relay_status::count_connection(pg, r[0], t(DAY_START))
        .await
        .unwrap();

    let ticks = [full_tick(r[0]), Tick::new(r[1])];
    assert_eq!(
        relay_status::upsert_changed(pg, t(DAY_START + 10), &ticks)
            .await
            .unwrap(),
        2
    );
    let s = relay_status::read(pg, r[0]).await.unwrap().unwrap();
    assert_eq!((s.at, &s.tick), (t(DAY_START + 10), &ticks[0]));
    assert_eq!((s.day, s.conns_day), (Some(DAY), 1));

    assert_eq!(
        relay_status::upsert_changed(pg, t(DAY_START + 20), &ticks)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        relay_status::read(pg, r[0]).await.unwrap().unwrap().at,
        t(DAY_START + 10)
    );

    let changed = [
        ticks[0].clone(),
        Tick {
            invalid: Some(json!({"bad_id": 2})),
            ..ticks[1].clone()
        },
    ];
    assert_eq!(
        relay_status::upsert_changed(pg, t(DAY_START + 30), &changed)
            .await
            .unwrap(),
        1
    );
    let s = relay_status::read(pg, r[1]).await.unwrap().unwrap();
    assert_eq!((s.at, &s.tick), (t(DAY_START + 30), &changed[1]));
}

// Property: the counts of a tick go on top of the day counters that other roles wrote in the same rows, each answer on
// its own; a row whose only change is a count is written, one with no change and no count is not, and a count with no
// tick is left out. A connection counts at its dial, so the day of a row can begin before the counts of the tick
// come: the first of a later day starts the day again, those that memory still held of the day before count
// nowhere, as if each had been written at once, and those of a process whose clock is behind are added. Source of
// truth: the counters of docs/spec/data.md#postgresql, and the counts made here, summed by hand.
#[tokio::test]
async fn tick_adds_its_counts() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let (_, r) = host(&db, "asked.example", 3).await;
    let asked = |day: i32, requests: u32, refusals: &[(&'static str, u32)]| Asked {
        day: day.into(),
        requests,
        refusals: refusals.iter().copied().collect(),
    };
    // (day, connections, requests, refusals)
    let counters = async |relay: i32| {
        let s = relay_status::read(pg, relay).await.unwrap().unwrap();
        (s.day, s.conns_day, s.requests_day, s.refusals_day)
    };
    let connect = async |after_s: u64| {
        relay_status::count_connection(pg, r[0], t(DAY_START + after_s))
            .await
            .unwrap();
    };
    // The census asked the first relay once, on a connection of its own, and was refused.
    connect(0).await;
    let census = HashMap::from([(id_of(r[0]), asked(DAY, 1, &[("429", 1)]))]);
    relay_status::add_asked(pg, t(DAY_START), &census)
        .await
        .unwrap();

    // A new day starts the spot checks again too: with none, the tick says the same on both days.
    let full = Tick {
        spot_checks_day: None,
        ..full_tick(r[0])
    };
    let ticks = [full, Tick::new(r[1])];
    let write = async |after_s: u64, counts: &[(i32, Asked)]| {
        let counts: HashMap<RelayId, Asked> =
            counts.iter().map(|(r, a)| (id_of(*r), a.clone())).collect();
        relay_status::upsert_counted(pg, t(DAY_START + after_s), &ticks, &[], &counts)
            .await
            .unwrap()
    };
    let first = [
        (r[0], asked(DAY, 3, &[("429", 1), ("notice_slow", 2)])),
        (r[1], asked(DAY, 5, &[])),
        (r[2], asked(DAY, 7, &[])),
    ];
    assert_eq!(write(10, &first).await, 2);
    let sums = Some(json!({"429": 2, "notice_slow": 2}));
    assert_eq!(counters(r[0]).await, (Some(DAY), 1, 4, sums.clone()));
    assert_eq!(counters(r[1]).await, (Some(DAY), 0, 5, None));
    assert_eq!(relay_status::read(pg, r[2]).await.unwrap(), None);

    assert_eq!(write(20, &[(r[1], asked(DAY, 1, &[]))]).await, 1);
    assert_eq!(counters(r[1]).await, (Some(DAY), 0, 6, None));
    let s = relay_status::read(pg, r[0]).await.unwrap().unwrap();
    assert_eq!((s.at, &s.tick), (t(DAY_START + 10), &ticks[0]));

    // An hour later.
    connect(3_605).await;
    assert_eq!(write(3_610, &[(r[0], asked(DAY, 1, &[]))]).await, 1);
    assert_eq!(counters(r[0]).await, (Some(DAY), 2, 5, sums));

    // The next day, with counts of its last seconds in memory: at the dial that begins it, and with no dial.
    connect(86_402).await;
    let late = asked(DAY, 3, &[("503", 1)]);
    let both = [(r[0], late.clone()), (r[1], late.clone())];
    assert_eq!(write(86_405, &both).await, 0);
    assert_eq!(counters(r[0]).await, (Some(DAY + 1), 1, 0, None));
    assert_eq!(counters(r[1]).await, (Some(DAY), 0, 6, None));
    let next = [
        (r[0], asked(DAY + 1, 2, &[])),
        (r[1], asked(DAY + 1, 4, &[])),
    ];
    assert_eq!(write(86_410, &next).await, 2);
    assert_eq!(counters(r[0]).await, (Some(DAY + 1), 1, 2, None));
    assert_eq!(counters(r[1]).await, (Some(DAY + 1), 0, 4, None));
    // A process whose clock is behind.
    assert_eq!(write(86_399, &[(r[0], late)]).await, 1);
    let sums = Some(json!({"503": 1}));
    assert_eq!(counters(r[0]).await, (Some(DAY + 1), 1, 5, sums));
}

// Property: a tick of 5,000 relays that all changed, the most that one installation follows, is one statement and one
// commit, and so is one with 30 changed rows, the counts of 20 relays and the share of a relay that left: it writes
// these rows alone, and the row of the relay that left keeps its time. A tick with no change writes nothing, not even
// a lock on a row. Source of truth: a trigger of this test that counts each statement on the table; `xact_commit` of
// the database; the system columns of PostgreSQL (`xmin`: the transaction that wrote the row; `xmax`: one that locked
// it).
#[tokio::test]
async fn one_statement_a_tick() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let (host, _) = host(&db, "many.example", 0).await;
    let relays: Vec<i32> = pg
        .query(
            "INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
             SELECT 'wss://many.example/' || i, 1, $1, 'clearnet', 'active', now(), now(), 'seed' \
             FROM generate_series(1, 5000) i RETURNING id",
            &[&host],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    pg.batch_execute(
        "CREATE SEQUENCE statements; \
         CREATE FUNCTION count_statement() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN PERFORM nextval('statements'); RETURN NULL; END $$; \
         CREATE TRIGGER counted AFTER INSERT ON relay_status \
           FOR EACH STATEMENT EXECUTE FUNCTION count_statement();",
    )
    .await
    .unwrap();
    let number = async |sql: &str| -> i64 { pg.query_one(sql, &[]).await.unwrap().get(0) };
    let statements = async || number("SELECT last_value FROM statements").await;
    let commits = async || {
        pg.batch_execute("SELECT pg_stat_force_next_flush()")
            .await
            .unwrap();
        number("SELECT xact_commit FROM pg_stat_database WHERE datname = current_database()").await
    };
    let mut ticks: Vec<Tick> = relays.iter().map(|&r| full_tick(r)).collect();
    let none = HashMap::new();
    let before = commits().await;
    let written = relay_status::upsert_counted(pg, t(DAY_START), &ticks, &[], &none).await;
    assert_eq!((written.unwrap(), statements().await), (5_000, 1));
    // Beside the one that wrote, each step of the protocol and each read of this test ends a transaction, and so does
    // an autovacuum.
    let commits = commits().await - before;
    assert!(commits < 50, "{commits} commits");
    let writers = "SELECT count(DISTINCT xmin::text) FROM relay_status";
    assert_eq!(number(writers).await, 1);

    let left = ticks.remove(0);
    assert!(left.seen_on_no_other.is_some());
    let left = Tick {
        seen_on_no_other: None,
        ..left
    };
    for tick in ticks.iter_mut().skip(100).step_by(500) {
        tick.attempts += 1;
    }
    let asks = Asks::default();
    for &relay in &relays[1..=20] {
        asks.request(id_of(relay), ms(DAY_START));
    }
    let (at, counts) = (t(DAY_START + 10), asks.take());
    let left = [(t(DAY_START), left)];
    let written = relay_status::upsert_counted(pg, at, &ticks, &left, &counts).await;
    assert_eq!((written.unwrap(), statements().await), (31, 2));
    let row = relay_status::read(pg, relays[0]).await.unwrap().unwrap();
    assert_eq!((row.at, &row.tick), (left[0].0, &left[0].1));
    let changed: i64 = pg
        .query_one("SELECT count(*) FROM relay_status WHERE at = $1", &[&at])
        .await
        .unwrap()
        .get(0);
    assert_eq!((changed, number(writers).await), (30, 2));

    let system = async || -> String {
        let columns = "string_agg(concat_ws(' ', ctid, xmin, xmax), ',' ORDER BY relay)";
        let sql = format!("SELECT md5({columns}) FROM relay_status");
        pg.query_one(&sql, &[]).await.unwrap().get(0)
    };
    let before = system().await;
    let later = t(DAY_START + 20);
    let written = relay_status::upsert_counted(pg, later, &ticks, &left, &none).await;
    assert_eq!((written.unwrap(), system().await), (0, before));
}

/// The event `b` of the test key at address `addr`, signed at `created_at`; its bytes say which one it is.
fn own(b: u8, addr: &str, created_at: i64) -> OwnEvent {
    OwnEvent {
        publication: Publication::Nip66,
        pubkey: id(0xaa),
        addr: addr.to_owned(),
        id: id(b),
        kind: 30_166,
        created_at,
        event: format!("event {b}").into_bytes(),
        send_until: Some(t(DAY_START + 28_800)),
    }
}

/// `event id: relay` of each send, by SQL.
async fn sends(pg: &tokio_postgres::Client) -> Vec<String> {
    pg.query(
        "SELECT concat(get_byte(event, 0), ': ', relay_url) FROM own_event_send ORDER BY 1",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

// Property: an event that names a relay by a secret path, with any of the tags in which an own event names a relay, goes
// not into the table, alone or beside others, and the refusal does not say the path; the same events of a relay with no
// secret go in. Source of truth: docs/spec/nip66.md#own-events and rule R11 of docs/spec/census.md#url-rules.
#[tokio::test]
async fn no_own_event_names_a_secret_path() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let secret = "3f9a7c1e5b2d4860a1c3e5f7092b4d6e";
    let named = |b: u8, url: &str| {
        let tags = match b {
            1 => format!(r#"["d","{url}"],["n","clearnet"]"#),
            2 => format!(r#"["r","wss://other.example/","write"],["r","{url}","write"]"#),
            _ => format!(r#"["relay","{url}"]"#),
        };
        OwnEvent {
            event: format!(r#"{{"tags":[{tags}]}}"#).into_bytes(),
            ..own(b, &format!("{b}:"), 100)
        }
    };
    for b in 1..=3 {
        let event = named(b, &format!("wss://relay.example/{secret}"));
        let refused = own_events::put_all(pg, &[own(9, "9:", 100), event], &[]).await;
        let refused = refused.unwrap_err();
        assert!(matches!(refused, Error::SecretNamed { .. }), "{refused:?}");
        assert!(!format!("{refused} {refused:?}").contains(secret));
    }
    assert_eq!(own_events::of_key(pg, &id(0xaa)).await.unwrap(), []);
    let events = [1, 2, 3].map(|b| named(b, "wss://relay.example/"));
    assert_eq!(own_events::put_all(pg, &events, &[]).await.unwrap(), 3);
}

// Property: the sends of an event go with it: a DELETE of the own_events row deletes its own_event_send rows and no
// other; the table refuses a second row with the same event id, and a second row with the same pubkey and addr, and
// a send of an event that is not there. Source of truth: the keys of docs/spec/data.md#postgresql, and the rows that
// SQL written here inserts and reads.
#[tokio::test]
async fn own_event_send_cascades() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let insert = async |b: u8, key: u8, addr: &str| {
        pg.execute(
            "INSERT INTO own_events (publication, pubkey, addr, id, kind, created_at, event) \
             VALUES ('nip66', $1, $2, $3, 30166, 1, 'x')",
            &[&&id(key)[..], &addr, &&id(b)[..]],
        )
        .await
        .map_err(|e| e.code().unwrap().code().to_owned())
    };
    let send = async |b: u8, relay: &str| {
        pg.execute(
            "INSERT INTO own_event_send (event, relay_url, publication, created_at) VALUES ($1, $2, 'nip66', 1)",
            &[&&id(b)[..], &relay],
        )
        .await
        .map_err(|e| e.code().unwrap().code().to_owned())
    };
    assert_eq!(insert(1, 0xaa, "30166:wss://a/").await, Ok(1));
    assert_eq!(insert(2, 0xaa, "30166:wss://b/").await, Ok(1));
    for (b, relay) in [(1, "wss://x/"), (1, "wss://y/"), (2, "wss://x/")] {
        assert_eq!(send(b, relay).await, Ok(1));
    }
    let unique = Err("23505".to_owned());
    assert_eq!(insert(1, 0xaa, "30166:wss://c/").await, unique);
    assert_eq!(insert(3, 0xaa, "30166:wss://a/").await, unique);
    assert_eq!(
        insert(3, 0xbb, "30166:wss://a/").await,
        Ok(1),
        "another key"
    );
    assert_eq!(send(1, "wss://x/").await, unique);
    assert_eq!(send(9, "wss://x/").await, Err("23503".to_owned()));

    pg.execute("DELETE FROM own_events WHERE id = $1", &[&&id(1)[..]])
        .await
        .unwrap();
    assert_eq!(sends(pg).await, ["2: wss://x/"]);
}

// Property: put keeps one event per key and address, the newest: a newer one takes the place of the older with new
// sends; an older one, the same one again, and of two with one created_at the higher id change nothing. A list with
// a relay twice gives one send, an empty list none. expire removes the events of a key and kind below a time, with
// their sends, and leaves the one at that time. Source of truth: docs/spec/nip66.md#own-events ("One event per
// address"), the order of NIP-01, and the rows read by SQL.
#[tokio::test]
async fn own_events_keep_the_newest() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let list = ["wss://x/", "wss://y/", "wss://x/"].map(str::to_owned);
    let a = "30166:wss://a/";
    let put = async |b, at| own_events::put(pg, &own(b, a, at), &list).await.unwrap();
    assert_eq!(own_events::read(pg, &id(0xaa), a).await.unwrap(), None);
    assert!(put(5, 100).await);
    assert_eq!(sends(pg).await, ["5: wss://x/", "5: wss://y/"]);
    assert!(
        own_events::tried(pg, &id(5), "wss://x/", "ok", Try::Sent(t(DAY_START)))
            .await
            .unwrap()
    );
    for (b, at, what) in [
        (5, 100, "the same event"),
        (6, 99, "an older one"),
        (6, 100, "the same time, a higher id"),
    ] {
        assert!(!put(b, at).await, "{what}");
        let stored = own_events::read(pg, &id(0xaa), a).await.unwrap();
        assert_eq!(stored, Some(own(5, a, 100)), "{what}");
        assert_eq!(sends(pg).await, ["5: wss://x/", "5: wss://y/"], "{what}");
    }
    let sent: i64 = pg
        .query_one(
            "SELECT count(*) FROM own_event_send WHERE sent_at IS NOT NULL",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(sent, 1, "a refused put keeps what was sent");
    assert!(put(4, 100).await, "the same time, a lower id");
    assert!(put(7, 101).await, "a newer one");
    assert_eq!(sends(pg).await, ["7: wss://x/", "7: wss://y/"]);
    assert_eq!(
        own_events::read(pg, &id(0xaa), a).await.unwrap(),
        Some(own(7, a, 101))
    );

    let late = own_events::tried(pg, &id(5), "wss://x/", "ok", Try::Sent(t(DAY_START)))
        .await
        .unwrap();
    assert!(!late, "the answer of an event that went");

    let b = own(8, "30166:wss://b/", 100);
    assert!(own_events::put(pg, &b, &[]).await.unwrap());
    assert_eq!(sends(pg).await, ["7: wss://x/", "7: wss://y/"]);
    let expired = async |kind, before| own_events::expire(pg, kind, before).await.unwrap();
    assert_eq!(expired(10_166, 200).await, 0, "another kind");
    assert_eq!(expired(30_166, 101).await, 1);
    assert_eq!(
        own_events::read(pg, &id(0xaa), &b.addr).await.unwrap(),
        None
    );
    assert_eq!(expired(30_166, 102).await, 1);
    assert_eq!(sends(pg).await, Vec::<String>::new());
}

// Property: a put on an address that has an event leaves one row, the new event, with its own sends, whether the old
// ones were delivered or not; of_key gives every event of one key by address, and none of another; delete_keys removes
// every event of the keys it gets with their sends, counts them, and leaves the other keys; no key, an unknown key and a
// key given twice remove nothing more. In the transaction of a caller, a rollback takes both back. Source of truth:
// docs/spec/nip85.md#signing (one transaction per run; a new view removes the own events of the earlier view), the keys
// of docs/spec/data.md#postgresql, and the rows read by SQL.
#[tokio::test]
async fn own_events_replace_and_delete() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let relays = ["wss://x/", "wss://y/"].map(str::to_owned);
    let event = |key: u8, b: u8, addr: &str, at: i64| OwnEvent {
        pubkey: id(key),
        ..own(b, addr, at)
    };
    let of = async |key: u8| -> Vec<u8> {
        let events = own_events::of_key(pg, &id(key)).await.unwrap();
        events.iter().map(|e| e.id[0]).collect()
    };
    let (view, old_view) = (0xaa, 0xbb);
    let first = event(view, 1, "30382:b", 100);
    for e in [
        &first,
        &event(view, 2, "30382:a", 100),
        &event(old_view, 3, "0:", 100),
        &event(old_view, 4, "30382:a", 100),
        &event(0xcc, 5, "0:", 100),
    ] {
        assert!(own_events::put(pg, e, &relays).await.unwrap());
    }
    assert!(
        own_events::tried(pg, &id(1), "wss://x/", "ok", Try::Sent(t(DAY_START)))
            .await
            .unwrap()
    );
    let second = event(view, 6, "30382:b", 200);
    assert!(own_events::put(pg, &second, &relays[1..]).await.unwrap());
    assert_eq!(
        own_events::of_key(pg, &id(view)).await.unwrap(),
        [event(view, 2, "30382:a", 100), second]
    );
    let of_the_view = ["2: wss://x/", "2: wss://y/"];
    let others = ["3: wss://x/", "3: wss://y/", "4: wss://x/", "4: wss://y/"];
    let last = ["5: wss://x/", "5: wss://y/", "6: wss://y/"];
    let all = [&of_the_view[..], &others, &last].concat();
    assert_eq!(sends(pg).await, all);
    assert_eq!(of(0xdd).await, [0; 0], "a key with no event");

    let mut other = crate::pg::second(&db).await;
    let tx = other.transaction().await.unwrap();
    assert_eq!(
        own_events::delete_keys(&tx, &[id(old_view)]).await.unwrap(),
        2
    );
    assert!(
        own_events::put(&tx, &event(view, 7, "0:", 200), &relays)
            .await
            .unwrap()
    );
    tx.rollback().await.unwrap();
    assert_eq!(sends(pg).await, all, "rolled back");

    let delete = async |keys: &[[u8; 32]]| own_events::delete_keys(pg, keys).await.unwrap();
    assert_eq!(delete(&[]).await, 0);
    assert_eq!(delete(&[id(0xdd)]).await, 0);
    assert_eq!(delete(&[id(old_view), id(0xcc), id(old_view)]).await, 3);
    assert_eq!(of(old_view).await, [0; 0]);
    assert_eq!(of(view).await, [2, 6]);
    assert_eq!(sends(pg).await, [&of_the_view[..], &last[2..]].concat());
    assert_eq!(delete(&[id(old_view)]).await, 0, "again");
}

// Property: `put_all` is `put` of each event: each takes its address or not by the order of NIP-01, with its sends; `held`
// says what is stored at the addresses that have an event. `route` makes a list the relays of a publication: a relay new
// on it gets a send of each event that it has none to, one off it loses the sends that are not done, another publication
// changes nothing, and the same list again changes nothing. The last events of an ended view (`send_until` is set) get no
// new relay, are of no key that signs, and go with `forget_ended` once each send is done or `send_until` is past; one
// with no relay stays until then. Source of truth: docs/spec/nip66.md#own-events and docs/spec/nip85.md#signing; the rows
// read by SQL.
#[tokio::test]
async fn own_events_of_a_run() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let list = |urls: &[&str]| -> Vec<String> { urls.iter().map(|u| (*u).to_owned()).collect() };
    let of_run = |b: u8, addr: &str, at: i64| OwnEvent {
        publication: Publication::Nip85,
        send_until: None,
        ..own(b, addr, at)
    };
    let other = own(9, "0:", 100);
    assert!(
        own_events::put(pg, &other, &list(&["wss://x/"]))
            .await
            .unwrap()
    );

    let put = async |events: &[OwnEvent], relays: &[&str]| {
        own_events::put_all(pg, events, &list(relays))
            .await
            .unwrap()
    };
    let (a, b) = ("30382:a", "30382:b");
    let run = [of_run(1, a, 100), of_run(2, b, 100)];
    assert_eq!(put(&run, &["wss://x/", "wss://y/"]).await, 2);
    assert_eq!(put(&run, &["wss://x/", "wss://y/"]).await, 0);
    assert_eq!(put(&[], &["wss://x/"]).await, 0);
    // A later one, and one that the stored one beats.
    let next = [of_run(3, a, 101), of_run(4, b, 99)];
    assert_eq!(put(&next, &["wss://y/"]).await, 1);
    let first = ["2: wss://x/", "2: wss://y/", "3: wss://y/", "9: wss://x/"];
    assert_eq!(sends(pg).await, first);
    let held = own_events::held(pg, &id(0xaa), &list(&[a, b, "30382:c"]))
        .await
        .unwrap();
    let held: BTreeMap<&str, (u8, i64)> = held
        .iter()
        .map(|(addr, held)| (addr.as_str(), (held.id[0], held.created_at)))
        .collect();
    assert_eq!(held, BTreeMap::from([(a, (3, 101)), (b, (2, 100))]));

    let done = Try::Sent(t(DAY_START));
    let sent = async |b: u8, relay: &str| {
        let tried = own_events::tried(pg, &id(b), relay, "ok", done).await;
        assert!(tried.unwrap());
    };
    sent(2, "wss://x/").await;
    let route = async |relays: &[&str]| {
        own_events::route(pg, Publication::Nip85, &list(relays))
            .await
            .unwrap()
    };
    assert_eq!(route(&["wss://x/", "wss://z/"]).await, (3, 2));
    let routed = [
        "2: wss://x/",
        "2: wss://z/",
        "3: wss://x/",
        "3: wss://z/",
        "9: wss://x/",
    ];
    assert_eq!(sends(pg).await, routed);
    assert_eq!(route(&["wss://x/", "wss://z/"]).await, (0, 0));
    // What a relay took stays known while it is off the list.
    assert_eq!(route(&[]).await, (0, 3));
    assert_eq!(sends(pg).await, ["2: wss://x/", "9: wss://x/"]);

    let end = |b: u8, addr: &str| OwnEvent {
        pubkey: id(0xbb),
        send_until: Some(t(DAY_START + 100)),
        ..of_run(b, addr, 100)
    };
    assert_eq!(put(&[end(5, "62:wss://x/")], &["wss://x/"]).await, 1);
    assert_eq!(put(&[end(6, "0:")], &["wss://x/", "wss://y/"]).await, 1);
    assert_eq!(put(&[end(7, "62:wss://y/")], &[]).await, 1);
    let keys = own_events::signing_keys(pg, Publication::Nip85).await;
    assert_eq!(keys.unwrap(), [id(0xaa)]);
    assert_eq!(route(&["wss://x/", "wss://y/", "wss://z/"]).await.0, 5);
    let stands = async || -> Vec<u8> {
        let events = own_events::of_key(pg, &id(0xbb)).await.unwrap();
        let mut ids: Vec<u8> = events.iter().map(|e| e.id[0]).collect();
        ids.sort_unstable();
        ids
    };
    let forget = async |at: u64| {
        own_events::forget_ended(pg, Publication::Nip85, t(DAY_START + at))
            .await
            .unwrap()
    };
    assert_eq!(forget(99).await, 0);
    sent(5, "wss://x/").await;
    sent(6, "wss://x/").await;
    assert_eq!((forget(99).await, stands().await), (1, vec![6, 7]));
    sent(6, "wss://y/").await;
    assert_eq!((forget(99).await, stands().await), (1, vec![7]));
    assert_eq!((forget(100).await, stands().await), (1, vec![]));
    let stored = own_events::of_key(pg, &id(0xaa)).await.unwrap();
    assert_eq!(stored.len(), 3, "the two of the run and the one of NIP-66");
}

// Property: rank_run gives 1 first and then a larger number at each call, from two connections too, and the number of a
// transaction that rolls back goes to nobody; the last number is the largest that rank_runs.run holds, and the next call
// fails and gives none. Source of truth: docs/spec/data.md#postgresql ("one per ranking computation; never reused") and
// the UInt32 of docs/spec/statistics.md#rank.
#[tokio::test]
async fn rank_run_is_never_reused() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let mut other = crate::pg::second(&db).await;
    assert_eq!(rank_run::next(pg).await.unwrap(), 1);
    let tx = other.transaction().await.unwrap();
    assert_eq!(rank_run::next(&tx).await.unwrap(), 2);
    tx.rollback().await.unwrap();
    assert_eq!(rank_run::next(pg).await.unwrap(), 3);
    assert_eq!(rank_run::next(&other).await.unwrap(), 4);

    pg.execute("SELECT setval('rank_run', $1)", &[&i64::from(u32::MAX - 1)])
        .await
        .unwrap();
    assert_eq!(rank_run::next(pg).await.unwrap(), u32::MAX);
    assert!(rank_run::next(pg).await.is_err());
}

// Property: each table of v0.10 that a level raise marks is a word of `level_raise.tbl` and the name of a migrated
// table, and its row reads back with its kind and state. Source of truth: the table of
// docs/spec/statistics.md#level-raise (kinds 1, 7 and 1984 mark author_counts; kind 9735 the three zap tables) and the
// catalog of the engine.
#[tokio::test]
async fn level_raise_tables_of_v010() {
    marks_read_back([
        (Table::AuthorCounts, "author_counts", 1),
        (Table::AuthorCounts, "author_counts", 7),
        (Table::AuthorCounts, "author_counts", 1984),
        (Table::ZapInvoice, "zap_invoice", 9735),
        (Table::ZapMonth, "zap_month", 9735),
        (Table::ZapSignerMonth, "zap_signer_month", 9735),
    ])
    .await;
}

/// Each table of `marks` has the name of a migrated table, and a mark of it for the kind reads back with its state.
pub(crate) async fn marks_read_back<const N: usize>(marks: [(Table, &str, i32); N]) {
    let db = TempDb::new().await;
    let pg = db.postgres();
    for (table, name, kind) in marks {
        assert_eq!(table.as_str(), name);
        let built: u64 = db
            .clickhouse()
            .query(
                "SELECT count() FROM system.tables WHERE database = currentDatabase() AND name = ?",
            )
            .bind(name)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(built, 1, "{name}");
        pg.execute(
            "INSERT INTO level_raise (tbl, kind, raised, state) VALUES ($1, $2, $3, $4)",
            &[
                &table.as_str(),
                &kind,
                &t(DAY_START),
                &State::Waiting.as_str(),
            ],
        )
        .await
        .unwrap();
    }
    let rows: Vec<(Table, i32, State)> = pg
        .query(
            "SELECT tbl, kind, state FROM level_raise ORDER BY tbl, kind",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(
        rows,
        marks.map(|(table, _, kind)| (table, kind, State::Waiting))
    );
}

// Property: a send is due from its put until its OK, at each next try, and until the end of its event, each bound as
// the caller gives it: due at the time of the next try and not one second before, given up at send_until, never for an
// event with no end; only to the relay and of the publication that the caller names, at most limit, the newest event
// first, and of two made in one second the one with the lower id. The
// count of tries stops at 32,767. send_to adds the sends to the relays that have none, due at once, and leaves the
// others as they are; times gives the created_at of each event of the kind. Source of truth: the delivery rules of
// docs/spec/nip66.md#own-events and the times written here.
#[tokio::test]
async fn own_event_sends_are_due() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let relays = ["wss://x/", "wss://y/"].map(str::to_owned);
    let mut endless = own(3, "30166:wss://c/", 100);
    endless.send_until = None;
    // A key of a view that ended has its events in the table still: no caller names a key.
    let mut other = own(4, "30382:a", 99);
    (other.publication, other.pubkey) = (Publication::Nip85, id(0xbb));
    for e in [own(1, "30166:wss://a/", 100), own(2, "30166:wss://b/", 101)] {
        assert!(own_events::put(pg, &e, &relays).await.unwrap());
    }
    for e in [&endless, &other] {
        assert!(own_events::put(pg, e, &relays[..1]).await.unwrap());
    }
    let due = async |at: u64, limit: i64| {
        let mut out = Vec::new();
        for relay in ["x", "y"] {
            let url = format!("wss://{relay}/");
            let due = own_events::due(pg, t(at), &url, Publication::Nip66, limit).await;
            let due = due.unwrap();
            out.extend(
                due.iter()
                    .map(|s| format!("{} {relay} {}", s.id[0], s.attempts)),
            );
        }
        out
    };
    let tried = async |b, relay: &str, outcome| {
        assert!(
            own_events::tried(pg, &id(b), relay, "timeout", outcome)
                .await
                .unwrap()
        );
    };
    let now = DAY_START;
    assert_eq!(
        due(now, 9).await,
        ["2 x 0", "1 x 0", "3 x 0", "2 y 0", "1 y 0"]
    );
    assert_eq!(due(now, 1).await, ["2 x 0", "2 y 0"]);
    assert_eq!(due(now, 0).await, Vec::<String>::new());
    let ranks = own_events::due(pg, t(now), "wss://x/", Publication::Nip85, 9).await;
    assert_eq!(
        ranks.unwrap(),
        [Send {
            id: id(4),
            event: b"event 4".to_vec(),
            attempts: 0,
        }]
    );

    tried(1, "wss://y/", Try::Sent(t(now))).await;
    tried(1, "wss://x/", Try::Again(t(now + 60))).await;
    tried(2, "wss://x/", Try::Again(t(now + 30))).await;
    assert_eq!(due(now + 29, 9).await, ["3 x 0", "2 y 0"]);
    assert_eq!(due(now + 60, 9).await, ["2 x 1", "1 x 1", "3 x 0", "2 y 0"]);
    assert_eq!(due(now + 28_800, 9).await, ["3 x 0"]);

    pg.execute(
        "UPDATE own_event_send SET attempts = 32766 WHERE event = $1",
        &[&&id(3)[..]],
    )
    .await
    .unwrap();
    for _ in 0..2 {
        tried(3, "wss://x/", Try::Again(t(now))).await;
    }
    let late = now + 28_800;
    assert_eq!(due(late, 9).await, ["3 x 32767"]);
    for (b, added) in [(3, 1), (3, 0), (9, 0)] {
        let more = own_events::send_to(pg, &id(b), &relays).await.unwrap();
        assert_eq!(more, added);
    }
    assert_eq!(due(late, 9).await, ["3 x 32767", "3 y 0"]);

    let mut times = own_events::times(pg, &id(0xaa), 30_166).await.unwrap();
    times.sort();
    let want = [("a", 100), ("b", 101), ("c", 100)];
    assert_eq!(times, want.map(|(d, at)| (format!("30166:wss://{d}/"), at)));
    assert_eq!(own_events::times(pg, &id(0xaa), 0).await.unwrap(), []);
}

// Property: what collect writes reaches both engines: the four PostgreSQL tables through the row functions, as the
// one PostgreSQL role, which owns them (no grant: docs/spec/code.md#isolation); and a session row as the ClickHouse
// user collect, whose final version (remote_ids 70,000, status inconsistent) reads back alone from sessions FINAL.
// Source of truth: the owner of each table in pg_tables, and the rows written here.
#[tokio::test]
async fn collect_user_writes() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let owned: i64 = pg
        .query_one(
            "SELECT count(*) FROM pg_tables WHERE schemaname = 'public' AND tableowner = current_user \
               AND tablename IN ('wanted', 'governor', 'relay_status', 'marked_day')",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(owned, 4);
    let (_, r) = host(&db, "collect.example", 1).await;
    assert_eq!(
        wanted::insert(pg, r[0], t(DAY_START), &[id(9)])
            .await
            .unwrap(),
        1
    );
    governor::upsert(pg, &gov(DAY_START)).await.unwrap();
    assert_eq!(
        relay_status::upsert_changed(pg, t(DAY_START), &[full_tick(r[0])])
            .await
            .unwrap(),
        1
    );
    assert!(
        marked_day::mark(pg, Locator::ByTime, DAY, t(DAY_START))
            .await
            .unwrap()
    );
    assert_eq!(wanted::count(pg).await.unwrap(), 1);
    assert!(governor::read(pg).await.unwrap().is_some());
    assert!(relay_status::read(pg, r[0]).await.unwrap().is_some());
    assert_eq!(marked_day::list(pg).await.unwrap().len(), 1);

    let collect = db.clickhouse_as("collect");
    // The open row of the session, then its final row: ReplacingMergeTree(ended) keeps the final one.
    for (ended, remote_ids, status) in [(0, 0, "open"), (60_000, 70_000, "inconsistent")] {
        collect
            .query(
                "INSERT INTO sessions (id, relay, access, method, started, ended, remote_ids, status) \
                 VALUES (7, 1, 'anon', 'neg', fromUnixTimestamp64Milli(toInt64(1796774400000)), \
                   fromUnixTimestamp64Milli(toInt64(1796774400000 + ?)), ?, ?)",
            )
            .bind(ended)
            .bind(remote_ids)
            .bind(status)
            .execute()
            .await
            .unwrap();
    }
    let rows: Vec<(u64, String)> = collect
        .query("SELECT remote_ids, toString(status) FROM sessions FINAL WHERE id = 7")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rows, [(70_000, "inconsistent".to_owned())]);
}

pub(crate) fn entry(b: u8, relay: u32) -> Entry {
    Entry {
        kind: 30_023,
        pubkey: [b ^ 0xff; 32],
        created_at: 1_700_000_000 + u64::from(b),
        id: id(b),
        relay,
        method: 7,
        first_seen: -1 - i64::from(b),
        level: 30,
    }
}

/// A sample of session `session` whose fields are each near an end of their range, so a cut in the wrong place or a
/// wrong byte order changes them.
pub(crate) fn sample(b: u8, session: u64) -> Sample {
    Sample {
        relay: u32::MAX - u32::from(b),
        session,
        id: id(b),
        created_at: u64::MAX - u64::from(b),
        kind: u16::MAX - u16::from(b),
        claim: i8::MIN,
        outcome: i8::MAX,
        asked_at: i64::MIN + i64::from(b),
    }
}

/// Every row of `epoch_journal`, as `each` gives them.
async fn journals(pg: &tokio_postgres::Client) -> Result<Vec<Journal>, bigbrotr_store::Error> {
    let mut rows = Vec::new();
    epoch_journal::each(pg, |row| rows.push(row)).await?;
    Ok(rows)
}

/// What a writer of `journal` would hold: written over the rows of that epoch in a transaction that rolls back.
async fn held(c: &mut tokio_postgres::Client, journal: &Journal) -> Held {
    let mut tx = c.transaction().await.unwrap();
    tx.execute(
        "DELETE FROM epoch_journal WHERE epoch = $1",
        &[&i64::try_from(journal.epoch).unwrap()],
    )
    .await
    .unwrap();
    let held = epoch_journal::write(&mut tx, journal).await.unwrap();
    tx.rollback().await.unwrap();
    held.unwrap()
}

// Property: the row functions of `epoch_journal` write what they read: `write` takes rows of the epoch with the same
// content as written and leaves a row of other content (entries, samples or `ins`) as it is, `each` gives the rows by
// epoch with every byte of every entry and every sample (the extreme values of each field, a negative first_seen and
// asked_at), also a row of samples alone, `delete` the rows of the epoch with the content it names and no other, `absent`
// whether the epoch has no row; the bytes are the layout of data.md#postgresql, little endian, 88 per entry and 64 per
// sample. A row whose bytes are not whole entries or whole samples, or whose count is
// negative, is an error that names its epoch. Source of truth: the layout of docs/spec/data.md#postgresql, written out
// here byte by byte, and the rows read with SQL.
#[tokio::test]
async fn epoch_journal_round_trip() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let mut c = second(&db).await;
    assert_eq!(journals(pg).await.unwrap(), []);
    let first = [entry(1, 3), entry(2, u32::MAX)];
    let second = [entry(3, 0)];
    let found = [sample(5, u64::MAX), sample(6, 0)];
    let journal = |epoch, ins, entries: &[Entry], samples: &[Sample]| Journal {
        epoch,
        ins,
        entries: entries.to_vec(),
        samples: samples.to_vec(),
    };
    let own = journal(9, u16::MAX, &second, &found);
    let written = epoch_journal::write(&mut c, &own).await.unwrap().unwrap();
    assert_eq!((written.epoch, written.parts()), (9, 1));
    // A try again of the same epoch finds its own row; a row of other content, entries, samples or `ins`, is foreign
    // and stays.
    let again = epoch_journal::write(&mut c, &own).await.unwrap();
    assert_eq!(again.as_ref(), Some(&written));
    let foreign = [
        journal(9, u16::MAX, &first, &found),
        journal(9, 20_796, &second, &found),
        journal(9, u16::MAX, &second, &[]),
        journal(9, u16::MAX, &second, &found[..1]),
        journal(9, u16::MAX, &second, &[found[1], found[0]]),
    ];
    for other in &foreign {
        assert_eq!(epoch_journal::write(&mut c, other).await.unwrap(), None);
    }
    let bodies = journal(4, 0, &first, &[]);
    let samples = journal(7, 1, &[], &found);
    let bodies_held = epoch_journal::write(&mut c, &bodies)
        .await
        .unwrap()
        .unwrap();
    let samples_held = epoch_journal::write(&mut c, &samples)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        journals(pg).await.unwrap(),
        [bodies.clone(), samples.clone(), own.clone()]
    );
    assert_eq!(
        epoch_journal::each(pg, |_| ()).await.unwrap(),
        [bodies_held.clone(), samples_held.clone(), written.clone()]
    );
    let row = epoch_journal::rows(pg, &written, 0..1).await.unwrap();
    assert_eq!(row, Some(own.clone()));

    let mut want = Vec::new();
    want.extend_from_slice(&30_023u16.to_le_bytes());
    want.extend_from_slice(&[3 ^ 0xff; 32]);
    want.extend_from_slice(&1_700_000_003u64.to_le_bytes());
    want.extend_from_slice(&[3; 32]);
    want.extend_from_slice(&0u32.to_le_bytes());
    want.push(7);
    want.extend_from_slice(&(-4i64).to_le_bytes());
    want.push(30);
    assert_eq!(want.len(), 88);
    let (n, bytes): (i32, Vec<u8>) = pg
        .query_one("SELECT n, rows FROM epoch_journal WHERE epoch = 9", &[])
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    assert_eq!((n, bytes), (1, want));
    // The samples in the column order of `samples`: relay, session, id, created_at, kind, claim, outcome, asked_at.
    let mut want = Vec::new();
    for (b, session) in [(5u8, u64::MAX), (6, 0)] {
        want.extend_from_slice(&(u32::MAX - u32::from(b)).to_le_bytes());
        want.extend_from_slice(&session.to_le_bytes());
        want.extend_from_slice(&[b; 32]);
        want.extend_from_slice(&(u64::MAX - u64::from(b)).to_le_bytes());
        want.extend_from_slice(&(u16::MAX - u16::from(b)).to_le_bytes());
        want.extend_from_slice(&[0x80, 0x7f]);
        want.extend_from_slice(&(i64::MIN + i64::from(b)).to_le_bytes());
    }
    assert_eq!(want.len(), 2 * 64);
    let (m, bytes): (i32, Vec<u8>) = pg
        .query_one("SELECT m, samples FROM epoch_journal WHERE epoch = 7", &[])
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    assert_eq!((m, bytes), (2, want));

    // Torn samples, each in a transaction that rolls back: a byte too many, a sample too few, a negative count.
    for tear in [
        "UPDATE epoch_journal SET samples = samples || '\\x00'::bytea WHERE epoch = 7",
        "UPDATE epoch_journal SET samples = substring(samples FROM 65) WHERE epoch = 7",
        "UPDATE epoch_journal SET m = -1, samples = '' WHERE epoch = 7",
    ] {
        pg.batch_execute(&format!("BEGIN; {tear}")).await.unwrap();
        let e = journals(pg).await.unwrap_err().to_string();
        assert!(e.contains("epoch 7"), "{tear}: {e}");
        pg.batch_execute("ROLLBACK").await.unwrap();
    }
    pg.execute(
        "UPDATE epoch_journal SET rows = substring(rows FROM 2) WHERE epoch = 4",
        &[],
    )
    .await
    .unwrap();
    let e = journals(pg).await.unwrap_err().to_string();
    assert!(e.contains("epoch 4"), "{e}");
    // `delete` takes only the row with the content it names: a row of other entries, other samples or another `ins`,
    // and the torn row, stay, and the answer says that a row of the epoch is left. With no row of the epoch there is
    // none left.
    for other in &foreign {
        let other = held(&mut c, other).await;
        assert!(!epoch_journal::delete(pg, &other).await.unwrap());
    }
    let other = held(&mut c, &journal(7, 1, &[], &[])).await;
    assert!(!epoch_journal::delete(pg, &other).await.unwrap());
    assert!(!epoch_journal::delete(pg, &bodies_held).await.unwrap());
    let other = held(&mut c, &journal(5, 0, &first, &[])).await;
    assert!(epoch_journal::delete(pg, &other).await.unwrap());
    assert!(!epoch_journal::absent(pg, 9).await.unwrap());
    assert!(epoch_journal::absent(pg, 5).await.unwrap());
    let epochs = "SELECT array_agg(epoch ORDER BY epoch) FROM epoch_journal";
    let left: Vec<i64> = pg.query_one(epochs, &[]).await.unwrap().get(0);
    assert_eq!(left, [4, 7, 9]);
    assert!(epoch_journal::delete(pg, &written).await.unwrap());
    assert!(epoch_journal::delete(pg, &samples_held).await.unwrap());
    let left: Vec<i64> = pg.query_one(epochs, &[]).await.unwrap().get(0);
    assert_eq!(left, [4]);
    assert!(epoch_journal::absent(pg, 9).await.unwrap());
}

// Property: an epoch above `PART` entries or samples goes in rows of at most `PART` of each, all or none: `each` gives
// every value once and in its order, and an epoch of exactly `PART` is one row. A session that ends between two rows
// leaves none, and the next try writes them all. An epoch with a row missing, or with one too many, is an error that
// names it, never a shorter epoch. A row whose content changed is no row of the writer: `rows` does not give it, and
// `delete` says so in a transaction, whose end without a commit keeps every row. An epoch with more or fewer rows whose
// first ones are equal is foreign to `write`. Source of truth: the values made here and the rows read with SQL.
#[tokio::test]
async fn epoch_journal_of_many_rows() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let mut c = second(&db).await;
    let journal = |epoch, entries: usize, samples: usize| Journal {
        epoch,
        ins: 20_796,
        entries: (0..entries)
            .map(|i| Entry {
                created_at: u64::try_from(i).unwrap(),
                ..entry(1, 3)
            })
            .collect(),
        samples: (0..samples)
            .map(|i| sample(1, u64::try_from(i).unwrap()))
            .collect(),
    };
    let own = journal(9, 2 * PART + 1, PART + 2);
    let rows = async || -> Vec<(i64, i32, i32, i32, i32)> {
        pg.query(
            "SELECT epoch, part, parts, n, m FROM epoch_journal ORDER BY epoch, part",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect()
    };
    let part = i32::try_from(PART).unwrap();
    let want = [(9, 0, 3, part, part), (9, 1, 3, part, 2), (9, 2, 3, 1, 0)];

    // The session ends when the second row arrives.
    pg.batch_execute(
        "CREATE FUNCTION cut_session() RETURNS trigger LANGUAGE plpgsql AS \
         'BEGIN PERFORM pg_terminate_backend(pg_backend_pid()); PERFORM pg_sleep(60); RETURN NEW; END'; \
         CREATE TRIGGER cut_session BEFORE INSERT ON epoch_journal FOR EACH ROW WHEN (NEW.part = 1) \
         EXECUTE FUNCTION cut_session()",
    )
    .await
    .unwrap();
    assert!(epoch_journal::write(&mut c, &own).await.is_err());
    assert_eq!(rows().await, []);
    pg.batch_execute("DROP TRIGGER cut_session ON epoch_journal")
        .await
        .unwrap();
    let mut c = second(&db).await;
    let written = epoch_journal::write(&mut c, &own).await.unwrap().unwrap();
    assert_eq!(written.parts(), 3);
    assert_eq!(rows().await, want);
    let again = epoch_journal::write(&mut c, &own).await.unwrap();
    assert_eq!(again.as_ref(), Some(&written));

    let read = journals(pg).await.unwrap();
    assert_eq!(read.len(), 3);
    let joined = Journal {
        entries: read.iter().flat_map(|r| r.entries.clone()).collect(),
        samples: read.iter().flat_map(|r| r.samples.clone()).collect(),
        ..own.clone()
    };
    assert!(joined == own, "the rows hold the epoch, in its order");
    for (i, row) in read.into_iter().enumerate() {
        let part = epoch_journal::rows(pg, &written, i..i + 1).await.unwrap();
        assert!(part == Some(row), "part {i}");
    }
    let all = epoch_journal::rows(pg, &written, 0..3).await.unwrap();
    assert!(all.as_ref() == Some(&own), "the rows joined");

    // Equal first rows, and one row fewer or more.
    for entries in [PART, 2 * PART, 3 * PART + 1] {
        let other = journal(9, entries, PART + 2);
        assert_eq!(epoch_journal::write(&mut c, &other).await.unwrap(), None);
        assert_eq!(rows().await, want);
    }
    let one = epoch_journal::write(&mut c, &journal(3, PART, PART)).await;
    assert_eq!(one.unwrap().unwrap().parts(), 1);

    for tear in [
        "DELETE FROM epoch_journal WHERE epoch = 9 AND part = 0",
        "DELETE FROM epoch_journal WHERE epoch = 9 AND part = 1",
        "DELETE FROM epoch_journal WHERE epoch = 9 AND part = 2",
        "UPDATE epoch_journal SET parts = 1 WHERE epoch = 9",
        "INSERT INTO epoch_journal SELECT 3, 1, 1, ins, n, rows, m, samples FROM epoch_journal WHERE epoch = 9 AND part = 2",
    ] {
        pg.batch_execute(&format!("BEGIN; {tear}")).await.unwrap();
        let e = journals(pg).await.unwrap_err().to_string();
        let epoch = if tear.starts_with("INSERT") {
            "epoch 3"
        } else {
            "epoch 9"
        };
        assert!(e.contains(epoch), "{tear}: {e}");
        pg.batch_execute("ROLLBACK").await.unwrap();
    }
    pg.batch_execute("BEGIN; UPDATE epoch_journal SET ins = ins + 1 WHERE epoch = 9 AND part = 1")
        .await
        .unwrap();
    for (parts, there) in [(0..1, true), (1..2, false), (0..3, false), (2..3, true)] {
        let read = epoch_journal::rows(pg, &written, parts).await.unwrap();
        assert_eq!(read.is_some(), there);
    }
    assert!(!epoch_journal::delete(pg, &written).await.unwrap());
    pg.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(rows().await[1..], want);
    assert!(epoch_journal::delete(pg, &written).await.unwrap());
    assert_eq!(epoch_journal::rows(pg, &written, 0..3).await.unwrap(), None);
    assert_eq!(rows().await, [(3, 0, 1, part, part)]);
}
