//! The memory of `bigbrotr collect` on its cgroup (docs/spec/flow.md#history-memory): the role in a container with the
//! limit that an installation gives it, so `memory.current` and `memory.max` are those that the kernel ends it by, never
//! the resident memory of the process. The container has the image of the test PostgreSQL and runs no engine
//! (docs/spec/code.md#own-engine, case 2).

use std::io::{BufRead, BufReader, Write as _};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bigbrotr_core::time::Partition;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Kind, RelayId};
use bigbrotr_replay::fixtures::{keys, signed, synthetic_at};
use bigbrotr_replay::{Class, Config, History, Nip77, Rate, Server, Store};
use bigbrotr_store::testkit::{TempDb, fresh_name};

use super::common::role::{DEADLINE, count, epochs, get, replay, urls};

/// The share of collect at `memory` GB of the config: the `mem_limit` of its container (docs/spec/config.md#shares).
const fn share_of(gb: u64) -> u64 {
    786_114_304 + (gb * 1_000_000_000 - 2_866_489_088) * 31 / 100
}

/// `docker` with `args`: its output, trimmed.
fn docker(args: &[&str]) -> String {
    let out = Command::new("docker").args(args).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "docker {}: {error}", args[0]);
    text
}

/// `bigbrotr collect` in a container of its own under a memory limit, with no swap; gone with its value.
struct Limited {
    name: String,
    client: Child,
    log: Arc<Mutex<Vec<String>>>,
    cgroup: PathBuf,
}

impl Limited {
    async fn start(bin: &str, env: &[(&str, String)], limit: u64) -> Limited {
        let compose = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../compose.yaml");
        let compose = std::fs::read_to_string(compose).unwrap();
        let mut images = compose
            .lines()
            .filter_map(|l| l.trim().strip_prefix("image: "));
        let image = images.find(|i| i.starts_with("postgres")).unwrap().trim();
        let name = fresh_name();
        let mut run = Command::new("docker");
        run.args(["run", "--rm", "--name", &name, "--network", "host"])
            .args(["--user", "65534", "--read-only"])
            .args(["--tmpfs", "/held"])
            .args(["--ulimit", "nofile=65536:65536"])
            .args(["--memory", &limit.to_string()])
            .args(["--memory-swap", &limit.to_string()])
            .args(["-v", &format!("{bin}:/bigbrotr:ro")]);
        for (key, value) in env {
            // The client takes the value from its own environment, so no password is on a command line.
            run.env(key, value).args(["-e", key]);
            if matches!(*key, "BIGBROTR_CONFIG" | "BIGBROTR_SEEDS") {
                run.args(["-v", &format!("{value}:{value}:ro")]);
            }
        }
        let mut client = run
            // What one relay does is at `debug` (docs/spec/code.md#logs).
            .args(["--entrypoint", "/bigbrotr", image, "-v", "collect"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        let lines = BufReader::new(client.stderr.take().unwrap()).lines();
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
        });
        let mut c = Limited {
            name,
            client,
            log,
            cgroup: PathBuf::new(),
        };
        c.until("the role listens", async |c| c.listening().is_some())
            .await;
        let pid = docker(&["inspect", "-f", "{{.State.Pid}}", &c.name]);
        let of = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
        let of = of.lines().find_map(|l| l.strip_prefix("0::")).unwrap();
        c.cgroup = PathBuf::from(format!("/sys/fs/cgroup{of}"));
        // The kernel keeps whole pages.
        assert_eq!(c.number("memory.max"), limit / 4_096 * 4_096);
        c
    }

    fn lines(&self, text: &str) -> Vec<String> {
        let log = self.log.lock().unwrap();
        log.iter().filter(|l| l.contains(text)).cloned().collect()
    }

    fn listening(&self) -> Option<SocketAddr> {
        let line = self.lines("metrics endpoints listen").pop()?;
        let line: serde_json::Value = serde_json::from_str(&line).unwrap();
        Some(line["addr"].as_str()?.parse().unwrap())
    }

