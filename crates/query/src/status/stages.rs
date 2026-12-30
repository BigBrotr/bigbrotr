//! `stages.collect` of the `governor` row: the part that collect gives the governor at its own 10 s tick, and the
//! bottleneck rule that reads it (docs/spec/flow.md#status). `status` owns this shape; collect fills it (#1416).

use bigbrotr_core::doc::{CollectRelays, HistoryWaits, Ingest, PresentLeft, every_key_required};
use bigbrotr_core::path::Opens;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};

/// The schema of a part that this version writes: every key required, and no word on the keys that a later version
/// adds, though the reader of the row refuses an unknown one.
fn part_schema(schema: &mut Schema) {
    every_key_required(schema);
    schema.remove("additionalProperties");
}

/// What collect does now, as of its tick `at_ms`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collect {
    /// The time of collect's tick, Unix ms: the heartbeat of collect. A job's governor tick never renews it.
    pub at_ms: i64,
    /// The start of this collect, Unix ms.
    pub since_ms: i64,
    /// Its operator stopped it: written after the last tick (`governor::stop_collect`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// The start after such a stop, Unix ms, until the first tick of that run (`governor::start_collect`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    /// The hash of what it runs (`bigbrotr_store::applied`, which reads it).
    #[serde(default)]
    pub config_loaded: String,
    /// The sample of the seen-on-no-other shares; `None` in a part that does not say it.
    #[serde(default)]
    pub no_other: Option<NoOther>,
    /// The offset of the clock of the host that keeps collect from answering an AUTH, seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_clock_off_s: Option<i64>,
    /// The counts of its dials, which the census reads (docs/spec/collect.md#learned-pace).
    #[serde(default)]
    pub opens: Opens,
    pub relays: CollectRelays,
    pub ingest: Ingest,
    pub lag: Lag,
    /// The cgroup reading and limit of collect.
    pub memory: Memory,
    pub history: History,
    pub sizes: Sizes,
    pub stages: Stages,
}

// docs/spec/flow.md#permits.
/// The connections that collect may have now, and the memory that they leave: they follow the relays that it has found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = part_schema)]
pub struct Sizes {
    /// The most relays with a live connection.
    pub live_connections: u32,
    /// The most connections for history.
    pub history_connections: u32,
    /// The memory for live messages, in bytes.
    pub live_pool_bytes: u64,
    /// The most rows that wait in memory for an old month, in bytes.
    pub cold_quota_bytes: u64,
    /// The part of them that one relay may hold in each lane, live and history.
    pub cold_per_relay_bytes: u64,
}

/// The sample that gives each relay its seen-on-no-other share (docs/spec/flow.md#seen-on-no-other). With neither
/// enough ids nor 24 h, a share of NULL is "not known yet"; with 24 h it is "no relay has a share".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoOther {
    /// Since when it counts, Unix ms: it is new at each start of collect and after each pause.
    pub since_ms: i64,
    /// It holds enough ids of the last 24 h for a share.
    pub enough: bool,
}

/// The lags that collect measures, each a p95 of the last minute but as said here, in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lag {
    pub admit_s: f64,
    /// The slower of the locator steps of an epoch (`Ack.locators_ms`).
    pub derived_s: f64,
    // docs/spec/api.md#res-status.
    /// From receipt to acknowledged write; the age of the oldest live copy with no acknowledged write when that is
    /// larger.
    pub live_p95_s: f64,
}

/// The lags with a sample: collect writes 0 for a minute with none, and 0 of no event is no good lag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measured {
    pub admit_s: Option<f64>,
    pub derived_s: Option<f64>,
    pub live_p95_s: Option<f64>,
}

/// The memory of collect: a part of collect always holds its reading, so no value here is null.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Memory {
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

/// The history line: `since` as the file writes it, and how much of it is asked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    /// `all`, `none` or a day `YYYY-MM-DD`.
    pub since: String,
    /// The months of `created_at` that history asks its relays, each relay counting its own, and those of them with
    /// nothing left to ask.
    pub months: u32,
    pub months_done: u32,
    /// The memory of collect is short: no session of history starts until it is below 3/4 of its limit.
    #[serde(default)]
    pub memory_hold: bool,
    /// What it received since the first start; `None` before the read of the sessions.
    pub received: Option<Received>,
    /// The bytes that all but live received in a second, in the last hour.
    #[serde(default)]
    pub bytes_per_s_1h: f64,
    /// `HistoryLeft::reached`.
    pub reached: Option<String>,
    #[serde(default)]
    pub waits: HistoryWaits,
    /// `None` while no pace is known.
    pub ends: Option<Ends>,
    /// `HistoryLeft::present`.
    pub present: Option<PresentLeft>,
}

/// The sums of the closed history sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Received {
    pub events: u64,
    pub bytes: u64,
}

/// When history ends at the pace of the last 24 h, in days (docs/spec/flow.md#history-days).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ends {
    /// The host that takes longest at its own pace; `None` while no host has one.
    pub slowest: Option<HostEnd>,
    /// All that is left at the pace of all.
    pub all_days: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostEnd {
    pub host: String,
    pub days: f64,
}

