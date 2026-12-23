//! The monthly transfer of collect (docs/spec/flow.md#transfer): the bytes that the sockets of the actors receive go
//! into the count of the governor, whose row keeps it across a restart.

use bigbrotr_core::Class;
use bigbrotr_replay::Class as ReplayClass;

use super::*;
use crate::date::Date;

/// The history events of the relay, each `EVENT_BYTES` long. The relay writes one message a second (`Hostile::Slow`
/// at `EVENT_BYTES` a second), so the walk of 20 MB still runs at the tick that ends the day's quota. A page of these
/// events is past the reservation of a page (500 events of 2,500 B, 12 of these), so the walk reads on top-ups, and at
/// credit 0 it ends `no_credit` at most 13 messages after the cut (docs/spec/flow.md#permits).
const EVENTS: u64 = 200;
const EVENT_BYTES: usize = 100_000;
/// The cap of the credit: a calm tick gives 5% of it, which holds the reservation of a page of the walk, so one calm
/// tick lets the walk start.
const CAP: u64 = 64 << 20;
/// The quota of the day that the test asks for: the history bytes that end the day.
const QUOTA: u64 = 4_096;

/// The sightings of `relay` by `method` in the record.
async fn sightings(db: &TempDb, relay: RelayId, method: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM sightings FINAL WHERE relay = ? AND method = ?")
        .bind(relay.0)
        .bind(method)
        .fetch_one()
        .await
        .unwrap()
}

/// The live sighting of `id` on `relay` is in the record.
async fn live_sighting(db: &TempDb, relay: RelayId, id: EventId) -> bool {
    db.clickhouse()
        .query(
            "SELECT count() FROM sightings FINAL WHERE relay = ? AND method = 'live' AND id = unhex(?)",
        )
        .bind(relay.0)
        .bind(hex::encode(id.0))
        .fetch_one::<u64>()
        .await
        .unwrap()
        == 1
}

/// The `transfer` object of the governor row, and the row.
async fn transfer(db: &TempDb) -> (serde_json::Value, rows::governor::Governor) {
    let row = rows::governor::read(db.postgres()).await.unwrap().unwrap();
    (row.stages["transfer"].clone(), row)
}

fn field(t: &serde_json::Value, key: &str) -> u64 {
    t[key].as_u64().unwrap_or_else(|| panic!("no {key} in {t}"))
}

// Property (#2149): the bytes that the sockets of collect receive count in the monthly transfer: at a tick after the
// history walk read more than the day's quota, the `transfer` object of the `governor` row holds them, the credit is 0
// with the reason of the quota, the open history session ends `no_credit`, and live goes on; after a restart the count of
// the month goes on from the stored row. Source of truth: docs/spec/flow.md#transfer, the formula worked by hand: a
// new month with nothing used and no live bytes yesterday gives a quota of cap ÷ the days left, today included; the
// history bytes read are at least the stored `req` sightings times the size of the smallest event of the corpus, as
// each copy came whole on the socket. Hostile: the relay writes one 100 KB message a second, so the walk is cut in
// its middle. Restricted: credit 0 for history while live still reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn day_quota_counts_socket_bytes() {
    let db = TempDb::new().await;
    let corpus: Vec<_> = (0..EVENTS)
        .map(|i| bigbrotr_replay::fixtures::sized_at(EVENT_BYTES, SYNTHETIC_BASE + i))
        .collect();
    let smallest = u64::try_from(corpus.iter().map(|e| e.to_json().len()).min().unwrap()).unwrap();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::Slow {
            bytes_per_s: EVENT_BYTES,
        }],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let (relay, url) = relays(&db, &net, 1).await.remove(0);
    // Noon of today, UTC: the ticks of the test stay in one day.
    let today = Date::today();
    let noon =
        UNIX_EPOCH + Duration::from_secs(u64::try_from(today.days()).unwrap() * 86_400 + 43_200);
    let days_left = u64::try_from(today.next_month().days() - today.days()).unwrap();
    let limits = governor::Limits {
        max: CAP,
        disk_free_min: disk::DiskFreeMin::Bytes(0),
        transfer_per_month: QUOTA * days_left,
    };
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: Arc::new(store_chain::Wall),
        stage: Arc::new(store_chain::Wall),
        checks: true,
        table: None,
    };
    let mut role = Role::start_with(&db, Counter::from(0), limits, wiring).await;
    role.spawn(relay, &url);
    role.live(relay, Status::Open).await;

    // A calm tick gives history its first credit; no history byte has come yet.
    let (_, first) = role.tick_alone(&db, noon).await;
    assert_eq!(u64::try_from(first.credit).unwrap(), CAP / 20, "{first:?}");
    let at = noon + Duration::from_secs(10);
    let (t, _) = transfer(&db).await;
    assert_eq!(field(&t, "history_today"), 0, "{t}");
    assert_eq!(
        field(&t, "day"),
        u64::try_from(today.days()).unwrap(),
        "{t}"
    );

    let window = bigbrotr_core::Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + EVENTS,
    };
    let session = SessionId(1_000_000);
    read_actors(&role.actors)[&relay].history(window, Class::Paged, session, None);
    let enough = QUOTA / smallest + 1;
    reached(
        "the walk stored more copies than the quota holds",
        || async { sightings(&db, relay, "req").await >= enough },
    )
    .await;
    role.tick(at).await;
    let (t, cut) = transfer(&db).await;
    assert_eq!(cut.credit, 0, "{cut:?}");
    assert!(
        cut.reason
            .contains("day quota of transfer_per_month used, credit 0 until 00:00 UTC"),
        "{}",
        cut.reason
    );
    let (live, history) = (field(&t, "live_today"), field(&t, "history_today"));
    assert!(history >= enough * smallest, "{t}");
    assert!(live > 0, "the live REQ and its EOSE: {t}");
    assert_eq!(field(&t, "used"), live + history, "{t}");
    until(
        &mut role.saw,
        "the history session ends no_credit",
        |s| s.method == Method::Req && s.status == Status::NoCredit,
        |s| s.status != Status::Open && (s.method == Method::Live || s.status != Status::NoCredit),
    )
    .await;

    // Live goes on at credit 0.
    let now_s = wall_s();
    let event = synthetic_at(1, now_s).remove(0);
    net.publish(0, event.clone());
    reached("a live copy after the cut is stored", || async {
        live_sighting(&db, relay, event.id).await
    })
    .await;
    role.stop_at(at + Duration::from_secs(5)).await;
    let (before, _) = transfer(&db).await;

    // A plain restart: the count of the month goes on from the row.
    let mut role = Role::start_with(
        &db,
        Counter::from(1_000),
        limits,
        Wiring {
            hot: Hot::Every,
            cold_quota: store_chain::COLD_QUOTA_MAX,
            cold_per_relay: config::COLD_PER_RELAY,
            clock: Arc::new(store_chain::Wall),
            stage: Arc::new(store_chain::Wall),
            checks: true,
            table: None,
        },
    )
    .await;
    role.spawn(relay, &url);
    role.live(relay, Status::Open).await;
    let again = synthetic_at(1, now_s + 1).remove(0);
    net.publish(0, again.clone());
    reached("a live copy of the second run is stored", || async {
        live_sighting(&db, relay, again.id).await
    })
    .await;
    role.tick(at + Duration::from_secs(10)).await;
    let (after, row) = transfer(&db).await;
    let gained = |key| field(&after, key) - field(&before, key);
    assert!(gained("live_today") > 0, "{before} {after}");
    assert_eq!(
        field(&after, "used"),
        field(&before, "used") + gained("live_today") + gained("history_today"),
        "{before} {after}"
    );
    assert_eq!(field(&after, "day"), field(&before, "day"));
    // The quota of the day stays spent across the restart.
    assert_eq!(row.credit, 0, "{row:?}");
    role.stop().await;
}

