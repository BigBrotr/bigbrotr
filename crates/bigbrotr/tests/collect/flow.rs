//! The byte pools of collect as `/metrics` of the role shows them (docs/spec/flow.md#permits,
//! docs/spec/flow.md#idle-pools, docs/spec/flow.md#metrics): the size of each pool from the start, the bytes of a
//! request that waits, and every pool at 0 once the process is idle. The tests read nothing from inside the process.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::Event;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::{sized_at, synthetic_at};
use bigbrotr_replay::{Class, Config, Hostile, Nip77, Rate, Refusal, Server};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::testkit::TempDb;

use super::common::role::{Collect, DEADLINE, RELAYS_AT, count, env, live_open, urls, wait_until};
use super::history::history_env;
use super::served::{listening, scrape};

const POOLS: [&str; 3] = ["live", "history", "message"];
/// The reservation of the first page of a walk, 500 events (docs/spec/collect.md#page) of 2,500 B
/// (docs/spec/flow.md#permits, item 3).
const PAGE_BYTES: f64 = 1_250_000.0;
/// The history corpus every relay holds: events of 2 days ago, so `since = "3 days"` asks them and their months are
/// hot (docs/spec/flow.md#epoch): no row waits in a cold buffer for 300 s.
const CORPUS: usize = 60;
/// The relays of a run (docs/spec/flow.md#idle-pools: the gate run is 20 replay relays).
const RELAYS: usize = 20;
/// The message of the live event above 128 KiB (docs/spec/flow.md#idle-pools, #permits item 5).
const BIG: usize = 200 * 1024;
/// The rate of the relay that sends it: its frame comes in over 7 s.
const BIG_PER_S: usize = 32 * 1024;

fn bytes(pool: &str) -> String {
    format!("bb_permits_bytes{{pool=\"{pool}\"}}")
}

fn capacity(pool: &str) -> String {
    format!("bb_permits_capacity_bytes{{pool=\"{pool}\"}}")
}

fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The pools of a scrape that hold more bytes than their size: a gauge set outside the lock of its pool, or a
/// second pool on the same handle, shows here.
fn over(samples: &HashMap<String, f64>) -> Vec<String> {
    POOLS
        .iter()
        .filter(|p| samples.get(&bytes(p)) > samples.get(&capacity(p)))
        .map(|p| {
            format!(
                "{p}: {:?} of {:?}",
                samples.get(&bytes(p)),
                samples.get(&capacity(p))
            )
        })
        .collect()
}

/// The address of the second half of the relays. Each address has 12 sockets beside the live ones
/// (docs/spec/collect.md#limits) and a history socket closes after 10 min idle: on one address the history of 8 of
/// 20 relays would wait 10 min for a socket.
const SECOND_AT: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);

/// `RELAYS` replay relays, half on `RELAYS_AT` (`r<i>.replay.test`) and half on `SECOND_AT` (`s<i>.replay.test`); on
/// each address the first half `paged`, the rest NIP-77, and `hostile` as the last relays of the second address. Each
/// holds the history corpus but `alone`: a `paged` relay of a server of its own on `SECOND_AT` (`t0.replay.test`)
/// with no corpus, in the last place of the second half. Each has its class written before the start, as a probe of
/// now, so the first plan step asks its history at once.
struct Relays {
    nets: Vec<bigbrotr_replay::Handle>,
    /// The server of each relay and its index there, by its index in `urls`.
    places: Vec<(usize, usize)>,
    urls: Vec<String>,
    /// The registry id of each relay, by its index in `urls`.
    ids: Vec<u32>,
}