/// The rows of `status collect` that collect measures, with each value of the bottleneck rule. The rows of the
/// chain, the engine and `wanted` come from the governor row and the `batch` rows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = part_schema)]
pub struct Stages {
    pub sockets: Sockets,
    /// The hosts and their limits.
    pub hosts: Hosts,
    /// The memory that is in use.
    pub permits: Permits,
    /// The check of the events that came.
    pub admission: Admission,
    /// The search for events that the record holds already.
    pub dedupe: Dedupe,
    /// The write of the record.
    pub writer: Writer,
    /// The ids whose body is missing.
    pub wanted: Wanted,
    /// The write of the lookup tables.
    pub derived: Derived,
}

/// The connections to relays, and what they receive.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = part_schema)]
pub struct Sockets {
    /// The connections with a live subscription.
    pub live: u32,
    /// The bytes that live subscriptions receive in a second.
    pub live_bytes_per_s: f64,
    /// Read pauses of the last 10 min, seconds.
    pub read_pause_s: f64,
    /// Relays with no live socket: the live budget, the per-address cap or the traffic limit.
    pub out_of_live: u32,
    /// The connections for history that are open or on their way.
    pub history: u32,
    /// The history requests that are open.
    pub history_requests: u32,
    /// The bytes that history receives in a second.
    pub history_bytes_per_s: f64,
    /// The bytes of every method but live received in the 60 s before the tick (`bb_net_received_bytes_total`):
    /// step 1 of the rule.
    pub history_bytes_60s: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = part_schema)]
pub struct Hosts {
    /// The hosts that are paused after a refusal.
    pub paused: u32,
    /// Hosts with a refusal in the last 24 h, or a pause that runs, of `hosts`.
    pub refusing_24h: u32,
    /// The hosts of the relays that collect reads.
    pub hosts: u32,
    /// Hosts that hold a due history request at the tick: assigned, kept only by a host pause, the request ceiling
    /// or the connection budget of the host. The rule counts the relays that wait, in `HistoryWaits`.
    pub holding: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = part_schema)]
pub struct Permits {
    /// Bytes of the live pool in use.
    pub live_bytes: u64,
    /// History credit in flight, bytes.
    pub history_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = part_schema)]
pub struct Admission {
    /// The bytes that wait.
    pub queue_bytes: u64,
    /// The age of the oldest event that waits, in milliseconds.
    pub oldest_ms: u64,
    /// The copies received in a second.
    pub received_per_s: f64,
    /// The share of copies that were new events.
    pub new_share: f64,
    /// The time the verify threads worked since the tick before, over that time of every thread; null when it was not
    /// measured.
    pub verify_busy_share: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = part_schema)]
pub struct Dedupe {
    /// Copies that wait for the known read, of `DEDUPE_WAITING`.
    pub waiting: u32,
    /// The age of the oldest id that waits, in milliseconds.
    pub oldest_ms: u64,
    /// The ids that the map holds; null, or no key, before the first read of the map.
    #[serde(default)]
    pub entries: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = part_schema)]
pub struct Writer {
    /// The age of the oldest row that waits, in milliseconds.
    pub oldest_ms: u64,
    /// The total of the cold buffers, bytes.
    pub cold_bytes: u64,
    /// Those of history are at their quota: it gets no new permit.
    pub cold_holds: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = part_schema)]
pub struct Wanted {
    /// The age of the oldest id that waits, in milliseconds.
    pub oldest_ms: u64,
    /// The bodies that are asked for in a second.
    pub fetch_per_s: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = part_schema)]
pub struct Derived {
    /// The locator tables with an epoch in flight (`id_index`, `tags`).
    pub tables: Vec<String>,
    /// The age of the oldest epoch that waits, in milliseconds.
    pub oldest_ms: u64,
}

impl Collect {
    /// The lags of the last minute. The write of an event takes longer than 0; its admission can take less than the
    /// millisecond that a lag counts, so while events come 0 is one.
    pub fn measured(&self) -> Measured {
        let come = self.ingest.received_per_s > 0.0;
        let of = |lag: f64| (lag > 0.0 || come).then_some(lag);
        Measured {
            admit_s: of(self.lag.admit_s),
            derived_s: of(self.lag.derived_s),
            live_p95_s: Some(self.lag.live_p95_s).filter(|lag| *lag > 0.0),
        }
    }

