//! `relay_status::list` and the reads that share its columns and decoder (docs/spec/flow.md#status).

use bigbrotr_core::asks::Asks;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::unix_ms;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::relay_status::{self, Listed, Socket, Tick};
use bigbrotr_store::testkit::TempDb;
use serde_json::json;

use crate::pg::second;
use crate::rows::{DAY_START, full_tick, host, id_of, t};

/// The registry URL of each relay id, by SQL.
async fn urls(db: &TempDb) -> std::collections::BTreeMap<i32, String> {
    db.postgres()
        .query("SELECT id, url FROM relay", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// `list` against `read` of each id: each row once, in relay order, equal to the read of its id, with the URL of its
/// relay; the relays in `without` have no row.
async fn list_matches_reads(db: &TempDb, with: &[i32], without: &[i32]) -> Vec<Listed> {
    let pg = db.postgres();
    let listed = relay_status::list(pg).await.unwrap();
    let ids: Vec<i32> = listed.iter().map(|l| l.row.tick.relay).collect();
    let mut want = with.to_vec();
    want.sort_unstable();
    assert_eq!(ids, want, "each row once, in relay order");
    let urls = urls(db).await;
    for l in &listed {
        let read = relay_status::read(pg, l.row.tick.relay).await.unwrap();
        assert_eq!(read.as_ref(), Some(&l.row));
        assert_eq!(l.url, urls[&l.row.tick.relay]);
        assert_eq!(
            relay_status::read_url(pg, &l.url).await.unwrap(),
            Some(Some(l.row.clone()))
        );
    }
    for id in without {
        assert_eq!(relay_status::read(pg, *id).await.unwrap(), None);
        assert_eq!(
            relay_status::read_url(pg, &urls[id]).await.unwrap(),
            Some(None)
        );
    }
    let unknown = "wss://no-relay.invalid";
    assert!(!urls.values().any(|u| u == unknown));
    assert_eq!(relay_status::read_url(pg, unknown).await.unwrap(), None);
    listed
}

/// The tick of version `v`: a few columns carry the number, so a row read back names the write it came from.
fn tick_at(relay: i32, v: i32) -> Tick {
    Tick {
        attempts: v,
        failed_run: i16::try_from(v).unwrap(),
        last_error: Some(format!("version {v}")),
        ..full_tick(relay)
    }
}

// Property: `list` gives every row once, in relay order, each equal to `read` of its id and to `read_url` of its
// URL, the URL as the registry stores it: 50 relays of two hosts whose tick columns are set, null (`Tick::new`) and
// changed by a second tick, with the counters and the host pause of other writers; a relay with no row is in no read,
// and `read_url` tells it (`Some(None)`) from a URL of no relay (`None`).
// Hostile rows: every column at an end of its type, and a URL that the URL rules would not write, read back as
// stored; a word outside the socket states fails `list` and the read of that relay, never another read, and never
// gives a value. Race: while another connection writes every row in one transaction, again and again, each `list`
// is one snapshot: every row of the same write. Source of truth: the ticks written here, and the rows by SQL.
#[tokio::test]
async fn list_equals_read() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    assert!(relay_status::list(pg).await.unwrap().is_empty());
    let (h1, a) = host(&db, "list-a.example", 25).await;
    let (_, b) = host(&db, "list-b.example", 26).await;
    let (relays, idle) = {
        let mut all: Vec<i32> = a.iter().chain(&b).copied().collect();
        let idle = all.pop().unwrap();
        (all, idle)
    };
    assert_eq!(relays.len(), 50);
    let first: Vec<Tick> = relays
        .iter()
        .enumerate()
        .map(|(i, &r)| match i % 3 {
            0 => full_tick(r),
            1 => Tick::new(r),
            _ => tick_at(r, 1),
        })
        .collect();
    relay_status::upsert_changed(pg, t(DAY_START), &first)
        .await
        .unwrap();
    let changed: Vec<Tick> = first
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 3 == 2)
        .map(|(_, tick)| Tick {
            socket: Socket::Backoff,
            invalid: Some(json!({"bad_sig": 9})),
            seen_on_no_other: None,
            ..tick.clone()
        })
        .collect();
    relay_status::upsert_changed(pg, t(DAY_START + 10), &changed)
        .await
        .unwrap();
    relay_status::pause_host(pg, h1, t(DAY_START + 11), t(DAY_START + 71), 60)
        .await
        .unwrap();
    for &r in relays.iter().step_by(7) {
        relay_status::count_connection(pg, r, t(DAY_START + 12))
            .await
            .unwrap();
        let asks = Asks::default();
        asks.refusal(id_of(r), unix_ms(t(DAY_START + 13)), Refusal::Http(429));
        relay_status::add_asked(pg, t(DAY_START + 13), &asks.take())
            .await
            .unwrap();
    }
    let listed = list_matches_reads(&db, &relays, &[idle]).await;
    // The values are the written ones, so `read` is no second copy of a wrong decoder.
    for l in &listed {
        let i = relays.iter().position(|&r| r == l.row.tick.relay).unwrap();
        let mut want = if i % 3 == 2 {
            changed[i / 3].clone()
        } else {
            first[i].clone()
        };
        // A count on a new day of the row starts the spot checks of the day again.
        if i % 7 == 0 {
            want.spot_checks_day = None;
        }
        assert_eq!(l.row.tick, want, "relay {}", l.row.tick.relay);
        let paused = a.contains(&l.row.tick.relay);
        assert_eq!(l.row.refused_until.is_some(), paused);
    }
    assert_eq!(listed[0].row.refusals_day, Some(json!({"429": 1})));

    // A row at the ends of its types, of a relay whose stored URL the URL rules would not write.
    let odd: i32 = pg
        .query_one(
            "INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
             VALUES ('WSS://Odd.example:443/ü?q=''x''&r=\"y\"', 1, $1, 'clearnet', 'active', now(), now(), 'seed') \
             RETURNING id",
            &[&h1],
        )
        .await
        .unwrap()
        .get(0);
    pg.execute(
        "INSERT INTO relay_status (relay, at, socket, class, probed_at, page, depth_limit, auth_required, \
           refused_until, refused_wait, refused_daily, refused_since, outcome, outcome_reason, outcome_at, failed_run, \
           conns_full, day, conns_day, requests_day, refusals_day, \
           spot_checks_day, broad_filters_refused, attempts, next_attempt, last_error, live_rate, live_event_at, \
           bucket, read_pause_ms, credit_bytes, served_today, cold_bytes, pinned, wanted, invalid, \
           silence_closes, seen_on_no_other) \
         VALUES ($1, '9999-12-31 23:59:59.999999+00', 'revisit', 'paged', '0001-01-01 00:00:00+00', 2147483647, \
           -9223372036854775808, false, '1969-12-31 23:59:59+00', -2147483648, true, '9999-12-31 00:00:00+00', 'failed', \
           'tls: ''quoted'' \"double\" ü 🦀', '0001-01-01 00:00:00+00', 32767, '0001-01-01 00:00:00+00', \
           '9999-12-31', 2147483647, -2147483648, '{\"429\": 9223372036854775807}', \
           '{\"a\": [[[[1, 2.5, null, true, \"x\"]]]]}', true, -2147483648, '0001-01-01 00:00:00+00', '', \
           3.4028235e38, '9999-12-31 23:59:59+00', -3.4028235e38, 9223372036854775807, -9223372036854775808, \
           9223372036854775807, 0, -9223372036854775808, -2147483648, '{}', 2147483647, 1.17549435e-38)",
        &[&odd],
    )
    .await
    .unwrap();
    let mut with = relays.clone();
    with.push(odd);
    let listed = list_matches_reads(&db, &with, &[idle]).await;
    let o = &listed.last().unwrap().row;
    assert_eq!(
        listed.last().unwrap().url,
        "WSS://Odd.example:443/ü?q='x'&r=\"y\""
    );
    assert_eq!(
        (
            o.tick.page,
            o.tick.depth_limit,
            o.tick.attempts,
            o.tick.failed_run,
            o.conns_full.is_some_and(|t| t < std::time::UNIX_EPOCH),
            o.day
        ),
        (
            Some(i32::MAX),
            Some(i64::MIN),
            i32::MIN,
            i16::MAX,
            true,
            Some(2_932_896)
        )
    );
    assert_eq!(
        (o.tick.live_rate, o.tick.bucket, o.tick.seen_on_no_other),
        (Some(f32::MAX), Some(f32::MIN), Some(f32::MIN_POSITIVE))
    );
    assert_eq!(o.refusals_day, Some(json!({"429": i64::MAX})));
    assert_eq!(o.tick.last_error.as_deref(), Some(""));

    // A word outside the socket states.
    pg.execute(
        "UPDATE relay_status SET socket = 'sleeping' WHERE relay = $1",
        &[&odd],
    )
    .await
    .unwrap();
    assert!(relay_status::list(pg).await.is_err());
    assert!(relay_status::read(pg, odd).await.is_err());
    assert!(relay_status::read(pg, relays[0]).await.unwrap().is_some());
    pg.execute("DELETE FROM relay_status WHERE relay = $1", &[&odd])
        .await
        .unwrap();

    // Race: every row rewritten in one transaction per version, while `list` reads.
    let start: Vec<Tick> = relays.iter().map(|&r| tick_at(r, 1)).collect();
    relay_status::upsert_changed(pg, t(DAY_START + 90), &start)
        .await
        .unwrap();
    let mut writer = second(&db).await;
    let versions = 20;
    let done = std::cell::Cell::new(false);
    let write = async {
        for v in 2..=versions {
            let ticks: Vec<Tick> = relays.iter().map(|&r| tick_at(r, v)).collect();
            let tx = writer.transaction().await.unwrap();
            let n = relay_status::upsert_changed(&tx, t(DAY_START + 100), &ticks)
                .await
                .unwrap();
            assert_eq!(n, 50);
            tx.commit().await.unwrap();
        }
        done.set(true);
    };
    let read = async {
        let mut seen = Vec::new();
        while !done.get() {
            let listed = relay_status::list(pg).await.unwrap();
            assert_eq!(listed.len(), 50);
            let v: Vec<i32> = listed.iter().map(|l| l.row.tick.attempts).collect();
            assert!(v.iter().all(|&a| a == v[0]), "one snapshot: {v:?}");
            seen.push(v[0]);
            tokio::task::yield_now().await;
        }
        seen
    };
    let ((), seen) = tokio::join!(write, read);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    assert!(seen.len() >= 2, "{seen:?}");
    let last = list_matches_reads(&db, &relays, &[idle]).await;
    assert!(
        last.iter()
            .all(|l| l.row.tick == tick_at(l.row.tick.relay, versions))
    );
}

