//! What the answers of a file take on the disk (docs/spec/deploy.md#sizing): the bytes of an event, of a month and of
//! history, and the time until history stops. `init` and `config check` print these numbers, so both have one
//! arithmetic. The inputs are the header of the seed list; it is measured at the default levels, so the bytes of the
//! other levels and of a sighting are the coefficients of that section.

use bigbrotr_core::Level;
use bigbrotr_store::disk::{PartitionSize, auto_value, thresholds};

use super::derived::mul_div;
use super::kinds::{Kinds, rank};
use super::seeds::{Bytes, Group, PPM, Seeds};
use super::{Config, GB, Load, Window};
use crate::date::Date;

/// The `events` row of an event without its content, and with none but its id, author, kind and time.
const LEAN: u64 = 169;
const META: u64 = 42;
/// The content of an event of the encrypted group: 165 B per event of all kinds, 9.8 % of which are of the group.
const CIPHERTEXT: u64 = 1684;
/// Tenths of a byte of one sighting row.
const SIGHTING_TENTHS: u64 = 69;
/// What the locators take less for an event at `meta`.
const META_LOCATORS: u64 = 37;
/// The events of the whole network that history asks for.
const HISTORY_EVENTS: u64 = 1_400_000_000;
/// The deletion and vanish requests: a file that keeps few kinds has them too, and they are few events.
const REQUESTS: [u16; 2] = [5, 62];

/// The bytes of a stored event. Sums are kept in millionths of a byte: a share is in millionths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PerEvent {
    /// The share of each group in the events of the network, in millionths, in the order of `Group::ALL`.
    pub(crate) share: [u64; 4],
    /// The bytes of the `events` rows of each group per event of it; 0 for a group that is not stored.
    pub(crate) groups: [u64; 4],
    /// Only a part of the kinds of a group is stored at the level that the whole group counts with, so every number of
    /// the disk is an upper bound: the header has no share of a single kind.
    pub(crate) at_most: bool,
    /// The stored share of the events, in millionths.
    stored: u64,
    rows: u64,
    /// The sightings of an event, whether the file keeps them or not.
    sightings: u64,
    total: u64,
}

impl PerEvent {
    fn of(bytes: &Bytes, seeds: &Seeds, config: &Config, load: &Load) -> PerEvent {
        let (levels, at_most) = levels(&config.kinds);
        let mut groups = [0; 4];
        let (mut stored, mut rows, mut meta) = (0, 0, 0);
        for (i, level) in levels.into_iter().enumerate() {
            let (share, measured) = (bytes.share[i], bytes.events[i]);
            groups[i] = match level {
                Level::Full if Group::ALL[i] == Group::Encrypted => measured + CIPHERTEXT,
                Level::Full => measured,
                Level::Lean => measured.min(LEAN),
                Level::Meta => measured.min(META),
                Level::Skip => continue,
            };
            stored += share;
            rows += share * groups[i];
            meta += if level == Level::Meta { share } else { 0 };
        }
        let of_stored = |sum: u64| {
            if stored == 0 {
                0
            } else {
                mul_div(sum, PPM, stored)
            }
        };
        let sightings = |relays: u64| relays * SIGHTING_TENTHS / 10;
        // What a stored event takes outside `events`: the header has the sum, with the sightings of its registry.
        let measured: u64 = bytes
            .share
            .iter()
            .zip(bytes.events)
            .map(|(s, b)| s * b)
            .sum();
        let other = (bytes.total * PPM)
            .saturating_sub(measured)
            .saturating_sub(sightings(seeds.relays_per_event));
        let rows = of_stored(rows);
        let relays = mul_div(load.copies_per_day, PPM, load.events_per_day.max(1));
        let sightings = sightings(relays);
        let total = if stored == 0 {
            0
        } else {
            let seen = if config.provenance { sightings } else { 0 };
            rows + seen + other.saturating_sub(of_stored(meta * META_LOCATORS))
        };
        PerEvent {
            share: bytes.share,
            groups,
            at_most,
            stored,
            rows,
            sightings,
            total,
        }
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

/// The level that each group counts with, the highest of its kinds, and whether a kind of a stored group has a lower
/// one. The requests count only in a file that keeps nothing else.
fn levels(kinds: &Kinds) -> ([Level; 4], bool) {
    let highest = |counts: &dyn Fn(u16) -> bool| {
        let (mut top, mut low) = ([Level::Skip; 4], [Level::Full; 4]);
        for kind in (0..=u16::MAX).filter(|k| counts(*k)) {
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

/// What the record takes on the disk. Only for relays whose rate the seed list knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Disk {
    /// The growth in a month of 30.4 days.
    pub(crate) month: u64,
    /// The stored events of history and their bytes, once.
    pub(crate) history_events: u64,
    pub(crate) history: u64,
    /// The free space at which history stops, when the largest partition is a month of these events.
    pub(crate) guard: u64,
}

impl Disk {
    fn of(per: &PerEvent, seeds: &Seeds, load: &Load, since: Window, today: Date) -> Disk {
        let month = mul_div(load.events_per_day, 304, 10);
        let all = mul_div(
            HISTORY_EVENTS,
            load.events_per_day,
            seeds.network_rate.max(1),
        );
        let events = match since {
            Window::All => all,
            Window::LiveOnly => 0,
            Window::From(day) => {
                let days = u64::try_from(today.days() - day.days()).unwrap_or(0);
                load.events_per_day.saturating_mul(days).min(all)
            }
        };
        let partition = PartitionSize {
            table: "events".into(),
            partition: String::new(),
            parts: 1,
            bytes: per.bytes(month, per.rows),
            record: true,
        };
        // A whole GB: the sizes under it are estimates.
        let refuse = auto_value(&[partition]).div_ceil(GB) * GB;
        Disk {
            month: per.bytes(month, per.total),
            history_events: mul_div(events, per.stored, PPM),
            history: per.bytes(events, per.total),
            guard: thresholds(refuse).history,
        }
    }

    /// The months until history stops on a disk with `free` bytes, after the bytes of history; `None` when history
    /// itself does not fit.
    pub(crate) fn months(&self, free: u64) -> Option<u64> {
        let left = free.checked_sub(self.history.saturating_add(self.guard))?;
        Some(left.checked_div(self.month).unwrap_or(u64::MAX))
    }
}

/// The estimate of a checked file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Estimate {
    pub(crate) per_event: PerEvent,
    /// `None`: a listed relay is not on the seed list, so nothing gives its rate before it is collected.
    pub(crate) disk: Option<Disk>,
}

/// `Err` names the line of the header that is missing or wrong.
pub(super) fn estimate(
    config: &Config,
    load: &Load,
    today: Date,
    seeds: &Seeds,
) -> Result<Estimate, String> {
    let per_event = PerEvent::of(seeds.bytes.as_ref()?, seeds, config, load);
    let since = config.since.resolve(today);
    Ok(Estimate {
        per_event,
        disk: load
            .known
            .then(|| Disk::of(&per_event, seeds, load, since, today)),
    })
}
