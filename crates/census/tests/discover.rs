//! Discovery by the census on the engines of compose.yaml, replay relays and raw HTTP servers on loopback
//! (docs/spec/census.md#sources, #validation, #scope): one database per test, the census user, names of a fixed
//! resolver, the time of the census on a clock that the test moves. The checks are SQL on `candidate`, `job` and
//! `events`, replay counters and the paths that a server got.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/clock.rs"]
mod clock;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_census::canary::Canary;
use bigbrotr_census::checks::Net;
use bigbrotr_census::discover::{
    Directory, HOST_URLS, JsonPath, MARKS, Options, Rejection, Report, pass, pass_in_reads,
};
use bigbrotr_census::metrics::CensusMetrics;
use bigbrotr_census::places::Places;
use bigbrotr_census::{Error, cycle};
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{EventId, Kind, RelayId};
use bigbrotr_net::addr::{Clock, Table};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::fetch::HttpUrl;
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{Config, Handle, Rate, Server, fixtures};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::discover::{Arrived, Cut, Entered, Events, candidate};
use bigbrotr_store::testkit::{Manual, TempDb};
use clock::{STILL, Virtual};
use futures_util::{StreamExt, stream};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// 2026-12-09 22:00:00 UTC: two hours before the next UTC day.
const T0: i64 = 1_796_853_600_000;
const MIN: i64 = 60_000;
const DAY: i64 = 1_440 * MIN;
/// The insert day of `T0`.
const TODAY: i64 = T0 / DAY;
/// A wait on an event that never comes fails the test here: a hang guard, never a measure.
const DEADLINE: Duration = Duration::from_secs(120);

#[derive(Clone, Default)]
struct Fixed(HashMap<String, Vec<IpAddr>>);

impl Resolve for Fixed {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        self.0.get(host).cloned().ok_or(Dns::NoName)
    }
}

/// A census run on `clock`, whose governor ticks are the ones that the test sends.
struct Run {
    store: Store,
    clock: Manual,
    metrics: CensusMetrics,
    ticks: mpsc::Sender<SystemTime>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), Error>>,
}

impl Run {
    async fn start(db: &TempDb, hosts: Fixed, options: Options, listed: Vec<RelayUrl>) -> Run {
        let clock = Manual::new(T0);
        let table_clock: Arc<dyn Clock> = Arc::new(Virtual::new(&clock));
        let net = Net::new(
            Guard::default(),
            hosts,
            Table::new(Arc::clone(&table_clock), &NetMetrics::default()),
            table_clock,
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            Duration::from_millis(200),
        );
        let store = db.store_as("census").await;
        let held = cycle::start(&store, &clock, STILL).await.unwrap();
        let metrics = CensusMetrics::default();
        let (stop, stopped) = oneshot::channel::<()>();
        let (ticks, ticked) = mpsc::channel(1);
        let (of_run, counted) = (clock.clone(), metrics.clone());
        let task = tokio::spawn(async move {
            cycle::run(
                &store,
                held,
                &net,
                Some(&listed),
                Places::default(),
                options,
                Canary::new(&[], &[], Box::new(|| Ok(Fixed::default()))),
                &of_run,
                &counted,
                ticked,
                async {
                    let _ = stopped.await;
                },
            )
            .await
        });
        Run {
            store: db.store_as("census").await,
            clock,
            metrics,
            ticks,
            stop,
            task,
        }
    }

    /// Moves the clock to `ms` and sends a tick: a pass is due 10 minutes after the first one, then an hour after
    /// each.
    async fn tick_at(&self, ms: i64) {
        self.clock.set(ms);
        let sent = self.ticks.send(SystemTime::now());
        let sent = tokio::time::timeout(DEADLINE, sent).await;
        assert!(matches!(sent, Ok(Ok(()))), "the run takes no tick");
    }

    /// Returns once the pass of `ms` has written its position in `job` and has freed the lock of discovery.
    async fn passed(&self, db: &TempDb, job: &str, ms: i64) {
        until("the pass has ended", async || {
            let at = position(db, job).await.map(|(_, at)| at);
            at == Some(ms) && self.store.discovery().await.unwrap().is_some()
        })
        .await;
    }

    fn capped(&self) -> (u64, u64) {
        let m = &self.metrics;
        (m.discover_capped.get(), m.discover_host_capped.get())
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(DEADLINE, self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let first = Instant::now();
    while !done().await {
        assert!(first.elapsed() < DEADLINE, "{what}: not in {DEADLINE:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// A stored event with the id 32 × `byte`, of 2020, that arrived in the insert day `ins`, with an epoch of its own, which
/// it returns; `tags` is a SQL expression.
async fn event(db: &TempDb, byte: u8, kind: u16, ins: i64, tags: &str, content: &str) -> i64 {
    let number = db
        .postgres()
        .query_one(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
             SELECT greatest($1, 1 + max(epoch), 1 + (SELECT max(epoch) FROM open_epoch)), 'import:9', now(), \
               $2::bigint::integer, 1, 0 FROM batch RETURNING epoch",
            &[&(ins * DAY), &ins],
        )
        .await
        .unwrap()
        .get(0);
    body(db, byte, kind, (ins, number), tags, content, "full").await;
    number
}

/// The rows of `event` in the record, at `level`, under the number `epoch`, which may still be open.
async fn body(
    db: &TempDb,
    byte: u8,
    kind: u16,
    (ins, epoch): (i64, i64),
    tags: &str,
    content: &str,
    level: &str,
) {
    let run = async |sql: String, values: &[&str]| {
        let query = values
            .iter()
            .fold(db.clickhouse().query(&sql), |q, v| q.bind(*v));
        query.execute().await.unwrap();
    };
    run(
        format!(
            "INSERT INTO by_arrival SELECT {epoch}, unhex(repeat('{byte:02x}', 8)), {kind}, 1600000000, \
             unhex(repeat('ee', 4))"
        ),
        &[],
    )
    .await;
    run(
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT {kind}, unhex(repeat('ee', 32)), 1600000000, unhex(repeat('{byte:02x}', 32)), \
               unhex(repeat('00', 64)), {tags}, ?, length(?), '{level}', {ins}"
        ),
        &[content, content],
    )
    .await;
}

/// Each lane of collect has acknowledged an epoch of the insert day `ins`: the days before it are closed.
async fn collected(db: &TempDb, ins: i64) {
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES ({ins}, 'live', now(), {ins}, 0, 0), \
             (1000000 + {ins}, 'bulk', now(), {ins}, 0, 0)"
        ))
        .await
        .unwrap();
}

/// The checkpoint of the job `name`: what is read, as JSON, and its time.
async fn position(db: &TempDb, name: &str) -> Option<(String, i64)> {
    db.postgres()
        .query_opt(
            "SELECT (checkpoint - 'at_ms')::text, (checkpoint->>'at_ms')::bigint FROM job WHERE name = $1",
            &[&name],
        )
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1)))
}

/// Every row that a pass can write, each with the transaction that wrote it.
async fn written_rows(db: &TempDb) -> String {
    db.postgres()
        .query_one(
            "SELECT concat((SELECT string_agg(concat(c.xmin, c::text), ';' ORDER BY url) FROM candidate AS c), '|', \
               (SELECT string_agg(concat(r.xmin, r::text), ';' ORDER BY id) FROM relay AS r), '|', \
               (SELECT string_agg(concat(j.xmin, j::text), ';' ORDER BY id) FROM job AS j))",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// The events that a pass read in the sources of the relay lists, the contacts and the monitors.
fn read(report: &Report) -> [u64; 3] {
    [0, 1, 2].map(|i| report.read[i].events)
}

/// The candidates whose URL is LIKE `like`.
async fn candidates(db: &TempDb, like: &str) -> BTreeSet<String> {
    db.postgres()
        .query("SELECT url FROM candidate WHERE url LIKE $1", &[&like])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// The row of `url` in `candidate` as JSON without `last_mentioned_at`, and `last_mentioned_at` in Unix ms.
async fn row(db: &TempDb, url: &str) -> Option<(String, i64)> {
    db.postgres()
        .query_opt(
            "SELECT (to_jsonb(c) - 'last_mentioned_at')::text, \
               (extract(epoch FROM last_mentioned_at) * 1000)::bigint FROM candidate c WHERE url = $1",
            &[&url],
        )
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1)))
}

fn urls(names: impl IntoIterator<Item = impl ToString>) -> BTreeSet<String> {
    names.into_iter().map(|n| n.to_string()).collect()
}

/// A pass that writes, as `relay discover` makes it.
async fn written(store: &Store, ms: i64) -> Report {
    let mut queue = store.discovery().await.unwrap().unwrap();
    let report = pass(store, Some(&mut queue), None, None, ms).await.unwrap();
    queue.close().await.unwrap();
    report
}

// Property: of an event with 10,000 `r` tags the first 100 URLs become candidates, and `discover_capped` is 1; 1,140
// random paths of one host give 50 candidates in a UTC day and 1,090 in `discover_host_capped`, also after a pass that
// reads the same paths in other events of that day; the next UTC day takes 50 of them more, when events name them
// again, and counts the 1,040 that are left. Source of truth: the two caps of docs/spec/census.md#sources and the
// arithmetic of this comment.
#[tokio::test]
async fn caps() {
    let db = TempDb::new().await;
    let many = "arrayMap(i -> ['r', concat('wss://h', toString(i), '.example.com')], range(10000))";
    event(&db, 0xa1, 10_002, TODAY, many, "").await;
    let lists = async |first_id: u8, ins: i64| {
        for k in 0..12 {
            let paths = format!(
                "arrayMap(i -> ['r', concat('wss://one.example.net/', lower(hex(sipHash64({k}, i))))], range(95))"
            );
            event(&db, first_id + k, 10_002, ins, &paths, "").await;
        }
    };
    lists(0x10, TODAY).await;
    let run = Run::start(&db, Fixed::default(), Options::default(), Vec::new()).await;
    run.passed(&db, "discover:event", T0).await;
    let first = urls((0..100).map(|i| format!("wss://h{i}.example.com")));
    assert_eq!(candidates(&db, "%.example.com").await, first);
    let paths = "wss://one.example.net/%";
    let kept = candidates(&db, paths).await;
    assert_eq!((kept.len(), run.capped()), (50, (1, 1_090)));

    lists(0x20, TODAY).await;
    run.tick_at(T0 + 10 * MIN).await;
    run.passed(&db, "discover:event", T0 + 10 * MIN).await;
    assert_eq!(candidates(&db, paths).await, kept);
    assert_eq!(run.capped(), (1, 1_090));

    lists(0x30, TODAY + 1).await;
    run.tick_at(T0 + 120 * MIN).await;
    run.passed(&db, "discover:event", T0 + 120 * MIN).await;
    assert_eq!(candidates(&db, paths).await.len(), 100);
    assert_eq!(run.capped(), (1, 2_130));
    assert_eq!(candidates(&db, "%.example.com").await, first);
    run.stop().await;
}

/// The peak of the resident memory of this process over `f`, above what it was before, in MiB.
async fn peak<T>(f: impl Future<Output = T>) -> (T, u64) {
    let status = |name: &str| -> u64 {
        let text = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = text.lines().find_map(|line| line.strip_prefix(name));
        let kb = line.unwrap().trim().trim_end_matches(" kB");
        kb.parse::<u64>().unwrap() / 1_024
    };
    let before = status("VmRSS:");
    // 5 sets the peak back to what the process holds now.
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let out = f.await;
    (out, status("VmHWM:").saturating_sub(before))
}

