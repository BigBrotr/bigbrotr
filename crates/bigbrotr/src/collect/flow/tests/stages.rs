//! The stage summary in the `governor` row (docs/spec/flow.md#status): its relay counts against the relay status rows
//! of the same tick, its copies against the log of the replay relays, and its heartbeat. The rows are read with the SQL
//! of this file.

use std::io::BufRead;
use std::sync::atomic::AtomicUsize;

use bigbrotr_core::clock;
use bigbrotr_core::doc::{CollectRelays, NoLiveRelays};
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_net::addr::LIVE_SOCKETS;
use bigbrotr_replay::ServedLog;
use bigbrotr_store::pg::rows::relay_status::Tick;

use super::*;
use crate::collect::stages::{Progress, Wait};
use crate::metrics::{OutOfLive, OutOfLiveLabel};
use crate::status::stages::Collect;

/// The `collect` part of the `governor` row, parsed as `status` parses it; no value contradicts another.
pub(super) async fn part(db: &TempDb) -> Collect {
    let row = rows::governor::read(db.postgres())
        .await
        .unwrap()
        .expect("no governor row");
    let c: Collect = serde_json::from_value(row.stages["collect"].clone()).unwrap();
    assert_eq!(c.clone().mend(), Vec::<String>::new(), "{c:?}");
    c
}

/// The relays by socket state in the relay status rows of `relays`, by SQL: `refused` with a run of refused rounds
/// of 7 days or more at `at` is `refusing` (docs/spec/census.md#refusals).
async fn sockets_by_sql(db: &TempDb, relays: &[RelayId], at: SystemTime) -> BTreeMap<String, u32> {
    let ids: Vec<i32> = relays.iter().map(|r| i32::try_from(r.0).unwrap()).collect();
    db.postgres()
        .query(
            "SELECT CASE WHEN socket = 'refused' AND refused_since <= $2::timestamptz - interval '7 days' \
             THEN 'refusing' WHEN socket = 'probe' AND no_live IS NOT NULL THEN no_live ELSE socket END, count(*) \
             FROM relay_status WHERE relay = ANY($1) GROUP BY 1",
            &[&ids, &at],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), u32::try_from(r.get::<_, i64>(1)).unwrap()))
        .collect()
}

/// The relays of `role` by socket state now.
fn sockets_now(role: &Role) -> BTreeMap<&'static str, usize> {
    let mut out = BTreeMap::new();
    for s in role.snapshots().values() {
        *out.entry(s.socket.as_str()).or_default() += 1;
    }
    out
}

