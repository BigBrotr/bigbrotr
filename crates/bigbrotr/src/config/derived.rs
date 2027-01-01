//! Phase two's numbers: what `memory`, the relays and `bandwidth` become (docs/spec/config.md#shares,
//! docs/spec/flow.md#permits). Pure functions of their inputs, so a case table can give them any rate of events, also
//! one that the file cannot name.

use super::estimate::index_need;
use super::seeds::{self, Seeds};
use super::size::{GB, GIB, KIB, MIB};

/// The Tor proxy, which runs with `"tor"` in `networks` (start value).
pub(crate) const TOR: u64 = GIB / 4;
/// The memory bound of the ranking: this part of `memory` (docs/spec/config.md#rank, start value). maintain gets it for
/// the computation, and serve once more for the graph of the estimates.
const RANK_PART: u64 = 16;
/// R: 2 × SO_RCVBUF 128 KiB + 16 KiB read + 128 KiB message + 64 KiB, which holds what TLS and the task take.
pub(crate) const SOCKET: u64 = 464 * KIB;
pub(crate) const MESSAGE_POOL: u64 = 64 * MIB;
pub(crate) const WORKING_MEMORY: u64 = GB / 2;
pub(crate) const POOL_FLOOR: u64 = GB / 5;
/// The sockets that the history pool keeps for the daily revisit, whatever live takes.
pub(crate) const HISTORY_FLOOR: u64 = 20;
/// History sockets per MB/s of `bandwidth`.
const HISTORY_PER_MBS: u64 = 80;
/// The relays that collect takes memory for with `relays = "discovered"`: the file does not say how many the registry
/// has, and one that grows gets its live sockets (start value; staging had 1,767 active ones on 28 December 2026).
pub(crate) const DISCOVERED: u64 = 4_000;
/// Relays count in such steps for the most of collect: one more in a list gives no engine another limit.
const RELAYS_STEP: u64 = 1_000;
const MB: u64 = 1_000_000;
/// The most cold bytes of one relay in a lane (`Collect::cold_per_relay`), and its part of the pools.
pub(crate) const COLD_PER_RELAY: u64 = 32 * MB;
const COLD_PARTS: u64 = 128;
/// The least: four events of the largest size (`max_event_size` is at most 512 KiB), so a relay over its quota has
/// sent more than a few events of old months.
const COLD_PER_RELAY_MIN: u64 = 2 * MIB;
/// The traffic model of docs/spec/deploy.md#sizing: 2,500 B per copy, 30.4 days a month.
pub(super) const COPY_BYTES: u64 = 2_500;
pub(super) const DAYS_A_MONTH_X10: u64 = 304;

/// How the sockets are counted: one live socket per listed relay first, then the history pool, or a cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Connections {
    Auto,
    Fixed(u64),
}

/// `cores` as written (docs/spec/config.md#cores).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cores {
    /// Every core of the machine but one, at least one.
    Auto,
    Fixed(u64),
}

/// What ClickHouse and collect may use of the processor, in hundredths of a core: together the cores of the
/// installation. PostgreSQL and the other roles have no limit: they use a few hundredths, and maintain a quarter of the
/// cores while it computes the ranking (docs/spec/statistics.md#rank).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cpus {
    pub(crate) clickhouse: u64,
    pub(crate) collect: u64,
}

/// The part of collect, in hundredths of the cores (measured on staging, 4.7 h of live and history on 4 cores:
/// ClickHouse 1.96 cores, collect 0.58, PostgreSQL 0.07).
const COLLECT_CPU: u64 = 25;

impl Cores {
    /// The cores of the installation on a machine of `machine` cores.
    pub(crate) fn of(self, machine: u64) -> u64 {
        match self {
            Cores::Auto => machine.saturating_sub(1).max(1),
            Cores::Fixed(n) => n,
        }
    }
}

impl Cpus {
    pub(crate) fn of(cores: u64) -> Cpus {
        Cpus {
            clickhouse: cores * (100 - COLLECT_CPU),
            collect: cores * COLLECT_CPU,
        }
    }

    /// The cores that ClickHouse counts under its limit: it rounds up.
    pub(crate) fn of_clickhouse(self) -> u64 {
        self.clickhouse.div_ceil(100)
    }
}

/// `quiet_hour` (docs/spec/config.md#quiet-hour): a time of the day at an offset from UTC. No time zone: a rule of
/// summer time would need the zone files, and moves the hour by one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QuietHour {
    /// Minutes after midnight, below 1,440.
    minute: i64,
    /// Minutes east of UTC, at most 14 h either way.
    offset: i64,
}

impl Default for QuietHour {
    fn default() -> QuietHour {
        QuietHour {
            minute: 180,
            offset: 0,
        }
    }
}

impl QuietHour {
    /// `HH:MM`, which is UTC, or `HH:MM+HH:MM`.
    pub(crate) fn parse(text: &str) -> Option<QuietHour> {
        let (time, offset) = match text.find(['+', '-']) {
            Some(at) => (&text[..at], offset(&text[at..])?),
            None => (text, 0),
        };
        let minute = clock(time)?;
        (minute < 24 * 60).then_some(QuietHour { minute, offset })
    }

    /// The default hour at the offset `text`, as `date +%z` or an RFC 3339 time writes it.
    pub(crate) fn at_offset(text: &str) -> Option<QuietHour> {
        let offset = offset(text)?;
        Some(QuietHour {
            offset,
            ..QuietHour::default()
        })
    }

    /// The hour in ms after midnight UTC.
    pub(crate) fn utc_ms(self) -> i64 {
        (self.minute - self.offset).rem_euclid(24 * 60) * 60_000
    }
}

impl std::fmt::Display for QuietHour {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:02}:{:02}", self.minute / 60, self.minute % 60)?;
        if self.offset == 0 {
            return Ok(());
        }
        let (sign, far) = (if self.offset < 0 { '-' } else { '+' }, self.offset.abs());
        write!(f, "{sign}{:02}:{:02}", far / 60, far % 60)
    }
}

