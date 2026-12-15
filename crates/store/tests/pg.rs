//! The coordination doors of `Store` that collect uses without an engine client (docs/spec/data.md#postgresql). The
//! checks read the rows with SQL written here, never with the row functions behind the doors.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::pin::pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_core::{EventId, RelayId};
use bigbrotr_store::pg::rows::wanted;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};

/// 2026-12-09 00:00:00 UTC.
const DAY_START: u64 = 1_796_774_400;

fn t(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

/// The `n`-th id: distinct for each `n`, and in byte order the same as `n`.
fn id(n: u32) -> EventId {
    let mut id = [0x5a; 32];
    id[..4].copy_from_slice(&n.to_be_bytes());
    EventId(id)
}

fn ids(range: std::ops::Range<u32>) -> Vec<EventId> {
    range.map(id).collect()
}

/// `n` relays in the registry of `db`.
async fn relays(db: &TempDb, n: usize) -> Vec<RelayId> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("wss://need{i}.example.com")).unwrap();
        out.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    out
}

fn key(relay: RelayId) -> i32 {
    i32::try_from(relay.0).unwrap()
}

/// The `wanted` rows of `relay`: id → (time, attempts).
async fn rows(db: &TempDb, relay: RelayId) -> BTreeMap<[u8; 32], (SystemTime, i16)> {
    db.postgres()
        .query(
            "SELECT id, at, attempts FROM wanted WHERE relay = $1",
            &[&key(relay)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let id: Vec<u8> = r.get(0);
            (id.try_into().unwrap(), (r.get(1), r.get(2)))
        })
        .collect()
}

/// The rows that `ids` should give: each id once, with time `at` and no attempt.
fn expected(ids: &[EventId], at: SystemTime) -> BTreeMap<[u8; 32], (SystemTime, i16)> {
    ids.iter().map(|id| (id.0, (at, 0))).collect()
}

/// Waits until a backend of this database other than the test's own waits on a lock: a door call that the open
/// transaction of the test holds. No sleep: each round is one query. Panics if `call` ends first.
async fn until_blocked<T: std::fmt::Debug>(
    db: &TempDb,
    call: &mut std::pin::Pin<&mut impl Future<Output = T>>,
) {
    loop {
        let waiting = async {
            // The statistics of the open transaction are a snapshot: clear it, so each round reads them again.
            let pg = db.postgres();
            pg.query_one("SELECT pg_stat_clear_snapshot()", &[])
                .await
                .unwrap();
            let n: i64 = pg
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid() \
                     AND wait_event_type = 'Lock'",
                    &[&db.name()],
                )
                .await
                .unwrap()
                .get(0);
            n > 0
        };
        tokio::select! {
            r = call.as_mut() => panic!("the door call ended before it waited: {r:?}"),
            blocked = waiting => if blocked { return },
        }
    }
}

// Property: one row per new (id, relay), with the time of the call and no attempt; an id named twice in a call, in
// two statements of one call, or again in a later call is one row, and a pair that has a row keeps its time and its
// attempts; the same id from another relay is its own row; the result counts the rows added.
// Source of truth: docs/spec/data.md#postgresql (`wanted`, its key (id, relay)) and the rows read here with SQL.
#[tokio::test]
async fn want_inserts_rows() {
    let db = TempDb::new().await;
    let store = db.store();
    let r = relays(&db, 2).await;
    let (a, b) = (r[0], r[1]);

    assert_eq!(store.want(a, t(DAY_START), &[]).await.unwrap(), 0);
    assert_eq!(rows(&db, a).await, expected(&[], t(DAY_START)));

    // Ids 1 and 2 named twice in one call.
    let first = [id(1), id(2), id(1), id(3), id(2)];
    assert_eq!(store.want(a, t(DAY_START), &first).await.unwrap(), 3);
    assert_eq!(rows(&db, a).await, expected(&ids(1..4), t(DAY_START)));

    // Id 1 failed one fetch: a later announcement keeps its time and its attempt.
    let failed = wanted::Key {
        id: id(1).0,
        relay: key(a),
    };
    assert_eq!(wanted::attempt(db.postgres(), &[failed]).await.unwrap(), []);
    assert_eq!(
        store
            .want(a, t(DAY_START + 60), &[id(1), id(3), id(4)])
            .await
            .unwrap(),
        1
    );
    let mut want = expected(&ids(1..4), t(DAY_START));
    want.insert(id(1).0, (t(DAY_START), 1));
    want.insert(id(4).0, (t(DAY_START + 60), 0));
    assert_eq!(rows(&db, a).await, want);

    // The same ids from relay b are rows of b; the rows of a stay.
    assert_eq!(
        store.want(b, t(DAY_START + 90), &ids(1..5)).await.unwrap(),
        4
    );
    assert_eq!(rows(&db, b).await, expected(&ids(1..5), t(DAY_START + 90)));
    assert_eq!(rows(&db, a).await, want);

    // A call of 25,000 ids, more than one statement, that names every id twice: the second half repeats the first, so
    // each id is again in another statement than its first copy.
    let many: Vec<EventId> = ids(100..12_600).into_iter().cycle().take(25_000).collect();
    assert_eq!(
        store.want(b, t(DAY_START + 120), &many).await.unwrap(),
        12_500
    );
    let mut want_b = expected(&ids(1..5), t(DAY_START + 90));
    want_b.extend(expected(&ids(100..12_600), t(DAY_START + 120)));
    assert_eq!(rows(&db, b).await, want_b);
}

