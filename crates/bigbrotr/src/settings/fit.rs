//! How the product fits itself to the machine and to its relays: the memory of each service, the cores, and the
//! connections. Each service gets what it needs to work; of the rest the engine gets two parts in three, and collect one,
//! up to the most that it can use. Pure functions of their inputs.

use bigbrotr_core::service::Service;
use toml::de::DeValue;

use super::Settings;
use super::live_cap::LiveTraffic;
use super::seeds::{self, PPM, Seeds};
use super::size::{GB, GIB, KIB, MIB};
use super::value::{Auto, Item, Relays, Size, Value, Wrong};

const MB: u64 = 1_000_000;
/// The Tor proxy (start value).
pub(crate) const TOR: u64 = GIB / 4;
/// The ranking takes at most this part of the memory: maintain for its computation, and serve once more for the graph of
/// its estimates (start value).
const RANK_PART: u64 = 16;
/// One connection to a relay: 2 × SO_RCVBUF 128 KiB, the read and the message, and what TLS and the task take.
pub(crate) const SOCKET: u64 = 464 * KIB;
pub(crate) const MESSAGE_POOL: u64 = 64 * MIB;
pub(crate) const WORKING_MEMORY: u64 = GB / 2;
pub(crate) const POOL_FLOOR: u64 = GB / 5;
/// What collect holds beside its connections.
const FIXED: u64 = MESSAGE_POOL + WORKING_MEMORY + POOL_FLOOR;
/// The connections beside live: for the daily revisit, and for the looks at addresses that are no relay yet, which an
/// installation that knows no relay needs first.
pub(crate) const HISTORY_FLOOR: u64 = 20;
/// The connections of history for each MB/s of `bandwidth`.
const HISTORY_PER_MBS: u64 = 80;
/// The relays that collect gets room for with `"discovered"`: the registry grows, and the file does not say how far
/// (start value; staging had 1,767 active ones on 28 December 2026).
const DISCOVERED: u64 = 4_000;
/// The most and the least cold bytes of one relay in a lane. The least: four events of the largest size.
const COLD_PER_RELAY: u64 = 32 * MB;
const COLD_PER_RELAY_MIN: u64 = 2 * MIB;
/// The traffic model: 2,500 B a copy, 30.4 days a month.
pub(super) const COPY_BYTES: u64 = 2_500;
pub(super) const DAYS_A_MONTH_X10: u64 = 304;
/// The part of collect in the cores that it shares with ClickHouse, in percent (measured on staging, 4.7 h of live and
/// history on 4 cores: ClickHouse 1.96 cores, collect 0.58).
const COLLECT_CPU: u64 = 25;
/// The part of collect in the memory that no service needs, in percent.
const COLLECT_SHARE: u64 = 31;

/// The services with a part of the memory.
pub(crate) const PARTS: [Service; 6] = [
    Service::Clickhouse,
    Service::Collect,
    Service::Postgres,
    Service::Serve,
    Service::Census,
    Service::Maintain,
];

/// What `service` needs to do its work, and the least that a person can give it: below that it does not start.
fn need(service: Service) -> (u64, u64) {
    let of_collect = FIXED + 2 * HISTORY_FLOOR * SOCKET;
    match service {
        Service::Clickhouse => (5 * GIB / 4, GIB),
        Service::Collect => (of_collect, of_collect),
        Service::Postgres => (256 * MIB, 192 * MIB),
        Service::Serve => (128 * MIB, 64 * MIB),
        Service::Census => (128 * MIB, 32 * MIB),
        _ => (64 * MIB, 32 * MIB),
    }
}

/// `[machine] memory_parts`: the services whose memory a person set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Parts(Vec<(Service, u64)>);

impl Parts {
    pub(crate) fn of(&self, service: Service) -> Option<u64> {
        let set = self.0.iter().find(|(of, _)| *of == service);
        set.map(|(_, bytes)| *bytes)
    }
}

impl Value for Parts {
    fn takes() -> String {
        let names = PARTS.map(Service::name).join(", ");
        format!(
            "the memory of some services, as {{ clickhouse = \"8GB\" }}; the services are {names}"
        )
    }