    /// Puts each value that no collect can give at the nearest one that it can, and names it: a crashed or foreign
    /// writer left the row. The rest of the row still says what a person needs in a bad moment. Empty for a whole part.
    pub fn mend(&mut self) -> Vec<String> {
        let mut wrong = Vec::new();
        if self.since_ms > self.at_ms {
            wrong.push(format!(
                "since_ms {} is after at_ms {}",
                self.since_ms, self.at_ms
            ));
            self.since_ms = self.at_ms;
        }
        let r = &mut self.relays;
        if r.history_done > r.history {
            wrong.push(format!(
                "relays.history_done {} is above relays.history {}",
                r.history_done, r.history
            ));
            r.history_done = r.history;
        }
        let left = r.history - r.history_done;
        if r.history_begun > left {
            wrong.push(format!(
                "relays.history_begun {} is above the {left} relays with history left",
                r.history_begun
            ));
            r.history_begun = left;
        }
        let (ingest, lag, stages) = (&mut self.ingest, &mut self.lag, &mut self.stages);
        let shares = [
            (
                "ingest.dedupe_hit_share",
                Some(&mut ingest.dedupe_hit_share),
            ),
            (
                "ingest.repeated_bodies_share",
                Some(&mut ingest.repeated_bodies_share),
            ),
            (
                "stages.admission.new_share",
                Some(&mut stages.admission.new_share),
            ),
            (
                "stages.admission.verify_busy_share",
                stages.admission.verify_busy_share.as_mut(),
            ),
        ];
        for (key, v) in shares {
            let Some(v) = v.filter(|v| !(0.0..=1.0).contains(*v)) else {
                continue;
            };
            wrong.push(format!("{key} {v} is not a share from 0 to 1"));
            *v = if *v > 1.0 { 1.0 } else { 0.0 };
        }
        let rates = [
            ("ingest.events_per_s", &mut ingest.events_per_s),
            ("ingest.received_per_s", &mut ingest.received_per_s),
            ("lag.admit_s", &mut lag.admit_s),
            ("lag.derived_s", &mut lag.derived_s),
            ("lag.live_p95_s", &mut lag.live_p95_s),
            (
                "stages.sockets.live_bytes_per_s",
                &mut stages.sockets.live_bytes_per_s,
            ),
            (
                "stages.sockets.read_pause_s",
                &mut stages.sockets.read_pause_s,
            ),
            (
                "stages.sockets.history_bytes_per_s",
                &mut stages.sockets.history_bytes_per_s,
            ),
            (
                "stages.admission.received_per_s",
                &mut stages.admission.received_per_s,
            ),
            ("stages.wanted.fetch_per_s", &mut stages.wanted.fetch_per_s),
        ];
        for (key, v) in rates {
            // JSON holds no infinity and no NaN.
            if *v < 0.0 {
                wrong.push(format!("{key} {v} is below 0"));
                *v = 0.0;
            }
        }
        wrong
    }
}

/// At most this many ids wait for the known read (docs/spec/flow.md#path).
pub const DEDUPE_WAITING: u64 = 50_000;
/// The governor's thresholds of docs/spec/flow.md#governor: P halves above 300 and stops above 600, M halves above
/// 0.9 from 150 parts (`merges_behind`), L above 0.5; calm below 150 parts and 0.25 of the epoch.
pub const PARTS_HOT: f64 = 300.0;
pub const PARTS_STOP: f64 = 600.0;
pub const PARTS_CALM: f64 = 150.0;
pub const MERGES_HOT: f64 = 0.9;
pub const CHAIN_HOT: f64 = 0.5;
pub const CHAIN_CALM: f64 = 0.25;
pub use bigbrotr_store::governor::{Cut, LIVE_LAG_S};

/// The answer of the rule: a name of the `STAGE` column of `status collect` (`derived` is in the column but never
/// an answer: it is past the writer), or one of the two answers that are no stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Sockets,
    Hosts,
    Permits,
    Admission,
    Dedupe,
    Writer,
    Chain,
    Engine,
    Wanted,
    /// History at `bandwidth` with no history work left.
    Bandwidth,
    /// No history work left and no stage at its limit.
    None,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Sockets => "sockets",
            Stage::Hosts => "hosts",
            Stage::Permits => "permits",
            Stage::Admission => "admission",
            Stage::Dedupe => "dedupe",
            Stage::Writer => "writer",
            Stage::Chain => "chain",
            Stage::Engine => "engine",
            Stage::Wanted => "wanted",
            Stage::Bandwidth => "bandwidth",
            Stage::None => "none",
        }
    }
}

/// Why a new event is stored late: what the stage of the bottleneck rule waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Late {
    Database,
    Processor,
    Memory,
}

impl Late {
    /// By the word of the document; `None` when no stage that a live copy goes through is at its limit.
    pub fn of(bottleneck: &str) -> Option<Late> {
        let is = |stage: Stage| stage.as_str() == bottleneck;
        if is(Stage::Engine) || is(Stage::Chain) {
            Some(Late::Database)
        } else if is(Stage::Admission) {
            Some(Late::Processor)
        } else if is(Stage::Permits) {
            Some(Late::Memory)
        } else {
            None
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            // A slow disk, and a write that the database refuses or does not answer.
            Late::Database => "the writes of the database take too long",
            Late::Processor => "the processor cannot check the signatures faster",
            Late::Memory => "the memory for the events on their way is full",
        }
    }
}

/// What holds history (docs/spec/flow.md#history-limit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Disk,
    Transfer,
    Memory,
    /// The engine takes the writes no faster, or answers the reads of history no faster.
    Database,
    Processor,
    /// The credit of history rises again, and no signal of the governor is hot.
    Credit,
    Bandwidth,
    Sockets,
    HostPace,
    HourlyConnections,
    RelayWait,
    /// The Tor proxy of this installation is down, or its clock is off (docs/spec/collect.md#own-fault).
    OwnFault,
    /// The relays are asked now and answer no faster.
    Answers,
}

/// What all relays share, in the words of a person: one that ends gives its part to the others
/// (docs/spec/flow.md#history-days).
const SHARED: [(Limit, &str); 8] = [
    (Limit::Disk, "the disk"),
    (Limit::Transfer, "transfer_per_month"),
    (Limit::Memory, "memory"),
    (Limit::Database, "the database"),
    (Limit::Processor, "the processor"),
    (Limit::Credit, "the speed of history"),
    (Limit::Bandwidth, "bandwidth"),
    (Limit::Sockets, "the number of its places"),
];

