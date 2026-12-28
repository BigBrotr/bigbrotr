//! Which relays are live under `transfer_per_month` (docs/spec/flow.md#live-cap). Pure: collect gives it what it
//! measured of each relay, and `config check` what the seed list says.

use std::collections::BTreeSet;

use bigbrotr_core::num::float;
use bigbrotr_core::{Class, RelayId};

use super::derived::{COPY_BYTES, DAYS_A_MONTH_X10};
use super::seeds::{self, Seeds};

/// What live and the revisits take of the bytes that the cap leaves for a day, in tenths (start values). Relays leave
/// live when live alone would take all of them, until live and the revisits take `STAY`; a relay that left comes back
/// when they take at most `BACK` with it. The room between the three keeps a relay from going in and out at the edge.
const STAY: u64 = 9;
const BACK: u64 = 8;
/// A relay that left has to bring more for its bytes than a live one to take its place: it counts for this much of what
/// it brings, in tenths (start value).
const LEFT: f64 = 8.0;
/// The hourly revisits of a NIP-77 relay take one part in this many of its live bytes (start value): the ids, and the
/// bodies that no other relay gave.
const REVISITS: u64 = 10;

/// `transfer_per_month`, and what the seed list says that each relay sends live in a day.
#[derive(Clone, Debug, Default)]
pub(crate) struct LiveTraffic {
    /// Bytes; 0: no limit.
    pub(crate) cap: u64,
    /// By the line of the list.
    lines: Vec<u64>,
    /// Of a relay outside the list, at most.
    outside: u64,
    /// Of the whole network.
    network: u64,
}

impl LiveTraffic {
    /// `seeds`: `None` in a build with no list.
    pub(crate) fn of(cap: Option<u64>, seeds: Option<&Seeds>) -> LiveTraffic {
        let none = Seeds::none();
        let seeds = seeds.unwrap_or(&none);
        let day = |events: u64| events.saturating_mul(COPY_BYTES);
        LiveTraffic {
            cap: cap.unwrap_or(0),
            lines: (seeds.lines.iter())
                .map(|l| day(seeds::mul_ppm(seeds.network_rate, l.own)))
                .collect(),
            outside: day(seeds.outside_rate()),
            network: day(seeds::mul_ppm(seeds.network_rate, seeds.relays_per_event)),
        }
    }

    /// Every relay sends `day` bytes a day.
    #[cfg(test)]
    pub(crate) fn same(cap: u64, day: u64) -> LiveTraffic {
        LiveTraffic {
            cap,
            lines: Vec::new(),
            outside: day,
            network: u64::MAX,
        }
    }

    /// The bytes of a day of each relay of `seeds`, by its line; `None`: it is on none. Those on none count as the largest
    /// one each, and together at most as what the others leave of the network: no relay is taken out for bytes that nobody
    /// sends, and the sum is that of `Load::listed`. With nothing left each has a byte, until it is measured.
    pub(crate) fn days(&self, seeds: &[Option<usize>]) -> Vec<u64> {
        let line = |seed: &Option<usize>| Some(*self.lines.get(seed.as_ref()?.checked_sub(1)?)?);
        let (mut on_list, mut others) = (0_u64, 0_u64);
        for seed in seeds {
            match line(seed) {
                Some(day) => on_list = on_list.saturating_add(day),
                None => others += 1,
            }
        }
        let each = self.network.saturating_sub(on_list) / others.max(1);
        let outside = self.outside.min(each).max(1);
        seeds.iter().map(|s| line(s).unwrap_or(outside)).collect()
    }

    /// How many of the relays on the lines `seeds` are live in a month of 30.4 days, by the list alone.
    pub(crate) fn live(&self, seeds: impl IntoIterator<Item = Option<usize>>) -> u64 {
        let seeds: Vec<Option<usize>> = seeds.into_iter().collect();
        let days = self.days(&seeds);
        let relays: Vec<Priced> = (0..)
            .zip(seeds.into_iter().zip(days))
            .map(|(n, (seed, day))| Priced {
                relay: RelayId(n),
                day,
                is_measured: false,
                class: None,
                alone: 0.0,
                seed,
            })
            .collect();
        let day = self.cap / DAYS_A_MONTH_X10 * 10;
        let out = match self.cap {
            0 => 0,
            _ => out_of_live(&relays, day, &BTreeSet::new()).len(),
        };
        u64::try_from(relays.len() - out).unwrap_or(u64::MAX)
    }
}

/// What a relay costs and brings.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Priced {
    pub(crate) relay: RelayId,
    /// The bytes that it sends live in a day.
    pub(crate) day: u64,
    /// `day` is what it sent, and not the word of the seed list.
    pub(crate) is_measured: bool,
    /// `None`: no probe ended yet. It counts as a NIP-77 relay.
    pub(crate) class: Option<Class>,
    /// The share of the new events of the last 7 days that it alone gave (`flow::Shares::week`); 0 with no sample.
    pub(crate) alone: f64,
    /// Its line in the seed list.
    pub(crate) seed: Option<usize>,
}