// stages::relay_counts_from_rows. Property: the relay counts of the summary are, per socket state, the relay status
// rows that the same tick wrote: `connected` is live, `revisit` beyond the live budget, `probe` connecting, but for one
// that refuses what live asks, which has its own count from the first tick after a start, `backoff`,
// and `refused` paused, or refusing with a run of refused rounds of 7 days or more; the hosts and the paused hosts are
// those of the running relays, and the host that refused is one refusal of the last 24 h. Source of truth: `relay_status` by SQL after the tick, with the 7 days of
// docs/spec/census.md#refusals in the SQL; docs/spec/flow.md#status; the hosts by hand. Hostile: a relay answers each
// upgrade with HTTP 429 and `Retry-After: 600`, a closed port refuses each connection, and a listener never answers
// the upgrade. Restricted: 33 relays share one address, one more than its live sockets (`LIVE_SOCKETS`); the row of
// the refusing relay holds a run of refused rounds of 8 days that census wrote. Race: the actors change state while
// the tick reads them; the counts and the rows come from one read of the snapshots.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_counts_from_rows() {
    let db = TempDb::new().await;
    let config = |relays: usize, hostile: Vec<Hostile>| Config {
        corpus: Vec::new(),
        relays,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    };
    let net = bigbrotr_replay::Server::spawn(config(1, Vec::new()))
        .await
        .unwrap();
    // The refusing relay has an address of its own (`OWN_ADDRESS`): the 33 relays of the shared one hold no live place
    // that its dial would wait for.
    let refusing_net = bigbrotr_replay::Server::spawn_on(
        relay_ip(2),
        config(
            0,
            vec![Hostile::Refuse(Refusal::Upgrade {
                status: 429,
                retry_after_s: Some(600),
                headers: Vec::new(),
            })],
        ),
    )
    .await
    .unwrap();
    let at_port = |name: &str, port: u16| canonical(&format!("ws://{name}:{port}")).unwrap();
    let own = |i: usize, port: u16| at_port(&format!("r{i}{OWN_ADDRESS}"), port);
    let replay = net.addr(0).port();
    // A port that refuses connections, and one whose listener never answers the upgrade.
    let closed = std::net::TcpListener::bind((relay_ip(0), 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let silent = std::net::TcpListener::bind((relay_ip(1), 0)).unwrap();
    let mut urls: Vec<RelayUrl> = (0..=LIVE_SOCKETS)
        .map(|i| at_port(&format!("h{i}.replay.test"), replay))
        .collect();
    urls.push(own(2, refusing_net.addr(0).port()));
    // A second relay of the host of the refusing one.
    urls.push(own(2, replay));
    urls.push(own(0, closed));
    urls.push(own(1, silent.local_addr().unwrap().port()));
    // Flagged `broad filters refused` before the start, on the host of the one with a closed port.
    urls.push(own(0, replay));
    // It asked for a login before the start.
    urls.push(canonical(&format!("ws://r0{OWN_ADDRESS}:{replay}/login")).unwrap());
    let mut ids = Vec::new();
    for u in &urls {
        ids.push(db.store().relay_id(u, "operator").await.unwrap());
    }
    let n = LIVE_SOCKETS + 1;
    let (refusing, beside, down, mute) = (ids[n], ids[n + 1], ids[n + 2], ids[n + 3]);
    // Census counted 8 days of refused rounds of the refusing relay.
    let start = SystemTime::now();
    let row = Tick::new(i32::try_from(refusing.0).unwrap());
    db.store()
        .census_lock()
        .await
        .unwrap()
        .refused_since(refusing, Some(start - Duration::from_secs(8 * 86_400)))
        .await
        .unwrap();
    Coordination::connect(&db.postgres_url())
        .await
        .unwrap()
        .upsert_relay_status(start, &[row])
        .await
        .unwrap();

    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    for (relay, url) in ids.iter().zip(&urls).take(n) {
        role.spawn(*relay, url);
    }
    reached(
        "every live place of the address taken, one relay beyond",
        || async {
            let s = sockets_now(&role);
            s.get("connected") == Some(&LIVE_SOCKETS) && s.get("revisit") == Some(&1)
        },
    )
    .await;
    role.spawn(refusing, &urls[n]);
    role.spawn(down, &urls[n + 2]);
    reached("the refusing relay paused, one in backoff", || async {
        role.status(refusing).socket == net_status::Socket::Refused
            && role.status(down).socket == net_status::Socket::Backoff
    })
    .await;
    role.spawn(beside, &urls[n + 1]);
    reached(
        "the second relay of the host waits for its pause",
        || async { role.status(beside).socket == net_status::Socket::Refused },
    )
    .await;
    // Its dial waits up to 10 s for an upgrade that never comes: `probe` for the tick that follows at once.
    role.spawn(mute, &urls[n + 3]);
    let flagged = actor::Stored {
        no_live: Some(net_status::NoLive::BroadFiltersRefused),
        broad_filters_refused: Some(true),
        ..answers()
    };
    role.spawn_from(ids[n + 4], &urls[n + 4], 0, flagged);
    let shut = actor::Stored {
        no_live: Some(net_status::NoLive::AuthRequired),
        ..answers()
    };
    role.spawn_from(ids[n + 5], &urls[n + 5], 0, shut);
    // The refusal is counted before its pause is written, and the socket says it before both.
    reached("the pause of the refusing host is written", || async {
        let sql = "SELECT refused_until IS NOT NULL FROM relay_status WHERE relay = $1";
        let id = i32::try_from(refusing.0).unwrap();
        db.postgres().query_one(sql, &[&id]).await.unwrap().get(0)
    })
    .await;
    let at = SystemTime::now();
    role.tick(at).await;

    let rows = sockets_by_sql(&db, &ids, at).await;
    let of = |s: &str| rows.get(s).copied().unwrap_or(0);
    let c = part(&db).await;
    assert_eq!(
        c.relays,
        CollectRelays {
            live: of("connected"),
            beyond_live_budget: of("revisit"),
            beyond_traffic: 0,
            no_live: NoLiveRelays {
                auth_required: of("auth_required"),
                blocked: 0,
                broad_filters_refused: of("broad_filters_refused"),
            },
            connecting: of("probe"),
            // The relay whose upgrade never comes: no connection of it has ended yet. The two that refuse what live asks
            // wait for no connection, but for their next probe, which can be a week away.
            first_dial: 1,
            first_dial_s: Some(1),
            spent: of("spent"),
            backoff: of("backoff"),
            paused: of("refused"),
            refusing: of("refusing"),
            history: 0,
            history_begun: 0,
            history_done: 0,
        },
        "{rows:?}"
    );
    assert_eq!(
        rows.values().sum::<u32>(),
        u32::try_from(ids.len()).unwrap()
    );
    for state in ["connected", "revisit", "backoff", "refused", "refusing"] {
        assert!(of(state) > 0, "no relay {state}: {rows:?}");
    }
    for one in ["probe", "auth_required", "broad_filters_refused"] {
        assert_eq!(of(one), 1, "{one}: {rows:?}");
    }
    // 33 hosts h and the hosts of the three own addresses; the host of the refusing relay is paused.
    assert_eq!(
        (
            c.stages.hosts.hosts,
            c.stages.hosts.paused,
            c.stages.hosts.refusing_24h
        ),
        (36, 1, 1)
    );
    assert_eq!(c.stages.sockets.live, c.relays.live);
    // The gauge of the tick: the one relay beyond the live sockets of the shared address, and the two that refuse.
    for (reason, n) in [
        (OutOfLive::BeyondLiveBudget, 1),
        (OutOfLive::BeyondTraffic, 0),
        (OutOfLive::AuthRequired, 1),
        (OutOfLive::Blocked, 0),
        (OutOfLive::BroadFiltersRefused, 1),
    ] {
        let of = OutOfLiveLabel { reason };
        let gauge = &role.gauges.relays_without_live;
        assert_eq!(gauge.get_or_create(&of).get(), n, "{reason:?}");
    }
    // What a full network holds are the live sockets on its path: none at a host of the user.
    let rows = Coordination::connect(&db.postgres_url()).await.unwrap();
    let on_path = async || rows.collect_opens().await.unwrap().unwrap().live;
    assert_eq!(on_path().await, c.relays.live);
    let own = OwnHosts::new((0..n).map(|i| format!("h{i}.replay.test")));
    role.shared.table.own_hosts(own);
    role.tick(at + Duration::from_secs(10)).await;
    assert_eq!(on_path().await, 0);
    role.stop().await;
    drop(silent);
}

/// The receive time of the copy of `e` from `relay`, Unix ms, once its sighting is in the record.
pub(super) async fn received_by_sql(db: &TempDb, relay: RelayId, e: &bigbrotr_core::Event) -> i64 {
    let of = |what: &str| {
        db.clickhouse()
            .query(&format!(
                "SELECT {what} FROM sightings WHERE relay = ? AND id = unhex(?)"
            ))
            .bind(relay.0)
            .bind(hex::encode(e.id.0))
    };
    reached("the sighting in the record", || async {
        of("count()").fetch_one::<u64>().await.unwrap() > 0
    })
    .await;
    of("toUnixTimestamp64Milli(min(first_seen))")
        .fetch_one()
        .await
        .unwrap()
}

/// Ticks every 10 s after `at` until the gauge of the live lag is 0; the time of the last tick.
pub(super) async fn lag_gone(role: &mut Role, mut at: SystemTime) -> SystemTime {
    loop {
        at += Duration::from_secs(10);
        role.tick(at).await;
        if role.gauges.live_lag_seconds.get() == 0.0 {
            return at;
        }
        changed(&mut role.acks).await;
    }
}

// stages::live_lag_is_the_oldest_wait (#2158). Property: at each tick the gauge of the live lag is the age of the
// oldest live copy that no acknowledged epoch covers: 0 before the first tick and with no copy, the time since the
// receipt while the epoch of a copy is held and while the stage holds one for its known read, then 0 again. The tick
// is 100 s after the copy: the p95 of the copies acknowledged in the last minute is 0 there, so the live lag of the
// summary is the gauge. The gauge of the dedupe map is the ratio of the summary: 1 while no copy needed a read, 0 once
// the only copy of a known id did. Source of truth: docs/spec/flow.md#metrics (the lag of the stage `record`: received
// to epoch confirmed, the oldest item, 0 when none waits); docs/spec/api.md#res-status (`dedupe_hit_share`); the
// receive time by SQL (`sightings.first_seen`), the time of each tick by hand. Restricted: PostgreSQL refuses the
// `batch` row of the epoch, then ClickHouse refuses the read of `events` to the user `collect`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_lag_is_the_oldest_wait() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 2).await;
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    for (relay, url) in &relays {
        role.spawn(*relay, url);
        role.live(*relay, Status::Open).await;
    }
    let gauges = role.gauges.clone();
    assert_eq!(gauges.live_lag_seconds.get(), 0.0, "no tick yet");
    let mut at = SystemTime::now();
    role.tick(at).await;
    assert_eq!(gauges.live_lag_seconds.get(), 0.0, "no copy yet");
    let e = synthetic_at(1, wall_s()).remove(0);
    let tally = role.tally.clone();
    let user = db.user("collect");
    let select = |verb: &str, to: &str| {
        let sql = format!("{verb} SELECT ON {}.events {to} {user}", db.name());
        db.clickhouse().query(&sql).execute()
    };

    for (i, (relay, _)) in relays.iter().enumerate() {
        if i == 0 {
            db.refuse_insert_postgres("batch").await;
        } else {
            // The map of a new start with none of the ids: the second copy of the stored body needs a read.
            *admit::write_map(&role.map) = bigbrotr_store::dedupe::Recent::default();
            select("REVOKE", "FROM").await.unwrap();
            let read = db.clickhouse_as("collect");
            let read = read
                .query("SELECT uniqExact(id) FROM events")
                .fetch_one::<u64>();
            let refused = read.await.unwrap_err().to_string();
            assert!(refused.contains("(ACCESS_DENIED)"), "{refused}");
        }
        net.publish(i, e.clone());
        reached("the copy waits", || async {
            tally.live_lag_s(clock::now_ms() + 1_000) > 0.0
        })
        .await;
        at = at.max(SystemTime::now()) + Duration::from_secs(100);
        role.tick(at).await;
        let held = gauges.live_lag_seconds.get();
        assert_eq!(gauges.dedupe_hit_ratio.get(), 1.0);
        assert_eq!(part(&db).await.lag.live_p95_s, held);
        if i == 0 {
            db.allow_insert_postgres("batch").await;
        } else {
            select("GRANT", "TO").await.unwrap();
        }
        let received = received_by_sql(&db, *relay, &e).await;
        let waited = u64::try_from(unix_ms(at) - received).unwrap();
        assert_eq!(held, crate::render::form::float(waited) / 1000.0);
        at = lag_gone(&mut role, at).await;
    }
    assert_eq!(gauges.dedupe_hit_ratio.get(), 0.0);
    role.stop().await;
}

