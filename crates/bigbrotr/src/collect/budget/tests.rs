//! The connection budget of collect beside the census on one clock that the test moves: the checks of the census are
//! those of its role, the dials of collect go through the table and the task of the role, and every connection reaches
//! a replay relay. The counts of the relays are the source of truth.
#![allow(clippy::unwrap_used)]

use std::collections::HashMap as Map;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicI64, Ordering};

use bigbrotr_census::checks::{Checks, Net};
use bigbrotr_census::installation::Installation;
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::pace::Pace;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::addr::{CdnRanges, Kind, Reach};
use bigbrotr_net::dial::{Dns, Guard, Resolve, dial};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{At, Config, Handle, Rate, Server};
use bigbrotr_store::chain;
use bigbrotr_store::pg::rows::relay_status::RelayStatus;
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::{CheckKind, CheckRow};

use super::*;
use crate::probe::{Host, admitted};

/// 2026-12-09 22:00:00 UTC: an hour boundary and a slice boundary.
const T0: i64 = 1_796_853_600_000;
const READ_MS: i64 = 10_000;
const MIN: i64 = 60_000;
const HOUR_MS: i64 = 60 * MIN;
/// The limits of docs/spec/collect.md#limits: the new connections of a relay, of which one comes back each 5 min, and
/// of a host, one each minute.
const PER_RELAY: usize = 12;
const PER_HOST: usize = 60;

struct Loopback;

impl Resolve for Loopback {
    async fn lookup(&self, _: &str) -> Result<Vec<IpAddr>, Dns> {
        Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
    }
}

type Sleep = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The clock of the table of collect: the budgets are at the test's clock. A wait ends at the next poll and moves only
/// the time of the turns of the address (about 1 s at most).
struct OfCollect {
    time: Manual,
    waited_ms: AtomicI64,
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
        self.waited_ms.fetch_add(ms.min(1_000), Ordering::SeqCst);
        Box::pin(tokio::task::yield_now())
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
    urls: Vec<RelayUrl>,
}

impl Collect {
    async fn run(mut self, mut steps: mpsc::UnboundedReceiver<oneshot::Sender<()>>) {
        while let Some(done) = steps.recv().await {
            self.opens(Kind::Live).await;
            self.budget.read().await;
            self.opens(Kind::Live).await;
            done.send(()).unwrap();
        }
    }

    /// Opens all that the table lets through and counts it; how many they are.
    async fn opens(&mut self, kind: Kind) -> usize {
        for url in &self.urls {
            while opened(&self.budget.table, url, kind).await {}
        }
        written(&mut self.budget).await
    }
}

/// Writes the changes of the table; how many they were.
async fn written(budget: &mut Budget) -> usize {
    let mut n = 0;
    while let Ok(new) = budget.changes.try_recv() {
        budget.write(new).await;
        n += 1;
    }
    n
}