// Property: `Coordination::out_of_live` gives the `active` relays that collect does not read live: those in backoff or
// in the daily revisit, and every relay of a host whose pause has not ended, whatever its socket; not a connected
// relay, one in no tick, one whose pause ended at the time of the read, nor a relay that left the registry. A paused
// relay in backoff comes once. Source of truth: docs/spec/collect.md#socket-states and the rows planted here.
#[tokio::test]
async fn relays_out_of_live() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    assert!(c.out_of_live(t(DAY_START)).await.unwrap().is_empty());
    let (_, a) = host(&db, "live-a.example", 5).await;
    let (paused, b) = host(&db, "live-b.example", 3).await;
    let ticks: Vec<Tick> = [
        (a[0], Socket::Connected),
        (a[1], Socket::Backoff),
        (a[2], Socket::Revisit),
        (a[3], Socket::Backoff),
        (b[0], Socket::Backoff),
        (b[1], Socket::Connected),
    ]
    .into_iter()
    .map(|(relay, socket)| Tick {
        socket,
        ..Tick::new(relay)
    })
    .collect();
    relay_status::upsert_changed(pg, t(DAY_START), &ticks)
        .await
        .unwrap();
    pg.execute("UPDATE relay SET state = 'dormant' WHERE id = $1", &[&a[3]])
        .await
        .unwrap();
    relay_status::pause_host(pg, paused, t(DAY_START), t(DAY_START + 60), 60)
        .await
        .unwrap();
    let ids = async |s| -> Vec<i32> {
        let rows = c.out_of_live(t(DAY_START + s)).await.unwrap();
        let mut ids: Vec<i32> = rows.iter().map(|l| l.row.tick.relay).collect();
        ids.sort_unstable();
        ids
    };
    let mut want = vec![a[1], a[2], b[0], b[1], b[2]];
    want.sort_unstable();
    assert_eq!(ids(59).await, want);
    let mut want = vec![a[1], a[2], b[0]];
    want.sort_unstable();
    assert_eq!(ids(60).await, want);
}