// stages::in_the_row. Property: the tick puts the summary of collect into the `governor` row: `stages.collect` by SQL
// parses as `status` parses it, with no contradiction, `since_ms` the start of collect, `at_ms` the instant of the
// tick, the copies of the run, and a live lag once an epoch acknowledged them; a governor tick of a job after collect
// stopped leaves the part as it was. Source of truth: docs/spec/flow.md#status (the governor row every 10 s, `collect`
// built at collect's own tick, `at_ms` the heartbeat), the row read by SQL, the 5 events this test publishes, the clock
// read around the start. Race: the acknowledgement and the tick meet in the loop of the flow, in either order.
// Restricted: the governor of a job reads the receiver of a dropped sender of `null`, as every job.
#[tokio::test]
async fn in_the_row() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 1).await;
    let before = clock::now_ms();
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    let started = clock::now_ms();
    let (relay, url) = &relays[0];
    role.spawn(*relay, url);
    role.live(*relay, Status::Open).await;
    for e in synthetic_at(5, wall_s()) {
        net.publish(0, e);
    }
    let tally = role.tally.clone();
    reached("the 5 copies reach the chain", || async {
        tally.copies() == 5
    })
    .await;

    // Ticks until one comes after the acknowledgement of the copies.
    let first = tokio::time::Instant::now();
    let (at, c) = loop {
        let at = SystemTime::now();
        role.tick(at).await;
        let c = part(&db).await;
        if c.lag.live_p95_s > 0.0 && c.ingest.events_per_s > 0.0 {
            break (at, c);
        }
        assert!(
            first.elapsed() < DEADLINE,
            "no tick saw the copies acknowledged"
        );
        changed(&mut role.acks).await;
    };
    assert_eq!(c.at_ms, unix_ms(at));
    assert!((before..=started).contains(&c.since_ms), "{c:?}");
    assert_eq!(c.relays.live, 1);
    // One dial, which passed, for the pace that the census learns.
    let one = bigbrotr_core::path::Tried {
        asked: 1,
        passed: 1,
    };
    assert_eq!(
        (c.opens.turns, c.opens.v4, c.opens.fresh, c.opens.live),
        (1, one, one, 1)
    );
    // Each copy was acknowledged after it was sent.
    assert!(c.lag.live_p95_s >= c.lag.admit_s, "{c:?}");
    // Every copy brought a new body.
    assert!(c.ingest.received_per_s > 0.0, "{c:?}");
    assert_eq!(c.ingest.events_per_s, c.ingest.received_per_s);
    assert_eq!(c.stages.admission.new_share, 1.0);
    // The bytes of the live socket, from the counters of the actors.
    assert!(c.stages.sockets.live_bytes_per_s > 0.0, "{c:?}");
    assert_eq!(c.history.since, "all");
    role.stop().await;

    // A job's tick: the row moves on, its `collect` part stays.
    let mut job = Governor::new(
        Pool::new(0, calm().cap, 0).credit(),
        calm().governor,
        bigbrotr_store::transfer::Received::default(),
        watch::channel(governor::ChainTimes::default()).1,
        watch::channel(None).1,
        watch::channel(serde_json::Value::Null).1,
        StoreMetrics::default(),
    );
    // A tick whose read of the engine fails writes no row: the next one does.
    let first = tokio::time::Instant::now();
    let mut later = at;
    loop {
        later += Duration::from_secs(10);
        job.tick(db.store(), later).await.unwrap();
        let row = rows::governor::read(db.postgres()).await.unwrap().unwrap();
        if unix_ms(row.at) == unix_ms(later) {
            break;
        }
        assert!(
            first.elapsed() < DEADLINE,
            "no tick of the job wrote the row"
        );
    }
    assert_eq!(part(&db).await, c);
}