// Property: an id of a relay that is not in the registry, or a relay id that is no PostgreSQL integer, is refused and
// writes no row, also of the other ids of the call.
// Source of truth: the reference `wanted.relay REFERENCES relay(id)` of docs/spec/data.md#postgresql.
#[tokio::test]
async fn want_refuses_a_relay_outside_the_registry() {
    let db = TempDb::new().await;
    let store = db.store();
    let a = relays(&db, 1).await[0];
    let unknown = RelayId(a.0 + 1);

    let e = store
        .want(unknown, t(DAY_START), &ids(0..3))
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    let e = store
        .want(RelayId(u32::MAX), t(DAY_START), &ids(0..3))
        .await
        .unwrap_err();
    assert!(matches!(e, Error::NoRelay { relay: u32::MAX }), "{e}");
    let n: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM wanted", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(n, 0);
}

// Property: the cap of 1,000,000 rows per relay drops no announced id: a call that takes a relay above it adds every
// new pair, and the count of the relay, the signal of its NIP-77 credit, shows it above the cap.
// Source of truth: docs/spec/collect.md#limits, "Ids without body": the cap acts as no NIP-77 credit, not as a cut.
#[tokio::test]
async fn want_above_the_relay_cap_keeps_every_id() {
    const CAP: u32 = 1_000_000;
    let db = TempDb::new().await;
    let a = relays(&db, 1).await[0];
    let all = ids(0..CAP + 1_000);
    assert_eq!(
        db.store().want(a, t(DAY_START), &all).await.unwrap(),
        u64::from(CAP + 1_000)
    );
    let (n, distinct): (i64, i64) = {
        let r = db
            .postgres()
            .query_one(
                "SELECT count(*), count(DISTINCT id) FROM wanted WHERE relay = $1",
                &[&key(a)],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1))
    };
    assert_eq!(
        (n, distinct),
        (i64::from(CAP + 1_000), i64::from(CAP + 1_000))
    );
    assert_eq!(
        wanted::count_relay(db.postgres(), key(a)).await.unwrap(),
        i64::from(CAP + 1_000)
    );
}

// Property: two sessions that name the same ids at once, on two connections, write each pair once: the later call
// waits for the earlier one, adds only the ids that it did not write, and the two results add up to the distinct
// ids. When the earlier one never commits (its process died), the later call writes them all: no id is lost.
// Source of truth: the key (id, relay) of docs/spec/data.md#postgresql, and the sets of ids named here.
#[tokio::test]
async fn want_races_on_the_same_ids() {
    let db = TempDb::new().await;
    let a = relays(&db, 1).await[0];
    let other = db.store_as("collect").await;

    for commit in [true, false] {
        let at = t(DAY_START);
        // Two calls: in one simple query, BEGIN would take the DELETE into the open transaction.
        let pg = db.postgres();
        pg.execute("DELETE FROM wanted", &[]).await.unwrap();
        pg.batch_execute("BEGIN").await.unwrap();
        // The first call is held in an open transaction: the state of a statement still in progress.
        assert_eq!(db.store().want(a, at, &ids(0..6)).await.unwrap(), 6);
        let second = ids(3..9);
        let mut call = pin!(other.want(a, at, &second));
        until_blocked(&db, &mut call).await;
        let end = if commit { "COMMIT" } else { "ROLLBACK" };
        db.postgres().batch_execute(end).await.unwrap();
        let added = call.await.unwrap();
        if commit {
            assert_eq!(added, 3);
            assert_eq!(rows(&db, a).await, expected(&ids(0..9), at));
        } else {
            assert_eq!(added, 6);
            assert_eq!(rows(&db, a).await, expected(&second, at));
        }
    }
}

