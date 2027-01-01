//! What the settings take of the disk and of the connection, before anything is collected: what `init` and `apply` say.
//! The numbers of an event come from the header of the seed list, which was measured at the default settings; the
//! coefficients here are for what differs from them.

use bigbrotr_core::keep::{Events, Since};
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::disk::{DiskFreeMin, PartitionSize, auto_value, thresholds};

use super::Settings;
use super::events::Window;
use super::fit::{COPY_BYTES, DAYS_A_MONTH_X10, Load, mul_div, of_ppm};
use super::kinds::SearchKinds;
use super::seeds::{Bytes, Group, LARGE, PPM, Seeds};
use super::size::GB;
use crate::date::Date;

/// The `events` row of an event without its content.
const LEAN: u64 = 169;
/// The content of an event of the encrypted group.
const CIPHERTEXT: u64 = 1_684;
/// Tenths of a byte of one sighting row.
const SIGHTING_TENTHS: u64 = 69;
/// The events of the whole network that history asks for, and the relays that hold each of them.
const HISTORY_EVENTS: u64 = 1_400_000_000;
const HISTORY_COPIES: u64 = 35;
/// The newest profiles, contact lists and relay lists among them, in millionths: they are read whatever their age.
const PRESENT: u64 = 90_000;
/// A copy of NIP-77 on the wire: its id.
const ID: u64 = 64;
/// The days that the history of the whole network takes, by the least `bandwidth` of each range (a simulation).
const DAYS: [(u64, [u64; 2]); 2] = [(20_000_000, [18, 30]), (0, [20, 33])];
/// The bytes of the text of events with its index, in hundredths of the compressed text.
const INDEX: u64 = 204;
/// The text in the largest month, uncompressed, and the memory of ClickHouse that holds the index of such a part: twice
/// that of the index, which shares it with inserts and queries.
const INDEX_MEMORY: [(u64, u64); 2] = [(48 * GB, 130 * GB / 100), (u64::MAX, 428 * GB / 100)];

/// The expected disk and traffic. All are estimates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Forecast {
    /// What a month of new events adds, and what the past takes once; each with the index of the search.
    pub(crate) month: u64,
    pub(crate) history: u64,
    /// The part of the search in the two.
    pub(crate) search_month: u64,
    pub(crate) search_history: u64,
    /// The size at which the record stays, by `[keep] events`; `None`: it grows.
    pub(crate) most: Option<u64>,
    /// Below this free room, history stops.
    pub(crate) guard: u64,
    /// The memory of ClickHouse that the index of the search needs; 0 with no search.
    pub(crate) engine: u64,
    /// `None`: nothing of the past is read.
    pub(crate) download: Option<Download>,
}

/// The reading of the past.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Download {
    /// At most; `None`: the seed list does not say.
    pub(crate) bytes: Option<[u64; 2]>,
    pub(crate) days: [u64; 2],
}

impl Forecast {
    /// `None`: a relay is not on the seed list, or there is none, so nothing is known before it is read.
    pub(crate) fn of(
        settings: &Settings,
        load: &Load,
        seeds: &Seeds,
        today: Date,
    ) -> Option<Forecast> {
        if !load.known || load.events_per_day == 0 {
            return None;
        }
        let bytes = seeds.bytes.as_ref().ok()?;
        let levels = Group::ALL.map(|group| highest(settings, group));
        let (stored, each) = event(settings, bytes, &levels, load, seeds)?;
        let text = text(settings, bytes, &levels, seeds).unwrap_or([0, 0]);

        let month = mul_div(load.events_per_day, DAYS_A_MONTH_X10, 10);
        let history = history(settings, load, seeds, today);
        let take = |events: u64, each: u64| mul_div(of_ppm(events, stored), each, PPM);
        let index = |events: u64| mul_div(events.saturating_mul(text[1]), INDEX, 100);

        let one_month = take(month, each) + index(month);
        let partition = PartitionSize {
            table: "events".into(),
            partition: String::new(),
            parts: 1,
            rows: month,
            bytes: one_month,
            record: true,
        };
        let refuse = match settings.machine.disk_free {
            DiskFreeMin::Bytes(set) => set,
            _ => auto_value(&[partition]),
        };
        let largest = month.saturating_mul(text[0]);
        let engine = INDEX_MEMORY.iter().find(|(most, _)| largest <= *most);
        Some(Forecast {
            month: one_month,
            history: take(history, each) + index(history),
            search_month: index(month),
            search_history: index(history),
            most: match settings.keep.events {
                Events::Size(bytes) => Some(bytes),
                Events::Since(Since::Months(n)) => Some(one_month.saturating_mul(u64::from(n) + 1)),
                _ => None,
            },
            guard: thresholds(refuse).history,
            engine: match engine {
                Some((_, memory)) if largest > 0 => *memory,
                _ => 0,
            },
            download: (history > 0)
                .then(|| download(settings, load, seeds, of_ppm(history, stored))),
        })
    }

    /// The months until a disk with `free` bytes is full, after the past is in it; `None`: the past does not fit.
    /// `u64::MAX`: it never is.
    pub(crate) fn months(&self, free: u64) -> Option<u64> {
        let room = free.checked_sub(self.guard)?;
        if self.most.is_some_and(|most| most <= room) {
            return Some(u64::MAX);
        }
        let left = room.checked_sub(self.history)?;
        Some(left.checked_div(self.month).unwrap_or(u64::MAX))
    }

    /// The size for `[keep] events` on a disk with `free` bytes, in steps of 10 GB: twice the guard stays free.
    /// `None`: no step fits.
    pub(crate) fn fitting(&self, free: u64) -> Option<u64> {
        const STEP: u64 = 10 * GB;
        let size = free.saturating_sub(self.guard.saturating_mul(2)) / STEP * STEP;
        (size > 0).then_some(size)
    }

