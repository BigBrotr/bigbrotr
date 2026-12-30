//! Load test L (docs/spec/flow.md#load-test, docs/spec/code.md#load-test): the Compose stack of tests/load with the
//! test-dial build of collect, the replay server serving the test corpus (or generated events, `--quick`) as 1,984
//! fed relays and 16 hostile ones, and the report of rows 0 to 5, judged by the pass values of
//! docs/EXIT.md#load-test. A run does row 3 first on a stack of its own (`row3`), whose fed relays hold history,
//! then on a new stack the steps of rows 1 and 2, then row 4 (`row4`), then row 5 (`row5`), which starts the hostile
//! relays and makes them `active`, so every hostile relay is new to collect; row 0 after each step and during rows 3
//! to 5.

pub mod ch;
pub mod crash;
pub mod feed;
pub mod idle;
pub mod limits;
pub mod machine;
pub mod oom;
pub mod pass;
pub mod readload;
pub mod report;
pub mod row0;
pub mod row3;
pub mod row4;
pub mod row5;
pub mod row6;
pub mod row7;
mod sample;
mod scale;
pub mod stack;

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::thousands;
use bigbrotr_core::unix_ms;
use serde_json::{Value, json};

use crate::{Class, Config, Handle, LiveBudget, Nip77, Rate, ServedLog, Server};
use ch::Ch;
use feed::Source;
use pass::{ROWS, Verdict};
use report::Measure;
use row0::{Completeness, LogCursor};
use sample::Sampler;
use stack::{Container, PG_FROM_CH, RELAYS_AT, Shape, Stack};

/// 1 × live: 10 M events a day (docs/spec/flow.md#load-test).
pub const LIVE_EVENTS_PER_S: f64 = 10_000_000.0 / 86_400.0;
/// The database of the record in the stack, and the one of the harness tables.
const RECORD: &str = "bigbrotr";
const HARNESS: &str = "harness";
/// After the feed of a step ends, collect has this long to acknowledge an epoch past the last copy.
const QUIESCE_LIMIT: Duration = Duration::from_secs(300);
/// The length of an epoch of the live lane (`Lane::epoch` of the store, docs/spec/flow.md#epoch), in ms.
const EPOCH_MS: u64 = 2000;
/// The served log is loaded in pieces of this many bytes.
const LOAD_PIECE: u64 = 64 << 20;
/// The `--quick` profile: two steps of 4 minutes on generated events, about 10 minutes with the start.
const QUICK_STEPS: [u32; 2] = [1, 10];
const QUICK_MINUTES: u64 = 4;
/// The memory of the DuckDB export; past it DuckDB spills to the run's folder. The scope of the `tools/longrun` job
/// holds 8,000,000 KiB for every process of the job: this limit leaves about half of it to cargo, the harness (its
/// 2,000 listeners are up before the export), the allocations of DuckDB outside its buffer manager and the dirty
/// pages of the file it writes.
const EXPORT_MEMORY_GB: u64 = 4;
/// The DuckDB memory of one export thread. The threads of the export are `EXPORT_MEMORY_GB` over this, so the
/// export fits its memory on a host of any core count. A thread holds the column chunks of one row group of the
/// corpus (up to 146 MiB) and the JSON built from them. Measured: on the export of a full run (the newest 23,479,167
/// events of the first 10 files, #1441) 8 threads ran out of 4 GB and 4 peaked at 2.3 GB; on the row 3 export of 15
/// files (#2022) 4 threads peaked at 3.4 GiB and then ran out of 4 GB, while 2 threads built the JSON of all 15 files
/// in 1.5 GB at a peak of 1.0 GB, and ran the whole row 3 export of the load test in 4 GB (its pass over the files at
/// a peak of 2.2 GiB, the sort of its 27 parts at 3.6 GiB).
const EXPORT_THREAD_MEMORY_GB: u64 = 2;
/// Events of the test corpus in one Parquet file of `events/` (about 2.6 M, measured): the export reads enough files.
const EVENTS_PER_FILE: u64 = 2_500_000;
/// The replay relays of the run (docs/spec/flow.md#load-test): the fed relays, which serve the corpus live, and
/// after them the hostile relays of row 5.
const RELAYS: usize = 2000;
const NORMAL: usize = RELAYS - row5::HOSTILE;
/// Mean sightings per event of the test corpus with aliases merged (docs/spec/code.md#load-test).
const CORPUS_R: f64 = 9.69;

/// `bigbrotr-replay`: the replay server's tools.
#[derive(clap::Parser, Debug)]
#[command(name = "bigbrotr-replay", version)]
pub enum Cli {
    /// Load test L against a Compose stack (docs/spec/code.md#load-test); prints `rows_passed <n>` last.
    Loadtest(Args),
    /// The crash drill on the load test stack with ClickHouse on LazyFS (docs/spec/code.md#crash-drill); prints
    /// `acked_epochs_checked <n>` last.
    CrashDrill(crash::Args),
    /// N valid signed events with the shape of the test corpus, as zstd JSON lines (docs/spec/flow.md#event-generator).
    Generate(crate::generate::Args),
    /// The signed events of a file as relays, until it is stopped (docs/spec/code.md#replay-serve).
    Serve(crate::serve::Args),
}

#[derive(clap::Args, Clone, Debug)]
pub struct Args {
    /// The Compose file of the stack.
    #[arg(long, default_value = "tests/load/compose.yaml")]
    pub compose: PathBuf,
    /// The test corpus: a folder with `events/*.parquet`, read only.
    #[arg(long, required_unless_present = "quick")]
    pub corpus: Option<PathBuf>,
    /// The steps, in × live.
    #[arg(long, value_delimiter = ',', default_value = "1,10,50,100")]
    pub steps: Vec<u32>,
    /// Load test rows to judge: `0-5`, `0,1,3`, `6,7`. Row 0 runs after every step and during rows 3 to 7 whatever
    /// the list; the steps run for a list that holds row 0, 1 or 2.
    #[arg(long, default_value = "0-5")]
    pub rows: String,
    /// `memory` of the bigbrotr.toml of the stack.
    #[arg(long, default_value = "24GB")]
    pub memory: String,
    /// Minutes of each step.
    #[arg(long, default_value_t = 20)]
    pub minutes: u64,
    /// 10 minutes on generated events: steps 1 and 10 of 4 minutes; with `--scale` 500 relays for 10 minutes,
    /// with `--read-load` phases of 5 minutes.
    #[arg(long)]
    pub quick: bool,
    /// The scale test, one step of `--minutes` at 1 × live: 5,000 registered relays, 2,500 of them answering
    /// (`scale`).
    #[arg(long, conflicts_with_all = ["read_load", "steps", "rows"])]
    pub scale: bool,
    /// The read load: the writer alone, then with 128 lookup clients, then with 32 heavy scan clients more, each
    /// phase `--minutes` (`readload`).
    #[arg(long, conflicts_with_all = ["steps", "rows"])]
    pub read_load: bool,
    /// The small simulated machine (tests/load/machine.yaml): the stack on 4 cores with `memory = "8GB"` and its data
    /// disk throttled to the profile; the harness on the other cores.
    #[arg(long, value_enum, conflicts_with_all = ["scale", "read_load", "memory"])]
    pub machine: Option<machine::Machine>,
}

impl Args {
    /// `memory` of the `bigbrotr.toml` of the stack: `--memory`, or that of the machine.
    pub fn memory(&self) -> &str {
        if self.machine.is_some() {
            machine::MEMORY
        } else {
            &self.memory
        }
    }
}

/// The rows of `--rows`: a list of numbers and ranges.
pub fn rows_of(text: &str) -> io::Result<Vec<u8>> {
    let mut rows = Vec::new();
    for part in text.split(',').map(str::trim) {
        let bad = || io::Error::new(io::ErrorKind::InvalidInput, format!("--rows: {part}"));
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (a, b): (u8, u8) = (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?);
        if a > b || b > 7 {
            return Err(bad());
        }
        rows.extend(a..=b);
    }
    rows.sort_unstable();
    rows.dedup();
    Ok(rows)
}

pub(crate) fn now_ms() -> u64 {
    u64::try_from(unix_ms(SystemTime::now())).unwrap_or(0)
}

/// `v` as a float, exact up to 2^53.
pub(crate) fn float(v: u64) -> f64 {
    let hi = u32::try_from(v >> 32).unwrap_or(u32::MAX);
    let lo = u32::try_from(v & 0xffff_ffff).unwrap_or(0);
    f64::from(hi) * 4_294_967_296.0 + f64::from(lo)
}

/// `2026-12-09T1042Z` for a time in ms.
pub fn utc_name(ms: u64) -> String {
    let (date, rest) = civil(ms);
    format!("{date}T{:02}{:02}Z", rest / 3600, rest % 3600 / 60)
}

/// The UTC date `2026-12-09` of a time in ms, and its second of the day.
fn civil(ms: u64) -> (String, u64) {
    let s = ms / 1000;
    let (days, rest) = (s / 86_400, s % 86_400);
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = i64::try_from(days).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (format!("{year:04}-{month:02}-{day:02}"), rest)
}

fn git(args: &[&str]) -> io::Result<String> {
    let out = Command::new("git")
        .args(args)
        .stderr(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!("git {}", args.join(" "))));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The flags of the run as the report keeps them, so a held-out script finds the report of its test
/// (tests/acceptance/lib.sh, `report`): `--rows` with its value, given or not, for a run of the rows (`rows`), then
/// every other argument after `loadtest` but the stack and the corpus, which name places, not the test. A run of
/// `--scale` or `--read-load` has no rows: its flags are the arguments alone.
fn flags(rows: Option<&str>) -> String {
    let args: Vec<String> = std::env::args()
        .skip_while(|a| a != "loadtest")
        .skip(1)
        .collect();
    let mut kept: Vec<String> = rows
        .map(|r| vec!["--rows".to_owned(), r.to_owned()])
        .unwrap_or_default();
    let mut skip_value = false;
    for a in args {
        let named = |flag: &str| a == flag || a.starts_with(&format!("{flag}="));
        if skip_value {
            skip_value = false;
        } else if named("--compose") || named("--corpus") || named("--rows") {
            skip_value = !a.contains('=');
        } else {
            kept.push(a);
        }
    }
    kept.join(" ")
}

/// The bytes of live frames that the replay relays hold unsent, over all their connections (`LiveBudget`). With no
/// room left a relay skips copies and counts them, as nostr-rs-relay does past 16,384 events of one subscriber
/// (docs/spec/flow.md, "Stopping is safe"). It bounds the memory of the harness when collect reads less than a step
/// feeds: the frames, and about a tenth more for the queue around each. The bytes are shared, not split by connection, because the relays of the corpus are far from equal: an
/// equal part is 1.3 MB, which the first relay of the export sends in 0.7 s at 100 × live.
///
/// Measured on the export of a full run (`tests::EXPORT_COPIES_PER_EVENT`): 16.73 copies an event, a frame of
/// 1,000 B on average by copy, the first relay on 16.3 % of the events. So at 100 × live the relays send 194 MB/s
/// together. The budget holds 13.4 s of all of them, and more than 20 minutes of the first one alone: more than the
/// 10 s without a read after which collect ends a live session (docs/spec/collect.md#live). A relay skips only when
/// collect is further behind than the budget over all its sockets; then every relay skips.
const LIVE_BUDGET: usize = 2_600_000_000;

/// Live sockets of collect per address (docs/spec/collect.md#limits): the relays of one loopback address.
const RELAYS_PER_ADDRESS: usize = 32;

/// The replay relays of a run: `RELAYS_PER_ADDRESS` on each loopback address from `RELAYS_AT` on, one server each,
/// all logging to one served log. Their unsent copies share `budget`; a skipped copy has no line in the served log,
/// so row 0 does not wait for it, and `skipped` counts it.
pub struct Relays {
    servers: Vec<Handle>,
    budget: LiveBudget,
    /// The relay that holds what it is fed (`Relays::hold`).
    holding: Option<usize>,
}

/// The loopback address `k` of the replay relays, from `RELAYS_AT` on. One past 127.0.2.254 is an error, never
/// an address that two groups of relays share with their limits.
fn address(k: usize) -> io::Result<Ipv4Addr> {
    let [a, b, c, d] = RELAYS_AT.octets();
    u8::try_from(k)
        .ok()
        .and_then(|k| d.checked_add(k))
        .filter(|d| *d < u8::MAX)
        .map(|d| Ipv4Addr::new(a, b, c, d))
        .ok_or_else(|| io::Error::other(format!("no loopback address {k} after {RELAYS_AT}")))
}

impl Relays {
    /// `relays` relays on the addresses from `address(0)` on. With `connections`, the served log has the connection
    /// log beside it (`ServedLog::with_connections`).
    async fn spawn(
        relays: usize,
        served_log: &Path,
        connections: Option<&Path>,
        budget: usize,
    ) -> io::Result<Relays> {
        Self::spawn_all(relays, served_log, connections, budget, None).await
    }

    /// `spawn` with no connection log, relay `i` answering history as relay `i` of `store`, a NIP-77 relay for an
    /// even `i` and a `paged` one for an odd `i` (`row3::paged`).
    async fn spawn_history(
        relays: usize,
        served_log: &Path,
        store: std::sync::Arc<crate::Store>,
        budget: usize,
    ) -> io::Result<Relays> {
        Self::spawn_all(relays, served_log, None, budget, Some(store)).await
    }

    async fn spawn_all(
        relays: usize,
        served_log: &Path,
        connections: Option<&Path>,
        budget: usize,
        store: Option<std::sync::Arc<crate::Store>>,
    ) -> io::Result<Relays> {
        let mut servers = Vec::new();
        for (k, first) in (0..relays).step_by(RELAYS_PER_ADDRESS).enumerate() {
            let mut log = ServedLog::append_to(served_log)?;
            if let Some(path) = connections {
                log = log.with_connections(path)?;
            }
            let count = RELAYS_PER_ADDRESS.min(relays - first);
            let classes = match &store {
                Some(_) => (first..first + count)
                    .map(|r| {
                        if row3::paged(r) {
                            Class::Paged
                        } else {
                            Class::Nip77(Nip77::default())
                        }
                    })
                    .collect(),
                None => Vec::new(),
            };
            let config = Config {
                corpus: Vec::new(),
                relays: count,
                rate: Rate::off(),
                hostile: Vec::new(),
                classes,
                served_log: Some(log),
            };
            let ip = address(k)?;
            servers.push(match &store {
                Some(store) => {
                    let history = crate::History {
                        store: std::sync::Arc::clone(store),
                        first,
                    };
                    Server::spawn_history_on(ip, config, history).await?
                }
                None => Server::spawn_on(ip, config).await?,
            });
        }
        Ok(Relays {
            servers,
            budget: LiveBudget::new(budget),
            holding: None,
        })
    }

    /// From now on relay `relay` holds each event that it is fed, as a relay does, and answers a `REQ` or a NIP-77
    /// session for the past with it (`Handle::publish`): the flood relay of row 7, whose gaps come back only by a
    /// recovery or a history session (docs/spec/code.md#load-row7). Its live copies take no room of the budget.
    fn hold(&mut self, relay: usize) {
        self.holding = Some(relay);
    }