    /// Waits for `probe`, while the process runs.
    async fn until(&mut self, what: &str, mut probe: impl AsyncFnMut(&Limited) -> bool) {
        let first = Instant::now();
        while !probe(self).await {
            let ended = self.client.try_wait().unwrap();
            assert!(
                ended.is_none() && first.elapsed() < DEADLINE,
                "not reached: {what}; exit {ended:?}; log:\n{}",
                self.log.lock().unwrap().join("\n")
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.cgroup.join(name)).unwrap_or_default()
    }

    /// A file of one number; 0 once the cgroup is gone.
    fn number(&self, name: &str) -> u64 {
        self.file(name).trim().parse().unwrap_or(0)
    }

    /// The value of `key` in `file`.
    fn stat(&self, file: &str, key: &str) -> u64 {
        let text = self.file(file);
        let of = |l: &str| l.strip_prefix(key)?.strip_prefix(' ')?.parse().ok();
        text.lines().find_map(of).unwrap_or(0)
    }

    /// `memory.current` less the page cache, as docs/spec/flow.md#history-memory reads it.
    fn used(&self) -> u64 {
        let cache = ["active_file", "inactive_file"].map(|k| self.stat("memory.stat", k));
        self.number("memory.current")
            .saturating_sub(cache.iter().sum())
    }

    fn limit(&self, bytes: u64) {
        let bytes = bytes.to_string();
        docker(&[
            "update",
            "--memory",
            &bytes,
            "--memory-swap",
            &bytes,
            &self.name,
        ]);
    }
}

impl Drop for Limited {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", "-v", &self.name])
            .output();
        let _ = self.client.wait();
    }
}

/// The lines of the sessions by their whole message: the reason of a hold ends with the words "no history session starts".
const STARTS: &str = "\"msg\":\"history session starts\"";
const ENDS: &str = "\"msg\":\"history session ends\"";

// memory::over_its_share_history_stops. Property: when the memory of the cgroup passes 7/8 of its limit, collect logs
// one line whose reason names the memory; the NIP-77 session that runs goes on to its end with all its bodies, and no
// other session starts while the epochs go on, though the plan asks for the next one of its relay; once the limit leaves
// room, a second line ends the hold and the next session starts. The limit moves under the running process (`docker
// update`), while the session fetches 10,000 bodies: the budget of a host, 18 requests a minute, keeps it from its end.
// Hostile: the limit leaves only a ninth above the memory in use. 160 MB of a file in memory stand for the lists and the
// map of a real share: a ninth of a process with one relay is less than one epoch. Restricted: the role has no right but
// to read its own cgroup. Sources of truth: docs/spec/flow.md#history-memory; the cgroup; `sessions`, `events` and `batch` read with
// SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn over_its_share_history_stops() {
    const EVENTS: u64 = 10_000;
    let db = TempDb::new().await;
    // One a second, the last one below the settled top of a NIP-77 session (docs/spec/collect.md#settled-top).
    let corpus = synthetic_at(usize::try_from(EVENTS).unwrap(), now_s() - EVENTS - 1_200);
    let net = replay(1, corpus, Rate::off()).await;
    // The whole history: a session for each month, one after the other.
    let env = super::common::role::env(&db, &urls(&net));
    let share = share_of(8);
    let mut c = Limited::start(env!("CARGO_BIN_EXE_bigbrotr"), &env, share).await;
    let bodies = async || count(&db, "SELECT count() FROM events FINAL").await;
    c.until("a session has its first bodies", async |_| {
        bodies().await > 0
    })
    .await;
    let holds = |c: &Limited| -> Vec<(bool, String)> {
        let of = |l: String| {
            let line: serde_json::Value = serde_json::from_str(&l).unwrap();
            let reason = line["reason"].as_str().unwrap().to_owned();
            assert_eq!(line["level"], "info");
            (line["held"].as_bool().unwrap(), reason)
        };
        let lines = c.lines("\"msg\":\"memory of history\"");
        lines.into_iter().map(of).collect()
    };
    assert_eq!(holds(&c), []);

    let fill = "head -c 160000000 /dev/zero > /held/lists";
    docker(&["exec", &c.name, "sh", "-c", fill]);
    let used = c.used();
    c.limit(used / 8 * 9);
    c.until("the hold", async |c| !holds(c).is_empty()).await;
    let (held, reason) = holds(&c).remove(0);
    assert!(held && reason.starts_with("memory "), "{reason}");
    let started = c.lines(STARTS).len();
    assert!(bodies().await < EVENTS, "the session ended before the hold");
    c.until("the session that runs ends", async |c| {
        c.lines(ENDS).len() == started
    })
    .await;
    c.until("its bodies are stored", async |_| bodies().await == EVENTS)
        .await;
    const WAITS: &str = "history waits for memory of its sessions";
    c.until("the next session waits", async |c| {
        !c.lines(WAITS).is_empty()
    })
    .await;
    let epoch = epochs(&db).await;
    c.until("an epoch in the hold", async |_| epochs(&db).await > epoch)
        .await;
    assert_eq!(c.lines(STARTS).len(), started);

    c.limit(share);
    c.until("the end of the hold", async |c| holds(c).len() > 1)
        .await;
    let (held, reason) = holds(&c).remove(1);
    assert!(!held && reason.starts_with("memory "), "{reason}");
    c.until("history goes on", async |c| c.lines(STARTS).len() > started)
        .await;
    assert_eq!(c.stat("memory.events", "oom_kill"), 0);
}