impl Priced {
    /// The bytes of a day that it frees when it leaves live. The daily walk of a relay without NIP-77 brings the bodies
    /// that live would bring, but as history: only as far as the quota of the day lets it.
    fn frees(&self) -> u64 {
        match self.class {
            Some(Class::Nip77) | None => self.day - self.day / REVISITS,
            Some(Class::Paged | Class::Live) => self.day,
        }
    }

    /// Relays leave in this order: those whose revisits cost little, then those that are walked by pages, last those that
    /// serve no history, whose events come in no other way.
    fn turn(&self) -> u8 {
        match self.class {
            Some(Class::Nip77) | None => 0,
            Some(Class::Paged) => 1,
            Some(Class::Live) => 2,
        }
    }
}

/// `relays` in the order in which they leave live. `before`: those that the last choice took out.
fn order<'a>(relays: &'a [Priced], before: &BTreeSet<RelayId>) -> Vec<&'a Priced> {
    let worth = |r: &Priced| {
        let of_a_byte = r.alone / float(r.day.max(1));
        if before.contains(&r.relay) {
            of_a_byte * LEFT / 10.0
        } else {
            of_a_byte
        }
    };
    let line = |r: &Priced| r.seed.unwrap_or(usize::MAX);
    let mut order: Vec<&Priced> = relays.iter().collect();
    // Of two that bring the same, the later line of the seed list leaves first, a relay outside it before both.
    order.sort_by(|a, b| {
        (a.turn().cmp(&b.turn()))
            .then_with(|| worth(a).total_cmp(&worth(b)))
            .then_with(|| line(b).cmp(&line(a)))
            .then_with(|| b.relay.cmp(&a.relay))
    });
    order
}

/// The relays that leave live so that a day takes at most `most` bytes, live and revisits. `before`: those that the last
/// choice took out.
fn beyond(relays: &[Priced], most: u64, before: &BTreeSet<RelayId>) -> BTreeSet<RelayId> {
    let mut day = live(relays);
    let mut out = BTreeSet::new();
    for r in order(relays, before) {
        if day <= most {
            break;
        }
        if r.day > 0 {
            out.insert(r.relay);
            day = day.saturating_sub(r.frees());
        }
    }
    out
}

/// The live bytes of `relays` in a day.
pub(crate) fn live<'a>(relays: impl IntoIterator<Item = &'a Priced>) -> u64 {
    let days = relays.into_iter().map(|r| r.day);
    days.fold(0, u64::saturating_add)
}