    /// Stops every relay: no listener, no connection, so collect can neither read nor reconnect.
    async fn stop(&self) {
        for server in &self.servers {
            for r in 0..server.urls().len() {
                server.kill(r).await;
            }
        }
    }

    fn len(&self) -> usize {
        self.servers.iter().map(|s| s.urls().len()).sum()
    }

    /// The first history request that any relay received (`Handle::history_started`).
    fn history_started(&self) -> Option<tokio::time::Instant> {
        self.servers
            .iter()
            .flat_map(|s| (0..s.urls().len()).filter_map(|r| s.history_started(r)))
            .min()
    }

    /// `Handle::close_history` on every server: the end of row 3.
    fn close_history(&self) {
        for s in &self.servers {
            s.close_history();
        }
    }

    /// The copies skipped so far because the budget had no room.
    fn skipped(&self) -> u64 {
        self.servers
            .iter()
            .flat_map(|s| (0..s.urls().len()).map(|r| s.counters(r).skipped))
            .sum()
    }

    fn at(&self, relay: usize) -> (&Handle, usize) {
        (
            &self.servers[relay / RELAYS_PER_ADDRESS],
            relay % RELAYS_PER_ADDRESS,
        )
    }

    fn feed(&self, relay: usize, event: &bigbrotr_core::Event) {
        let (server, r) = self.at(relay);
        if self.holding == Some(relay) {
            server.publish(r, event.clone());
        } else {
            server.feed(r, event, &self.budget);
        }
    }

    /// The URL of the served log of relay `relay`.
    fn served_url(&self, relay: usize) -> String {
        let (server, r) = self.at(relay);
        server.url(r)
    }

    /// The URL of relay `relay` in the registry of collect: a name of `BB_TEST_HOSTS` on the port of the relay.
    fn registry_url(&self, relay: usize) -> String {
        let (server, r) = self.at(relay);
        stack::relay_url(relay, server.addr(r).port())
    }

    /// The address of relay `relay`, for `BB_TEST_HOSTS`.
    fn ip(&self, relay: usize) -> std::net::IpAddr {
        let (server, r) = self.at(relay);
        server.addr(r).ip()
    }
}

/// The measures of one step, beside its row 0 result.
#[derive(Clone, Debug, Default)]
struct Step {
    x: u32,
    target_events_per_s: f64,
    fed: feed::Fed,
    /// Copies that the replay relays skipped because collect did not read them (`LIVE_BUDGET`): no served-log
    /// line, so row 0 does not cover them.
    skipped: u64,
    seconds: f64,
    served_per_s: f64,
    events_per_s: f64,
    sightings_per_s: f64,
    live_p95_s: Option<f64>,
    chain_epoch_max: Option<f64>,
    parts_max: Option<f64>,
    read_pauses: Option<f64>,
    collector_cores: Option<f64>,
    clickhouse_cores: Option<f64>,
    collector_memory: f64,
    clickhouse_memory: f64,
    completeness: Completeness,
    quiesced: bool,
}

/// Runs the test and prints the report; returns the rows that passed.
pub async fn run(args: Args) -> io::Result<u32> {
    let started_ms = now_ms();
    let common = PathBuf::from(git(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
    ])?);
    let runs = common.join("loadtest");
    remove_dead_work(&runs)?;
    let folder = runs.join(utc_name(started_ms));
    let work = folder.join("work");
    std::fs::create_dir_all(&work)?;
    std::fs::write(work.join(PID), std::process::id().to_string())?;
    let result = if args.scale {
        scale::run_in(&args, started_ms, &folder, &work).await
    } else if args.read_load {
        readload::run_in(&args, started_ms, &folder, &work).await
    } else {
        run_in(&args, started_ms, &folder, &work).await
    };
    // The images that the run built, and the served log and the corpus export, which are large: each run builds or
    // writes them again, a failed one too.
    let images = stack::remove_images(&stack::run_project());
    let removed = std::fs::remove_dir_all(&work);
    let passed = result?;
    images?;
    removed?;
    Ok(passed)
}

/// The file of a `work` folder that names the process of its run.
const PID: &str = "pid";

/// Removes the `work` folder of each run folder in `runs` whose process is gone: the pid in `work/pid` names no
/// process. A killed run leaves its export, the DuckDB spill and the history store there (docs/spec/code.md#history-store).
/// A folder with no pid file, or whose process runs, stays. Returns the folders removed.
pub fn remove_dead_work(runs: &Path) -> io::Result<Vec<PathBuf>> {
    let mut removed = Vec::new();
    let entries = match std::fs::read_dir(runs) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(removed),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let work = entry?.path().join("work");
        let Ok(text) = std::fs::read_to_string(work.join(PID)) else {
            continue;
        };
        let Ok(pid) = text.trim().parse::<u32>() else {
            continue;
        };
        if !Path::new("/proc").join(pid.to_string()).exists() {
            std::fs::remove_dir_all(&work)?;
            removed.push(work);
        }
    }
    Ok(removed)
}

/// What a run does on the stack of the steps, in its order: the steps, row 4, row 6, row 5 (with its corpus).
struct Plan<'a> {
    steps: &'a [u32],
    step_s: u64,
    row4: bool,
    row6: bool,
    row5: Option<Row5Plan>,
}

async fn run_in(args: &Args, started_ms: u64, folder: &Path, work: &Path) -> io::Result<u32> {
    let wanted = rows_of(&args.rows)?;
    let (steps, minutes) = if args.quick {
        (QUICK_STEPS.to_vec(), QUICK_MINUTES)
    } else {
        (args.steps.clone(), args.minutes)
    };
    // The steps carry rows 0 to 2; a run of other rows only runs no step.
    let steps = if wanted.iter().any(|r| *r <= 2) {
        steps
    } else {
        Vec::new()
    };
    let compose = std::fs::canonicalize(&args.compose)?;
    let step_s = minutes * 60;
    let (row4, row5, row6) = (
        wanted.contains(&4),
        wanted.contains(&5),
        wanted.contains(&6),
    );
    // Seconds at 1 × live beside the steps: row 5 and its baseline, row 4, and the most that row 6 feeds.
    let one_x_s = if row5 { 2 * step_s } else { 0 }
        + if row4 {
            (row4::BEFORE + row4::DOWN + row4::AFTER).as_secs()
        } else {
            0
        }
        + if row6 {
            u64::from(row6::X) * 2 * step_s
        } else {
            0
        };
    let needed = (steps
        .iter()
        .map(|x| f64::from(*x) * float(step_s))
        .sum::<f64>()
        + float(one_x_s))
        * LIVE_EVENTS_PER_S
        * 1.05;
    let needed_events = format!("{needed:.0}").parse::<u64>().unwrap_or(0);

    let served_log = work.join("served.log");
    let net = Relays::spawn(NORMAL, &served_log, None, LIVE_BUDGET).await?;
    let now_s = started_ms / 1000;
    let corpus = row5::corpus(now_s);
    let hostiles = row5::Hostiles::spawn(hostile_address()?, &corpus.events, &served_log).await?;
    // Stopped until row 5, the last row: the flood and the false signatures stream from their start. Up to then, and
    // for the whole run without row 5, they are `dormant` in the registry (`measure`): the fed relays alone carry
    // the steps and row 4.
    hostiles.stop().await;
    let plan5 = row5.then(|| Row5Plan {
        corpus,
        burst: row5::burst(now_s),
    });
    let mut urls: Vec<String> = (0..NORMAL).map(|i| net.registry_url(i)).collect();
    let mut ips: Vec<_> = (0..NORMAL).map(|i| net.ip(i)).collect();
    for j in 0..row5::HOSTILE {
        urls.push(hostile_registry_url(&hostiles, j));
        ips.push(hostiles.handle.addr(j).ip());
    }
    let share = CORPUS_R / float(u64::try_from(RELAYS.max(1)).unwrap_or(1));
    let mut stack = Stack::prepare(&compose, work, &urls, &ips, args.memory(), share)?;
    // The small machine: the containers of both stacks on its cores, the harness on the others.
    let small = match args.machine {
        Some(m) => {
            let (containers, harness) = machine::split(&machine::run_cores()?)?;
            machine::pin_harness(&harness)?;
            Some((m, containers))
        }
        None => None,
    };
    let mut machine_setup = None;
    if let Some((m, containers)) = &small {
        let (s, setup) = machine::apply(stack, &compose, *m, containers)?;
        stack = s;
        machine_setup = Some(setup);
    }
    let shape = stack.shape()?;
    let max_event_size = usize::try_from(shape.max_event_size).unwrap_or(usize::MAX);
    // Row 3 first, on a stack of its own (docs/spec/code.md#load-row3): history walked in the steps could not be
    // walked again in it.
    let row3 = if wanted.contains(&3) {
        Some(
            row3::run(
                args,
                started_ms,
                work,
                &compose,
                &shape,
                &hostiles,
                small.as_ref(),
            )
            .await?,
        )
    } else {
        None
    };
    // Row 7 next, on a stack of its own with its 8 GiB volume (docs/spec/code.md#load-row7).
    let row7 = if wanted.contains(&7) {
        Some(row7::run(args, work, &compose, &shape).await?)
    } else {
        None
    };

    let (mut source, corpus_line) = match &args.corpus {
        Some(dir) if !args.quick => {
            let (file, line) = export(dir, work, needed_events, NORMAL)?;
            (Source::file(&file, NORMAL, max_event_size, 6)?, line)
        }
        _ => {
            let n = usize::try_from(needed_events).unwrap_or(usize::MAX);
            let line = format!("synthetic ({} generated events)", thousands(needed_events));
            (Source::synthetic(n, started_ms / 1000, NORMAL), line)
        }
    };

    if let Err(e) = stack.up(&shape) {
        let _ = stack.down();
        return Err(e);
    }
    let first = stack.containers();
    // The collect of the row `idle` at `start`: read after `up`, before the first step.
    let start = match idle::reading(&stack, "collect") {
        Ok(r) => r,
        Err(e) => {
            let _ = stack.down();
            return Err(e);
        }
    };
    // The OOM kills of collect and ClickHouse, followed from `started_ms` (docs/spec/code.md#load-report).
    let watches = match watch(&stack, started_ms) {
        Ok(w) => w,
        Err(e) => {
            let _ = stack.down();
            return Err(e);
        }
    };
    let plan = Plan {
        steps: &steps,
        step_s,
        row4,
        row6,
        row5: plan5,
    };
    let mut earlier = row3.as_ref().map_or_else(Vec::new, |r| r.samples.clone());
    earlier.extend(row7.as_ref().map_or_else(Vec::new, |r| r.samples.clone()));
    let result = measure(&stack, &net, &hostiles, &mut source, &plan, earlier).await;
    let ended_ms = now_ms();
    let made = result.as_ref().map_or(&[][..], |m| m.restarts.as_slice());
    let [collect, clickhouse] = watches;
    let oom = collect
        .end(ended_ms, made)
        .and_then(|c| Ok((c, clickhouse.end(ended_ms, made)?)));
    let last = stack.containers();
    let down = stack.down();
    let measured = result?;
    let oom = oom?;
    let (first, last) = (first?, last?);
    down?;
    std::fs::write(folder.join("metrics.parquet"), &measured.samples_parquet)?;
    let report = Report {
        args,
        minutes,
        started_ms,
        ended_ms,
        oom,
        corpus_line: &corpus_line,
        shape: &shape,
        measured: &measured,
        first: &first,
        last: &last,
        start: &start,
        corpus_skipped: source.skipped.counts(),
        folder,
        row3: row3.as_ref(),
        row7: row7.as_ref(),
        machine: machine_setup,
    };
    let (doc, md, passed) = render(&report, &wanted);
    write_report(folder, &doc, &md, passed)
}

/// Writes `report.json` and `report.md` into `folder` and prints the text, then `rows_passed <passed>` last.
fn write_report(folder: &Path, doc: &Value, md: &str, passed: u32) -> io::Result<u32> {
    let text = serde_json::to_string_pretty(doc).map_err(io::Error::other)?;
    std::fs::write(folder.join("report.json"), text)?;
    std::fs::write(folder.join("report.md"), md)?;
    let mut out = io::stdout().lock();
    out.write_all(md.as_bytes())?;
    writeln!(out, "rows_passed {passed}")?;
    Ok(passed)
}

/// What a run on one stack gave beside its own measures: the OOM kills of collect and ClickHouse, its end.
struct Ran<T> {
    value: T,
    oom: (u64, u64),
    ended_ms: u64,
}

/// Starts the stack with the limits of `shape`, follows the OOM kills of collect and ClickHouse from `started_ms`
/// (docs/spec/code.md#load-report), runs `body`, then removes the stack, whatever `body` gave. For a run that stops
/// and starts no service: `--scale` and `--read-load`.
async fn on_stack<T>(
    stack: &mut Stack,
    shape: &Shape,
    started_ms: u64,
    body: impl AsyncFnOnce(&Stack) -> io::Result<T>,
) -> io::Result<Ran<T>> {
    if let Err(e) = stack.up(shape) {
        let _ = stack.down();
        return Err(e);
    }
    let watches = match watch(stack, started_ms) {
        Ok(w) => w,
        Err(e) => {
            let _ = stack.down();
            return Err(e);
        }
    };
    let result = body(stack).await;
    let ended_ms = now_ms();
    let [collect, clickhouse] = watches;
    let oom = collect
        .end(ended_ms, &[])
        .and_then(|c| Ok((c, clickhouse.end(ended_ms, &[])?)));
    let down = stack.down();
    let value = result?;
    let oom = oom?;
    down?;
    Ok(Ran {
        value,
        oom,
        ended_ms,
    })
}

/// What every run says of its stack in `setup`.
fn setup(memory: &str, relays: usize, shape: &Shape) -> Value {
    json!({
        "memory": memory,
        "relays": relays,
        "live_sockets": shape.live,
        "connections": shape.sockets,
        "bandwidth_bytes_s": stack::BANDWIDTH_BYTES_S,
    })
}

/// The `loadtest/1` document of a run of `--scale` or `--read-load`: its flags, times, setup, measures and OOM kills.
fn report_doc(started_ms: u64, ran: &Ran<impl Sized>, setup: Value, measures: &[Measure]) -> Value {
    json!({
        "format": "loadtest/1",
        "commit": git(&["rev-parse", "HEAD"]).unwrap_or_default(),
        "build": format!("dev-{}", git(&["rev-parse", "--short=7", "HEAD"]).unwrap_or_default()),
        "flags": flags(None),
        "started_ms": started_ms,
        "ended_ms": ran.ended_ms,
        "setup": setup,
        "measures": measures.iter().map(Measure::to_json).collect::<Vec<Value>>(),
        "oom_kill": { "collect": ran.oom.0, "clickhouse": ran.oom.1 },
    })
}

