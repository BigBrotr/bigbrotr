//! The connection budget of collect beside the census on one clock that the test moves: the checks of the census are
//! those of its role, the dials of collect go through the table and the task of the role, and every connection reaches
//! a replay relay. The counts of the relays are the source of truth.
#![allow(clippy::unwrap_used)]

use std::collections::HashMap as Map;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use bigbrotr_census::checks::{Checks, Net};
use bigbrotr_census::installation::Installation;
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::pace::host_part;
use bigbrotr_net::addr::{CdnRanges, Kind};
use bigbrotr_net::dial::{Dns, Guard, Resolve, dial};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{At, Config, Handle, Rate, Server};
use bigbrotr_store::chain;
use bigbrotr_store::pg::rows::relay_status::RelayStatus;
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::{CheckKind, CheckRow};

use super::*;

/// 2026-12-09 22:00:00 UTC: an hour boundary and a slice boundary.
const T0: i64 = 1_796_853_600_000;
const READ_MS: i64 = 10_000;
/// The limits of docs/spec/collect.md#limits: new connections in a UTC hour.
const PER_RELAY: usize = 12;
const PER_HOST: usize = 60;

struct Loopback;

impl Resolve for Loopback {
    async fn lookup(&self, _: &str) -> Result<Vec<IpAddr>, Dns> {
        Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
    }
}

type Sleep = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The clock of the table of collect: the hours are those of the test's clock. The wait for a turn of the address
/// ends at once and moves only the time of the turns (about 1 s at most); a longer wait, for the next hour, never ends:
/// the last read of an hour is `READ_MS` before its end.
struct OfCollect {
    time: Manual,
    waited_ms: AtomicI64,
    /// The waits for the next hour.
    held: AtomicUsize,
}

impl Clock for OfCollect {
    fn now(&self) -> Duration {
        let ms = self.time.now() - T0 + self.waited_ms.load(Ordering::SeqCst);
        Duration::from_millis(u64::try_from(ms).unwrap())
    }

    fn unix_ms(&self) -> i64 {
        self.time.now()
    }

    fn sleep(&self, wait: Duration) -> Sleep {
        let ms = i64::try_from(wait.as_millis()).unwrap().max(1);
        if ms >= READ_MS {
            self.held.fetch_add(1, Ordering::SeqCst);
            return Box::pin(std::future::pending());
        }
        self.waited_ms.fetch_add(ms, Ordering::SeqCst);
        Box::pin(async {})
    }
}

/// The clock of the census: each of its waits moves the test's clock, and at each 10 s that pass collect takes a step
/// before the census goes on. So the two roles take the budget in turns, as two processes do.
struct OfCensus {
    time: Manual,
    steps: mpsc::UnboundedSender<oneshot::Sender<()>>,
}

impl Clock for OfCensus {
    fn now(&self) -> Duration {
        Duration::from_millis(u64::try_from(self.time.now() - T0).unwrap())
    }

    fn unix_ms(&self) -> i64 {
        self.time.now()
    }

    fn sleep(&self, wait: Duration) -> Sleep {
        let to = self.time.now() + i64::try_from(wait.as_millis()).unwrap().max(1);
        Box::pin(pass(self.time.clone(), self.steps.clone(), to))
    }
}

/// The clock of the rounds: a round waits for the point of each of its checks, and collect goes on in that time.
impl chain::Clock for OfCensus {
    fn now_ms(&self) -> i64 {
        self.time.now()
    }

    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(pass(self.time.clone(), self.steps.clone(), at_ms))
    }
}

/// Moves `time` to `to`, with a step of collect at each 10 s on the way.
async fn pass(time: Manual, steps: mpsc::UnboundedSender<oneshot::Sender<()>>, to: i64) {
    loop {
        let next = (time.now().div_euclid(READ_MS) + 1) * READ_MS;
        if next > to {
            break;
        }
        time.set(next);
        let (done, ended) = oneshot::channel();
        steps.send(done).unwrap();
        ended.await.unwrap();
    }
    time.set(to.max(time.now()));
}

/// Collect at its most: at each step it opens connections to every relay until the table lets no more through, just
/// before it reads the budget and again after it.
struct Collect {
    budget: Budget,
    table: Table,
    clock: Arc<OfCollect>,
    urls: Vec<RelayUrl>,
}

impl Collect {
    async fn run(mut self, mut steps: mpsc::UnboundedReceiver<oneshot::Sender<()>>) {
        while let Some(done) = steps.recv().await {
            self.opens(Kind::Other).await;
            self.budget.read().await;
            self.opens(Kind::Other).await;
            done.send(()).unwrap();
        }
    }