// stages::copies_against_replay. Property: with a dedupe map that holds every id, as the start of collect loads it,
// each copy that 20 relays serve is answered by the map: `dedupe_hit_share` is 1.0, no copy is new, and the copies of
// the tally are the copies that the relays served. Source of truth: the served log of the replay relays, one line per
// copy sent; docs/spec/api.md#res-status (`dedupe_hit_share`: the received events that the map answered without a read
// of the engine); the map loaded by `load_map` from the bodies that a first collect wrote. Race: 20 relays send the
// same ids at once. Restricted: the stage reads as the SQL user `collect`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copies_against_replay() {
    const RELAYS: usize = 20;
    let db = TempDb::new().await;
    let events = synthetic_at(10, wall_s());
    // A first collect writes the bodies.
    let first = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let (relay, url) = relays(&db, &first, 1).await.remove(0);
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    role.spawn(relay, &url);
    role.live(relay, Status::Open).await;
    for e in &events {
        first.publish(0, e.clone());
    }
    let tally = role.tally.clone();
    reached("the bodies reach the chain", || async {
        tally.copies() == 10
    })
    .await;
    role.stop().await;

    let log = std::env::temp_dir().join(format!(
        "bigbrotr-copies-{}-{}.log",
        std::process::id(),
        clock::now_ms()
    ));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: RELAYS,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: Some(ServedLog::create(&log).unwrap()),
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, RELAYS).await;
    let mut role = Role::start(&db, Counter::from(1_000), calm(), Hot::Every).await;
    for (relay, url) in &relays {
        role.spawn(*relay, url);
        role.live(*relay, Status::Open).await;
    }
    for i in 0..RELAYS {
        for e in &events {
            net.publish(i, e.clone());
        }
    }
    let tally = role.tally.clone();
    reached("every copy reaches the chain", || async {
        tally.copies() == u64::try_from(RELAYS * events.len()).unwrap()
    })
    .await;
    role.tick(SystemTime::now()).await;
    let c = part(&db).await;
    role.stop().await;
    let served = std::io::BufReader::new(std::fs::File::open(&log).unwrap())
        .lines()
        .count();
    std::fs::remove_file(&log).unwrap();
    assert_eq!(u64::try_from(served).unwrap(), tally.copies());
    assert_eq!(c.ingest.dedupe_hit_share, 1.0);
    assert_eq!(
        (c.ingest.events_per_s, c.stages.admission.new_share),
        (0.0, 0.0)
    );
    assert_eq!(c.ingest.repeated_bodies_share, 0.0);
}