/// `+09:00` or `+0900`, in minutes.
fn offset(text: &str) -> Option<i64> {
    let sign = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let far = &text[1..];
    let minutes = match far.len() {
        4 if far.is_ascii() => clock(&format!("{}:{}", &far[..2], &far[2..])),
        _ => clock(far),
    }?;
    (minutes <= 14 * 60).then_some(sign * minutes)
}

/// `HH:MM`, two digits each, in minutes.
fn clock(text: &str) -> Option<i64> {
    let (hour, minute) = text.split_once(':')?;
    let two = |text: &str| -> Option<i64> {
        let digits = text.len() == 2 && text.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| text.parse().ok())?
    };
    let (hour, minute) = (two(hour)?, two(minute)?);
    (minute < 60).then_some(hour * 60 + minute)
}

/// `disk_free_min` as written: `"auto"`, a size, or a percent of the volume (docs/spec/config.md#resources).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiskFreeMin {
    /// max(10 GB, 1.2 × the largest month of the record), computed again at each governor tick; before the first
    /// partition, the floor.
    Auto,
    Bytes(u64),
    Percent(u8),
}

impl DiskFreeMin {
    /// The same value in the type of the store's guards (`disk::thresholds`).
    pub(crate) fn of_store(self) -> bigbrotr_store::disk::DiskFreeMin {
        match self {
            DiskFreeMin::Auto => bigbrotr_store::disk::DiskFreeMin::Auto,
            DiskFreeMin::Bytes(b) => bigbrotr_store::disk::DiskFreeMin::Bytes(b),
            DiskFreeMin::Percent(p) => bigbrotr_store::disk::DiskFreeMin::Percent(p),
        }
    }
}

/// The part of `memory` that collect has, and the keys that say what its connections may be: the same as long as the file
/// is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CollectShare {
    pub(crate) bytes: u64,
    /// Bytes a second, `None` for no limit.
    pub(crate) bandwidth: Option<u64>,
    pub(crate) connections: Connections,
}

/// The relays that the connections are for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Demand {
    /// The active relays that can have a live connection.
    pub(crate) live: u64,
    /// The live places in use: none is taken back.
    pub(crate) live_held: u64,
    /// The active relays with history to ask, the daily revisit included.
    pub(crate) history: u64,
}

impl Demand {
    /// `relays` active relays with both, and no connection yet.
    pub(crate) fn of(relays: u64) -> Demand {
        Demand {
            live: relays,
            live_held: 0,
            history: relays,
        }
    }
}

/// What the collect share holds for the relays of now (docs/spec/flow.md#permits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Collect {
    /// The sockets the share holds after the message pool, working memory and the pool floor.
    pub(crate) socket_room: u64,
    pub(crate) live: u64,
    pub(crate) history_pool: u64,
    /// The most of both together: `socket_room`, or `connections` when that is fewer.
    pub(crate) most: u64,
    /// The share less the sockets, the message pool and working memory, in eighths (docs/spec/flow.md#permits): the
    /// dedupe map 1, the live pool 1, the history cap 2, the cold buffers 1, the lists of the reconciliations 1
    /// (`net::neg::ListRoom`) and those of the history sessions 2.
    pub(crate) rest: u64,
    pub(crate) map_bytes: u64,
    pub(crate) live_bytes: u64,
    pub(crate) history_cap: u64,
    pub(crate) cold_total: u64,
    pub(crate) lists: u64,
    /// The cold bytes that one relay may hold in each lane, live and history, before the work of the lane stops for it:
    /// 1/8 of the half of `cold_total` that the lane has, so at a small memory 8 relays with old months fill it only
    /// together, never one alone.
    pub(crate) cold_per_relay: u64,
}

impl CollectShare {
    /// The one place of the split: `config check` and `init` ask it for the relays of the seed list or of the registry,
    /// and collect at each read of the registry. Live comes first; the floor keeps the history of the relays going, and
    /// goes to it also where `connections` leaves no live socket beside it.
    pub(crate) fn split(&self, relays: Demand) -> Collect {
        let socket_room = room(self.bytes);
        let most = match self.connections {
            Connections::Auto => socket_room,
            Connections::Fixed(n) => n.min(socket_room),
        };
        let floor = HISTORY_FLOOR.min(relays.history).min(most);
        let live = relays
            .live
            .min(most - floor)
            .max(relays.live_held.min(most));
        let history_pool = relays
            .history
            .min(history_wanted(self.bandwidth))
            .min(most - live);
        let rest = self
            .bytes
            .saturating_sub((live + history_pool).saturating_mul(SOCKET))
            .saturating_sub(MESSAGE_POOL + WORKING_MEMORY);
        let cold_total = rest / 8;
        Collect {
            socket_room,
            live,
            history_pool,
            most,
            rest,
            map_bytes: rest / 8,
            live_bytes: rest / 8,
            history_cap: rest / 4,
            cold_total,
            lists: rest / 4,
            cold_per_relay: (cold_total / 16).clamp(COLD_PER_RELAY_MIN, COLD_PER_RELAY),
        }
    }
}

impl Collect {
    pub(crate) fn sockets(&self) -> u64 {
        self.live + self.history_pool
    }

    /// The live places that may be in use while `history` connections of history are open: those that a smaller history
    /// pool leaves to live come as its sessions end.
    pub(crate) fn live_beside(&self, history: u64) -> u64 {
        self.live.min(self.most.saturating_sub(history))
    }
}

/// A service with a part of `memory` (docs/spec/config.md#shares), in the order of the table there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    ClickHouse,
    Collect,
    Postgres,
    Serve,
    Census,
    Maintain,
}

impl Part {
    pub(crate) const ALL: [Part; 6] = [
        Part::ClickHouse,
        Part::Collect,
        Part::Postgres,
        Part::Serve,
        Part::Census,
        Part::Maintain,
    ];