/// The words of `end`, `HistoryLeft::end`, when it is such a limit; `None` for a host. Under a limit the days are the least
/// that history takes.
pub fn shared_limit(end: &str) -> Option<&'static str> {
    let limit = SHARED.iter().find(|(l, _)| l.as_str() == end);
    limit.map(|(_, words)| *words)
}

impl Limit {
    pub fn as_str(self) -> &'static str {
        match self {
            Limit::Disk => "disk",
            Limit::Transfer => "transfer",
            Limit::Memory => "memory",
            Limit::Database => "database",
            Limit::Processor => "processor",
            Limit::Credit => "credit",
            Limit::Bandwidth => "bandwidth",
            Limit::Sockets => "sockets",
            Limit::HostPace => "host_pace",
            Limit::HourlyConnections => "hourly_connections",
            Limit::RelayWait => "relay_wait",
            Limit::OwnFault => "own_fault",
            Limit::Answers => "answers",
        }
    }

    pub fn is_shared(self) -> bool {
        SHARED.iter().any(|(l, _)| *l == self)
    }

    /// What most of the relays of `waits` wait for. Of two that hold as many, the one that a person can change less.
    pub fn of_most(waits: &HistoryWaits) -> Limit {
        let counts = [
            (Limit::Answers, waits.asked),
            (Limit::HostPace, waits.host_pace),
            (Limit::HourlyConnections, waits.hourly_connections),
            (Limit::RelayWait, waits.relay_wait),
            (Limit::Memory, waits.memory),
            (Limit::Sockets, waits.sockets),
            (Limit::Credit, waits.credit),
            (Limit::OwnFault, waits.own_fault),
        ];
        let most = counts.into_iter().rev().max_by_key(|(_, relays)| *relays);
        most.map_or(Limit::Answers, |(limit, _)| limit)
    }
}

/// Every value that the bottleneck rule reads, from the governor row, `stages.collect` and the limits of the file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inputs {
    /// `relays.history_done < relays.history` or `governor.wanted > 0`, on the fields of the document.
    pub work_left: bool,
    pub history_bytes_60s: u64,
    /// Bytes a second; `None` for `bandwidth = "0"`.
    pub bandwidth: Option<u64>,
    /// P and M; `None` when the governor could not read the engine.
    pub parts: Option<f64>,
    pub merges: Option<f64>,
    /// Delayed inserts in the last governor tick; `None` when the tick did not measure them.
    pub delayed: Option<u64>,
    /// L, of the chain of history.
    pub chain: Option<f64>,
    /// The time of the chain of live, seconds (`lag.chain_s`).
    pub live_chain_s: Option<f64>,
    /// A new event waits longer than the target (`lag.live_p95_s` above `LIVE_LAG_S`).
    pub live_late: bool,
    /// The cold quota holds history (docs/spec/flow.md#cold-quota).
    pub cold_holds: bool,
    pub waiting: u64,
    /// `None` when it was not measured: then the verify pool is not at its limit.
    pub verify_busy: Option<f64>,
    pub wanted: u64,
    /// `GovernorRow::wanted_max`.
    pub wanted_max: u64,
    pub live_bytes: u64,
    pub live_pool: u64,
    pub history_bytes: u64,
    /// The history credit of collect, bytes; `None` while its part is stale: the tick of a job writes credit 0 then
    /// (docs/spec/flow.md#governor).
    pub credit: Option<u64>,
    /// The most that the credit can be; below it the governor holds history back for the engine.
    pub credit_cap: u64,
    /// What lowered the credit last, while it is below its cap; `None` too for a row that does not say.
    pub credit_cut: Option<Cut>,
    /// What stops all of history: the disk, the traffic of the day or the memory of collect.
    pub stopped: Option<Limit>,
    pub waits: HistoryWaits,
}

/// `a` is at least 90% of `b`.
fn ninety(a: u64, b: u64) -> bool {
    u128::from(a) * 10 >= u128::from(b) * 9
}

/// The ids that wait for a body fill the memory that history has for them, `most` of them: no session takes more.
pub fn wanted_full(wanted: u64, most: u64) -> bool {
    most > 0 && ninety(wanted, most)
}

/// An input that was read and is past its threshold.
pub fn above(input: Option<f64>, limit: f64) -> bool {
    input.is_some_and(|v| v > limit)
}

/// The merges fall behind: their pool is full while parts pile up. A full pool alone is one that waits for the disk.
pub fn merges_behind(parts: Option<f64>, merges: Option<f64>) -> bool {
    above(merges, MERGES_HOT) && parts.is_some_and(|p| p >= PARTS_CALM)
}

/// Step 1 of the rule: the history bytes of the last minute are at `bandwidth`, bytes a second. With no limit they
/// never are.
pub fn at_bandwidth(history_bytes_60s: u64, bandwidth: Option<u64>) -> bool {
    bandwidth
        .filter(|b| *b > 0)
        .is_some_and(|b| ninety(history_bytes_60s, b.saturating_mul(60)))
}

impl Inputs {
    pub fn engine_hot(&self) -> bool {
        above(self.parts, PARTS_HOT)
            || merges_behind(self.parts, self.merges)
            || self.delayed.is_some_and(|d| d > 0)
    }

    /// The chain of live alone makes live late.
    fn live_chain_hot(&self) -> bool {
        above(self.live_chain_s, LIVE_LAG_S)
    }