// Property: collect killed during a call, or after it and before the rows are used, loses no announced id and
// writes none twice: after a restart the same call again adds exactly the ids that are not rows yet, and the rows
// that were written keep their time and attempts.
// Source of truth: the rule of docs/spec/collect.md#nip77 "the pending sighting, on disk, so a crash does not lose
// the announcement", and the ids named here.
#[tokio::test]
async fn want_survives_a_kill() {
    let db = TempDb::new().await;
    let a = relays(&db, 1).await[0];
    let all = ids(0..25_000);

    // A kill during the call: an open transaction of the test holds the last id, so the call waits on its last
    // statement, and its backend is ended there, as a killed process ends its connection.
    let held = id(24_999);
    db.postgres().batch_execute("BEGIN").await.unwrap();
    db.postgres()
        .execute(
            "INSERT INTO wanted (id, relay, at) VALUES ($1, $2, $3)",
            &[&&held.0[..], &key(a), &t(DAY_START)],
        )
        .await
        .unwrap();
    {
        let killed = db.store_as("collect").await;
        let mut call = pin!(killed.want(a, t(DAY_START), &all));
        until_blocked(&db, &mut call).await;
        let ended: i64 = db
            .postgres()
            .query_one(
                "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE datname = $1 \
                 AND pid <> pg_backend_pid() AND wait_event_type = 'Lock'",
                &[&db.name()],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(ended, 1);
        assert!(call.await.is_err());
    }
    db.postgres().batch_execute("ROLLBACK").await.unwrap();
    // The statements before the one of the held id are kept: a call of 25,000 ids has more than one.
    let before = rows(&db, a).await;
    assert!(!before.is_empty() && before.len() < all.len());
    let full = expected(&all, t(DAY_START));
    assert!(before.iter().all(|(id, row)| full.get(id) == Some(row)));

    // The restart: the same announcement adds the rest, and an attempt counted before it stays.
    let failed = wanted::Key {
        id: *before.keys().next().unwrap(),
        relay: key(a),
    };
    assert_eq!(wanted::attempt(db.postgres(), &[failed]).await.unwrap(), []);
    let restarted = db.store_as("collect").await;
    let added = restarted.want(a, t(DAY_START + 60), &all).await.unwrap();
    assert_eq!(added, u64::try_from(all.len() - before.len()).unwrap());
    let mut want = expected(&all, t(DAY_START + 60));
    for (n, id) in before.keys().enumerate() {
        want.insert(*id, (t(DAY_START), i16::from(n == 0)));
    }
    assert_eq!(rows(&db, a).await, want);

    // A kill after the call, before any row is used: the next process finds every row and adds none.
    drop(restarted);
    let next: Store = db.store_as("collect").await;
    assert_eq!(next.want(a, t(DAY_START + 120), &all).await.unwrap(), 0);
    assert_eq!(rows(&db, a).await, want);
}

// Property: the door works for the store of collect, opened as its ClickHouse user `collect`; PostgreSQL has one role,
// so the engine refuses the door only by a refusal of the table, and then no row of the call is written.
// Source of truth: docs/spec/code.md#isolation (the one PostgreSQL role) and the rows read here with SQL.
#[tokio::test]
async fn want_as_collect_and_refused() {
    let db = TempDb::new().await;
    let a = relays(&db, 1).await[0];
    let collect = db.store_as("collect").await;
    assert_eq!(collect.want(a, t(DAY_START), &ids(0..3)).await.unwrap(), 3);
    assert_eq!(rows(&db, a).await, expected(&ids(0..3), t(DAY_START)));

    db.refuse_insert_postgres("wanted").await;
    let e = collect.want(a, t(DAY_START), &ids(3..6)).await.unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    assert_eq!(rows(&db, a).await, expected(&ids(0..3), t(DAY_START)));
    db.allow_insert_postgres("wanted").await;
    assert_eq!(collect.want(a, t(DAY_START), &ids(0..6)).await.unwrap(), 3);
}

/// A connection of its own to the PostgreSQL database of `db`: another process.
async fn connect(db: &TempDb) -> tokio_postgres::Client {
    let pg = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    let url = format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name());
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

// Property: one call gives every relay of the registry, in id order, with its id, its URL as stored, byte for byte,
// its network and its state: a relay in each state, the `import` placeholder with no host, and a URL that the URL
// rules refuse; a row with an id below 0, which no relay id can name, is left out. A read while relays enter gives
// rows as stored. Source of truth: the rows written here with SQL (docs/spec/data.md#postgresql, `relay`).
#[tokio::test]
async fn registry_gives_every_relay() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    pg.execute(
        "INSERT INTO host (name, network) VALUES ('relay.example.com', 'clearnet')",
        &[],
    )
    .await
    .unwrap();
    let odd = format!(
        "wss://Relay.Example.com:443/{} ünï\tcode?x=1#y",
        "a".repeat(4_000)
    );
    let cases: [(&str, String, &str, &str); 6] = [
        (
            "relay.example.com",
            "wss://relay.example.com/a".into(),
            "clearnet",
            "active",
        ),
        (
            "relay.example.com",
            "wss://relay.example.com/d".into(),
            "clearnet",
            "dormant",
        ),
        (
            "relay.example.com",
            "wss://relay.example.com/b".into(),
            "clearnet",
            "blocked",
        ),
        (
            "relay.example.com",
            "wss://relay.example.com/l".into(),
            "clearnet",
            "alias",
        ),
        ("relay.example.com", odd, "tor", "active"),
        ("", "import:folder-7".into(), "import", "active"),
    ];
    let mut want = Vec::new();
    for (host, url, network, state) in &cases {
        let id: i32 = pg
            .query_one(
                "INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, \
                   discovered_source) \
                 VALUES ($1, 1, (SELECT id FROM host WHERE name = $2), $3, $4, now(), now(), 'operator') \
                 RETURNING id",
                &[url, host, network, state],
            )
            .await
            .unwrap()
            .get(0);
        want.push((u32::try_from(id).unwrap(), url.clone(), *network, *state));
    }
    pg.execute(
        "INSERT INTO relay (id, url, norm_version, network, state, state_at, discovered_at, discovered_source) \
         OVERRIDING SYSTEM VALUE VALUES (-7, 'wss://negative.example.com', 1, 'clearnet', 'active', now(), now(), \
         'operator')",
        &[],
    )
    .await
    .unwrap();
    let collect = db.store_as("collect").await;
    let got: Vec<(u32, String, &str, &str)> = collect
        .relays()
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.id.0, r.url, r.network.as_str(), r.state.as_str()))
        .collect();
    assert_eq!(got, want);

    // Relays enter through another store while the registry is read: each read gives the rows as stored, in order.
    let adder = db.store_as("collect").await;
    let add = async {
        for i in 0..30 {
            let url = canonical(&format!("wss://race{i}.example.com")).unwrap();
            adder.relay_id(&url, "operator").await.unwrap();
        }
    };
    let read = async {
        let mut reads = Vec::new();
        for _ in 0..30 {
            reads.push(collect.relays().await.unwrap());
        }
        reads
    };
    let ((), reads) = tokio::join!(add, read);
    let last = collect.relays().await.unwrap();
    assert_eq!(last.len(), want.len() + 30);
    for read in reads {
        assert!(read.windows(2).all(|w| w[0].id < w[1].id));
        assert!(read.iter().all(|r| last.contains(r)));
    }
}