// Property: a pass holds nothing of what the passes before it found on the same day, however much that is: beside 60,000
// candidates of today with URLs of 2,000 characters, 120 MB that a stranger writes with 600 events, one that finds a
// new URL needs less than 32 MiB. Source of truth: the rows written here, and the peak that the kernel gives for this
// process.
#[tokio::test]
async fn a_pass_holds_nothing_of_the_day() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let rows = "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
                SELECT 'wss://h' || n || '.example.com/' || repeat('a', 1950), 'clearnet', $1, 'event', $1, 'waiting' \
                FROM generate_series(1, 60000) AS n";
    db.postgres().execute(rows, &[&at(T0 - MIN)]).await.unwrap();
    let list = "[['r', 'wss://new.example.com']]";
    event(&db, 1, 10_002, TODAY, list, "").await;
    let (report, mib) = peak(written(&store, T0)).await;
    assert_eq!(report.new.values().sum::<u64>(), 1);
    assert!(mib < 32, "{mib} MiB");
}

// Property: the cap of a host counts what it would with every URL of the day in memory: of the new URLs of a host a pass
// takes 50, less those that discovery entered on this UTC day from an event, a monitor or a directory and that are a
// candidate or a relay, whatever their scheme, port and path. A URL of the seed list, of the user, of an import or of
// yesterday counts in no cap, and the own URL is no candidate. A dry run gives the same numbers and writes nothing. With
// fewer marks than hosts and URLs no host passes its cap, and the report says that its numbers are upper bounds. Source
// of truth: docs/spec/census.md#sources, as a map of every URL over random days, written here.
#[tokio::test]
async fn the_cap_of_a_host_over_random_days() {
    use rand::rngs::StdRng;
    use rand::seq::{IndexedRandom, SliceRandom};
    use rand::{RngExt, SeedableRng};
    const DAYS: i64 = 8;
    let mut rng = StdRng::seed_from_u64(3038);
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let own = canonical("wss://own.example.com").unwrap();
    let cap = usize::try_from(HOST_URLS).unwrap();
    let mut byte = 0;
    for world in 0..DAYS {
        let (day, now) = (TODAY + world, T0 + world * DAY);
        // One name begins with another, and an address has colons of its own.
        let hosts = [
            format!("w{world}.example.com"),
            format!("w{world}.example.com.example.net"),
            format!("a.w{world}.example.com"),
            format!("8.8.4.{}", 10 + world),
            format!("[2606:4700::{:x}]", 16 + world),
        ];
        let url = |host: &str, n: usize| {
            let (scheme, port) =
                [("wss", ""), ("ws", ""), ("wss", ":7777"), ("ws", ":8080")][n % 4];
            let path = if n < 4 {
                String::new()
            } else {
                format!("/p{n}")
            };
            canonical(&format!("{scheme}://{host}{port}{path}")).unwrap()
        };
        let midnight = day * DAY;
        let mut rows = [Vec::new(), Vec::new()];
        let mut mentioned: Vec<(usize, String)> = Vec::new();
        // Per host: how many of today count in its cap, and how many of the named URLs are new.
        let (mut counted, mut unknown) = ([0; 5], [0; 5]);
        let mut known = 0;
        for (h, host) in hosts.iter().enumerate() {
            let stored = rng.random_range(0..90);
            for n in 0..stored {
                let sources = [
                    "event",
                    "nip66",
                    "directory:one",
                    "event",
                    "seed",
                    "operator",
                    "import:3",
                ];
                let source = *sources.choose(&mut rng).unwrap();
                let ms = *[midnight, now - 1, midnight - 1].choose(&mut rng).unwrap();
                let is_counted =
                    ms >= midnight && !["seed", "operator", "import:3"].contains(&source);
                counted[h] += usize::from(is_counted);
                rows[rng.random_range(0..2)].push((url(host, n).to_string(), at(ms), source));
            }
            let first = rng.random_range(0..=stored);
            let last = first + rng.random_range(0..130);
            known += stored.min(last) - first;
            unknown[h] = last - stored.min(last);
            mentioned.extend((first..last).map(|n| (h, url(host, n).to_string())));
        }
        for (rows, sql) in rows.iter().zip([
            "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
             SELECT u, 'clearnet', d, s, d, 'waiting' FROM unnest($1::text[], $2::timestamptz[], $3::text[]) AS t (u, d, s)",
            "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
             SELECT u, 1, 'clearnet', 'active', d, d, s FROM unnest($1::text[], $2::timestamptz[], $3::text[]) AS t (u, d, s)",
        ]) {
            let of: (Vec<&str>, Vec<SystemTime>, Vec<&str>) =
                rows.iter().map(|(url, at, source)| (url.as_str(), *at, *source)).collect();
            db.postgres().execute(sql, &[&of.0, &of.1, &of.2]).await.unwrap();
        }
        // A row that no rule of today would write counts for no host, and stops nothing.
        let odd = "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
                   VALUES ($1, 'clearnet', $2, 'event', $2, 'expired')";
        let url_of_none = format!("mailto:{world}");
        db.postgres()
            .execute(odd, &[&url_of_none, &at(midnight)])
            .await
            .unwrap();
        mentioned.shuffle(&mut rng);
        for named in mentioned.chunks(80) {
            // Each event names the own URL too, and some URLs of another one.
            let again = mentioned.sample(&mut rng, 10);
            let tags: Vec<String> = named
                .iter()
                .chain(again)
                .map(|(_, url)| url.as_str())
                .chain([own.as_str()])
                .map(|url| format!("['r', '{url}']"))
                .collect();
            byte += 1;
            let kind = *[1, 10_002].choose(&mut rng).unwrap();
            event(&db, byte, kind, day, &format!("[{}]", tags.join(", ")), "").await;
        }

        let since = Some(i32::try_from(day).unwrap());
        let taken = |h: usize| unknown[h].min(cap.saturating_sub(counted[h]));
        let dropped: BTreeMap<String, u64> = (0..hosts.len())
            .filter(|&h| unknown[h] > taken(h))
            .map(|h| {
                (
                    hosts[h].clone(),
                    u64::try_from(unknown[h] - taken(h)).unwrap(),
                )
            })
            .collect();
        let new: usize = (0..hosts.len()).map(taken).sum();
        let entered = async || {
            let sql = "SELECT url FROM candidate WHERE discovered_at = $1";
            let rows = db.postgres().query(sql, &[&at(now)]).await.unwrap();
            let mut of = [0; 5];
            for row in rows {
                let url: String = row.get(0);
                let h = mentioned.iter().find(|(_, named)| *named == url).unwrap().0;
                of[h] += 1;
            }
            of
        };
        let is_model = |report: &Report| {
            let number = |n: usize| u64::try_from(n).unwrap();
            assert_eq!(report.dropped, dropped, "{world}");
            assert_eq!(report.over, dropped.values().sum::<u64>(), "{world}");
            let of = (
                report.accepted,
                report.known,
                report.new.values().sum::<u64>(),
            );
            let model = (number(mentioned.len()), number(known), number(new));
            assert_eq!(of, model, "{world}");
            assert!(!report.upper_bounds, "{world}");
        };
        let dry = pass_in_reads(&store, None, Some(&own), since, now, (3, MARKS)).await;
        is_model(&dry.unwrap());
        assert_eq!(entered().await, [0; 5], "{world}");

        let marks = if world % 2 == 0 { MARKS } else { 3 };
        let mut queue = store.discovery().await.unwrap().unwrap();
        let report =
            pass_in_reads(&store, Some(&mut queue), Some(&own), since, now, (3, marks)).await;
        queue.close().await.unwrap();
        let (report, entered) = (report.unwrap(), entered().await);
        if marks == MARKS {
            is_model(&report);
            assert_eq!(entered, std::array::from_fn(taken), "{world}");
        } else {
            assert!(report.upper_bounds, "{world}");
            assert!(
                (0..hosts.len()).all(|h| entered[h] <= taken(h)),
                "{world}: {entered:?}"
            );
        }
    }
    assert!(candidates(&db, own.as_str()).await.is_empty());
}

// Property: an import that a person stopped, its job row `running` and its lock free, stops no discovery pass, as
// `census` or as `reader`, the login of `relay discover`: neither may read `system.processes`. With an open number of
// it, whose insert can still land, a pass takes no link of a day that the import can still write: none from the day of
// its last acknowledged block on. With no open number a pass takes the links of each day that has ended. Source of
// truth: docs/spec/statistics.md#day-job, docs/spec/census.md#sources, and the insert days written here.
#[tokio::test]
async fn cut_import_stops_no_pass() {
    let db = TempDb::new().await;
    let (census, reader) = (
        db.store_as("census").await,
        db.store_as(&db.reader().await).await,
    );
    for ago in 0..4 {
        let tags = format!("[['r', 'wss://d{ago}.example.com']]");
        event(&db, 0xa0 + ago, 1, TODAY - i64::from(ago), &tags, "").await;
    }
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO job (name, state) VALUES ('import:1', 'running'); \
             INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES (1, 'import:1', now(), {}, 1, 1); \
             INSERT INTO open_epoch (epoch, writer) VALUES (2, 'import:1')",
            TODAY - 2
        ))
        .await
        .unwrap();
    let new = |n| BTreeMap::from([(Network::Clearnet, n)]);

    let dry = pass(&reader, None, None, None, T0).await.unwrap();
    assert_eq!(dry.new, new(1));
    assert_eq!(written(&census, T0).await.new, new(1));
    let entered = async || candidates(&db, "%.example.com").await;
    assert_eq!(entered().await, urls(["wss://d3.example.com"]));

    let release = "DELETE FROM open_epoch";
    db.postgres().batch_execute(release).await.unwrap();
    let dry = pass(&reader, None, None, None, T0).await.unwrap();
    assert_eq!(dry.new, new(2));
    assert_eq!(written(&census, T0).await.new, new(2));
    let ended = (1..4).map(|ago| format!("wss://d{ago}.example.com"));
    assert_eq!(entered().await, urls(ended));
}

// Property: an event of 2020 that arrived today is read today, and its URL is a candidate with the source `event` and
// the id of the event; another event of that day that names it changes no row, and one of another day moves
// `last_mentioned_at` alone; a link in a tag of another kind is read once its insert day has closed; the position of the
// lists is the last epoch, that of the links the last closed day. An expired candidate mentioned before the time that
// its last attempt set stays `expired`, and one mentioned at that time, 30 days after it expired, is `waiting` and due,
// its attempts kept. The URL of an import placeholder is refused, and its relay row
// stays as it was. Source of truth: docs/spec/census.md#sources and #validation; the rows read here with SQL.
#[tokio::test]
async fn insert_day_position() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let pg = db.postgres();
    pg.batch_execute(
        "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
         VALUES ('import:old', 1, 'import', 'dormant', now(), now(), 'import:1')",
    )
    .await
    .unwrap();
    collected(&db, TODAY).await;
    let (old, link) = ("wss://old.example.com", "wss://link.example.com");
    let tags = format!("[['r', '{old}'], ['r', 'import:old']]");
    // Two copies of it, not merged yet: it is one event.
    db.clickhouse()
        .query("SYSTEM STOP MERGES events")
        .execute()
        .await
        .unwrap();
    for _ in 0..2 {
        event(&db, 0xa1, 10_002, TODAY, &tags, "").await;
    }
    let last = event(&db, 0xa2, 1, TODAY, &format!("[['r', '{link}']]"), "").await;

    let report = written(&store, T0).await;
    assert_eq!(report.new, BTreeMap::from([(Network::Clearnet, 1)]));
    assert_eq!(report.rejected, BTreeMap::from([(Rejection::BadScheme, 1)]));
    let read = &report.read[0];
    assert_eq!(read.source, Events::RelayLists);
    assert_eq!((read.events, read.urls, read.distinct), (1, 2, 2));
    let (first, mentioned) = row(&db, old).await.unwrap();
    let json: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(
        (&json["discovered_source"], &json["discovered_from"]),
        (&"event".into(), &format!("\\x{}", "a1".repeat(32)).into())
    );
    assert_eq!((mentioned, row(&db, link).await), (T0, None));
    let epoch = |number: i64| format!("{{\"epoch\": {number}}}");
    let read_to = Some((epoch(last), T0));
    assert_eq!(position(&db, "discover:event").await, read_to);
    assert_eq!(position(&db, "discover:links").await, None);

    event(&db, 0xa4, 10_002, TODAY, &tags, "").await;
    let report = written(&store, T0 + 10 * MIN).await;
    assert_eq!((report.known, report.new), (1, BTreeMap::new()));
    assert_eq!(row(&db, old).await, Some((first.clone(), T0)));
    assert_eq!(candidates(&db, "%").await, urls([old]));

    // The day closes.
    collected(&db, TODAY + 1).await;
    let last = event(&db, 0xa5, 10_002, TODAY + 1, &tags, "").await;
    let next = T0 + DAY;
    written(&store, next).await;
    assert_eq!(candidates(&db, "%").await, urls([old, link]));
    assert_eq!(row(&db, old).await, Some((first, next)));
    for (job, read) in [
        ("discover:event", epoch(last)),
        ("discover:links", format!("{{\"ins\": {TODAY}}}")),
    ] {
        assert_eq!(position(&db, job).await, Some((read, next)), "{job}");
    }

    // As the last attempt of the ladder leaves it (`attempt_ladder` of validate.rs).
    let due = next + 30 * DAY;
    pg.execute(
        "UPDATE candidate SET status = 'expired', attempts = 5, next_attempt_at = $2 WHERE url = $1",
        &[&old, &at(due)],
    )
    .await
    .unwrap();
    let status = async || {
        let row = pg
            .query_one(
                "SELECT status, attempts, (extract(epoch FROM next_attempt_at) * 1000)::bigint, \
                   (extract(epoch FROM last_mentioned_at) * 1000)::bigint FROM candidate WHERE url = $1",
                &[&old],
            )
            .await
            .unwrap();
        let of: (String, i16, i64, i64) = (row.get(0), row.get(1), row.get(2), row.get(3));
        of
    };
    let tags = format!("[['r', '{old}']]");
    event(&db, 0xa3, 10_002, TODAY + 31, &tags, "").await;
    written(&store, due - 1).await;
    assert_eq!(status().await, ("expired".into(), 5, due, due - 1));
    event(&db, 0xa6, 10_002, TODAY + 31, &tags, "").await;
    written(&store, due).await;
    assert_eq!(status().await, ("waiting".into(), 5, due, due));

    let placeholder = pg
        .query_one(
            "SELECT state, last_mentioned_at IS NULL FROM relay WHERE url = 'import:old'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!((placeholder.get(0), placeholder.get(1)), ("dormant", true));
}