    pub fn chain_hot(&self) -> bool {
        above(self.chain, CHAIN_HOT) || self.live_chain_hot()
    }

    /// The queue of the known read is at its bound.
    fn known_read_full(&self) -> bool {
        ninety(self.waiting, DEDUPE_WAITING)
    }

    fn verify_full(&self) -> bool {
        self.verify_busy.is_some_and(|busy| busy >= 0.9)
    }

    /// The requests of history take all of its credit, or it has none.
    fn history_pool_full(&self) -> bool {
        self.credit
            .is_some_and(|c| c == 0 || ninety(self.history_bytes, c))
    }

    /// One chain of live is in flight, and an event waits for it and then for its own: both take longer than the target.
    fn chain_makes_live_late(&self) -> bool {
        above(self.live_chain_s.map(|s| 2.0 * s), LIVE_LAG_S)
    }

    /// The governor cut the credit for the engine, and it is not back at its cap.
    fn slowed_by_the_engine(&self) -> bool {
        self.credit_cut == Some(Cut::Database) && self.credit.is_some_and(|c| c < self.credit_cap)
    }

    /// Step 1.
    fn bandwidth_full(&self) -> bool {
        // The bandwidth of history makes no live event late.
        !self.live_chain_hot() && at_bandwidth(self.history_bytes_60s, self.bandwidth)
    }

    /// Step 2: the stage at its limit furthest down the path. A live copy waits for nothing that history fills, so none
    /// of that is the reason of a late live (docs/spec/flow.md#live-first).
    fn at_limit(&self) -> Option<Stage> {
        let late = self.live_late;
        let live_pool_full = self.live_pool > 0 && ninety(self.live_bytes, self.live_pool);
        let checks = [
            (Stage::Engine, self.engine_hot()),
            (
                Stage::Chain,
                self.chain_hot() || late && self.chain_makes_live_late(),
            ),
            (Stage::Writer, !late && self.cold_holds),
            (Stage::Dedupe, !late && self.known_read_full()),
            (Stage::Admission, self.verify_full()),
            (
                Stage::Wanted,
                !late && wanted_full(self.wanted, self.wanted_max),
            ),
            // A cut lasts for hours in the dead band of the governor, so it is no reason before a stage that is at its
            // limit now, but for the live pool, which slow writes fill.
            (Stage::Chain, late && self.slowed_by_the_engine()),
            (
                Stage::Permits,
                live_pool_full || !late && self.history_pool_full(),
            ),
        ];
        checks.into_iter().find(|(_, hit)| *hit).map(|(s, _)| s)
    }

    /// The rule of docs/spec/flow.md#status, in its order.
    pub fn bottleneck(&self) -> Stage {
        if !self.live_late && self.bandwidth_full() {
            return if self.work_left {
                Stage::Sockets
            } else {
                Stage::Bandwidth
            };
        }
        if let Some(stage) = self.at_limit() {
            return stage;
        }
        if !self.work_left {
            return Stage::None;
        }
        match Limit::of_most(&self.waits) {
            Limit::HostPace | Limit::HourlyConnections => Stage::Hosts,
            _ => Stage::Sockets,
        }
    }

