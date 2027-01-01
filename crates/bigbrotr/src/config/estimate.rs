//! What the answers of a file take on the disk (docs/spec/deploy.md#sizing): the bytes of an event, of a month and of
//! history, and the time until history stops. `init` and `config check` print these numbers, so both have one
//! arithmetic. The inputs are the header of the seed list; it is measured at the default levels, so the bytes of the
//! other levels and of a sighting are the coefficients of that section.

use std::sync::LazyLock;

use bigbrotr_core::Level;
use bigbrotr_store::disk::{PartitionSize, auto_value, thresholds};
use bigbrotr_store::ops::backup::manifest::KEEP_DAYS;
use schemars::JsonSchema;
use serde::Serialize;

use super::derived::mul_div;
use super::kinds::{Kinds, SearchKinds, rank};
use super::seeds::{Bytes, Group, LARGE, PPM, Seeds};
use super::{Config, DiskFreeMin, GB, Layout, Load, Window, whole_gb};
use crate::date::Date;
use crate::render::form::{about_bytes, range};

/// The `events` row of an event without its content, and with none but its id, author, kind and time.
const LEAN: u64 = 169;
const META: u64 = 42;
/// The content of an event of the encrypted group: 165 B per event of all kinds, 9.8 % of which are of the group.
const CIPHERTEXT: u64 = 1684;
/// Tenths of a byte of one sighting row.
const SIGHTING_TENTHS: u64 = 69;
/// What the locators take less for an event at `meta`.
const META_LOCATORS: u64 = 37;
/// The events of the whole network that history asks for, and the relays that hold each of them.
const HISTORY_EVENTS: u64 = 1_400_000_000;
const HISTORY_COPIES: u64 = 35;
/// The newest profiles, contact lists and relay lists among the events of history, in millionths
/// (docs/spec/collect.md#present-state). Those from before a `since` are counted as all of them.
const PRESENT: u64 = 90_000;
/// A copy on the wire, and one of NIP-77: its id (docs/spec/collect.md#traffic).
pub(super) const COPY: u64 = 2_500;
const ID: u64 = 64;
/// The days that the history of the whole network takes, by the least `bandwidth` of each range: the simulation of
/// docs/spec/deploy.md#history-days, the one estimate that the seed list does not hold.
const DAYS: [(u64, [u64; 2]); 2] = [(20_000_000, [18, 30]), (0, [20, 33])];
/// Below this `bandwidth` the bytes can take longer than the requests of the largest hosts.
const REQUESTS_SET_THE_END: u64 = 5_000_000;
/// The deletion and vanish requests, which a file has at `full` also where it stores less of the other kinds.
const REQUESTS: [u16; 2] = [5, 62];
/// The share of the deletion requests in the events of the network, in millionths; there is one vanish request for
/// 33,000 of them. The tenths of a byte that one takes in `events` with its content, of which it has 0.4 B.
const REQUEST_SHARE: u64 = 39_400;
const REQUEST_TENTHS: u64 = 1_694;

/// The bytes of a stored event. Sums are kept in millionths of a byte: a share is in millionths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PerEvent {
    /// The share of each group in the events of the network, in millionths, in the order of `Group::ALL`.
    pub(crate) share: [u64; 4],
    /// The bytes of the `events` rows of each group per event of it; 0 for a group that is not stored.
    pub(crate) groups: [u64; 4],
    /// The part of them that is large content (`LARGE`): 0 with a `content_max` that leaves it out.
    pub(crate) large: [u64; 4],
    /// Only a part of the kinds of a group is stored at the level that the whole group counts with, so every number of
    /// the disk is an upper bound: the header has no share of a single kind.
    pub(crate) at_most: bool,
    /// The stored part of the events, in millionths.
    stored: u64,
    rows: u64,
    /// The sightings of an event, whether the file keeps them or not.
    sightings: u64,
    total: u64,
    /// The large content of a stored event.
    of_large: u64,
}

impl PerEvent {
    fn of(bytes: &Bytes, seeds: &Seeds, config: &Config, load: &Load) -> PerEvent {
        let (levels, at_most) = levels(&config.kinds);
        let is_limited = (config.kinds.content_max).is_some_and(|most| most <= LARGE);
        let (mut groups, mut large) = ([0; 4], [0; 4]);
        let (mut stored, mut rows, mut meta, mut of_large) = (0, 0, 0, 0);
        for (i, level) in levels.into_iter().enumerate() {
            let (share, measured) = (bytes.share[i], bytes.events[i]);
            groups[i] = match level {
                Level::Full if Group::ALL[i] == Group::Encrypted => measured + CIPHERTEXT,
                Level::Lean if Group::ALL[i] == Group::Encrypted => measured,
                Level::Full => measured,
                Level::Lean => measured.min(LEAN),
                Level::Meta => measured.min(META),
                Level::Skip => continue,
            };
            if level == Level::Full {
                if is_limited {
                    groups[i] -= bytes.large[i];
                } else {
                    large[i] = bytes.large[i];
                }
            }
            of_large += share * large[i];
            stored += share;
            rows += share * groups[i];
            meta += if level == Level::Meta { share } else { 0 };
        }
        if let Some((i, share)) = requests_apart(&config.kinds, &levels, bytes) {
            if levels[i] == Level::Skip {
                stored += share;
            }
            rows -= share * groups[i];
            meta -= if levels[i] == Level::Meta { share } else { 0 };
            if config.kinds.level(REQUESTS[0]) == Level::Meta {
                rows += share * META;
                meta += share;
            } else {
                rows += share * REQUEST_TENTHS / 10;
            }
        }
        // Per event of the groups that `shares` covers. The shares of the header are rounded, so the four miss 1 by a
        // little: a sum over all of them is divided by theirs, as a sum over the stored ones is.
        let per_event = |sum: u64, shares: u64| {
            if shares == 0 {
                0
            } else {
                mul_div(sum, PPM, shares)
            }
        };
        let all: u64 = bytes.share.iter().sum();
        let of_stored = |sum: u64| per_event(sum, stored);
        let sightings = |relays: u64| relays * SIGHTING_TENTHS / 10;
        let measured: u64 = bytes
            .share
            .iter()
            .zip(bytes.events)
            .map(|(s, b)| s * b)
            .sum();
        let rows = of_stored(rows);
        let relays = mul_div(load.copies_per_day, PPM, load.events_per_day.max(1));
        let in_header = sightings(seeds.relays_per_event);
        let sightings = sightings(relays);
        let total = if stored == 0 {
            0
        } else {
            // The total of the header with what the answers change of it: its rows and its sightings go, those of the
            // file come. So answers that change nothing give the number of the header.
            let seen = if config.provenance { sightings } else { 0 };
            (bytes.total * PPM + rows + seen).saturating_sub(
                per_event(measured, all) + in_header + of_stored(meta * META_LOCATORS),
            )
        };
        PerEvent {
            share: bytes.share,
            groups,
            large,
            at_most,
            stored: per_event(stored, all),
            rows,
            sightings,
            total,
            of_large: of_stored(of_large),
        }
    }

