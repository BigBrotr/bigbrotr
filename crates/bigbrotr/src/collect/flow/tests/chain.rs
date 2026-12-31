//! The two cold quotas of the chain of collect on the parts of the role (docs/spec/flow.md#epoch, "Hot and cold
//! months"; docs/spec/flow.md#cold-quota): actors on replay relays, the admission stage, the governor and the steering
//! of `governed_flow`, and the chain with collect's inputs. The chain clock is a `testkit::Manual` that the test moves:
//! a cold buffer ages only when the test says so, so a buffer that went out before 300 s of that clock went out by a
//! quota, never by its age. The 10 s and the 60 s of the live pause limit pass on a clock of the actors that the test
//! moves (`Moved`).

use bigbrotr_core::clock;
use bigbrotr_replay::ServedLog;

use super::*;

/// A cold buffer goes out after this much chain time (docs/spec/flow.md#epoch).
const COLD_AGE_MS: i64 = 300_000;

/// The first second of each of the 242 partitions of `events` (docs/spec/data.md#partitions): one second before 2020,
/// the 240 months from 2020-01 to 2039-12, and the first second of 2040. The test reads the partitions that its rows
/// landed in from ClickHouse, so a wrong date here fails it.
fn partitions() -> Vec<u64> {
    let mut out = vec![1_500_000_000];
    for year in 2020..2040 {
        for month in 1..=12 {
            out.push(month_start(year, month));
        }
    }
    out.push(2_208_988_800);
    out
}

/// The first second of a UTC month (H. Hinnant, "days_from_civil").
fn month_start(year: u64, month: u64) -> u64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) * 86_400
}

/// The partitions of `events` that hold rows, by ClickHouse.
async fn stored_partitions(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SELECT uniqExact(_partition_id) FROM events")
        .fetch_one()
        .await
        .unwrap()
}

/// The bodies in `events`: the database of a test holds only the events of its relays.
async fn bodies(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM events FINAL")
        .fetch_one()
        .await
        .unwrap()
}

/// The live sessions of the record by relay and status, from `sessions FINAL`.
async fn live_rows(db: &TempDb) -> Vec<(u32, String, u64)> {
    db.clickhouse()
        .query(
            "SELECT relay, toString(status), count() FROM sessions FINAL WHERE method = 'live' \
             GROUP BY relay, status ORDER BY relay, status",
        )
        .fetch_all()
        .await
        .unwrap()
}

/// Moves `clock`, that of the chain of `lane`, to the end of its open epoch and waits for an acknowledgement of it. The
/// acknowledgement is the fact: the chain commits each epoch that it seals, again after a failed commit, so a loaded
/// engine makes the wait longer, never wrong. No wall-clock bound decides it (#2204: one of 60 s failed at a host load
/// of 60 to 106); a chain that never commits is stopped by the hard limit of the test runner
/// (docs/spec/code.md#test-budget).
async fn epoch(role: &mut Role, lane: Lane, clock: &Manual) {
    let due = (*clock.deadline().borrow()).unwrap_or_else(|| clock.now());
    clock.set(due.max(clock.now()));
    let ended = role.acks.of_mut(lane).changed().await;
    ended.expect("the chain ended");
}

/// The most that the test moves the clock of the actors: a report that needs more never comes. That clock starts at noon
/// of the day before the wall clock: no session ends after the W of the stage, and `Status::read_pause`, a counter of
/// the UTC day, does not start again at a midnight inside the test.
const ACTORS_LIMIT: Duration = Duration::from_secs(3_600);

/// Ends when nothing else came for `POLL`; then 1 s of the actors has passed.
async fn second(actors: &Moved) {
    tokio::time::sleep(POLL).await;
    actors.forward(Duration::from_secs(1));
    assert!(
        actors.now() < ACTORS_LIMIT,
        "an hour of the actors and no end"
    );
}

/// Records each cold value that the writer of `lane` published and the test saw, until the writer ends.
fn watch_cold(
    role: &Role,
    lane: Lane,
) -> (
    Arc<std::sync::Mutex<Vec<ColdBytes>>>,
    tokio::task::JoinHandle<()>,
) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (mut cold, out) = (role.cold.of(lane).clone(), Arc::clone(&seen));
    let task = tokio::spawn(async move {
        while cold.changed().await.is_ok() {
            let c = cold.borrow_and_update().clone();
            out.lock().unwrap().push(c);
        }
    });
    (seen, task)
}