/// The `relay_status` row of `relay` as JSON, by SQL: every column.
async fn status_row(db: &TempDb, relay: RelayId) -> serde_json::Map<String, serde_json::Value> {
    let text: String = db
        .postgres()
        .query_one(
            "SELECT to_jsonb(s)::text FROM relay_status s WHERE relay = $1",
            &[&key(relay)],
        )
        .await
        .unwrap()
        .get(0);
    match serde_json::from_str(&text).unwrap() {
        serde_json::Value::Object(m) => m,
        other => panic!("{other}"),
    }
}

/// The probe columns and the depth limit of `relay`, by SQL.
type ProbeColumns = (
    Option<String>,
    Option<SystemTime>,
    Option<i32>,
    Option<bool>,
    Option<bool>,
    Option<i64>,
);

async fn probed(db: &TempDb, relay: RelayId) -> ProbeColumns {
    let row = db
        .postgres()
        .query_one(
            "SELECT class, probed_at, page, auth_required, broad_filters_refused, depth_limit \
             FROM relay_status WHERE relay = $1",
            &[&key(relay)],
        )
        .await
        .unwrap();
    (
        row.get(0),
        row.get(1),
        row.get(2),
        row.get(3),
        row.get(4),
        row.get(5),
    )
}

const PROBE_COLUMNS: [&str; 6] = [
    "class",
    "probed_at",
    "page",
    "auth_required",
    "broad_filters_refused",
    "depth_limit",
];