    /// The whole record without the large content, in bytes: the low end of the estimate, and `total` the high one.
    pub(crate) fn low(&self) -> u64 {
        whole(self.total.saturating_sub(self.of_large))
    }

    /// The whole record, in bytes.
    pub(crate) fn total(&self) -> u64 {
        whole(self.total)
    }

    /// What `provenance = "off"` saves, in bytes.
    pub(crate) fn sightings(&self) -> u64 {
        whole(self.sightings)
    }

    /// `events` received events, as stored bytes at `each` millionths of a byte.
    fn bytes(&self, events: u64, each: u64) -> u64 {
        mul_div(mul_div(events, self.stored, PPM), each, PPM)
    }
}

/// Millionths of a byte as whole bytes.
fn whole(millionths: u64) -> u64 {
    (millionths + PPM / 2) / PPM
}

/// The first kind of each run in which every kind is of one group, and is one of `REQUESTS` or is none.
static FIRSTS: LazyLock<Vec<u16>> = LazyLock::new(|| {
    let is = |kind: u16| (Group::of(kind), REQUESTS.contains(&kind));
    let all = (0..=u16::MAX)
        .map(|kind| (kind, is(kind)))
        .collect::<Vec<_>>();
    all.chunk_by(|a, b| a.1 == b.1)
        .map(|run| run[0].0)
        .collect()
});

/// The level that each group counts with, the highest of its kinds, and whether a kind of a stored group has a lower
/// one. The requests count here only in a file that keeps nothing else (`requests_apart`).
fn levels(kinds: &Kinds) -> ([Level; 4], bool) {
    // Where a run of `FIRSTS` and a run of one level meet, their kinds are all alike, and the first of them is the first
    // of one of the two: these kinds stand for all 65,536.
    let of_levels = kinds.policy().runs().map(|(run, _)| *run.start());
    let firsts: Vec<u16> = FIRSTS.iter().copied().chain(of_levels).collect();
    let highest = |counts: &dyn Fn(u16) -> bool| {
        let (mut top, mut low) = ([Level::Skip; 4], [Level::Full; 4]);
        for kind in firsts.iter().copied().filter(|k| counts(*k)) {
            let Some(i) = Group::of(kind).and_then(|g| Group::ALL.iter().position(|a| *a == g))
            else {
                continue;
            };
            let level = kinds.level(kind);
            if rank(level) > rank(top[i]) {
                top[i] = level;
            }
            if rank(level) < rank(low[i]) {
                low[i] = level;
            }
        }
        (top, top != low)
    };
    match highest(&|k| !REQUESTS.contains(&k)) {
        ([Level::Skip, Level::Skip, Level::Skip, Level::Skip], _) => highest(&|_| true),
        most => most,
    }
}

/// The place of the group of the deletion requests, and their share, when the file stores more of them than the group
/// counts with.
fn requests_apart(kinds: &Kinds, levels: &[Level; 4], bytes: &Bytes) -> Option<(usize, u64)> {
    let [deletion, _] = REQUESTS;
    let group = Group::of(deletion)?;
    let i = Group::ALL.iter().position(|a| *a == group)?;
    let is_apart = rank(kinds.level(deletion)) > rank(levels[i]);
    is_apart.then(|| (i, REQUEST_SHARE.min(bytes.share[i])))
}

/// What the record takes on the disk. Only for relays whose rate the seed list knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Disk {
    /// The growth in a month of 30.4 days.
    pub(crate) month: u64,
    /// The stored events of history and their bytes, once.
    pub(crate) history_events: u64,
    pub(crate) history: u64,
    /// The bytes of `history` from before `since`.
    pub(crate) present: u64,
    /// The large content in `month` and in `history`: the low end of each is without it.
    pub(crate) large_month: u64,
    pub(crate) large_history: u64,
    /// The same two of the text index beside the record; 0 with search off, or with no bytes of text in the seed list.
    pub(crate) index_month: u64,
    pub(crate) index_history: u64,
    /// The free space at which inserts are refused and the one at which history stops, when the largest month is a
    /// month of these events. A percent of the volume counts as `"auto"`: the volume is not known here.
    pub(crate) refuse: u64,
    pub(crate) guard: u64,
}