/// Waits until each of `relays` has reported an open live session.
async fn all_live(role: &mut Role, relays: &[(RelayId, RelayUrl)]) {
    let mut open = HashSet::new();
    while open.len() < relays.len() {
        let s = next(&mut role.saw).await;
        if s.method == Method::Live && s.status == Status::Open {
            open.insert(s.relay);
        }
    }
}

// chain::slow_chain_keeps_reading. Property: a chain that PostgreSQL holds for 30 s stops no read: each copy that a
// live relay sends in that time is admitted while the chain is held, no read of the relay pauses, its live session goes
// on, and after the hold every copy is in the record, in the one epoch that filled meanwhile. Source of truth:
// docs/spec/flow.md#epoch (an epoch past its length takes rows until it is full); the copies that this test publishes,
// more than the channels between the socket and the chain hold (512 each); `batch`, `events` and `sessions` by SQL.
// Hostile: a session that holds `LOCK TABLE batch`. Race: the epoch is due before, while and after the copies come. The
// 30 s pass on the clocks of the chain and of the actors, which the test moves, each second once the copies of the one
// before are admitted: a clock that runs ahead of the socket ends the session, as two pings in a row get no pong.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_chain_keeps_reading() {
    const SECONDS: usize = 30;
    const COPIES: usize = 100 * SECONDS;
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
    let actors = Moved::new((clock::now_ms() / 86_400_000 - 1) * 86_400_000 + 43_200_000);
    let clock = Manual::new(actors.unix_ms());
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: live_on(&clock),
        stage: Arc::new(store_chain::Wall),
        checks: false,
        table: actors.wiring(),
    };
    let mut role = Role::start_with(&db, Counter::from(0), calm(), wiring).await;
    let (relay, url) = &relays[0];
    role.spawn(*relay, url);
    all_live(&mut role, &relays).await;

    let lock = db.postgres();
    lock.batch_execute("BEGIN; LOCK TABLE batch IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let due = clock
        .deadline()
        .wait_for(Option::is_some)
        .await
        .unwrap()
        .unwrap();
    clock.set(due);
    let held = "SELECT count(*) FROM pg_locks WHERE relation = 'batch'::regclass AND NOT granted";
    reached("the chain waits on the lock", || async {
        lock.query_one(held, &[]).await.unwrap().get::<_, i64>(0) > 0
    })
    .await;
    let taken = *role.running.live.borrow();
    assert!(taken.is_some());

    let now_s = u64::try_from(actors.unix_ms() / 1_000).unwrap();
    let mut copies = 0;
    for part in synthetic_at(COPIES, now_s).chunks(COPIES / SECONDS) {
        clock.set(clock.now() + 1_000);
        actors.forward(Duration::from_secs(1));
        for e in part {
            net.publish(0, e.clone());
        }
        copies += u64::try_from(part.len()).unwrap();
        reached("the copies of this second are admitted", || async {
            role.tally.copies() >= copies
        })
        .await;
    }
    assert_eq!(
        *role.running.live.borrow(),
        taken,
        "the chain is still held"
    );
    assert_eq!(role.status(*relay).read_pause, Duration::ZERO);
    assert!(role.saw.try_recv().is_err(), "a session ended");

    lock.batch_execute("ROLLBACK").await.unwrap();
    role.stop().await;
    assert_eq!(bodies(&db).await, copies);
    assert_eq!(live_rows(&db).await, [(relay.0, "ok".to_owned(), 1)]);
    // The hold filled one epoch, or two when the stop came before the seal of the last copies.
    let most: i64 = db
        .postgres()
        .query_one("SELECT max(rows) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    assert!(most > 2 * 512, "{most} rows in the largest epoch");
}

// chain::cold_total_holds_history. Property: with the total cold quota at 64 MB, 40 replay relays serve events of all
// 242 partitions by history and live; no published cold total passes the quota, as a row that does not fit keeps its
// permit; while the total holds, the history pool gives no permit (its credit is 0 and its bytes in use never grow),
// a walk that needs one ends `no_credit`, and the cold buffers go out at once; below 3/4 of the quota the hold ends and
// the history pool gets the governor's credit again; no live session ends, as the live pool has room. Every event
// reaches the record, in 242 partitions. Source of truth: docs/spec/flow.md#cold-quota (items 1 to 3, the end at
// 3/4), docs/spec/flow.md#epoch (300 s, 8,192 rows), docs/spec/collect.md#req-walk (rule 7, `no_credit` at credit 0);
// the quota and the sizes by hand: 40 × 242 events of 7 kB by history and of 500 B by live are 73 MB, over the quota,
// and less than the quota plus the quarter that a hold sends out, so the run holds once; each month has at most 80
// rows, far under 8,192; the chain clock never reaches 300 s, so only the hold sends a buffer out; the partitions by
// ClickHouse; `sessions FINAL` by SQL. Hostile: relays that spread their events over every month. Race: the live
// rows of old months reach the chain while the first history pages of the same relays come, the rows in flight when
// the hold begins, a page that the hold cuts in the middle, so the next walk asks a smaller one and leaves the oldest
// months to another range, and the rows still on their way to the writer when the last walk ends, so the hold can begin
// after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cold_total_holds_history() {
    const RELAYS: usize = 40;
    const QUOTA: u64 = 60_000_000;
    let db = TempDb::new().await;
    // One replay server per relay, each on its own address (`OWN_ADDRESS`).
    let mut net = Vec::new();
    let mut relays = Vec::new();
    for i in 0..RELAYS {
        let config = Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        };
        let n = bigbrotr_replay::Server::spawn_on(relay_ip(i), config)
            .await
            .unwrap();
        let url = canonical(&format!("ws://r{i}{OWN_ADDRESS}:{}", n.addr(0).port())).unwrap();
        relays.push((db.store().relay_id(&url, "operator").await.unwrap(), url));
        net.push(n);
    }
    let partitions = partitions();
    assert_eq!(partitions.len(), 242);
    // The history of each relay: one event of 7 kB in each partition, stored before any actor connects.
    let mut ids = HashSet::new();
    for (i, n) in net.iter().enumerate() {
        for first in &partitions {
            let e = sized_at(7_000, first + 86_400 + u64::try_from(i).unwrap());
            ids.insert(e.id);
            n.publish(0, e);
        }
    }
    let clock = Manual::new(clock::now_ms());
    let start_ms = clock.now();
    let max = 64 << 20;
    let limits = Governed {
        cap: max,
        governor: governor::Limits {
            disk_free_min: disk::DiskFreeMin::Bytes(0),
            transfer_per_month: 0,
        },
    };
    let wiring = Wiring {
        hot: Hot::Recent,
        cold_quota: QUOTA,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: history_on(&clock),
        stage: Arc::new(store_chain::Wall),
        checks: true,
        table: None,
    };
    let mut role = Role::start_with(&db, Counter::from(0), limits, wiring).await;
    let (seen, watcher) = watch_cold(&role, Lane::Bulk);
    for (relay, url) in &relays {
        role.spawn(*relay, url);
    }
    all_live(&mut role, &relays).await;
    // Calm ticks raise the governor's credit by 1/20 of the cap each, rounded down, up to the cap: 21 calm ticks reach
    // it. A tick beside another test can keep the credit or halve it, as the server and the host are shared (#1927):
    // the ticks go on until the credit is at the cap, with no wall-clock bound (#2204).
    let base = wall_s();
    let mut k = 0;
    while role.pool.credit().get() < max {
        role.tick(UNIX_EPOCH + Duration::from_secs(base + 10 * k))
            .await;
        k += 1;
    }
    assert_eq!(role.pool.credit().get(), max);

    // Live: one event of 500 B in each partition on every relay. They are published before the walks start: a relay
    // pushes a new event to every open subscription that matches, the walk's too, whose next page then counts it out
    // of its filter.
    for (i, n) in net.iter().enumerate() {
        for first in &partitions {
            let e = sized_at(500, first + 2 * 86_400 + u64::try_from(i).unwrap());
            ids.insert(e.id);
            n.publish(0, e);
        }
    }
    // Each relay walks every partition. What a walk did not cover is asked by the next one, as the runner does: what is
    // left after one that the hold ends `no_credit`, and the months below after one that ends `ok` above them, as its
    // events do not fit in one page (docs/spec/collect.md#ranges, "An answer that does not fit").
    let mut asked = 0;
    let mut ask = |role: &Role, relay: RelayId, below: u64| {
        asked += 1;
        read_actors(&role.actors)[&relay].history(
            bigbrotr_core::Window {
                t_from: 0,
                t_to: below,
            },
            bigbrotr_core::Class::Paged,
            SessionId(1_000_000 + asked),
            None,
        );
    };
    for (relay, _) in &relays {
        ask(&role, *relay, 2_300_000_000);
    }

    // The hold is sent out by epochs; outside it the cold rows wait. The run ends when every relay has walked its
    // history to the end and the hold came.
    let (mut done, mut held, mut again) = (HashSet::new(), false, Vec::new());
    while done.len() < RELAYS || !held {
        let mut cold = role.cold.bulk.clone();
        if done.len() == RELAYS {
            // The tap sees the end of a walk when its actor reports it; the rows of the walk reach the writer only
            // after the stage has read whether the record holds their ids, one read at a time. So the last walk can
            // end while rows are still on their way and the total is under the quota (#2060: in one run 61 MB, with
            // 10 MB of history permits on the way). Every row comes, 73 MB, over the quota, and no cold row goes out
            // before the hold or 300 s of the chain clock: the hold comes, as late as the loaded engines make it (#2204).
            cold.wait_for(|c| c.hold).await.expect("the writer ended");
        }
        if role.cold.bulk.borrow().hold {
            held = true;
            reached("the history credit is 0 in the hold", || async {
                role.pool.credit().get() == 0
            })
            .await;
            // Only the seal of an epoch ends a hold, and no epoch seals before the test moves the clock: each read
            // of the pool here is in the same hold as the read of `hold` before it. Two reads of the bytes in use
            // span one seal; the hold did not end and start again at it: a hold starts within one row (7 kB) of the
            // 64 MB, of the 72.6 MB that the relays send, so after it at most 8.7 MB more come, and after its end
            // below 48 MB the total stays under 56.7 MB, below the quota. A permit taken in the hold would raise the
            // bytes in use.
            let mut in_use = role.pool.in_use(PoolKind::History);
            while role.cold.bulk.borrow().hold {
                assert_eq!(
                    role.pool.credit().get(),
                    0,
                    "the history credit in the hold"
                );
                let now = role.pool.in_use(PoolKind::History);
                assert!(
                    now <= in_use,
                    "a history permit in the hold: {in_use} B, then {now} B"
                );
                in_use = now;
                epoch(&mut role, Lane::Bulk, &clock).await;
                assert!(
                    clock.now() - start_ms < COLD_AGE_MS,
                    "the chain clock reached the age of a cold buffer"
                );
            }
            reached("the governor's credit after the hold", || async {
                role.pool.credit().get() == max
            })
            .await;
            continue;
        }
        for (relay, below) in again.drain(..) {
            ask(&role, relay, below);
        }
        tokio::select! {
            s = next(&mut role.saw) => {
                assert!(
                    s.method != Method::Live || s.status == Status::Open,
                    "a live session ended: {s:?}"
                );
                match (s.method, s.status) {
                    (Method::Req, Status::Ok) if s.window.t_from == 0 => {
                        done.insert(s.relay);
                    }
                    (Method::Req, Status::Ok | Status::NoCredit) => {
                        assert!(
                            s.status != Status::Ok || !s.window.is_empty(),
                            "an ok walk covered nothing: {s:?}"
                        );
                        again.push((s.relay, s.window.t_from));
                    }
                    (Method::Req, Status::Open) => {}
                    _ => panic!("{s:?}"),
                }
            }
            _ = cold.wait_for(|c| c.hold) => {}
        }
    }

    role.stop().await;
    watcher.await.unwrap();
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter().all(|c| c.total <= QUOTA),
        "a total over the quota"
    );
    // A hold ends only below 3/4 of the quota.
    for pair in seen.windows(2) {
        if pair[0].hold && !pair[1].hold {
            assert!(pair[1].total < QUOTA / 4 * 3, "{pair:?}");
        }
    }
    assert_eq!(bodies(&db).await, u64::try_from(ids.len()).unwrap());
    assert_eq!(stored_partitions(&db).await, 242);
    for (relay, status, n) in live_rows(&db).await {
        assert_eq!((status.as_str(), n), ("ok", 1), "relay {relay}");
    }
}