/// The measure `memory_errors` of row 2: per service the larger, never the sum, of its OOM kills (`oom` of collect
/// and ClickHouse) and 1 when `errors` (`stack::memory_errors`) names it, so a kill of a main process, which is in
/// both, counts once.
fn memory_error_count(errors: &[&str], oom: (u64, u64)) -> u64 {
    stack::SERVICES
        .iter()
        .map(|service| {
            let kills = match *service {
                "collect" => oom.0,
                "clickhouse" => oom.1,
                _ => 0,
            };
            kills.max(u64::from(errors.contains(service)))
        })
        .sum()
}

/// The watches of collect and ClickHouse, in that order.
fn watch(stack: &Stack, started_ms: u64) -> io::Result<[oom::Watch; 2]> {
    let id = |service| stack.run(&["ps", "-a", "-q", "--no-trunc", service]);
    Ok([
        oom::Watch::start("collect", &id("collect")?, started_ms)?,
        oom::Watch::start("clickhouse", &id("clickhouse")?, started_ms)?,
    ])
}

/// The address of the hostile relays: the one after those of the fed relays.
fn hostile_address() -> io::Result<Ipv4Addr> {
    address(NORMAL.div_ceil(RELAYS_PER_ADDRESS))
}

/// What a run measured, as its report takes it.
struct Report<'a> {
    args: &'a Args,
    minutes: u64,
    started_ms: u64,
    ended_ms: u64,
    /// The OOM kills of collect and ClickHouse in the run (`oom::count`).
    oom: (u64, u64),
    corpus_line: &'a str,
    shape: &'a Shape,
    measured: &'a Measured,
    /// The containers at the start and at the end of the run.
    first: &'a [Container],
    last: &'a [Container],
    /// The collect of the row `idle` after `up`.
    start: &'a idle::Reading,
    corpus_skipped: Vec<(&'static str, u64)>,
    folder: &'a Path,
    /// Row 3 on its own stack, when the run holds it.
    row3: Option<&'a row3::Ran>,
    /// Row 7 on its own stack, when the run holds it.
    row7: Option<&'a row7::Ran>,
    /// `setup.machine` of a run on the small machine.
    machine: Option<Value>,
}

/// `report.json`, `report.md` with the verdict of each row of `wanted`, and the rows that passed.
fn render(run: &Report, wanted: &[u8]) -> (Value, String, u32) {
    let Report {
        args,
        minutes,
        started_ms,
        ended_ms,
        oom,
        corpus_line,
        shape,
        measured,
        first,
        last,
        start,
        corpus_skipped,
        folder,
        row3,
        row7,
        machine,
    } = run;
    let Measured {
        steps: steps_done,
        row4,
        row6,
        row5,
        restarts,
        idle,
        ..
    } = measured;
    let errors = stack::memory_errors(first, last, restarts);
    let memory_errors = memory_error_count(&errors, *oom);
    // The OOM kills of the run: of every stack.
    let kills = [row3.map(|r| r.oom), row7.map(|r| r.oom)]
        .into_iter()
        .flatten()
        .fold(*oom, |a, b| (a.0 + b.0, a.1 + b.1));

    let mut measures = row3.map_or_else(Vec::new, row3::report_measures);
    measures.extend(row7.map_or_else(Vec::new, row7::report_measures));
    for s in steps_done {
        let step = Some(s.x);
        measures.push(Measure::new(
            0,
            step,
            "missing",
            json!(s.completeness.missing),
        ));
        measures.push(Measure::new(0, step, "extra", json!(s.completeness.extra)));
        measures.push(Measure::new(0, step, "skipped", json!(s.skipped)));
        if s.x == 1 {
            for (name, v) in [
                ("collector_cores", s.collector_cores),
                ("clickhouse_cores", s.clickhouse_cores),
            ] {
                if let Some(v) = v {
                    measures.push(Measure::new(1, step, name, json!(round(v, 3))));
                }
            }
        }
        if s.x == 10 {
            for (name, v) in [
                ("live_p95_s", s.live_p95_s),
                ("chain_epoch_max", s.chain_epoch_max),
                ("parts_max", s.parts_max),
                ("read_pauses", s.read_pauses),
            ] {
                if let Some(v) = v {
                    measures.push(Measure::new(1, step, name, json!(round(v, 3))));
                }
            }
        }
    }
    let gives_way = gives_way(steps_done);
    if !steps_done.is_empty() {
        let max = |f: fn(&Step) -> f64| steps_done.iter().map(f).fold(0.0, f64::max);
        measures.push(Measure::new(
            2,
            None,
            "events_per_s",
            json!(round(max(|s| s.events_per_s), 1)),
        ));
        measures.push(Measure::new(
            2,
            None,
            "sightings_per_s",
            json!(round(max(|s| s.sightings_per_s), 1)),
        ));
        measures.push(Measure::new(2, None, "memory_errors", json!(memory_errors)));
        measures.push(Measure::new(2, None, "gives_way", json!(gives_way.clone())));
    }
    let during = |row: u8, c: &Completeness| {
        [("missing", c.missing), ("extra", c.extra)]
            .map(|(name, v)| Measure::new(0, None, name, json!(v)).during(row))
    };
    if let Some(r) = row4 {
        measures.extend(during(4, &r.completeness));
        if let Some(n) = r.sessions_not_ended_at_stop {
            measures.push(Measure::new(
                4,
                None,
                "sessions_not_ended_at_stop",
                json!(n),
            ));
        }
        if let Some(v) = r.resume_s {
            measures.push(Measure::new(4, None, "resume_s", json!(round(v, 1))));
        }
        measures.push(Measure::new(4, None, "epochs_lost", json!(r.epochs_lost)));
    }
    if let Some(r) = row6 {
        measures.extend(during(6, &r.completeness));
        if let Some(v) = r.live_p95_s {
            measures.push(Measure::new(6, None, "live_p95_s", json!(round(v, 3))));
        }
        measures.push(Measure::new(6, None, "live_x", json!(round(r.live_x, 3))));
        measures.push(Measure::new(
            6,
            None,
            "rebuild_covered",
            json!(u8::from(r.covered)),
        ));
    }
    if let Some(r) = row5 {
        measures.extend(during(5, &r.completeness));
        for (name, v) in &r.measures {
            measures.push(Measure::new(5, None, name, json!(round(*v, 3))));
        }
    }
    // The last row on the stack of the steps, in the order they run; the steps carry rows 1 and 2.
    let last_row = if row5.is_some() {
        Some(5)
    } else if row6.is_some() {
        Some(6)
    } else if row4.is_some() {
        Some(4)
    } else {
        (!steps_done.is_empty()).then_some(2)
    };
    measures.extend(idle_measures(start, idle, last_row));

    let mut md = String::new();
    let _ = writeln!(
        md,
        "replay {} · corpus {corpus_line}",
        env!("CARGO_PKG_VERSION")
    );
    let _ = writeln!(
        md,
        "stack  {} · memory = \"{}\" · {} relays · sockets {} live + {} history · clickhouse 26.8 · postgres 18",
        args.compose.display(),
        args.memory(),
        thousands(u64::try_from(RELAYS).unwrap_or(0)),
        thousands(shape.live),
        thousands(shape.sockets.saturating_sub(shape.live)),
    );
    let _ = writeln!(
        md,
        "units  1 x live = {LIVE_EVENTS_PER_S:.1} events/s · {minutes} min per step · history on the fed relays of row 3 (a stack of its own) and the {} hostile relays of row 5",
        row5::HOSTILE
    );
    if let Some(r) = row3 {
        let _ = writeln!(
            md,
            "row 3  corpus {} · {} · oom_kill collect {} · clickhouse {}",
            r.corpus_line,
            row3::report_line(r),
            r.oom.0,
            r.oom.1
        );
    }
    if let Some(r) = row7 {
        let _ = writeln!(
            md,
            "row 7  {} · oom_kill collect {} · clickhouse {}",
            row7::report_line(r),
            r.oom.0,
            r.oom.1
        );
    }
    if let Some(r) = row6 {
        let _ = writeln!(
            md,
            "row 6  rebuild of id_index at {} x live: {} · window {:.1} s",
            row6::X,
            r.ended,
            r.window_s
        );
    }
    let _ = writeln!(
        md,
        "step   events/s  copies/s  live p95  chain  parts  pauses  missing     skipped  collector  clickhouse"
    );
    for s in steps_done {
        let opt = |v: Option<f64>, f: &dyn Fn(f64) -> String| v.map_or("—".to_owned(), f);
        let _ = writeln!(
            md,
            "{:<6} {:>8}  {:>8}  {:>8}  {:>5}  {:>5}  {:>6}  {:>7}  {:>10}  {:>9}  {:>10}",
            format!("{} x", s.x),
            thousands(whole(s.events_per_s)),
            thousands(whole(s.served_per_s)),
            opt(s.live_p95_s, &|v| format!("{v:.1} s")),
            opt(s.chain_epoch_max, &|v| format!("{:.0}%", v * 100.0)),
            opt(s.parts_max, &|v| format!("{v:.0}")),
            opt(s.read_pauses, &|v| format!("{v:.0}")),
            thousands(s.completeness.missing),
            thousands(s.skipped),
            gb(s.collector_memory),
            gb(s.clickhouse_memory),
        );
    }
    let _ = writeln!(md, "first stage to saturate: {gives_way}");
    let _ = writeln!(md, "row  test                               result");
    let mut passed = 0;
    for &row in wanted {
        let (test, verdict) = match ROWS.iter().find(|r| r.row == row) {
            Some(r) => {
                let missing = match row {
                    1 if !steps_done.iter().any(|s| s.x == 1) || !steps_done.iter().any(|s| s.x == 10) => {
                        Some("steps 1 and 10 not in --steps".to_owned())
                    }
                    1 if steps_done.iter().any(|s| s.x == 10 && s.read_pauses.is_none()) => {
                        Some("read pauses: this build of collect has no bb_net_read_pause_seconds_total".to_owned())
                    }
                    3 => match row3 {
                        None => Some("row 3 did not run".to_owned()),
                        Some(r) => r.measures.as_ref().err().cloned(),
                    },
                    4 if row4.is_none() => Some("row 4 did not run".to_owned()),
                    5 if row5.is_none() => Some("row 5 did not run".to_owned()),
                    6 if row6.is_none() => Some("row 6 did not run".to_owned()),
                    7 => match row7 {
                        None => Some("row 7 did not run".to_owned()),
                        Some(r) => r.measures.as_ref().err().cloned(),
                    },
                    _ => None,
                };
                (r.test, pass::judge(r, &measures, missing.as_deref()))
            }
            None => ("no row", Verdict::NotRun("no such row".into())),
        };
        // Rows 4 and 5 name their row 0 on their own line.
        let row0 = match (row, row4, row5) {
            (3, _, _) if row3.is_some() => format!(
                " · row 0 {}",
                row0::summary(&row3.map(|r| r.completeness).into_iter().collect::<Vec<_>>())
            ),
            (4, Some(r), _) => format!(" · row 0 {}", row0::summary(&[r.completeness])),
            (5, _, Some(r)) => format!(" · row 0 {}", row0::summary(&[r.completeness])),
            (6, _, _) if row6.is_some() => format!(
                " · row 0 {}",
                row0::summary(&row6.iter().map(|r| r.completeness).collect::<Vec<_>>())
            ),
            (7, _, _) if row7.is_some() => format!(
                " · row 0 {}",
                row0::summary(&row7.iter().map(|r| r.completeness).collect::<Vec<_>>())
            ),
            _ => String::new(),
        };
        let text = match &verdict {
            Verdict::Pass => {
                passed += 1;
                format!(
                    "PASS   {}{row0}",
                    row_detail(row, steps_done, &measures, row4.as_ref())
                )
            }
            // A failed load row names the stage that gave way first; a row 0 failure names its steps.
            Verdict::Fail(why) if row == 0 => {
                format!("FAIL   {} · {}", why.join(" · "), not_covered(steps_done))
            }
            Verdict::Fail(why) if row >= 4 => format!("FAIL   {}{row0}", why.join(" · ")),
            Verdict::Fail(why) => format!("FAIL   {} · gives way: {gives_way}", why.join(" · ")),
            Verdict::NotRun(why) => format!("not run: {why}{row0}"),
        };
        let _ = writeln!(md, "{row:<4} {test:<34} {text}");
        if let (5, Some(r)) = (row, row5) {
            for note in &r.notes {
                let _ = writeln!(md, "     not judged: {note}");
            }
        }
    }
    let skipped: Vec<String> = corpus_skipped
        .iter()
        .map(|(r, n)| format!("{r} {}", thousands(*n)))
        .collect();
    if !skipped.is_empty() {
        let _ = writeln!(md, "corpus lines not fed: {}", skipped.join(" · "));
    }
    let _ = writeln!(
        md,
        "oom_kill collect {} · clickhouse {} · stopped or restarted: {}",
        kills.0,
        kills.1,
        if errors.is_empty() {
            "none".to_owned()
        } else {
            errors.join(", ")
        }
    );
    let own = [
        row3.map(|r| (3, &r.start, &r.idle)),
        row7.map(|r| (7, &r.start, &r.idle)),
    ];
    for (during, start, idle) in
        own.into_iter()
            .flatten()
            .chain([(last_row.unwrap_or(0), *start, idle)])
    {
        let _ = writeln!(
            md,
            "idle  stack of row {during}: live {} · history {} · message {} · started {} {}",
            idle.pools[0], idle.pools[1], idle.pools[2], start.started_ms, idle.collect.started_ms
        );
    }
    let _ = writeln!(
        md,
        "report {} · metrics.parquet",
        folder.join("report.md").display()
    );

    let mut setup = setup(args.memory(), RELAYS, shape);
    if let Some(m) = machine {
        setup["machine"] = m.clone();
        let _ = writeln!(md, "machine {m}");
    }
    if let Some(r) = row3 {
        setup["history"] = json!({
            "events": r.held.events, "pairs": r.held.pairs, "least_bytes": r.held.least_bytes,
        });
    }
    if let Some(r) = row7 {
        setup["row7"] = row7::setup(r);
    }
    let doc = json!({
        "format": "loadtest/1",
        "commit": git(&["rev-parse", "HEAD"]).unwrap_or_default(),
        "build": format!("dev-{}", git(&["rev-parse", "--short=7", "HEAD"]).unwrap_or_default()),
        "flags": flags(Some(&args.rows)),
        "started_ms": started_ms,
        "ended_ms": ended_ms,
        "setup": setup,
        "measures": measures.iter().map(Measure::to_json).collect::<Vec<Value>>(),
        "oom_kill": { "collect": kills.0, "clickhouse": kills.1 },
        // memory_errors counts a service stopped or started again too: its cgroup's oom_kill can miss the kill.
        "containers": first.iter().map(|a| {
            let b = last.iter().find(|b| b.service == a.service);
            (a.service.to_owned(), json!({
                "start": { "id": a.id, "started_at": a.started_at },
                "end": b.map(|b| json!({
                    "id": b.id, "started_at": b.started_at, "status": b.status, "oom_killed": b.oom_killed,
                })),
            }))
        }).collect::<serde_json::Map<String, Value>>(),
        "corpus_skipped": corpus_skipped.iter().map(|(r, n)| ((*r).to_owned(), json!(n)))
            .collect::<serde_json::Map<String, Value>>(),
    });
    (doc, md, passed)
}