    fn read(item: &Item<'_>) -> Result<Parts, Wrong> {
        let DeValue::Table(table) = item.get_ref() else {
            return Err(Wrong::default());
        };
        let mut parts = Vec::new();
        for (name, value) in table.iter() {
            let at = |wrong: Wrong| Wrong {
                at: Some(name.span().start),
                ..wrong
            };
            let service = PARTS.iter().find(|s| s.name() == name.get_ref().as_ref());
            let service = *service.ok_or_else(|| at(Wrong::default()))?;
            let Size(bytes) = Value::read(value).map_err(at)?;
            let (_, least) = need(service);
            if bytes < least {
                let least = super::size::text(least);
                return Err(at(format!(
                    "{} does not work with less than {least}",
                    service.name()
                )
                .into()));
            }
            parts.push((service, bytes));
        }
        Ok(Parts(parts))
    }

    fn write(&self) -> String {
        let part = |(service, bytes): &(Service, u64)| {
            format!("{} = {}", service.name(), Size(*bytes).write())
        };
        let parts: Vec<String> = self.0.iter().map(part).collect();
        match parts.join(", ") {
            none if none.is_empty() => "{}".to_owned(),
            parts => format!("{{ {parts} }}"),
        }
    }
}

/// What the memory of each service follows, beside the memory of all.
#[derive(Clone, Debug)]
pub(crate) struct Layout {
    pub(crate) tor: bool,
    /// The ranking runs.
    pub(crate) ranks: bool,
    /// serve opens the archive relay: two sets of 1,000,000 records for its NIP-77 sessions.
    relay: bool,
    /// The census holds a place database whole, and a new edition beside it while it reads it.
    places: bool,
    pub(crate) collects: bool,
    /// The most that collect turns into something: its fixed parts, two connections for each relay and full pools.
    most: u64,
    parts: Parts,
}

impl Layout {
    pub(crate) fn of(settings: &Settings) -> Layout {
        let census = &settings.census;
        let relays = match &settings.collect.relays {
            Relays::Discovered => DISCOVERED,
            Relays::Listed(list) => len(list.len()),
        };
        // In steps, so that one relay more in a list gives no service another memory.
        let sockets = relays.div_ceil(1_000).max(1) * 1_000 * 2 * SOCKET;
        Layout {
            tor: settings.tor(),
            ranks: !settings.rank.seeds.is_empty(),
            relay: settings.opens_relay(),
            places: census.geo_database.0.is_some() || census.asn_database.0.is_some(),
            collects: settings.collects(),
            most: MESSAGE_POOL + WORKING_MEMORY + 128 * COLD_PER_RELAY + sockets,
            parts: settings.machine.memory_parts.clone(),
        }
    }

    /// What `service` needs here, the ranking apart.
    fn need(&self, service: Service) -> u64 {
        let more = match service {
            Service::Collect if !self.collects => return 0,
            Service::Serve if self.relay => 128 * MIB,
            Service::Census if self.places => 256 * MIB,
            _ => 0,
        };
        need(service).0 + more
    }

    /// What it takes before the rest is given away: the number of a person, or what it needs.
    fn first(&self, service: Service) -> u64 {
        match self.parts.of(service) {
            Some(set) if service != Service::Collect || self.collects => set,
            _ => self.need(service),
        }
    }

    /// The ranking is beside what `service` needs, and not inside a number of a person.
    fn ranks_in(&self, service: Service) -> bool {
        let is_one = matches!(service, Service::Maintain | Service::Serve);
        self.ranks && is_one && self.parts.of(service).is_none()
    }

    /// A person set the memory of `service`.
    pub(crate) fn is_set(&self, service: Service) -> bool {
        self.parts.of(service).is_some()
    }

    /// The least memory of all in which every service works, in whole GB.
    pub(crate) fn least(&self) -> u64 {
        let first: u64 = PARTS.map(|s| self.first(s)).iter().sum();
        let ranking = len(PARTS.iter().filter(|s| self.ranks_in(**s)).count());
        let tor = if self.tor { TOR } else { 0 };
        // The ranking is a part of the whole, so what it leaves holds the rest.
        let least = mul_div(first + tor, RANK_PART, RANK_PART - ranking);
        whole_gb(least + 1)
    }