/// A replay run: `events` of history over `days`, each on `copies` of the `relays` on average, and `live` events a second
/// beside it, on collect at `gb` of the config, for `secs`. The record holds `stored` other ids of those days from the
/// start, which the reads of history pass over; with `known`, those of the history itself in their place.
#[derive(Clone, Copy)]
struct Shape {
    known: bool,
    stored: u64,
    relays: usize,
    events: u64,
    days: u64,
    copies: u64,
    live: u64,
    gb: u64,
    secs: u64,
}

/// What the gate runs: it ends once live and both history methods are in the record, and a history session of each relay.
const SMALL: Shape = Shape {
    known: false,
    stored: 10_000,
    relays: 10,
    events: 20_000,
    days: 2,
    copies: 4,
    live: 20,
    gb: 8,
    secs: 1,
};

/// The staging run, at the density of its fullest months (2026-12-22), with some 250,000 ids that each NIP-77 relay
/// names in one window.
const STAGING: Shape = Shape {
    known: false,
    stored: 3_500_000,
    relays: 200,
    events: 5_000_000,
    days: 5,
    copies: 10,
    live: 20,
    gb: 9,
    secs: 1_200,
};

/// One relay whose month another relay gave the record, on the smallest installation.
const LISTED: Shape = Shape {
    known: true,
    stored: 0,
    relays: 1,
    events: 2_000,
    days: 28,
    copies: 1,
    live: 0,
    gb: 3,
    secs: 1,
};

/// Twice as many ids as the large form of `LISTED`, over months that are cold (docs/spec/flow.md#epoch, "Hot and cold
/// months"), back to the first one that is a partition of its own.
const OLD: Shape = Shape {
    events: 6_000_000,
    days: 2_430,
    ..LISTED
};

/// Eight relays in 25 speak NIP-77, evenly between the others: 64 of 200, as on staging (its log of 2026-12-23).
fn neg(relay: usize) -> bool {
    relay * 8 % 25 < 8
}

/// The relays of one loopback address: collect opens at most 12 sockets to an address beside those of live
/// (`net::addr::OTHER_SOCKETS`), so each relay can have its history socket at the same time.
const PER_ADDRESS: usize = 12;

fn now_s() -> u64 {
    u64::try_from(super::start::now_ms() / 1_000).unwrap()
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The sightings of `Shape::stored` ids on a relay that the role does not know, evenly over the days before `base`.
async fn stored_elsewhere(db: &TempDb, shape: &Shape, base: u64) -> RelayId {
    let url = canonical("wss://elsewhere.replay.test").unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    let span = shape.days * 86_400;
    // One thread and a memory limit: the engine is shared.
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, first_seen, ins, kind)
             SELECT ? + intDiv(number * ?, ?), SHA256(toString(number)), ?, 'live', now64(3), toUInt16(today()), 1
             FROM numbers(?) SETTINGS max_insert_threads = 1, max_threads = 1, max_memory_usage = 1000000000",
        )
        .bind(base - span)
        .bind(span)
        .bind(shape.stored)
        .bind(relay.0)
        .bind(shape.stored)
        .execute()
        .await
        .unwrap();
    relay
}

