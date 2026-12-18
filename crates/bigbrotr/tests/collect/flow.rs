//! The byte pools of collect as `/metrics` of the role shows them (docs/spec/flow.md#permits,
//! docs/spec/flow.md#idle-pools, docs/spec/flow.md#metrics): the size of each pool from the start, the bytes of a
//! request that waits, and every pool at 0 once the process is idle. The tests read nothing from inside the process.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::Event;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_replay::{Class, Config, Hostile, Nip77, Rate, Server};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::testkit::TempDb;

use super::common::role::{Collect, RELAYS_AT, count, env, live_open, urls, wait_until};
use super::history::history_env;
use super::served::{listening, scrape};

const POOLS: [&str; 3] = ["live", "history", "message"];
/// The page that the probe of each relay names.
const PAGE: i32 = 500;
/// The history corpus every relay holds: events of 2 days ago, so `since = "3 days"` asks them and their months are
/// hot (docs/spec/flow.md#epoch): no row waits in a cold buffer for 300 s.
const CORPUS: usize = 60;
/// The relays of a run (docs/spec/flow.md#idle-pools: the gate run is 20 replay relays).
const RELAYS: usize = 20;

fn bytes(pool: &str) -> String {
    format!("bb_core_permits_bytes{{pool=\"{pool}\"}}")
}