impl Relays {
    async fn spawn(db: &TempDb, hostile: Vec<Hostile>, alone: Option<Hostile>) -> Relays {
        let half = RELAYS / 2;
        let classes = |normal: usize| -> Vec<Class> {
            (0..half)
                .map(|i| {
                    if i < half / 2 || i >= normal {
                        Class::Paged
                    } else {
                        Class::Nip77(Nip77::default())
                    }
                })
                .collect()
        };
        let corpus = synthetic_at(CORPUS, now_s() - 2 * 86_400);
        // The relays of the second address that are not normal: `hostile`, then `alone`.
        let others = hostile.len() + usize::from(alone.is_some());
        let mut servers = vec![
            (RELAYS_AT, corpus.clone(), half, Vec::new(), "r"),
            (SECOND_AT, corpus, half - others, hostile, "s"),
        ];
        if let Some(alone) = alone {
            servers.push((SECOND_AT, Vec::new(), 0, vec![alone], "t"));
        }
        let (mut nets, mut places, mut all) = (Vec::new(), Vec::new(), Vec::new());
        for (net, (at, corpus, normal, hostile, prefix)) in servers.into_iter().enumerate() {
            let relays = normal + hostile.len();
            let config = Config {
                corpus,
                relays: normal,
                rate: Rate::off(),
                hostile,
                classes: classes(normal),
                served_log: None,
            };
            let handle = Server::spawn_with_paths_on(at, config, Vec::new())
                .await
                .unwrap();
            all.extend(
                urls(&handle)
                    .iter()
                    .map(|u| u.replacen("ws://r", &format!("ws://{prefix}"), 1)),
            );
            places.extend((0..relays).map(|i| (net, i)));
            nets.push(handle);
        }
        let classes = [classes(half), classes(half - others)].concat();
        let ids = probed(db, &all, &classes).await;
        Relays {
            nets,
            places,
            urls: all,
            ids,
        }
    }

    /// Pushes `event` live on relay `i`.
    fn publish(&self, i: usize, event: Event) {
        let (net, at) = self.places[i];
        self.nets[net].publish(at, event);
    }

    /// collect with history on these relays: each name at the address of its server.
    fn collect(&self, db: &TempDb) -> Collect {
        let mut env = history_env(db, &self.urls);
        let hosts: Vec<String> = self
            .urls
            .iter()
            .enumerate()
            .map(|(i, u)| {
                let at = if i < RELAYS / 2 { RELAYS_AT } else { SECOND_AT };
                format!("{}={at}", canonical(u).unwrap().host())
            })
            .collect();
        for (key, value) in &mut env {
            if *key == "BB_TEST_HOSTS" {
                *value = hosts.join(",");
            }
        }
        Collect::spawn(&env, &["-v"], Stdio::null())
    }
}

/// The registry ids of the relays of `urls`, each with its class of `classes` written as a probe of now, so the first
/// plan step asks its history at once.
pub(super) async fn probed(db: &TempDb, urls: &[String], classes: &[Class]) -> Vec<u32> {
    let mut ids = Vec::new();
    for (url, class) in urls.iter().zip(classes) {
        let relay = db
            .store()
            .relay_id(&canonical(url).unwrap(), "operator")
            .await
            .unwrap();
        let probe = Probe {
            history_filter: None,
            class: Some(match class {
                Class::Paged => bigbrotr_core::Class::Paged,
                Class::Nip77(_) => bigbrotr_core::Class::Nip77,
            }),
            probed_at: Some(SystemTime::now()),
            auth_required: Some(false),
            broad_filters_refused: None,
            again_at: None,
        };
        db.store()
            .write_probe(relay, SystemTime::now(), &probe)
            .await
            .unwrap();
        ids.push(relay.0);
    }
    ids
}

/// The history sessions in the record of `relays`: (open, ended).
async fn history_sessions(db: &TempDb, relays: &[u32]) -> (u64, u64) {
    db.clickhouse()
        .query(
            "SELECT countIf(status = 'open'), countIf(status != 'open') FROM sessions FINAL \
             WHERE method IN ('req', 'neg') AND has(?, relay)",
        )
        .bind(relays)
        .fetch_one()
        .await
        .unwrap()
}

/// The lines of `log` with the message `msg` about `relay`, oldest first; a line that is not whole yet is none.
fn lines_of(log: &str, msg: &str, relay: u32) -> Vec<serde_json::Value> {
    log.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|l| l["msg"] == msg && l["relay_id"] == relay)
        .collect()
}

/// The history sessions of `relay` that run now, by the log of collect: the record has no row of one whose request has no
/// answer yet (docs/spec/collect.md#asked).
fn history_runs(c: &Collect, relay: u32) -> usize {
    // One reading of the log for both: each end has its start before it.
    let log = c.log();
    let count = |msg| lines_of(&log, msg, relay).len();
    count("history session starts") - count("history session ends")
}