fn without_probe(
    mut row: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    for c in PROBE_COLUMNS {
        assert!(row.remove(c).is_some(), "{c}");
    }
    row
}

// Property: one call reads the probe fields and the depth limit of given relays as stored, also extreme values, and
// leaves out a relay with no row; one call writes the fields of one relay, clears its depth limit and keeps every
// other column (the whole row by SQL before and after), also while another connection counts on the same row; a
// relay with no row gets the row of `Tick::new` with them. Source of truth: the rows by SQL, and `Tick::new` with the
// meaning of docs/spec/collect.md#class ("A new probe clears the depth limit").
#[tokio::test]
async fn probe_fields_read_and_write() {
    use bigbrotr_core::Class;
    use bigbrotr_store::pg::Probe;
    use bigbrotr_store::pg::rows::relay_status::{self, Tick};

    let db = TempDb::new().await;
    let r = relays(&db, 3).await;
    let (full, none) = (r[0], r[2]);
    // Every column set, the probe fields at the ends of their types.
    db.postgres()
        .execute(
            "INSERT INTO relay_status (relay, at, socket, class, probed_at, page, depth_limit, auth_required, \
               refused_until, refused_wait, refused_since, outcome, outcome_reason, outcome_at, failed_run, \
               hour_start, conns_hour, day, conns_day, requests_day, refusals_day, refused_after_success, \
               spot_checks_day, broad_filters_refused, attempts, next_attempt, last_error, live_rate, live_event_at, \
               bucket, read_pause_ms, credit_bytes, served_today, cold_bytes, pinned, wanted, invalid, \
               silence_closes, sole_source) \
             VALUES ($1, '2026-12-01 00:00:00+00', 'connected', 'live', '1900-01-01 00:00:00+00', -2147483648, \
               9223372036854775807, true, '2026-12-02 00:00:00+00', 60, '2026-12-01 00:00:00+00', 'refused', \
               'rate-limited: slow down', '2026-12-01 00:00:01+00', 7, '2026-12-01 00:00:00+00', 5, \
               '2026-12-01', 9, 11, '{\"429\": 2}', 1, '{\"absence\": {\"pass\": 3}}', false, 4, \
               '2026-12-03 00:00:00+00', 'boom', 1.5, '2026-12-01 00:00:02+00', 0.25, 12, 13, 14, 15, 16, 17, \
               '{\"sig\": 1}', 18, 0.5)",
            &[&key(full)],
        )
        .await
        .unwrap();
    let collect = db.store_as("collect").await;
    let read = collect.probes(&[full, r[1], none]).await.unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].relay, full);
    assert_eq!(
        read[0].probe,
        Probe {
            class: Some(Class::Live),
            probed_at: Some(UNIX_EPOCH - Duration::from_secs(2_208_988_800)),
            page: Some(i32::MIN),
            auth_required: Some(true),
            broad_filters_refused: Some(false),
        }
    );
    assert_eq!(read[0].depth_limit, Some(i64::MAX));

    let probe = Probe {
        class: Some(Class::Nip77),
        probed_at: Some(t(DAY_START + 1)),
        page: Some(300),
        auth_required: Some(false),
        broad_filters_refused: Some(true),
    };
    let before = without_probe(status_row(&db, full).await);
    collect
        .write_probe(full, t(DAY_START + 2), &probe)
        .await
        .unwrap();
    assert_eq!(without_probe(status_row(&db, full).await), before);
    let written = (
        Some("nip77".to_owned()),
        probe.probed_at,
        Some(300),
        Some(false),
        Some(true),
        None,
    );
    assert_eq!(probed(&db, full).await, written);

    // Another connection counts connections on the same row while the probe is written again: no count is lost and
    // the probe fields are the written ones. The counts start again: their day is before the day of the counts.
    let other = connect(&db).await;
    let count = async {
        for _ in 0..50 {
            relay_status::count_connection(&other, key(full), t(DAY_START))
                .await
                .unwrap();
        }
    };
    let write = async {
        for _ in 0..20 {
            collect
                .write_probe(full, t(DAY_START + 2), &probe)
                .await
                .unwrap();
        }
    };
    tokio::join!(count, write);
    assert_eq!(probed(&db, full).await, written);
    let after = status_row(&db, full).await;
    assert_eq!(
        (&after["conns_hour"], &after["conns_day"]),
        (&serde_json::json!(50), &serde_json::json!(50))
    );
    let read = collect.probes(&[full]).await.unwrap();
    assert_eq!(
        (read[0].probe.clone(), read[0].depth_limit),
        (probe.clone(), None)
    );

    // A relay with no row gets the row of `Tick::new` with the probe fields, at the time of the write.
    collect
        .write_probe(none, t(DAY_START + 3), &probe)
        .await
        .unwrap();
    let row = relay_status::read(db.postgres(), key(none))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.at, t(DAY_START + 3));
    assert_eq!(
        row.tick,
        Tick {
            class: Some(relay_status::Class::Nip77),
            probed_at: probe.probed_at,
            page: Some(300),
            auth_required: Some(false),
            broad_filters_refused: Some(true),
            ..Tick::new(key(none))
        }
    );
    let fresh = status_row(&db, none).await;
    for c in [
        "refused_until",
        "refused_wait",
        "hour_start",
        "day",
        "refusals_day",
    ] {
        assert_eq!(fresh[c], serde_json::Value::Null, "{c}");
    }
    for c in [
        "conns_hour",
        "conns_day",
        "requests_day",
        "refused_after_success",
    ] {
        assert_eq!(fresh[c], serde_json::json!(0), "{c}");
    }

    // A probe that knows nothing writes NULLs; a relay outside the registry or above the ids of PostgreSQL is refused.
    let unknown = Probe {
        class: None,
        probed_at: None,
        page: None,
        auth_required: None,
        broad_filters_refused: None,
    };
    collect
        .write_probe(none, t(DAY_START + 4), &unknown)
        .await
        .unwrap();
    assert_eq!(collect.probes(&[none]).await.unwrap()[0].probe, unknown);
    let e = collect
        .write_probe(RelayId(none.0 + 100), t(DAY_START), &probe)
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    let e = collect.probes(&[RelayId(u32::MAX)]).await.unwrap_err();
    assert!(matches!(e, Error::NoRelay { relay: u32::MAX }), "{e}");
}