// chain::cold_relay_quota_ends_only_its_live and chain::cold_relay_quota_at_small_memory. Property: one replay relay
// sends events of all 242 partitions live beside 3 relays of the current month: only it reaches the cold bytes that the
// configuration gives one relay in a lane (32 MB at 48 GB; the least one, 2 MiB, at 5 GB with every relay, where a
// fixed 32 MB is above the whole total) and stops its reads; the total never holds; its live session ends by the
// pause limit and, once its rows went out and it read again, also after it filled its quota a second time, it asks its
// gap as `req`; no live session of the other relays ends. Source of truth: docs/spec/flow.md#permits (the quota of one
// relay by memory), docs/spec/flow.md#epoch (a pause over 10 s in 60 s ends the live session and the gap returns as
// `req`), docs/spec/collect.md#live (rules 2 and 4: the restart after 60 s of reading, the gap from the end of live
// coverage − 120 s), on the clock of the test, moved by 1 s at a time; the replay log of the relays (the old-month
// bytes each sent, the `REQ` of the gap) and `sessions FINAL` by SQL; the sizes by hand: a pass of 242 events of 16 kB
// is 3.9 MB, so two passes more than the quota holds are over it and, at 5 GB, under the total; and 64 more are 1 MB,
// over the 4 months of at most 11 events (0.7 MB) that the last epoch of a drain takes. Hostile: the relay of 242
// months, which sends more of them once it is read again. Restricted: the smallest memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cold_relay_quota_ends_only_its_live() {
    let share = share_of(48, 2_000, 20_000_000);
    assert_eq!(share.cold_per_relay, 32_000_000);
    Box::pin(heavy_relay(share)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cold_relay_quota_at_small_memory() {
    let share = share_of(5, 1_812, 5_000_000);
    assert!(share.cold_total < 32_000_000, "{share:?}");
    assert_eq!(share.cold_per_relay, 4 * 512 * 1024);
    Box::pin(heavy_relay(share)).await;
}

/// The collector share of a column of docs/spec/flow.md#permits: `memory` in GB, the relays and
/// `bandwidth`.
fn share_of(memory: u64, relays: u64, bandwidth: u64) -> config::Collect {
    let share = config::CollectShare {
        bytes: config::Split::of(memory * config::GB, &config::Layout::default()).collect,
        bandwidth: Some(bandwidth),
        connections: config::Connections::Auto,
    };
    share.split(config::Demand::of(relays))
}

async fn heavy_relay(share: config::Collect) {
    const SIZE: usize = 16_000;
    let quota = share.cold_per_relay;
    let passes = quota / (242 * 16_000) + 2;
    let db = TempDb::new().await;
    let log = std::env::temp_dir().join(format!(
        "bigbrotr-cold-relay-{}-{}.log",
        std::process::id(),
        clock::now_ms()
    ));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 4,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: Some(ServedLog::create(&log).unwrap()),
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 4).await;
    let hostile = relays[0].0;
    let actors = Moved::new((clock::now_ms() / 86_400_000 - 1) * 86_400_000 + 43_200_000);
    let clock = Manual::new(actors.unix_ms());
    let wiring = Wiring {
        hot: Hot::Recent,
        cold_quota: share.cold_total / 2,
        cold_per_relay: quota,
        clock: live_on(&clock),
        stage: Arc::new(store_chain::Wall),
        checks: false,
        table: actors.wiring(),
    };
    let mut role = Role::start_with(&db, Counter::from(0), calm(), wiring).await;
    let (seen, watcher) = watch_cold(&role, Lane::Live);
    for (relay, url) in &relays {
        role.spawn(*relay, url);
    }
    all_live(&mut role, &relays).await;

    // The current month on the 3 others, before and after the hostile relay fills its quota.
    let now_s = u64::try_from(actors.unix_ms() / 1_000).unwrap();
    for i in 1..4 {
        for e in synthetic_at(5, now_s) {
            net.publish(i, e);
        }
    }
    let mut old = HashMap::new();
    for k in 0..passes {
        for first in partitions() {
            let e = sized_at(SIZE, first + 86_400 + k);
            old.insert(e.id, e.to_json().len());
            net.publish(0, e);
        }
    }
    let live_end = |s: &Saw| s.method == Method::Live && s.status != Status::Open;
    let full = |c: &ColdBytes| c.relays.get(&hostile).is_some_and(|&b| b >= quota);
    let mut cold = role.cold.live.clone();
    cold.wait_for(full).await.expect("the writer ended");
    let ended = {
        let end = until(
            &mut role.saw,
            "the live session of the hostile relay ends",
            |s| live_end(s) && s.relay == hostile,
            |s| live_end(s) && s.relay != hostile,
        );
        let mut end = std::pin::pin!(end);
        loop {
            tokio::select! {
                s = &mut end => break s,
                () = second(&actors) => {}
            }
        }
    };
    let ended_at = actors.now();
    assert_eq!(ended.status, Status::Interrupted);
    assert!(
        role.cold.live.borrow().relays[&hostile] >= quota,
        "{:?}",
        role.cold.live.borrow()
    );
    for i in 1..4 {
        for e in synthetic_at(5, now_s + 10) {
            net.publish(i, e);
        }
    }

    // Its rows go out after their 300 s, 4 months an epoch; then it reads again, opens a new live session after 60 s
    // of reading, and asks its gap as `req`. The frames that it sent before its reads stopped come in once they start
    // again, so they can fill its quota again at any time; and once it reads again, it sends one more event of each of
    // 64 months, which fills it again for sure. So each time it holds its quota the clock moves on by 300 s and epochs go
    // out until it holds less. The time of the actors passes until the relay has a new `REQ`: an answer to it has all
    // the time of the host.
    let asked = net.counters(0).reqs.len();
    let mut again = false;
    let mut since = None;
    let mut reopened = false;
    while since.is_none() || !reopened {
        if full(&cold.borrow_and_update()) {
            clock.set(clock.now() + COLD_AGE_MS);
            epoch(&mut role, Lane::Live, &clock).await;
            continue;
        }
        if !again {
            again = true;
            for first in partitions().into_iter().take(64) {
                let e = sized_at(SIZE, first + 2 * 86_400);
                old.insert(e.id, e.to_json().len());
                net.publish(0, e);
            }
        }
        // A report or a change of the cold buffers, as late as the loaded engines make it: no wall-clock bound (#2204).
        let next = tokio::select! {
            s = role.saw.recv() => Some(s.expect("the tap ended")),
            changed = cold.changed() => {
                changed.expect("the writer ended");
                None
            }
            () = second(&actors), if net.counters(0).reqs.len() == asked => None,
        };
        let Some(s) = next else {
            continue;
        };
        assert!(!(live_end(&s) && s.relay != hostile), "{s:?}");
        if s.relay != hostile || s.status != Status::Open {
            continue;
        }
        match s.method {
            Method::Req => {
                let f: serde_json::Value = serde_json::from_str(&s.filter).unwrap();
                since = f["since"].as_u64();
            }
            Method::Live => {
                assert!(actors.now() - ended_at >= Duration::from_secs(60));
                reopened = true;
            }
            _ => {}
        }
    }
    // The pause counts once it ends: the relay stopped its reads for more than the 10 s limit.
    assert!(role.status(hostile).read_pause > Duration::from_secs(10));
    for (relay, _) in &relays[1..] {
        assert_eq!(
            role.status(*relay).read_pause,
            Duration::ZERO,
            "relay {relay:?}"
        );
    }
    let since = since.unwrap();
    // The replay log: the REQ of the gap reached the relay; it may come after the report that opened its session.
    let asked = || {
        net.counters(0).reqs.iter().any(|r| {
            r.filters
                .iter()
                .any(|f| f.since == Some(since) && f.limit != Some(0))
        })
    };
    reached("the REQ of the gap on the replay relay", || async {
        asked()
    })
    .await;

    role.stop().await;
    watcher.await.unwrap();
    // Only the hostile relay ever had cold bytes, and they never held the history of the others.
    let seen = seen.lock().unwrap().clone();
    assert!(seen.iter().all(|s| !s.hold), "the total held");
    assert!(
        seen.iter().all(|s| s.relays.keys().all(|r| *r == hostile)),
        "another relay had cold rows"
    );
    // The replay log: the old-month bytes each relay sent.
    let text = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_file(&log).unwrap();
    let mut sent: HashMap<usize, usize> = HashMap::new();
    for line in text.lines() {
        let mut f = line.split('\t');
        let (url, id) = (f.next().unwrap(), f.next().unwrap());
        let i = net.urls().iter().position(|u| u == url).unwrap();
        let id = EventId(hex::decode(id).unwrap().try_into().unwrap());
        *sent.entry(i).or_default() += old.get(&id).copied().unwrap_or(0);
    }
    assert!(
        sent.get(&0).copied().unwrap_or(0) >= usize::try_from(quota).unwrap(),
        "{sent:?}"
    );
    assert_eq!(
        (1..4)
            .map(|i| sent.get(&i).copied().unwrap_or(0))
            .sum::<usize>(),
        0
    );
    // `sessions FINAL`: the hostile relay has its interrupted session and the one of the stop; each other relay one.
    let rows = live_rows(&db).await;
    for (relay, _) in &relays {
        let mut of: Vec<(&str, u64)> = rows
            .iter()
            .filter(|(r, _, _)| *r == relay.0)
            .map(|(_, s, n)| (s.as_str(), *n))
            .collect();
        of.sort_unstable();
        let want = if *relay == hostile {
            vec![("interrupted", 1), ("ok", 1)]
        } else {
            vec![("ok", 1)]
        };
        assert_eq!(of, want, "relay {relay:?}");
    }
}