    /// Opens all that the table lets through and counts it; how many they are.
    async fn opens(&mut self, kind: Kind) -> usize {
        for url in &self.urls {
            while opened(&self.table, &self.clock, url, kind).await {}
        }
        let mut n = 0;
        while let Ok(new) = self.budget.opened.try_recv() {
            self.budget.count(new).await;
            n += 1;
        }
        n
    }
}

/// Dials `url` once; `false`: the budget of the hour has no connection left for it.
async fn opened(table: &Table, clock: &OfCollect, url: &RelayUrl, kind: Kind) -> bool {
    let guard = Guard::default();
    let held = clock.held.load(Ordering::SeqCst);
    let mut dialed = pin!(dial(url, &guard, &Loopback, table, kind, 1 << 20));
    loop {
        tokio::select! {
            biased;
            d = &mut dialed => {
                assert!(d.is_ok());
                return true;
            }
            () = tokio::task::yield_now() => if clock.held.load(Ordering::SeqCst) > held {
                return false;
            }
        }
    }
}

/// `n` relays of one host, each a path of one replay address, `active` and `up`.
async fn one_host(db: &TempDb, n: usize) -> (Handle, Vec<RelayUrl>) {
    let paths = (0..n).map(|i| (At::Exact(format!("/r{i}")), i)).collect();
    let config = Config {
        corpus: Vec::new(),
        relays: n,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let net = Server::spawn_with_paths(config, vec![paths]).await.unwrap();
    let port = net.addr(0).port();
    let mut urls = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("ws://many.test:{port}/r{i}")).unwrap();
        db.store().relay_id(&url, "operator").await.unwrap();
        urls.push(url);
    }
    let up = "UPDATE relay SET health = 'up'";
    db.postgres().execute(up, &[]).await.unwrap();
    (net, urls)
}

async fn budget(db: &TempDb, time: &Manual, urls: &[RelayUrl]) -> (Budget, Table, Arc<OfCollect>) {
    let clock = Arc::new(OfCollect {
        time: time.clone(),
        waited_ms: AtomicI64::new(0),
        held: AtomicUsize::new(0),
    });
    let table = Table::with_cdn(clock.clone(), &NetMetrics::default(), CdnRanges::default());
    let board = Board::default();
    for (i, url) in (1..).zip(urls) {
        board.add(bigbrotr_core::RelayId(i), url.clone(), 0);
    }
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let budget = Budget::start(coordination, (table.clone(), 20), clock.clone(), board).await;
    (budget, table, clock)
}

async fn rows(db: &TempDb) -> Map<String, RelayStatus> {
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let rows = coordination.relay_statuses().await.unwrap();
    rows.into_iter().map(|l| (l.url, l.row)).collect()
}

// Property: collect opens at the pace that the census learned from its start on, and at the new one after its next
// read; with no row, and with one that no probe renewed for 24 h, at the key. Source of truth:
// docs/spec/collect.md#learned-pace; the gaps worked out by hand, ⌈4,000 / (3 × pace)⌉ ms at the key 20.
#[tokio::test]
async fn opens_at_the_learned_pace() {
    let db = TempDb::postgres_only().await;
    let time = Manual::new(T0);
    let learn = async |pace: i32, renewed: i64| {
        let sql = "INSERT INTO path_pace VALUES (1, to_timestamp($1::bigint / 1000.0), $2, 20, now(), NULL) \
                   ON CONFLICT (id) DO UPDATE SET at = excluded.at, pace = excluded.pace";
        db.postgres()
            .execute(sql, &[&renewed, &pace])
            .await
            .unwrap();
    };
    learn(2, T0).await;
    let (mut budget, table, _clock) = budget(&db, &time, &[]).await;
    let gap = |k: i64| {
        time.set(T0 + k * 60_000);
        let ip = |n| std::net::IpAddr::from([192, 0, 2, n]);
        table.try_open(ip(1)).unwrap();
        table.try_open(ip(2)).unwrap_err()
    };
    assert_eq!(gap(1), Duration::from_millis(667));
    learn(1, T0).await;
    budget.read().await;
    assert_eq!(gap(2), Duration::from_millis(1_334));
    learn(1, T0 - 86_400_000).await;
    budget.read().await;
    assert_eq!(gap(3), Duration::from_millis(67));
    db.postgres()
        .execute("DELETE FROM path_pace", &[])
        .await
        .unwrap();
    budget.read().await;
    assert_eq!(gap(4), Duration::from_millis(67));
}

mod host {
    use super::*;