/// The relays of `relays` that are out of live when the cap leaves `left` bytes for a day; every one when it leaves none.
/// `before`: those that the last choice took out. While the numbers let no relay be live, the last one to leave with no
/// measure stays: only a relay that is live shows what it sends, so without it a wrong number would hold for good.
pub(crate) fn out_of_live(
    relays: &[Priced],
    left: u64,
    before: &BTreeSet<RelayId>,
) -> BTreeSet<RelayId> {
    if left == 0 {
        return relays.iter().map(|r| r.relay).collect();
    }
    let was_out = relays.iter().any(|r| before.contains(&r.relay));
    if !was_out && live(relays) <= left {
        return BTreeSet::new();
    }
    let mut out = beyond(relays, left / 10 * STAY, before);
    let far = beyond(relays, left / 10 * BACK, before);
    out.extend(before.intersection(&far));
    if relays.iter().all(|r| r.day == 0 || out.contains(&r.relay))
        && let Some(r) = order(relays, before).into_iter().rfind(|r| !r.is_measured)
    {
        out.remove(&r.relay);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn relay(id: u32, day: u64, alone: f64) -> Priced {
        Priced {
            relay: RelayId(id),
            day,
            is_measured: true,
            class: Some(Class::Nip77),
            alone,
            seed: Some(usize::try_from(id).unwrap_or(usize::MAX)),
        }
    }

    fn ids(ids: &[u32]) -> BTreeSet<RelayId> {
        ids.iter().map(|&i| RelayId(i)).collect()
    }

    // Property: a case table of the choice. Source of truth: docs/spec/flow.md#live-cap, the sets by hand: relays leave
    // only when live takes more than the day has; then those with the fewest new events for each byte go first, whatever
    // their size, a relay without NIP-77 after those with it and one without history last; with no sample the order is
    // that of the seed list, from its end, a relay outside it first. Restricted: a cap that is used, and one below a
    // single relay, under which one with no measure is live all the same. Hostile: a relay that sends nothing is no way to
    // free bytes.
    #[test]
    fn which_relays_leave() {
        let of = |class, r: Priced| Priced { class, ..r };
        let three = [relay(1, 400, 0.5), relay(2, 400, 0.1), relay(3, 200, 0.2)];
        let none = ids(&[]);
        assert_eq!(out_of_live(&three, 1_000, &none), none, "at the cap");
        // 999: 900 are left for live and revisits, and one relay of 400 frees 360.
        assert_eq!(out_of_live(&three, 999, &none), ids(&[2]));
        assert_eq!(out_of_live(&three, 600, &none), ids(&[2, 3]));
        assert_eq!(out_of_live(&three, 50, &none), ids(&[1, 2, 3]));
        assert_eq!(out_of_live(&three, 0, &none), ids(&[1, 2, 3]));
        assert_eq!(out_of_live(&[], 0, &none), none);

        let no_sample = three.clone().map(|r| Priced { alone: 0.0, ..r });
        assert_eq!(out_of_live(&no_sample, 999, &none), ids(&[3]));
        let [a, b, c] = no_sample;
        let a = Priced { seed: None, ..a };
        assert_eq!(out_of_live(&[a, b, c], 999, &none), ids(&[1]));

        let [a, b, c] = three.clone();
        let classes = [a, of(Some(Class::Live), b), of(Some(Class::Paged), c)];
        assert_eq!(out_of_live(&classes, 999, &none), ids(&[1]));
        assert_eq!(out_of_live(&classes, 500, &none), ids(&[1, 3]));
        assert_eq!(out_of_live(&classes, 300, &none), ids(&[1, 2, 3]));

        let mut said = three.clone().map(|r| Priced {
            is_measured: false,
            ..r
        });
        assert_eq!(out_of_live(&said, 50, &none), ids(&[2, 3]));
        assert_eq!(out_of_live(&said, 50, &ids(&[1, 2, 3])), ids(&[2, 3]));
        assert_eq!(out_of_live(&said, 0, &none), ids(&[1, 2, 3]));
        said[0].is_measured = true;
        assert_eq!(out_of_live(&said, 50, &none), ids(&[1, 2]));

        let silent = [relay(1, 1_000, 0.9), relay(2, 0, 0.0)];
        assert_eq!(out_of_live(&silent, 900, &none), ids(&[1]));
    }

    // Property: relays outside the seed list never count for more than the network together, so a cap above the traffic of
    // the network takes none of them out, however many they are; a few of them count as the largest one each. Source of
    // truth: docs/spec/config.md#seeds ("What reads it"), by hand for a network of 7,000 bytes a day. Restricted: the list
    // has one relay, and a number that is no line of it.
    #[test]
    fn relays_outside_the_list_are_no_more_than_the_network() {
        let traffic = |cap| LiveTraffic {
            cap,
            lines: vec![2_000],
            outside: 2_000,
            network: 7_000,
        };
        let month = |day: u64| day * DAYS_A_MONTH_X10 / 10;
        assert_eq!(traffic(0).days(&[Some(1), None, Some(2)]), [2_000; 3]);
        assert_eq!(traffic(0).days(&[None; 7]), [1_000; 7]);
        // The one of the list leaves 5,000 of the network to the ten others: all together the network.
        let mut mixed = vec![None; 11];
        mixed[0] = Some(1);
        let days = traffic(0).days(&mixed);
        assert_eq!((days[0], &days[1..]), (2_000, &[500; 10][..]));
        assert_eq!(traffic(month(7_010)).live(mixed), 11);
        let full = LiveTraffic {
            network: 2_000,
            ..traffic(0)
        };
        assert_eq!(full.days(&[Some(1), None]), [2_000, 1]);
        assert_eq!(traffic(month(7_010)).live(vec![None; 500]), 500);
        assert!(traffic(month(3_500)).live(vec![None; 500]) < 250);
        assert_eq!(traffic(0).days(&[]), [0_u64; 0]);
    }

    // Property: a relay that is out comes back only when the day has room for it, and one that is live leaves only when
    // the day has none: over 1,000 choices whose cap and bytes each go up and down by 2 % at the edge, no relay changes its
    // place more than once. When the room is there, every relay is live again. Source of truth: the counts here, and
    // docs/spec/flow.md#live-cap.
    #[test]
    fn the_edge_changes_nothing() {
        let relays: Vec<Priced> = (1..=50)
            .map(|i| relay(i, 10_000, 0.001 * f64::from(i)))
            .collect();
        for left in (100_000..=600_000).step_by(20_000) {
            let mut out = BTreeSet::new();
            let mut changes = BTreeMap::new();
            for k in 0..1_000_u64 {
                let around = |seed: u64| 98 + (k * seed + 2) % 5;
                let priced: Vec<Priced> = relays
                    .iter()
                    .map(|r| Priced {
                        day: r.day / 100 * around(7),
                        ..r.clone()
                    })
                    .collect();
                let next = out_of_live(&priced, left / 100 * around(11), &out);
                for r in next.symmetric_difference(&out) {
                    *changes.entry(*r).or_insert(0) += 1;
                }
                out = next;
            }
            assert!(changes.values().all(|n| *n == 1), "{left}: {changes:?}");
            assert_eq!(out_of_live(&relays, 1_000_000, &out), ids(&[]), "{left}");
        }
    }
}