/// As `stored_elsewhere`, of the ids that `store` wrote beside the history in `dir`.
async fn listed_elsewhere(db: &TempDb, dir: &Path) -> RelayId {
    let url = canonical("wss://elsewhere.replay.test").unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    let ids = std::fs::read(dir.join(KNOWN)).unwrap();
    for (table, columns) in [
        (
            "sightings (created_at, id, relay, method, first_seen, ins, kind)",
            format!(
                "at, id, {}, 'live', now64(3), toUInt16(today()), 1",
                relay.0
            ),
        ),
        (
            "id_index (id8, created_at, kind, pk4)",
            "substring(id, 1, 8), at, 1, '0000'".to_owned(),
        ),
    ] {
        let mut insert = db.clickhouse().insert_formatted_with(format!(
            "INSERT INTO {table} SELECT {columns} FROM input('at UInt64, id FixedString(32)') \
             SETTINGS max_insert_threads = 1, max_threads = 1, max_memory_usage = 1000000000 FORMAT RowBinary"
        ));
        for part in ids.chunks(40 << 15) {
            insert.send(part.to_vec().into()).await.unwrap();
        }
        insert.end().await.unwrap();
    }
    relay
}

/// The relays that hold event `i`, by a draw that each run repeats.
fn draw(i: u64, shape: &Shape) -> Vec<u16> {
    let relays = u64::try_from(shape.relays).unwrap();
    let mut seed = i ^ 0x6d65_6d6f_7279;
    let k = 1 + splitmix64(&mut seed) % (2 * shape.copies - 1);
    let mut on: Vec<u16> = (0..k)
        .map(|_| u16::try_from(splitmix64(&mut seed) % relays).unwrap())
        .collect();
    on.sort_unstable();
    on.dedup();
    on
}

/// The file with the second and the id of each event of a store.
const KNOWN: &str = "known.bin";

/// The history of `shape` up to `base`, in `dir`; one that is there already is opened, so two binaries run on the same.
fn store(dir: &Path, shape: &Shape, base: u64) -> Store {
    let (events, span) = (shape.events, shape.days * 86_400);
    if dir.join("relays.bin").exists() {
        return Store::open(dir).unwrap();
    }
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("history.tsv");
    let mut out = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
    let mut known = std::io::BufWriter::new(std::fs::File::create(dir.join(KNOWN)).unwrap());
    let keys = keys();
    let threads = 8;
    // Whole seconds in each batch, so that a sort of the batch by time and id is one of the file.
    let per_s = events.div_ceil(span);
    // The ids of a known set lie over all its days.
    let step = match shape.known {
        true => span / events.div_ceil(per_s),
        false => 1,
    };
    let mut lo = 0;
    while lo < events {
        let hi = (lo + 65_536 / per_s * per_s).min(events);
        let all: Vec<u64> = (lo..hi).collect();
        let mut lines: Vec<(u64, [u8; 32], Vec<u8>)> = std::thread::scope(|s| {
            let hs: Vec<_> = all
                .chunks(all.len().div_ceil(threads))
                .map(|part| {
                    let keys = &keys;
                    s.spawn(move || {
                        let mut lines = Vec::new();
                        for &i in part {
                            let mut b = Vec::new();
                            let at = base - span + i / per_s * step;
                            let e = signed(
                                &keys[usize::try_from(i % 8).unwrap()],
                                at,
                                Kind(1),
                                Vec::new(),
                                format!("{:h<120}", format!("history {i} ")),
                            );
                            let on: Vec<String> =
                                draw(i, shape).iter().map(u16::to_string).collect();
                            b.extend_from_slice(on.join(",").as_bytes());
                            b.push(b'\t');
                            b.extend_from_slice(&e.to_json());
                            b.push(b'\n');
                            lines.push((at, e.id.0, b));
                        }
                        lines
                    })
                })
                .collect();
            hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
        });
        lines.sort_unstable();
        for (at, id, line) in lines {
            out.write_all(&line).unwrap();
            known.write_all(&at.to_le_bytes()).unwrap();
            known.write_all(&id).unwrap();
        }
        lo = hi;
    }
    out.flush().unwrap();
    known.flush().unwrap();
    let (store, _) =
        Store::build(&[&path], dir, shape.relays, 1 << 20, threads, &|r| !neg(r)).unwrap();
    std::fs::remove_file(&path).unwrap();
    store
}