    // Property: one replay host with 40 relays, both roles, 2 simulated hours: collect opens at every 10 s all that its
    // table lets through, just before and after its read, the census runs its rounds of 5 min, and in each UTC hour no
    // relay gets more than 12 connections and the host no more than 60, all of them in `conns_hour`. Neither role takes
    // it all: the census makes every check of its plan, 5 or 6 an hour at 7.5 h for 40 relays, with their first `GET`s
    // its part of 10. Source of truth: the upgrades and the `GET`s that each replay relay counted, the ceilings of
    // docs/spec/collect.md#limits, the part of docs/spec/census.md#host-part, `relay_status` read back. Race: both roles
    // take the budget between two reads of collect, and at the first instant of an hour. Hostile to the budget: a collect
    // whose every relay reconnects without end.
    #[tokio::test]
    async fn budget_enforced() {
        const SLICE: i64 = 300_000;
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 40).await;
        let time = Manual::new(T0);
        let (budget, table, clock) = budget(&db, &time, &urls).await;
        let (steps, asked) = mpsc::unbounded_channel();
        let collect = tokio::spawn(
            Collect {
                budget,
                table,
                clock,
                urls: urls.clone(),
            }
            .run(asked),
        );
        let clock = Arc::new(OfCensus {
            time: time.clone(),
            steps: steps.clone(),
        });
        let of_table: Arc<dyn Clock> = clock.clone();
        let census = Net::new(
            Guard::default(),
            Loopback,
            Table::with_cdn(of_table, &NetMetrics::default(), CdnRanges::default()),
            clock.clone(),
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            Duration::from_millis(200),
        )
        .in_role(true);
        let mut checks = Checks::new(&census, Installation::new(1), None);
        let store = db.store_as("census").await;
        let connections = || -> Vec<usize> {
            (0..urls.len())
                .map(|i| net.counters(i).http.len())
                .collect()
        };