    /// What a backup target holds: the record, and beside it the days of the last 90 nights, which stay until each month
    /// was saved after them.
    pub(crate) fn backup(&self) -> u64 {
        let record = self
            .most
            .unwrap_or(self.history)
            .min(self.history.max(self.month));
        record.saturating_add(self.month.saturating_mul(3))
    }
}

/// The level that `group` counts with: the highest of its kinds, since the header has no share of a single kind.
fn highest(settings: &Settings, group: Group) -> Level {
    let of_group = (0..=u16::MAX).filter(|kind| Group::of(*kind) == Some(group));
    let mut levels: Vec<Level> = of_group.map(|k| settings.keep.kinds.level(k)).collect();
    levels.dedup();
    let has = |level: Level| levels.contains(&level);
    match () {
        () if has(Level::Full) => Level::Full,
        () if has(Level::Lean) => Level::Lean,
        () => Level::Skip,
    }
}

/// The share of the events that is stored, in millionths, and what one of them takes on the disk, in millionths of a
/// byte: the total of the header, less its rows and its sightings, and with those of these settings.
fn event(
    settings: &Settings,
    bytes: &Bytes,
    levels: &[Level; 4],
    load: &Load,
    seeds: &Seeds,
) -> Option<(u64, u64)> {
    let is_short = settings
        .keep
        .text_max
        .0
        .is_some_and(|most| most <= u64::from(LARGE));
    let (mut all, mut measured, mut stored, mut rows) = (0, 0, 0, 0);
    for (i, group) in Group::ALL.into_iter().enumerate() {
        let (share, row) = (bytes.share[i], bytes.events[i]);
        all += share;
        measured += share * row;
        let ours = match (levels[i], group) {
            (Level::Skip, _) => continue,
            (Level::Full, Group::Encrypted) => row + CIPHERTEXT,
            (Level::Full, _) if is_short => row - bytes.large[i],
            (Level::Full, _) | (_, Group::Encrypted) => row,
            _ => row.min(LEAN),
        };
        stored += share;
        rows += share * ours;
    }
    let sightings = |relays: u64| relays.saturating_mul(SIGHTING_TENTHS) / 10;
    let relays = mul_div(load.copies_per_day, PPM, load.events_per_day.max(1));
    let of_header = mul_div(measured, PPM, all.max(1)) + sightings(seeds.relays_per_event);
    let ours = mul_div(rows, PPM, (stored > 0).then_some(stored)?) + sightings(relays);
    let each = (bytes.total * PPM + ours).saturating_sub(of_header);
    Some((mul_div(stored, PPM, all), each))
}

/// The text that the search reads in a received event, in bytes: uncompressed and compressed.
fn text(
    settings: &Settings,
    bytes: &Bytes,
    levels: &[Level; 4],
    seeds: &Seeds,
) -> Option<[u64; 2]> {
    let header = match settings.search.kinds {
        SearchKinds::None => return None,
        SearchKinds::Text => &seeds.text,
        SearchKinds::All | SearchKinds::List(_) => &seeds.text_all,
    };
    // The header counts the text of every group but the encrypted one.
    let (mut all, mut whole) = (0, 0);
    for i in 1..Group::ALL.len() {
        all += bytes.share[i];
        whole += if levels[i] == Level::Full {
            bytes.share[i]
        } else {
            0
        };
    }
    let header = header.as_ref().ok()?;
    Some(header.map(|bytes| mul_div(bytes, whole, all.max(1))))
}

/// The events of the past that are asked for.
fn history(settings: &Settings, load: &Load, seeds: &Seeds, today: Date) -> u64 {
    let all = mul_div(
        HISTORY_EVENTS,
        load.events_per_day,
        seeds.network_rate.max(1),
    );
    match settings.keep.window(today) {
        Window::All => all,
        Window::LiveOnly => 0,
        Window::From(day) => {
            let days = u64::try_from(today.days() - day.days()).unwrap_or(0);
            let since = load.events_per_day.saturating_mul(days).min(all);
            // Requests to vanish are read below the first day too; they are too few to count.
            let asked = settings.keep.kinds.policy().below_since();
            let present = match asked.iter().any(|kind| *kind != Kind(62)) {
                true => of_ppm(all, PRESENT),
                false => 0,
            };
            since + (all - since).min(present)
        }
    }
}

fn download(settings: &Settings, load: &Load, seeds: &Seeds, events: u64) -> Download {
    let all = mul_div(
        HISTORY_EVENTS,
        load.events_per_day,
        seeds.network_rate.max(1),
    );
    let fastest = settings.machine.bandwidth.0.unwrap_or(u64::MAX);
    let days = DAYS.iter().find(|(least, _)| fastest >= *least);
    let part = |days: u64| mul_div(days, events, all.max(1)) + 1;
    // History finds an event on more relays than live, by the same factor for each list, and never on more than it has.
    let relays = mul_div(load.copies_per_day, PPM, load.events_per_day.max(1));
    let relays = mul_div(HISTORY_COPIES * PPM, relays, seeds.relays_per_event.max(1));
    let copies = of_ppm(events, relays.min(load.relays.saturating_mul(PPM)));
    let most = |nip77: u64| mul_div(copies, nip77 * ID + (PPM - nip77) * COPY_BYTES, PPM);
    Download {
        // The more relays serve ids, the fewer bytes.
        bytes: (seeds.nip77_share.as_ref().ok()).map(|[low, high]| [most(*high), most(*low)]),
        days: days.map_or(DAYS[1].1, |(_, days)| *days).map(part),
    }
}