impl Disk {
    // docs/spec/deploy.md#target-room.
    /// What a backup target holds once history ended: the record, and the versions that the months in hand had in the
    /// `days` that a backup is kept, 1.3 times a month for each 35 of them.
    pub(crate) fn backup_target(&self, days: u32) -> u64 {
        let versions = mul_div(self.month, 13 * u64::from(days), 10 * u64::from(KEEP_DAYS));
        self.history.saturating_add(versions)
    }

    fn of(
        per: &PerEvent,
        seeds: &Seeds,
        load: &Load,
        config: &Config,
        today: Date,
        text: Option<&Text>,
    ) -> Disk {
        let index = |of: fn(&Text) -> u64| text.map_or(0, |text| index_bytes(of(text)));
        let index_month = index(|text| text.month);
        let month = month_events(load.events_per_day);
        let events = history_events(seeds, load, config, today);
        let present = present_events(seeds, load, config, today);
        let partition = PartitionSize {
            table: "events".into(),
            partition: String::new(),
            parts: 1,
            rows: month,
            bytes: per.bytes(month, per.rows) + index_month,
            record: true,
        };
        // A whole GB: the sizes under it are estimates.
        let auto = auto_value(&[partition]).div_ceil(GB) * GB;
        let refuse = match config.disk_free_min {
            DiskFreeMin::Bytes(written) => written,
            DiskFreeMin::Auto | DiskFreeMin::Percent(_) => auto,
        };
        Disk {
            month: per.bytes(month, per.total),
            history_events: mul_div(events, per.stored, PPM),
            history: per.bytes(events, per.total),
            present: per.bytes(present, per.total),
            large_month: per.bytes(month, per.of_large),
            large_history: per.bytes(events, per.of_large),
            index_month,
            index_history: index(|text| text.history),
            refuse,
            guard: thresholds(refuse).history,
        }
    }

    /// The size that `init` proposes for `keep` with `free` bytes: twice the history guard stays free
    /// (docs/spec/config.md#keep). `None`: history does not reach the guard within 3 months, or the disk is too small
    /// for a size.
    pub(crate) fn keep(&self, free: u64) -> Option<u64> {
        const STEP: u64 = 10 * GB;
        if self.months(free).is_some_and(|months| months >= 3) {
            return None;
        }
        let size = free.saturating_sub(self.guard.saturating_mul(2)) / STEP * STEP;
        (size > 0).then_some(size)
    }

    /// What history takes with its text index.
    pub(crate) fn once(&self) -> u64 {
        self.history.saturating_add(self.index_history)
    }

    /// The months until history stops on a disk with `free` bytes, after the bytes of history; `None` when history
    /// itself does not fit.
    pub(crate) fn months(&self, free: u64) -> Option<u64> {
        let left = free.checked_sub(self.once().saturating_add(self.guard))?;
        let month = self.month + self.index_month;
        Some(left.checked_div(month).unwrap_or(u64::MAX))
    }
}

/// A row of the table of docs/spec/config.md#search-cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IndexRow {
    /// The most text in one part of `events`, uncompressed.
    pub(crate) text: u64,
    /// The memory of the text index for such a part.
    pub(crate) index: u64,
}

impl IndexRow {
    pub(crate) const TABLE: [IndexRow; 2] = [
        IndexRow {
            text: 48 * GB,
            index: 65 * GB / 100,
        },
        IndexRow {
            text: 238 * GB,
            index: 214 * GB / 100,
        },
    ];

    /// The row for a part with `text` bytes. More text than the last row has is not measured: that row is the least.
    pub(crate) fn of(text: u64) -> IndexRow {
        let row = Self::TABLE.into_iter().find(|row| text <= row.text);
        row.unwrap_or(Self::TABLE[1])
    }

    /// The ClickHouse part that holds it, twice the memory of the index: ClickHouse limits itself below its container,
    /// and inserts, queries and other merges share the engine.
    pub(crate) fn part(&self) -> u64 {
        2 * self.index
    }

    /// The `memory` with that part, in whole GB; `None` where the file sets the part below it.
    pub(crate) fn memory(&self, layout: &Layout) -> Option<u64> {
        layout.holding(self.part(), 0).map(whole_gb)
    }
}

/// The `memory` that holds the text index when a month of `events_per_day` is the largest part; 0 with no text.
pub(crate) fn index_need(events_per_day: u64, text_per_event: u64, layout: &Layout) -> u64 {
    match month_events(events_per_day).saturating_mul(text_per_event) {
        0 => 0,
        text => IndexRow::of(text).memory(layout).unwrap_or(0),
    }
}

/// The events of a month of 30.4 days.
fn month_events(events_per_day: u64) -> u64 {
    mul_div(events_per_day, 304, 10)
}

/// What the search takes on the disk for `content` compressed bytes of text: the column `search_text`, and its index.
pub(crate) fn index_bytes(content: u64) -> u64 {
    mul_div(content, 204, 100)
}

/// The text of the kinds of the search, by the header of the seed list (docs/spec/config.md#search-cost).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Text {
    /// The compressed text of history, once, and of a month.
    pub(crate) history: u64,
    pub(crate) month: u64,
    /// The text of a month, uncompressed: the largest part of a new archive.
    pub(crate) largest: u64,
    /// The text of a received event, uncompressed.
    pub(crate) per_event: u64,
    /// An upper bound: the header knows no share of the listed kinds, so the numbers are those of every kind, or the
    /// events are one (`Load::at_most`).
    pub(crate) at_most: bool,
}