/// The wall clock with a monotonic time that stands still: a minute of slots that a test takes never ends.
struct Standing;

impl Clock for Standing {
    fn now(&self) -> Duration {
        Duration::from_secs(3_600)
    }

    fn unix_ms(&self) -> i64 {
        clock::now_ms()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        if wait.is_zero() {
            Box::pin(std::future::ready(()))
        } else {
            Box::pin(std::future::pending())
        }
    }
}

/// `roles.collect.bottleneck` of `status --json` from the rows of the tick at `at`, and the relays that wait for the pace of
/// their host.
/// `None` for a tick that another test on the shared engine moved: the engine or the chain was hot, or the credit is
/// under that of one calm tick.
async fn bottleneck(db: &TempDb, at: SystemTime, calm: u64) -> Option<(String, u32)> {
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let rows = crate::status::read(&mut c, at).await.unwrap();
    let derived = crate::status::tests::derived();
    let v = crate::status::build(&rows, &derived.limits(), unix_ms(at)).unwrap();
    let i = v.inputs().unwrap();
    let alone = !i.engine_hot() && !i.chain_hot() && i.credit.is_some_and(|c| c >= calm);
    let collect = v.doc.roles.collect.unwrap();
    alone.then_some((collect.bottleneck, i.waits.host_pace))
}