    /// What holds history, by the rule of docs/spec/flow.md#history-limit; `None` with nothing left.
    pub fn held_by(&self) -> Option<Limit> {
        if !self.work_left {
            return None;
        }
        let database =
            self.engine_hot() || self.chain_hot() || self.cold_holds || self.known_read_full();
        let of_all = [
            (Limit::Bandwidth, self.bandwidth_full()),
            (Limit::Database, database),
            (Limit::Processor, self.verify_full()),
            (
                if self.credit.is_some_and(|c| c < self.credit_cap) {
                    Limit::Credit
                } else {
                    Limit::Memory
                },
                self.history_pool_full(),
            ),
        ];
        let first = of_all.into_iter().find(|(_, full)| *full);
        let of_all = self.stopped.or(first.map(|(limit, _)| limit));
        Some(of_all.unwrap_or_else(|| Limit::of_most(&self.waits)))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const MB: u64 = 1_000_000;

    /// A calm collect with history work left: no stage at its limit, 10 MB/s of history against 60 MB/s.
    fn calm() -> Inputs {
        Inputs {
            work_left: true,
            history_bytes_60s: 600 * MB,
            bandwidth: Some(60 * MB),
            parts: Some(87.0),
            merges: Some(0.31),
            delayed: Some(0),
            chain: Some(0.16),
            live_chain_s: Some(0.31),
            live_late: false,
            cold_holds: false,
            waiting: 1_204,
            verify_busy: Some(0.2),
            wanted: 12_408,
            wanted_max: 1_142_086,
            live_bytes: 4 * MB,
            live_pool: 152 * MB,
            history_bytes: 100 * MB,
            credit: Some(640 * MB),
            credit_cap: 640 * MB,
            credit_cut: None,
            stopped: None,
            waits: HistoryWaits {
                asked: 214,
                ..HistoryWaits::default()
            },
        }
    }

    // Property: each answer of the rule of flow.md#status comes from the case that the spec names for it, in the
    // order of the rule. Source of truth: the four steps of docs/spec/flow.md#status, "The bottleneck", and the
    // thresholds of #governor, written as cases here, not read from the code.
    #[test]
    fn bottleneck_rule() {
        let at_95 = 60 * 60 * MB * 95 / 100;
        let none_left = Inputs {
            work_left: false,
            ..calm()
        };
        let cases: Vec<(&str, Inputs, Stage, bool)> = vec![
            ("calm, work left", calm(), Stage::Sockets, false),
            ("calm, no work left", none_left, Stage::None, false),
            (
                "history at 95% of bandwidth, work left",
                Inputs {
                    history_bytes_60s: at_95,
                    ..calm()
                },
                Stage::Sockets,
                true,
            ),
            (
                "history at 95% of bandwidth, no work left",
                Inputs {
                    history_bytes_60s: at_95,
                    ..none_left
                },
                Stage::Bandwidth,
                false,
            ),
            (
                "bandwidth 0: step 1 never answers",
                Inputs {
                    history_bytes_60s: u64::MAX,
                    bandwidth: None,
                    ..none_left
                },
                Stage::None,
                false,
            ),
            (
                "engine and permits at their limit",
                Inputs {
                    parts: Some(412.0),
                    credit: Some(0),
                    ..calm()
                },
                Stage::Engine,
                false,
            ),
            (
                "merges 0.94 with 150 parts",
                Inputs {
                    parts: Some(150.0),
                    merges: Some(0.94),
                    ..calm()
                },
                Stage::Engine,
                false,
            ),
            (
                "a delayed insert",
                Inputs {
                    delayed: Some(1),
                    ..calm()
                },
                Stage::Engine,
                false,
            ),
            (
                "chain 0.51 and permits",
                Inputs {
                    chain: Some(0.51),
                    credit: Some(0),
                    ..calm()
                },
                Stage::Chain,
                false,
            ),
            (
                "the chain of live above 5 s, with history at 95% of bandwidth",
                Inputs {
                    live_chain_s: Some(5.01),
                    history_bytes_60s: at_95,
                    ..calm()
                },
                Stage::Chain,
                false,
            ),
            (
                "the chain of live at 5 s, with history at 95% of bandwidth",
                Inputs {
                    live_chain_s: Some(5.0),
                    history_bytes_60s: at_95,
                    ..calm()
                },
                Stage::Sockets,
                true,
            ),
            (
                "cold total at its quota",
                Inputs {
                    cold_holds: true,
                    ..calm()
                },
                Stage::Writer,
                false,
            ),
            (
                "45,000 ids that wait for the known read",
                Inputs {
                    waiting: 45_000,
                    ..calm()
                },
                Stage::Dedupe,
                false,
            ),
            (
                "44,999 ids that wait for the known read",
                Inputs {
                    waiting: 44_999,
                    ..calm()
                },
                Stage::Sockets,
                false,
            ),
            (
                "verify pool 90% busy",
                Inputs {
                    verify_busy: Some(0.9),
                    ..calm()
                },
                Stage::Admission,
                false,
            ),
            (
                "verify pool not measured",
                Inputs {
                    verify_busy: None,
                    ..calm()
                },
                Stage::Sockets,
                false,
            ),
            (
                "wanted at nine tenths of what the memory holds",
                Inputs {
                    wanted: 1_027_878,
                    ..calm()
                },
                Stage::Wanted,
                false,
            ),
            (
                "wanted below nine tenths of it",
                Inputs {
                    wanted: 1_027_876,
                    ..calm()
                },
                Stage::Sockets,
                false,
            ),
            (
                "credit 0",
                Inputs {
                    credit: Some(0),
                    ..calm()
                },
                Stage::Permits,
                false,
            ),
            (
                "credit 0, no work left",
                Inputs {
                    credit: Some(0),
                    ..none_left
                },
                Stage::Permits,
                false,
            ),
            (
                "a stale part: no credit of collect",
                Inputs {
                    credit: None,
                    ..calm()
                },
                Stage::Sockets,
                false,
            ),
            (
                "a stale part with the live pool 90% in use",
                Inputs {
                    credit: None,
                    live_bytes: 137 * MB,
                    ..calm()
                },
                Stage::Permits,
                false,
            ),
            (
                "history credit 90% in use",
                Inputs {
                    history_bytes: 576 * MB,
                    ..calm()
                },
                Stage::Permits,
                false,
            ),
            (
                "live pool 90% in use",
                Inputs {
                    live_bytes: 137 * MB,
                    ..calm()
                },
                Stage::Permits,
                false,
            ),
            (
                "most relays wait for the pace of their host",
                Inputs {
                    waits: HistoryWaits {
                        host_pace: 215,
                        ..calm().waits
                    },
                    ..calm()
                },
                Stage::Hosts,
                false,
            ),
            (
                "most relays wait for a new connection",
                Inputs {
                    waits: HistoryWaits {
                        hourly_connections: 215,
                        ..calm().waits
                    },
                    ..calm()
                },
                Stage::Hosts,
                false,
            ),
            (
                "one relay waits for the pace of its host",
                Inputs {
                    waits: HistoryWaits {
                        host_pace: 1,
                        ..calm().waits
                    },
                    ..calm()
                },
                Stage::Sockets,
                false,
            ),
            (
                "a relay waits for its host, no work left",
                Inputs {
                    waits: HistoryWaits {
                        host_pace: 1,
                        ..HistoryWaits::default()
                    },
                    ..none_left
                },
                Stage::None,
                false,
            ),
            (
                "engine unread: P and M unknown",
                Inputs {
                    parts: None,
                    merges: None,
                    chain: None,
                    ..calm()
                },
                Stage::Sockets,
                false,
            ),
        ];
        for (name, input, stage, by_bandwidth) in cases {
            let at_bandwidth = at_bandwidth(input.history_bytes_60s, input.bandwidth);
            assert_eq!(
                (input.bottleneck(), stage == Stage::Sockets && at_bandwidth),
                (stage, by_bandwidth),
                "{name}"
            );
        }
    }

    // Property: while live is late the rule names a stage that a live copy goes through: the live pool, not the pool of
    // history, whose fill says nothing; and the writes of the database while the credit is low because the governor cut it
    // for the engine, not when it is low for another reason or when the row does not say. In time, all is as before.
    // Source of truth: docs/spec/flow.md#late-stage, with the numbers seen on staging (live pool at 2 % of 25 MB, 28 of
    // 30 MB of history, the credit cut to 60 %).
    #[test]
    fn a_late_live_names_its_own_stage() {
        let staging = |live_mb: u64, cut| Inputs {
            live_late: true,
            live_chain_s: Some(1.5),
            live_bytes: live_mb * MB,
            live_pool: 25 * MB,
            history_bytes: 28 * MB,
            credit: Some(30 * MB),
            credit_cap: 50 * MB,
            credit_cut: cut,
            ..calm()
        };
        let slow = Some(Cut::Database);
        let full = Inputs {
            credit_cap: 30 * MB,
            ..staging(1, None)
        };
        let cases = [
            ("a full pool of history", staging(1, slow), Stage::Chain),
            ("both pools full", staging(23, slow), Stage::Chain),
            (
                "both pools full, the credit at its cap",
                Inputs {
                    live_bytes: 23 * MB,
                    ..full
                },
                Stage::Permits,
            ),
            (
                "a full pool of live",
                Inputs {
                    live_late: true,
                    live_bytes: 137 * MB,
                    ..calm()
                },
                Stage::Permits,
            ),
            (
                "neither",
                Inputs {
                    live_late: true,
                    ..calm()
                },
                Stage::Sockets,
            ),
            ("a credit at its cap, all in use", full, Stage::Sockets),
            ("a row of an older build", staging(1, None), Stage::Sockets),
            (
                "the rise after a start",
                staging(1, Some(Cut::Start)),
                Stage::Sockets,
            ),
            ("a full disk", staging(1, Some(Cut::Disk)), Stage::Sockets),
            (
                "the quota of the day",
                staging(1, Some(Cut::Transfer)),
                Stage::Sockets,
            ),
            (
                "a stale part: no credit of collect",
                Inputs {
                    credit: None,
                    ..staging(1, slow)
                },
                Stage::Sockets,
            ),
            (
                "the limits of history alone",
                Inputs {
                    live_late: true,
                    history_bytes_60s: 60 * 60 * MB,
                    cold_holds: true,
                    waiting: DEDUPE_WAITING,
                    wanted: 1_142_086,
                    ..calm()
                },
                Stage::Sockets,
            ),
            (
                "the same, with no work left",
                Inputs {
                    work_left: false,
                    ..full
                },
                Stage::None,
            ),
            (
                "the engine before the cut credit",
                Inputs {
                    parts: Some(412.0),
                    ..staging(1, slow)
                },
                Stage::Engine,
            ),
            (
                "the processor, with a cut of hours ago and a calm chain",
                Inputs {
                    chain: Some(0.3),
                    live_chain_s: Some(0.31),
                    verify_busy: Some(0.95),
                    ..staging(1, slow)
                },
                Stage::Admission,
            ),
            (
                "writes of 4 s with history done, so no chain of history and no cut",
                Inputs {
                    work_left: false,
                    chain: Some(0.0),
                    live_chain_s: Some(4.0),
                    history_bytes: 0,
                    ..staging(1, Some(Cut::Transfer))
                },
                Stage::Chain,
            ),
            (
                "writes of 2.5 s, whose two make the target and no more",
                Inputs {
                    work_left: false,
                    live_chain_s: Some(2.5),
                    ..staging(1, None)
                },
                Stage::None,
            ),
            (
                "history at its bandwidth, and the writes slow",
                Inputs {
                    history_bytes_60s: 60 * 60 * MB,
                    ..staging(1, slow)
                },
                Stage::Chain,
            ),
        ];
        for (name, late, stage) in cases {
            assert_eq!(late.bottleneck(), stage, "{name}");
        }
        for cut in [slow, None] {
            let in_time = Inputs {
                live_late: false,
                ..staging(1, cut)
            };
            assert_eq!(in_time.bottleneck(), Stage::Permits);
        }
    }

    // status::names_what_holds_history. Property: what holds all of history is named before what holds a relay; else the
    // limit that holds the most relays with history left is, not the first one that holds any; with nothing left none is.
    // One case for each word. Source of truth: docs/spec/flow.md#history-limit, the counts written here by hand.
    #[test]
    fn names_what_holds_history() {
        let waits = HistoryWaits {
            asked: 5,
            host_pace: 4,
            host_pace_at_key: 0,
            hourly_connections: 3,
            relay_wait: 2,
            memory: 1,
            sockets: 1,
            credit: 0,
            own_fault: 1,
            own_fault_clock: 0,
            own_fault_path: 0,
        };
        let of = |change: fn(&mut HistoryWaits)| {
            let mut i = Inputs { waits, ..calm() };
            change(&mut i.waits);
            i
        };
        let calm = of(|_| {});
        let cases = [
            ("answers", calm),
            ("host_pace", of(|w| w.host_pace = 6)),
            ("hourly_connections", of(|w| w.hourly_connections = 6)),
            ("relay_wait", of(|w| w.relay_wait = 6)),
            ("sockets", of(|w| w.sockets = 6)),
            ("memory", of(|w| w.memory = 6)),
            ("own_fault", of(|w| w.own_fault = 6)),
            // As many: the one that no key changes.
            ("host_pace", of(|w| (w.host_pace, w.sockets) = (6, 6))),
            (
                "bandwidth",
                Inputs {
                    history_bytes_60s: 60 * 60 * MB,
                    ..of(|w| w.host_pace = 6)
                },
            ),
            (
                "database",
                Inputs {
                    parts: Some(301.0),
                    ..calm
                },
            ),
            (
                "database",
                Inputs {
                    waiting: DEDUPE_WAITING,
                    ..calm
                },
            ),
            (
                "processor",
                Inputs {
                    verify_busy: Some(0.95),
                    ..calm
                },
            ),
            (
                "memory",
                Inputs {
                    history_bytes: 640 * MB,
                    ..calm
                },
            ),
            // A credit that rises again after a start, and history has all of it: nothing says that the engine is slow.
            (
                "credit",
                Inputs {
                    history_bytes: 80 * MB,
                    credit: Some(80 * MB),
                    ..calm
                },
            ),
            (
                "database",
                Inputs {
                    history_bytes: 80 * MB,
                    credit: Some(80 * MB),
                    merges: Some(0.95),
                    parts: Some(150.0),
                    ..calm
                },
            ),
            // Most of a cut credit is free: it holds nothing.
            (
                "answers",
                Inputs {
                    history_bytes: 10 * MB,
                    credit: Some(80 * MB),
                    ..calm
                },
            ),
            // The ids that wait for a body, and the pool of live, hold no walk.
            (
                "answers",
                Inputs {
                    wanted: 1_142_087,
                    live_bytes: 152 * MB,
                    ..calm
                },
            ),
            // What stops history comes before what makes it slow.
            (
                "disk",
                Inputs {
                    stopped: Some(Limit::Disk),
                    parts: Some(301.0),
                    ..calm
                },
            ),
            (
                "transfer",
                Inputs {
                    stopped: Some(Limit::Transfer),
                    ..calm
                },
            ),
        ];
        for (want, input) in cases {
            assert_eq!(input.held_by().map(Limit::as_str), Some(want), "{input:?}");
        }
        let done = Inputs {
            work_left: false,
            ..calm
        };
        assert_eq!(done.held_by(), None);
    }

    fn inputs() -> impl Strategy<Value = Inputs> {
        let big = || prop_oneof![0..1_000u64, any::<u64>()];
        let share = || prop_oneof![Just(None), (0.0..2.0f64).prop_map(Some)];
        (
            (
                any::<bool>(),
                big(),
                prop_oneof![Just(None), big().prop_map(Some)],
            ),
            (
                prop_oneof![Just(None), (0.0..1_000.0f64).prop_map(Some)],
                share(),
                prop_oneof![Just(None), (0..3u64).prop_map(Some)],
                share(),
                prop_oneof![Just(None), (0.0..10.0f64).prop_map(Some)],
            ),
            (
                any::<bool>(),
                0..100_000u64,
                share(),
                (big(), 0..=5_000_000u64),
            ),
            (
                big(),
                big(),
                big(),
                prop_oneof![Just(None), big().prop_map(Some)],
                0..3u32,
            ),
            (
                any::<bool>(),
                prop_oneof![
                    Just(None),
                    Just(Some(Cut::Start)),
                    Just(Some(Cut::Database))
                ],
            ),
        )
            .prop_map(|(a, b, c, d, e)| Inputs {
                work_left: a.0,
                history_bytes_60s: a.1,
                bandwidth: a.2,
                parts: b.0,
                merges: b.1,
                delayed: b.2,
                chain: b.3,
                live_chain_s: b.4,
                live_late: e.0,
                cold_holds: c.0,
                waiting: c.1,
                verify_busy: c.2,
                wanted: c.3.0,
                wanted_max: c.3.1,
                live_bytes: d.0,
                live_pool: d.1,
                history_bytes: d.2,
                credit: d.3,
                credit_cap: 640 * MB,
                credit_cut: e.1,
                stopped: None,
                waits: HistoryWaits {
                    asked: 1,
                    host_pace: d.4,
                    ..HistoryWaits::default()
                },
            })
    }

    proptest! {
        // Property: every input with history work left gives a name of the STAGE column, never `bandwidth` or `none`,
        // at any history rate. Source of truth: docs/spec/flow.md#status ("So with history work left the answer is
        // always a name of the STAGE column") and the column of its example.
        #[test]
        fn work_left_names_a_stage(input in inputs()) {
            let column = [
                "sockets", "hosts", "permits", "admission", "dedupe", "writer", "chain", "engine", "wanted", "derived",
            ];
            let stage = input.bottleneck();
            if input.work_left {
                prop_assert!(column.contains(&stage.as_str()), "{stage:?}");
            } else {
                prop_assert!(stage != Stage::Hosts, "no work left, yet {stage:?}");
            }
        }
    }
}