/// The row `idle` of one stack (docs/spec/code.md#load-report): one `pool_bytes` per pool, then `collect_container`
/// and `collect_started_ms` at `start` and at `idle`, as read; each `during` the last row on that stack (3 on the
/// stack of row 3; none when no row ran).
fn idle_measures(start: &idle::Reading, idle: &idle::Idle, during: Option<u8>) -> Vec<Measure> {
    let mut out = Vec::new();
    for (pool, bytes) in idle::POOLS.iter().zip(idle.pools) {
        out.push(Measure::idle("pool_bytes", json!(bytes)).with("pool", pool));
    }
    for (at, r) in [("start", start), ("idle", &idle.collect)] {
        out.push(Measure::idle("collect_container", json!(r.container)).with("at", at));
        out.push(Measure::idle("collect_started_ms", json!(r.started_ms)).with("at", at));
    }
    match during {
        Some(row) => out.into_iter().map(|m| m.during(row)).collect(),
        None => out,
    }
}

fn round(v: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (v * f).round() / f
}

fn whole(v: f64) -> u64 {
    format!("{:.0}", v.max(0.0)).parse().unwrap_or(0)
}

fn gb(bytes: f64) -> String {
    format!("{:.2} GB", bytes / 1e9)
}

/// The detail of a passed row: what it measured.
fn row_detail(row: u8, steps: &[Step], measures: &[Measure], row4: Option<&Row4>) -> String {
    let m = |name: &str, step: Option<u32>| {
        measures
            .iter()
            .find(|m| {
                m.row == row.to_string() && m.name == name && (step.is_none() || m.step == step)
            })
            .map_or("—".to_owned(), |m| {
                m.value.to_string().trim_matches('"').to_owned()
            })
    };
    match row {
        0 => format!(
            "{} · {}",
            row0::summary(&steps.iter().map(|s| s.completeness).collect::<Vec<_>>()),
            not_covered(steps)
        ),
        1 => format!(
            "1 x: collector {} core, clickhouse {} · 10 x: p95 {} s, chain {}, parts {}, {} pauses",
            m("collector_cores", Some(1)),
            m("clickhouse_cores", Some(1)),
            m("live_p95_s", Some(10)),
            m("chain_epoch_max", Some(10)),
            m("parts_max", Some(10)),
            m("read_pauses", Some(10)),
        ),
        2 => format!(
            "{} events/s · {} sightings/s · memory errors {}",
            m("events_per_s", None),
            m("sightings_per_s", None),
            m("memory_errors", None)
        ),
        4 => format!(
            "{} sessions past the stop · resume {} s · {} epochs lost · reading {} · collector peak {}",
            m("sessions_not_ended_at_stop", None),
            m("resume_s", None),
            m("epochs_lost", None),
            row4.map_or("—".to_owned(), |r| match r.resumed {
                Some(_) => "stopped and resumed".to_owned(),
                None => "never stopped".to_owned(),
            }),
            gb(row4.map_or(0.0, |r| r.collector_memory)),
        ),
        3 => format!(
            "live p95 {} s · credit spread {} · memory last/first {} · history {} MB/s · parts {} · inserts delayed {}, rejected {}",
            m("live_p95_s", None),
            m("credit_spread", None),
            m("collector_memory_last_first", None),
            m("history_mb_s", None),
            m("parts_max", None),
            m("inserts_delayed", None),
            m("inserts_rejected", None),
        ),
        5 => format!(
            "others' p95 change {} · lag p99 {} s · flood ends in an hour {}",
            m("others_live_p95_change", None),
            m("others_lag_s", None),
            m("flood_pause_ends_max_hour", None),
        ),
        _ => String::new(),
    }
}

/// What row 0 did not judge: a copy that a replay relay skipped has no served-log line, so it is neither missing nor
/// recorded.
fn not_covered(steps: &[Step]) -> String {
    let n: u64 = steps.iter().map(|s| s.skipped).sum();
    let copies = if n == 1 { "copy" } else { "copies" };
    format!(
        "{} {copies} skipped by the relays, not covered",
        thousands(n)
    )
}

/// The first stage that gives way, in the order of the steps: the replay side that could not feed the rate, the
/// chain over its epoch, copies left unread or read pauses, live lag over 5 s, then copies served and not recorded.
fn gives_way(steps: &[Step]) -> String {
    for s in steps {
        let at = |stage: &str, why: String| format!("{stage} at {} x live ({why})", s.x);
        if s.fed.behind_max_s > 1.0 || s.fed.ran_out {
            let why = format!(
                "the harness fed {} of {} events/s",
                whole(float(s.fed.events) / s.seconds),
                whole(s.target_events_per_s)
            );
            return at("replay", why);
        }
        if s.chain_epoch_max.is_some_and(|c| c >= 1.0) {
            return at(
                "chain",
                format!(
                    "{:.0}% of the epoch",
                    s.chain_epoch_max.unwrap_or(0.0) * 100.0
                ),
            );
        }
        if s.skipped > 0 {
            let why = format!(
                "the replay relays skipped {} copies that collect did not read",
                thousands(s.skipped)
            );
            return at("sockets", why);
        }
        if s.read_pauses.is_some_and(|p| p > 0.0) {
            return at(
                "sockets",
                format!("{:.0} s of read pauses", s.read_pauses.unwrap_or(0.0)),
            );
        }
        if s.live_p95_s.is_some_and(|p| p > 5.0) {
            return at(
                "record",
                format!("live p95 {:.1} s", s.live_p95_s.unwrap_or(0.0)),
            );
        }
        if !s.quiesced || s.sightings_per_s < 0.95 * s.served_per_s {
            let why = format!(
                "{} of {} copies/s recorded",
                whole(s.sightings_per_s),
                whole(s.served_per_s)
            );
            return at("admission", why);
        }
    }
    let top = steps.iter().map(|s| s.x).max().unwrap_or(0);
    format!("none up to {top} x live")
}

/// Exports `needed` events of the Parquet files of `dir/events` with their relays among the `relays` relays with
/// the most sightings in those files, as `relays TAB event JSON` lines, by DuckDB. Returns the file and the corpus
/// line of the report. The events are the newest of those files: a live copy carries a recent `created_at`, so an
/// epoch of live rows touches the newest partitions, as on the network; events drawn from every year would make each
/// epoch write to dozens of old partitions, a load of history, not of live. The relays are ranked on those events.
/// The rows stream from the files to the output: the newest `needed` events are those at or after one `created_at`
/// (a tie at it adds a few), and the relays of each row are looked up in a map of the `relays` relays, so no step holds
/// a table per event. One query over the whole rows took 58 GB, and one with a table of the ids and a relay list per
/// id ran out of a 4 GB limit (both measured). The `created_at` of the cutoff comes from two counts, per day and then
/// per second of one day, not from a sort of the newest `needed` values: those counts hold at most a row per day of
/// the corpus and 172,800 rows, at any `needed` and in any month, where the sort held `needed` values per thread.
fn export(dir: &Path, work: &Path, needed: u64, relays: usize) -> io::Result<(PathBuf, String)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("events"))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "parquet"))
        .collect();
    files.sort();
    let take = usize::try_from(needed.div_ceil(EVENTS_PER_FILE))
        .unwrap_or(usize::MAX)
        .clamp(1, files.len().max(1));
    let all = files.len();
    files.truncate(take);
    let list: Vec<String> = files.iter().map(|p| format!("'{}'", p.display())).collect();
    let out = work.join("corpus.tsv");
    // The cutoff is the `needed`-th largest `created_at`: the newest day whose count, with those of the days after it,
    // reaches `needed`, then the newest second of that day that does. With fewer events than `needed`, the oldest
    // `created_at`. `created_at // 86400` rises with `created_at` (day 0 holds the second before 0 too), which is all
    // that the two counts need.
    let sql = format!(
        "SET memory_limit = '{EXPORT_MEMORY_GB}GB'; SET threads = {threads}; SET preserve_insertion_order = false;
SET temp_directory = '{spill}';
SET VARIABLE day = (SELECT {{'d': d, 'after': total - n}} FROM
  (SELECT d, n, sum(n) OVER (ORDER BY d DESC) AS total FROM
    (SELECT created_at // 86400 AS d, count(*) AS n FROM {files} WHERE created_at IS NOT NULL GROUP BY 1))
  WHERE total >= {needed} ORDER BY d DESC LIMIT 1);
SET VARIABLE cutoff = coalesce((SELECT max(created_at) FROM
  (SELECT created_at, getvariable('day').after + sum(n) OVER (ORDER BY created_at DESC) AS total FROM
    (SELECT created_at, count(*) AS n FROM {files} WHERE created_at // 86400 = getvariable('day').d GROUP BY 1))
  WHERE total >= {needed}), (SELECT min(created_at) FROM {files}));
SET VARIABLE top = (SELECT map(list(relay), list(r)) FROM
  (SELECT relay, (row_number() OVER (ORDER BY n DESC, relay) - 1)::INTEGER AS r FROM
    (SELECT s.relay AS relay, count(*) AS n FROM
      (SELECT unnest(seen_on) AS s FROM {files} WHERE created_at >= getvariable('cutoff')) GROUP BY 1)
    QUALIFY r < {relays}));
COPY (SELECT concat(rs, chr(9), event) FROM (SELECT array_to_string(list_sort(list_filter(
    list_transform(f.seen_on, lambda s: getvariable('top')[s.relay]), lambda r: r IS NOT NULL)), ',') AS rs,
  to_json(struct_pack(id := lower(hex(f.id)), pubkey := lower(hex(f.pubkey)), created_at := f.created_at,
    kind := f.kind, tags := json(f.tags), content := f.content, sig := lower(hex(f.sig)))) AS event
  FROM {files} f WHERE f.created_at >= getvariable('cutoff')) WHERE rs <> ''
) TO '{out}' (FORMAT csv, HEADER false, QUOTE '', ESCAPE '', DELIMITER '\\x01');",
        threads = (EXPORT_MEMORY_GB / EXPORT_THREAD_MEMORY_GB).max(1),
        files = format!("read_parquet([{}])", list.join(", ")),
        out = out.display(),
        spill = work.join("duckdb.tmp").display()
    );
    // The COPY writes the file; the progress lines of duckdb are no part of the report.
    let status = Command::new("duckdb")
        .arg("-c")
        .arg(&sql)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "duckdb export of {} failed",
            dir.display()
        )));
    }
    let line = format!(
        "{} (Parquet, {take} of {all} files, {} events asked)",
        dir.display(),
        thousands(needed)
    );
    Ok((out, line))
}

/// Waits until every copy that the replay relays did not skip is on its socket and in the served log, or ended with
/// its connection; false at `deadline`.
async fn drain(net: &Relays, deadline: tokio::time::Instant) -> bool {
    tokio::time::timeout_at(deadline, net.budget.drained())
        .await
        .is_ok()
}