/// The id of the newest history session of `relay`, by the log of collect, when it asks the second `at`. A session lies in
/// one month (docs/spec/collect.md#scheduler, rule 2), so on the first days of a month `since = "3 days"` gives a relay two,
/// and one of them asks no event.
fn newest_run(c: &Collect, relay: u32, at: u64) -> Option<u64> {
    let starts = lines_of(&c.log(), "history session starts", relay);
    let of = |key: &str| starts.last().unwrap()[key].as_u64().unwrap();
    (of("t_from") <= at && at < of("t_to")).then(|| of("session"))
}

/// Every relay of `relays` has ended a history session, and none runs or is open in the record.
pub(super) async fn history_done(db: &TempDb, c: &Collect, relays: &[u32]) -> bool {
    for &r in relays {
        let (open, ended) = history_sessions(db, &[r]).await;
        if open > 0 || ended == 0 || history_runs(c, r) > 0 {
            return false;
        }
    }
    true
}

/// The idle reading of docs/spec/flow.md#idle-pools, after the replay `Handle` is dropped: no relay can send, so no
/// pool takes a byte again, and a permit that is still held falls only if it is not leaked. Waits until
/// `bb_store_cold_bytes` is 0 and each pool reads 0; a leaked permit never returns, so it fails at the deadline.
async fn idle_reads_zero(c: &Collect, addr: SocketAddr) {
    let last = std::sync::Mutex::new(HashMap::new());
    wait_until("cold bytes 0 and every pool at 0 bytes", c, || async {
        let now = scrape(addr).await.unwrap();
        let idle = now.get("bb_store_cold_bytes") == Some(&0.0)
            && POOLS.iter().all(|p| now.get(&bytes(p)) == Some(&0.0));
        *last.lock().unwrap() = now;
        idle
    })
    .await;
    let last = last.into_inner().unwrap();
    for p in POOLS {
        assert!(last[&capacity(p)] > 0.0, "{p}: {last:?}");
    }
}

// flow::pools_return_to_zero_when_idle. Property: no permit of a collect run outlives its session and its rows
// (docs/spec/flow.md#idle-pools). 20 replay relays: 19, 10 `paged` and 9 NIP-77, hold 60 events of 2 days ago, which
// history asks (`since = "3 days"`); each of the 20 pushes 1 new event live; the last relay, with no corpus and slow
// (`BIG_PER_S`), also pushes one event of `BIG` bytes of now (a hot month), whose frame takes the bytes above 128 KiB
// from the message pool before it is read (item 5). A scrape while that slow frame comes in shows the message pool in
// use: so the idle reading of `message` comes after a use, never at 0 by construction. Once each relay has ended its
// history and the record holds a sighting of all 81 events and a `live` one of the 21, the replay `Handle` is
// dropped: then `bb_store_cold_bytes` reaches 0 and each of `live`, `history` and `message` reads 0 bytes. Race: every
// scrape of the run, taken while the relays send, has no pool above its size. Restricted: the NIP-77 sessions hold
// history permits until their checks pass (item 4). Hostile: the frame of `BIG` bytes. Source of
// truth: the 81 ids given to the replay relays, the large one by its id; the session rows of the record; the spec rule
// that a leaked permit never returns, so one idle reading sees every leak of the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pools_return_to_zero_when_idle() {
    let db = TempDb::new().await;
    let relays = Relays::spawn(
        &db,
        Vec::new(),
        Some(Hostile::Slow {
            bytes_per_s: BIG_PER_S,
        }),
    )
    .await;
    let c = relays.collect(&db);
    let addr = listening(&c).await;
    live_open(&db, &c, u64::try_from(RELAYS).unwrap()).await;
    let live = synthetic_at(RELAYS, now_s());
    for (i, e) in live.iter().enumerate() {
        relays.publish(i, e.clone());
    }
    let big = sized_at(BIG, now_s());
    relays.publish(RELAYS - 1, big.clone());
    // The frame comes at `BIG_PER_S`, so it is read for seconds and scrapes every 100 ms see its bytes.
    wait_until("a scrape shows the message pool in use", &c, || async {
        let now = scrape(addr).await.unwrap();
        assert_eq!(over(&now), Vec::<String>::new());
        now.get(&bytes("message")) > Some(&0.0)
    })
    .await;
    let all = u64::try_from(CORPUS + RELAYS + 1).unwrap();
    // The sightings, not the events: an epoch inserts its `events` rows before its `sightings` rows
    // (docs/spec/data.md#write-chain), so a reading between the two finds all 81 events and no sighting of the last
    // ones (#1625). The `live` sightings by name: a later history window asks up to now, so a `req` copy of a live
    // event can come too, and in another epoch. A lost live copy never comes, so it fails at the deadline.
    wait_until(
        "the record holds a sighting of every event and a live one of each live event, every history ended",
        &c,
        || async {
            let now = scrape(addr).await.unwrap();
            assert_eq!(over(&now), Vec::<String>::new());
            count(&db, "SELECT uniqExact(id) FROM sightings").await == all
                && count(
                    &db,
                    "SELECT uniqExact(id) FROM sightings WHERE method = 'live'",
                )
                .await
                    == u64::try_from(RELAYS + 1).unwrap()
                && history_done(&db, &c, &relays.ids).await
        },
    )
    .await;
    let stored: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events WHERE hex(id) = ? AND length(content) > 128 * 1024")
        .bind(hex::encode_upper(big.id.0))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(stored, 1);

    drop(relays);
    idle_reads_zero(&c, addr).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