    /// Its place in `ALL`, and in every list of the parts.
    pub(crate) const fn at(self) -> usize {
        match self {
            Part::ClickHouse => 0,
            Part::Collect => 1,
            Part::Postgres => 2,
            Part::Serve => 3,
            Part::Census => 4,
            Part::Maintain => 5,
        }
    }

    /// Its service in `compose.yaml` and its key in `[resources.memory_parts]`.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Part::ClickHouse => "clickhouse",
            Part::Collect => "collect",
            Part::Postgres => "postgres",
            Part::Serve => "serve",
            Part::Census => "census",
            Part::Maintain => "maintain",
        }
    }

    /// What the service needs to do its work, the ranking apart: `"auto"` never gives less.
    pub(crate) fn need(self) -> u64 {
        match self {
            Part::ClickHouse => 5 * GIB / 4,
            Part::Collect => FIXED_PARTS + 2 * HISTORY_FLOOR * SOCKET,
            Part::Postgres => 256 * MIB,
            Part::Serve | Part::Census => 128 * MIB,
            Part::Maintain => 64 * MIB,
        }
    }

    /// The least that a person can write: below it the service does not work, whatever the installation is.
    pub(crate) fn least(self) -> u64 {
        match self {
            Part::ClickHouse => GIB,
            Part::Collect => Part::Collect.need(),
            Part::Postgres => 192 * MIB,
            Part::Serve => 64 * MIB,
            Part::Census | Part::Maintain => 32 * MIB,
        }
    }

    /// Its hundredths of the memory that no service needs: ClickHouse and collect turn it into speed, collect up to
    /// `Layout::most`.
    fn weight(self) -> u64 {
        match self {
            Part::ClickHouse => 69,
            Part::Collect => 31,
            _ => 0,
        }
    }

    /// The ranking is a part of it.
    pub(crate) fn ranks(self) -> bool {
        matches!(self, Part::Maintain | Part::Serve)
    }
}

/// What serve needs beside its answers for the sets of the NIP-77 sessions of the archive relay: 40 B a record, so two sets
/// at their cap of 1,000,000 records and room for smaller ones.
const SESSIONS: u64 = 128 * MIB;

/// What the census needs beside its checks for `geo_database` and `asn_database`: it holds each file whole, and a new
/// edition beside the one before while it reads it. DB-IP City Lite of December 2026 has 125 MB (measured).
const PLACES: u64 = 256 * MIB;

/// `[resources.memory_parts]` as written, in the order of `Part::ALL`; `None` is `"auto"`.
pub(crate) type Parts = [Option<u64>; 6];

/// What the split of `memory` follows: which services run, and the parts that the file sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// The Tor proxy.
    pub(crate) tor: bool,
    /// The ranking job of maintain.
    pub(crate) rank: bool,
    /// The archive relay of serve.
    pub(crate) relay: bool,
    /// The census has a place database.
    pub(crate) places: bool,
    pub(crate) collects: bool,
    /// The most that collect takes by itself (`most`).
    pub(crate) most: u64,
    pub(crate) parts: Parts,
}

impl Default for Layout {
    fn default() -> Layout {
        Layout {
            tor: false,
            rank: false,
            relay: true,
            places: false,
            collects: true,
            most: most(DISCOVERED),
            parts: Parts::default(),
        }
    }
}

impl Layout {
    pub(crate) fn set(&self, part: Part) -> Option<u64> {
        self.parts[part.at()]
    }

    /// What `part` needs to work here, the ranking apart.
    pub(crate) fn need(&self, part: Part) -> u64 {
        let more = match part {
            Part::Serve if self.relay => SESSIONS,
            Part::Census if self.places => PLACES,
            _ => 0,
        };
        part.need() + more
    }

    fn runs(&self, part: Part) -> bool {
        part != Part::Collect || self.collects
    }

    /// What `part` takes before the memory that no service needs is given away, the ranking apart.
    fn first(&self, part: Part) -> u64 {
        match self.set(part) {
            _ if !self.runs(part) => 0,
            Some(bytes) => bytes,
            None => self.need(part),
        }
    }

    /// The hundredths of what is left that go to `part`: a part that the file sets gets none, nor does collect where it
    /// does not run, and then the other one gets all.
    pub(crate) fn weight(&self, part: Part) -> u64 {
        if !self.runs(part) || self.set(part).is_some() {
            return 0;
        }
        let all: u64 = Part::ALL
            .into_iter()
            .filter(|p| self.runs(*p) && self.set(*p).is_none())
            .map(Part::weight)
            .sum();
        (part.weight() * 100).checked_div(all).unwrap_or(0)
    }

    /// What collect can take beyond its need.
    fn room(&self) -> u64 {
        match self.weight(Part::Collect) {
            0 => 0,
            _ => self.most.saturating_sub(self.first(Part::Collect)),
        }
    }

    /// The least memory beyond the needs of which `part` gets `more` bytes; `None` where it never does.
    fn left_for(&self, part: Part, more: u128) -> Option<u128> {
        let weight = u128::from(self.weight(part));
        if weight == 0 {
            return None;
        }
        let by_weight = (more * 100).div_ceil(weight);
        let room = u128::from(self.room());
        match part {
            Part::Collect => (more <= room).then_some(by_weight),
            _ => Some(by_weight.min(more + room)),
        }
    }

    /// The parts whose ranking is not in a number of the file.
    fn ranking_roles(&self) -> u64 {
        let auto = |p: &Part| p.ranks() && self.set(*p).is_none();
        let roles = Part::ALL.into_iter().filter(auto).count();
        if self.rank { len(roles) } else { 0 }
    }

    /// The least `memory` that holds what each service takes.
    pub(crate) fn least(&self) -> u64 {
        self.holding(0, 0).unwrap_or(u64::MAX)
    }

    /// `least` as a value of `memory`: whole GB, rounded up.
    pub(crate) fn smallest(&self) -> u64 {
        whole_gb(self.least())
    }