/// Waits until each lane of collect acknowledged an epoch whose W is past `ms`; false at `deadline`.
async fn quiesce(ch: &Ch, ms: u64, deadline: tokio::time::Instant) -> bool {
    while tokio::time::Instant::now() < deadline {
        let w = ch
            .number(&format!(
                "SELECT least(maxIf(wms, writer = 'live'), maxIf(wms, writer = 'bulk')) FROM \
                 (SELECT writer, toUnixTimestamp64Milli(toDateTime64(w, 3)) AS wms FROM {PG_FROM_CH})"
            ))
            .unwrap_or(0.0);
        if w >= float(ms) {
            return true;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    false
}

/// The p95 of the CPU cores of a cgroup over 10 s windows, from the samples of its `usage_usec`.
fn cores_p95(usec: &[(u64, f64)]) -> Option<f64> {
    let mut cores: Vec<f64> = usec
        .iter()
        .zip(usec.iter().skip(10))
        .map(|(a, b)| (b.1 - a.1) / 1e6 / (float(b.0 - a.0) / 1000.0))
        .collect();
    if cores.is_empty() {
        return None;
    }
    cores.sort_by(f64::total_cmp);
    let at = (cores.len() * 95).div_ceil(100).saturating_sub(1);
    cores.get(at).copied()
}

/// The key of the served lines of a row in the harness table `served`, beside the steps (× live): `DURING + row`.
const DURING: u32 = 1_000_000;
/// The fed relays that get the corpus of the hostile relays at the start of row 5, each fewer copies than the live
/// burst of collect's token bucket (5,000), so no fed relay pauses for it.
const HELD_BY: usize = 10;

/// What a run measured on its stack.
struct Measured {
    steps: Vec<Step>,
    samples_parquet: Vec<u8>,
    row4: Option<Row4>,
    row6: Option<row6::Row6>,
    row5: Option<Row5>,
    /// The stops and starts of services that rows made.
    restarts: Vec<stack::Restart>,
    /// The idle reading after the last row.
    idle: idle::Idle,
}

/// The measures of row 4 and its row 0.
#[derive(Clone, Debug, Default)]
struct Row4 {
    /// `None`: no live session ran when ClickHouse stopped.
    sessions_not_ended_at_stop: Option<u64>,
    resume_s: Option<f64>,
    epochs_lost: u64,
    /// The instant reading resumed after the stop, from the read-pause counter; `None`: no pause.
    resumed: Option<u64>,
    collector_memory: f64,
    completeness: Completeness,
}

/// The measures of row 5, the parts it could not judge, and its row 0.
#[derive(Clone, Debug, Default)]
struct Row5 {
    measures: Vec<(&'static str, f64)>,
    notes: Vec<String>,
    completeness: Completeness,
}

/// The harness while it measures: the stack, the relays, its tables, the sampler and the served log read so far.
struct Run<'a> {
    stack: &'a Stack,
    net: &'a Relays,
    /// The hostile relays of row 5; `None` in a run with none (`--scale`, `--read-load`).
    hostiles: Option<&'a row5::Hostiles>,
    ch: Ch,
    sampler: Sampler,
    cursor: LogCursor,
    /// The registry id of each hostile relay (`row5::ROLES` order).
    hostile_ids: Vec<u32>,
}

impl<'a> Run<'a> {
    /// The harness tables on the running stack, the registry ids of the served relays (the fed relays of `net` and
    /// the `hostiles`), and the sampler. The hostile relays leave `active` (`dormant`) until row 5.
    fn start(
        stack: &'a Stack,
        net: &'a Relays,
        hostiles: Option<&'a row5::Hostiles>,
    ) -> io::Result<Run<'a>> {
        let ch = Ch::parse(&stack.ch_url())?;
        ch.query(&format!("CREATE DATABASE IF NOT EXISTS {HARNESS}"))?;
        row0::create(&ch, HARNESS)?;
        row5::create(&ch, HARNESS)?;
        ch.query(&format!(
            "CREATE TABLE IF NOT EXISTS {HARNESS}.metrics (ms UInt64, series LowCardinality(String), value Float64) \
             ENGINE = MergeTree ORDER BY (series, ms)"
        ))?;
        let mut names: Vec<(String, String)> = (0..net.len())
            .map(|i| (net.served_url(i), net.registry_url(i)))
            .collect();
        let hostile_urls: Vec<String> = hostiles.map_or_else(Vec::new, |h| {
            (0..row5::HOSTILE).map(|j| h.handle.url(j)).collect()
        });
        if let Some(h) = hostiles {
            for (j, url) in hostile_urls.iter().enumerate() {
                names.push((url.clone(), hostile_registry_url(h, j)));
            }
        }
        row0::map_relays(&ch, stack::REGISTRY, HARNESS, &names)?;
        let mapped = ch.number(&format!("SELECT count() FROM {HARNESS}.relay_map"))?;
        if mapped < float(u64::try_from(names.len()).unwrap_or(0)) {
            return Err(io::Error::other(format!(
                "the registry holds {mapped} of {} relays",
                names.len()
            )));
        }
        let mut hostile_ids = Vec::new();
        for url in &hostile_urls {
            let id = ch.number(&format!(
                "SELECT relay FROM {HARNESS}.relay_map WHERE url = '{url}'"
            ))?;
            hostile_ids.push(u32::try_from(whole(id)).unwrap_or(0));
        }
        if !hostile_ids.is_empty() {
            // Out of `active` until row 5: collect stops their actors at its next read of the registry, and dials
            // them no more (docs/spec/collect.md#relays).
            stack.set_state(&hostile_ids, "dormant")?;
        }
        let sampler = Sampler::start(
            stack.cgroup("collect")?,
            stack.cgroup("clickhouse")?,
            ch.clone(),
            RECORD.into(),
            stack.metrics_addr(),
        );
        Ok(Run {
            stack,
            net,
            hostiles,
            ch,
            sampler,
            cursor: LogCursor::new(&stack.dir().join("served.log")),
            hostile_ids,
        })
    }

    /// Stops the sampler and returns its samples, after the `earlier` ones of another stack of the run, as
    /// `metrics.parquet`, through the harness table `metrics`.
    fn finish(self, earlier: Vec<sample::Sample>) -> io::Result<Vec<u8>> {
        let mut samples = earlier;
        samples.extend(self.sampler.finish());
        let mut tsv = String::new();
        for s in &samples {
            let _ = writeln!(tsv, "{}\t{}\t{}", s.ms, s.series, s.value);
        }
        self.ch.insert(
            &format!("INSERT INTO {HARNESS}.metrics FORMAT TSV"),
            tsv.as_bytes(),
        )?;
        self.ch.query_bytes(&format!(
            "SELECT * FROM {HARNESS}.metrics ORDER BY series, ms FORMAT Parquet"
        ))
    }

    /// A condition on `relay` that keeps the fed relays only.
    fn fed_relays(&self) -> String {
        if self.hostile_ids.is_empty() {
            return "1".to_owned();
        }
        let ids: Vec<String> = self.hostile_ids.iter().map(u32::to_string).collect();
        format!("relay NOT IN ({})", ids.join(","))
    }

    /// Row 0 of the copies served since the last call, as `key` in the harness table: the queues of the relays
    /// empty first, then an epoch whose W is past that instant is acknowledged. A copy that a paused socket of
    /// collect still holds in its kernel buffers is logged as served and read later, so a missing count over 0 is
    /// taken again after each newer epoch until it is 0 or the limit ends; a copy that never arrives stays missing.
    /// `missing` counts the served pairs whose relay holds `keep`. Returns the count, its instant and whether the
    /// last wait ended in an epoch.
    async fn settle(
        &mut self,
        key: u32,
        from_ms: u64,
        keep: &str,
    ) -> io::Result<(Completeness, u64, bool)> {
        let deadline = tokio::time::Instant::now() + QUIESCE_LIMIT;
        let quiesced = drain(self.net, deadline).await
            && quiesce(&self.ch, now_ms() + EPOCH_MS, deadline).await;
        let (ch, cursor) = (&self.ch, &mut self.cursor);
        row0::recount(
            quiesced,
            || {
                loop {
                    let piece = cursor.take(LOAD_PIECE)?;
                    if piece.is_empty() {
                        break;
                    }
                    row0::load(ch, HARNESS, key, &piece)?;
                }
                let t2 = now_ms();
                Ok((
                    row0::check_where(ch, RECORD, HARNESS, key, from_ms, t2, keep)?,
                    t2,
                ))
            },
            async || quiesce(ch, now_ms() + EPOCH_MS, deadline).await,
        )
        .await
    }

    /// The largest sample of `series` in `[from, to)`.
    fn peak(&self, series: &str, from: u64, to: u64) -> Option<f64> {
        self.sampler
            .series(series, from, to)
            .iter()
            .map(|s| s.1)
            .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))))
    }
}

/// The `q` quantile of the live lag of the copies first seen in `[from, to)` on the relays that hold `keep`, in
/// seconds: from the arrival of a copy (`first_seen`) to the commit of the first epoch whose W covers it. `None`
/// with no such copy.
fn live_lag(ch: &Ch, q: f64, from: u64, to: u64, keep: &str) -> io::Result<Option<f64>> {
    let copies = format!(
        "SELECT 1 AS k, toUnixTimestamp64Milli(first_seen) AS fs FROM {RECORD}.sightings \
         WHERE src = 0 AND method = 'live' AND ({keep}) AND first_seen >= fromUnixTimestamp64Milli({from}) \
         AND first_seen < fromUnixTimestamp64Milli({to})"
    );
    if ch.number(&format!("SELECT count() FROM ({copies})"))? == 0.0 {
        return Ok(None);
    }
    ch.number(&format!(
        "SELECT quantile({q})(b.ack - s.fs) / 1000 FROM ({copies}) AS s \
         ASOF JOIN (SELECT 1 AS k, toUnixTimestamp64Milli(toDateTime64(w, 3)) AS wms, \
          toUnixTimestamp64Milli(toDateTime64(acked, 3)) AS ack \
          FROM {PG_FROM_CH} WHERE writer = 'live') AS b ON s.k = b.k AND s.fs <= b.wms"
    ))
    .map(Some)
}

/// The steps, then row 4, then row 6, then row 5 on the running stack (the order of docs/spec/code.md#load-test).
async fn measure(
    stack: &Stack,
    net: &Relays,
    hostiles: &row5::Hostiles,
    source: &mut Source,
    plan: &Plan<'_>,
    earlier: Vec<sample::Sample>,
) -> io::Result<Measured> {
    let mut run = Run::start(stack, net, Some(hostiles))?;
    let mut done = Vec::new();
    for &x in plan.steps {
        done.push(step(&mut run, source, x, plan.step_s).await?);
    }
    let mut restarts = Vec::new();
    let row4 = if plan.row4 {
        let (r4, restart) = row4_run(&mut run, source).await?;
        restarts.push(restart);
        Some(r4)
    } else {
        None
    };
    let row6 = if plan.row6 {
        Some(row6::run(&mut run, source, plan.step_s).await?)
    } else {
        None
    };
    let row5 = match &plan.row5 {
        Some(r5) => Some(row5_run(&mut run, source, r5, plan.step_s).await?),
        None => None,
    };
    // The row `idle` after the last row (docs/spec/flow.md#idle-pools): no relay can send, then the reading.
    net.stop().await;
    hostiles.stop().await;
    let idle = idle::read(stack).await?;
    let samples_parquet = run.finish(earlier)?;
    Ok(Measured {
        steps: done,
        samples_parquet,
        row4,
        row6,
        row5,
        restarts,
        idle,
    })
}

/// One step of `x` × live for `step_s`, with its row 0.
async fn step(run: &mut Run<'_>, source: &mut Source, x: u32, step_s: u64) -> io::Result<Step> {
    let fed = feed_step(run, source, f64::from(x) * LIVE_EVENTS_PER_S, step_s).await;
    judge_step(run, x, fed).await
}

/// The feed of a step: `target` events a second from `t0` to `t1`, and the copies that the relays skipped before it.
struct StepFeed {
    target: f64,
    t0: u64,
    t1: u64,
    fed: feed::Fed,
    skipped_before: u64,
}

/// `target` events a second for `step_s`: a step of rows 1 and 2, or a phase of the read load at its own rate.
async fn feed_step(run: &Run<'_>, source: &mut Source, target: f64, step_s: u64) -> StepFeed {
    let t0 = now_ms();
    let skipped_before = run.net.skipped();
    let fed = feed::feed(run.net, source, target, Duration::from_secs(step_s)).await;
    StepFeed {
        target,
        t0,
        t1: now_ms(),
        fed,
        skipped_before,
    }
}

/// The step of `feed`, with its row 0 under `x` in the harness table `served`.
async fn judge_step(run: &mut Run<'_>, x: u32, feed: StepFeed) -> io::Result<Step> {
    let StepFeed {
        target,
        t0,
        t1,
        fed,
        skipped_before,
    } = feed;
    let (completeness, t2, quiesced) = run.settle(x, t0, "1").await?;
    let ch = &run.ch;
    let seconds = float(t1 - t0) / 1000.0;
    let window = format!(
        "first_seen >= fromUnixTimestamp64Milli({t0}) AND first_seen < fromUnixTimestamp64Milli({t1})"
    );
    let served = ch.number(&format!(
        "SELECT count() FROM {HARNESS}.served WHERE step = {x}"
    ))?;
    let counts = ch.query(&format!(
        "SELECT count(), uniqExact(id) FROM {RECORD}.sightings FINAL WHERE src = 0 AND {window}"
    ))?;
    let mut counts = counts
        .split_whitespace()
        .map(|v| v.parse::<f64>().unwrap_or(0.0));
    let (sightings, events) = (counts.next().unwrap_or(0.0), counts.next().unwrap_or(0.0));
    let live_p95 = live_lag(ch, 0.95, t0, t1, "1")?;
    // The live chain over its epoch: an epoch is sealed `chain_ms` before its commit, and lasts from the seal before
    // it, at least the length of the lane (2 s, docs/spec/flow.md#epoch). W is no seal time: it is the arrival
    // watermark.
    let chain = ch.number(&format!(
        "SELECT max(chain_ms / greatest({EPOCH_MS}, seal - prev)) FROM (SELECT seal, chain_ms, ack, \
         lagInFrame(seal, 1, 0) OVER (ORDER BY epoch ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) \
         AS prev FROM (SELECT epoch, chain_ms, toUnixTimestamp64Milli(toDateTime64(acked, 3)) AS ack, \
         ack - chain_ms AS seal FROM {PG_FROM_CH} WHERE writer = 'live')) \
         WHERE prev > 0 AND ack >= {t0} AND ack < {t2}"
    ))?;
    let pauses = run.sampler.series(sample::METRICS[0], t0, t2);
    let read_pauses = match (pauses.first(), pauses.last()) {
        (Some(a), Some(b)) => Some(b.1 - a.1),
        _ => None,
    };
    Ok(Step {
        x,
        target_events_per_s: target,
        fed,
        skipped: run.net.skipped() - skipped_before,
        seconds,
        served_per_s: served / seconds,
        events_per_s: events / seconds,
        sightings_per_s: sightings / seconds,
        live_p95_s: live_p95,
        chain_epoch_max: Some(chain),
        parts_max: run.peak("parts_max", t0, t2),
        read_pauses,
        collector_cores: cores_p95(&run.sampler.series("collect_cpu_usec", t0, t1)),
        clickhouse_cores: cores_p95(&run.sampler.series("clickhouse_cpu_usec", t0, t1)),
        collector_memory: run.peak("collect_memory", t0, t2).unwrap_or(0.0),
        clickhouse_memory: run.peak("clickhouse_memory", t0, t2).unwrap_or(0.0),
        completeness,
        quiesced,
    })
}

/// Row 4 at 1 × live: the feed runs through `BEFORE`, the stop of `DOWN` and `AFTER`; on a thread of its own the
/// harness reads the sightings of each acknowledged epoch, stops ClickHouse and starts it (`Stack::stop_for`).
async fn row4_run(run: &mut Run<'_>, source: &mut Source) -> io::Result<(Row4, stack::Restart)> {
    let t0 = now_ms();
    let (stack, ch) = (run.stack.clone(), run.ch.clone());
    let stopper = tokio::task::spawn_blocking(move || {
        std::thread::sleep(row4::BEFORE);
        let before = row4::epoch_counts(&ch, RECORD, PG_FROM_CH, t0, now_ms())?;
        let restart = stack.stop_for("clickhouse", row4::DOWN)?;
        Ok::<_, io::Error>((before, restart))
    });
    let length = row4::BEFORE + row4::DOWN + row4::AFTER;
    let (_, stopped) = tokio::join!(
        feed::feed(run.net, source, LIVE_EVENTS_PER_S, length),
        stopper
    );
    let (before, restart) = stopped.map_err(io::Error::other)??;
    let (completeness, t2, _) = run.settle(DURING + 4, t0, "1").await?;
    let pauses = run.sampler.series(sample::METRICS[0], t0, t2 + 1);
    let pause = row4::pause(&pauses, restart.start_ms, t2 + 1);
    let ch = &run.ch;
    let not_ended = row4::not_ended(
        &row4::stop_sessions(ch, RECORD, restart.stop_ms, "1")?,
        restart.stop_ms,
        restart.start_ms,
        pause.as_ref(),
    );
    let first_ack = ch.number(&format!(
        "SELECT min(toUnixTimestamp64Milli(toDateTime64(acked, 3))) FROM {PG_FROM_CH} WHERE writer = 'live' \
         AND toUnixTimestamp64Milli(toDateTime64(acked, 3)) > {}",
        restart.start_ms
    ))?;
    let after = row4::epoch_counts(ch, RECORD, PG_FROM_CH, t0, restart.stop_ms)?;
    let row = Row4 {
        sessions_not_ended_at_stop: not_ended,
        resume_s: (first_ack > 0.0).then(|| (first_ack - float(restart.start_ms)) / 1000.0),
        epochs_lost: row4::lost(&before, &after),
        resumed: pause.map(|p| p.resumed),
        collector_memory: run.peak("collect_memory", t0, t2).unwrap_or(0.0),
        completeness,
    };
    Ok((row, restart))
}

/// What row 5 needs before the stack starts: the corpus of the hostile relays and the burst of the slow reader.
struct Row5Plan {
    corpus: row5::Corpus,
    burst: Vec<bigbrotr_core::Event>,
}