// stages::rule_values_from_state (#1874). Property: `status` answers from the state of collect, with history work left:
// `sockets` while nothing keeps a request from going out; `hosts` while the walk of a due window waits for the request
// ceiling of its host, with that one relay in `waits.host_pace`; and `admission`, which is further down the path, while each
// thread of the verify pool is in a check, then `hosts` again. Source of truth: docs/spec/flow.md#status
// (the bottleneck rule, steps 2 and 3); the requests that the replay relay counts; the slots of the minute, which does
// not end, and the checks that this test takes. Race: the ticks come while the actor waits. The two answers by a host
// pause and by a slow relay are those of the process, in `tests/collect/flow.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rule_values_from_state() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(20),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![bigbrotr_replay::Class::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let (relay, url) = relays(&db, &net, 1).await.remove(0);
    let clock: Arc<dyn Clock> = Arc::new(Standing);
    let table = Table::new(Arc::clone(&clock), &NetMetrics::default());
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: wall(),
        stage: Arc::new(store_chain::Wall),
        checks: false,
        table: Some((table.clone(), clock)),
    };
    // One calm tick gives a credit of 50 MB, far above the page of the walk.
    let limits = Governed {
        cap: 1 << 30,
        ..calm()
    };
    let credit = limits.cap / 20;
    let mut role = Role::start_with(&db, Counter::from(0), limits, wiring).await;
    role.spawn(relay, &url);
    role.live(relay, Status::Open).await;
    role.tally.history(Progress {
        relays: BTreeSet::from([relay]),
        left: BTreeMap::from([(relay, Wait::Asked)]),
        ..Progress::default()
    });
    let at = std::cell::Cell::new(SystemTime::now());
    let once = async |role: &mut Role| {
        at.set(at.get() + Duration::from_secs(10));
        role.tick(at.get()).await;
        bottleneck(&db, at.get(), credit).await
    };
    let tick = async |role: &mut Role| {
        let first = tokio::time::Instant::now();
        loop {
            if let Some(answer) = once(role).await {
                return answer;
            }
            assert!(first.elapsed() < DEADLINE, "every tick saw another test");
        }
    };
    assert_eq!(tick(&mut role).await, ("sockets".to_owned(), 0));

    // The rest of the 18 slots of the minute (docs/spec/collect.md#limits): a free one comes at the first poll.
    while tokio::time::timeout(Duration::ZERO, table.request(&url))
        .await
        .is_ok()
    {}
    let asked = net.counters(0).requests.len();
    let window = bigbrotr_core::Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 20,
    };
    read_actors(&role.actors)[&relay].history(
        window,
        bigbrotr_core::Class::Paged,
        SessionId(1_000_000),
        None,
    );
    reached("the walk waits for its host", || async {
        read_actors(&role.actors)[&relay].status().host_wait
    })
    .await;
    assert_eq!(tick(&mut role).await, ("hosts".to_owned(), 1));

    // One check in each thread of the pool, from before two ticks until just before the third reads the pool: a reading
    // before the threads have begun would leave their start in the span, which a slow host makes long. The pool counts a
    // check when it ends, so the time of these is above that between the last two readings.
    let verify = role.shared.verify.clone();
    let first = tokio::time::Instant::now();
    let busy = loop {
        let inside = Arc::new(AtomicUsize::new(0));
        let held: Vec<_> = (0..verify.threads())
            .map(|_| {
                let (hold, end) = std::sync::mpsc::channel::<()>();
                let (verify, inside) = (verify.clone(), Arc::clone(&inside));
                tokio::spawn(async move {
                    let check = move || {
                        inside.fetch_add(1, Ordering::Relaxed);
                        // Until `held` goes.
                        let _ = end.recv();
                    };
                    verify.run(check).await;
                });
                hold
            })
            .collect();
        reached("a check in each thread of the pool", || async {
            inside.load(Ordering::Relaxed) == verify.threads()
        })
        .await;
        for _ in 0..2 {
            tick(&mut role).await;
        }
        drop(held);
        while !verify.idle() {
            tokio::task::yield_now().await;
        }
        if let Some(answer) = once(&mut role).await {
            break answer;
        }
        assert!(first.elapsed() < DEADLINE, "every tick saw another test");
    };
    assert_eq!(busy, ("admission".to_owned(), 1));
    assert_eq!(tick(&mut role).await, ("hosts".to_owned(), 1));
    assert_eq!(net.counters(0).requests.len(), asked, "no walk went out");
    role.stop().await;
}