        let mut before = vec![0; urls.len()];
        for hour in 0..2 {
            let from = T0 + hour * HOUR_MS;
            let mut of_census = 0;
            for started in (0..12).map(|k| from + k * SLICE) {
                let mut checked = checks
                    .round(&store, &*clock, started, started + SLICE)
                    .await
                    .unwrap();
                let made = |r: &&CheckRow| {
                    matches!(r.kind, CheckKind::Open | CheckKind::Nip11)
                        && r.status != CheckStatus::Skip
                };
                of_census += checked.rows.iter().filter(made).count();
                checks.settle(&store, &mut checked).await.unwrap();
                checks.stored(checked.seen);
                // The hour is read before its last instant ends: at the next one both roles open again.
                let end = (started + SLICE).min(from + HOUR_MS - 1);
                pass(time.clone(), steps.clone(), end).await;
            }
            let after = connections();
            let got: Vec<usize> = after.iter().zip(&before).map(|(a, b)| a - b).collect();
            let all: usize = got.iter().sum();
            assert!(got.iter().all(|&n| n <= PER_RELAY), "hour {hour}: {got:?}");
            assert!(all <= PER_HOST, "hour {hour}: {all}: {got:?}");
            // The budget is there to be used: what one role leaves the other takes.
            assert!(all >= PER_HOST - 1, "hour {hour}: {got:?}");
            assert_eq!(of_census, CENSUS_PER_HOST, "hour {hour}: {got:?}");
            assert_eq!(u32::try_from(of_census).unwrap(), host_part(true));
            let rows = rows(&db).await;
            for (url, n) in urls.iter().zip(&got) {
                let counted = rows.get(url.as_str()).map_or(0, |r| {
                    assert!(*n == 0 || r.hour_start == Some(at(from)), "{url}");
                    usize::try_from(r.conns_hour).unwrap()
                });
                if *n > 0 {
                    assert_eq!(counted, *n, "hour {hour}: {url}");
                }
            }
            before = after;
            pass(time.clone(), steps.clone(), from + HOUR_MS).await;
        }
        drop(steps);
        drop(checks);
        drop(census);
        drop(clock);
        collect.await.unwrap();
    }

    // Property: beside a census that opens its part, a history that asks all the time opens 20 of the 60 of a host, and
    // the sockets of live that drop after it at least 26 more: the two that the census can have opened since the last
    // read cost them no more. No hour passes 60. Source of truth: docs/spec/collect.md#limits ("The part of live"); the
    // connections of the replay relays.
    #[tokio::test]
    async fn live_after_a_history_that_asks() {
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 40).await;
        let time = Manual::new(T0);
        let census = Coordination::connect(&db.postgres_url()).await.unwrap();
        let (budget, table, clock) = budget(&db, &time, &urls).await;
        table.history_pool(8);
        let mut collect = Collect {
            budget,
            table,
            clock,
            urls: urls.clone(),
        };
        let mut history = 0;
        for k in 0..60 {
            time.set(T0 + k * READ_MS);
            // One connection of the census a minute, its 10 in the first 10 min.
            if k % 6 == 5 {
                let url = &urls[usize::try_from(k / 6).unwrap()];
                census.count_url(url, at(time.now())).await.unwrap();
            }
            history += collect.opens(Kind::Other).await;
            collect.budget.read().await;
        }
        assert_eq!(history, 20);
        let live = collect.opens(Kind::Live).await;
        assert!((26..=30).contains(&live), "{live}");
        let reached: usize = (0..40).map(|i| net.counters(i).upgrades.len()).sum();
        assert_eq!(reached, history + live);
        assert!(reached + CENSUS_PER_HOST <= PER_HOST, "{reached}");
    }

    // Property: a collect that starts in the hour after one that had opened 35 connections keeps the host at 60 with a
    // census that opens its part while the host has room: the new one opens 23, all but the 35 and the two that the
    // census can open before its next read, and the census those two. Source of truth: docs/spec/collect.md#limits (60 an
    // hour of all roles; collect counts max(what it read + 2, 10) for the others at a host); the connections of the replay
    // relays and `relay_status` read back.
    #[tokio::test]
    async fn restart_in_the_hour() {
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 40).await;
        let time = Manual::new(T0 + 60_000);
        let others = Coordination::connect(&db.postgres_url()).await.unwrap();
        for url in &urls[..35] {
            others.count_url(url, at(time.now())).await.unwrap();
        }
        let (budget, table, clock) = budget(&db, &time, &urls).await;
        let mut collect = Collect {
            budget,
            table,
            clock,
            urls: urls.clone(),
        };
        let mut opened = collect.opens(Kind::Other).await;
        let mut of_census = 0;
        for (k, url) in (0..).zip(&urls[..CENSUS_PER_HOST]) {
            time.set(T0 + 120_000 + k * READ_MS);
            let (_, host) = others.url_host(url, at(time.now())).await.unwrap().unwrap();
            if usize::try_from(host.conns_hour).unwrap() < PER_HOST {
                others.count_url(url, at(time.now())).await.unwrap();
                of_census += 1;
            }
            opened += collect.opens(Kind::Other).await;
            collect.budget.read().await;
            opened += collect.opens(Kind::Other).await;
        }
        let reached: usize = (0..40).map(|i| net.counters(i).upgrades.len()).sum();
        assert_eq!((opened, reached, of_census), (23, 23, 2));
        let rows = rows(&db).await;
        let counted: i32 = rows.values().map(|r| i32::from(r.conns_hour)).sum();
        assert_eq!(counted, 60);
    }

    // Property: a collect that starts in an hour in which other processes opened connections counts them before its
    // first dial: 10 of another role to one relay leave it none, as two more can be the census's; 12 leave none; and a
    // relay that comes after the start and has no row yet gets the nine that a relay gets beside the census. A count
    // that PostgreSQL refused is written at the next read. Source of truth: docs/spec/collect.md#limits (12 an hour, 3
    // of them the census's; collect counts max(what it read + 2, 3) for the others); the upgrades of the replay relays;
    // `conns_hour` read back. Restricted: PostgreSQL takes no connection at the count.
    #[tokio::test]
    async fn others_counted_before_the_first_dial() {
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 3).await;
        let time = Manual::new(T0 + 60_000);
        let others = Coordination::connect(&db.postgres_url()).await.unwrap();
        for (url, n) in [(&urls[0], 10), (&urls[1], 12)] {
            for _ in 0..n {
                others.count_url(url, at(time.now())).await.unwrap();
            }
        }
        let (mut budget, table, clock) = budget(&db, &time, &urls[..2]).await;
        // A relay that comes after the start, as the runner and its `Spawn` add it.
        budget
            .board
            .add(bigbrotr_core::RelayId(3), urls[2].clone(), 0);
        budget.told().tell([&urls[2]]);
        for url in &urls {
            while opened(&table, &clock, url, Kind::Other).await {}
        }
        let got = |i: usize| net.counters(i).upgrades.len();
        assert_eq!([got(0), got(1), got(2)], [0, 0, 9]);

        // The writes of the 9 connections fail once: the next read writes them.
        db.postgres()
            .batch_execute("ALTER TABLE relay_status RENAME COLUMN conns_hour TO away")
            .await
            .unwrap();
        while let Ok(new) = budget.opened.try_recv() {
            budget.count(new).await;
        }
        assert_eq!(budget.waiting.len(), 9);
        db.postgres()
            .batch_execute("ALTER TABLE relay_status RENAME COLUMN away TO conns_hour")
            .await
            .unwrap();
        budget.read().await;
        assert!(budget.waiting.is_empty());
        let rows = rows(&db).await;
        let counted = |i: usize| rows[urls[i].as_str()].conns_hour;
        assert_eq!([counted(0), counted(1), counted(2)], [10, 12, 9]);

        // The next hour starts with none of them, and a count of the hour before is dropped with it.
        time.set(T0 + HOUR_MS);
        budget.read().await;
        for url in &urls {
            while opened(&table, &clock, url, Kind::Other).await {}
        }
        assert_eq!([got(0), got(1), got(2)], [9, 9, 18]);
    }
}