/// Dials `url` once; `false`: its budget or that of its host has no connection left for it.
async fn opened(table: &Table, url: &RelayUrl, kind: Kind) -> bool {
    let guard = Guard::default();
    let mut dialed = pin!(dial(url, &guard, &Loopback, table, kind, 1 << 20));
    loop {
        tokio::select! {
            biased;
            d = &mut dialed => {
                assert!(d.is_ok());
                return true;
            }
            () = tokio::task::yield_now() => {
                if table.holding(url) || table.spent_until(url).is_some() {
                    return false;
                }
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

/// The budget of a role that starts: it knows no relay yet but by the rows.
async fn budget(db: &TempDb, time: &Manual) -> Budget {
    let clock = Arc::new(OfCollect {
        time: time.clone(),
        waited_ms: AtomicI64::new(0),
    });
    let table = Table::with_cdn(clock.clone(), &NetMetrics::default(), CdnRanges::default());
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    Budget::start(coordination, (table, 20), clock).await
}

// Property: collect opens at the pace that the census learned from its start on, and at the new one after its next
// read; with no row, and with one that no probe renewed for 24 h, at the key. Source of truth:
// docs/spec/collect.md#learned-pace; the gaps worked out by hand, ⌈4,000 / (3 × pace)⌉ ms at the key 20.
#[tokio::test]
async fn opens_at_the_learned_pace() {
    let db = TempDb::postgres_only().await;
    let time = Manual::new(T0);
    let learn = async |pace: i32, renewed: i64| {
        let sql = "INSERT INTO path_pace VALUES (1, to_timestamp($1::bigint / 1000.0), NULL, $2, 20, now(), NULL) \
                   ON CONFLICT (id) DO UPDATE SET at = excluded.at, pace = excluded.pace";
        db.postgres()
            .execute(sql, &[&renewed, &pace])
            .await
            .unwrap();
    };
    learn(2, T0).await;
    let mut budget = budget(&db, &time).await;
    let table = budget.table.clone();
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

// Property: collect hears from the row of the census that the network takes no new connection, and that it takes them
// again, also when that probe took the row away: the next read of the budgets holds the dials of history, and lets them
// go. Source of truth: docs/spec/collect.md#own-fault, the rows written here.
#[tokio::test]
async fn hears_of_a_broken_path() {
    let db = TempDb::postgres_only().await;
    let time = Manual::new(T0);
    let mut budget = budget(&db, &time).await;
    let table = budget.table.clone();
    let relay = canonical("wss://r.example.com").unwrap();
    let mut row = async |sql: &str, want: bool| {
        db.postgres().batch_execute(sql).await.unwrap();
        budget.read().await;
        assert_eq!(table.reach(&relay) == Reach::Wait, want, "{sql}");
    };
    let broken = |s: i64| {
        format!(
            "INSERT INTO path_pace (id, at, broken) VALUES (1, to_timestamp({}), 'all') \
             ON CONFLICT (id) DO UPDATE SET at = excluded.at, broken = excluded.broken",
            T0 / 1_000 + s
        )
    };
    row(&broken(-1), true).await;
    row(
        "UPDATE path_pace SET broken = NULL, at = at + interval '1 s'",
        false,
    )
    .await;
    row(&broken(1), true).await;
    row("DELETE FROM path_pace", false).await;
}

async fn rows(db: &TempDb) -> Map<String, RelayStatus> {
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let rows = coordination.relay_statuses().await.unwrap();
    rows.into_iter().map(|l| (l.url, l.row)).collect()
}

/// `conns_day` of each of `urls`, 0 with no row.
async fn counted(db: &TempDb, urls: &[RelayUrl]) -> Vec<usize> {
    let rows = rows(db).await;
    let of = |url: &RelayUrl| rows.get(url.as_str()).map_or(0, |r| r.conns_day);
    urls.iter()
        .map(|url| usize::try_from(of(url)).unwrap())
        .collect()
}

mod host {
    use super::*;

    // Property: one replay host with 40 relays, both roles, 2 simulated hours: each live socket of collect drops at once,
    // so at every 10 s collect opens all that its table lets through, just before and after its read; the census runs its
    // rounds of 5 min. The host gets its 60 connections and then one a minute, a relay its 12 and then one each 5 min,
    // and each of them is counted in its row. Collect does not take it all: the census makes every check of its plan in
    // each hour, 5 or 6 an hour at 7.5 h for 40 relays. Their `GET`s can be late, as the live socket that drops takes each
    // connection of its own relay that comes back. Source of truth: the upgrades and the `GET`s that each replay relay
    // counted, the budgets of docs/spec/collect.md#limits, the plan of docs/spec/census.md#host-part, `relay_status` read
    // back. Race: both roles take the budget between two reads of collect.
    #[tokio::test]
    async fn budget_enforced() {
        const SLICE: i64 = 300_000;
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 40).await;
        let time = Manual::new(T0);
        let budget = budget(&db, &time).await;
        budget.table.history_pool(8);
        let (steps, asked) = mpsc::unbounded_channel();
        let urls_of = urls.clone();
        let collect = tokio::spawn(
            Collect {
                budget,
                urls: urls_of,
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

        for hour in 0..2_u8 {
            let from = T0 + i64::from(hour) * HOUR_MS;
            let mut of_census = 0;
            for started in (0..12).map(|k| from + k * SLICE) {
                let mut checked = checks
                    .round(&store, &*clock, started, started + SLICE)
                    .await
                    .unwrap();
                let made =
                    |r: &&CheckRow| r.kind == CheckKind::Open && r.status != CheckStatus::Skip;
                of_census += checked.rows.iter().filter(made).count();
                checks.settle(&store, &mut checked).await.unwrap();
                checks.stored(checked.seen);
                // The hour is read before its last instant ends: at midnight the rows count another day.
                let end = (started + SLICE).min(from + HOUR_MS - 1);
                pass(time.clone(), steps.clone(), end).await;
            }
            let got = connections();
            let all: usize = got.iter().sum();
            let hours = usize::from(hour) + 1;
            // The census can take a connection of a relay that collect took since its last read.
            let of_relay = PER_RELAY * (1 + hours) + 1;
            assert!(got.iter().all(|&n| n <= of_relay), "hour {hour}: {got:?}");
            // The budget is there to be used: all but the one that live leaves the census and the one still to come.
            let of_host = PER_HOST * (1 + hours);
            assert!(
                (of_host - 3..=of_host).contains(&all),
                "hour {hour}: {all}: {got:?}"
            );
            assert!((5..=6).contains(&of_census), "hour {hour}: {of_census}");
            assert_eq!(counted(&db, &urls).await, got, "hour {hour}");
            pass(time.clone(), steps.clone(), from + HOUR_MS).await;
        }
        drop(steps);
        drop(checks);
        drop(census);
        drop(clock);
        collect.await.unwrap();
    }

    // Property: beside a census that opens one connection a minute, a history that asks all the time opens the first 30 of
    // a host and leaves live the rest: the sockets of live that drop after it open at once, all but the one that is the
    // census's and those that it opened since the last read. Source of truth: docs/spec/collect.md#limits ("The part of
    // live"); the connections of the replay relays.
    #[tokio::test]
    async fn live_after_a_history_that_asks() {
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 40).await;
        let time = Manual::new(T0);
        let census = Coordination::connect(&db.postgres_url()).await.unwrap();
        let budget = budget(&db, &time).await;
        budget.table.history_pool(8);
        let mut collect = Collect {
            budget,
            urls: urls.clone(),
        };
        let mut history = 0;
        for k in 0..60 {
            time.set(T0 + k * READ_MS);
            // Its 10 in the first 10 min.
            if k % 6 == 5 {
                let url = &urls[usize::try_from(k / 6).unwrap()];
                census.count_url(url, at(time.now())).await.unwrap();
            }
            history += collect.opens(Kind::Other).await;
            collect.budget.read().await;
        }
        assert_eq!(history, 30);
        let live = collect.opens(Kind::Live).await;
        assert!((28..=29).contains(&live), "{live}");
        let reached: usize = (0..40).map(|i| net.counters(i).upgrades.len()).sum();
        assert_eq!(reached, history + live);
    }

    // Property: a collect that starts beside others that took 35 connections of a host opens the 25 that are left, then
    // one a minute, and one that starts after it knows what it took: a restart gives no new budget. Source of truth:
    // docs/spec/collect.md#limits (60, one back each minute); the connections of the replay relays and `relay_status`
    // read back.
    #[tokio::test]
    async fn restart_gives_no_new_budget() {
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 40).await;
        let start = T0 + MIN;
        let time = Manual::new(start);
        let others = Coordination::connect(&db.postgres_url()).await.unwrap();
        for url in &urls[..35] {
            others.count_url(url, at(time.now())).await.unwrap();
        }
        let mut opened = 0;
        for (minute, left) in [(0, 25), (1, 1), (3, 2), (3, 0), (10, 7)] {
            time.set(start + minute * MIN);
            let mut collect = Collect {
                budget: budget(&db, &time).await,
                urls: urls.clone(),
            };
            let got = collect.opens(Kind::Other).await;
            assert_eq!(got, left, "minute {minute}");
            opened += got;
        }
        let reached: usize = (0..40).map(|i| net.counters(i).upgrades.len()).sum();
        assert_eq!((opened, reached), (35, 35));
        assert_eq!(counted(&db, &urls).await.iter().sum::<usize>(), 35 + 35);
    }

    // Property: six restarts of collect in 10 min, each of which opens the live socket of a relay and all the history that
    // its table lets through, beside a census that checks it 3 times, do not end live: each start opens its socket at once
    // but one, whose socket would come 100 s later; and a relay whose budget is spent to the last one gets the next within
    // 5 min, a time that the table names. Source of truth: docs/spec/collect.md#limits, by hand: the first five live
    // sockets, 5 of history and 3 of the census are the 12 and the one that is back after 5 min, and the next one is back
    // after 10 min.
    #[tokio::test]
    async fn restarts_do_not_end_live() {
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 1).await;
        let time = Manual::new(T0);
        let others = Coordination::connect(&db.postgres_url()).await.unwrap();
        let url = &urls[0];
        let mut at_once = Vec::new();
        for start in 0..7 {
            time.set(T0 + start * 100_000);
            let mut budget = budget(&db, &time).await;
            budget.table.history_pool(8);
            at_once.push(opened(&budget.table, url, Kind::Live).await);
            while opened(&budget.table, url, Kind::Other).await {}
            written(&mut budget).await;
            if start < 3 {
                others.count_url(url, at(time.now())).await.unwrap();
            }
        }
        assert_eq!(at_once, [true, true, true, true, true, false, true]);
        assert_eq!(net.counters(0).upgrades.len(), 6 + 5);
        let budget = budget(&db, &time).await;
        while opened(&budget.table, url, Kind::Live).await {}
        let table = &budget.table;
        let at_port = [net.addr(0)];
        let mut waits = pin!(table.admit(url, &at_port, Kind::Live));
        let until = loop {
            tokio::select! {
                biased;
                _ = &mut waits => panic!("a connection of a spent budget"),
                () = tokio::task::yield_now() => if let Some(until) = table.spent_until(url) {
                    break until;
                }
            }
        };
        assert!(until - time.now() <= 5 * MIN, "{until}");
        time.set(until);
        assert!(waits.await.is_ok());
    }

    // Property: four restarts of collect in 3 min leave live open on each relay, though history, before the first start and
    // after each, and a command that asks again and again take all that they may, and the census makes the check that is
    // due. Each relay gets its 12. Source of truth: docs/spec/collect.md#limits, "The last 5 of a relay", by hand: 6 of
    // history and 1 of the command leave 5, one for each start and one for the check.
    #[tokio::test]
    async fn four_restarts_leave_live_open() {
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 4).await;
        let time = Manual::new(T0);
        let others = Coordination::connect(&db.postgres_url()).await.unwrap();
        let here = Host {
            collects: true,
            ..Host::default()
        };
        let mut commands = Vec::new();
        for start in 0..=4 {
            time.set(T0 + start * MIN);
            let mut budget = budget(&db, &time).await;
            budget.table.history_pool(8);
            for url in &urls {
                if start > 0 {
                    let live = opened(&budget.table, url, Kind::Live).await;
                    assert!(live, "start {start}: {url}");
                }
                while opened(&budget.table, url, Kind::Other).await {}
            }
            written(&mut budget).await;
            for url in &urls {
                while admitted(&others, url, at(time.now()), here)
                    .await
                    .unwrap()
                    .is_ok()
                {
                    commands.push(start);
                }
                // The check of the census: one in 30 min.
                if start == 1 {
                    others.count_url(url, at(time.now())).await.unwrap();
                }
            }
        }
        assert_eq!(commands, [0; 4]);
        for i in 0..urls.len() {
            assert_eq!(net.counters(i).upgrades.len(), 6 + 4, "relay {i}");
        }
    }

    // Property: the pace of a host outlives collect: a start asks a host at the pace that the collect before it found, for
    // each relay of the host, and stays below the pace that the host refused until the end that was written; the screens of
    // the operator read the same row. Source of truth: docs/spec/collect.md#pace, the pace by hand: 18, halved twice.
    #[tokio::test]
    async fn pace_survives_a_restart() {
        let db = TempDb::new().await;
        let (_net, urls) = one_host(&db, 2).await;
        let time = Manual::new(T0);
        // Each relay has its row, as every relay that collect asked.
        let store = db.store();
        let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
        for url in &urls {
            let relay = store.relay_id(url, "operator").await.unwrap();
            let counted = coordination.count_connection(relay, at(T0)).await;
            counted.unwrap();
        }
        let first = budget(&db, &time).await;
        let table = first.table.clone();
        table.on_refused(&urls[0]);
        table.on_refused(&urls[0]);
        // A stop of collect writes what no tick has written yet.
        let (stop, stopped) = oneshot::channel();
        stop.send(()).unwrap();
        first.run(stopped).await;
        assert_eq!(table.paces(), []);

        time.set(T0 + MIN);
        let second = budget(&db, &time).await;
        let paces: Vec<u32> = urls.iter().map(|url| second.table.pace_of(url)).collect();
        assert_eq!(paces, [4, 4]);
        let (_, host) = coordination
            .url_host(&urls[1], at(time.now()))
            .await
            .unwrap()
            .unwrap();
        let pace = Pace {
            per_minute: 4,
            refused: Some((9, T0 + 24 * 60 * MIN)),
        };
        assert_eq!(host.pace, Some(pace));
    }

    // Property: a collect that starts beside other processes knows what they took before its first dial: 10 of another
    // role to one relay leave it 2, and 12 none; a relay that comes after the start and has no row yet gets its 12. A count
    // that PostgreSQL refused is written at the next read, also minutes later. Source of truth:
    // docs/spec/collect.md#limits; the upgrades of the replay relays; `conns_day` read back. Restricted: PostgreSQL
    // takes no count for 10 min.
    #[tokio::test]
    async fn others_counted_before_the_first_dial() {
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 3).await;
        let start = T0 + MIN;
        let time = Manual::new(start);
        let others = Coordination::connect(&db.postgres_url()).await.unwrap();
        for (url, n) in [(&urls[0], 10), (&urls[1], 12)] {
            for _ in 0..n {
                others.count_url(url, at(time.now())).await.unwrap();
            }
        }
        let mut budget = budget(&db, &time).await;
        let got = || [0, 1, 2].map(|i| net.counters(i).upgrades.len());
        let rename = async |from: &str, to: &str| {
            let sql = format!("ALTER TABLE relay_status RENAME COLUMN {from} TO {to}");
            db.postgres().batch_execute(&sql).await.unwrap();
        };
        rename("conns_full", "away").await;
        for (minute, dials) in [(0, [2, 0, 12]), (5, [3, 1, 13]), (10, [4, 2, 14])] {
            time.set(start + minute * MIN);
            for url in &urls {
                while opened(&budget.table, url, Kind::Other).await {}
            }
            assert_eq!(got(), dials, "minute {minute}");
            written(&mut budget).await;
            assert_eq!(budget.waiting.len(), dials.iter().sum::<usize>());
            budget.read().await;
        }
        rename("away", "conns_full").await;
        assert_eq!(counted(&db, &urls).await, [10, 12, 0]);
        budget.read().await;
        assert!(budget.waiting.is_empty());
        assert_eq!(counted(&db, &urls).await, [14, 14, 14]);
        budget.read().await;
        for url in &urls {
            assert!(!opened(&budget.table, url, Kind::Other).await, "{url}");
        }
        time.set(start + 15 * MIN);
        for url in &urls {
            assert!(opened(&budget.table, url, Kind::Other).await, "{url}");
            assert!(!opened(&budget.table, url, Kind::Other).await, "{url}");
        }
    }

    // Property: a relay that is down costs nothing of its budget: 30 dials in a row find nobody at its port, each is
    // counted as an attempt of the day, and its live socket opens at once when it is up again; also with a count that
    // PostgreSQL refused before its connection came back. Source of truth: docs/spec/collect.md#limits; `conns_full` and
    // `conns_day` by SQL.
    #[tokio::test]
    async fn a_relay_that_is_down_costs_nothing() {
        let db = TempDb::new().await;
        let (net, urls) = one_host(&db, 1).await;
        let time = Manual::new(T0);
        let mut budget = budget(&db, &time).await;
        budget.table.history_pool(8);
        let url = &urls[0];
        net.kill(0).await;
        let down = async |table: &Table| {
            let guard = Guard::default();
            let failed = dial(url, &guard, &Loopback, table, Kind::Live, 1 << 20).await;
            assert!(failed.is_err());
        };
        for _ in 0..30 {
            down(&budget.table).await;
        }
        assert_eq!(written(&mut budget).await, 60);
        assert_eq!(counted(&db, &urls).await, [30]);
        db.postgres()
            .batch_execute("ALTER TABLE relay_status RENAME COLUMN conns_full TO away")
            .await
            .unwrap();
        down(&budget.table).await;
        assert_eq!(written(&mut budget).await, 2);
        assert!(budget.waiting.is_empty());
        db.postgres()
            .batch_execute("ALTER TABLE relay_status RENAME COLUMN away TO conns_full")
            .await
            .unwrap();
        budget.read().await;
        let back: bool = db
            .postgres()
            .query_one(
                "SELECT s.conns_full <= $1 AND h.conns_full <= $1 FROM relay_status s, host h",
                &[&at(T0)],
            )
            .await
            .unwrap()
            .get(0);
        assert!(back, "a connection that reached nothing is still taken");
        net.restart(0).await.unwrap();
        for n in 0..PER_RELAY {
            assert!(opened(&budget.table, url, Kind::Live).await, "dial {n}");
        }
    }
}