// Property: a relay that has none of its new connections left counts for them alone, also while the dial of its walk
// waits: the host has answered no request, so its pace holds nothing. Source of truth: docs/spec/flow.md#history-progress
// (the rows `host_pace` and `hourly_connections`); the requests that the replay relay counts. The clock of the table
// stands, so the wait ends in no test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dial_that_waits_is_no_pace_of_its_host() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(20),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![bigbrotr_replay::Class::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let (relay, url) = relays(&db, &net, 1).await.remove(0);
    let clock: Arc<dyn Clock> = Arc::new(Standing);
    let table = Table::new(Arc::clone(&clock), &NetMetrics::default());
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: wall(),
        stage: Arc::new(store_chain::Wall),
        checks: false,
        table: Some((table.clone(), clock)),
    };
    // The page of the walk is above the cap of `calm`.
    let limits = Governed {
        cap: 1 << 30,
        ..calm()
    };
    let mut role = Role::start_with(&db, Counter::from(0), limits, wiring).await;
    role.spawn(relay, &url);
    role.live(relay, Status::Open).await;
    let mut at = SystemTime::now() + Duration::from_secs(10);
    role.tick(at).await;
    // The walk dials with a credit alone, and that tick gives none while other tests load the engine.
    role.pool.credit().set(64 << 20);

    // No new connection for an hour; no request of this minute is taken.
    table.told(&url, clock::now_ms() + 3_600_000, 0);
    assert_eq!(table.reach(&url), bigbrotr_net::addr::Reach::Wait);
    let window = bigbrotr_core::Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 20,
    };
    read_actors(&role.actors)[&relay].history(
        window,
        bigbrotr_core::Class::Paged,
        SessionId(1_000_000),
        None,
    );
    reached("the dial waits for a new connection", || async {
        read_actors(&role.actors)[&relay].status().host_wait
    })
    .await;
    role.tally.history(Progress {
        relays: BTreeSet::from([relay]),
        left: BTreeMap::from([(relay, Wait::Connection)]),
        ..Progress::default()
    });
    at += Duration::from_secs(10);
    role.tick(at).await;
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let rows = crate::status::read(&mut c, at).await.unwrap();
    let limits = crate::status::tests::derived().limits();
    let v = crate::status::build(&rows, &limits, unix_ms(at)).unwrap();
    let waits = v.inputs().unwrap().waits;
    role.stop().await;
    assert_eq!((waits.host_pace, waits.hourly_connections), (0, 1));
}