/// `Err`: the header has no bytes of text, or a listed relay is not on the seed list.
pub(super) fn text(
    config: &Config,
    load: &Load,
    today: Date,
    seeds: &Seeds,
) -> Result<Text, String> {
    let is_readable = config.search.kinds == SearchKinds::Text;
    let header = if is_readable {
        &seeds.text
    } else {
        &seeds.text_all
    };
    let [plain, compressed] = header.clone()?;
    let shares = seeds.bytes.as_ref()?.share;
    if !load.known {
        return Err("unknown until 24 h of collection".into());
    }
    // The header is measured at the default levels: the content of every group but the encrypted one.
    let (levels, _) = levels(&config.kinds);
    let (mut with, mut full, mut cipher) = (0, 0, 0);
    for ((group, level), share) in Group::ALL.into_iter().zip(levels).zip(shares) {
        let is_full = if level == Level::Full { share } else { 0 };
        if group == Group::Encrypted {
            // No ciphertext is text.
            cipher = if is_readable {
                0
            } else {
                mul_div(CIPHERTEXT, is_full, PPM)
            };
        } else {
            with += share;
            full += is_full;
        }
    }
    let received = |stored: u64| mul_div(stored, full, with.max(1)) + cipher;
    let (plain, compressed) = (received(plain), received(compressed));
    let month = month_events(load.events_per_day);
    let history = history_events(seeds, load, config, today);
    Ok(Text {
        history: history.saturating_mul(compressed),
        month: month.saturating_mul(compressed),
        largest: month.saturating_mul(plain),
        per_event: plain,
        at_most: matches!(config.search.kinds, SearchKinds::List(_)) || load.at_most,
    })
}

/// The estimate of a checked file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Estimate {
    pub(crate) per_event: PerEvent,
    /// `None`: a listed relay is not on the seed list, so nothing gives its rate before it is collected.
    pub(crate) disk: Option<Disk>,
}

/// The history events of these relays, from the first month on.
fn all_history(seeds: &Seeds, load: &Load) -> u64 {
    let network = seeds.network_rate.max(1);
    mul_div(HISTORY_EVENTS, load.events_per_day, network)
}

/// Those of them that history asks for: of every kind from `since` on, and the present state of people from before it.
fn history_events(seeds: &Seeds, load: &Load, config: &Config, today: Date) -> u64 {
    events_since(seeds, load, config, today) + present_events(seeds, load, config, today)
}

fn events_since(seeds: &Seeds, load: &Load, config: &Config, today: Date) -> u64 {
    let all = all_history(seeds, load);
    match config.asks(today) {
        Window::All => all,
        Window::LiveOnly => 0,
        Window::From(day) => {
            let days = u64::try_from(today.days() - day.days()).unwrap_or(0);
            load.events_per_day.saturating_mul(days).min(all)
        }
    }
}

fn present_events(seeds: &Seeds, load: &Load, config: &Config, today: Date) -> u64 {
    let is_asked = matches!(config.asks(today), Window::From(_));
    if !is_asked || config.kinds.policy().below_since().is_empty() {
        return 0;
    }
    let all = all_history(seeds, load);
    let before = all - events_since(seeds, load, config, today);
    before.min(mul_div(all, PRESENT, PPM))
}

// docs/spec/deploy.md#history-days.
/// The download of history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct HistoryDownload {
    /// The most bytes: each copy once, as an id from the relays that serve NIP-77. Two values, for the two NIP-77 shares
    /// of the seed list.
    pub(crate) bytes_low: Option<u64>,
    /// The most bytes at the lower NIP-77 share; null when it is not known.
    pub(crate) bytes_high: Option<u64>,
    /// Why the bytes are `null`.
    pub(crate) bytes_unknown: Option<String>,
    /// The days to the end of history, a part of a day as one.
    pub(crate) days_low: u64,
    /// The days to the end of history at the lower NIP-77 share.
    pub(crate) days_high: u64,
    /// What sets the end.
    pub(crate) cause: Cause,
}

/// What sets the end of history. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Cause {
    /// The request budget of the largest hosts.
    LargestHosts,
    /// `bandwidth` can: it is below the 5MB/s of the simulation.
    Bandwidth,
}

impl HistoryDownload {
    /// `37 to 74 TB`; `None`: the seed list does not say.
    pub(crate) fn size(&self) -> Option<String> {
        Some(range(
            about_bytes(self.bytes_low?),
            about_bytes(self.bytes_high?),
        ))
    }

    /// `at most 37 to 74 TB once, about 20 to 33 days`.
    pub(crate) fn total(&self) -> String {
        let size = match (self.size(), &self.bytes_unknown) {
            (Some(size), _) => format!("at most {size} once"),
            (None, why) => {
                let why = why.as_deref().unwrap_or_default();
                format!("size not known ({why})")
            }
        };
        match (self.days_low, self.days_high) {
            (_, 1) => format!("{size}, at most 1 day"),
            (low, high) if low == high => format!("{size}, about {high} days"),
            (low, high) => format!("{size}, about {low} to {high} days"),
        }
    }
}