// Property: a pass reads each event that arrived once. The next pass, with nothing new, reads no source and writes no
// row. A pass takes no event of an epoch that is not acknowledged, nor of one after it, and the next pass after the
// acknowledgement takes both: a lane of collect holds a lower number than an epoch of another writer that ended before
// it. While both lanes hold a number, a pass ends below the lower one, so the acknowledgement of one lane shows no row of
// the other. A relay that is mentioned twice in a day is written once. Source of truth: docs/spec/census.md#sources,
// docs/spec/flow.md#epoch-number and the events counted here.
#[tokio::test]
async fn each_arrival_is_read_once() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let pg = db.postgres();
    let known = "wss://known.example.com";
    pg.batch_execute(&format!(
        "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
         VALUES ('{known}', 1, 'clearnet', 'active', now(), now(), 'operator')"
    ))
    .await
    .unwrap();
    let list = |name: &str| format!("[['r', 'wss://{name}.example.com'], ['r', '{known}']]");
    event(&db, 1, 10_002, TODAY - 1, &list("a"), "").await;
    event(&db, 2, 3, TODAY, "[]", r#"{"wss://b.example.com": {}}"#).await;
    let seen = "[['d', 'wss://c.example.com']]";
    let third = event(&db, 3, 30_166, TODAY, seen, "").await;
    let report = written(&store, T0).await;
    assert_eq!((read(&report), report.known), ([1, 1, 1], 1));
    let of = |names: &str| urls(names.chars().map(|c| format!("wss://{c}.example.com")));
    assert_eq!(candidates(&db, "%").await, of("abc"));

    let rows = written_rows(&db).await;
    let report = written(&store, T0 + 10 * MIN).await;
    assert_eq!((report.days, read(&report)), (None, [0; 3]));
    assert_eq!(written_rows(&db).await, rows);

    let open = third + 1;
    let take = "INSERT INTO open_epoch (epoch, writer) VALUES ($1, $2)";
    pg.execute(take, &[&open, &"bulk"]).await.unwrap();
    body(&db, 4, 10_002, (TODAY, open), &list("d"), "", "full").await;
    let after = event(&db, 5, 10_002, TODAY, &list("e"), "").await;
    assert_eq!(after, open + 1);
    // The number below that of the other lane has no row, so the next pass ends at a number that no epoch has.
    let live = after + 2;
    pg.execute(take, &[&live, &"live"]).await.unwrap();
    body(&db, 6, 10_002, (TODAY, live), &list("f"), "", "full").await;
    assert_eq!(event(&db, 7, 10_002, TODAY, &list("g"), "").await, live + 1);
    let report = written(&store, T0 + 20 * MIN).await;
    assert_eq!((report.days, read(&report)), (None, [0; 3]));
    assert_eq!(written_rows(&db).await, rows);

    let acknowledge = async |number: i64, lane: &str| {
        pg.batch_execute(&format!(
            "DELETE FROM open_epoch WHERE epoch = {number}; \
             INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES ({number}, '{lane}', now(), {TODAY}, 1, 0)"
        ))
        .await
        .unwrap();
    };
    acknowledge(open, "bulk").await;
    let mentioned = async || -> String {
        let sql = "SELECT concat(xmin, relay::text) FROM relay";
        pg.query_one(sql, &[]).await.unwrap().get(0)
    };
    let relay = mentioned().await;
    let report = written(&store, T0 + 30 * MIN).await;
    assert_eq!((read(&report), report.known), ([2, 0, 0], 1));
    assert_eq!(candidates(&db, "%").await, of("abcde"));
    assert_eq!(mentioned().await, relay);

    acknowledge(live, "live").await;
    let report = written(&store, T0 + 40 * MIN).await;
    assert_eq!((read(&report), report.known), ([2, 0, 0], 1));
    assert_eq!(candidates(&db, "%").await, of("abcdefg"));

    event(&db, 8, 10_002, TODAY + 1, &list("h"), "").await;
    let report = written(&store, T0 + 150 * MIN).await;
    assert_eq!((read(&report), report.known), ([1, 0, 0], 1));
    assert_ne!(mentioned().await, relay);
}

// Property: a pass that stops in the second of two insert days goes on after the first one, and enters what the cut read
// did not. Where `by_arrival` cannot tell what is new, a pass reads the whole insert days from that of its position on, and
// lacks no event: while a rebuild has emptied the table, and with a position before the days that it holds. After that
// it reads by arrival again. Source of truth: docs/spec/census.md#sources, docs/spec/data.md#arrival-window, and the
// events written here.
#[tokio::test]
async fn a_pass_goes_on_from_its_position() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let pg = db.postgres();
    let list = |name: &str| format!("[['r', 'wss://{name}.example.com']]");
    let of = |names: &str| urls(names.chars().map(|c| format!("wss://{c}.example.com")));
    event(&db, 1, 10_002, TODAY - 3, &list("a"), "").await;
    written(&store, T0 - 3 * DAY).await;

    let second = event(&db, 2, 10_002, TODAY - 2, &list("b"), "").await;
    event(&db, 3, 10_002, TODAY - 1, &list("c"), "").await;
    pg.batch_execute(
        "CREATE FUNCTION cut() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RAISE EXCEPTION ''cut''; END'; \
         CREATE TRIGGER cut BEFORE INSERT ON candidate FOR EACH ROW WHEN (NEW.url LIKE '%//c.%') EXECUTE FUNCTION cut()",
    )
    .await
    .unwrap();
    let mut queue = store.discovery().await.unwrap().unwrap();
    let cut = pass(&store, Some(&mut queue), None, None, T0 - DAY).await;
    assert!(cut.is_err());
    queue.close().await.unwrap();
    assert_eq!(candidates(&db, "%").await, of("ab"));
    let (read_to, _) = position(&db, "discover:event").await.unwrap();
    let epoch: serde_json::Value = serde_json::from_str(&read_to).unwrap();
    assert!((second..(TODAY - 1) * DAY).contains(&epoch["epoch"].as_i64().unwrap()));
    pg.batch_execute("DROP TRIGGER cut ON candidate")
        .await
        .unwrap();
    let report = written(&store, T0 - DAY).await;
    assert_eq!((report.known, read(&report)), (0, [1, 0, 0]));
    assert_eq!(candidates(&db, "%").await, of("abc"));

    event(&db, 4, 10_002, TODAY - 1, &list("d"), "").await;
    event(&db, 5, 10_002, TODAY, &list("e"), "").await;
    let empty = async |sql: &str| {
        let ch = db.clickhouse();
        ch.query("TRUNCATE TABLE by_arrival")
            .execute()
            .await
            .unwrap();
        pg.batch_execute(sql).await.unwrap();
    };
    empty(
        "INSERT INTO derived (tbl, done_ins, state, updated) VALUES ('by_arrival', 0, 'rebuilding', now())",
    )
    .await;
    let report = written(&store, T0).await;
    assert_eq!((report.known, read(&report)), (1, [3, 0, 0]));
    assert_eq!(candidates(&db, "%").await, of("abcde"));

    // The weeks up to tomorrow are gone.
    event(&db, 6, 10_002, TODAY + 1, &list("f"), "").await;
    empty(&format!(
        "UPDATE derived SET state = 'ok', rolled = {}",
        TODAY + 1
    ))
    .await;
    let report = written(&store, T0 + DAY).await;
    assert_eq!(read(&report), [2, 0, 0]);
    assert_eq!(candidates(&db, "%").await, of("abcdef"));

    event(&db, 7, 10_002, TODAY + 3, &list("g"), "").await;
    let report = written(&store, T0 + 3 * DAY).await;
    assert_eq!(read(&report), [2, 0, 0]);
    event(&db, 8, 10_002, TODAY + 3, &list("h"), "").await;
    let report = written(&store, T0 + 3 * DAY).await;
    assert_eq!(read(&report), [1, 0, 0]);
    assert_eq!(candidates(&db, "%").await, of("abcdefgh"));
}

// Property: a pass reads each event that arrived, whatever its insert day: a richer body, which keeps the first insert day
// of its id, and the body of a cut epoch that collect completed days later, with no `batch` row. Each counts once. Source
// of truth: docs/spec/data.md#events (`ins`), docs/spec/flow.md#epoch-number, the events written here.
#[tokio::test]
async fn a_body_of_an_older_day_is_read() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let list = |name: &str| format!("[['r', 'wss://{name}.example.com']]");
    let of = |names: &str| urls(names.chars().map(|c| format!("wss://{c}.example.com")));
    event(&db, 1, 10_002, TODAY - 5, &list("a"), "").await;
    written(&store, T0 - 5 * DAY).await;

    let number = TODAY * DAY;
    let cut = (TODAY - 6, number - 2);
    body(&db, 2, 10_002, cut, &list("b"), "", "full").await;
    let richer = (TODAY - 9, number - 1);
    body(&db, 3, 10_002, richer, &list("c"), "", "full").await;
    assert_eq!(event(&db, 4, 10_002, TODAY, &list("d"), "").await, number);
    let report = written(&store, T0).await;
    assert_eq!((read(&report), report.known), ([3, 0, 0], 0));
    assert_eq!(candidates(&db, "%").await, of("abcd"));
}

