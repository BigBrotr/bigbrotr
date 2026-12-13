//! Phase two's numbers: what `memory`, the relays, `bandwidth` and `disk_free_min` become (docs/spec/config.md#shares,
//! docs/spec/flow.md#permits, docs/spec/flow.md#disk). Pure functions of their inputs, so a case table can give them
//! any rate of events, also one that the file cannot name.

use super::size::{GB, GIB, KIB, MIB};

// The constants of docs/spec/config.md#shares and #constants (start values).
const CENSUS: u64 = GIB;
const MAINTAIN: u64 = GIB;
/// Shares of what the helper roles leave, in percent: ClickHouse, collect, serve, PostgreSQL.
const SHARES: [u64; 4] = [62, 28, 7, 3];
/// R: 2 × SO_RCVBUF 128 KiB + 128 KiB read + 128 KiB message + 64 KiB.
pub(crate) const SOCKET: u64 = 576 * KIB;
pub(crate) const MESSAGE_POOL: u64 = 64 * MIB;
pub(crate) const WORKING_MEMORY: u64 = GB / 2;
pub(crate) const POOL_FLOOR: u64 = GB / 5;
/// The sockets that the history pool keeps for the daily revisit, whatever live takes.
pub(crate) const HISTORY_FLOOR: u64 = 20;
/// History sockets per MB/s of `bandwidth`.
const HISTORY_PER_MBS: u64 = 80;
const MB: u64 = 1_000_000;
/// The pools of docs/spec/flow.md#permits, as parts of the rest: live 1/64 and at least 16 MB, the history cap 1/8 and
/// at most 1 GB, the cold buffers 1/8 and at most 512 MB, 32 MB per relay (docs/spec/flow.md#epoch).
const LIVE_POOL_MIN: u64 = 16 * MB;
const HISTORY_CAP_MAX: u64 = GB;
const COLD_TOTAL_MAX: u64 = 512 * MB;
pub(crate) const COLD_PER_RELAY: u64 = 32 * MB;
/// The dedupe map: 64 B per event id over a window of 2 days.
pub(crate) const MAP_ENTRY: u64 = 64;
pub(crate) const MAP_DAYS: u64 = 2;
/// The events a day of the map before the seed list ships (v0.3) has a header to read: each listed URL at the rate
/// of the first line (17.8% of the network rate), all of them at most the network rate of 3 M a day, the values of
/// the worked cases (docs/spec/config.md#shares, "Before the seed list").
pub(crate) const FIRST_LINE_RATE: u64 = 534_000;
pub(crate) const NETWORK_RATE: u64 = 3_000_000;
/// The traffic model of docs/spec/deploy.md#sizing: 9.69 copies per event, 2,500 B per copy, 30.4 days a month.
const COPIES_PER_EVENT_X100: u64 = 969;
const COPY_BYTES: u64 = 2_500;
const DAYS_A_MONTH_X10: u64 = 304;

/// How the sockets are counted: one live socket per listed relay first, then the history pool, or a cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Connections {
    Auto,
    Fixed(u64),
}

/// `disk_free_min` as written: a size, or a percent of the volume (docs/spec/config.md#resources).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiskFreeMin {
    Bytes(u64),
    Percent(u8),
}

/// A free-space threshold: bytes, or a share of the volume in basis points (1/100 of a percent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Free {
    Bytes(u64),
    BasisPoints(u64),
}

/// The four thresholds of docs/spec/flow.md#disk: × 1, × 4/3, × 5/3, × 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Disk {
    pub(crate) refuse: Free,
    pub(crate) collection_stop: Free,
    pub(crate) history_stop: Free,
    pub(crate) alert: Free,
}

impl Disk {
    pub(crate) fn of(min: DiskFreeMin) -> Disk {
        let (value, make): (u64, fn(u64) -> Free) = match min {
            DiskFreeMin::Bytes(b) => (b, Free::Bytes),
            DiskFreeMin::Percent(p) => (u64::from(p) * 100, Free::BasisPoints),
        };
        let times = |num: u64, den: u64| make(mul_div(value, num, den));
        Disk {
            refuse: times(1, 1),
            collection_stop: times(4, 3),
            history_stop: times(5, 3),
            alert: times(2, 1),
        }
    }
}

/// What the collect share holds (docs/spec/flow.md#permits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Collect {
    /// The sockets the share holds after the message pool, the dedupe map, working memory and the pool floor.
    pub(crate) socket_room: u64,
    pub(crate) live: u64,
    pub(crate) history_pool: u64,
    pub(crate) events_per_day: u64,
    pub(crate) map_bytes: u64,
    /// The share less the sockets, the message pool, the map and working memory: the pools and the open windows.
    pub(crate) rest: u64,
    pub(crate) live_bytes: u64,
    pub(crate) history_cap: u64,
    pub(crate) cold_total: u64,
}

impl Collect {
    pub(crate) fn sockets(&self) -> u64 {
        self.live + self.history_pool
    }