    /// The least `memory` that gives ClickHouse and collect these bytes; `None` where no memory does, because the file
    /// sets the part below them, or they are above the most of collect.
    pub(crate) fn holding(&self, clickhouse: u64, collect: u64) -> Option<u64> {
        let mut left = 0_u128;
        for (part, bytes) in [(Part::ClickHouse, clickhouse), (Part::Collect, collect)] {
            let more = u128::from(bytes.saturating_sub(self.first(part)));
            if more > 0 {
                left = left.max(self.left_for(part, more)?);
            }
        }
        let first: u128 = Part::ALL.map(|p| u128::from(self.first(p))).iter().sum();
        let need = first + left + u128::from(if self.tor { TOR } else { 0 });
        // The bound of the ranking is a part of the memory itself, so what it leaves has to hold the rest.
        let part = u128::from(RANK_PART);
        let need = (need * part).div_ceil(part - u128::from(self.ranking_roles()));
        u64::try_from(need).ok()
    }
}

/// The memory split of docs/spec/config.md#shares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Split {
    /// The part of the Tor proxy: 0 where it does not run.
    pub(crate) tor: u64,
    /// The bound of the ranking, in the part of maintain: 0 with no seeds.
    pub(crate) rank: u64,
    /// The bound of the graph of serve for the estimates from one key: the same, or what a part by hand has room for.
    pub(crate) graph: u64,
    pub(crate) clickhouse: u64,
    /// 0 where collect does not run.
    pub(crate) collect: u64,
    pub(crate) postgres: u64,
    pub(crate) serve: u64,
    pub(crate) census: u64,
    pub(crate) maintain: u64,
    /// What goes to no service: the file sets the part of ClickHouse, and collect has its most or a part by hand too. Else
    /// at most the byte that rounding down the two parts leaves.
    pub(crate) unused: u64,
}

impl Split {
    /// Each service gets what it needs, or what the file gives it; the rest goes to ClickHouse and collect, and to
    /// ClickHouse alone once collect has its most. A `memory` below `Layout::least` gives parts whose sum is above it,
    /// which the check of the file refuses.
    pub(crate) fn of(memory: u64, layout: &Layout) -> Split {
        let tor = if layout.tor { TOR } else { 0 };
        let bound = if layout.rank { memory / RANK_PART } else { 0 };
        let first = |part: Part| {
            let ranking = part.ranks() && layout.set(part).is_none();
            layout.first(part) + if ranking { bound } else { 0 }
        };
        // A part by hand has the ranking inside it: what it holds beyond the need of the service.
        let inside = |part: Part| {
            layout
                .set(part)
                .map(|set| set.saturating_sub(layout.need(part)))
        };
        let rank = inside(Part::Maintain)
            .filter(|_| layout.rank)
            .unwrap_or(bound);
        let graph = inside(Part::Serve).map_or(bound, |room| room.min(rank));
        let taken = Part::ALL
            .map(first)
            .iter()
            .fold(tor, |a, b| a.saturating_add(*b));
        let left = memory.saturating_sub(taken);
        let room = layout.room();
        let to_collect = mul_div(left, layout.weight(Part::Collect), 100).min(room);
        let to_clickhouse = match layout.weight(Part::ClickHouse) {
            0 => 0,
            _ if to_collect == room => left - to_collect,
            weight => mul_div(left, weight, 100),
        };
        Split {
            tor,
            rank,
            graph,
            clickhouse: first(Part::ClickHouse) + to_clickhouse,
            collect: first(Part::Collect) + to_collect,
            postgres: first(Part::Postgres),
            serve: first(Part::Serve),
            census: first(Part::Census),
            maintain: first(Part::Maintain),
            unused: left - to_collect - to_clickhouse,
        }
    }

    pub(crate) fn part(&self, part: Part) -> u64 {
        match part {
            Part::ClickHouse => self.clickhouse,
            Part::Collect => self.collect,
            Part::Postgres => self.postgres,
            Part::Serve => self.serve,
            Part::Census => self.census,
            Part::Maintain => self.maintain,
        }
    }

    /// What the part of serve leaves for the records of the NIP-77 sessions of the archive relay.
    pub(crate) fn sessions(&self) -> u64 {
        self.serve
            .saturating_sub(self.graph)
            .saturating_sub(Part::Serve.need())
    }

    /// What the ranking takes of the memory, in both roles.
    pub(crate) fn ranking(&self) -> u64 {
        self.rank + self.graph
    }
}

/// What a text says beside a number that counts a relay outside the seed list.
pub(crate) const AS_THE_LARGEST: &str =
    "a relay that is not on the seed list counts as one of the largest";

/// The events and copies a day that the relays bring, from the seed list (docs/spec/config.md#shares, "Events per
/// day"; docs/spec/census.md#seeds, "What reads it").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Load {
    pub(crate) relays: u64,
    /// Distinct events a day.
    pub(crate) events_per_day: u64,
    /// Copies a day over all relays: live traffic.
    pub(crate) copies_per_day: u64,
    /// The seed list has every one of these relays. `false`: one that it does not have counts as one of the largest,
    /// which says nothing about the disk.
    pub(crate) known: bool,
    /// The relays are a choice from the list, which does not say how many of their events are the same: `events_per_day`
    /// is an upper bound.
    pub(crate) at_most: bool,
}

impl Load {
    /// `"discovered"`: every relay of the list, at the network rate and the relays per event of the header.
    pub(crate) fn discovered(seeds: &Seeds) -> Load {
        Load {
            relays: len(seeds.lines.len()),
            events_per_day: seeds.network_rate,
            copies_per_day: seeds::mul_ppm(seeds.network_rate, seeds.relays_per_event),
            known: true,
            at_most: false,
        }
    }