// Property: the read of every insert day comes only when an event that arrived is missing. A body whose level holds no URL
// is there, so it asks for none; its richer copy beside it gives its URLs. Source of truth: the levels of
// docs/spec/data.md#levels; the statements in `system.query_log`: a count and a read, and one read more for an older day.
#[tokio::test]
async fn a_body_with_no_url_is_not_missing() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let map = r#"{"wss://contact.example.com":{}}"#;
    let day = i32::try_from(TODAY).unwrap();
    let bodies = [
        (1, TODAY, "", "lean", (0, 0)),
        (1, TODAY, map, "full", (1, 1)),
        (2, TODAY - 9, map, "full", (1, 1)),
    ];
    for ((byte, ins, content, level, want), epoch) in bodies.into_iter().zip(1..) {
        let number = (ins, i64::try_from(epoch).unwrap());
        body(&db, byte, 3, number, "[]", content, level).await;
        let arrived = Arrived {
            days: (day, day),
            epochs: Some((epoch - 1, epoch)),
        };
        let of = [Events::RelayLists, Events::Contacts, Events::Monitors];
        let cuts = store.arrived_of(&of, arrived, 9).await.unwrap();
        let every = Cut {
            events: Some(1),
            ..Cut::all(Events::Contacts, arrived)
        };
        assert_eq!(cuts, [every], "{epoch}");
        let found = store.mentions(&every).await.unwrap().unwrap();
        assert_eq!((found.events, found.urls), want, "{epoch}");
    }
    let statements: Vec<String> = db
        .query_log(
            "SELECT query_id FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
               AND startsWith(query_id, concat('bulk:', current_database, ':discover.'))",
            7,
        )
        .await;
    assert_eq!(statements.len(), 7, "{statements:?}");
}

// Property: a pass reads `by_arrival` once to count what arrived for the lists, the contacts and the monitors together,
// and once more for each of them that got an event; with nothing new it does not read it. Source of truth: the events
// written here, and the statements in `system.query_log`.
#[tokio::test]
async fn one_count_for_every_source() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let list = |name: &str| format!("[['r', 'wss://{name}.example.com']]");
    let monitor = |name: &str| format!("[['d', 'wss://{name}.example.com']]");
    let of = |names: &str| urls(names.chars().map(|c| format!("wss://{c}.example.com")));
    // With no position yet the first pass reads whole days.
    event(&db, 1, 10_002, TODAY, &list("a"), "").await;
    let mut passes = vec![(written(&store, T0).await, [1, 0, 0])];
    event(&db, 2, 10_002, TODAY, &list("b"), "").await;
    event(&db, 3, 3, TODAY, "[]", r#"{"wss://c.example.com": {}}"#).await;
    event(&db, 4, 30_166, TODAY, &monitor("d"), "").await;
    passes.push((written(&store, T0 + 10 * MIN).await, [1, 1, 1]));
    event(&db, 5, 30_166, TODAY, &monitor("e"), "").await;
    passes.push((written(&store, T0 + 20 * MIN).await, [0, 0, 1]));
    event(&db, 6, 1, TODAY, "[]", "a note").await;
    passes.push((written(&store, T0 + 30 * MIN).await, [0; 3]));
    passes.push((written(&store, T0 + 40 * MIN).await, [0; 3]));
    for (report, want) in passes {
        assert_eq!(read(&report), want);
    }
    assert_eq!(candidates(&db, "%").await, of("abcde"));
    // The three kinds: a count and three reads; one kind: a count and a read; a note alone: a count; nothing: none.
    let statements: Vec<String> = db
        .query_log(
            "SELECT query_id FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
               AND startsWith(query_id, concat('bulk:', current_database, ':discover.')) \
               AND position(query, 'by_arrival') > 0",
            7,
        )
        .await;
    assert_eq!(statements.len(), 7, "{statements:?}");
}

/// An event that `made` puts into the record: its URL is `wss://n<n>.example.com`.
struct Made {
    kind: u16,
    author: [u8; 32],
    created_at: u64,
    id: [u8; 32],
    ins: i64,
}

/// Writes `events` into `events`, every third one a second time as a poorer copy, and into `by_arrival`, each under a
/// number of its own from 1 on.
async fn made(db: &TempDb, events: &[Made]) {
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let rows = |of: &dyn Fn(usize, &Made) -> Option<String>| {
        let rows: Vec<String> = events
            .iter()
            .enumerate()
            .filter_map(|(n, e)| of(n, e))
            .collect();
        rows.join(", ")
    };
    let body = |level: &'static str, each: usize| {
        let rows = rows(&|n, e| {
            let (author, id) = (hex(&e.author), hex(&e.id));
            let row = format!(
                "({}, '{author}', {}, '{id}', {}, {n})",
                e.kind, e.created_at, e.ins
            );
            (n % each == 0).then_some(row)
        });
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT k, unhex(a), t, unhex(i), unhex(repeat('00', 64)), [['r', url], ['d', url]], \
               concat('{{\"', url, '\":1}}'), 0, '{level}', d FROM \
             (SELECT *, concat('wss://n', toString(n), '.example.com') AS url FROM \
              values('k UInt16, a String, t UInt64, i String, d UInt16, n UInt32', {rows}))"
        )
    };
    let arrived = rows(&|n, e| {
        let (pk4, id8) = (hex(&e.author[..4]), hex(&e.id[..8]));
        Some(format!(
            "({}, '{id8}', {}, {}, '{pk4}')",
            n + 1,
            e.kind,
            e.created_at
        ))
    });
    let arrived = format!(
        "INSERT INTO by_arrival SELECT n, unhex(i), k, t, unhex(a) FROM \
         values('n UInt64, i String, k UInt16, t UInt64, a String', {arrived})"
    );
    if !events.is_empty() {
        for sql in [body("full", 1), body("lean", 3), arrived] {
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
    }
}

// Property: whatever the size of a read, the reads of what arrived, by whole day and by number, take each event once
// and no other, and none holds more events than its size: with many events of one author in one second, authors and ids
// that share their first bytes or are all 00 or ff, times at both ends, copies that are not merged, a day with one
// event or none, and bodies of an older day. A read of arrivals that is left for another pass lacks none of its events.
// Source of truth: the random events written here, by the rule of each source.
#[tokio::test]
async fn each_event_is_in_one_read() {
    use rand::rngs::StdRng;
    use rand::seq::IndexedRandom;
    use rand::{RngExt, SeedableRng};
    let seed: u64 = rand::random();
    let mut of = StdRng::seed_from_u64(seed);
    let day = i32::try_from(TODAY).unwrap();
    for round in 0..8 {
        let db = TempDb::new().await;
        let store = db.store_as("census").await;
        let mut twin = [0x9b; 32];
        twin[31] = 1;
        let authors = [
            [0; 32],
            [0x9b; 32],
            [0x9b; 32],
            twin,
            [0xff; 32],
            of.random(),
        ];
        let number = [0, 1]
            .get(round)
            .copied()
            .unwrap_or_else(|| of.random_range(2..90));
        // `by_arrival` has 8 bytes of an id, so ids that share more of them are read by whole day alone.
        let shared = if round % 2 == 0 { 31 } else { 7 };
        let events: Vec<Made> = (0..number)
            .map(|n: u8| {
                let mut id: [u8; 32] = of.random();
                if let byte @ (0 | 0xff) = *[0, 0xff, 1, 1].choose(&mut of).unwrap() {
                    id[..shared].fill(byte);
                    id[shared] = n;
                }
                Made {
                    kind: *[0, 1, 1, 3, 3, 10_002, 10_002, 10_002, 30_166, 65_535]
                        .choose(&mut of)
                        .unwrap(),
                    author: *authors.choose(&mut of).unwrap(),
                    created_at: *[1_600_000_000, 1_600_000_000, 1_600_000_001, 0, u64::MAX]
                        .choose(&mut of)
                        .unwrap(),
                    id,
                    ins: TODAY - *[0, 0, 0, 0, 1].choose(&mut of).unwrap(),
                }
            })
            .collect();
        made(&db, &events).await;
        let last = u64::try_from(events.len()).unwrap();
        let from = of.random_range(0..=last / 2);
        for epochs in [None, Some((from, last))] {
            if epochs.is_some() && shared > 7 && number > 1 {
                continue;
            }
            let arrived = Arrived {
                days: (day, day),
                epochs,
            };
            for source in [
                Events::RelayLists,
                Events::Contacts,
                Events::Monitors,
                Events::Links,
            ] {
                let is_of = |kind| match source {
                    Events::RelayLists => kind == 10_002,
                    Events::Contacts => kind == 3,
                    Events::Monitors => kind == 30_166,
                    Events::Links => kind != 10_002 && kind != 30_166,
                };
                let mut want = BTreeSet::new();
                for (n, e) in (0_u64..).zip(&events) {
                    let is_new = epochs.map_or(e.ins == TODAY, |(after, _)| n >= after);
                    if is_of(e.kind) && is_new {
                        want.insert(format!("wss://n{n}.example.com"));
                    }
                }
                let most = *[1, 2, 7, 40, 1_000].choose(&mut of).unwrap();
                let at = format!("seed {seed}, round {round}, {arrived:?}, {source:?}, {most}");
                let cuts = store.arrived_of(&[source], arrived, most).await.unwrap();
                let (mut events, mut found, mut of_cuts) = (0, Vec::new(), Vec::new());
                let reads = cuts.iter().map(|cut| store.mentions(cut));
                for part in stream::iter(reads).buffered(4).collect::<Vec<_>>().await {
                    let part = part.unwrap().unwrap();
                    assert!(part.events <= most, "{at}: {} events", part.events);
                    events += part.events;
                    let texts: Vec<String> = part.texts.into_iter().map(|m| m.text).collect();
                    of_cuts.push(urls(&texts));
                    found.extend(texts);
                }
                assert_eq!(events, u64::try_from(want.len()).unwrap(), "{at}");
                assert_eq!(found.len(), want.len(), "{at}");
                assert_eq!(urls(found), want, "{at}");
                // A cut of arrivals that is left is read by whole insert days: alone, for no other cut brings its events.
                if epochs.is_some() {
                    let whole: Vec<Cut> = cuts.iter().map(|cut| cut.of_every_day()).collect();
                    let reads = whole.iter().map(|cut| store.mentions(cut));
                    let reads: Vec<_> = stream::iter(reads).buffered(4).collect().await;
                    for ((part, own), cut) in reads.into_iter().zip(&of_cuts).zip(&cuts) {
                        let texts = part.unwrap().unwrap().texts.into_iter().map(|m| m.text);
                        assert!(urls(texts).is_superset(own), "{at}: {cut:?}");
                    }
                }
            }
        }
    }
}

// Property: the reads of a closed day follow the order of `events`, so they read each row about once, however many kinds
// and parts the day has; together they find each event once, and the URLs of the first kind, of a large one and of the
// last. Source of truth: `read_rows` of the engine for these reads and for the one that finds their ends, the rows
// written here (two parts, 100 kinds of 500 rows in each, and one of 50,000), and docs/spec/data.md#events (the key).
#[tokio::test]
async fn a_closed_day_is_read_once() {
    const ROWS: u64 = 100_000;
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let stop = "SYSTEM STOP MERGES events";
    db.clickhouse().query(stop).execute().await.unwrap();
    for part in 0..2_u64 {
        let rows = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT if(number < 50000, 7, intDiv(number - 50000, 500) * 600) AS kind, SHA256(toString(number % 5000)), \
               1600000000, SHA256(toString(number + {part} * {ROWS})), unhex(repeat('00', 64)), \
               if(number % 500 = 0, [['r', concat('wss://k', toString(kind), '.example.com')]], []), '', 0, 'full', {TODAY} \
             FROM numbers({ROWS})"
        );
        db.clickhouse().query(&rows).execute().await.unwrap();
    }
    let day = i32::try_from(TODAY).unwrap();
    let arrived = Arrived {
        days: (day, day),
        epochs: None,
    };
    let cuts = store.arrived_of(&[Events::Links], arrived, 8_000).await;
    let cuts = cuts.unwrap();
    assert!(cuts.len() > 20);
    let (mut events, mut texts) = (0, BTreeSet::new());
    for cut in &cuts {
        let part = store.mentions(cut).await.unwrap().unwrap();
        assert!(part.events < 16_000, "{cut:?}: {}", part.events);
        events += part.events;
        texts.append(&mut urls(part.texts.into_iter().map(|m| m.text)));
    }
    assert_eq!(events, 2 * ROWS);
    // Kind 0 to 59,400 in steps of 600, and kind 7.
    assert_eq!(texts.len(), 101);
    let read: Vec<(bool, u64)> = db
        .query_log(
            "SELECT position(query, 'LIMIT 1 BY id') > 0, read_rows FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? \
               AND startsWith(query_id, concat('bulk:', current_database, ':discover.'))",
            cuts.len() + 1,
        )
        .await;
    let sum = |reads: bool| -> u64 {
        let of = read.iter().filter(|(of, _)| *of == reads);
        of.map(|(_, rows)| rows).sum()
    };
    let (reads, counts) = (sum(true), sum(false));
    assert!(reads < 4 * ROWS, "{reads} rows for {} of the day", 2 * ROWS);
    assert!(counts < 3 * ROWS, "{counts} rows to cut the day");
}