/// Row 5: the hostile relays, stopped and `dormant` until now, start and become `active`. collect reads the
/// registry every 30 s, and gives a relay that becomes `active` a new actor that starts from the probe
/// (docs/spec/collect.md#relays), so every hostile relay is new to the one collect process of the run. The corpus
/// goes to fed relays (held elsewhere), the burst to the slow reader once it has a live subscription; `step_s` at
/// 1 × live; then the hostile relays stop and `step_s` more at 1 × live are the baseline of the others; then row 0
/// and the parts.
async fn row5_run(
    run: &mut Run<'_>,
    source: &mut Source,
    plan: &Row5Plan,
    step_s: u64,
) -> io::Result<Row5> {
    use row5::Role;
    let h = run
        .hostiles
        .ok_or_else(|| io::Error::other("row 5 without its hostile relays"))?;
    let at = |role| row5::index(role);
    h.start().await?;
    run.stack.set_state(&run.hostile_ids, "active")?;
    row5::hold(&run.ch, HARNESS, "corpus", &plan.corpus.events)?;
    row5::hold(&run.ch, HARNESS, "burst", &plan.burst)?;
    let mut notes = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
    while h.handle.live_subscriptions(at(Role::SlowReader)) == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if h.handle.live_subscriptions(at(Role::SlowReader)) == 0 {
        notes.push("the slow-reader relay had no live subscription after 10 min".to_owned());
    }
    let t0 = now_ms();
    for (i, e) in plan.corpus.events.iter().enumerate() {
        run.net.feed(i % HELD_BY, e);
    }
    for e in &plan.burst {
        h.handle.publish(at(Role::SlowReader), e.clone());
    }
    let length = Duration::from_secs(step_s);
    feed::feed(run.net, source, LIVE_EVENTS_PER_S, length).await;
    let t1 = now_ms();
    let counters = row5::counters(h);
    let flood_live_subs = h.handle.live_subscriptions(at(Role::Flood));
    h.stop().await;
    let b0 = now_ms();
    feed::feed(run.net, source, LIVE_EVENTS_PER_S, length).await;
    let b1 = now_ms();
    let keep = run.fed_relays();
    let (completeness, t2, _) = run.settle(DURING + 5, t0, &keep).await?;

    let ch = &run.ch;
    let ids: [u32; row5::HOSTILE] = run
        .hostile_ids
        .as_slice()
        .try_into()
        .map_err(|_| io::Error::other("row 5 without the registry id of each hostile relay"))?;
    let id = |role| ids[row5::index(role)];
    let mut restricted_reqs: u64 = counters
        .iter()
        .map(|c| row5::naming(&c.reqs, &plan.corpus.restricted))
        .sum();
    for r in 0..NORMAL {
        let (server, i) = run.net.at(r);
        restricted_reqs += row5::naming(&server.counters(i).reqs, &plan.corpus.restricted);
    }
    let text = ch.query(&format!(
        "SELECT count(), countIf(outcome = 'not_served') FROM {RECORD}.samples FINAL \
         WHERE kind IN (4, 1059) FORMAT TSV"
    ))?;
    let mut v = text.split_whitespace().map(str::parse::<u64>);
    let sample_rows = match (v.next(), v.next()) {
        (Some(Ok(a)), Some(Ok(b))) => (a, b),
        _ => {
            let what = format!("samples of kinds 4 and 1059: {text}");
            return Err(io::Error::new(io::ErrorKind::InvalidData, what));
        }
    };
    // Row 0 for the slow reader: every pair it served, live or in a history answer, is recorded on it.
    let slow = id(Role::SlowReader);
    let slow_served = row0::check_where(
        ch,
        RECORD,
        HARNESS,
        DURING + 5,
        t0,
        t2,
        &format!("relay = {slow}"),
    )?;
    let mut status: [row5::Status; row5::HOSTILE] = Default::default();
    for (j, s) in status.iter_mut().enumerate() {
        *s = row5::status(ch, stack::RELAY_STATUS, ids[j])?;
    }
    let facts = row5::Facts {
        ids,
        others_p95: live_lag(ch, 0.95, t0, t1, &keep)?,
        baseline_p95: live_lag(ch, 0.95, b0, b1, &keep)?,
        others_p99: live_lag(ch, 0.99, t0, t1, &keep)?,
        false_sig: row5::recorded_not_held(ch, RECORD, HARNESS, id(Role::BadSigs), "corpus")?,
        unserved: row5::unserved(
            ch,
            RECORD,
            HARNESS,
            &[id(Role::Advertise), id(Role::AdvertisePopular)],
        )?,
        sessions: row5::sessions(ch, RECORD, &ids)?,
        status,
        upgrades: std::array::from_fn(|j| counters[j].upgrades.clone()),
        requests: std::array::from_fn(|j| counters[j].requests.clone()),
        dropped_ms: counters[at(Role::SlowReader)]
            .dropped
            .iter()
            .map(|t| h.ms(*t))
            .collect(),
        flood_live_closes: counters[at(Role::Flood)].live_closes.len(),
        flood_live_subs,
        restricted_reqs,
        restricted_sample_rows: sample_rows,
        slow_missing: row5::held_not_recorded(ch, RECORD, HARNESS, slow, "burst")?
            + slow_served.missing,
        hidden: row5::hidden(&plan.corpus.events),
    };
    let (measures, more) = row5::judge(&facts);
    notes.extend(more);
    Ok(Row5 {
        measures,
        notes,
        completeness,
    })
}

/// The registry name of hostile relay `j`: the relays after the fed ones (`stack::relay_url`).
fn hostile_registry_url(h: &row5::Hostiles, j: usize) -> String {
    stack::relay_url(NORMAL + j, h.handle.addr(j).port())
}

#[cfg(test)]
mod tests {
    // clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::collections::BTreeSet;
    use std::net::TcpStream;
    use std::sync::atomic::{AtomicU64, Ordering};

    use bigbrotr_core::{Event, Kind};
    use serde_json::{Value, json};
    use tokio_tungstenite::tungstenite::{self, Message};

    use super::*;

    type Client = tungstenite::WebSocket<TcpStream>;

    fn text(ws: &mut Client) -> Value {
        loop {
            if let Message::Text(t) = ws.read().unwrap() {
                return serde_json::from_str(t.as_str()).unwrap();
            }
        }
    }