/// The sizes that `bigbrotr config check --json` plans for the file of `env`: (live, history cap, message pool).
fn planned(env: &[(&str, String)]) -> [f64; 3] {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["config", "check", "--json"])
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .output()
        .unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], true, "{doc}");
    let plan = &doc["collect"];
    ["live_pool_bytes", "history_cap_bytes", "message_pool_bytes"]
        .map(|k| plan[k].as_f64().unwrap_or_else(|| panic!("{k}: {plan}")))
}

// flow::pool_gauges_show_derived_sizes. Property: the first scrape of collect that lists a pool shows the size of
// each pool that the configuration gives for the relays that it names (docs/spec/flow.md#permits), and no pool above it: the
// process builds its pools once, with the handles of the served registry, and the registry has the same two relays. The actors may read already, so the bytes in use can be above
// 0. Twice: at the memory of the role tests (8 GB) and at a smaller one (6 GB, restricted), whose history cap is
// smaller. Race: a scrape during the start, before the pools exist, lists none of them, never a size of 0. Source of truth: the plan of `bigbrotr config check --json` for the same
// file (docs/spec/config.md#config-check); the message pool is 64 MiB (docs/spec/flow.md#permits, item 5).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pool_gauges_show_derived_sizes() {
    let mut sizes = Vec::new();
    for memory in ["8GB", "6GB"] {
        let db = TempDb::new().await;
        let net = bigbrotr_replay::Server::spawn_on(
            RELAYS_AT,
            Config {
                corpus: Vec::new(),
                relays: 2,
                rate: Rate::off(),
                hostile: Vec::new(),
                classes: Vec::new(),
                served_log: None,
            },
        )
        .await
        .unwrap();
        let urls = urls(&net);
        let env = env(&db, &urls);
        // The file of `env`, at `memory`.
        let file = &env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap().1;
        let text = std::fs::read_to_string(file)
            .unwrap()
            .replace("memory = \"8GB\"", &format!("memory = \"{memory}\""));
        std::fs::write(file, text).unwrap();
        let want = planned(&env);
        assert_eq!(want[2], f64::from(64u32 << 20));

        let c = Collect::spawn(&env, &["-v"], Stdio::null());
        let addr = listening(&c).await;
        let first = std::sync::Mutex::new(HashMap::new());
        wait_until("a scrape lists the pools", &c, || async {
            let now = scrape(addr).await.unwrap();
            let listed = POOLS
                .iter()
                .filter(|p| now.contains_key(&capacity(p)))
                .count();
            assert!(listed == 0 || listed == 3, "{now:?}");
            *first.lock().unwrap() = now;
            listed == 3
        })
        .await;
        let first = first.into_inner().unwrap();
        let got = POOLS.map(|p| first[&capacity(p)]);
        assert_eq!(got, want, "{memory}: {first:?}");
        assert_eq!(over(&first), Vec::<String>::new());
        sizes.push(got);
        // The pools are listed before the role takes its signals: a SIGTERM in between ends the process by its default.
        wait_until("collect starts", &c, || async {
            c.count("collect starts") == 1
        })
        .await;
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
    }
    assert!(sizes[1][1] < sizes[0][1], "{sizes:?}");
}

