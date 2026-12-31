//! The coordination doors of `Store` that collect uses without an engine client (docs/spec/data.md#postgresql). The
//! checks read the rows with SQL written here, never with the row functions behind the doors.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::pin::pin;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::asks::Asks;
use bigbrotr_core::permit::Pool;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{EventId, RelayId, unix_ms};
use bigbrotr_store::coordination::{Coordination, RelayLookup};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{self as gov, ChainTimes, Governor, Limits};
use bigbrotr_store::metrics::{LaneLabel, StoreMetrics};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::pg::rows::refetch;
use bigbrotr_store::pg::rows::relay_status::Tick;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State as RoleState};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::transfer::Received;
use bigbrotr_store::writer::Lane;
use bigbrotr_store::{Error, Store};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

/// 2026-12-09 00:00:00 UTC.
const DAY_START: u64 = 1_796_774_400;

fn t(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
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

/// Every row of `refetch`, by SQL of this test: the job, the first byte of the id and the relays.
async fn refetch_of(db: &TempDb) -> Vec<(i64, u8, Vec<i32>)> {
    let sql = "SELECT job, get_byte(id, 0), relays FROM refetch ORDER BY job, id";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter()
        .map(|r| {
            let first: i32 = r.get(1);
            (r.get(0), u8::try_from(first).unwrap(), r.get(2))
        })
        .collect()
}

/// The row of the id `n` with `relays`.
fn asks(n: u8, relays: &[i32]) -> refetch::Row {
    refetch::Row {
        id: [n; 32],
        relays: relays.to_vec(),
    }
}

/// Waits until a backend of this database other than the test's own waits on a lock, a door call that the open
/// transaction of the test holds, and returns its pid. No sleep: each round is one query. Panics if `call` ends first.
/// A test that ends the backend takes this pid and does not look again: PostgreSQL shows no wait for an instant each
/// time a signal wakes the backend, and the drop of any database of the server sends one.
async fn until_blocked<T: std::fmt::Debug>(
    db: &TempDb,
    call: &mut std::pin::Pin<&mut impl Future<Output = T>>,
) -> i32 {
    loop {
        let waiting = async {
            // The statistics of the open transaction are a snapshot: clear it, so each round reads them again.
            let pg = db.postgres();
            pg.query_one("SELECT pg_stat_clear_snapshot()", &[])
                .await
                .unwrap();
            pg.query(
                "SELECT pid FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid() \
                 AND wait_event_type = 'Lock'",
                &[&db.name()],
            )
            .await
            .unwrap()
            .first()
            .map(|r| r.get(0))
        };
        tokio::select! {
            r = call.as_mut() => panic!("the door call ended before it waited: {r:?}"),
            blocked = waiting => if let Some(pid) = blocked { return pid },
        }
    }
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
    let db = TempDb::postgres_only().await;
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

/// `SELECT id, host FROM relay`: each relay id with the host of its row, `None` for NULL.
async fn hosts_by_sql(db: &TempDb) -> BTreeMap<i32, Option<i32>> {
    db.postgres()
        .query("SELECT id, host FROM relay", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// The id of the host row named `name`, by SQL.
async fn host_named(db: &TempDb, name: &str) -> i32 {
    db.postgres()
        .query_one("SELECT id FROM host WHERE name = $1", &[&name])
        .await
        .unwrap()
        .get(0)
}

/// Each relay of one registry read with its host.
async fn read_hosts(store: &Store) -> BTreeMap<i32, u32> {
    store
        .relays()
        .await
        .unwrap()
        .iter()
        .map(|r| (key(r.id), r.host))
        .collect()
}

// Property: the host of a relay as collect reads it, at its start (`relay_host`, `relay_id`) and in each registry read
// (`relays`), is the host of the relay's row: two relays on one host give the id of that host, a relay on another host
// the id of its own, and the `import` pseudo relay, which has no host, gives 0. A second call for a listed URL gives the
// same pair, and `relay_id` its relay.
// Source of truth: `SELECT id, host FROM relay` and `SELECT id FROM host WHERE name = ...`, written here
// (docs/spec/data.md#postgresql: `relay.host` references `host(id)` and is NULL for import pseudo relays).
#[tokio::test]
async fn relay_host_equals_sql() {
    let db = TempDb::postgres_only().await;
    let collect = db.store_as("collect").await;
    let import: i32 = db
        .postgres()
        .query_one(
            "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
             VALUES ('import:folder-7', 1, 'import', 'active', now(), now(), 'import:folder-7') RETURNING id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let mut listed = Vec::new();
    for url in [
        "wss://one.example.com",
        "wss://one.example.com/inbox",
        "wss://two.example.org",
    ] {
        let url = canonical(url).unwrap();
        let first = collect.relay_host(&url, "operator").await.unwrap();
        assert_eq!(collect.relay_host(&url, "operator").await.unwrap(), first);
        assert_eq!(collect.relay_id(&url, "operator").await.unwrap(), first.0);
        listed.push((key(first.0), i32::try_from(first.1).unwrap()));
    }
    let one = host_named(&db, "one.example.com").await;
    let two = host_named(&db, "two.example.org").await;
    assert_ne!(one, two);
    assert_eq!(
        listed.iter().map(|&(_, host)| host).collect::<Vec<_>>(),
        [one, one, two]
    );
    let sql = hosts_by_sql(&db).await;
    assert_eq!(sql.len(), 4);
    assert_eq!(sql[&import], None);
    for &(relay, host) in &listed {
        assert_eq!(sql[&relay], Some(host));
    }
    let read = read_hosts(&collect).await;
    let want: BTreeMap<i32, u32> = listed
        .iter()
        .map(|&(relay, host)| (relay, u32::try_from(host).unwrap()))
        .chain([(import, 0)])
        .collect();
    assert_eq!(read, want);
}

// Property: a relay row that is there keeps its host, and each call reads the host of the row at that call. A listed
// URL whose row has no host (`reconcile` writes such a row from a copy with no host) gives 0 and stays one row with no
// host, and the call inserts no host row; once its host is set, and again after the row moves to another host, the next
// `relay_host` and the next `relays` give the new id. A host id below 0 gives 0: no `hosts` copy can name it, and the
// writer copies the relay with host 0. Source of truth: the rows written and changed here with SQL.
#[tokio::test]
async fn relay_host_reads_the_row_at_each_call() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let collect = db.store_as("collect").await;
    let late = canonical("wss://late.example.com").unwrap();
    let relay: i32 = pg
        .query_one(
            "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
             VALUES ($1, 1, 'clearnet', 'active', now(), now(), 'seed') RETURNING id",
            &[&late.as_str()],
        )
        .await
        .unwrap()
        .get(0);
    let at_call = |host: u32| (RelayId(u32::try_from(relay).unwrap()), host);
    assert_eq!(
        collect.relay_host(&late, "operator").await.unwrap(),
        at_call(0)
    );
    assert_eq!(hosts_by_sql(&db).await, BTreeMap::from([(relay, None)]));
    assert_eq!(read_hosts(&collect).await, BTreeMap::from([(relay, 0)]));

    // A URL that has a relay gets no write: no host row either (docs/spec/census.md#registry-writes, one row per URL
    // and a writer that finds the relay writes nothing).
    let hosts: i64 = pg
        .query_one("SELECT count(*) FROM host", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(hosts, 0);
    pg.execute(
        "INSERT INTO host (name, network) VALUES ('late.example.com', 'clearnet'), ('moved.example.net', 'clearnet')",
        &[],
    )
    .await
    .unwrap();
    let own = host_named(&db, "late.example.com").await;
    let moved = host_named(&db, "moved.example.net").await;
    for host in [own, moved] {
        pg.execute("UPDATE relay SET host = $1 WHERE id = $2", &[&host, &relay])
            .await
            .unwrap();
        let host = u32::try_from(host).unwrap();
        assert_eq!(
            collect.relay_host(&late, "operator").await.unwrap(),
            at_call(host)
        );
        assert_eq!(read_hosts(&collect).await, BTreeMap::from([(relay, host)]));
    }

    let below = canonical("wss://below.example.com").unwrap();
    let low: i32 = pg
        .query_one(
            "WITH h AS (INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE \
                        VALUES (-5, 'below.example.com', 'clearnet') RETURNING id) \
             INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
             SELECT $1, 1, h.id, 'clearnet', 'active', now(), now(), 'seed' FROM h RETURNING id",
            &[&below.as_str()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(hosts_by_sql(&db).await[&low], Some(-5));
    assert_eq!(
        collect.relay_host(&below, "operator").await.unwrap(),
        (RelayId(u32::try_from(low).unwrap()), 0)
    );
    assert_eq!(read_hosts(&collect).await[&low], 0);
}

// Property: a listed URL that another session inserts at the same time, and commits while the call waits on it, gives
// the id and the host of that session's row, and the registry keeps that one row: the insert of the call does nothing,
// and its read sees a row that was committed after its statement began. When that session rolls back, the call
// inserts the row itself. Source of truth: the row that the open transaction of the test wrote, read with SQL.
#[tokio::test]
async fn relay_host_races_an_insert_of_the_same_url() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let collect = db.store_as("collect").await;
    // The host row is committed first: the call waits on the relay row alone.
    pg.execute(
        "INSERT INTO host (name, network) VALUES ('race.example.com', 'clearnet')",
        &[],
    )
    .await
    .unwrap();
    let host = host_named(&db, "race.example.com").await;
    for commit in [true, false] {
        let url = canonical(&format!("wss://race.example.com/{commit}")).unwrap();
        pg.batch_execute("BEGIN").await.unwrap();
        let other: i32 = pg
            .query_one(
                "INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, \
                   discovered_source) \
                 VALUES ($1, 1, $2, 'clearnet', 'active', now(), now(), 'seed') RETURNING id",
                &[&url.as_str(), &host],
            )
            .await
            .unwrap()
            .get(0);
        let mut call = pin!(collect.relay_host(&url, "operator"));
        until_blocked(&db, &mut call).await;
        let end = if commit { "COMMIT" } else { "ROLLBACK" };
        pg.batch_execute(end).await.unwrap();
        let got = call.await.unwrap();
        let rows = pg
            .query(
                "SELECT id, host, discovered_source FROM relay WHERE url = $1",
                &[&url.as_str()],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        let (id, row_host, source): (i32, Option<i32>, String) =
            (rows[0].get(0), rows[0].get(1), rows[0].get(2));
        assert_eq!(row_host, Some(host));
        assert_eq!(
            got,
            (
                RelayId(u32::try_from(id).unwrap()),
                u32::try_from(host).unwrap()
            )
        );
        if commit {
            assert_eq!((id, source.as_str()), (other, "seed"));
        } else {
            assert_ne!(id, other);
            assert_eq!(source, "operator");
        }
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
    Option<String>,
    Option<SystemTime>,
);

async fn probed(db: &TempDb, relay: RelayId) -> ProbeColumns {
    let row = db
        .postgres()
        .query_one(
            "SELECT class, probed_at, page, auth_required, broad_filters_refused, depth_limit, \
               history_filter, probe_again_at \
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
        row.get(6),
        row.get(7),
    )
}

const PROBE_COLUMNS: [&str; 8] = [
    "class",
    "probed_at",
    "page",
    "auth_required",
    "broad_filters_refused",
    "depth_limit",
    "history_filter",
    "probe_again_at",
];

fn without_probe(
    mut row: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    for c in PROBE_COLUMNS {
        assert!(row.remove(c).is_some(), "{c}");
    }
    row
}

// Property: one call reads the probe fields, the page and the depth limit of given relays as stored, also extreme
// values, with the wait of a socket on the failure ladder, and leaves out a relay with no row; one call writes the
// fields of one relay, clears its page and its depth limit and keeps every other column (the whole row by SQL before
// and after), also while another connection counts on the same row; a relay with no row gets the row of `Tick::new`
// with them. Source of truth: the rows by SQL, and `Tick::new` with the meaning of docs/spec/collect.md#class ("A new
// probe clears the depth limit") and #page.
#[tokio::test]
async fn probe_fields_read_and_write() {
    use bigbrotr_core::Class;
    use bigbrotr_store::pg::rows::relay_status::{self, ReqFilter, Tick};
    use bigbrotr_store::pg::{Backoff, Probe};

    let db = TempDb::postgres_only().await;
    let r = relays(&db, 3).await;
    let (full, none) = (r[0], r[2]);
    // Every column set, the probe fields at the ends of their types.
    db.postgres()
        .execute(
            "INSERT INTO relay_status (relay, at, socket, class, probed_at, page, depth_limit, auth_required, \
               refused_until, refused_wait, refused_daily, refused_since, outcome, outcome_reason, outcome_at, failed_run, \
               conns_full, day, conns_day, requests_day, refusals_day, \
               spot_checks_day, broad_filters_refused, attempts, next_attempt, last_error, live_rate, live_event_at, \
               bucket, read_pause_ms, credit_bytes, served_today, cold_bytes, pinned, wanted, invalid, \
               silence_closes, seen_on_no_other, history_filter) \
             VALUES ($1, '2026-12-01 00:00:00+00', 'connected', 'live', '1900-01-01 00:00:00+00', 300, \
               9223372036854775807, true, '2026-12-02 00:00:00+00', 60, true, '2026-12-01 00:00:00+00', 'refused', \
               'rate-limited: slow down', '2026-12-01 00:00:01+00', 7, '2026-12-01 00:25:00+00', \
               '2026-12-01', 9, 11, '{\"429\": 2}', '{\"absence\": {\"pass\": 3}}', false, 4, \
               '2026-12-03 00:00:00+00', 'boom', 1.5, '2026-12-01 00:00:02+00', 0.25, 12, 13, 14, 15, 16, 17, \
               '{\"sig\": 1}', 18, 0.5, 'public')",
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
            auth_required: Some(true),
            broad_filters_refused: Some(false),
            again_at: None,
            history_filter: Some(ReqFilter::Public),
        }
    );
    // A row with counts of a ladder that waits no more.
    assert_eq!(read[0].backoff, None);
    assert_eq!(
        (read[0].page, read[0].depth_limit),
        (Some(300), Some(i64::MAX))
    );

    let probe = Probe {
        class: Some(Class::Nip77),
        probed_at: Some(t(DAY_START + 1)),
        auth_required: Some(false),
        broad_filters_refused: Some(true),
        again_at: Some(t(DAY_START + 3_601)),
        history_filter: Some(ReqFilter::Known),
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
        None,
        Some(false),
        Some(true),
        None,
        Some("known".to_owned()),
        probe.again_at,
    );
    assert_eq!(probed(&db, full).await, written);
    assert_eq!(collect.probes(&[full]).await.unwrap()[0].probe, probe);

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
    assert_eq!(&after["conns_day"], &serde_json::json!(50));
    let read = collect.probes(&[full]).await.unwrap();
    assert_eq!(
        (read[0].probe.clone(), read[0].page, read[0].depth_limit),
        (probe.clone(), None, None)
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
            auth_required: Some(false),
            broad_filters_refused: Some(true),
            ..Tick::new(key(none))
        }
    );
    let fresh = status_row(&db, none).await;
    for c in [
        "refused_until",
        "refused_wait",
        "conns_full",
        "day",
        "refusals_day",
    ] {
        assert_eq!(fresh[c], serde_json::Value::Null, "{c}");
    }
    for c in ["conns_day", "requests_day"] {
        assert_eq!(fresh[c], serde_json::json!(0), "{c}");
    }

    // A probe that knows nothing writes NULLs; a relay outside the registry or above the ids of PostgreSQL is refused.
    let unknown = Probe {
        class: None,
        probed_at: None,
        auth_required: None,
        broad_filters_refused: None,
        again_at: None,
        history_filter: None,
    };
    collect
        .write_probe(none, t(DAY_START + 4), &unknown)
        .await
        .unwrap();
    assert_eq!(collect.probes(&[none]).await.unwrap()[0].probe, unknown);

    // A relay whose socket waits on the ladder: the count, the time and the reason, also with no time.
    for (next, error) in [(Some(t(DAY_START + 60)), Some("timeout")), (None, None)] {
        db.postgres()
            .execute(
                "UPDATE relay_status SET socket = 'backoff', attempts = 9, next_attempt = $2, last_error = $3 \
                 WHERE relay = $1",
                &[&key(none), &next, &error],
            )
            .await
            .unwrap();
        assert_eq!(
            collect.probes(&[none]).await.unwrap()[0].backoff,
            Some(Backoff {
                attempts: 9,
                next,
                error: error.map(str::to_owned),
            })
        );
    }
    let e = collect
        .write_probe(RelayId(none.0 + 100), t(DAY_START), &probe)
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    let e = collect.probes(&[RelayId(u32::MAX)]).await.unwrap_err();
    assert!(matches!(e, Error::NoRelay { relay: u32::MAX }), "{e}");
}

// Property: whether a collect holds the collect lock of this database: false with none, also while a collect holds
// the lock of another database and while another key is held; true while another connection holds it; false after
// that connection ends. Source of truth: the holder taken and dropped here, and a blocking `pg_advisory_lock` of the
// test's own connection, which returns only once the lock is free.
#[tokio::test]
async fn collect_locked_follows_the_holder() {
    const KEY: i64 = 0x6262636f6c6c6563;
    let db = TempDb::postgres_only().await;
    let elsewhere = TempDb::postgres_only().await;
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

/// The PostgreSQL URL of this database with `application_name` = `name`: a test counts the backends of one store.
fn pg_url_as(db: &TempDb, name: &str) -> String {
    let pg = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    format!(
        "{}/{}?application_name={name}",
        pg.rsplit_once('/').unwrap().0,
        db.name()
    )
}

/// The ClickHouse URL of this database as `TempDb::user(user)` (the password of the engine URL), or as the admin user
/// of the engine URL.
fn ch_url(db: &TempDb, user: Option<&str>) -> String {
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let (scheme, rest) = ch.trim_end_matches('/').split_once("://").unwrap();
    let (userinfo, host) = rest.rsplit_once('@').unwrap();
    let (admin, password) = userinfo.split_once(':').unwrap();
    format!(
        "{scheme}://{}:{password}@{host}/{}",
        user.map_or_else(|| admin.to_owned(), |user| db.user(user)),
        db.name()
    )
}

/// Ends every backend of the test database but the test's own, and returns the time of PostgreSQL before the end.
async fn end_backends(db: &TempDb) -> SystemTime {
    let at = db
        .postgres()
        .query_one("SELECT clock_timestamp()", &[])
        .await
        .unwrap()
        .get(0);
    let ended: i64 = db
        .postgres()
        .query_one(
            "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(ended > 0, "no backend to end");
    at
}

/// The backends of the connections named `name` that started after `at`.
async fn opened_since(db: &TempDb, name: &str, at: SystemTime) -> i64 {
    db.postgres()
        .query_one(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
             AND application_name = $1 AND backend_start > $2",
            &[&name, &at],
        )
        .await
        .unwrap()
        .get(0)
}

/// The connections of `relay` taken since `DAY_START`, from the time at which all are back, and its `conns_day`, by SQL.
async fn conns(db: &TempDb, relay: RelayId) -> (i16, i32) {
    let r = db
        .postgres()
        .query_one(
            "SELECT round(extract(epoch FROM conns_full - $2) / 300)::smallint, conns_day \
             FROM relay_status WHERE relay = $1",
            &[&key(relay), &t(DAY_START)],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1))
}

/// The `at` of the governor row, by SQL; `None` with no row.
async fn governor_at(db: &TempDb) -> Option<SystemTime> {
    db.postgres()
        .query_opt("SELECT at FROM governor", &[])
        .await
        .unwrap()
        .map(|r| r.get(0))
}

/// Runs `governor` on `store` for one tick at `at`, then the clock ends.
async fn tick(store: &Store, governor: &mut Governor, at: SystemTime) {
    let (tx, rx) = mpsc::channel(1);
    tx.send(at).await.unwrap();
    drop(tx);
    gov::run(store, governor, rx).await;
}

// Property: after the end of every backend of the store of collect and of a `Coordination` (pg_terminate_backend),
// the next call of each public read and write succeeds, on a new connection that it opened, with the value that the
// connection of the test reads; a count and a failed fetch count once. A governor on its own store writes no row while
// the database takes no new connection, and writes its row at the first tick after it takes them again. Source of
// truth: `pg_stat_activity` (the backends of each `application_name` that started after the end), the rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopens_after_terminate() {
    let db = TempDb::new().await;
    let store = db.store_on("collect", &pg_url_as(&db, "store")).await;
    let mut c = Coordination::connect(&pg_url_as(&db, "coordination"))
        .await
        .unwrap();
    let url = canonical("wss://reopen.example.com/a").unwrap();
    let a = db.store().relay_id(&url, "operator").await.unwrap();
    let at = t(DAY_START);

    // The store: each call after an end of every backend.
    let since = end_backends(&db).await;
    assert_eq!(store.relay_id(&url, "operator").await.unwrap(), a);
    assert_eq!(opened_since(&db, "store", since).await, 1);
    end_backends(&db).await;
    assert_eq!(store.cursor(a).await.unwrap(), None);
    end_backends(&db).await;
    assert_eq!(store.w_ms().await.unwrap(), None);
    end_backends(&db).await;
    assert_eq!(store.relay_id(&url, "operator").await.unwrap(), a);
    end_backends(&db).await;
    assert_eq!(
        store.relays().await.unwrap(),
        db.store().relays().await.unwrap()
    );
    let probe = Probe {
        class: None,
        probed_at: Some(at),
        auth_required: Some(false),
        broad_filters_refused: None,
        again_at: None,
        history_filter: None,
    };
    end_backends(&db).await;
    store.write_probe(a, at, &probe).await.unwrap();
    end_backends(&db).await;
    assert_eq!(store.probes(&[a]).await.unwrap()[0].probe, probe);
    end_backends(&db).await;
    assert_eq!(store.refetch_rows().await.unwrap(), []);
    end_backends(&db).await;
    assert_eq!(store.end_refetch(&[EventId([1; 32])]).await.unwrap(), 0);
    end_backends(&db).await;
    assert!(!store.collect_locked().await.unwrap());
    end_backends(&db).await;
    assert_eq!(store.chain_inserts_running().await.unwrap(), 0);

    // The coordination: each call after an end of every backend.
    let since = end_backends(&db).await;
    let snapshot = c.snapshot(10).await.unwrap();
    assert_eq!(opened_since(&db, "coordination", since).await, 1);
    assert_eq!(
        (
            snapshot.governor,
            snapshot.epochs.len(),
            snapshot.roles.len()
        ),
        (None, 0, 0)
    );
    end_backends(&db).await;
    assert_eq!(c.relay_statuses().await.unwrap().len(), 1);
    end_backends(&db).await;
    assert!(matches!(c.relay(&url).await.unwrap(), RelayLookup::Row(_)));
    end_backends(&db).await;
    assert_eq!(c.w_ms().await.unwrap(), None);
    end_backends(&db).await;
    let ledger: Option<i32> = db
        .postgres()
        .query_one("SELECT max(version) FROM schema_migrations", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(c.postgres_ledger().await.unwrap().version, ledger);
    end_backends(&db).await;
    assert_eq!(c.pause_host(a, at, t(DAY_START + 60), 60).await.unwrap(), 1);
    end_backends(&db).await;
    let mut tick_a = Tick::new(key(a));
    tick_a.attempts = 7;
    assert_eq!(c.upsert_relay_status(at, &[tick_a]).await.unwrap(), 1);
    end_backends(&db).await;
    c.count_connection(a, at).await.unwrap();
    assert_eq!(conns(&db, a).await, (1, 1), "one count counts once");
    end_backends(&db).await;
    let census = RoleStatus {
        role: Role::Census,
        at,
        state: RoleState::Running,
        since: at,
        fields: serde_json::Map::new(),
    };
    c.upsert_role_status(&census).await.unwrap();
    end_backends(&db).await;
    assert_eq!(c.snapshot(10).await.unwrap().roles, [census]);

    // The governor: a row at the first tick, none while the database takes no new connection, a row at the first
    // tick after it takes them again.
    let pool = Pool::new(1 << 20, 1 << 30, 1 << 20);
    let (_ended, ended_rx) = watch::channel(ChainTimes::default());
    let (_running, running_rx) = watch::channel(None);
    let (_collect, collect_rx) = watch::channel(serde_json::Value::Null);
    let mut governor = Governor::new(
        pool.credit(),
        Limits {
            disk_free_min: DiskFreeMin::Bytes(0),
            transfer_per_month: 0,
        },
        Received::default(),
        ended_rx,
        running_rx,
        collect_rx,
        StoreMetrics::default(),
    );
    let gov_store = Store::connect(&ch_url(&db, None), &pg_url_as(&db, "governor"))
        .await
        .unwrap();
    tick(&gov_store, &mut governor, t(DAY_START + 10)).await;
    assert_eq!(governor_at(&db).await, Some(t(DAY_START + 10)));
    db.allow_connections(false).await;
    end_backends(&db).await;
    tick(&gov_store, &mut governor, t(DAY_START + 20)).await;
    assert_eq!(governor_at(&db).await, Some(t(DAY_START + 10)));
    db.allow_connections(true).await;
    tick(&gov_store, &mut governor, t(DAY_START + 30)).await;
    assert_eq!(governor_at(&db).await, Some(t(DAY_START + 30)));
}

// Property: calls in flight on the connection of a store when its backend ends all succeed, and the store opens one
// new connection for all of them, 20 times: 32 reads and idempotent writes at once each time, the end among them.
// Source of truth: `pg_stat_activity` (the backends of the store that started after the end).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_in_flight_share_one_new_connection() {
    let db = TempDb::postgres_only().await;
    let a = relays(&db, 1).await[0];
    let store = Arc::new(db.store_on("collect", &pg_url_as(&db, "race")).await);
    for round in 0..20_u32 {
        let mut calls = tokio::task::JoinSet::new();
        for i in 0..32_u32 {
            let store = Arc::clone(&store);
            calls.spawn(async move {
                if i % 2 == 0 {
                    store
                        .relays()
                        .await
                        .map(|r| u64::try_from(r.len()).unwrap())
                } else {
                    let probe = Probe {
                        class: None,
                        probed_at: Some(t(DAY_START + u64::from(round * 32 + i))),
                        auth_required: Some(false),
                        broad_filters_refused: None,
                        again_at: None,
                        history_filter: None,
                    };
                    store.write_probe(a, t(DAY_START), &probe).await.map(|()| 1)
                }
            });
        }
        let since = end_backends(&db).await;
        while let Some(done) = calls.join_next().await {
            done.unwrap().unwrap();
        }
        // A call after the end: the store has opened its new connection, by a call in flight or by this one.
        assert!(!store.collect_locked().await.unwrap());
        assert_eq!(opened_since(&db, "race", since).await, 1, "round {round}");
    }
    assert!(
        store.probes(&[a]).await.unwrap()[0]
            .probe
            .probed_at
            .is_some()
    );
}

/// What the proxy of a test does with a new connection and with the answers of PostgreSQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// Every byte passes both ways.
    Pass,
    /// The first statement whose text holds the marker passes, and its answer never comes back: once PostgreSQL has
    /// answered it whole (`ReadyForQuery`, after the commit), the proxy closes both sockets. Then `Pass` again.
    DropAnswer(&'static [u8]),
    /// Each new connection ends at once: a PostgreSQL that is stopped.
    Stopped,
    /// Each new connection is taken and never answered: a PostgreSQL that hangs.
    Hung,
}

/// A TCP proxy on 127.0.0.1 in front of the PostgreSQL of the tests, with the faults of `Fault`.
struct Proxy {
    port: u16,
    fault: Arc<Mutex<Fault>>,
    /// The connections taken under `Fault::Hung`.
    hung: Arc<AtomicUsize>,
    accept: tokio::task::JoinHandle<()>,
}

impl Proxy {
    async fn start() -> Proxy {
        let pg: tokio_postgres::Config = std::env::var("BB_TEST_POSTGRES")
            .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned())
            .parse()
            .unwrap();
        let tokio_postgres::config::Host::Tcp(host) = &pg.get_hosts()[0] else {
            panic!("BB_TEST_POSTGRES names no TCP host");
        };
        let target = (host.clone(), pg.get_ports()[0]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let fault = Arc::new(Mutex::new(Fault::Pass));
        let shared = Arc::clone(&fault);
        let hung = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&hung);
        let accept = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                let now = *shared.lock().unwrap();
                match now {
                    Fault::Stopped => drop(socket),
                    Fault::Hung => {
                        held.push(socket);
                        counted.fetch_add(1, Ordering::SeqCst);
                    }
                    Fault::Pass | Fault::DropAnswer(_) => {
                        tokio::spawn(pipe(socket, target.clone(), Arc::clone(&shared)));
                    }
                }
            }
        });
        Proxy {
            port,
            fault,
            hung,
            accept,
        }
    }

    fn set(&self, fault: Fault) {
        *self.fault.lock().unwrap() = fault;
    }

    fn fault(&self) -> Fault {
        *self.fault.lock().unwrap()
    }

    /// A libpq URL of this database through the proxy, with `extra` key-value pairs. No TLS: the proxy reads the
    /// messages of PostgreSQL.
    fn url(&self, db: &TempDb, extra: &str) -> String {
        let pg: tokio_postgres::Config = std::env::var("BB_TEST_POSTGRES")
            .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned())
            .parse()
            .unwrap();
        format!(
            "host=127.0.0.1 port={} user={} password={} dbname={} sslmode=disable {extra}",
            self.port,
            pg.get_user().unwrap(),
            String::from_utf8(pg.get_password().unwrap().to_vec()).unwrap(),
            db.name()
        )
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// Whether `bytes`, the next bytes of the messages of PostgreSQL (a type byte, then a length of 4 bytes that counts
/// itself), hold the end of a `ReadyForQuery` (type `Z`). `rest` keeps a message cut between two reads.
fn ready_for_query(rest: &mut Vec<u8>, bytes: &[u8]) -> bool {
    rest.extend_from_slice(bytes);
    let (mut at, mut ready) = (0, false);
    while rest.len() >= at + 5 {
        let len =
            usize::try_from(u32::from_be_bytes(rest[at + 1..at + 5].try_into().unwrap())).unwrap();
        if rest.len() < at + 1 + len {
            break;
        }
        ready |= rest[at] == b'Z';
        at += 1 + len;
    }
    rest.drain(..at);
    ready
}

/// One connection through the proxy. `cut`: 0 passes, 1 the statement of the marker was prepared, 2 its execution
/// went to PostgreSQL and its answer is held until it ends, then both sockets close.
async fn pipe(client: TcpStream, target: (String, u16), fault: Arc<Mutex<Fault>>) {
    let Ok(server) = TcpStream::connect(target).await else {
        return;
    };
    let (mut client_rx, mut client_tx) = client.into_split();
    let (mut server_rx, mut server_tx) = server.into_split();
    let cut = AtomicU8::new(0);
    let up = async {
        let mut buf = vec![0; 1 << 16];
        loop {
            let n = match client_rx.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            {
                let mut fault = fault.lock().unwrap();
                match (*fault, cut.load(Ordering::SeqCst)) {
                    (Fault::DropAnswer(marker), 0)
                        if buf[..n].windows(marker.len()).any(|w| w == marker) =>
                    {
                        cut.store(1, Ordering::SeqCst);
                    }
                    // tokio-postgres prepares the statement, waits for the answer, then sends its execution.
                    (Fault::DropAnswer(_), 1) => {
                        cut.store(2, Ordering::SeqCst);
                        *fault = Fault::Pass;
                    }
                    _ => {}
                }
            }
            if server_tx.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
    };
    let down = async {
        let (mut buf, mut rest) = (vec![0; 1 << 16], Vec::new());
        loop {
            let n = match server_rx.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            let ready = ready_for_query(&mut rest, &buf[..n]);
            if cut.load(Ordering::SeqCst) == 2 {
                if ready {
                    return;
                }
            } else if client_tx.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = up => {}
        () = down => {}
    }
}

/// A part of the text of each statement that counts in `relay_status`, and of no other statement of these tests: a
/// connection, the requests and refusals of a role, and those of the tick of collect.
const COUNT_CONNECTION: &[u8] = b"attempts, conns_full, day";
const COUNT_ASKED: &[u8] = b"attempts, day, requests_day";
const COUNT_TICK: &[u8] = b"open_found, leaves_out_at, day, requests_day";

/// `requests_day` and the `429` refusals of `refusals_day` of the row of `relay`, by SQL.
async fn requests_refusals(db: &TempDb, relay: RelayId) -> (i32, i32) {
    let r = db
        .postgres()
        .query_one(
            "SELECT requests_day, coalesce((refusals_day ->> '429')::integer, 0) FROM relay_status WHERE relay = $1",
            &[&key(relay)],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1))
}

// Property: a count whose answer is lost after PostgreSQL committed it is not sent again: the call returns its error,
// the row counted it once, and the next call counts on a new connection; so for each door that counts, a connection,
// the requests and refusals of a role, and those of the tick of collect, whose copies of the open sessions are those of
// the last tick that PostgreSQL has, never a sum. Source of truth: a TCP proxy between the
// `Coordination` and PostgreSQL that passes the count and closes both sockets once PostgreSQL has answered it whole
// (`ReadyForQuery`: committed), and the counts by SQL.
#[tokio::test]
async fn no_second_count() {
    let db = TempDb::postgres_only().await;
    let a = relays(&db, 1).await[0];
    let proxy = Proxy::start().await;
    let c = Coordination::connect(&proxy.url(&db, "")).await.unwrap();
    let lost = |e: Error| {
        assert!(matches!(e, Error::Postgres { .. }), "{e}");
        assert_eq!(
            proxy.fault(),
            Fault::Pass,
            "the count went through the proxy"
        );
    };
    c.count_connection(a, t(DAY_START)).await.unwrap();
    assert_eq!(conns(&db, a).await, (1, 1));
    proxy.set(Fault::DropAnswer(COUNT_CONNECTION));
    lost(c.count_connection(a, t(DAY_START + 1)).await.unwrap_err());
    assert_eq!(conns(&db, a).await, (2, 2), "the lost answer counted once");
    c.count_connection(a, t(DAY_START + 2)).await.unwrap();
    assert_eq!(conns(&db, a).await, (3, 3));

    // One request and one refusal at a time.
    let asked = |after_s: u64| {
        let (asks, at) = (Asks::default(), unix_ms(t(DAY_START + after_s)));
        asks.request(a, at);
        asks.refusal(a, at, Refusal::Http(429));
        asks.take()
    };
    c.add_asked(t(DAY_START + 3), &asked(3)).await.unwrap();
    proxy.set(Fault::DropAnswer(COUNT_ASKED));
    lost(c.add_asked(t(DAY_START + 4), &asked(4)).await.unwrap_err());
    assert_eq!(requests_refusals(&db, a).await, (2, 2), "counted once");
    c.add_asked(t(DAY_START + 5), &asked(5)).await.unwrap();
    assert_eq!(requests_refusals(&db, a).await, (3, 3));

    // The open session 9 has a copy more at each tick.
    let tick = |copies: u64| {
        let open_found = Some(serde_json::json!({ "9": copies }));
        let new = Tick::new(key(a));
        [Tick { open_found, ..new }]
    };
    let copies = async || -> i64 {
        let sql = "SELECT (open_found ->> '9')::bigint FROM relay_status WHERE relay = $1";
        let row = db.postgres().query_one(sql, &[&key(a)]).await.unwrap();
        row.get(0)
    };
    c.tick_relay_status(t(DAY_START + 6), &tick(1), &[], &asked(6))
        .await
        .unwrap();
    assert_eq!(copies().await, 1);
    proxy.set(Fault::DropAnswer(COUNT_TICK));
    lost(
        c.tick_relay_status(t(DAY_START + 7), &tick(2), &[], &asked(7))
            .await
            .unwrap_err(),
    );
    assert_eq!(requests_refusals(&db, a).await, (5, 5), "counted once");
    assert_eq!(copies().await, 2, "the tick whose answer was lost");
    c.tick_relay_status(t(DAY_START + 8), &tick(3), &[], &asked(8))
        .await
        .unwrap();
    assert_eq!(requests_refusals(&db, a).await, (6, 6));
    assert_eq!(copies().await, 3);
    assert_eq!(
        conns(&db, a).await,
        (3, 3),
        "a request and a refusal are no connection"
    );
}

// Property: a store that opens its connection again never takes the collect lock again: the lock connection whose
// backend ended stays closed, and `collect_locked` reads false in the store and in another one. With PostgreSQL
// stopped, hung, or refusing new connections to the database, each call returns its error and none hangs: a hung
// server gives `Error::Timeout` of the connect timeout of the URL (1 s); once PostgreSQL takes connections, each
// call succeeds again. Source of truth: `pg_locks` (through `collect_locked` of another store, whose own tests check it
// against `pg_locks`), `pg_stat_activity`, and a TCP proxy that stops and hangs.
#[tokio::test]
async fn lock_never_taken_again_and_postgres_down() {
    let db = TempDb::postgres_only().await;
    let a = relays(&db, 1).await[0];
    let holder = db.store_on("collect", &pg_url_as(&db, "holder")).await;
    let lock = holder.collect_lock().await.unwrap();
    let other = db.store_as("collect").await;
    assert!(other.collect_locked().await.unwrap());
    let since = end_backends(&db).await;
    assert_eq!(holder.relays().await.unwrap().len(), 1);
    assert!(!holder.collect_locked().await.unwrap());
    assert!(!other.collect_locked().await.unwrap());
    assert_eq!(
        opened_since(&db, "holder", since).await,
        1,
        "the store, not the lock"
    );
    drop(lock);

    let proxy = Proxy::start().await;
    let url = proxy.url(&db, "connect_timeout=1");
    let store = db.store_on("collect", &url).await;
    let mut c = Coordination::connect(&url).await.unwrap();
    let at = t(DAY_START);
    proxy.set(Fault::Stopped);
    end_backends(&db).await;
    for hung in [false, true] {
        if hung {
            proxy.set(Fault::Hung);
        }
        let down = |e: Error| match e {
            Error::Timeout { after_s: 1, .. } if hung => {}
            Error::Postgres { .. } if !hung => {}
            e => panic!("hung {hung}: {e}"),
        };
        down(store.relays().await.unwrap_err());
        let url = canonical("wss://down.example.com").unwrap();
        down(store.relay_id(&url, "operator").await.unwrap_err());
        down(store.collect_locked().await.unwrap_err());
        down(c.snapshot(10).await.unwrap_err());
        down(c.count_connection(a, at).await.unwrap_err());
        down(c.pause_host(a, at, at, 60).await.unwrap_err());
    }

    // The database refuses new connections for a while, through a proxy that passes again.
    proxy.set(Fault::Pass);
    db.allow_connections(false).await;
    assert!(matches!(store.relays().await, Err(Error::Postgres { .. })));
    assert!(matches!(
        c.count_connection(a, at).await,
        Err(Error::Postgres { .. })
    ));
    db.allow_connections(true).await;
    assert_eq!(store.relays().await.unwrap().len(), 1);
    assert_eq!(store.refetch_rows().await.unwrap(), []);
    c.snapshot(10).await.unwrap();
    c.count_connection(a, at).await.unwrap();
    assert_eq!(conns(&db, a).await, (1, 1), "only the count that succeeded");
}

// Property: with PostgreSQL hung, calls that wait at once for a new connection share one connect: each connection of
// the store and of the `Coordination` makes one connect attempt, whatever the number of calls, and each call returns
// the `Error::Timeout` of that connect, so no call waits for a connect timeout of each call before it. Then PostgreSQL
// answers again and each kind of call succeeds: a timeout counted earlier stops no later call. Race: 3 calls on each
// of the 3 connections at once on a multi-thread runtime: the shared, pipelined one of the store (`relays`), the one
// of its transactions (`relay_id`, one call at a time) and the one of the `Coordination` (`count_connection`, one
// call at a time). Source of truth: the connections that the proxy takes while it hangs; the elapsed time of each call
// is only in the message (a wall-clock assertion is not allowed in the gate).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hung_server_one_connect_for_the_calls_that_wait() {
    let db = TempDb::postgres_only().await;
    let a = relays(&db, 1).await[0];
    let proxy = Proxy::start().await;
    // Long enough that the 9 calls wait before the first connect ends, also on a loaded host.
    let url = proxy.url(&db, "connect_timeout=2");
    let store = Arc::new(db.store_on("collect", &url).await);
    let c = Arc::new(Coordination::connect(&url).await.unwrap());
    let at = t(DAY_START);
    proxy.set(Fault::Hung);
    end_backends(&db).await;
    let calls: Vec<_> = (0..9)
        .map(|i| {
            let (store, c) = (Arc::clone(&store), Arc::clone(&c));
            tokio::spawn(async move {
                let start = std::time::Instant::now();
                let e = match i % 3 {
                    0 => store.relays().await.map(drop).unwrap_err(),
                    1 => {
                        let url = canonical("wss://hung.example.com").unwrap();
                        store.relay_id(&url, "operator").await.unwrap_err()
                    }
                    _ => c.count_connection(a, at).await.unwrap_err(),
                };
                (i, e, start.elapsed())
            })
        })
        .collect();
    let mut took = Vec::new();
    for call in calls {
        let (i, e, elapsed) = call.await.unwrap();
        assert!(
            matches!(e, Error::Timeout { after_s: 2, .. }),
            "call {i}: {e}"
        );
        took.push(elapsed);
    }
    assert_eq!(
        proxy.hung.load(Ordering::SeqCst),
        3,
        "one connect of each connection; elapsed {took:?}"
    );

    proxy.set(Fault::Pass);
    assert_eq!(store.relays().await.unwrap().len(), 1);
    let url = canonical("wss://hung.example.com").unwrap();
    store.relay_id(&url, "operator").await.unwrap();
    c.count_connection(a, at).await.unwrap();
    assert_eq!(conns(&db, a).await, (1, 1), "only the count that succeeded");
}

// Property: an epoch transaction that does not commit within its limit confirms nothing and raises the limit of the
// next attempt from 5 s to 15 s, whichever stops it first: the writer's wait (`Timeout`) or PostgreSQL's
// `statement_timeout` (57014), both at the limit; the next attempt confirms the epoch once, and its commit keeps the
// limit at 15 s or more while the 5 s stays among the last times. A lock on `batch`, the row that the epoch writes
// first, holds the first attempt until the test ends the lock: past the limit, whatever the speed of the engine. Which
// timer reaches the writer first is a race of the two: both must give the same limit (the review of PR #1908 saw the
// server first in 1 of 10 runs; `writer::tests::commit_time_cases` holds that input). Source of truth: the `batch` rows
// read by SQL, the errors of `Writer::commit`, and docs/spec/flow.md#commit-limit (5 s, then 3 x the 5 s waited).
#[tokio::test]
async fn held_commit_raises_the_limit() {
    let db = TempDb::new().await;
    let m = StoreMetrics::default();
    let mut w = db.writer().await.with_metrics(m.clone());
    let mut epoch = bigbrotr_store::testkit::epoch(1);
    bigbrotr_store::testkit::seal(&mut epoch, 1_796_860_799_900, 1_796_860_499_900);
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE batch IN EXCLUSIVE MODE")
        .await
        .unwrap();
    match w.commit(&epoch).await {
        Err(Error::Timeout { at, after_s: 5 }) => assert_eq!(at, "epoch transaction"),
        Err(Error::Postgres { source, .. })
            if source.code() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED) => {}
        other => panic!("the held attempt: {other:?}"),
    }
    assert_eq!(limit_of(&m), 15.0);
    db.postgres().batch_execute("COMMIT").await.unwrap();
    let ack = w.commit(&epoch).await.unwrap();
    assert_eq!(ack.epoch, 1);
    let batch: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(batch, 1, "the held attempt confirmed nothing");
    assert!(limit_of(&m) >= 15.0, "{}", limit_of(&m));
}

// Property: a limit that follows a committed time is one whole number of ms for both timers, rounded up: after a
// commit of 1.666999667 s the limit is 5.001 s (3 x it is 5.000999001 s), and a transaction held past it raises the
// limit to 3 x 5.001 s = 15.003 s, whichever timer stops it. Before the fix of the review of PR #1908 (round 2) the
// writer waited 5.000999001 s and PostgreSQL got 5,000 ms: when its 57014 reached the writer before the writer's
// limit, the attempt added no time and the limit stayed (the review lost the time in 6 of 20 runs, each with such a
// part of 0.71 ms or more); when the writer's wait ended first, the limit was 15.002997003 s. The committed time is
// given (`Writer::with_commit_times`): no wait makes it. A lock on `batch` holds the attempt until the test ends the
// lock. Source of truth: the arithmetic above, by hand, the error of `Writer::commit`, and
// docs/spec/flow.md#commit-limit.
#[tokio::test]
async fn held_commit_past_a_limit_rounded_up() {
    let db = TempDb::new().await;
    let m = StoreMetrics::default();
    let mut w = db
        .writer()
        .await
        .with_metrics(m.clone())
        .with_commit_times(&[Duration::from_nanos(1_666_999_667)]);
    let mut epoch = bigbrotr_store::testkit::epoch(1);
    bigbrotr_store::testkit::seal(&mut epoch, 1_796_860_799_900, 1_796_860_499_900);
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE batch IN EXCLUSIVE MODE")
        .await
        .unwrap();
    match w.commit(&epoch).await {
        Err(Error::Timeout { at, after_s: 5 }) => assert_eq!(at, "epoch transaction"),
        Err(Error::Postgres { source, .. })
            if source.code() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED) => {}
        other => panic!("the held attempt: {other:?}"),
    }
    assert_eq!(limit_of(&m), Duration::from_millis(15_003).as_secs_f64());
    db.postgres().batch_execute("COMMIT").await.unwrap();
    assert_eq!(w.commit(&epoch).await.unwrap().epoch, 1);
}

/// The limit of the epoch transaction of the live lane, as its writer shows it.
fn limit_of(m: &StoreMetrics) -> f64 {
    let live = LaneLabel::of(Lane::Live);
    m.epoch_commit_limit_seconds.get_or_create(&live).get()
}

// Property: the `governor` row carries the longer of the limits of the epoch transactions of the two lanes as
// `stages.store.commit_limit_ms`, the values that the writers set on the metrics that collect gives them too, and no
// such key while no transaction ran (0). Source of truth: the value set on the metric handle, the row read by SQL.
#[tokio::test]
async fn governor_row_carries_the_commit_limit() {
    let db = TempDb::new().await;
    let m = StoreMetrics::default();
    let pool = Pool::new(1_000_000, 1_000_000_000, 1_000_000);
    let (_ended, ended) = watch::channel(ChainTimes::default());
    let (_running, running) = watch::channel(None);
    let (_collect, collect) = watch::channel(serde_json::Value::Null);
    let mut g = Governor::new(
        pool.credit(),
        Limits {
            disk_free_min: DiskFreeMin::Bytes(0),
            transfer_per_month: 0,
        },
        Received::default(),
        ended,
        running,
        collect,
        m.clone(),
    );
    let store_part = || async {
        let stages: String = db
            .postgres()
            .query_one("SELECT stages::text FROM governor", &[])
            .await
            .unwrap()
            .get(0);
        serde_json::from_str::<serde_json::Value>(&stages).unwrap()["store"].clone()
    };
    g.tick(db.store(), t(DAY_START)).await.unwrap();
    assert_eq!(store_part().await.get("commit_limit_ms"), None);
    let limit = |lane| {
        m.epoch_commit_limit_seconds
            .get_or_create_owned(&LaneLabel::of(lane))
    };
    limit(Lane::Bulk).set(21.042);
    limit(Lane::Live).set(5.0);
    g.tick(db.store(), t(DAY_START + 10)).await.unwrap();
    assert_eq!(store_part().await["commit_limit_ms"], 21_042);
}

// Property: `refetch` keeps one row an id of a job, with its relays in the order given. A read gives every row, the
// oldest job first; an ended id leaves in every job, an unknown one and one named twice change nothing; the end of a job
// takes its rows alone. An id twice in one job is an error that writes nothing, and a row written by hand whose id is no
// event id is not read. Source of truth: the rows by SQL of this test.
#[tokio::test]
async fn refetch_rows_by_job() {
    let db = TempDb::postgres_only().await;
    let (pg, store) = (db.postgres(), db.store());
    assert_eq!(store.refetch_rows().await.unwrap(), []);
    let later = [asks(3, &[7]), asks(1, &[9, 2, 5])];
    assert_eq!(refetch::insert(pg, 12, &later).await.unwrap(), 2);
    let first = [asks(2, &[4, 1]), asks(1, &[8])];
    assert_eq!(refetch::insert(pg, 5, &first).await.unwrap(), 2);
    let rows = [
        (5, 1, vec![8]),
        (5, 2, vec![4, 1]),
        (12, 1, vec![9, 2, 5]),
        (12, 3, vec![7]),
    ];
    assert_eq!(refetch_of(&db).await, rows);
    let again = refetch::insert(pg, 5, &[asks(6, &[1]), asks(2, &[1])]).await;
    assert!(again.is_err());
    assert_eq!(refetch_of(&db).await, rows);
    pg.execute("INSERT INTO refetch VALUES (5, '\\x0909', ARRAY[1])", &[])
        .await
        .unwrap();
    let read = [
        asks(1, &[8]),
        asks(2, &[4, 1]),
        asks(1, &[9, 2, 5]),
        asks(3, &[7]),
    ];
    assert_eq!(store.refetch_rows().await.unwrap(), read);
    let of_job = [
        refetch::count_job(pg, 5).await,
        refetch::count_job(pg, 7).await,
    ];
    assert_eq!(of_job.map(Result::unwrap), [3, 0]);
    assert_eq!(refetch::count(pg).await.unwrap(), 5);

    let ended = [1, 1, 4].map(|n| EventId([n; 32]));
    assert_eq!(store.end_refetch(&ended).await.unwrap(), 2);
    assert_eq!(refetch::delete_job(pg, 5).await.unwrap(), 2);
    assert_eq!(refetch_of(&db).await, [(12, 3, vec![7])]);
}