    fn temp_log(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "loadtest-{name}-{}-{}.log",
            std::process::id(),
            now_ms()
        ))
    }

    /// A client of relay `relay` with one live subscription, read up to its `EOSE`.
    fn subscribed(net: &Relays, relay: usize) -> Client {
        let (server, r) = net.at(relay);
        let tcp = TcpStream::connect(server.addr(r)).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        let (mut ws, _) = tungstenite::client::client(server.url(r), tcp).unwrap();
        ws.send(Message::text(json!(["REQ", "l", {"limit": 0}]).to_string()))
            .unwrap();
        assert_eq!(text(&mut ws), json!(["EOSE", "l"]));
        ws
    }

    /// Tells the clients of relay `relay` that the feed ended. The relay writes the notice after every copy it queued
    /// before, and each of those has its served-log line by then.
    fn end(net: &Relays, relay: usize) {
        let (server, r) = net.at(relay);
        server.notice(r, "end");
    }

    /// The ids of the copies the client gets up to the notice of `end`.
    fn read_to_end(ws: &mut Client) -> Vec<String> {
        let mut ids = Vec::new();
        loop {
            let msg = text(ws);
            if msg == json!(["NOTICE", "end"]) {
                return ids;
            }
            assert_eq!(msg[0], "EVENT");
            ids.push(msg[2]["id"].as_str().unwrap().to_owned());
        }
    }

    /// `base` under an id of its own for each `n`. The relay does not verify what it is fed.
    fn copy(base: &Event, n: u64) -> Event {
        let mut e = base.clone();
        e.id.0[..8].copy_from_slice(&n.to_be_bytes());
        e
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The `(url, id)` of each line of the served log.
    fn served(log: &Path) -> Vec<(String, String)> {
        let text = std::fs::read_to_string(log).unwrap();
        std::fs::remove_file(log).unwrap();
        text.lines()
            .map(|l| {
                let mut cells = l.split('\t');
                (
                    cells.next().unwrap().to_owned(),
                    cells.next().unwrap().to_owned(),
                )
            })
            .collect()
    }

    // Property: memory_errors counts a kill of a main process once although both the OOM count and the stopped or
    // started services name it; a second kill, a stopped service with no kill and a kill of a child process with no
    // stop each add one. Source of truth: the counts written here.
    #[test]
    fn memory_errors_count_a_main_kill_once() {
        assert_eq!(memory_error_count(&[], (0, 0)), 0);
        assert_eq!(memory_error_count(&["collect"], (1, 0)), 1);
        assert_eq!(memory_error_count(&["collect"], (2, 0)), 2);
        assert_eq!(memory_error_count(&[], (0, 1)), 1);
        assert_eq!(memory_error_count(&["clickhouse", "postgres"], (1, 1)), 3);
        assert_eq!(
            memory_error_count(&["collect", "clickhouse", "postgres"], (0, 0)),
            3
        );
    }

    /// The report of a run of `steps` on a stack made by hand, with the verdict of row 0.
    fn rendered(steps: &[Step]) -> (Value, String, u32) {
        rendered_with(steps, None, &[0])
    }

    /// `rendered` with row 3 on its stack, and the verdicts of `wanted`.
    fn rendered_with(
        steps: &[Step],
        row3: Option<&row3::Ran>,
        wanted: &[u8],
    ) -> (Value, String, u32) {
        rendered_rows(steps, row3, None, None, wanted)
    }

    /// `rendered_with` with row 6 on the stack of the steps and row 7 on its own stack.
    fn rendered_rows(
        steps: &[Step],
        row3: Option<&row3::Ran>,
        row6: Option<row6::Row6>,
        row7: Option<&row7::Ran>,
        wanted: &[u8],
    ) -> (Value, String, u32) {
        let args = Args {
            compose: "tests/load/compose.yaml".into(),
            corpus: None,
            steps: steps.iter().map(|s| s.x).collect(),
            rows: "0".into(),
            memory: "24GB".into(),
            minutes: 20,
            quick: true,
            scale: false,
            read_load: false,
            machine: None,
        };
        let shape = Shape {
            need_bytes: 0,
            clickhouse_bytes: 0,
            collect_bytes: 0,
            postgres_bytes: 0,
            sockets: 3600,
            live: 2000,
            max_event_size: 524_288,
        };
        let measured = Measured {
            steps: steps.to_vec(),
            samples_parquet: Vec::new(),
            row4: None,
            row6,
            row5: None,
            restarts: Vec::new(),
            idle: idle::Idle {
                pools: [0, 4096, 0],
                collect: START.clone(),
            },
        };
        let report = Report {
            args: &args,
            minutes: 20,
            started_ms: 0,
            ended_ms: 0,
            oom: (0, 0),
            corpus_line: "synthetic",
            shape: &shape,
            measured: &measured,
            first: &[],
            last: &[],
            start: &START,
            corpus_skipped: Vec::new(),
            folder: Path::new("."),
            row3,
            row7,
            machine: None,
        };
        render(&report, wanted)
    }

    /// The collect of `rendered`, the same at `start` and at `idle`.
    const START: idle::Reading = idle::Reading {
        container: String::new(),
        started_ms: 1_797_588_672_123,
    };

    // Property: the row `idle` of the report holds one `pool_bytes` per pool and the four collect measures, each
    // with its `at`, as read and not compared, every one with `during` the last row (none when no row ran);
    // report.md has their line. Source of truth: the table of docs/spec/code.md#load-report, row `idle` ("every value
    // of the row carries `during`"), and the values given here.
    #[test]
    fn the_idle_row_is_in_the_report() {
        let (doc, md, _) = rendered(&[Step {
            x: 1,
            ..Step::default()
        }]);
        let idle: Vec<&Value> = doc["measures"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["row"] == "idle")
            .collect();
        let want = [
            json!({ "row": "idle", "name": "pool_bytes", "pool": "live", "during": 2, "value": 0 }),
            json!({ "row": "idle", "name": "pool_bytes", "pool": "history", "during": 2, "value": 4096 }),
            json!({ "row": "idle", "name": "pool_bytes", "pool": "message", "during": 2, "value": 0 }),
            json!({ "row": "idle", "name": "collect_container", "at": "start", "during": 2, "value": "" }),
            json!({ "row": "idle", "name": "collect_started_ms", "at": "start", "during": 2, "value": 1_797_588_672_123u64 }),
            json!({ "row": "idle", "name": "collect_container", "at": "idle", "during": 2, "value": "" }),
            json!({ "row": "idle", "name": "collect_started_ms", "at": "idle", "during": 2, "value": 1_797_588_672_123u64 }),
        ];
        assert_eq!(idle, want.iter().collect::<Vec<_>>());
        assert!(
            md.lines().any(|l| l
                == "idle  stack of row 2: live 0 · history 4096 · message 0 · started 1797588672123 1797588672123"),
            "{md}"
        );
        let (doc, _, _) = rendered(&[]);
        let pools = doc["measures"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["name"] == "pool_bytes")
            .count();
        assert_eq!(pools, 3);
        assert!(
            doc["measures"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m.get("during").is_none())
        );
    }

    // Property: a run with row 3 reports its stack apart: the seven measures of row 3, row 0 `during` 3, the row
    // `idle` of each stack (`during` 3 with the collect of the stack of row 3, `during` 2 with the other), so the
    // held-out script finds two containers; `setup.history` holds the store; `oom_kill` adds the kills of both stacks;
    // row 3 passes on measures within docs/EXIT.md#load-test, and with no clock it is `not run` with its reason.
    // Source of truth: the table of docs/spec/code.md#load-report and the values given here.
    #[test]
    fn the_stack_of_row_3_is_in_the_report() {
        let other = idle::Reading {
            container: "c3".into(),
            started_ms: 1_797_588_000_000,
        };
        let mut ran = row3::Ran {
            measures: Ok(vec![
                ("live_p95_s", 1.5),
                ("credit_spread", 0.1),
                ("collector_memory_last_first", 1.02),
                ("history_mb_s", 19.5),
                ("parts_max", 120.0),
                ("inserts_delayed", 0.0),
                ("inserts_rejected", 0.0),
            ]),
            completeness: row0::Completeness {
                missing: 0,
                extra: 0,
                unserved: 2,
            },
            served_missing: 0,
            held: row3::Held {
                events: 10,
                pairs: 30,
                least_bytes: 40_000,
            },
            capacity: 1.3e8,
            corpus_line: "synthetic".into(),
            skipped: Vec::new(),
            start: other.clone(),
            idle: idle::Idle {
                pools: [0, 0, 0],
                collect: other,
            },
            oom: (1, 0),
            samples: Vec::new(),
        };
        let step = Step {
            x: 1,
            ..Step::default()
        };
        let (doc, md, passed) = rendered_with(std::slice::from_ref(&step), Some(&ran), &[3]);
        assert_eq!(passed, 1, "{md}");
        let find = |row: &str, name: &str, key: &str, value: Value| -> Vec<Value> {
            doc["measures"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["row"] == row && m["name"] == name && m[key] == value)
                .map(|m| m["value"].clone())
                .collect()
        };
        assert_eq!(find("3", "history_mb_s", "row", json!("3")), [json!(19.5)]);
        assert_eq!(find("0", "missing", "during", json!(3)), [json!(0)]);
        assert_eq!(find("0", "extra", "during", json!(3)), [json!(0)]);
        let containers: Vec<Value> = doc["measures"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["name"] == "collect_container" && m["at"] == "start")
            .map(|m| json!([m["during"], m["value"]]))
            .collect();
        assert_eq!(containers, [json!([3, "c3"]), json!([2, ""])]);
        assert_eq!(
            doc["setup"]["history"],
            json!({ "events": 10, "pairs": 30, "least_bytes": 40_000 })
        );
        assert_eq!(doc["oom_kill"], json!({ "collect": 1, "clickhouse": 0 }));
        assert!(!md.contains("row 0 missing"), "{md}");

        // Row 0 during 3 fails; its line says which part.
        ran.completeness.missing = 7;
        ran.served_missing = 3;
        let (doc, md, _) = rendered_with(std::slice::from_ref(&step), Some(&ran), &[3]);
        assert!(
            md.contains("row 0 missing 3 in the served log, 4 in ok sessions"),
            "{md}"
        );
        let missing: Vec<&Value> = doc["measures"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["row"] == "0" && m["during"] == 3 && m["name"] == "missing")
            .map(|m| &m["value"])
            .collect();
        assert_eq!(missing, [&json!(7)]);

        ran.measures = Err("no fed relay got a history request".into());
        let (doc, md, passed) = rendered_with(&[step], Some(&ran), &[3]);
        assert_eq!(passed, 0);
        assert!(
            md.contains("not run: no fed relay got a history request"),
            "{md}"
        );
        assert!(
            doc["measures"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m["row"] != "3")
        );
    }

    // Property: a run of rows 6 and 7 reports each: the three measures of row 6 and row 0 `during` 6 on the stack of
    // the steps, the nine measures of row 7, row 0 `during` 7 and the row `idle` of its own stack (`during` 7, its own
    // collect); `setup.row7` holds the thresholds and the tick of each guard, report.md a line per row with the guard
    // ticks, credit 0, the live subscriptions, the rejected inserts, the bytes freed and the resume; `oom_kill` adds
    // the kills of the stack of row 7. Each row passes at its pass values, fails naming the one measure that fails,
    // and is `not run` with its reason when its setup did not hold. Source of truth: the tables of
    // docs/spec/code.md#load-report and docs/EXIT.md#load-test, and the values given here.
    #[test]
    fn the_rows_6_and_7_are_in_the_report() {
        let own = idle::Reading {
            container: "c7".into(),
            started_ms: 1_797_588_000_000,
        };
        let six = row6::Row6 {
            live_p95_s: Some(2.5),
            live_x: 10.2,
            covered: true,
            window_s: 31.0,
            ended: "exit 0".into(),
            completeness: row0::Completeness::default(),
        };
        let mut seven = row7::Ran {
            measures: Ok(Vec::new()),
            completeness: row0::Completeness::default(),
            facts: row7::Facts {
                volume_bytes: row7::VOLUME_BYTES,
                judged: row7::Judged {
                    history: Some((1_797_588_100_000, 4_990_000_000)),
                    collection: Some((1_797_588_160_000, 3_990_000_000)),
                    credit_zero_tick: Some(1_797_588_105_000),
                    credit_zero_ticks: Some(1),
                    live_lost_at_history: Some(0),
                    live_held_at_guard: Some(0),
                    live_before: 1984,
                },
                inserts_rejected: 0,
                prune_freed_bytes: 2_500_000_000,
                resume_s: 12.5,
                gaps_not_req: 0,
            },
            prune: "prune --before 2026-10: exit 0 in 3.2 s".into(),
            resumed: true,
            start: own.clone(),
            idle: idle::Idle {
                pools: [0, 0, 0],
                collect: own,
            },
            oom: (0, 1),
            samples: Vec::new(),
        };
        seven.measures = Ok(row7::measures(&seven.facts));
        let (doc, md, passed) = rendered_rows(&[], None, Some(six.clone()), Some(&seven), &[6, 7]);
        assert_eq!(passed, 2, "{md}");
        let find = |doc: &Value, row: &str, name: &str| -> Vec<Value> {
            doc["measures"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["row"] == row && m["name"] == name)
                // Numbers as floats, as the report writes them; a text as it is.
                .map(|m| {
                    let v = m["value"].as_f64().map_or(m["value"].clone(), |v| json!(v));
                    json!([m.get("during"), v])
                })
                .collect()
        };
        assert_eq!(find(&doc, "6", "live_x"), [json!([null, 10.2])]);
        assert_eq!(find(&doc, "6", "rebuild_covered"), [json!([null, 1.0])]);
        assert_eq!(
            find(&doc, "7", "volume_bytes"),
            [json!([null, 8_589_934_592.0])]
        );
        assert_eq!(
            find(&doc, "7", "prune_freed_bytes"),
            [json!([null, 2_500_000_000.0])]
        );
        assert_eq!(
            find(&doc, "0", "missing"),
            [json!([7, 0.0]), json!([6, 0.0])]
        );
        let names: Vec<&str> = doc["measures"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["row"] == "7")
            .map(|m| m["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, pass::measures_of(&ROWS[7]));
        assert_eq!(
            find(&doc, "idle", "collect_container")
                .iter()
                .map(|v| v[0].clone())
                .collect::<Vec<_>>(),
            [json!(7), json!(7), json!(6), json!(6)]
        );
        assert_eq!(
            doc["setup"]["row7"]["collection_guard_ms"],
            json!(1_797_588_160_000_u64)
        );
        assert_eq!(
            doc["setup"]["row7"]["history_guard_bytes"],
            json!(5_000_000_000_u64)
        );
        assert_eq!(doc["oom_kill"], json!({ "collect": 0, "clickhouse": 1 }));
        for part in [
            "history guard at 1797588100000 ms, free 4.99 GB",
            "collection guard at 1797588160000 ms, free 3.99 GB",
            "credit 0 at tick 1797588105000 ms (1 ticks)",
            "live subscriptions 1984 before, 0 lost at the history guard, 0 held at the collection guard",
            "0 inserts rejected",
            "freed 2.50 GB",
            "resume 12.5 s",
            "row 6  rebuild of id_index at 10 x live: exit 0",
        ] {
            assert!(md.contains(part), "{part:?} not in {md}");
        }

        // The history guard closes no live subscription.
        seven.facts.judged.live_lost_at_history = Some(1);
        seven.measures = Ok(row7::measures(&seven.facts));
        let (_, md, passed) = rendered_rows(&[], None, None, Some(&seven), &[7]);
        assert_eq!(passed, 0, "{md}");
        assert!(
            md.contains("FAIL   live_lost_at_history 1 against 0"),
            "{md}"
        );
        seven.facts.judged.live_lost_at_history = Some(0);
        seven.facts.inserts_rejected = 1;
        seven.measures = Ok(row7::measures(&seven.facts));
        let failed = Some(row6::Row6 {
            covered: false,
            ..six.clone()
        });
        let (_, md, passed) = rendered_rows(&[], None, failed, Some(&seven), &[6, 7]);
        assert_eq!(passed, 0, "{md}");
        assert!(md.contains("FAIL   rebuild_covered 0 against 1"), "{md}");
        assert!(md.contains("FAIL   inserts_rejected 1 against 0"), "{md}");

        seven.measures = Err("free disk did not fall under the history guard".into());
        let (doc, md, passed) = rendered_rows(&[], None, None, Some(&seven), &[6, 7]);
        assert_eq!(passed, 0);
        assert!(md.contains("not run: row 6 did not run"), "{md}");
        assert!(
            md.contains("not run: free disk did not fall under the history guard"),
            "{md}"
        );
        assert!(find(&doc, "7", "volume_bytes").is_empty());
    }

    // Property: a copy that a load test relay skips, because the unsent copies fill the budget, is counted, has no
    // served-log line, and is in the report: a `skipped` measure of row 0 for its step in report.json, the `skipped`
    // column of the step in report.md, and the line of row 0, passed or failed, says that it did not cover it. Every
    // fed copy is either skipped or sent once with one line, and the unsent bytes never pass the budget. Source of
    // truth: the copies fed here, counted, and the messages that the client reads with tungstenite, which shares no
    // code with replay.
    #[test]
    fn a_skipped_copy_has_no_served_line_and_is_in_the_report() {
        const FED: u64 = 100_000;
        const BUDGET: usize = 1 << 20;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let log = temp_log("skip");
        let net = rt.block_on(Relays::spawn(1, &log, None, BUDGET)).unwrap();
        let mut ws = subscribed(&net, 0);

        // The client reads nothing while every copy is fed.
        let base = crate::fixtures::synthetic(1).remove(0);
        for n in 0..FED {
            net.feed(0, &copy(&base, n));
            assert!(
                net.budget.unsent() <= BUDGET,
                "unsent {}",
                net.budget.unsent()
            );
        }
        let skipped = net.skipped();
        assert!(skipped > 0);

        end(&net, 0);
        let got = read_to_end(&mut ws);
        assert_eq!(u64::try_from(got.len()).unwrap() + skipped, FED);
        assert_eq!(net.budget.unsent(), 0);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        assert!(rt.block_on(drain(&net, deadline)));
        let lines: Vec<String> = served(&log).into_iter().map(|(_, id)| id).collect();
        assert_eq!(lines, got, "one line per copy sent, none for a skipped one");

        let step = |missing| Step {
            x: 10,
            skipped,
            completeness: Completeness {
                missing,
                ..Completeness::default()
            },
            ..Step::default()
        };
        let not_covered = format!(
            "{} copies skipped by the relays, not covered",
            thousands(skipped)
        );
        let (doc, md, passed) = rendered(&[step(0)]);
        let measure = json!({ "row": "0", "step": 10, "name": "skipped", "value": skipped });
        assert!(
            doc["measures"].as_array().unwrap().contains(&measure),
            "{doc}"
        );
        let column = |line: &str| line.split_whitespace().nth(9).map(str::to_owned);
        let head = md.lines().find(|l| l.starts_with("step ")).unwrap();
        let row = md.lines().find(|l| l.starts_with("10 x ")).unwrap();
        assert_eq!(column(head).as_deref(), Some("skipped"));
        assert_eq!(column(row), Some(thousands(skipped)));
        let row0 = md.lines().find(|l| l.starts_with("0 ")).unwrap();
        assert!(
            row0.contains("PASS") && row0.ends_with(&not_covered),
            "{row0}"
        );
        assert_eq!(passed, 1);

        let (_, md, passed) = rendered(&[step(1)]);
        let row0 = md.lines().find(|l| l.starts_with("0 ")).unwrap();
        assert!(
            row0.contains("FAIL") && row0.ends_with(&not_covered),
            "{row0}"
        );
        assert_eq!(passed, 0);
    }

    /// Measured on the export of a full run with DuckDB (the newest 23,479,167 events of the first 10 files of the
    /// test corpus; 22,514,675 of them are on one of the 2,000 relays, with 376,763,866 copies): the copies per
    /// event fed, the bytes of a frame on average by copy (970 B of event JSON, and the envelope), and the share
    /// of the fed events that the first relay holds (3,676,198 copies).
    const EXPORT_COPIES_PER_EVENT: f64 = 16.73;
    const EXPORT_FRAME_BYTES: usize = 1000;
    const EXPORT_TOP_RELAY_SHARE: f64 = 0.1633;
    /// The live pause limit (docs/spec/collect.md#live): collect ends a live session that it did not read for longer.
    const PAUSE_LIMIT_S: f64 = 10.0;
    /// The top step of the load test (docs/spec/flow.md#load-test).
    const TOP_STEP: f64 = 100.0;

    // Property: no load test relay skips a copy before the live pause limit of collect, at the top step. When
    // collect reads no socket at all for the limit, the copies of all 2,000 relays fit in `LIVE_BUDGET`; and one
    // connection alone, that of the first relay of the export, holds its copies of the limit with none skipped, and
    // sends each one once the client reads. With a bound of 1,024 copies a connection, this relay skipped after
    // 0.5 s. Source of truth: the rates measured on the corpus export (above) and the pause limit of the spec, and
    // the messages the client reads with tungstenite.
    #[test]
    fn no_relay_skips_within_the_pause_limit_at_100x() {
        let events = PAUSE_LIMIT_S * TOP_STEP * LIVE_EVENTS_PER_S;
        let all =
            events * EXPORT_COPIES_PER_EVENT * float(u64::try_from(EXPORT_FRAME_BYTES).unwrap());
        assert!(
            all < float(u64::try_from(LIVE_BUDGET).unwrap()),
            "{all} B of all relays"
        );

        let fed = whole((events * EXPORT_TOP_RELAY_SHARE).ceil());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let log = temp_log("pause");
        let net = rt
            .block_on(Relays::spawn(1, &log, None, LIVE_BUDGET))
            .unwrap();
        let mut ws = subscribed(&net, 0);
        let mut base = crate::fixtures::synthetic(1).remove(0);
        base.content = "c".repeat(EXPORT_FRAME_BYTES);
        // The client stalls: it reads nothing for the copies of the pause limit.
        for n in 0..fed {
            net.feed(0, &copy(&base, n));
        }
        assert_eq!(net.skipped(), 0);
        assert!(net.budget.unsent() <= LIVE_BUDGET);

        end(&net, 0);
        let got = read_to_end(&mut ws);
        let ids: Vec<String> = (0..fed).map(|n| hex(&copy(&base, n).id.0)).collect();
        assert_eq!(got, ids, "every copy, in the order fed");
        assert_eq!(net.budget.unsent(), 0);
        assert_eq!(served(&log).len(), ids.len());
    }

    // Property: while several threads feed the relays, clients read and the budget is full, every fed copy is
    // either skipped and counted, or sent once with one served-log line; the unsent bytes never pass the budget; and
    // when they are back at 0 no line is still to come. So the count of row 0 after `drain`, and each count again,
    // reads one fixed set of served copies beside one fixed count of skipped ones. Source of truth: the copies fed,
    // counted per relay, and the ids that each client reads with tungstenite.
    #[test]
    fn concurrent_feeds_and_reads_leave_each_copy_skipped_or_served_once() {
        const RELAYS: usize = 4;
        const FEEDERS: u64 = 4;
        const EACH: u64 = 5_000;
        const BUDGET: usize = 256 << 10;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let log = temp_log("race");
        let net = rt
            .block_on(Relays::spawn(RELAYS, &log, None, BUDGET))
            .unwrap();
        let mut clients: Vec<Client> = (0..RELAYS).map(|r| subscribed(&net, r)).collect();
        let mut base = crate::fixtures::synthetic(1).remove(0);
        base.content = "c".repeat(1000);

        // No client reads yet: relay 0 fills the budget, and skips.
        let mut filled = 0;
        while net.skipped() == 0 {
            net.feed(0, &copy(&base, u64::MAX - filled));
            filled += 1;
        }
        // Now every client reads, and gives bytes back, while the feeders take them.
        let over = AtomicU64::new(0);
        let got: Vec<Vec<String>> = std::thread::scope(|scope| {
            let readers: Vec<_> = clients
                .iter_mut()
                .map(|ws| scope.spawn(move || read_to_end(ws)))
                .collect();
            let feeders: Vec<_> = (0..FEEDERS)
                .map(|f| {
                    let (net, base, over) = (&net, &base, &over);
                    scope.spawn(move || {
                        for n in 0..EACH {
                            for r in 0..RELAYS {
                                net.feed(r, &copy(base, f * EACH + n));
                                if net.budget.unsent() > BUDGET {
                                    over.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                    })
                })
                .collect();
            for f in feeders {
                f.join().unwrap();
            }
            for r in 0..RELAYS {
                end(&net, r);
            }
            readers.into_iter().map(|r| r.join().unwrap()).collect()
        });
        assert_eq!(
            over.load(Ordering::Relaxed),
            0,
            "the unsent bytes passed the budget"
        );
        assert_eq!(net.budget.unsent(), 0);

        let fed = filled + FEEDERS * EACH * u64::try_from(RELAYS).unwrap();
        let sent: usize = got.iter().map(Vec::len).sum();
        assert_eq!(u64::try_from(sent).unwrap() + net.skipped(), fed);
        let mut lines = served(&log);
        lines.sort();
        let mut pairs: Vec<(String, String)> = Vec::new();
        for (r, ids) in got.iter().enumerate() {
            let once: BTreeSet<&String> = ids.iter().collect();
            assert_eq!(once.len(), ids.len(), "relay {r} sent a copy twice");
            pairs.extend(ids.iter().map(|id| (net.served_url(r), id.clone())));
        }
        pairs.sort();
        assert_eq!(lines, pairs, "one served-log line per copy sent");
    }

    // Property: the budget is one over the servers of a run: with its bytes held by two connections of two servers,
    // a copy for any relay is skipped. Source of truth: the frames fed here, of one size, to two relays that write
    // 64 bytes a second (`Hostile::Slow`), so each holds its frame for the whole test.
    #[test]
    fn one_budget_holds_the_copies_of_every_server() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let log = temp_log("shared");
        let mut base = crate::fixtures::synthetic(1).remove(0);
        base.content = "c".repeat(60_000);
        let frame = crate::wire::text_frame(&crate::wire::event_msg("l", &base)).len();
        // Relay 0 is on the first server and relay RELAYS_PER_ADDRESS on the second one.
        let other = RELAYS_PER_ADDRESS;
        let net = rt
            .block_on(Relays::spawn(other + 1, &log, None, 2 * frame))
            .unwrap();
        let slow = Some(crate::Hostile::Slow { bytes_per_s: 64 });
        let _clients: Vec<Client> = [0, other]
            .into_iter()
            .map(|relay| {
                let (server, r) = net.at(relay);
                server.set_hostile(r, slow.clone()).unwrap();
                subscribed(&net, relay)
            })
            .collect();

        net.feed(0, &copy(&base, 0));
        assert_eq!(net.budget.unsent(), frame);
        net.feed(other, &copy(&base, 1));
        assert_eq!(net.budget.unsent(), 2 * frame);
        assert_eq!(net.skipped(), 0);
        for (n, relay) in [0, other].into_iter().enumerate() {
            net.feed(relay, &copy(&base, 2));
            assert_eq!(net.skipped(), u64::try_from(n).unwrap() + 1);
        }
        assert_eq!(net.budget.unsent(), 2 * frame);
        let _ = std::fs::remove_file(&log);
    }

    /// The relay has ended every connection of `relay`, within 60 s.
    fn gone(net: &Relays, relay: usize) -> bool {
        let (server, r) = net.at(relay);
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !crate::lock(&server.shared.relays[r]).conns.is_empty() {
            if std::time::Instant::now() > deadline {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    // Property: a relay that holds what it is fed (the flood relay of row 7) sends each copy live as the others do,
    // and answers a `REQ` for the past with every copy fed to it, also one fed while no client read it (a gap of the
    // live session), each with a served-log line; a relay that does not hold answers the same `REQ` with nothing.
    // Source of truth: the copies fed here, and the messages that the clients read with tungstenite.
    #[test]
    fn a_held_relay_answers_a_recovery_with_what_it_was_fed() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let log = temp_log("held");
        let mut net = rt
            .block_on(Relays::spawn(2, &log, None, LIVE_BUDGET))
            .unwrap();
        net.hold(0);
        let key = &crate::fixtures::keys()[0];
        let base = crate::fixtures::signed(key, 1_700_000_000, Kind(1), Vec::new(), "c".into());
        let (live, gap) = (copy(&base, 1), copy(&base, 2));
        let mut ws = subscribed(&net, 0);
        for relay in [0, 1] {
            net.feed(relay, &live);
        }
        end(&net, 0);
        assert_eq!(read_to_end(&mut ws), [hex(&live.id.0)]);
        drop(ws);
        assert!(gone(&net, 0), "the live connection did not end");
        for relay in [0, 1] {
            net.feed(relay, &gap);
        }
        let asked = |relay: usize| -> Vec<String> {
            let (server, r) = net.at(relay);
            let tcp = TcpStream::connect(server.addr(r)).unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(120)))
                .unwrap();
            let (mut ws, _) = tungstenite::client::client(server.url(r), tcp).unwrap();
            let since = base.created_at - 120;
            ws.send(Message::text(
                json!(["REQ", "r", {"since": since}]).to_string(),
            ))
            .unwrap();
            let mut ids = Vec::new();
            loop {
                let msg = text(&mut ws);
                if msg == json!(["EOSE", "r"]) {
                    ids.sort();
                    return ids;
                }
                assert_eq!(msg[0], "EVENT");
                ids.push(msg[2]["id"].as_str().unwrap().to_owned());
            }
        };
        let mut both = vec![hex(&live.id.0), hex(&gap.id.0)];
        both.sort();
        assert_eq!(asked(0), both);
        assert!(asked(1).is_empty());
        let url = net.served_url(0);
        let lines = served(&log);
        assert!(lines.iter().all(|(u, _)| *u == url), "{lines:?}");
        assert_eq!(lines.len(), 3, "one live copy and two answered: {lines:?}");
    }

    // Property: a connection that ends gives the bytes of its unsent copies back, so the budget does not shrink over
    // a run and `drain` ends: after a client that never read is gone, the unsent bytes are 0, the relay ends its
    // connection, the skipped copy has no served-log line, and the next copy is sent, not skipped. Source of truth:
    // the copies fed here, the first one skipped, and the copy that a second client reads with tungstenite.
    #[test]
    fn a_connection_that_ends_gives_its_bytes_back() {
        const BUDGET: usize = 256 << 10;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let log = temp_log("close");
        let net = rt.block_on(Relays::spawn(1, &log, None, BUDGET)).unwrap();
        let unread = subscribed(&net, 0);
        let mut base = crate::fixtures::synthetic(1).remove(0);
        base.content = "c".repeat(1000);
        let mut fed = 0;
        while net.skipped() == 0 {
            net.feed(0, &copy(&base, fed));
            fed += 1;
        }
        drop(unread);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        assert!(rt.block_on(drain(&net, deadline)));
        assert_eq!(net.budget.unsent(), 0);
        // The socket can outlive its drop while a child process that another test starts holds a copy of its
        // descriptor (fork to exec). Until the relay ends the connection, the last copy would go to it too.
        assert!(gone(&net, 0), "the first connection did not end");

        let mut ws = subscribed(&net, 0);
        let last = copy(&base, fed);
        net.feed(0, &last);
        assert_eq!(net.skipped(), 1);
        end(&net, 0);
        assert_eq!(read_to_end(&mut ws), vec![hex(&last.id.0)]);
        let ids: Vec<String> = served(&log).into_iter().map(|(_, id)| id).collect();
        let lines = u64::try_from(ids.len()).unwrap();
        assert!(
            lines <= fed,
            "{lines} lines for {fed} copies fed, 1 of them skipped"
        );
        let skipped = hex(&copy(&base, fed - 1).id.0);
        assert!(!ids.contains(&skipped), "the skipped copy has a line");
    }

    // Property: the report of a run holds no byte of an event, also of a restricted kind (4 and 1059) and also of a
    // copy that a relay skipped: only counts. Source of truth: the ids, keys, signatures, tags and contents of the
    // events fed here, searched in report.json and report.md.
    #[test]
    fn the_report_holds_no_byte_of_a_fed_or_skipped_event() {
        const BUDGET: usize = 64 << 10;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let log = temp_log("restricted");
        let net = rt.block_on(Relays::spawn(1, &log, None, BUDGET)).unwrap();
        let mut ws = subscribed(&net, 0);
        let key = &crate::fixtures::keys()[0];
        let party = vec![vec!["p".to_owned(), "7e".repeat(32)]];
        let bases = [Kind(4), Kind(1059)].map(|kind| {
            let content = format!("words for one reader, kind {}", kind.0);
            crate::fixtures::signed(key, 1_700_000_000, kind, party.clone(), content)
        });
        let mut fed = Vec::new();
        while net.skipped() < 2 {
            let n = u64::try_from(fed.len()).unwrap();
            fed.push(copy(&bases[fed.len() % 2], n));
            net.feed(0, &fed[fed.len() - 1]);
        }
        let skipped = net.skipped();
        end(&net, 0);
        let sent = read_to_end(&mut ws).len();
        assert_eq!(
            u64::try_from(sent).unwrap() + skipped,
            u64::try_from(fed.len()).unwrap()
        );
        std::fs::remove_file(&log).unwrap();

        let step = Step {
            x: 1,
            skipped,
            fed: feed::Fed {
                events: u64::try_from(fed.len()).unwrap(),
                copies: u64::try_from(fed.len()).unwrap(),
                ..feed::Fed::default()
            },
            seconds: 1.0,
            served_per_s: float(u64::try_from(sent).unwrap()),
            ..Step::default()
        };
        let (doc, md, _) = rendered(&[step]);
        let report = format!("{doc}\n{md}");
        assert!(report.contains("skipped"));
        for e in &fed {
            let bytes = [
                hex(&e.id.0),
                hex(&e.pubkey.0),
                hex(&e.sig),
                e.content.clone(),
                e.tags[0][1].clone(),
            ];
            for b in bytes {
                assert!(
                    !report.contains(&b),
                    "the report holds a byte of a fed event"
                );
            }
        }
    }

    /// A folder with `events/a.parquet` of the corpus columns: per row the last hex digit of its id, its
    /// `created_at` and its relays. DuckDB writes it; `None` when DuckDB is missing on hosted CI, which has none.
    fn corpus(name: &str, rows: &[(u8, i64, &[&str])]) -> Option<PathBuf> {
        if Command::new("duckdb").arg("--version").output().is_err() {
            assert!(std::env::var_os("CI").is_some(), "duckdb is missing");
            eprintln!("duckdb is missing on hosted CI: the export is not tested here");
            return None;
        }
        let dir = std::env::temp_dir().join(format!(
            "loadtest-{name}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(dir.join("events")).unwrap();
        let values: Vec<String> = rows
            .iter()
            .map(|(id, at, relays)| {
                let seen: Vec<String> = relays
                    .iter()
                    .map(|r| format!("{{'relay': '{r}', 'seen_at': 1}}"))
                    .collect();
                format!(
                    "({id}, {at}, [{}]::STRUCT(relay VARCHAR, seen_at BIGINT)[])",
                    seen.join(", ")
                )
            })
            .collect();
        let sql = format!(
            "COPY (SELECT unhex(repeat('0', 63) || id::VARCHAR) AS id, unhex(repeat('7e', 32)) AS pubkey,
  ts::BIGINT AS created_at, 1 AS kind, '[[\"t\", \"x\"]]' AS tags, 'c' AS content,
  unhex(repeat('5a', 64)) AS sig, seen AS seen_on FROM (VALUES {}) v(id, ts, seen))
TO '{}' (FORMAT parquet)",
            values.join(", "),
            dir.join("events/a.parquet").display()
        );
        let status = Command::new("duckdb")
            .arg("-c")
            .arg(&sql)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        Some(dir)
    }

    /// The lines of an export as `(relay indexes, last hex digit of the id)`, sorted: DuckDB keeps no order.
    fn exported(dir: &Path, needed: u64, relays: usize) -> Vec<(String, char)> {
        let work = dir.join(format!("work-{needed}-{relays}"));
        std::fs::create_dir_all(&work).unwrap();
        let (file, line) = export(dir, &work, needed, relays).unwrap();
        assert!(line.contains("1 of 1 files"), "{line}");
        let text = std::fs::read_to_string(file).unwrap();
        let mut got: Vec<(String, char)> = text
            .lines()
            .map(|l| {
                let (rs, event) = l.split_once('\t').unwrap();
                let event: Value = serde_json::from_str(event).unwrap();
                let id = event["id"].as_str().unwrap();
                assert_eq!(id.len(), 64);
                assert_eq!(event["tags"], json!([["t", "x"]]));
                (rs.to_owned(), id.chars().last().unwrap())
            })
            .collect();
        got.sort();
        got
    }

    // Property: the export holds the newest `needed` events, the events that tie with the oldest of them, and no
    // other; each with its relays among the `relays` relays with the most sightings on those events, ranked by count
    // and then by name, and no event with none. The cutoff falls inside a day, at a tie, at the last second of the day
    // before, and past every event (a `created_at` below 0 included). Source of truth: the six events below, counted
    // by hand.
    #[test]
    fn the_export_holds_the_newest_events_with_their_top_relays() {
        const DAY: i64 = 86_400;
        let rows: [(u8, i64, &[&str]); 6] = [
            (1, 3 * DAY + 10, &["wss://a/", "wss://b/"]),
            (2, 3 * DAY + 5, &["wss://b/"]),
            (3, 3 * DAY + 5, &["wss://c/"]),
            (4, 2 * DAY + DAY - 1, &["wss://a/"]),
            (5, DAY, &["wss://d/"]),
            (6, -5, &["wss://a/"]),
        ];
        let Some(dir) = corpus("export", &rows) else {
            return;
        };
        let pair = |rs: &str, id: char| (rs.to_owned(), id);
        // Events 1 to 3: b has 2 sightings (0), then a and c 1 each (a by name: 1); event 3 has no top relay.
        let newest = vec![pair("0", '2'), pair("0,1", '1')];
        assert_eq!(
            exported(&dir, 2, 2),
            newest,
            "a tie at the cutoff adds event 3, which has no top relay"
        );
        assert_eq!(exported(&dir, 3, 2), newest);
        // Events 1 to 4: a and b 2 each (a first by name), c 1.
        assert_eq!(
            exported(&dir, 4, 2),
            vec![pair("0", '4'), pair("0,1", '1'), pair("1", '2')]
        );
        // Every event: a 3 (events 1, 4, 6), b 2, c and d 1.
        let every = vec![
            pair("0", '4'),
            pair("0", '6'),
            pair("0,1", '1'),
            pair("1", '2'),
        ];
        assert_eq!(exported(&dir, 100, 2), every);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Property: an export that fails inside its COPY is an error and leaves no `corpus.tsv`, so no part of it is read
    // as the whole. Source of truth: a second corpus file whose tags are not JSON, which `json` refuses in the COPY.
    #[test]
    fn a_failed_export_leaves_no_corpus_file() {
        let Some(dir) = corpus("export-failed", &[(1, 10, &["wss://a/"])]) else {
            return;
        };
        let (a, b) = (dir.join("events/a.parquet"), dir.join("events/b.parquet"));
        let sql = format!(
            "COPY (SELECT * REPLACE ('[\"t\"' AS tags) FROM '{}') TO '{}' (FORMAT parquet)",
            a.display(),
            b.display()
        );
        let status = Command::new("duckdb")
            .arg("-c")
            .arg(&sql)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let err = export(&dir, &work, 100_000_000, 2).unwrap_err();
        assert!(err.to_string().contains("duckdb export"), "{err}");
        assert!(!work.join("corpus.tsv").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