/// A pass over the stored events in reads of about `size` events, as `relay discover` makes it.
async fn in_reads(store: &Store, ms: i64, size: u64) -> Result<Report, Error> {
    let mut queue = store.discovery().await.unwrap().unwrap();
    let all = (size, MARKS);
    let report = pass_in_reads(store, Some(&mut queue), None, None, ms, all).await;
    queue.close().await.unwrap();
    report
}

/// `n` events of kind 1 of one author in one second that arrived in the insert day `ins`, the ids from `first` on in
/// their order; each names `wss://n<n>.example.com`, and as text `more`, a SQL expression.
async fn one_author(db: &TempDb, ins: i64, first: u32, n: u32, more: &str) {
    let sql = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 1, unhex(repeat('9b', 32)), 1600000000, reverse(toFixedString(reinterpretAsString(toUInt32(number)), 32)), \
           unhex(repeat('00', 64)), [['r', concat('wss://n', toString(number), '.example.com')], ['e', '', {more}]], '', 0, \
           'full', {ins} FROM numbers({first}, {n})"
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
}

// Property: a closed day goes on where it stopped, with reads of another size too: after a write that fails and after a
// stop between a read and its position no event before the position is read again, also when the event of the position
// is gone; events that went or came meanwhile stop nothing, and one that came after the position is found. A position
// with no place, the form of an installation before the places, begins the day after it. Source of truth:
// docs/spec/census.md (read-cut), the 41 events of one author and one second written here, and what the reports count.
#[tokio::test]
async fn a_closed_day_goes_on_where_it_stopped() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let pg = db.postgres();
    collected(&db, TODAY).await;
    one_author(&db, TODAY - 1, 0, 40, "''").await;
    pg.batch_execute(
        "CREATE FUNCTION cut() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RAISE EXCEPTION ''cut''; END'; \
         CREATE TRIGGER cut BEFORE INSERT ON candidate FOR EACH ROW WHEN (NEW.url = 'wss://n17.example.com') \
           EXECUTE FUNCTION cut()",
    )
    .await
    .unwrap();
    assert!(in_reads(&store, T0, 4).await.is_err());
    let of = |range: std::ops::Range<u32>| urls(range.map(|n| format!("wss://n{n}.example.com")));
    assert_eq!(candidates(&db, "%").await, of(0..16));
    let place = async || -> (i64, i64, String) {
        let sql = "SELECT (checkpoint->>'ins')::bigint, (checkpoint->'place'->>'kind')::bigint, \
                     left(checkpoint->'place'->>'id', -2) FROM job WHERE name = 'discover:links'";
        let r = db.postgres().query_one(sql, &[]).await.unwrap();
        (r.get(0), r.get(1), r.get(2))
    };
    let id = |n: u32| format!("{n:064x}")[..62].to_owned();
    assert_eq!(place().await, (TODAY - 2, 1, id(15)));

    // A stop between a read and its position: the events 16 to 22 are read, and no position says so.
    pg.batch_execute(
        "DROP TRIGGER cut ON candidate; \
         CREATE TRIGGER cut BEFORE UPDATE ON job FOR EACH ROW WHEN (NEW.name = 'discover:links') EXECUTE FUNCTION cut()",
    )
    .await
    .unwrap();
    assert!(in_reads(&store, T0 + MIN, 7).await.is_err());
    assert_eq!(candidates(&db, "%").await, of(0..23));
    assert_eq!(place().await, (TODAY - 2, 1, id(15)));

    // The event of the position, one before it and one after it go, and one comes at each side.
    pg.batch_execute("DROP TRIGGER cut ON job").await.unwrap();
    let gone = "ALTER TABLE events DELETE WHERE reinterpretAsUInt8(substring(id, 32, 1)) IN (3, 15, 30) \
                SETTINGS mutations_sync = 1";
    db.clickhouse().query(gone).execute().await.unwrap();
    one_author(&db, TODAY - 1, 40, 1, "''").await;
    one_author(&db, TODAY - 1, 3, 1, "''").await;
    let report = in_reads(&store, T0 + 2 * MIN, 11).await.unwrap();
    assert_eq!((report.read[3].events, report.known), (24, 7));
    let mut want = of(0..41);
    want.remove("wss://n30.example.com");
    assert_eq!(candidates(&db, "%").await, want);
    let done = (format!("{{\"ins\": {}}}", TODAY - 1), T0 + 2 * MIN);
    assert_eq!(position(&db, "discover:links").await, Some(done.clone()));

    // The form with no place.
    let old = format!(
        "UPDATE job SET checkpoint = '{{\"ins\": {}, \"at_ms\": 5}}' WHERE name = 'discover:links'",
        TODAY - 2
    );
    pg.batch_execute(&old).await.unwrap();
    let report = in_reads(&store, T0 + 2 * MIN, 9).await.unwrap();
    assert_eq!((report.read[3].events, report.known), (39, 39));
    assert_eq!(position(&db, "discover:links").await, Some(done));
}

// Property: a closed day is read whole with the memory of the smallest installation when one author has more events of
// one kind, in one second, than a statement holds: a read of all of them asks for more than its 256 MiB. Source of
// truth: docs/spec/flow.md#jobs-limits (the smallest limits) and the events written here.
#[tokio::test]
async fn one_author_with_more_than_a_read_holds() {
    const EVENTS: u64 = 1_500_000;
    let db = TempDb::new().await;
    let store = db
        .store_limited(
            "workload = 'jobs', max_memory_usage = 268435456, max_bytes_before_external_group_by = 134217728, \
             max_bytes_before_external_sort = 134217728",
        )
        .await;
    collected(&db, TODAY).await;
    let sql = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 1066, unhex(repeat('9b', 32)), 1600000000, SHA256(toString(number)), unhex(repeat('00', 64)), \
           [['r', concat('wss://n', toString(number % 90), '.example.com')]], '', 0, 'lean', {} FROM numbers({EVENTS})",
        TODAY - 1
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
    let report = written(&store, T0).await;
    assert_eq!(report.read[3].events, EVENTS);
    let every = urls((0..90).map(|n| format!("wss://n{n}.example.com")));
    assert_eq!(candidates(&db, "%").await, every);
}