/// The attempts of each `wanted` row of `id`, by relay, by SQL.
async fn attempts(db: &TempDb, id: EventId) -> BTreeMap<i32, i16> {
    db.postgres()
        .query(
            "SELECT relay, attempts FROM wanted WHERE id = $1",
            &[&&id.0[..]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

// Property: the rows of a relay as stored; the announcers of given ids, in (id, relay) order; one failed fetch counts
// on every key of the id, and at the third every key of the id leaves, also one that a relay added after the first
// failure, and the id is returned once. A row left with an odd value (attempts at the end of `smallint`, an id of 31
// or 33 bytes that starts as a wanted id) breaks no call but the read of the rows of its relay, which fails, and never
// leaves with a wanted id. Source of truth: the rows
// by SQL and docs/spec/collect.md#nip77 ("The third failure is a fact of the id ... it deletes every wanted row of the
// id").
#[tokio::test]
async fn wanted_doors() {
    let db = TempDb::new().await;
    let r = relays(&db, 3).await;
    let (a, b, c) = (r[0], r[1], r[2]);
    let collect = db.store_as("collect").await;
    collect.want(a, t(DAY_START), &ids(1..4)).await.unwrap();
    collect.want(b, t(DAY_START + 1), &ids(2..4)).await.unwrap();
    for len in [31, 33] {
        let mut odd = vec![0u8; len];
        odd[..31].copy_from_slice(&id(2).0[..31]);
        db.postgres()
            .execute(
                "INSERT INTO wanted (id, relay, at, attempts) VALUES ($1, $2, $3, 2)",
                &[&odd, &key(a), &t(DAY_START)],
            )
            .await
            .unwrap();
    }

    let rows_b: Vec<([u8; 32], SystemTime, i16)> = collect
        .wanted(b)
        .await
        .unwrap()
        .into_iter()
        .map(|w| (w.key.id, w.at, w.attempts))
        .collect();
    assert_eq!(
        rows_b,
        [
            (id(2).0, t(DAY_START + 1), 0),
            (id(3).0, t(DAY_START + 1), 0)
        ]
    );
    // The relay with the odd rows: its read fails loudly, and names no id it does not hold.
    let e = collect.wanted(a).await.unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    assert_eq!(
        collect
            .announcers(&[id(3), id(2), id(9), id(2)])
            .await
            .unwrap(),
        [(id(2), a), (id(2), b), (id(3), a), (id(3), b)]
    );

    assert_eq!(collect.fetch_failed(&[id(2)]).await.unwrap(), []);
    assert_eq!(
        attempts(&db, id(2)).await,
        BTreeMap::from([(key(a), 1), (key(b), 1)])
    );
    // A relay announces the id after its first failure.
    collect.want(c, t(DAY_START + 2), &[id(2)]).await.unwrap();
    assert_eq!(collect.fetch_failed(&[id(2), id(9)]).await.unwrap(), []);
    assert_eq!(
        attempts(&db, id(2)).await,
        BTreeMap::from([(key(a), 2), (key(b), 2), (key(c), 1)])
    );
    assert_eq!(
        collect.fetch_failed(&[id(2), id(2)]).await.unwrap(),
        [id(2)]
    );
    assert_eq!(attempts(&db, id(2)).await, BTreeMap::new());
    assert_eq!(collect.announcers(&[id(2)]).await.unwrap(), []);
    // The odd rows stay; id 3 counted nothing.
    let odd: i64 = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM wanted WHERE length(id) <> 32 AND attempts = 2",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(odd, 2);
    assert_eq!(
        attempts(&db, id(3)).await,
        BTreeMap::from([(key(a), 0), (key(b), 0)])
    );

    // Attempts at both ends of `smallint`, written by hand: the row at the top leaves with every key of its id.
    collect.want(a, t(DAY_START), &[id(7)]).await.unwrap();
    collect.want(b, t(DAY_START), &[id(7)]).await.unwrap();
    db.postgres()
        .execute(
            "UPDATE wanted SET attempts = CASE WHEN relay = $2 THEN 32767 ELSE -32768 END WHERE id = $1",
            &[&&id(7).0[..], &key(a)],
        )
        .await
        .unwrap();
    assert_eq!(collect.fetch_failed(&[id(7)]).await.unwrap(), [id(7)]);
    assert_eq!(attempts(&db, id(7)).await, BTreeMap::new());
    assert_eq!(collect.fetch_failed(&[]).await.unwrap(), []);
}

/// Waits until `n` backends of this database other than the test's own wait on a lock, polling both calls so that
/// neither can end first unseen. No sleep: each round is one query.
async fn until_waiting<A: std::fmt::Debug, B: std::fmt::Debug>(
    db: &TempDb,
    n: i64,
    one: &mut std::pin::Pin<&mut impl Future<Output = A>>,
    two: &mut std::pin::Pin<&mut impl Future<Output = B>>,
) {
    loop {
        let waiting = async {
            let pg = db.postgres();
            pg.query_one("SELECT pg_stat_clear_snapshot()", &[])
                .await
                .unwrap();
            pg.query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid() \
                 AND wait_event_type = 'Lock'",
                &[&db.name()],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
        };
        tokio::select! {
            r = one.as_mut() => panic!("a call ended before it waited: {r:?}"),
            r = two.as_mut() => panic!("a call ended before it waited: {r:?}"),
            w = waiting => if w >= n { return },
        }
    }
}

// Property: two processes that count a failed fetch of the same id at once count 2: two calls that wait on the same
// rows, from 0 attempts, leave 2; from 1, the second call counts the third failure, so the id leaves and exactly one
// call returns it. A call dropped while it waits counts nothing, and the next call of the same store counts once.
// Source of truth: the rows by SQL, and the count of calls made here.
#[tokio::test]
async fn fetch_failed_races_and_cancel() {
    let db = TempDb::new().await;
    let a = relays(&db, 1).await[0];
    let (one, two) = (db.store_as("collect").await, db.store_as("collect").await);
    assert_eq!(one.want(a, t(DAY_START), &ids(1..4)).await.unwrap(), 3);
    db.postgres()
        .execute(
            "UPDATE wanted SET attempts = 1 WHERE id = $1",
            &[&&id(2).0[..]],
        )
        .await
        .unwrap();

    for (n, before) in [(1, 0), (2, 1)] {
        // The test holds the row, so both calls wait on it and then run one after the other on what the first left.
        let pg = db.postgres();
        pg.batch_execute("BEGIN").await.unwrap();
        pg.execute(
            "SELECT 1 FROM wanted WHERE id = $1 FOR UPDATE",
            &[&&id(n).0[..]],
        )
        .await
        .unwrap();
        let first = [id(n)];
        let mut x = pin!(one.fetch_failed(&first));
        let mut y = pin!(two.fetch_failed(&first));
        until_waiting(&db, 2, &mut x, &mut y).await;
        pg.batch_execute("COMMIT").await.unwrap();
        let (x, y) = tokio::join!(x, y);
        let mut gone = x.unwrap();
        gone.extend(y.unwrap());
        if before == 0 {
            assert_eq!(gone, []);
            assert_eq!(attempts(&db, id(n)).await, BTreeMap::from([(key(a), 2)]));
        } else {
            assert_eq!(gone, [id(n)]);
            assert_eq!(attempts(&db, id(n)).await, BTreeMap::new());
        }
    }

    // A cancel while the call waits on the row: the transaction ends with its connection.
    let pg = db.postgres();
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "SELECT 1 FROM wanted WHERE id = $1 FOR UPDATE",
        &[&&id(3).0[..]],
    )
    .await
    .unwrap();
    {
        let third = [id(3)];
        let mut call = pin!(one.fetch_failed(&third));
        until_blocked(&db, &mut call).await;
    }
    pg.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(one.fetch_failed(&[id(3)]).await.unwrap(), []);
    assert_eq!(attempts(&db, id(3)).await, BTreeMap::from([(key(a), 1)]));
}

// Property: whether a collect holds the collect lock of this database: false with none, also while a collect holds
// the lock of another database and while another key is held; true while another connection holds it; false after
// that connection ends. Source of truth: the holder taken and dropped here, and a blocking `pg_advisory_lock` of the
// test's own connection, which returns only once the lock is free.
#[tokio::test]
async fn collect_locked_follows_the_holder() {
    const KEY: i64 = 0x6262636f6c6c6563;
    let db = TempDb::new().await;
    let elsewhere = TempDb::new().await;
    let reader = db.store_as("collect").await;
    assert!(!reader.collect_locked().await.unwrap());

    let _other_db = elsewhere.store().collect_lock().await.unwrap();
    db.postgres()
        .execute("SELECT pg_advisory_lock($1)", &[&(KEY + 1)])
        .await
        .unwrap();
    assert!(!reader.collect_locked().await.unwrap());

    let lock = db.store().collect_lock().await.unwrap();
    assert!(reader.collect_locked().await.unwrap());
    drop(lock);
    db.postgres()
        .execute("SELECT pg_advisory_lock($1)", &[&KEY])
        .await
        .unwrap();
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&KEY])
        .await
        .unwrap();
    assert!(!reader.collect_locked().await.unwrap());
}