// status::traffic_counts_what_no_session_has (#2430). Property: the bytes that are in no session row count in the used
// bytes of the month, and once: the class probe, whose steps get one event here, moves `used` by the size of its
// message, and so does the fetch of one body; the frames around them (the answer of the upgrade, `EOSE`, `NEG-ERR`)
// add less than 1 KB. The fetch is the one of the NIP-77 sessions and of the sweep: both ask through `Runner::pump`. Source of truth: docs/spec/flow.md#transfer ("all bytes, live included"), the length of the
// one event that the relay holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn traffic_counts_what_no_session_has() {
    let db = TempDb::new().await;
    let event = bigbrotr_replay::fixtures::sized_at(EVENT_BYTES, SYNTHETIC_BASE);
    let id = event.id;
    let body = u64::try_from(event.to_json().len()).unwrap();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: vec![event],
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let (relay, url) = relays(&db, &net, 1).await.remove(0);
    let noon = UNIX_EPOCH
        + Duration::from_secs(u64::try_from(Date::today().days()).unwrap() * 86_400 + 43_200);
    let limits = governor::Limits {
        max: CAP,
        disk_free_min: disk::DiskFreeMin::Bytes(0),
        transfer_per_month: 1_000_000_000_000,
    };
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: Arc::new(store_chain::Wall),
        stage: Arc::new(store_chain::Wall),
        checks: true,
        table: None,
    };
    let mut role = Role::start_with(&db, Counter::from(0), limits, wiring).await;
    role.spawn(relay, &url);
    role.live(relay, Status::Open).await;
    // A calm tick gives history its first credit, which holds the 2 MiB that the NIP-77 step of the probe reserves. A
    // later tick can halve it: its time is noon, and the epochs have the time of the wall. So the probe goes first.
    role.tick_alone(&db, noon).await;
    let (start, _) = transfer(&db).await;
    assert_eq!(field(&start, "history_today"), 0, "{start}");

    let once = |before: &serde_json::Value, after: &serde_json::Value| {
        let gained = |key| field(after, key) - field(before, key);
        let (live, history) = (gained("live_today"), gained("history_today"));
        assert!((body..body + 1_000).contains(&history), "{before} {after}");
        assert!(live < 1_000, "{before} {after}");
        assert_eq!(gained("used"), history + live, "{before} {after}");
    };

    let probe = read_actors(&role.actors)[&relay].probe(Vec::new());
    let probed = tokio::time::timeout(DEADLINE, probe)
        .await
        .expect("the probe did not end in time")
        .unwrap();
    let events = probed.steps.iter().find_map(|step| match step {
        bigbrotr_net::probe::Step::History { events, .. } => Some(*events),
        _ => None,
    });
    assert_eq!(events, Some(1), "{:?}", probed.steps);
    role.tick(noon + Duration::from_secs(10)).await;
    let (measured, _) = transfer(&db).await;
    once(&start, &measured);

    read_actors(&role.actors)[&relay].fetch(vec![id], SessionId(1_000_000));
    reached("the body of the fetch is stored", || async {
        sightings(&db, relay, "req").await == 1
    })
    .await;
    role.tick(noon + Duration::from_secs(20)).await;
    let (fetched, _) = transfer(&db).await;
    once(&measured, &fetched);
    role.stop().await;
}