/// `None`: no history is asked for, or a listed relay is not on the seed list.
pub(super) fn history_download(
    config: &Config,
    load: &Load,
    today: Date,
    seeds: &Seeds,
) -> Option<HistoryDownload> {
    let events = history_events(seeds, load, config, today);
    // Relays are asked only for the kinds that are stored; with no shares in the header, for all.
    let stored = seeds.bytes.as_ref().map_or(PPM, |bytes| {
        let (levels, _) = levels(&config.kinds);
        let requests = requests_apart(&config.kinds, &levels, bytes)
            .filter(|(i, _)| levels[*i] == Level::Skip)
            .map_or(0, |(_, share)| share);
        let stored = levels.iter().zip(bytes.share);
        let stored = stored.filter(|(level, _)| **level != Level::Skip);
        requests + stored.map(|(_, share)| share).sum::<u64>()
    });
    let events = mul_div(events, stored.min(PPM), PPM);
    if events == 0 || !load.known {
        return None;
    }
    let all = all_history(seeds, load);
    let fastest = config.bandwidth.unwrap_or(u64::MAX);
    let range = DAYS.iter().find(|(least, _)| fastest >= *least);
    let [days_low, days_high] = range.map_or(DAYS[1].1, |(_, days)| *days).map(|days| {
        let part = u128::from(days) * u128::from(events);
        u64::try_from(part.div_ceil(u128::from(all.max(1)))).unwrap_or(u64::MAX)
    });
    // History finds an event on more relays than live, by the same factor for each list, and never on more than it has.
    let relays = mul_div(load.copies_per_day, PPM, load.events_per_day.max(1));
    let relays = mul_div(HISTORY_COPIES * PPM, relays, seeds.relays_per_event.max(1));
    let copies = mul_div(events, relays.min(load.relays.saturating_mul(PPM)), PPM);
    let most = |nip77: u64| mul_div(copies, nip77 * ID + (PPM - nip77) * COPY, PPM);
    let shares = seeds.nip77_share.as_ref().ok();
    Some(HistoryDownload {
        // The more relays serve ids, the fewer bytes.
        bytes_low: shares.map(|[_, high]| most(*high)),
        bytes_high: shares.map(|[low, _]| most(*low)),
        bytes_unknown: seeds.nip77_share.as_ref().err().cloned(),
        days_low,
        days_high,
        cause: if fastest < REQUESTS_SET_THE_END {
            Cause::Bandwidth
        } else {
            Cause::LargestHosts
        },
    })
}