// memory::stays_inside_its_share. Property: with history and live collection together, the memory of collect stays
// below 7/8 of its share, the `mem_limit` of its container: there the hold of history starts, and the account of
// history keeps a run of this shape from it, so the hold is only for what no account counts. And it never touches the
// limit (`max` of `memory.events`). Each relay has history in it: a run that leaves some out measures less. The gate
// runs `SMALL`; with `BB_MEM_RUN=<folder>` the same test runs `STAGING` on the store and into the `memory.csv` of that
// folder, and `BB_MEM_BIN` names another binary to compare (built with `test-dial`). Hostile: no copy of an id that a
// NIP-77 relay names is stored, so each waits for its body. Race: the live events come beside the history of every relay. Sources of
// truth: the cgroup files, read each second; docs/spec/config.md#shares and flow.md#history-memory; `sightings` read
// with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stays_inside_its_share() {
    let run = std::env::var("BB_MEM_RUN").ok().map(PathBuf::from);
    let shape = if run.is_some() { STAGING } else { SMALL };
    inside_its_share(shape, run).await;
}

// memory::a_set_of_any_size_fits. Property: a relay that lists a month which the record has from another one gets a `neg`
// sighting for each id, and collect stays inside the share of the smallest installation, whatever the number of ids: each
// is held until the spot checks of its session pass, and then becomes a row. The gate runs 2,000 ids, one piece; with
// `BB_MEM_LISTED=<folder>` the same test runs 3 million, with `BB_MEM_OLD=<folder>` 6 million over the old months, whose
// rows wait in the cold buffers. Hostile: the relay alone decides the number. Those runs are of the binary of the image, in
// `BB_MEM_BIN`: a build of this host keeps what it freed for each of its threads (glibc). Sources of truth: as
// `stays_inside_its_share`, and docs/spec/flow.md#hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_set_of_any_size_fits() {
    let run = |name| std::env::var(name).ok().map(PathBuf::from);
    let (shape, run) = match (run("BB_MEM_LISTED"), run("BB_MEM_OLD")) {
        (Some(run), _) => {
            let events = 3_000_000;
            (Shape { events, ..LISTED }, Some(run))
        }
        (None, Some(run)) => (OLD, Some(run)),
        (None, None) => (LISTED, None),
    };
    inside_its_share(shape, run).await;
}