    /// Distinct canonical URLs. The copies are what each relay serves alone, together; the events are no more than the
    /// copies, and no more than those of the first lines down to the last of these relays. For the first lines
    /// themselves (`seeds:N`) that is their share. A relay outside the list counts at `Seeds::outside_rate`, and all of
    /// them together at most as the network.
    pub(crate) fn listed<'a>(seeds: &Seeds, urls: impl IntoIterator<Item = &'a str>) -> Load {
        let (mut on_list, mut outside, mut own, mut last) = (0, 0, 0, 0);
        for url in urls {
            match seeds.line_of(url) {
                Some(n) => {
                    on_list += 1;
                    own += seeds.lines.get(n - 1).map_or(0, |l| l.own);
                    last = last.max(n);
                }
                None => outside += 1,
            }
        }
        let copies = seeds::mul_ppm(seeds.network_rate, own);
        let others = seeds.outside_rate().saturating_mul(len(outside));
        let events = copies.min(seeds.rate(last)).saturating_add(others);
        Load {
            relays: len(on_list + outside),
            events_per_day: events.min(seeds.network_rate),
            copies_per_day: copies
                .saturating_add(others)
                .min(Load::discovered(seeds).copies_per_day),
            known: outside == 0,
            at_most: on_list > 1 && last > on_list,
        }
    }

    /// The same relays where collect does not run: they are measured, and are known to bring no event.
    pub(crate) fn unread(self) -> Load {
        Load {
            events_per_day: 0,
            copies_per_day: 0,
            known: true,
            at_most: false,
            ..self
        }
    }

    /// The word before a number of these events.
    pub(crate) fn about(&self) -> &'static str {
        if self.at_most { "at most" } else { "about" }
    }

    /// The live bytes of a month (estimate: 2,500 B a copy, 30.4 days).
    pub(crate) fn live_month(&self) -> u64 {
        mul_div(
            self.copies_per_day.saturating_mul(COPY_BYTES),
            DAYS_A_MONTH_X10,
            10,
        )
    }
}