fn capacity(pool: &str) -> String {
    format!("bb_core_permits_capacity_bytes{{pool=\"{pool}\"}}")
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

/// `RELAYS` replay relays with the history corpus, half on `RELAYS_AT` (`r<i>.replay.test`) and half on `SECOND_AT`
/// (`s<i>.replay.test`); on each address the first half `paged`, the rest NIP-77, and `hostile` as the last relays of
/// the second address. Each has its class written before the start, as a probe of now, so the first plan step asks
/// its history at once.
struct Relays {
    nets: [bigbrotr_replay::Handle; 2],
    urls: Vec<String>,
    /// The registry id of each relay, by its index in `urls`.
    ids: Vec<u32>,
}

impl Relays {
    async fn spawn(db: &TempDb, hostile: Vec<Hostile>) -> Relays {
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
        let hostiles = hostile.len();
        let mut nets = Vec::new();
        for (at, hostile) in [(RELAYS_AT, Vec::new()), (SECOND_AT, hostile)] {
            let normal = half - hostile.len();
            let config = Config {
                corpus: corpus.clone(),
                relays: normal,
                rate: Rate::off(),
                hostile,
                classes: classes(normal),
                served_log: None,
            };
            nets.push(
                Server::spawn_with_paths_on(at, config, Vec::new())
                    .await
                    .unwrap(),
            );
        }
        let nets: [bigbrotr_replay::Handle; 2] = nets.try_into().ok().unwrap();
        let mut all = urls(&nets[0]);
        all.extend(
            urls(&nets[1])
                .iter()
                .map(|u| u.replacen("ws://r", "ws://s", 1)),
        );
        let classes = [classes(half), classes(half - hostiles)].concat();
        let mut ids = Vec::new();
        for (url, class) in all.iter().zip(classes) {
            let relay = db
                .store()
                .relay_id(&canonical(url).unwrap(), "operator")
                .await
                .unwrap();
            let probe = Probe {
                class: Some(match class {
                    Class::Paged => bigbrotr_core::Class::Paged,
                    Class::Nip77(_) => bigbrotr_core::Class::Nip77,
                }),
                probed_at: Some(SystemTime::now()),
                page: Some(PAGE),
                auth_required: Some(false),
                broad_filters_refused: None,
            };
            db.store()
                .write_probe(relay, SystemTime::now(), &probe)
                .await
                .unwrap();
            ids.push(relay.0);
        }
        Relays {
            nets,
            urls: all,
            ids,
        }
    }

    /// Pushes `event` live on relay `i`.
    fn publish(&self, i: usize, event: Event) {
        let half = RELAYS / 2;
        self.nets[i / half].publish(i % half, event);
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
        Collect::spawn(&env, &[], Stdio::null())
    }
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

/// Every relay of `relays` has ended a history session and has none open.
async fn history_done(db: &TempDb, relays: &[u32]) -> bool {
    for &r in relays {
        let (open, ended) = history_sessions(db, &[r]).await;
        if open > 0 || ended == 0 {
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
// (docs/spec/flow.md#idle-pools). 20 replay relays, 10 `paged` and 10 NIP-77, hold 60 events of 2 days ago, which
// history asks (`since = "3 days"`), and push 20 new events live, one each. Once each relay has ended its history
// and the record holds a sighting of all 80 events and a `live` one of the 20, the replay `Handle` is dropped: then
// `bb_store_cold_bytes` reaches 0 and each of `live`, `history` and `message` reads 0 bytes. Race: every scrape of
// the run, taken while the relays send, has no pool above its size. Restricted: the NIP-77 sets and their wanted
// rows hold history permits until their checks pass (item 4). Source of truth: the 80 ids given to the replay relays;
// the session rows of the record; the spec rule that a leaked permit never returns, so one idle reading sees every
// leak of the run. The live frame above 128 KiB that uses the message pool comes with #1605. At the end no `wanted` row
// stays: every body came, and its rows go with it (docs/spec/collect.md#nip77).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pools_return_to_zero_when_idle() {
    let db = TempDb::new().await;
    let relays = Relays::spawn(&db, Vec::new()).await;
    let c = relays.collect(&db);
    let addr = listening(&c).await;
    live_open(&db, &c, u64::try_from(RELAYS).unwrap()).await;
    let live = synthetic_at(RELAYS, now_s());
    for (i, e) in live.iter().enumerate() {
        relays.publish(i, e.clone());
    }
    let all = u64::try_from(CORPUS + RELAYS).unwrap();
    // The sightings, not the events: an epoch inserts its `events` rows before its `sightings` rows
    // (docs/spec/data.md#write-chain), so a reading between the two finds all 80 events and no sighting of the last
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
                    == u64::try_from(RELAYS).unwrap()
                && history_done(&db, &relays.ids).await
        },
    )
    .await;

    drop(relays);
    idle_reads_zero(&c, addr).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    // Every body came, so no announcement waits for one (#1614).
    let wanted: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM wanted", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(wanted, 0);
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
// each pool that the configuration gives (docs/spec/flow.md#permits), and no pool above it: the process builds its
// pools once, with the handles of the served registry. The actors may read already, so the bytes in use can be above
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

        let c = Collect::spawn(&env, &[], Stdio::null());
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
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
    }
    assert!(sizes[1][1] < sizes[0][1], "{sizes:?}");
}

// flow::slow_relay_gives_its_permit_back. Property: a history request holds the reservation of its answer while it is
// out, and gives it back when 30 s of silence close it (docs/spec/flow.md#permits, item 3; docs/spec/collect.md,
// "Silence"; docs/spec/code.md#replay, `Slow`). Of the 20 relays of the first test, the last writes 4 bytes a second
// (hostile): its `EOSE` of the live `REQ` comes in seconds, the first `EVENT` of a history page in minutes. Once the
// 19 others have ended their history and the slow relay's history session is open, a scrape shows
// history bytes: only its request can hold them (a relay whose history ended asks no window again in the run). Then its session ends `interrupted` and, with the replay relays
// still up, the history pool reads 0: the permit came back by the silence, not by a closed socket. After the
// `Handle` is dropped every pool reads 0, as in the first test. Race: the silence ends the request while the other
// relays' rows are acknowledged. Source of truth: the session rows of the record; the 30 s silence rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_relay_gives_its_permit_back() {
    let db = TempDb::new().await;
    let relays = Relays::spawn(&db, vec![Hostile::Slow { bytes_per_s: 4 }]).await;
    let (others, slow) = relays.ids.split_at(RELAYS - 1);
    let c = relays.collect(&db);
    let addr = listening(&c).await;
    live_open(&db, &c, u64::try_from(RELAYS).unwrap()).await;

    // The scrape falls between two readings of the record that both find the slow request out and the others ended.
    let only_slow_out =
        || async { history_sessions(&db, slow).await.0 == 1 && history_done(&db, others).await };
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