// Property: what the engine refuses to read holds nothing that comes after it, and it alone is tried again. A read over
// its memory is cut again, and only an event that does not fit alone is left; the others of its day and of the next day
// are read in the same pass, and so are the sources beside a list that is left. After three refusals with no read
// between them the rest of the day waits as a range of its own, so the next pass goes on after them. A pass tries what
// is left and nothing else, and the first one with the memory for it reads it, also when `by_arrival` lost the row of
// the list meanwhile. Source of truth: docs/spec/census.md (read-left); the events written here, 4 MB of tags each, some 60 MB, for a statement of 40 MB; the statements in
// `system.query_log`.
#[tokio::test]
async fn what_does_not_fit_holds_nothing() {
    let db = TempDb::new().await;
    let settings = "workload = 'jobs', max_memory_usage = 40000000, max_threads = 2";
    let small = db.store_limited(settings).await;
    let store = db.store_as("census").await;
    // An event of its own part is read with no other one.
    let stop = "SYSTEM STOP MERGES events";
    db.clickhouse().query(stop).execute().await.unwrap();
    event(&db, 1, 10_002, TODAY - 2, "[]", "").await;
    in_reads(&store, T0 - DAY, 8).await.unwrap();

    let text = |mb: u32| {
        format!(
            "arrayStringConcat(arrayMap(i -> repeat(toString(1000000000 + number), 400000), range({})))",
            mb / 4
        )
    };
    for n in [0..21, 22..40, 100..110] {
        let day = if n.start < 100 { TODAY - 2 } else { TODAY - 1 };
        one_author(&db, day, n.start, n.end - n.start, &text(4)).await;
    }
    one_author(&db, TODAY - 2, 21, 1, &text(60)).await;
    for n in 110..120 {
        one_author(&db, TODAY - 1, n, 1, &text(60)).await;
    }
    let list = format!(
        "[['r', 'wss://list.example.com'], ['e', '', {}]]",
        text(60).replace("number", "1")
    );
    event(&db, 2, 10_002, TODAY, &list, "").await;
    let monitor = "[['d', 'wss://monitor.example.com']]";
    event(&db, 3, 30_166, TODAY, monitor, "").await;
    collected(&db, TODAY).await;

    let left = async |job: &str| -> i32 {
        let sql =
            "SELECT coalesce(jsonb_array_length(checkpoint->'left'), 0) FROM job WHERE name = $1";
        db.postgres().query_one(sql, &[&job]).await.unwrap().get(0)
    };
    let failure = async || -> serde_json::Value {
        let sql = "SELECT (checkpoint->'pass')::text FROM job WHERE name = 'failed:discovery'";
        let text: Option<String> = db.postgres().query_one(sql, &[]).await.unwrap().get(0);
        text.map_or(serde_json::Value::Null, |text| {
            serde_json::from_str(&text).unwrap()
        })
    };
    let of = |range: std::ops::Range<u32>| urls(range.map(|n| format!("wss://n{n}.example.com")));
    let mut want = of(0..21);
    want.extend(of(22..40));
    want.extend(of(100..110));
    want.insert("wss://monitor.example.com".to_owned());
    let mut ended = Vec::new();
    for pass in 0..2 {
        match in_reads(&small, T0 + pass * MIN, 8).await {
            Err(Error::Store(e)) => assert!(e.is_over_memory(), "{e}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(candidates(&db, "%").await, want, "{pass}");
        assert_eq!(
            (left("discover:event").await, left("discover:links").await),
            (1, 3)
        );
        let failed = failure().await;
        assert_eq!(failed["why"], "memory");
        let ms = |key: &str| failed[key].as_i64().unwrap();
        let at = T0 + pass * MIN;
        assert_eq!(
            (ms("since_ms"), ms("tries"), ms("tried_ms")),
            (T0, pass + 1, at)
        );
        assert_eq!(ms("next_ms"), at + 60 * MIN);
        assert_eq!(
            failed["reason"],
            "there was not enough memory for it; relays named in events that arrived from 2026-12-07 to 2026-12-09 can \
             be missing"
        );
        let reads: Vec<bool> = db
            .query_log(
                "SELECT type = 'QueryFinish' FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
                   AND startsWith(query_id, concat('bulk:', current_database, ':discover.')) \
                   AND position(query, 'LIMIT 1 BY id') > 0",
                1,
            )
            .await;
        ended.push(reads.iter().filter(|end| **end).count());
        assert!(reads.len() < ended[0] + 40, "{} reads", reads.len());
    }
    assert_eq!(ended[0], ended[1], "the reads that the engine took");

    // With the memory for all of it, a rebuild empties `by_arrival` beside the read of the list by its number: the pass
    // reads it again by insert day, with the list of an older one.
    let pg = db.postgres();
    pg.batch_execute(
        "CREATE TABLE saved AS SELECT checkpoint FROM job WHERE name = 'discover:event'; \
         CREATE FUNCTION rebuild() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS 'BEGIN \
           INSERT INTO derived (tbl, done_ins, state, updated) VALUES (''by_arrival'', 0, ''rebuilding'', now()); \
           RETURN NEW; END'; \
         CREATE TRIGGER rebuild BEFORE INSERT ON candidate FOR EACH ROW WHEN (NEW.url = 'wss://list.example.com') \
           EXECUTE FUNCTION rebuild()",
    )
    .await
    .unwrap();
    let report = in_reads(&store, T0 + 2 * MIN, 8).await.unwrap();
    assert_eq!(report.read[0].events, 1 + 2);
    want.extend(of(21..22));
    want.extend(of(110..120));
    want.insert("wss://list.example.com".to_owned());
    assert_eq!(candidates(&db, "%").await, want);
    let waits = async || (left("discover:event").await, left("discover:links").await);
    assert_eq!(waits().await, (0, 0));
    assert_eq!(failure().await, serde_json::Value::Null);

    // `by_arrival` keeps no row of that day any more.
    let gone = format!(
        "DROP TRIGGER rebuild ON candidate; UPDATE derived SET state = 'ok', rolled = {TODAY}; \
         UPDATE job SET checkpoint = (SELECT checkpoint FROM saved) WHERE name = 'discover:event'"
    );
    pg.batch_execute(&gone).await.unwrap();
    let empty = "TRUNCATE TABLE by_arrival";
    db.clickhouse().query(empty).execute().await.unwrap();
    assert_eq!(waits().await, (1, 0));
    let report = in_reads(&store, T0 + 3 * MIN, 8).await.unwrap();
    assert_eq!((report.read[0].events, report.known), (2, 1));
    assert_eq!(waits().await, (0, 0));
}

// Property: no read of a pass is open while the pass writes, however long a write takes: a write that waits holds no
// statement of ClickHouse, which ends one whose client reads nothing for 30 s, and then the pass would never move its
// position. Source of truth: `system.processes` while the first write waits for a lock of the test, the position after
// it, and the texts written here: 12 MB as they are sent, more than the sockets between the two hold.
#[tokio::test]
async fn a_slow_write_holds_no_read() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let many = "arrayMap(i -> ['r', concat('wss://one.example.com/', arrayStringConcat(arrayMap(j -> \
                base58Encode(SHA256(concat(toString(number), '.', toString(i), '.', toString(j)))), range(7))))], range(100))";
    let events = 450;
    event(&db, 1, 10_002, TODAY, "[]", "").await;
    written(&store, T0 - MIN).await;
    let last = event(&db, 2, 10_002, TODAY, "[]", "").await;
    for sql in [
        format!(
            "INSERT INTO by_arrival SELECT {last}, substring(SHA256(toString(number)), 1, 8), 10002, 1600000000, \
             unhex('eeeeeeee') FROM numbers({events})"
        ),
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 10002, unhex(repeat('ee', 32)), 1600000000, SHA256(toString(number)), unhex(repeat('00', 64)), \
               {many}, '', 0, 'full', {TODAY} FROM numbers({events})"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    db.postgres()
        .batch_execute(
            "CREATE FUNCTION hold() RETURNS trigger LANGUAGE plpgsql AS \
               'BEGIN PERFORM pg_advisory_xact_lock(2794); RETURN NEW; END'; \
             CREATE TRIGGER hold BEFORE INSERT ON candidate FOR EACH STATEMENT EXECUTE FUNCTION hold(); \
             SELECT pg_advisory_lock(2794)",
        )
        .await
        .unwrap();
    let release = async {
        until("the first write waits", async || {
            let waits = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND objid = 2794 \
                         AND NOT granted AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
            db.postgres().query_one(waits, &[]).await.unwrap().get(0)
        })
        .await;
        until("no read is open", async || {
            let open = "SELECT count() FROM system.processes \
                        WHERE startsWith(query_id, concat('bulk:', currentDatabase(), ':discover.'))";
            let open: u64 = db.clickhouse().query(open).fetch_one().await.unwrap();
            open == 0
        })
        .await;
        let free = "SELECT pg_advisory_unlock(2794)";
        db.postgres().batch_execute(free).await.unwrap();
    };
    let (report, ()) = tokio::join!(written(&store, T0), release);
    let lists = report.read[0];
    assert_eq!((lists.events, lists.urls), (events + 1, 100 * events));
    assert_eq!(lists.distinct, 100 * events);
    assert_eq!(candidates(&db, "%").await.len(), 50);
    let (read_to, at) = position(&db, "discover:event").await.unwrap();
    assert_eq!((read_to, at), (format!("{{\"epoch\": {last}}}"), T0));
}

// Property: a rebuild of `by_arrival` that begins while a pass reads moves no position, since the read can lack the rows
// that it removed: the next pass reads the same events again. Source of truth: docs/spec/data.md#locators (two looks); the
// position and the candidates by SQL; a trigger that starts the rebuild at the first write of the pass.
#[tokio::test]
async fn a_rebuild_beside_a_pass_moves_no_position() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let pg = db.postgres();
    let list = |name: &str| format!("[['r', 'wss://{name}.example.com']]");
    let of = |names: &str| urls(names.chars().map(|c| format!("wss://{c}.example.com")));
    event(&db, 1, 10_002, TODAY, &list("a"), "").await;
    written(&store, T0 - MIN).await;
    let before = position(&db, "discover:event").await.unwrap();

    let second = event(&db, 2, 10_002, TODAY, &list("b"), "").await;
    pg.batch_execute(
        "CREATE FUNCTION rebuild() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS 'BEGIN \
           INSERT INTO derived (tbl, done_ins, state, updated) VALUES (''by_arrival'', 0, ''rebuilding'', now()); \
           RETURN NEW; END'; \
         CREATE TRIGGER rebuild BEFORE INSERT ON candidate FOR EACH ROW EXECUTE FUNCTION rebuild()",
    )
    .await
    .unwrap();
    written(&store, T0).await;
    assert_eq!(candidates(&db, "%").await, of("ab"));
    assert_eq!(position(&db, "discover:event").await.unwrap(), before);

    pg.batch_execute("DROP TRIGGER rebuild ON candidate; UPDATE derived SET state = 'ok'")
        .await
        .unwrap();
    let report = written(&store, T0 + MIN).await;
    assert_eq!((read(&report), report.known), ([1, 0, 0], 1));
    let (read_to, _) = position(&db, "discover:event").await.unwrap();
    let read_to: serde_json::Value = serde_json::from_str(&read_to).unwrap();
    assert_eq!(read_to["epoch"].as_i64().unwrap(), second);
}

// Property: each source is read from its own place in an event: the `r` tags of kind 10002, the keys of the relay map of
// kind 3, the `d` tags of kind 30166 (source `nip66`), any tag value of another kind; content that is no JSON names
// nothing. A hostile URL text is refused by the rule that it breaks, and none becomes a candidate, a relay on
// a private address least of all. A URL that several sources name is one candidate. Source of truth: the table of
// docs/spec/census.md#sources and #url-rules; the texts and the counts written here.
#[tokio::test]
async fn sources_and_hostile_texts() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let lists = "[['r', 'wss://list.example.com'], ['r', 'wss://user:pw@userinfo.example.com'], ['r'], \
        ['r', 'wss://port.example.com:70000'], ['r', 'ws://127.0.0.1:7777'], ['r', 'ws://[fd00::1]/'], \
        ['r', 'http://scheme.example.com'], ['r', 'wss://short.onion'], ['r', 'wss://'], ['r', ''], \
        ['r', concat('wss://long.example.com/', repeat('a', 100000))], ['p', 'wss://other.example.com']]";
    event(&db, 1, 10_002, TODAY, lists, "").await;
    let map = r#"{"wss://contact.example.com":{"read":true},"WSS://List.Example.com/":{}}"#;
    event(&db, 2, 3, TODAY, "[]", map).await;
    event(
        &db,
        3,
        3,
        TODAY,
        "[]",
        "{\"wss://broken.example.com\": wss://broken",
    )
    .await;
    let seen = "[['d', 'wss://monitored.example.com/'], ['d', '02ab']]";
    event(&db, 4, 30_166, TODAY, seen, "").await;
    let tags = "[['e', 'aa', 'wss://hint.example.com'], ['q', ' WS://space.example.com']]";
    event(&db, 5, 1, TODAY, tags, "wss://content.example.com").await;
    let since = Some(i32::try_from(TODAY).unwrap());

    let mut queue = store.discovery().await.unwrap().unwrap();
    let report = pass(&store, Some(&mut queue), None, since, T0)
        .await
        .unwrap();
    queue.close().await.unwrap();

    let source = async |url: &str| -> String {
        db.postgres()
            .query_one(
                "SELECT discovered_source FROM candidate WHERE url = $1",
                &[&url],
            )
            .await
            .unwrap()
            .get(0)
    };
    assert_eq!(
        candidates(&db, "%").await,
        urls([
            "wss://list.example.com",
            "wss://contact.example.com",
            "wss://monitored.example.com",
            "wss://hint.example.com",
            "ws://space.example.com",
        ])
    );
    assert_eq!(source("wss://monitored.example.com").await, "nip66");
    assert_eq!(source("wss://hint.example.com").await, "event");
    assert_eq!(
        report.rejected,
        BTreeMap::from([
            (Rejection::TooLong, 1),
            // `http://…`, the empty text and the `d` of a relay key.
            (Rejection::BadScheme, 3),
            (Rejection::BadHost, 1),
            (Rejection::Userinfo, 1),
            (Rejection::BadPort, 1),
            (Rejection::InvalidOverlayName, 1),
            (Rejection::PrivateOrReservedAddress, 2),
        ])
    );
    // `--since` moves no position.
    assert_eq!(position(&db, "discover:event").await, None);
}

// Property: a relay has one write a day for its mentions, and one more when a mention comes after its alias test: the
// next test asks whether one came since. Source of truth: docs/spec/census.md#sources and #alias-retest; the times here.
#[tokio::test]
async fn a_mention_after_an_alias_test_is_written() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let pg = db.postgres();
    let url = "wss://known.example.com";
    pg.batch_execute(&format!(
        "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
         VALUES ('{url}', 1, 'clearnet', 'active', now(), now(), 'operator')"
    ))
    .await
    .unwrap();
    let mentioned = async || -> i64 {
        let sql = "SELECT (extract(epoch FROM last_mentioned_at) * 1000)::bigint FROM relay";
        pg.query_one(sql, &[]).await.unwrap().get(0)
    };
    let list = format!("[['r', '{url}']]");
    // Minutes from `T0`, all of one UTC day: the pass, the test before it, and the write that the row then has.
    for (byte, minute, tested, wrote) in [(1, 0, None, 0), (2, 40, Some(20), 40), (3, 80, None, 40)]
    {
        if let Some(minute) = tested {
            let tested = at(T0 + minute * MIN);
            pg.execute("UPDATE relay SET alias_at = $1", &[&tested])
                .await
                .unwrap();
        }
        event(&db, byte, 10_002, TODAY, &list, "").await;
        written(&store, T0 + minute * MIN).await;
        assert_eq!(mentioned().await, T0 + wrote * MIN, "{minute}");
    }
}

// Property: `--since` reads an insert day at a time, so the cap of one read is that of one day: two days with 30,000
// different texts each give all 60,000. Source of truth: the cap per read of docs/spec/census.md#sources, 50,000, and the
// texts counted here.
#[tokio::test]
async fn since_reads_a_day_at_a_time() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    for ins in [TODAY - 1, TODAY] {
        let lists = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 10002, unhex(repeat('ee', 32)), 1600000000, SHA256(toString(number + {ins} * 1000)), \
               unhex(repeat('00', 64)), arrayMap(i -> ['r', concat('{ins}-', toString(100 * number + i))], range(100)), \
               '', 0, 'full', {ins} FROM numbers(300)"
        );
        db.clickhouse().query(&lists).execute().await.unwrap();
    }
    let since = Some(i32::try_from(TODAY - 1).unwrap());
    let report = pass(&store, None, None, since, T0).await.unwrap();
    assert_eq!(
        (report.read[0].events, report.read[0].distinct),
        (600, 60_000)
    );
    assert_eq!(
        report.rejected,
        BTreeMap::from([(Rejection::BadScheme, 60_000)])
    );
    let days = (
        i32::try_from(TODAY - 1).unwrap(),
        i32::try_from(TODAY).unwrap(),
    );
    assert_eq!(report.days, Some(days));
}