/// Runs `shape`, in the folder `run` when that is given, and holds the memory of collect against its share.
async fn inside_its_share(shape: Shape, run: Option<PathBuf>) {
    let db = TempDb::new().await;
    let bin = std::env::var("BB_MEM_BIN");
    let bin = bin.unwrap_or_else(|_| env!("CARGO_BIN_EXE_bigbrotr").to_owned());
    let share = share_of(shape.gb);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(db.name());
    let dir = run.clone().unwrap_or(dir);
    std::fs::create_dir_all(&dir).unwrap();

    let stamp = dir.join("base");
    // The days of a known month are all of the last one, those of known old months all before it.
    let this_month = Partition::of(now_s()).start();
    let base = match (shape.known, shape.days) {
        (true, ..=28) => this_month,
        (true, _) => Partition::of(this_month - 1).start(),
        (false, _) => now_s() - 7_200,
    };
    let base = std::fs::read_to_string(&stamp).map_or(base, |s| s.parse().unwrap());
    let held = Arc::new(store(&dir.join("store"), &shape, base));
    std::fs::write(&stamp, base.to_string()).unwrap();
    let elsewhere = match shape.known {
        true => listed_elsewhere(&db, &dir.join("store")).await,
        false => stored_elsewhere(&db, &shape, base).await,
    };
    let mut servers = Vec::new();
    for (k, first) in (0..shape.relays).step_by(PER_ADDRESS).enumerate() {
        let of = first..shape.relays.min(first + PER_ADDRESS);
        let class = |r| {
            if neg(r) {
                Class::Nip77(Nip77::default())
            } else {
                Class::Paged
            }
        };
        let config = Config {
            corpus: Vec::new(),
            relays: of.len(),
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: of.map(class).collect(),
            served_log: None,
        };
        let ip = Ipv4Addr::new(127, 0, 0, u8::try_from(20 + k).unwrap());
        let store = Arc::clone(&held);
        let server = Server::spawn_history_on(ip, config, History { store, first }).await;
        servers.push(server.unwrap());
    }
    let at = |r: usize| (&servers[r / PER_ADDRESS], r % PER_ADDRESS);
    let (mut urls, mut hosts) = (Vec::new(), Vec::new());
    for r in 0..shape.relays {
        let addr = at(r).0.addr(at(r).1);
        urls.push(format!("ws://r{r}.replay.test:{}", addr.port()));
        hosts.push(format!("r{r}.replay.test={}", addr.ip()));
    }
    let mut env = super::common::role::env(&db, &urls);
    for (key, value) in &mut env {
        match *key {
            "BIGBROTR_CONFIG" => {
                let file = std::fs::read_to_string(&*value).unwrap();
                let of = file.replace("\"8GB\"", &format!("\"{}GB\"", shape.gb));
                std::fs::write(&*value, of).unwrap();
            }
            "BB_TEST_HOSTS" => *value = hosts.join(","),
            _ => {}
        }
    }

    let mut c = Limited::start(&bin, &env, share).await;
    let listening = c.listening().unwrap();
    let mut csv = std::fs::File::create(dir.join("memory.csv")).unwrap();
    writeln!(
        csv,
        "s,current,anon,file,sock,kernel,max_events,map_entries,holds,starts"
    )
    .unwrap();
    let keys = keys();
    let (mut n, mut peak) = (0_u64, 0);
    let mut second = tokio::time::interval(Duration::from_secs(1));
    let (mut s, mut all) = (0, false);
    while s < shape.secs || !all {
        assert!(
            s < shape.secs + DEADLINE.as_secs() + shape.events / 300,
            "live, req and neg rows, and history of each relay"
        );
        s += 1;
        second.tick().await;
        for _ in 0..shape.live {
            let key = &keys[usize::try_from(n % 8).unwrap()];
            let text = format!("{:l<120}", format!("live {n} "));
            let e = signed(key, now_s(), Kind(1), Vec::new(), text);
            for r in draw(shape.events + n, &shape) {
                let (server, i) = at(usize::from(r));
                server.publish(i, e.clone());
            }
            n += 1;
        }
        let (current, used) = (c.number("memory.current"), c.used());
        peak = peak.max(current);
        let [anon, file, sock, kernel] =
            ["anon", "file", "sock", "kernel"].map(|k| c.stat("memory.stat", k));
        let touched = c.stat("memory.events", "max");
        let metrics = get(listening, "/metrics").await.unwrap_or_default().1;
        let map = metrics
            .lines()
            .find_map(|l| l.strip_prefix("bb_store_dedupe_entries "));
        let holds = c.lines("\"msg\":\"memory of history\"").len();
        let map = map.unwrap_or("");
        let starts = c.lines(STARTS).len();
        writeln!(
            csv,
            "{s},{current},{anon},{file},{sock},{kernel},{touched},{map},{holds},{starts}"
        )
        .unwrap();
        let ended = c.client.try_wait().unwrap();
        assert!(
            ended.is_none() && touched == 0 && used < share / 8 * 7,
            "second {s}: {used} of {share}, {touched} times at the limit, exit {ended:?}; peak {peak}"
        );
        // The count reads every sighting, on a shared engine.
        let counts = s % (1 + shape.events / 100_000) == 0;
        if s >= shape.secs && shape.known && counts {
            let named = "SELECT uniqExact(id) FROM sightings WHERE method = 'neg'";
            all = count(&db, named).await == shape.events;
        } else if s >= shape.secs && !shape.known {
            let methods = "SELECT uniqExact(method) FROM sightings WHERE relay !=";
            let relays = "SELECT uniqExact(relay) FROM sessions WHERE method IN ('req', 'neg')";
            all = count(&db, &format!("{methods} {}", elsewhere.0)).await == 3
                && count(&db, relays).await == u64::try_from(shape.relays).unwrap();
        }
    }
    if run.is_none() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