// flow::slow_relay_gives_its_permit_back. Property: a history request holds the reservation of its answer while it is
// out, and gives it back when 30 s of silence close it (docs/spec/flow.md#permits, item 3; docs/spec/collect.md,
// "Silence"; docs/spec/code.md#replay, `Slow`). Of the 20 relays of the first test, the last writes 4 bytes a second
// (hostile): its `EOSE` of the live `REQ` comes in seconds, the first `EVENT` of a history page in minutes. Once the
// 19 others have ended their history and the slow relay's history session runs, a scrape shows
// history bytes: only its request can hold them (a relay whose history ended asks no window again in the run). Then its session ends `interrupted` and, with the replay relays
// still up, the history pool reads 0: the permit came back by the silence, not by a closed socket. After the
// `Handle` is dropped every pool reads 0, as in the first test. Race: the silence ends the request while the other
// relays' rows are acknowledged. Source of truth: the session rows of the record; the starts and ends in the log of
// collect, as a session with no answer has no row (docs/spec/collect.md#asked); the 30 s silence rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_relay_gives_its_permit_back() {
    let db = TempDb::new().await;
    let relays = Relays::spawn(&db, vec![Hostile::Slow { bytes_per_s: 4 }], None).await;
    let (others, slow) = relays.ids.split_at(RELAYS - 1);
    let c = relays.collect(&db);
    let addr = listening(&c).await;
    live_open(&db, &c, u64::try_from(RELAYS).unwrap()).await;

    // The scrape falls between two readings that both find the slow request out, with no row as nothing answered it,
    // and the others ended.
    let only_slow_out = || async {
        history_runs(&c, slow[0]) == 1
            && history_sessions(&db, slow).await.0 == 0
            && history_done(&db, &c, others).await
    };
    wait_until(
        "a scrape while only the slow relay has a history request out shows history bytes",
        &c,
        || async {
            if !only_slow_out().await {
                return false;
            }
            let now = scrape(addr).await.unwrap();
            assert_eq!(over(&now), Vec::<String>::new());
            now[&bytes("history")] > 0.0 && only_slow_out().await
        },
    )
    .await;

    wait_until(
        "the silence ends the slow request, its bytes come back",
        &c,
        || async {
            let interrupted: u64 = db
                .clickhouse()
                .query(
                    "SELECT count() FROM sessions FINAL WHERE relay = ? AND method = 'req' \
                 AND status = 'interrupted'",
                )
                .bind(slow[0])
                .fetch_one()
                .await
                .unwrap();
            let now = scrape(addr).await.unwrap();
            interrupted > 0 && now[&bytes("history")] == 0.0
        },
    )
    .await;

    drop(relays);
    idle_reads_zero(&c, addr).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

/// The address of the relays of `history_pool_returns_to_zero` that fill it: `FULL` relays, 12 history places beside
/// the live sockets (docs/spec/collect.md#limits), so 2 history dials wait for a place.
const FULL_AT: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 4);
const FULL: usize = 14;

/// The status of each history session of `relay` in the record, oldest first.
async fn statuses(db: &TempDb, relay: u32) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT toString(status) FROM sessions FINAL WHERE relay = ? AND method IN ('req', 'neg') ORDER BY id",
        )
        .bind(relay)
        .fetch_all()
        .await
        .unwrap()
}