// Property: a stranger who names more URLs in one hour than a read gives hides no relay: beside 501 events with 100 texts
// of their own each, and beside 120 with 100 texts of 2,000 characters, a pass finds the one relay that one event names,
// and every other text too. Source of truth: the events and the texts counted here, more than the 50,000 texts and the
// 16 MiB of docs/spec/census.md#sources (cap per read).
#[tokio::test]
async fn a_crowd_of_urls_hides_no_relay() {
    for (events, pad) in [(501, 0), (120, 2_000)] {
        let db = TempDb::new().await;
        let store = db.store_as("census").await;
        let lists = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 10002, unhex(repeat('ee', 32)), 1600000000, SHA256(toString(number)), unhex(repeat('00', 64)), \
               arrayMap(i -> ['r', concat(repeat('a', {pad}), toString(100 * number + i))], range(100)), \
               '', 0, 'full', {TODAY} FROM numbers({events})"
        );
        db.clickhouse().query(&lists).execute().await.unwrap();
        let hidden = "[['r', 'wss://hidden.example.com']]";
        event(&db, 1, 10_002, TODAY, hidden, "").await;
        let today = Some(i32::try_from(TODAY).unwrap());
        let report = pass(&store, None, None, today, T0).await.unwrap();
        assert_eq!(report.new, BTreeMap::from([(Network::Clearnet, 1)]));
        let texts = 100 * events;
        assert_eq!(
            report.rejected,
            BTreeMap::from([(Rejection::BadScheme, texts)])
        );
        let read = &report.read[0];
        assert_eq!((read.events, read.distinct), (events + 1, texts + 1));
    }
}

// Property: one pass writes at a time: while one holds the queue a second gets none, and a pass without the queue still
// reads and writes nothing; a URL that `relay add` entered between the read and the write of a pass keeps its row, and
// counts as no new candidate. Source of truth: docs/spec/census.md#sources (one pass at a time); the rows read here.
#[tokio::test]
async fn one_pass_writes_at_a_time() {
    let db = TempDb::new().await;
    let (store, other) = (db.store_as("census").await, db.store_as("census").await);
    event(
        &db,
        1,
        10_002,
        TODAY,
        "[['r', 'wss://raced.example.com']]",
        "",
    )
    .await;
    let mut queue = store.discovery().await.unwrap().unwrap();
    assert!(other.discovery().await.unwrap().is_none());
    let dry = pass(&other, None, None, None, T0).await.unwrap();
    assert_eq!(dry.new, BTreeMap::from([(Network::Clearnet, 1)]));
    assert_eq!(candidates(&db, "%").await, BTreeSet::new());
    assert_eq!(position(&db, "discover:event").await, None);

    let url = canonical("wss://raced.example.com").unwrap();
    Coordination::connect(&db.postgres_url())
        .await
        .unwrap()
        .relay_add(&url, &Manual::new(T0 - 1))
        .await
        .unwrap();
    let before = row(&db, url.as_str()).await.unwrap();
    let new = [candidate(
        url.clone(),
        "event",
        Some(EventId([1; 32])),
        at(T0),
    )];
    assert_eq!(
        queue.enter(&[], &new, at(T0)).await.unwrap(),
        Entered { new: 0, again: 0 }
    );
    assert_eq!(row(&db, url.as_str()).await, Some(before));
    queue.close().await.unwrap();
    assert!(other.discovery().await.unwrap().is_some());
}

/// Enters relay `i` of `net` as an `active` relay by the name `s<i>.test`.
async fn register(db: &TempDb, net: &Handle, i: usize, hosts: &mut Fixed) -> RelayUrl {
    let name = format!("s{i}.test");
    hosts.0.insert(name.clone(), vec![net.addr(i).ip()]);
    let url = canonical(&format!("ws://{name}:{}", net.addr(i).port())).unwrap();
    db.postgres()
        .query_one(
            "WITH h AS (INSERT INTO host (name, network) VALUES ($1, 'clearnet') RETURNING id) \
             INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
             SELECT $2, 1, id, 'clearnet', 'active', now(), now(), 'operator' FROM h RETURNING id",
            &[&name, &url.as_str()],
        )
        .await
        .unwrap();
    url
}

/// The day counters of `url`: (`requests_day`, `refusals_day`); `None`: no row.
async fn day(db: &TempDb, url: &RelayUrl) -> Option<(usize, Option<String>)> {
    let row = db
        .postgres()
        .query_opt(
            "SELECT s.requests_day::bigint, s.refusals_day::text FROM relay_status s JOIN relay r ON r.id = s.relay \
             WHERE r.url = $1",
            &[&url.as_str()],
        )
        .await
        .unwrap()?;
    Some((usize::try_from(row.get::<_, i64>(0)).unwrap(), row.get(1)))
}

/// The subscriptions of discovery that relay `i` got: a `REQ` of kinds 10002 and 30166.
fn asked(net: &Handle, i: usize) -> usize {
    let kinds = [Kind(10_002), Kind(30_166)];
    net.counters(i)
        .reqs
        .iter()
        .filter(|r| {
            r.filters
                .iter()
                .any(|f| f.kinds.as_deref() == Some(kinds.as_slice()))
        })
        .count()
}