    /// The least memory of all, in whole GB, that gives the engine and collect these parts; `None` where none does,
    /// because a person set one of them below that.
    pub(crate) fn holding(&self, clickhouse: u64, collect: u64) -> Option<u64> {
        let holds = |gb: u64| {
            let split = Split::of(gb * GB, self);
            split.part(Service::Clickhouse) >= clickhouse && split.part(Service::Collect) >= collect
        };
        let (mut low, mut high) = (self.least() / GB, 1 << 20);
        if !holds(high) {
            return None;
        }
        // Each part only grows with the whole.
        while low < high {
            let middle = low.midpoint(high);
            if holds(middle) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        Some(low * GB)
    }
}

/// The memory of each service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Split {
    /// 0 where it does not run.
    pub(crate) tor: u64,
    parts: [u64; 6],
    /// The bound of the ranking, inside the part of maintain.
    pub(crate) rank: u64,
    /// The bound of the graph of serve, inside its part.
    pub(crate) graph: u64,
    /// What the connections to the archive relay have for their NIP-77 sets, inside the part of serve.
    pub(crate) sessions: u64,
}

impl Split {
    pub(crate) fn of(memory: u64, layout: &Layout) -> Split {
        let tor = if layout.tor { TOR } else { 0 };
        let bound = if layout.ranks { memory / RANK_PART } else { 0 };
        let mut parts = PARTS.map(|service| {
            let ranking = if layout.ranks_in(service) { bound } else { 0 };
            layout.first(service) + ranking
        });
        let left = memory.saturating_sub(parts.iter().sum::<u64>() + tor);
        let is_free = |service: Service| layout.parts.of(service).is_none();
        let room = match layout.collects && is_free(Service::Collect) {
            true => layout.most.saturating_sub(parts[1]),
            false => 0,
        };
        if is_free(Service::Clickhouse) {
            let to_collect = mul_div(left, COLLECT_SHARE, 100).min(room);
            parts[0] += left - to_collect;
            parts[1] += to_collect;
        } else {
            parts[1] += left.min(room);
        }
        let split = Split {
            tor,
            parts,
            rank: 0,
            graph: 0,
            sessions: 0,
        };
        // In a part that a person set, the ranking has what the service does not need.
        let inside = |service: Service| match layout.parts.of(service) {
            Some(set) => set.saturating_sub(layout.need(service)),
            None => bound,
        };
        let rank = if layout.ranks {
            inside(Service::Maintain)
        } else {
            0
        };
        let graph = inside(Service::Serve).min(rank);
        let (serve, _) = need(Service::Serve);
        let sessions = split.part(Service::Serve).saturating_sub(graph + serve);
        Split {
            rank,
            graph,
            sessions,
            ..split
        }
    }

    pub(crate) fn part(&self, service: Service) -> u64 {
        let at = PARTS.iter().position(|of| *of == service);
        at.map_or(0, |at| self.parts[at])
    }
}

/// What ClickHouse and collect may use of the processor, in hundredths of a core. The other services use little, and have
/// no limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cpus {
    pub(crate) clickhouse: u64,
    pub(crate) collect: u64,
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

/// The part of the memory that collect has, and what its connections may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CollectShare {
    pub(crate) bytes: u64,
    /// Bytes a second; `None`: no limit.
    pub(crate) bandwidth: Option<u64>,
    /// `None`: as many as fit.
    pub(crate) connections: Option<u64>,
}

/// The relays that the connections are for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Demand {
    /// The active relays that can have a live connection.
    pub(crate) live: u64,
    /// The live places in use: none is taken back.
    pub(crate) live_held: u64,
    /// The active relays with something of the past to ask, the daily revisit included.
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

/// What the part of collect holds for the relays of now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Collect {
    /// The connections that the part holds beside its fixed parts.
    pub(crate) socket_room: u64,
    pub(crate) live: u64,
    pub(crate) history_pool: u64,
    /// The most of both together.
    pub(crate) most: u64,
    /// What is left for the pools, in eighths: the map of known events 1, live 1, history 2, the cold buffers 1, the
    /// lists of the reconciliations 1 and those of the history sessions 2.
    pub(crate) rest: u64,
    pub(crate) map_bytes: u64,
    pub(crate) live_bytes: u64,
    pub(crate) history_cap: u64,
    pub(crate) cold_total: u64,
    pub(crate) lists: u64,
    /// The cold bytes that one relay may hold in each lane: 1/8 of the half of `cold_total` that the lane has, so one
    /// relay alone never fills it.
    pub(crate) cold_per_relay: u64,
}