/// `Err` names the line of the header that is missing or wrong.
pub(super) fn estimate(
    config: &Config,
    load: &Load,
    today: Date,
    seeds: &Seeds,
    text: Option<&Text>,
) -> Result<Estimate, String> {
    let per_event = PerEvent::of(seeds.bytes.as_ref()?, seeds, config, load);
    Ok(Estimate {
        per_event,
        disk: load
            .known
            .then(|| Disk::of(&per_event, seeds, load, config, today, text)),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::config::check_tests::{fixture, spec};
    use crate::config::seeds;

    /// The estimates of a file with `relays` and `more` in `[collect]`, and `resources` with the memory.
    fn derived(seeds: &Seeds, collect: &str, resources: &str) -> crate::config::Derived {
        let text = format!("[collect]\n{collect}\n[resources]\nmemory = \"100GB\"\n{resources}\n");
        let today = Date::parse_day("2027-05-12").unwrap();
        let checked = crate::config::check_text(text, today, seeds);
        checked
            .valid
            .unwrap_or_else(|| panic!("{:?}", checked.errors))
            .1
    }

    /// `relays` as the first `n` lines of the seed list.
    fn first(seeds: &Seeds, n: usize) -> String {
        let urls: Vec<&str> = seeds.lines[..n].iter().map(|l| l.url.as_str()).collect();
        format!("relays = {urls:?}")
    }

    /// Property: the level of each group is the highest of its kinds, and a stored group with a lower one is said, also
    /// when one kind alone at the edge of a group or of a rule makes it so. Source of truth: every one of the 65,536
    /// kinds, read here.
    #[test]
    fn levels_are_those_of_every_kind() {
        let sets = [
            "",
            "default = \"meta\"\nkinds = { \"0\" = \"full\", \"65535\" = \"lean\" }",
            "default = \"skip\"\nkinds = { \"5\" = \"full\", \"62\" = \"full\", encrypted = \"skip\" }",
            "default = \"skip\"\nkinds = { \"4-6\" = \"full\", \"63\" = \"meta\", \"445\" = \"full\" }",
            "kinds = { \"19999-30000\" = \"meta\", \"30078\" = \"skip\", replaceable = \"lean\" }",
            "default = \"lean\"\nkinds = { \"335-999\" = \"full\", regular = \"meta\", encrypted = \"full\" }",
        ];
        for set in sets {
            let text = format!(
                "[collect]\nrelays = \"discovered\"\n{set}\n[resources]\nmemory = \"100GB\"\n"
            );
            let seeds = crate::config::check_tests::fixture(3_000_000);
            let checked = crate::config::check_text(text, crate::date::today(), &seeds);
            let kinds = checked
                .valid
                .unwrap_or_else(|| panic!("{:?}", checked.errors))
                .0
                .kinds;
            let of = |group: Group, requests: bool| -> Vec<Level> {
                let mut levels: Vec<Level> = (0..=u16::MAX)
                    .filter(|k| Group::of(*k) == Some(group) && (requests || ![5, 62].contains(k)))
                    .map(|k| kinds.level(k))
                    .collect();
                levels.sort_by_key(|level| std::cmp::Reverse(rank(*level)));
                levels.dedup();
                levels
            };
            let mut all = Group::ALL.map(|group| of(group, false));
            if all.iter().all(|levels| *levels == [Level::Skip]) {
                all = Group::ALL.map(|group| of(group, true));
            }
            let is_mixed = all.iter().any(|levels| levels.len() > 1);
            assert_eq!(
                levels(&kinds),
                (all.map(|levels| levels[0]), is_mixed),
                "{set}"
            );
        }
    }

    /// Property: with the levels that the header was measured at, the bytes of each group and the total are the numbers
    /// of the header, also when its rounded shares miss 1, and every event is stored; an answer that writes a default
    /// out changes nothing, and one that adds a content adds its share alone. Source of truth: the lines of the headers
    /// written here, with shares that sum to 0.999, 1.001 and 1, and 1,684 B of a ciphertext × the share by hand.
    #[test]
    fn the_defaults_give_the_numbers_of_the_header() {
        let with = |share: [&str; 4], events: [u64; 4], total: u64| {
            let text = crate::config::check_tests::seed_list::text(3_000_000);
            let mut lines: Vec<String> = (text.lines())
                .filter(|l| !l.starts_with("# bytes: "))
                .map(str::to_owned)
                .collect();
            let at = (lines.iter().position(|l| !l.starts_with('#'))).unwrap();
            for (i, group) in ["encrypted", "app", "social", "other"].iter().enumerate() {
                let line = format!("# bytes: {group} {} {} 7", share[i], events[i]);
                lines.insert(at, line);
            }
            lines.insert(at, format!("# bytes: total 1 {total}"));
            seeds::parse(&(lines.join("\n") + "\n")).unwrap()
        };
        let estimate = |seeds: &Seeds, more: &str| {
            let collect = format!("relays = \"discovered\"\n{more}");
            derived(seeds, &collect, "").estimate.unwrap()
        };
        // The groups have 627 B per event, of which a thousandth is 0.6 B; the encrypted one is above a usual row with
        // no content. In the last header they are nearly the whole record: that leaves less than the sightings take.
        let events = [180, 5_000, 500, 900];
        for (share, total) in [
            (["0.098", "0.026", "0.764", "0.111"], 760),
            (["0.100", "0.026", "0.764", "0.111"], 760),
            (["0.099", "0.026", "0.764", "0.111"], 760),
            (["0.098", "0.026", "0.764", "0.111"], 640),
        ] {
            let seeds = with(share, events, total);
            let default = estimate(&seeds, "");
            assert_eq!(default.per_event.groups, events, "{share:?}");
            assert_eq!(default.per_event.total(), total, "{share:?}");
            assert_eq!(default.per_event.stored, PPM, "{share:?}");
            for more in [
                "default = \"full\"",
                "provenance = \"all\"",
                "content_max = \"512KiB\"",
                "[collect.kinds]\nencrypted = \"lean\"",
            ] {
                assert_eq!(estimate(&seeds, more), default, "{share:?} {more}");
            }
            let full = estimate(&seeds, "[collect.kinds]\nencrypted = \"full\"").per_event;
            let share: f64 = share[0].parse().unwrap();
            let added = crate::render::form::float(full.total() - total);
            assert!((added - share * 1684.0).abs() < 1.0, "{added}");
        }
    }

    /// Property: a file that stores the other kinds at `meta` or not at all has the deletion requests in its numbers, by
    /// their share of the events, at the level that it gives them; one that stores their group as much has them there.
    /// Source of truth: the share and the bytes of docs/spec/deploy.md#sizing ("The requests"), by hand: 0.0394 of the
    /// events, each 169 B and 0.4 B of content at `full`, 42 B at `meta`, with 37 B of locators less.
    #[test]
    fn the_requests_are_counted_apart() {
        let seeds = fixture(3_000_000);
        let of = |keys: &str| {
            let collect = format!("relays = \"discovered\"\n{keys}");
            let derived = derived(&seeds, &collect, "");
            let per_event = derived.estimate.unwrap().per_event;
            let bytes = |millionths: u64| crate::render::form::float(millionths) / 1e6;
            let download = derived.history_download.unwrap().bytes_low.unwrap();
            (
                bytes(per_event.total),
                per_event.stored,
                crate::render::form::float(download),
            )
        };
        let all_meta = "default = \"meta\"\n[collect.kinds]\nencrypted = \"meta\"\n";
        let (meta, stored, _) = of(all_meta);
        assert_eq!(stored, PPM);
        for (level, more) in [
            ("full", 169.4 - 42.0 + 37.0),
            ("lean", 169.4 - 42.0 + 37.0),
            ("meta", 0.0),
        ] {
            let (with, stored, _) = of(&format!("{all_meta}\"5\" = \"{level}\"\n"));
            assert_eq!(stored, PPM);
            assert!(
                (with - meta - 0.0394 * more).abs() < 0.001,
                "{level}: {with} and {meta}"
            );
        }

        // Beside `lean` bodies only the content is more: 0.4 B a request.
        let all_lean = "default = \"lean\"\n[collect.kinds]\n";
        let [(lean, ..), (with, ..)] =
            ["", "\"5\" = \"full\"\n"].map(|line| of(&format!("{all_lean}{line}")));
        assert!(
            (with - lean - 0.0394 * 0.4).abs() < 0.05,
            "{with} and {lean}"
        );

        let encrypted = "default = \"skip\"\n[collect.kinds]\nencrypted = \"lean\"\n";
        let (_, few, download) = of(encrypted);
        let (_, more, larger) = of(&format!("{encrypted}\"5\" = \"full\"\n"));
        assert_eq!(more - few, 39_400);
        let share = crate::render::form::float(more) / crate::render::form::float(few);
        assert!(
            (larger / download - share).abs() < 0.001,
            "{larger} and {download}"
        );

        let social = "default = \"skip\"\n[collect.kinds]\n\"1\" = \"full\"\n";
        assert_eq!(
            of(social),
            of(&format!("{social}\"5\" = \"full\"\n\"62\" = \"full\"\n"))
        );
    }

    /// Property: a size is proposed for `keep` when history reaches its guard in less than 3 months, or does not fit,
    /// and none from 3 months on, to the byte; twice the guard stays free, in steps of 10 GB, and a disk with no room
    /// for one step gets none. Source of truth: the example of docs/spec/config.md#keep, a 500 GB disk at 3 M events a
    /// day, and its rule.
    #[test]
    fn keep_proposal() {
        let disk = Disk {
            month: 44 * GB,
            history_events: 0,
            history: 673 * GB,
            present: 0,
            large_month: 4 * GB,
            large_history: 63 * GB,
            index_month: 27 * GB,
            index_history: 419 * GB,
            refuse: 64 * GB,
            guard: 107 * GB,
        };
        assert_eq!(disk.keep(500 * GB), Some(280 * GB));
        let three = (673 + 419 + 107 + 3 * (44 + 27)) * GB;
        assert_eq!(disk.keep(three), None);
        assert_eq!(disk.keep(three - 1), Some(1_190 * GB));
        assert_eq!(disk.keep(224 * GB), Some(10 * GB));
        for full in [224 * GB - 1, 214 * GB, 0] {
            assert_eq!(disk.keep(full), None);
        }
        let live_only = Disk {
            history: 0,
            index_history: 0,
            ..disk
        };
        assert_eq!(live_only.keep(500 * GB), None);
    }

    /// Property: the bytes of an event, of a month and of history, the live traffic and the memory equal the rows of
    /// the sizing table. Source of truth: the table of docs/spec/deploy.md#sizing, read from the spec text; its
    /// numbers have two or three digits.
    #[test]
    fn rows_of_the_sizing_table() {
        let spec = spec("deploy.md");
        let table = spec.split("**Per answer.**").nth(1).unwrap();
        let seeds = fixture(3_000_000);
        let mut fast = seeds.clone();
        fast.network_rate = 10_000_000;
        let store = |keys: &str| format!("relays = \"discovered\"\n{keys}");
        let half = "since = \"180 days\"";
        let rows = [
            (&seeds, store("")),
            (&seeds, store("[collect.kinds]\nencrypted = \"full\"")),
            (
                &seeds,
                store("default = \"lean\"\n[collect.kinds]\n\"5\" = \"full\"\n\"62\" = \"full\""),
            ),
            (
                &seeds,
                store(
                    "default = \"meta\"\n[collect.kinds]\nencrypted = \"meta\"\n\"5\" = \"full\"\n\"62\" = \"full\"",
                ),
            ),
            (&seeds, format!("{}\n{half}", first(&seeds, 100))),
            (&seeds, format!("{}\n{half}", first(&seeds, 20))),
            (&fast, store("")),
        ];
        let table: Vec<&str> = table
            .lines()
            .filter(|l| l.starts_with("| "))
            .skip(1)
            .take(rows.len())
            .collect();
        assert_eq!(table.len(), rows.len());
        // The first number of a cell in bytes, and half of its last digit.
        let cell = |line: &str, n: usize| {
            let cell = line.split('|').nth(n).unwrap();
            let cell = cell.split(" = ").last().unwrap();
            let mut words = cell.split_whitespace();
            let (number, unit) = (words.next().unwrap(), words.next().unwrap());
            let unit = match unit {
                "B" => 1.0,
                "GB" => 1e9,
                "TB" => 1e12,
                other => panic!("{other} in {line}"),
            };
            let last = number
                .split_once('.')
                .map_or(1.0, |(_, d)| 0.1_f64.powi(i32::try_from(d.len()).unwrap()));
            (number.parse::<f64>().unwrap() * unit, unit * last / 2.0)
        };
        for (line, (seeds, collect)) in table.into_iter().zip(rows) {
            let derived = derived(seeds, &collect, "");
            let estimate = derived.estimate.unwrap();
            let disk = estimate.disk.unwrap();
            for (n, ours) in [
                (3, estimate.per_event.total()),
                (4, disk.month),
                (5, disk.history),
                (6, derived.load.live_month()),
                (7, derived.need.div_ceil(GB) * GB),
            ] {
                let ((wanted, half), ours) = (cell(line, n), crate::render::form::float(ours));
                assert!(
                    (ours - wanted).abs() <= half * 1.01,
                    "cell {n}: {ours} is not {wanted}: {line}"
                );
            }
            // docs/spec/deploy.md#target-room: the record, and 1.3 times a month for each 35 days of `backups`.
            for (days, tenths) in [(35, 13), (70, 26), (3_500, 1_300)] {
                let need = disk.history + disk.month * tenths / 10;
                assert_eq!(disk.backup_target(days), need, "{days} days: {line}");
            }
        }
    }

    /// Property: the days are the range of the simulation for the bandwidth, the bytes are the mixed row, both follow
    /// the window by its share of the history events, a bandwidth below that of the simulation can set the end, and
    /// with no history there is no download. Source of truth: the sentence of docs/spec/deploy.md#history-days and the
    /// mixed row above it, read from the spec text; the share of 180 days by hand, 540 M of 1.4 G events.
    #[test]
    fn history_download() {
        let spec = spec("deploy.md");
        let sentence = spec.split("<a id=\"history-days\"></a>").nth(1).unwrap();
        let days = |from: &str, to: &str| -> [u64; 2] {
            let text = sentence
                .split(from)
                .nth(1)
                .unwrap()
                .split(to)
                .next()
                .unwrap();
            let days = text.split(" to ").map(|n| n.trim().parse().unwrap());
            days.collect::<Vec<u64>>().try_into().unwrap()
        };
        let slow = days("gives about ", " days to finish");
        let fast = days("at 5 MB/s, and ", " days at 20 MB/s");
        let mixed = spec
            .split("| Mixed: ")
            .nth(1)
            .unwrap()
            .split('|')
            .nth(1)
            .unwrap();
        let mixed: Vec<u64> = mixed
            .trim_end_matches(" TB ")
            .split(" to ")
            .map(|n| n.trim().parse().unwrap())
            .collect();

        let seeds = fixture(3_000_000);
        let all = "relays = \"discovered\"";
        let of =
            |collect: &str, resources: &str| derived(&seeds, collect, resources).history_download;
        let tb = |bytes: Option<u64>| (bytes.unwrap() + 500 * GB) / (1000 * GB);
        for (bandwidth, wanted, cause) in [
            ("", slow, Cause::LargestHosts),
            ("bandwidth = \"5MB/s\"", slow, Cause::LargestHosts),
            ("bandwidth = \"4999KB/s\"", slow, Cause::Bandwidth),
            ("bandwidth = \"2MB/s\"", slow, Cause::Bandwidth),
            ("bandwidth = \"19MB/s\"", slow, Cause::LargestHosts),
            ("bandwidth = \"20MB/s\"", fast, Cause::LargestHosts),
            ("bandwidth = \"0\"", fast, Cause::LargestHosts),
        ] {
            let download = of(all, bandwidth).unwrap();
            assert_eq!(
                [download.days_low, download.days_high],
                wanted,
                "{bandwidth}"
            );
            assert_eq!(download.cause, cause, "{bandwidth}");
            assert_eq!(
                [tb(download.bytes_low), tb(download.bytes_high)],
                mixed[..],
                "{bandwidth}"
            );
        }

        let whole = of(all, "").unwrap();
        let half = of(&format!("{all}\nsince = \"180 days\""), "").unwrap();
        // 180 days of 3 M events, and 9 % of 1.4 G for the present state of people: 666 M. 20 × 0.476 = 9.5 days and
        // 33 × 0.476 = 15.7 days, a part of a day as one.
        assert_eq!([half.days_low, half.days_high], [10, 16]);
        for (half, whole) in [
            (half.bytes_low, whole.bytes_low),
            (half.bytes_high, whole.bytes_high),
        ] {
            let (half, whole) = (half.unwrap(), whole.unwrap());
            assert!(half.abs_diff(whole / 1400 * 666) < GB, "{half} of {whole}");
        }
        let week = of(&format!("{all}\nsince = \"7 days\""), "").unwrap();
        assert_eq!([week.days_low, week.days_high], [3, 4]);
        // From today on: only the present state from before it, where a kind of it is stored.
        let from_today = format!("{all}\nsince = \"2027-05-12\"");
        let present = of(&from_today, "").unwrap();
        assert_eq!([present.days_low, present.days_high], [2, 3]);
        let skips = format!(
            "{from_today}\n[collect.kinds]\n\"0\" = \"skip\"\n\"3\" = \"skip\"\n\"10002\" = \"skip\""
        );
        assert_eq!(of(&skips, ""), None);
        assert_eq!(of(&format!("{all}\nsince = \"none\""), ""), None);
        assert_eq!(of("relays = [\"wss://relay.example.org\"]", ""), None);
        // docs/spec/collect.md#history-asks: the later of `since` and the first month of `keep`, today 2027-05-12.
        let kept = |rest: &str| of(&format!("{all}\n{rest}"), "");
        let four = kept("since = \"2027-01-01\"");
        assert!(four.is_some() && four != kept(""));
        assert_eq!(kept("keep = \"4 months\""), four);
        assert_eq!(kept("keep = \"4 months\"\nsince = \"2024-12-27\""), four);
        let later = "since = \"2027-03-05\"";
        assert_eq!(kept(&format!("keep = \"4 months\"\n{later}")), kept(later));
        assert_eq!(kept("keep = \"900GB\""), kept(""));
        assert_eq!(kept("keep = \"4 months\"\nsince = \"none\""), None);

        // One relay sends each of its events once: 17.8 % of 1.4 G events, 28 % of them by page and the rest by id.
        let one = of(&first(&seeds, 1), "").unwrap();
        let copies = 1_400_000_000 / 1000 * 178;
        assert_eq!(
            one.bytes_low.unwrap(),
            copies / 100 * (28 * 2_500 + 72 * 64)
        );
        assert_eq!([one.days_low, one.days_high], slow);
    }

    /// Property: the bytes come from the two shares of the header: equal shares give one number, no line gives none and
    /// says it, a wrong line names itself, and the days stay. Source of truth: the model of
    /// docs/spec/collect.md#traffic, computed here for 1.4 G events at 35 copies.
    #[test]
    fn history_download_reads_f() {
        let text = crate::config::check_tests::seed_list::text(3_000_000);
        let line = "# nip77_share: 0.41 0.72\n";
        assert!(text.contains(line));
        let of = |line_of_f: &str| {
            let seeds = seeds::parse(&text.replace(line, line_of_f)).unwrap();
            let download = derived(&seeds, "relays = \"discovered\"", "")
                .history_download
                .unwrap();
            assert_eq!([download.days_low, download.days_high], [20, 33]);
            (
                [download.bytes_low, download.bytes_high],
                download.bytes_unknown,
            )
        };
        let copies: u64 = 1_400_000_000 * 35;
        let half = copies / 2 * 64 + copies / 2 * 2_500;
        assert_eq!(of("# nip77_share: 0.5 0.5\n").0, [Some(half); 2]);
        assert_eq!(
            of("# nip77_share: 0 1\n").0,
            [Some(copies * 64), Some(copies * 2_500)]
        );
        assert_eq!(
            of(""),
            ([None; 2], Some("the seed list has no NIP-77 share".into()))
        );
        for wrong in ["0.72 0.41", "0.5", "0.5 1.1", "0.4 0.5 0.6", "x 1"] {
            let none = "line 7 of the seed list is no NIP-77 share".to_owned();
            assert_eq!(
                of(&format!("# nip77_share: {wrong}\n")),
                ([None; 2], Some(none)),
                "{wrong}"
            );
        }
    }
}