// Property: with no kind stored that names relays the census subscribes to kinds 10002 and 30166 on 20 relays: those of
// the list with the most answered `read` checks, not a relay outside the list with more of them, and not the relays with
// none. The URLs of a stored event, a live event and a kind 30166 become candidates, that of an event with a wrong
// signature does not, and `events` stays empty. When a relay closes its subscription, the next relay of the order takes
// its place, and the closed one gets no second `REQ` within the hour. A `REQ` asks for 500 stored events, or for the
// `max_limit` of the relay when that is less; 0 is no limit. The tick writes each `REQ` and the refusal of the
// `CLOSED` into the day counters of the relay. Source of truth: docs/spec/census.md#sources (own small subscription)
// and #scope; docs/spec/collect.md#limits (the refusal measure); the `REQ`s that the replay relays counted and SQL.
#[tokio::test]
async fn own_subscription() {
    let db = TempDb::new().await;
    let key = &fixtures::keys()[0];
    let list = |url: &str, n: u64| {
        let tags = vec![vec!["r".to_owned(), url.to_owned()]];
        fixtures::signed(key, 1_700_000_000 + n, Kind(10_002), tags, String::new())
    };
    let seen = vec![vec!["d".to_owned(), "wss://seen.example.com/".to_owned()]];
    let net = Server::spawn(Config {
        corpus: vec![
            list("wss://stored.example.com", 0),
            fixtures::signed(key, 1_700_000_000, Kind(30_166), seen, String::new()),
        ],
        relays: 25,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let mut hosts = Fixed::default();
    let mut every = Vec::new();
    for i in 0..25 {
        every.push(register(&db, &net, i, &mut hosts).await);
    }
    // Relays 0 to 3 have no answered check; relay 24, with the most, is not in the list.
    db.clickhouse()
        .query(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status) \
             SELECT 'read', 1, number + 1, fromUnixTimestamp64Milli(?), arrayJoin(range(1, 2 + number)), 1, 1, 'ok' \
             FROM numbers(4, 21)",
        )
        .bind(T0 - DAY)
        .execute()
        .await
        .unwrap();
    // What three relays state; `register` gives the relay `i` and its host the id `i + 1`.
    for (i, max_limit) in [(5, 30), (6, 0), (7, 1_000)] {
        let facts = format!(r#"{{"limitation":{{"max_limit":{max_limit}}}}}"#);
        let doc = format!("toFixedString(repeat(char({i}), 32), 32)");
        for sql in [
            format!(
                "INSERT INTO docs (sha256, body, first_at, facts, rule_version) \
                 VALUES ({doc}, 'body {i}', now64(3), '{facts}', 1)"
            ),
            format!(
                "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, doc, doc_norm) \
                 SELECT 'nip11', {0}, {0}, fromUnixTimestamp64Milli({1}), 1, 1, 1, 'ok', {doc}, {doc}",
                i + 1,
                T0 - DAY
            ),
        ] {
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
    }
    let options = Options {
        subscribe: true,
        ..Options::default()
    };
    let run = Run::start(&db, hosts, options, every[..24].to_vec()).await;
    let opened = |of: std::ops::Range<usize>| of.map(|i| asked(&net, i)).sum::<usize>();
    until("20 subscriptions are open", async || opened(4..24) == 20).await;
    // Those of the subscription alone, as in `asked`: the census checks its relays too.
    let limits = |i: usize| -> Vec<Option<usize>> {
        let kinds = [Kind(10_002), Kind(30_166)];
        let reqs = net.counters(i).reqs;
        let filters = reqs.iter().flat_map(|r| &r.filters);
        let own = filters.filter(|f| f.kinds.as_deref() == Some(kinds.as_slice()));
        own.map(|f| f.limit).collect()
    };
    for i in 4..24 {
        let want = if i == 5 { 30 } else { 500 };
        assert_eq!(limits(i), [Some(want)], "relay {i}");
    }
    // At one time of the clock: the counters start again at midnight.
    until("each REQ is in the day of its relay", async || {
        run.tick_at(T0).await;
        for (i, relay) in every.iter().enumerate().take(24).skip(4) {
            if day(&db, relay).await != Some((net.counters(i).reqs.len(), None)) {
                return false;
            }
        }
        true
    })
    .await;

    let mut forged = list("wss://forged.example.com", 1);
    forged.sig[0] ^= 1;
    net.publish(9, forged);
    net.publish(9, list("wss://live.example.com", 2));
    let mut ms = T0;
    let names = ["stored", "seen", "live"].map(|n| format!("wss://{n}.example.com"));
    until("the three URLs are candidates", async || {
        ms += 10 * MIN;
        run.tick_at(ms).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        candidates(&db, "%").await.is_superset(&urls(&names))
    })
    .await;
    assert_eq!(candidates(&db, "%").await, urls(&names));
    assert_eq!(opened(0..25), 20);

    net.closed(9, "rate-limited: the subscription is over");
    until("the refusal is in the day of relay 9", async || {
        run.tick_at(ms).await;
        let refused = day(&db, &every[9]).await.unwrap().1;
        refused.as_deref() == Some(r#"{"rate-limited": 1}"#)
    })
    .await;
    until("relay 0 has the free place", async || {
        ms += 10 * MIN;
        run.tick_at(ms).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        asked(&net, 0) == 1
    })
    .await;
    let each: Vec<usize> = (0..25).map(|i| asked(&net, i)).collect();
    let mut expected = vec![0; 25];
    expected[0] = 1;
    expected[4..24].fill(1);
    assert_eq!(each, expected);
    run.stop().await;
    let events: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(events, 0);
}

// Property: what the own subscription heard waits for the next pass when PostgreSQL refuses a write of this one, and
// then enters with its source: the relay sends each event once. Source of truth: docs/spec/census.md#sources (cap per
// read, what the own subscription hears); the events of the replay relay and SQL.
#[tokio::test]
async fn a_refused_write_loses_nothing_that_was_heard() {
    let db = TempDb::new().await;
    let key = &fixtures::keys()[0];
    let names = |kind, tag: &str, url: &str| {
        let tags = vec![vec![tag.to_owned(), url.to_owned()]];
        fixtures::signed(key, 1_700_000_000, Kind(kind), tags, String::new())
    };
    let net = Server::spawn(Config {
        corpus: vec![
            names(10_002, "r", "wss://list.example.com"),
            names(30_166, "d", "wss://monitored.example.com"),
        ],
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let mut hosts = Fixed::default();
    let listed = vec![register(&db, &net, 0, &mut hosts).await];
    db.clickhouse()
        .query(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status) \
             VALUES ('read', 1, 1, fromUnixTimestamp64Milli(?), 1, 1, 1, 'ok')",
        )
        .bind(T0 - DAY)
        .execute()
        .await
        .unwrap();
    // How the last pass went: what failed, `{}` for nothing.
    let failed = async || -> Option<String> {
        let sql = "SELECT checkpoint::text FROM job WHERE name = 'failed:discovery'";
        let row = db.postgres().query_opt(sql, &[]).await.unwrap();
        row.map(|r| r.get(0))
    };
    db.refuse_insert_postgres("candidate").await;
    let options = Options {
        subscribe: true,
        ..Options::default()
    };
    let run = Run::start(&db, hosts, options, listed).await;
    let mut ms = T0;
    let mut pass = async || {
        ms += 10 * MIN;
        run.tick_at(ms).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    until("a pass has failed at its write", async || {
        pass().await;
        failed().await.is_some()
    })
    .await;
    assert!(candidates(&db, "%").await.is_empty());

    db.allow_insert_postgres("candidate").await;
    until("a pass has ended well", async || {
        pass().await;
        failed().await.as_deref() == Some("{}")
    })
    .await;
    let entered: BTreeSet<(String, String)> = db
        .postgres()
        .query("SELECT url, discovered_source FROM candidate", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let want = [
        ("wss://list.example.com", "event"),
        ("wss://monitored.example.com", "nip66"),
    ];
    assert_eq!(
        entered,
        want.map(|(url, source)| (url.to_owned(), source.to_owned()))
            .into()
    );
    assert_eq!(asked(&net, 0), 1);
    run.stop().await;
}

// Property: a relay of the own subscription that names more URLs than its part of the room holds up no other one, and
// loses none: the census reads no more of it until a pass has written what it named, then goes on with the rest. The
// flood of relay 0 has 5,200 texts, its last event the one URL; relay 1 names another. Source of truth:
// docs/spec/census.md#sources (a 20th of what is free of 50,000 texts); the events of the replay relays and SQL.
#[tokio::test]
async fn a_relay_that_names_too_many_waits_for_the_pass() {
    let db = TempDb::new().await;
    let key = &fixtures::keys()[0];
    let list = |at: u64, urls: Vec<String>| {
        let tags = urls.into_iter().map(|u| vec!["r".to_owned(), u]).collect();
        fixtures::signed(key, at, Kind(10_002), tags, String::new())
    };
    let net = Server::spawn(Config {
        corpus: Vec::new(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let mut hosts = Fixed::default();
    let listed = vec![
        register(&db, &net, 0, &mut hosts).await,
        register(&db, &net, 1, &mut hosts).await,
    ];
    let options = Options {
        subscribe: true,
        ..Options::default()
    };
    let run = Run::start(&db, hosts, options, listed).await;
    until("both subscriptions are open", async || {
        (asked(&net, 0), asked(&net, 1)) == (1, 1)
    })
    .await;
    for n in 1..=52 {
        let texts = (0..100).map(|i| (100 * n + i).to_string()).collect();
        net.publish(0, list(1_600_000_000 + n, texts));
    }
    let one = |name: &str| list(1_700_000_000, vec![format!("wss://{name}.example.com")]);
    net.publish(0, one("last"));
    net.publish(1, one("other"));
    // With no tick there is no pass but the first one: it can have written the 2,500 that a relay may name, not more.
    until("relay 0 has no room", async || {
        run.metrics.discover_waits.get() > 0
    })
    .await;
    let last = urls(&["wss://last.example.com".to_owned()]);
    assert!(candidates(&db, "%").await.is_disjoint(&last));
    let mut ms = T0;
    let both = urls(&["last", "other"].map(|n| format!("wss://{n}.example.com")));
    until("both URLs are candidates", async || {
        ms += 60 * MIN;
        run.tick_at(ms).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        candidates(&db, "%").await == both
    })
    .await;
    // One connection to each: the flood closed nothing.
    assert_eq!((asked(&net, 0), asked(&net, 1)), (1, 1));
    run.stop().await;
}

/// The raw answer to a `GET`.
fn answer(head: &str, body: &str) -> Vec<u8> {
    let len = body.len();
    format!("HTTP/1.1 {head}\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n{body}")
        .into_bytes()
}

/// An HTTP server that answers each path with `reply`, and the paths that it got.
async fn site(
    reply: impl Fn(&str) -> Vec<u8> + Send + 'static,
) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let got = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&got);
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                match stream.read_u8().await {
                    Ok(b) => head.push(b),
                    Err(_) => break,
                }
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
            let bytes = reply(&path);
            seen.lock().unwrap().push(path);
            // The client closes at its limit: the write after it fails.
            let _ = stream.write_all(&bytes).await;
        }
    });
    (addr, got)
}

// Property: each directory gets one `GET` a day; the URLs at its path become candidates with the source
// `directory:<name>` and no event, also after a redirect; a redirect to a name with a private address is refused before
// a connection, and an answer over 4 MiB, one that is no JSON and one with status 500 give no candidate and wait for the
// next day too. The archive relay of the installation is no candidate. Source of truth: docs/spec/census.md#sources (configured directories) and #dial-guard; the paths that
// the server got and SQL.
#[tokio::test]
async fn directories() {
    let db = TempDb::new().await;
    let (addr, got) = site(|path| match path {
        "/list" => answer(
            "200 OK",
            r#"{"relays":[{"url":"wss://a.example.com"},{"url":"ws://10.0.0.1"},{"url":"wss://OWN.example.com:443/relay"},{"url":5},{}]}"#,
        ),
        "/moved" => answer("302 Found\r\nlocation: /plain", ""),
        "/plain" => answer("200 OK", r#"{"relays":["wss://b.example.com"]}"#),
        "/inside" => answer("302 Found\r\nlocation: http://inside.test/plain", ""),
        "/large" => {
            let pad = " ".repeat(4 << 20);
            answer(
                "200 OK",
                &format!(r#"{{"relays":["wss://large.example.com"]}}{pad}"#),
            )
        }
        "/text" => answer("200 OK", "wss://text.example.com"),
        _ => answer(
            "500 Internal Server Error",
            r#"["wss://error.example.com"]"#,
        ),
    })
    .await;
    let mut hosts = Fixed::default();
    hosts.0.insert("lists.test".into(), vec![addr.ip()]);
    let private = IpAddr::from([10, 0, 0, 7]);
    hosts.0.insert("inside.test".into(), vec![private]);
    let directory = |name: &str, path: &str| Directory {
        name: name.to_owned(),
        url: HttpUrl::parse(&format!("http://lists.test:{}/{name}", addr.port())).unwrap(),
        path: JsonPath::parse(path).unwrap(),
    };
    let options = Options {
        directories: vec![
            directory("list", "$.relays[*].url"),
            directory("moved", "$.relays"),
            directory("inside", "$.relays"),
            directory("large", "$.relays"),
            directory("text", "$"),
            directory("error", "$"),
        ],
        subscribe: false,
        own: Some(canonical("wss://own.example.com/relay").unwrap()),
    };
    let run = Run::start(&db, hosts, options, Vec::new()).await;
    let last = "discover:directory:error";
    run.passed(&db, last, T0).await;
    let sources: BTreeSet<(String, String, bool)> = db
        .postgres()
        .query(
            "SELECT url, discovered_source, discovered_from IS NULL FROM candidate",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let entered = |url: &str, name: &str| (url.to_owned(), format!("directory:{name}"), true);
    assert_eq!(
        sources,
        BTreeSet::from([
            entered("wss://a.example.com", "list"),
            entered("wss://b.example.com", "moved"),
        ])
    );
    let day = [
        "/list", "/moved", "/plain", "/inside", "/large", "/text", "/error",
    ];
    assert_eq!(*got.lock().unwrap(), day);

    // A pass before the day is over asks none; `discover:event` has no event, so the lock tells its end.
    run.tick_at(T0 + 10 * MIN).await;
    run.tick_at(T0 + DAY).await;
    run.passed(&db, last, T0 + DAY).await;
    assert_eq!(*got.lock().unwrap(), [day, day].concat());
    run.stop().await;
}

// Property: a directory that redirects to a host with no room is asked again in the next pass and not a day later.
// Restricted: the room that is missing here is a pause of that host. Source of truth: docs/spec/census.md#sources
// (configured directories); the paths that the two servers got and SQL.
#[tokio::test]
async fn a_redirect_with_no_room_waits_for_the_next_pass() {
    let db = TempDb::new().await;
    let (addr, plain) = site(|_| answer("200 OK", r#"{"relays":["wss://a.example.com"]}"#)).await;
    let to = format!("http://busy.test:{}/plain", addr.port());
    let moved = move |_: &str| answer(&format!("302 Found\r\nlocation: {to}"), "");
    let (from, moves) = site(moved).await;
    let mut hosts = Fixed::default();
    hosts.0.insert("busy.test".into(), vec![addr.ip()]);
    hosts.0.insert("lists.test".into(), vec![from.ip()]);
    let relay = db
        .postgres()
        .query_one(
            "WITH h AS (INSERT INTO host (name, network) VALUES ('busy.test', 'clearnet') RETURNING id) \
             INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, discovered_source, \
               recheck_at) \
             SELECT $1, 1, id, 'clearnet', 'dormant', now(), now(), 'operator', $2 FROM h RETURNING id",
            &[&format!("ws://busy.test:{}", addr.port()), &at(T0 + DAY)],
        )
        .await
        .unwrap();
    let relay = RelayId(relay.get::<_, i32>(0).cast_unsigned());
    let others = Coordination::connect(&db.postgres_url()).await.unwrap();
    let paused = others.pause_host(relay, at(T0), at(T0 + 5 * MIN), 300);
    paused.await.unwrap();
    let options = Options {
        directories: vec![Directory {
            name: "list".to_owned(),
            url: HttpUrl::parse(&format!("http://lists.test:{}/list", from.port())).unwrap(),
            path: JsonPath::parse("$.relays").unwrap(),
        }],
        subscribe: false,
        own: None,
    };
    let run = Run::start(&db, hosts, options, Vec::new()).await;
    until("the first pass has ended", async || {
        !moves.lock().unwrap().is_empty() && run.store.discovery().await.unwrap().is_some()
    })
    .await;
    let job = "discover:directory:list";
    assert_eq!(position(&db, job).await, None, "it waits for a day");
    assert!(plain.lock().unwrap().is_empty());

    run.tick_at(T0 + 10 * MIN).await;
    run.passed(&db, job, T0 + 10 * MIN).await;
    assert_eq!(*moves.lock().unwrap(), ["/list", "/list"]);
    assert_eq!(*plain.lock().unwrap(), ["/plain"]);
    assert_eq!(candidates(&db, "%").await, urls(["wss://a.example.com"]));
    run.stop().await;
}

// Property: a path has the form `$`, `.name`, `['name']`, `[*]`; the value there is a URL or a list of URLs, and a value
// of another type names nothing. Source of truth: docs/spec/config.md#census (the example `$.relays[*].url`) and
// docs/spec/census.md#sources (the path form).
#[test]
fn json_path() {
    let urls = |path: &str, answer: &str| {
        let answer = serde_json::from_str(answer).unwrap();
        JsonPath::parse(path).map(|p| p.urls(&answer))
    };
    let nested = r#"{"relays":[{"url":"a"},{"url":["b","c"]},{"url":7},"d"],"x.y":"e"}"#;
    let some = |list: &[&str]| Some(list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    assert_eq!(urls("$.relays[*].url", nested), some(&["a", "b", "c"]));
    assert_eq!(urls("$.relays", nested), some(&["d"]));
    assert_eq!(urls("$['x.y']", nested), some(&["e"]));
    assert_eq!(urls("$", r#"["a","b"]"#), some(&["a", "b"]));
    assert_eq!(urls("$.none[*]", nested), some(&[]));
    for bad in [
        "", "relays", "$relays", "$.", "$..a", "$[0]", "$['a", "$.a[*",
    ] {
        assert_eq!(JsonPath::parse(bad), None, "{bad}");
    }
}