impl CollectShare {
    /// The one place of the split. Live comes first; the floor keeps the reading of the past going, and few relays or none
    /// leave it whole for the looks.
    pub(crate) fn split(&self, relays: Demand) -> Collect {
        let socket_room = self.bytes.saturating_sub(FIXED) / SOCKET;
        let most = self.connections.map_or(socket_room, |n| n.min(socket_room));
        let floor = HISTORY_FLOOR.min(relays.history).min(most);
        let live = relays.live.min(most - floor);
        let live = live.max(relays.live_held.min(most));
        let wanted = relays.history.min(history_wanted(self.bandwidth));
        let wanted = wanted.max(HISTORY_FLOOR);
        let history_pool = wanted.min(most - live);
        let rest = self
            .bytes
            .saturating_sub((live + history_pool).saturating_mul(SOCKET))
            .saturating_sub(MESSAGE_POOL + WORKING_MEMORY);
        let eighth = rest / 8;
        Collect {
            socket_room,
            live,
            history_pool,
            most,
            rest,
            map_bytes: eighth,
            live_bytes: eighth,
            history_cap: rest / 4,
            cold_total: eighth,
            lists: rest / 4,
            cold_per_relay: (eighth / 16).clamp(COLD_PER_RELAY_MIN, COLD_PER_RELAY),
        }
    }
}

impl Collect {
    pub(crate) fn sockets(&self) -> u64 {
        self.live + self.history_pool
    }

    /// The live places that may be in use while `history` connections of history are open.
    pub(crate) fn live_beside(&self, history: u64) -> u64 {
        self.live.min(self.most.saturating_sub(history))
    }
}

/// The connections of history that `bandwidth` can feed: a small one makes history slow and never stops it.
pub(crate) fn history_wanted(bandwidth: Option<u64>) -> u64 {
    bandwidth.map_or(u64::MAX, |b| {
        mul_div(b, HISTORY_PER_MBS, MB).max(HISTORY_FLOOR)
    })
}

/// The part of collect that holds `sockets` connections.
pub(crate) fn part_for(sockets: u64) -> u64 {
    sockets.saturating_mul(SOCKET).saturating_add(FIXED)
}

/// The events and the copies that the relays bring in a day, from the seed list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Load {
    pub(crate) relays: u64,
    /// Distinct events a day.
    pub(crate) events_per_day: u64,
    /// Copies a day over all relays: live traffic.
    pub(crate) copies_per_day: u64,
    /// The seed list has every one of these relays. `false`: one that it does not have counts as one of the largest,
    /// which says nothing about the disk.
    pub(crate) known: bool,
}

impl Load {
    /// Every relay of the list, at the rate of the whole network.
    fn discovered(seeds: &Seeds) -> Load {
        Load {
            relays: len(seeds.lines.len()),
            events_per_day: seeds.network_rate,
            copies_per_day: seeds::mul_ppm(seeds.network_rate, seeds.relays_per_event),
            known: seeds.date.is_some(),
        }
    }

    /// The copies are what each relay serves, together; the events are no more than the copies, and no more than those
    /// of the lines down to the last of these relays. A relay outside the list counts as one of the largest.
    fn listed<'a>(seeds: &Seeds, urls: impl Iterator<Item = &'a str>) -> Load {
        let (mut on_list, mut outside, mut own, mut last) = (0, 0, 0, 0);
        for url in urls {
            match seeds.line_of(url) {
                Some(n) => {
                    on_list += 1;
                    own += seeds.lines.get(n - 1).map_or(0, |line| line.own);
                    last = last.max(n);
                }
                None => outside += 1,
            }
        }
        let copies = seeds::mul_ppm(seeds.network_rate, own);
        let others = seeds.outside_rate().saturating_mul(outside);
        let events = copies.min(seeds.rate(last)).saturating_add(others);
        Load {
            relays: on_list + outside,
            events_per_day: events.min(seeds.network_rate),
            copies_per_day: copies
                .saturating_add(others)
                .min(Load::discovered(seeds).copies_per_day),
            known: outside == 0,
        }
    }

    /// The live bytes of a month.
    pub(crate) fn live_month(&self) -> u64 {
        let day = self.copies_per_day.saturating_mul(COPY_BYTES);
        mul_div(day, DAYS_A_MONTH_X10, 10)
    }
}