// flow::history_pool_returns_to_zero (#1860). Property: no history permit outlives its
// session, whatever way the session ends, and a dial that waits holds none (#1861): after history sessions that end
// `ok`, `refused`, `interrupted` by the stop of their relay and with a failed fetch, and 2 whose dial waits for a place,
// the history pool reads 0 once the relays are stopped and the store is idle. 14 paged replay relays on `FULL_AT` hold
// 60 events of 2 days ago: 12 end `ok` and keep their idle history sockets, which hold the 12 places of the address for
// 10 min, so the other 2 run with a dial that waits, and no row (docs/spec/collect.md#asked). On `RELAYS_AT`, with 5 other events: a NIP-77 relay that
// announces them and serves none (`Hostile::AdvertisePopular`), whose session has them as `missing` after 3 failed
// fetches of each (fewer than 10: no `violation`), and ends `refused_size`, as no answer shows its set whole; a paged relay that writes 4 bytes a second (`Hostile::Slow`), whose
// session is open when the test drops the servers; and a NIP-77 relay with 10 events of its own that refuses each
// request by ids (`Refusal::RateLimitedIds`), so its session ends `refused` at its first body request.
// Hostile: the refusal, the announced ids that are never served, the slow relay. Restricted: a full address. Race: the
// stop of the relays while a request is out and while 2 dials wait. Source of truth: the pool's own count on
// `/metrics` (`bb_permits_bytes{pool="history"}`) and the bytes that the session of each relay holds
// (`relay_status.credit_bytes`), both 0, and in the message of a failure with each session; `sessions FINAL`; the spec rule that a leaked permit
// never returns, so a leak fails at the deadline. The 2 waiting dials are judged while they wait, before the stop: with
// the reservation of a walk in each, the pool never holds the one page of the slow relay alone. After the stop the idle
// sockets close, the dials get their places and fail, and what they held would come back too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_pool_returns_to_zero() {
    let db = TempDb::new().await;
    let base = now_s() - 2 * 86_400;
    let full = Server::spawn_with_paths_on(
        FULL_AT,
        Config {
            corpus: synthetic_at(CORPUS, base),
            relays: FULL,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: vec![Class::Paged; FULL],
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    let others = Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus: synthetic_at(5, base + 3_600),
            relays: 0,
            rate: Rate::off(),
            hostile: vec![Hostile::AdvertisePopular, Hostile::Slow { bytes_per_s: 4 }],
            classes: vec![Class::Nip77(Nip77::default()), Class::Paged],
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    // Events that no other relay holds: its fetch asks it first.
    let refusing = Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus: synthetic_at(10, base + 7_200),
            relays: 0,
            rate: Rate::off(),
            hostile: vec![Hostile::Refuse(Refusal::RateLimitedIds { retry_ms: None })],
            classes: vec![Class::Nip77(Nip77::default())],
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    let named = |net: &bigbrotr_replay::Handle, prefix: &str| -> Vec<String> {
        urls(net)
            .iter()
            .map(|u| u.replacen("ws://r", &format!("ws://{prefix}"), 1))
            .collect()
    };
    let (full_urls, mut other_urls) = (named(&full, "f"), named(&others, "o"));
    other_urls.extend(named(&refusing, "p"));
    let all_urls = [full_urls.clone(), other_urls.clone()].concat();
    let full_ids = probed(&db, &full_urls, &vec![Class::Paged; FULL]).await;
    let other_ids = probed(
        &db,
        &other_urls,
        &[
            Class::Nip77(Nip77::default()),
            Class::Paged,
            Class::Nip77(Nip77::default()),
        ],
    )
    .await;
    let [advertise, slow, refused] = [other_ids[0], other_ids[1], other_ids[2]];
    let mut env = history_env(&db, &all_urls);
    let hosts: Vec<String> = all_urls
        .iter()
        .map(|u| {
            let at = if full_urls.contains(u) {
                FULL_AT
            } else {
                RELAYS_AT
            };
            format!("{}={at}", canonical(u).unwrap().host())
        })
        .collect();
    for (key, value) in &mut env {
        if *key == "BB_TEST_HOSTS" {
            *value = hosts.join(",");
        }
    }
    let c = Collect::spawn(&env, &["-v"], Stdio::null());
    let addr = listening(&c).await;

    wait_until(
        "12 full relays ok and 2 that run with no row, a refused session, a failed fetch",
        &c,
        || async {
            let mut ok = 0;
            let mut waiting = 0;
            for &r in &full_ids {
                let s = statuses(&db, r).await;
                let done = s.iter().any(|s| s == "ok");
                ok += usize::from(done);
                // On slow engines the credit can be 0 at first: then a session that ended `no_credit` comes before it.
                let no_row = s.iter().all(|s| s == "no_credit");
                waiting += usize::from(no_row && history_runs(&c, r) == 1);
            }
            let failed_fetch: u64 = db
                .clickhouse()
                .query("SELECT count() FROM sessions FINAL WHERE relay = ? AND method = 'neg' AND status = 'refused_size' AND missing > 0")
                .bind(advertise)
                .fetch_one()
                .await
                .unwrap();
            ok == FULL - 2
                && waiting == 2
                && failed_fetch > 0
                && statuses(&db, refused).await.iter().any(|s| s == "refused")
        },
    )
    .await;
    // The silence of 30 s ends each request of the slow relay for its events, and the plan asks it again: the stop comes
    // while one is out. The pool then holds the reservation of its page and no more: the 2 dials that wait hold nothing.
    let session = std::cell::Cell::new(0);
    wait_until(
        "a request of the slow relay out, its page alone in the pool while 2 dials wait",
        &c,
        || async {
            let waiting = full_ids.iter().filter(|r| history_runs(&c, **r) == 1);
            if waiting.count() != 2 || history_runs(&c, slow) != 1 {
                return false;
            }
            let Some(run) = newest_run(&c, slow, base + 3_600) else {
                return false;
            };
            session.set(run);
            scrape(addr).await.unwrap().get(&bytes("history")) == Some(&PAGE_BYTES)
        },
    )
    .await;
    drop((full, others, refusing));
    // By the log: a request on the idle socket of its session of another month gets no answer from a relay that stops,
    // and such a session has no row (docs/spec/collect.md#asked).
    wait_until("that session of the slow relay interrupted", &c, || async {
        let ends = lines_of(&c.log(), "history session ends", slow);
        let of =
            |l: &&serde_json::Value| l["session"] == session.get() && l["status"] == "interrupted";
        ends.iter().filter(of).count() == 1
    })
    .await;

    // The idle reading, with the bytes of each relay's history requests beside the pool's own count.
    let first = std::time::Instant::now();
    loop {
        let now = scrape(addr).await.unwrap();
        let held: Vec<(i32, i64)> = db
            .postgres()
            .query(
                "SELECT relay, credit_bytes FROM relay_status WHERE credit_bytes > 0 ORDER BY relay",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        let pool = now.get(&bytes("history")).copied();
        if now.get("bb_store_cold_bytes") == Some(&0.0) && pool == Some(0.0) && held.is_empty() {
            break;
        }
        if first.elapsed() >= DEADLINE {
            let sessions: Vec<(u32, u64, String, u64)> = db
                .clickhouse()
                .query(
                    "SELECT relay, id, toString(status), bytes FROM sessions FINAL \
                     WHERE method IN ('req', 'neg') ORDER BY relay, id",
                )
                .fetch_all()
                .await
                .unwrap();
            panic!(
                "history pool {pool:?} B; history bytes by relay {held:?}; full relays {full_ids:?}; sessions \
                 (relay, id, status, bytes) {sessions:?}; log:\n{}",
                c.log()
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    idle_reads_zero(&c, addr).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

/// The relays of `relays` whose `ok` history sessions cover all from `oldest` to `newest` or beyond.
async fn covered(db: &TempDb, relays: &[u32], oldest: u64, newest: u64) -> u64 {
    db.clickhouse()
        .query(
            "SELECT count() FROM (SELECT relay, sumIf(t_to - t_from, status = 'ok') AS ok, min(t_from) AS from, \
             max(t_to) AS to, to - from AS span FROM sessions FINAL WHERE method IN ('req', 'neg') AND has(?, relay) \
             GROUP BY relay) WHERE ok >= span AND from <= ? AND to >= ?",
        )
        .bind(relays)
        .bind(oldest)
        .bind(newest)
        .fetch_one()
        .await
        .unwrap()
}

/// `status <args>` on the rows of `db`, with the file of the collect of `env`.
fn status(env: &[(&str, String)], args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("status")
        .args(args)
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

/// Collect with history on a `paged` relay that serves `corpus` and, with `hostile`, a second one of that kind, with
/// `bandwidth` in its file and a tick of 1 s; waits until `bottleneck` of `status --json` is `want` and the last line of
/// `status collect -v` is `line`. While they are, `relays.history_done` of that document is `done`, and so is the count
/// by SQL.
async fn limits_now(corpus: Vec<Event>, hostile: Vec<Hostile>, want: &str, line: &str, done: u64) {
    let db = TempDb::new().await;
    let relays = 1 + hostile.len();
    let config = Config {
        corpus,
        relays: 1,
        rate: Rate::off(),
        hostile,
        classes: vec![Class::Paged; relays],
        served_log: None,
    };
    let net = Server::spawn_with_paths_on(RELAYS_AT, config, Vec::new())
        .await
        .unwrap();
    let urls = urls(&net);
    let ids = probed(&db, &urls, &vec![Class::Paged; relays]).await;
    let mut env = history_env(&db, &urls);
    let file = env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap();
    let text = std::fs::read_to_string(&file.1).unwrap();
    let limited = text
        .replacen("[resources]\n", "[resources]\nbandwidth = \"20KB/s\"\n", 1)
        .replacen("since = \"3 days\"", "since = \"40 days\"", 1);
    assert!(limited.contains("20KB/s") && limited.contains("40 days"));
    // Below `since` history asks for the present state of people, a session at each step of 30 s: seven for a relay that
    // has none of it.
    let kinds = "\n[collect.kinds]\n\"0\" = \"skip\"\n\"3\" = \"skip\"\n\"10002\" = \"skip\"\n";
    std::fs::write(&file.1, limited + kinds).unwrap();
    env.push(("BB_TEST_TICK", "1".to_owned()));
    let newest = now_s();
    // `since` is the start of a day, which can end while the test runs.
    let oldest = newest - 39 * 86_400;
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until(&format!("{want}: {line}"), &c, || async {
        let text = status(&env, &["collect", "-v"]);
        let doc: serde_json::Value = serde_json::from_str(&status(&env, &["--json"])).unwrap();
        let of = &doc["roles"]["collect"];
        let by_sql = covered(&db, &ids, oldest, newest).await;
        of["bottleneck"] == want
            && text.lines().last() == Some(line)
            && of["relays"]["history"] == relays
            && of["relays"]["history_done"] == done
            && by_sql == done
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

// flow::rule_values_from_state (#1874). Property: `status` names what limits history from the state of a collect that
// runs: `sockets`, and `history bandwidth` on the screen, while the pages of the one relay come at `bandwidth`; `sockets`
// while the only relay with work left is inside a slow request; `hosts` while the pause of a host holds the only history
// that is due. These two are no stage at its limit, so the screen names no bottleneck. Each relay has events in two
// months. The one beside a hostile relay ends its windows, and `relays.history_done` counts it alone.
// Hostile: a relay that writes 4 bytes a second, and one that refuses each request with `rate-limited:`. Restricted: a
// `bandwidth` of 20 kB a second, which the 3 MB of the relay fill for 150 s; the rule needs 54 s of them. Source of
// truth: docs/spec/flow.md#status (the bottleneck rule); `sessions` by SQL (`covered`); the relays of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rule_values_from_state() {
    let months = [now_s() - 2 * 86_400, now_s() - 35 * 86_400];
    let large = months.map(|at| (0..750).map(move |i| sized_at(2_000, at + i)));
    let few = months.map(|at| synthetic_at(CORPUS, at)).concat();
    let calm = "no bottleneck now: no stage is at its limit.";
    let refuses = Hostile::Refuse(Refusal::RateLimited { per_minute: 0 });
    tokio::join!(
        limits_now(
            large.into_iter().flatten().collect(),
            Vec::new(),
            "sockets",
            "bottleneck now: history bandwidth (20KB/s).",
            0
        ),
        limits_now(
            few.clone(),
            vec![Hostile::Slow { bytes_per_s: 4 }],
            "sockets",
            calm,
            1
        ),
        limits_now(few, vec![refuses], "hosts", calm, 1),
    );
}