    /// `share`: the collect share; `bandwidth`: bytes a second, `None` for no limit.
    pub(crate) fn of(
        share: u64,
        relays: u64,
        events_per_day: u64,
        bandwidth: Option<u64>,
        connections: Connections,
    ) -> Collect {
        let map_bytes = map(events_per_day);
        let socket_room = room(share, map_bytes);
        let mut live = relays.min(socket_room.saturating_sub(HISTORY_FLOOR));
        let mut history_pool = relays
            .min(history_wanted(bandwidth))
            .min(socket_room - live);
        // A cap takes from the history pool first, down to the floor, then from live.
        if let Connections::Fixed(n) = connections
            && n < live + history_pool
        {
            let cut = live + history_pool - n;
            history_pool = history_pool
                .saturating_sub(cut)
                .max(history_pool.min(HISTORY_FLOOR))
                .min(n);
            live = n - history_pool;
        }
        let rest = share
            .saturating_sub((live + history_pool).saturating_mul(SOCKET))
            .saturating_sub(MESSAGE_POOL + map_bytes + WORKING_MEMORY);
        Collect {
            socket_room,
            live,
            history_pool,
            events_per_day,
            map_bytes,
            rest,
            live_bytes: (rest / 64).max(LIVE_POOL_MIN),
            history_cap: (rest / 8).min(HISTORY_CAP_MAX),
            cold_total: (rest / 8).min(COLD_TOTAL_MAX),
        }
    }
}

/// The memory split of docs/spec/config.md#shares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Split {
    pub(crate) fixed: u64,
    pub(crate) clickhouse: u64,
    pub(crate) collect: u64,
    pub(crate) serve: u64,
    pub(crate) postgres: u64,
}

impl Split {
    pub(crate) fn of(memory: u64) -> Split {
        let fixed = CENSUS + MAINTAIN;
        let rest = memory.saturating_sub(fixed);
        let [clickhouse, collect, serve, postgres] = SHARES.map(|p| mul_div(rest, p, 100));
        Split {
            fixed,
            clickhouse,
            collect,
            serve,
            postgres,
        }
    }
}

/// The events a day of the map for `relays` listed URLs (an upper bound, see `FIRST_LINE_RATE`).
pub(crate) fn events_per_day(relays: u64) -> u64 {
    relays.saturating_mul(FIRST_LINE_RATE).min(NETWORK_RATE)
}

/// The live bytes of a month at the bound of `events_per_day`: each relay sends at most the copies of the first line,
/// all of them at most 9.69 copies of each event of the network (estimate).
pub(crate) fn live_month(relays: u64) -> u64 {
    let copies = relays.saturating_mul(FIRST_LINE_RATE).min(mul_div(
        NETWORK_RATE,
        COPIES_PER_EVENT_X100,
        100,
    ));
    mul_div(copies.saturating_mul(COPY_BYTES), DAYS_A_MONTH_X10, 10)
}

/// The history sockets that `bandwidth` can feed: 80 per MB/s; no limit feeds one per relay.
pub(crate) fn history_wanted(bandwidth: Option<u64>) -> u64 {
    bandwidth.map_or(u64::MAX, |b| mul_div(b, HISTORY_PER_MBS, MB))
}

/// The sockets that give every listed relay a live socket and the full history pool, at least the floor.
pub(crate) fn sockets_needed(relays: u64, bandwidth: Option<u64>) -> u64 {
    relays.saturating_add(HISTORY_FLOOR.max(relays.min(history_wanted(bandwidth))))
}

fn map(events_per_day: u64) -> u64 {
    MAP_DAYS
        .saturating_mul(events_per_day)
        .saturating_mul(MAP_ENTRY)
}

/// What the collect share holds besides the sockets.
pub(crate) fn fixed_parts(map_bytes: u64) -> u64 {
    MESSAGE_POOL + map_bytes + WORKING_MEMORY + POOL_FLOOR
}

/// (collect share − message pool − dedupe map − working memory − pool floor) ÷ R.
pub(crate) fn room(share: u64, map_bytes: u64) -> u64 {
    share.saturating_sub(fixed_parts(map_bytes)) / SOCKET
}

/// The socket room of `relays` listed URLs at the bound rate.
pub(crate) fn room_for(share: u64, relays: u64) -> u64 {
    room(share, map(events_per_day(relays)))
}

/// The memory whose collect share holds `sockets` and the fixed parts of `relays`, in whole GB, rounded up: the share
/// is 28% of what the helper roles leave.
pub(crate) fn memory_for(sockets: u64, relays: u64) -> u64 {
    let needs = sockets
        .saturating_mul(SOCKET)
        .saturating_add(fixed_parts(map(events_per_day(relays))));
    needs
        .saturating_mul(100)
        .div_ceil(SHARES[1])
        .saturating_add(CENSUS + MAINTAIN)
        .div_ceil(GB)
}

/// `value × num ÷ den` without overflow: u128 holds the product.
fn mul_div(value: u64, num: u64, den: u64) -> u64 {
    u64::try_from(u128::from(value) * u128::from(num) / u128::from(den)).unwrap_or(u64::MAX)
}