fn len(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The history sockets that `bandwidth` can feed: 80 per MB/s, and never fewer than the history floor, so a small
/// `bandwidth` makes history slow and never stops it; no limit feeds one per relay.
pub(crate) fn history_wanted(bandwidth: Option<u64>) -> u64 {
    bandwidth.map_or(u64::MAX, |b| {
        mul_div(b, HISTORY_PER_MBS, MB).max(HISTORY_FLOOR)
    })
}

/// What the collect share holds besides the sockets.
pub(crate) const FIXED_PARTS: u64 = MESSAGE_POOL + WORKING_MEMORY + POOL_FLOOR;

/// (collect share − message pool − working memory − pool floor) ÷ R.
pub(crate) fn room(share: u64) -> u64 {
    share.saturating_sub(FIXED_PARTS) / SOCKET
}

/// The most memory that collect turns into something with `relays` (docs/spec/config.md#collect-most): its fixed parts, for
/// each relay a live and a history socket, and the pools up to where a relay has its most cold bytes. No key but `relays`
/// moves it, so a new `bandwidth` or `connections` changes the part of no service.
pub(crate) fn most(relays: u64) -> u64 {
    let steps = relays.div_ceil(RELAYS_STEP).max(1);
    let sockets = steps.saturating_mul(RELAYS_STEP * 2 * SOCKET);
    (MESSAGE_POOL + WORKING_MEMORY + COLD_PARTS * COLD_PER_RELAY).saturating_add(sockets)
}

/// The part of collect by hand that holds `sockets`, for where no `memory` does by itself, and the `memory` for it, in
/// whole GB; `None` when they are above `u64::MAX` bytes.
pub(crate) fn by_hand(sockets: u64, layout: &Layout) -> Option<(u64, u64)> {
    let gb = |bytes: u64| bytes.div_ceil(GB).checked_mul(GB);
    let part = gb(sockets.checked_mul(SOCKET)?.checked_add(FIXED_PARTS)?)?;
    let mut layout = *layout;
    layout.parts[Part::Collect.at()] = Some(part);
    Some((part, gb(layout.holding(0, 0)?)?))
}

/// The memory whose collect part holds `sockets` beside the fixed parts (docs/spec/config.md#shares, "computed need");
/// `None` where no `memory` does: the file sets the part of collect below it, or it is above the most of collect.
pub(crate) fn need(sockets: u64, layout: &Layout) -> Option<u64> {
    layout.holding(0, part_for(sockets))
}

/// The collect share that holds `sockets` beside the fixed parts.
pub(crate) fn part_for(sockets: u64) -> u64 {
    sockets.saturating_mul(SOCKET).saturating_add(FIXED_PARTS)
}

/// `need` in whole GB, rounded up: the `memory` that a fix names.
pub(crate) fn memory_for(sockets: u64, layout: &Layout) -> Option<u64> {
    let gb = need(sockets, layout)?.div_ceil(GB);
    gb.checked_mul(GB).map(|_| gb)
}

/// The sockets of the computed need: every relay that can be live, live, and the full history pool
/// (docs/spec/config.md#shares).
pub(crate) fn sockets_of_need(relays: Demand, bandwidth: Option<u64>) -> u64 {
    let history = relays.history.min(history_wanted(bandwidth));
    relays.live.saturating_add(history)
}

/// The most lines of the seed list whose computed need fits in `memory`, with that need; the text index counts with
/// `text_per_event` bytes of text, and with 0 it does not.
pub(crate) fn best_list(
    seeds: &Seeds,
    bandwidth: Option<u64>,
    memory: u64,
    layout: &Layout,
    text_per_event: u64,
) -> Option<(usize, u64)> {
    (1..=seeds.lines.len()).rev().find_map(|n| {
        let sockets = sockets_of_need(Demand::of(len(n)), bandwidth);
        let layout = Layout {
            most: most(len(n)),
            ..*layout
        };
        let of_index = index_need(seeds.rate(n), text_per_event, &layout);
        let need = need(sockets, &layout)?.max(of_index);
        (need <= memory).then_some((n, need))
    })
}

/// The whole GB that hold `bytes`.
pub(crate) fn whole_gb(bytes: u64) -> u64 {
    bytes.div_ceil(GB).saturating_mul(GB)
}

/// `value × num ÷ den` without overflow: u128 holds the product.
pub(super) fn mul_div(value: u64, num: u64, den: u64) -> u64 {
    u64::try_from(u128::from(value) * u128::from(num) / u128::from(den)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layouts() -> impl Iterator<Item = Layout> {
        let parts = [
            Parts::default(),
            [Some(3 * GB), None, None, None, None, None],
            [None, Some(2 * GB), None, None, Some(200 * MIB), None],
            [
                Some(2 * GB),
                Some(GB),
                Some(GB),
                Some(GB),
                Some(GB),
                Some(GB),
            ],
        ];
        (0..64_u8).flat_map(move |bits| {
            parts.map(|parts| Layout {
                tor: bits & 1 > 0,
                rank: bits & 2 > 0,
                collects: bits & 4 > 0,
                relay: bits & 8 > 0,
                places: bits & 16 > 0,
                most: most(if bits & 32 > 0 { DISCOVERED } else { 20 }),
                parts,
            })
        })
    }

    // config::parts_fit_the_share. Property: from 3 to 512 GB, with every layout, count of relays, `bandwidth` and
    // `connections`, what collect may hold at once is at most its share: the memory of its sockets, the pool of the
    // messages, the working memory, and the parts of the rest with the lists of the running reconciliations; the rest
    // keeps the pool floor, however many relays the registry has. Source of truth: the rows of
    // docs/spec/flow.md#permits and #neg-lists, added here by hand.
    #[test]
    fn parts_fit_the_share() {
        let bandwidths = [None, Some(100_000), Some(10_000_000), Some(1_000_000_000)];
        let connections = [
            Connections::Auto,
            Connections::Fixed(1),
            Connections::Fixed(500),
            Connections::Fixed(50_000),
        ];
        for memory in [3, 5, 6, 7, 8, 12, 16, 24, 32, 64, 128, 256, 512].map(|gb| gb * GB) {
            for layout in layouts().filter(|l| l.collects && l.least() <= memory) {
                let share = Split::of(memory, &layout).collect;
                for relays in [0, 1, 20, 400, 1_812, 5_000, 100_000] {
                    for bandwidth in bandwidths {
                        for connections in connections {
                            let of = CollectShare {
                                bytes: share,
                                bandwidth,
                                connections,
                            };
                            let c = of.split(Demand::of(relays));
                            let neg_lists = c.rest / 8;
                            let of_rest = c.map_bytes
                                + c.live_bytes
                                + c.history_cap
                                + c.cold_total
                                + c.lists
                                + neg_lists;
                            let all =
                                c.sockets() * SOCKET + MESSAGE_POOL + WORKING_MEMORY + of_rest;
                            assert!(
                                all <= share && c.rest >= POOL_FLOOR && c.sockets() <= c.most,
                                "{all} of {share}: {memory} {relays} {bandwidth:?} {connections:?} {layout:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    // Property (#2774): from the least memory of a layout up, each service that runs has what it needs, a part that the
    // file sets is kept to the byte, a service that does not run has none, collect has no more than its most, and
    // together the parts are all of the memory but a byte, except where the file sets that of ClickHouse. Below the least memory they
    // are more than it, which the check of the file refuses. Source of truth: the rules of docs/spec/config.md#shares.
    #[test]
    fn each_service_gets_what_it_needs() {
        for layout in layouts() {
            let least = layout.least();
            for memory in [least, least + 1, whole_gb(least), 16 * GB, 512 * GB] {
                let split = Split::of(memory, &layout);
                for part in Part::ALL {
                    let (bytes, case) = (split.part(part), format!("{part:?} {memory} {layout:?}"));
                    match layout.set(part) {
                        _ if part == Part::Collect && !layout.collects => {
                            assert_eq!(bytes, 0, "{case}")
                        }
                        Some(set) => assert_eq!(bytes, set, "{case}"),
                        None if part.ranks() => {
                            assert_eq!(bytes, layout.need(part) + split.rank, "{case}");
                        }
                        None => {
                            assert!(bytes >= layout.need(part), "{case}");
                            assert!(part != Part::Collect || bytes <= layout.most, "{case}");
                        }
                    }
                }
                let all = split.tor + Part::ALL.map(|p| split.part(p)).iter().sum::<u64>();
                assert_eq!(all + split.unused, memory, "{layout:?}");
                let by_hand = layout.set(Part::ClickHouse).is_some();
                assert!(by_hand || split.unused <= 1, "{memory}: {layout:?}");
            }
            let below = Split::of(least - 10, &layout);
            let all = below.tor + Part::ALL.map(|p| below.part(p)).iter().sum::<u64>();
            assert!(all > least - 10, "{layout:?}");
        }
    }

    // Property (#2774): the ranking of maintain and the graph of serve never take more than the part of their role has
    // beyond its own work, whatever part the file sets; a larger part of maintain gives the ranking more, and the graph
    // of serve leaves the NIP-77 sessions their need. Source of truth: docs/spec/config.md#shares, points 3 and 4.
    #[test]
    fn ranking_is_inside_a_part_by_hand() {
        for layout in layouts().filter(|l| l.rank) {
            for memory in [layout.least(), 16 * GB, 64 * GB] {
                let split = Split::of(memory, &layout);
                for (part, bound) in [(Part::Maintain, split.rank), (Part::Serve, split.graph)] {
                    let room = split.part(part) - layout.need(part);
                    assert!(bound <= room, "{part:?} {memory} {layout:?}");
                }
                let sessions = if layout.relay { SESSIONS } else { 0 };
                assert!(split.sessions() >= sessions, "{memory} {layout:?}");
            }
        }
        let by_hand = |part: Part, bytes: u64| {
            let mut parts = Parts::default();
            parts[part.at()] = Some(bytes);
            let layout = Layout {
                rank: true,
                parts,
                ..Layout::default()
            };
            Split::of(24 * GB, &layout)
        };
        let small = by_hand(Part::Maintain, 200 * MB);
        assert_eq!((small.rank, small.graph), (200 * MB - 64 * MIB, 1_500 * MB));
        let large = by_hand(Part::Maintain, 3 * GB);
        assert_eq!((large.rank, large.graph), (3 * GB - 64 * MIB, 1_500 * MB));
        let least = by_hand(Part::Maintain, 32 * MIB);
        assert_eq!((least.rank, least.graph), (0, 1_500 * MB));
        let serve = by_hand(Part::Serve, 850 * MB);
        assert_eq!(
            (serve.rank, serve.graph, serve.sessions()),
            (1_500 * MB, 850 * MB - 256 * MIB, 128 * MIB)
        );
        assert_eq!(by_hand(Part::Serve, 64 * MIB).sessions(), 0);
    }

    /// A share with room for `sockets`, the bandwidth of the default file and `connections`.
    fn room_for(sockets: u64, connections: Connections) -> CollectShare {
        CollectShare {
            bytes: part_for(sockets),
            bandwidth: Some(5 * MB),
            connections,
        }
    }

    // Property (#2955): the connections follow the active relays of now up to the room of the share, not up to what the
    // relays of the file or of the seed list took of it: live has every relay that the room holds beside the history
    // floor, history the rest, at most one for each relay and the number for the bandwidth. `connections` bounds both
    // together. Source of truth: docs/spec/flow.md#permits, "Sockets are computed"; the numbers by hand. Hostile: a
    // registry of 100,000 relays. Restricted: a room of 60, and `connections = 1`.
    #[test]
    fn sockets_follow_the_registry() {
        let auto = |room, relays| {
            let c = room_for(room, Connections::Auto).split(Demand::of(relays));
            assert_eq!(c.socket_room, room);
            (c.live, c.history_pool)
        };
        assert_eq!(auto(300, 0), (0, 0));
        assert_eq!(auto(300, 10), (10, 10));
        assert_eq!(auto(300, 100), (100, 100));
        assert_eq!(auto(300, 200), (200, 100));
        assert_eq!(auto(300, 280), (280, 20));
        assert_eq!(auto(300, 100_000), (280, 20));
        assert_eq!(auto(4_694, 1_560), (1_560, 400));
        for relays in [41, 100, 100_000] {
            assert_eq!(auto(60, relays), (40, 20));
        }
        assert_eq!(auto(60, 25), (25, 25));
        let fixed = |n, relays| {
            let share = room_for(300, Connections::Fixed(n));
            let c = share.split(Demand::of(relays));
            (c.live, c.history_pool)
        };
        assert_eq!(fixed(1, 100_000), (0, 1));
        assert_eq!(fixed(12, 100), (0, 12));
        assert_eq!(fixed(150, 100), (100, 50));
        assert_eq!(fixed(150, 1_000), (130, 20));
        assert_eq!(fixed(290, 100), (100, 100));
        // Relays with no live connection by rule take no place.
        let some = Demand {
            live: 40,
            ..Demand::of(100)
        };
        let c = room_for(300, Connections::Auto).split(some);
        assert_eq!((c.live, c.history_pool), (40, 100));
    }

    // Property (#2955): a registry that grows takes no live place back, also where a small `connections` gives the
    // history floor more with each relay; and live gets the places of a smaller history pool only as its connections end,
    // so both never pass the most. Source of truth: docs/spec/flow.md#sizes-follow.
    #[test]
    fn a_growth_closes_no_live_socket() {
        for connections in [1, 15, 30, 60, 300].map(Connections::Fixed) {
            let share = room_for(300, connections);
            let (mut live, mut history) = (0, 0);
            for relays in (0..60).chain([100, 250, 1_000, 100_000]) {
                let c = share.split(Demand {
                    live_held: live,
                    ..Demand::of(relays)
                });
                assert!(c.live >= live, "{connections:?} {relays}: {c:?}");
                let now = c.live_beside(history).max(live);
                assert!(now + history <= c.most, "{connections:?} {relays}: {c:?}");
                // The sessions end later: then live has all of its places.
                assert_eq!(c.live_beside(c.history_pool), c.live);
                (live, history) = (now, c.history_pool.max(history));
                if relays % 2 == 0 {
                    history = c.history_pool;
                    live = c.live;
                }
            }
        }
    }

    // Property (#2774): the memory of a computed need gives collect the sockets that it was computed for, and 1 MB less
    // does not; where the file sets the part of collect below them, or they are above its most, no memory does. Source of
    // truth: `room`, which holds the sockets.
    #[test]
    fn need_holds_the_sockets() {
        for layout in layouts().filter(|l| l.collects) {
            for sockets in [2, 200, 1_400, 2_214] {
                let room = |memory: u64| room(Split::of(memory, &layout).collect);
                let Some(memory) = need(sockets, &layout) else {
                    let end = layout.set(Part::Collect).unwrap_or(layout.most);
                    assert!(room(1_000 * GB) < sockets && end < sockets * SOCKET + FIXED_PARTS);
                    continue;
                };
                assert!(room(memory) >= sockets, "{sockets} {layout:?}");
                assert!(
                    memory == layout.least() || room(memory - MB) < sockets,
                    "{sockets} {layout:?}"
                );
            }
        }
    }

    // Property: at its most collect has pools that give a relay the most cold bytes that it ever gets, also with every
    // socket of its relays open, and one GB less of pools gives fewer; a relay more in a list moves the most only at a
    // whole thousand. Source of truth: `CollectShare::split`, which cuts the pools, and docs/spec/config.md#collect-most.
    #[test]
    fn the_most_is_where_the_pools_end() {
        for relays in [1, 100, 1_000, 2_000, DISCOVERED] {
            let cold = |bytes: u64| {
                let share = CollectShare {
                    bytes,
                    bandwidth: None,
                    connections: Connections::Auto,
                };
                share.split(Demand::of(relays)).cold_per_relay
            };
            assert_eq!(cold(most(relays)), COLD_PER_RELAY, "{relays}");
            let of_no_relay = relays.div_ceil(1_000) * 1_000 - relays;
            let all_open = most(relays) - of_no_relay * 2 * SOCKET;
            assert_eq!(cold(all_open), COLD_PER_RELAY, "{relays}");
            assert!(cold(all_open - GB) < COLD_PER_RELAY, "{relays}");
        }
        assert_eq!(most(1), most(1_000));
        assert_eq!(most(1_001) - most(1_000), 1_000 * 2 * SOCKET);
        assert_eq!(most(1_001), most(2_000));
    }

    // Property: the memory of the text index gives ClickHouse its part, and 1 MB less does not, on both sides of the most
    // of collect. Source of truth: `Split::of`.
    #[test]
    fn a_part_of_clickhouse_has_its_memory() {
        for layout in layouts() {
            for part in [2 * GB, 5 * GB, 13 * GB, 40 * GB] {
                let of = |memory: u64| Split::of(memory, &layout).clickhouse;
                let Some(memory) = layout.holding(part, 0) else {
                    assert!(layout.set(Part::ClickHouse).unwrap() < part);
                    continue;
                };
                assert!(of(memory) >= part, "{part} {layout:?}");
                assert!(
                    memory == layout.least() || of(memory - MB) < part,
                    "{part} {layout:?}"
                );
            }
        }
    }

    // Property (#2774): the memory that `init` proposes for the default answers, by the number of relays. Source of
    // truth: the table of docs/spec/config.md#shares, "Computed need".
    #[test]
    fn need_by_the_relays() {
        for (relays, gb) in [
            (1, 3),
            (20, 3),
            (100, 4),
            (1_000, 5),
            (1_814, 7),
            (2_000, 7),
        ] {
            let sockets = sockets_of_need(Demand::of(relays), Some(5 * MB));
            assert_eq!(
                memory_for(sockets, &Layout::default()),
                Some(gb),
                "{relays}"
            );
        }
    }

    // Property: each choice from the list has the copies of its relays and at least their events, exactly these for one
    // relay and for the first lines, and `at_most` for every other choice; a relay outside the list adds the events of the
    // largest relay on it, wherever that stands. Source of truth: ten events on five relays, written here and counted as
    // sets; the two numbers of a line are counted from the sets as the specification of the list says.
    #[test]
    fn a_choice_from_the_list_counts_what_its_relays_serve() {
        use std::collections::BTreeSet;
        // The first relay is small, the second is the largest, the fourth adds nothing, and no relay has event 10.
        let served: [&[u8]; 5] = [&[1], &[1, 2, 3, 4, 5, 6], &[4, 5, 6, 7], &[7], &[2, 8, 9]];
        let url = |i: usize| format!("wss://r{i}.example.com");
        // In tenths of the network, whose rate is a million: so a count here is 100,000 events a day.
        let count = |relays: &[usize]| -> (u64, u64) {
            let events: BTreeSet<u8> = relays.iter().flat_map(|i| served[*i]).copied().collect();
            let copies = relays.iter().map(|i| len(served[*i].len())).sum();
            (len(events.len()) * 100_000, copies)
        };
        let mut text = "# date: d\n# network_rate: 1000000\n# relays_per_event: 9.69\n".to_owned();
        for i in 0..served.len() {
            let (events, copies) = count(&(0..=i).collect::<Vec<_>>());
            let mean = copies * 100_000 * 1_000_000 / events;
            let (whole, part) = (mean / 1_000_000, mean % 1_000_000);
            text.push_str(&format!("{}  # 0.{events:06} {whole}.{part:06}\n", url(i)));
        }
        let seeds = seeds::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        // The mean has six decimals, cut: each line can miss a millionth or two.
        let is_near = |a: u64, b: u64| a.abs_diff(b) <= 2 * len(served.len());
        for choice in 0..1_usize << served.len() {
            let relays: Vec<usize> = (0..served.len()).filter(|i| choice >> i & 1 == 1).collect();
            let urls: Vec<String> = relays.iter().map(|i| url(*i)).collect();
            let (events, copies) = count(&relays);
            let load = Load::listed(&seeds, urls.iter().map(String::as_str));
            assert_eq!(load.relays, len(relays.len()));
            assert!(load.known, "{relays:?}");
            assert!(
                is_near(load.copies_per_day, copies * 100_000),
                "{relays:?}: {load:?}"
            );
            let is_exact = relays.len() < 2 || relays.last() == Some(&(relays.len() - 1));
            assert_eq!(load.at_most, !is_exact, "{relays:?}");
            assert!(load.events_per_day + 10 >= events, "{relays:?}: {load:?}");
            if is_exact {
                assert!(is_near(load.events_per_day, events), "{relays:?}: {load:?}");
            }

            let with_other = urls
                .iter()
                .map(String::as_str)
                .chain(["wss://other.example.com"]);
            let more = Load::listed(&seeds, with_other);
            assert_eq!((more.relays, more.known), (load.relays + 1, false));
            assert!(
                is_near(more.copies_per_day, load.copies_per_day + 600_000),
                "{more:?}"
            );
            let events = (load.events_per_day + 600_000).min(1_000_000);
            assert!(is_near(more.events_per_day, events), "{more:?}");
        }
    }

    // Property: a relay outside a short list of small relays still counts as a large one. Source of truth: the largest
    // relay of the test corpus, 17.8% of its events (docs/spec/config.md#shares).
    #[test]
    fn a_short_list_has_no_large_relay() {
        let text = "# date: d\n# network_rate: 1000000\n# relays_per_event: 9.69\nwss://a.example.com  # 0.007 1\n";
        let seeds = seeds::parse(text).unwrap_or_else(|e| panic!("{e}"));
        let rate = |url: &str| Load::listed(&seeds, [url]).events_per_day;
        assert_eq!(rate("wss://a.example.com"), 7_000);
        assert_eq!(rate("wss://other.example.com"), 178_000);
    }
}