/// What a file becomes on a machine with this memory.
#[derive(Clone, Debug)]
pub(crate) struct Fit {
    pub(crate) memory: u64,
    pub(crate) layout: Layout,
    pub(crate) split: Split,
    pub(crate) share: CollectShare,
    pub(crate) load: Load,
    /// About how many relays `transfer_per_month` leaves live; `None`: every one.
    pub(crate) live_relays: Option<u64>,
    pub(crate) collect: Collect,
    /// The `# date:` of the seed list; `None`: this build has none.
    pub(crate) seeds_date: Option<String>,
}

impl Fit {
    pub(crate) fn of(settings: &Settings, memory: u64, seeds: &Seeds) -> Fit {
        let layout = Layout::of(settings);
        let split = Split::of(memory, &layout);
        let machine = &settings.machine;
        let share = CollectShare {
            bytes: split.part(Service::Collect),
            bandwidth: machine.bandwidth.0,
            connections: machine.connections.set().map(|n| n.0.into()),
        };
        let seeds = seeds.on(&settings.collect.networks);
        let traffic = LiveTraffic::of(machine.transfer_per_month.0, Some(&seeds));
        let (load, live) = match &settings.collect.relays {
            _ if !settings.collects() => (Load::default(), 0),
            Relays::Discovered => (
                Load::discovered(&seeds),
                traffic.live((1..=seeds.lines.len()).map(Some)),
            ),
            Relays::Listed(list) => {
                let urls = || list.iter().map(|url| url.as_str());
                let live = traffic.live(urls().map(|url| seeds.line_of(url)));
                (Load::listed(&seeds, urls()), live)
            }
        };
        let demand = Demand {
            live: live.min(load.relays),
            ..Demand::of(load.relays)
        };
        Fit {
            memory,
            layout,
            split,
            share,
            load,
            live_relays: (live < load.relays).then_some(live),
            collect: share.split(demand),
            seeds_date: seeds.date.clone(),
        }
    }

    /// The memory of all that gives every relay a live connection and history its full speed.
    pub(crate) fn need(&self) -> u64 {
        need_for(self.load.relays, self.share.bandwidth, &self.layout)
    }

    /// The events that come in a second: live, and history at `bandwidth`. Each has a signature to check.
    pub(crate) fn new_events_per_s(&self, asks_history: bool) -> u64 {
        let history = self.share.bandwidth.unwrap_or(0) / COPY_BYTES;
        let live = self.load.events_per_day.div_ceil(86_400);
        live + if asks_history && self.load.relays > 0 {
            history
        } else {
            0
        }
    }
}

fn need_for(relays: u64, bandwidth: Option<u64>, layout: &Layout) -> u64 {
    let history = relays.min(history_wanted(bandwidth));
    let sockets = relays + history;
    let part = match layout.collects {
        true => part_for(sockets).min(layout.most),
        false => 0,
    };
    layout.holding(0, part).unwrap_or_else(|| layout.least())
}

/// The memory of `"auto"` on a machine with `machine` bytes: half of it, more when the relays need it, and at most three
/// quarters, in tenths of a GB. `Err`: the least that these settings need, when three quarters do not hold it.
pub(crate) fn auto_memory(settings: &Settings, machine: u64, seeds: &Seeds) -> Result<u64, u64> {
    let layout = Layout::of(settings);
    let most = machine / 4 * 3;
    let least = layout.least();
    if most < least {
        return Err(least);
    }
    let fit = Fit::of(settings, least, seeds);
    let memory = (machine / 2).max(fit.need()).max(least).min(most);
    Ok((memory / (GB / 10) * (GB / 10)).max(least))
}

/// The cores of the installation on a machine of `machine` cores.
pub(crate) fn cores(settings: &Settings, machine: u64) -> u64 {
    match settings.machine.cores {
        Auto::Auto => machine.saturating_sub(1).max(1),
        Auto::Is(n) => n.0.into(),
    }
}

pub(super) fn len(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The whole GB that hold `bytes`.
pub(crate) fn whole_gb(bytes: u64) -> u64 {
    bytes.div_ceil(GB).saturating_mul(GB)
}

/// `value × num ÷ den` without overflow.
pub(super) fn mul_div(value: u64, num: u64, den: u64) -> u64 {
    u64::try_from(u128::from(value) * u128::from(num) / u128::from(den)).unwrap_or(u64::MAX)
}

/// `value` × `ppm` millionths.
pub(super) fn of_ppm(value: u64, ppm: u64) -> u64 {
    mul_div(value, ppm, PPM)
}
