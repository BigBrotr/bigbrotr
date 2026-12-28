//! How complete the history of a window of `created_at` is (docs/spec/api.md#counts): the rule of the denominators of a
//! month (docs/spec/statistics.md#coverage), for the time that a count asks for. The rule is here and not in the
//! statement, as the engine takes longer to plan it than to read the rows, and `serve` answers many counts from one read.

use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::time::SystemTime;

use bigbrotr_core::{Kind, Window};
use clickhouse::Row;
use serde::Deserialize;

use crate::config_log::Asked;
use crate::lookup::{Door, LookupError};
use crate::{ch_error, config_log};

/// The part of the asked time that history reads, and the relays that gave all of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Covered {
    /// The first and the last second of `created_at` of that part.
    pub since: u64,
    pub until: u64,
    /// The canonical relays that collect read since `since`.
    pub relays_collected: u64,
    /// Those of them that could have held events of that time and whose sessions covered it.
    pub relays_covered: u64,
    pub low_coverage: bool,
}

/// A run of kinds, both ends included.
type Run = (u16, u16);
/// `[from, to)` of `created_at`.
type Range = (u64, u64);

/// A row of `covered_window.sql`, which says what each `part` has.
#[derive(Row, Deserialize)]
struct Part {
    part: String,
    canonical: u32,
    access: u8,
    method: u8,
    skipped: Vec<Run>,
    starts: Vec<u64>,
    ends: Vec<u64>,
    n: u64,
    kind: Option<u16>,
}

impl Part {
    /// About what it takes in memory: with its share of the entry of its relay, and without its set of skipped kinds.
    fn bytes(&self) -> usize {
        128 + self.starts.len() * size_of::<Range>()
    }
}

/// The windows that the sessions of one access and method covered, sorted and apart, all of which did not ask for the
/// kinds of one set of `CoverageAt::skipped`, by its number.
#[derive(Debug)]
struct Spans {
    way: (u8, u8),
    skipped: usize,
    windows: Vec<Range>,
}

/// What the rows say of one relay.
#[derive(Debug, Default)]
struct Relay {
    /// When collect read it last, Unix ms: `u64::MAX` while it reads it, `None` for never.
    read_ms: Option<u64>,
    /// The `created_at` of its oldest event; `None` for one that `relay_span` does not have yet.
    oldest: Option<u64>,
    /// The start of the first window since then whose session found an event.
    found: Option<u64>,
    /// Below its horizons, and below those of one kind alone, each kind once.
    gone: Vec<(Option<u16>, Vec<Range>)>,
    /// By their way.
    spans: Vec<Spans>,
}

/// The part of `windows` inside `asked`.
fn inside(windows: &[Range], asked: Window) -> impl Iterator<Item = Range> {
    let first = windows.partition_point(|w| w.1 <= asked.t_from);
    let rest = windows.iter().skip(first);
    rest.take_while(move |w| w.0 < asked.t_to)
        .map(move |w| (w.0.max(asked.t_from), w.1.min(asked.t_to)))
}

/// The seconds of the union of `windows`.
fn seconds(mut windows: Vec<Range>) -> u64 {
    windows.sort_unstable();
    let (mut sum, mut top) = (0, 0);
    for (from, to) in windows {
        sum += to.saturating_sub(from.max(top));
        top = top.max(to);
    }
    sum
}

impl Relay {
    /// Its sessions gave the history of `asked`: those of one access and method covered 90% of it for every kind that is
    /// asked for. `let_out`: the sets of skipped kinds of which the count asks for none, and `is_let_out` whether it asks
    /// for no kind of a run. A relay whose oldest event is younger than the window held nothing of it; one that
    /// `relay_span` does not have yet held what the sessions since then found. A relay that lost what is below a horizon
    /// still gave the window when that is at most 10% of it, or when it is a horizon of a kind that the count does not ask
    /// for.
    fn gave(
        &self,
        asked: Window,
        let_out: &BTreeSet<usize>,
        is_let_out: impl Fn(Run) -> bool,
    ) -> bool {
        let whole = u128::from(asked.t_to - asked.t_from);
        let is_whole = |of_way: &[Spans]| {
            let mut covered = Vec::new();
            for spans in of_way {
                let before = covered.len();
                covered.extend(inside(&spans.windows, asked));
                if covered.len() > before && !let_out.contains(&spans.skipped) {
                    return false;
                }
            }
            u128::from(seconds(covered)) * 10 >= whole * 9
        };
        let held = self.oldest.or(self.found).is_some_and(|at| at < asked.t_to);
        let is_kept = |(kind, gone): &(Option<u16>, Vec<Range>)| {
            kind.is_some_and(|k| is_let_out((k, k)))
                || u128::from(seconds(inside(gone, asked).collect())) * 10 <= whole
        };
        held && self.gone.iter().all(is_kept)
            && self.spans.chunk_by(|a, b| a.way == b.way).any(is_whole)
    }

    /// `skipped`: the number of the set of `part`.
    fn add(&mut self, part: Part, skipped: usize) {
        let windows = part.starts.into_iter().zip(part.ends).collect();
        match part.part.as_str() {
            "read" => self.read_ms = Some(part.n),
            "held" => self.oldest = Some(part.n),
            "gone" => self.gone.push((part.kind, windows)),
            _ => {
                if part.n < u64::MAX {
                    self.found = Some(self.found.map_or(part.n, |found| found.min(part.n)));
                }
                let way = (part.access, part.method);
                let at = self.spans.partition_point(|s| s.way < way);
                self.spans.insert(
                    at,
                    Spans {
                        way,
                        skipped,
                        windows,
                    },
                );
            }
        }
    }
}

/// What says how complete the history of any time is, as it was at one instant.
#[derive(Debug, Default)]
pub struct CoverageAt {
    /// When its read began, Unix ms.
    at_ms: i64,
    /// What history asks for; `None`: collect never started.
    asked: Option<Asked>,
    relays: BTreeMap<u32, Relay>,
    /// The different sets of skipped kinds, each with its number. A set can have 2,000 runs, and hundreds of relays have
    /// the same one: those that refuse a filter with no kinds get one list (docs/spec/collect.md#second-filter).
    skipped: BTreeMap<Vec<Run>, usize>,
    bytes: usize,
}

impl CoverageAt {
    /// Reads what a question about the time from `since` to `until`, both included, needs, on every relay or on the
    /// canonical relay `relay`, at the time `now`; with 0 and `u64::MAX` what every question needs. `None`: it takes more
    /// than `most` bytes.
    pub async fn read(
        door: impl Into<Door<'_>>,
        (since, until): (u64, u64),
        relay: Option<u32>,
        now: SystemTime,
        most: usize,
    ) -> Result<Option<CoverageAt>, LookupError> {
        let door = door.into();
        door.within(async {
            let mut of = CoverageAt {
                at_ms: crate::coverage::unix_ms(now),
                ..CoverageAt::default()
            };
            let today = u16::try_from(of.now() / 86_400).unwrap_or(u16::MAX);
            of.asked = config_log::asked_at(&door.clickhouse(), today).await?;
            let Some(window) = of.window((since, until)) else {
                return Ok(Some(of));
            };
            let read = door
                .clickhouse()
                .query(include_str!("../../sql/covered_window.sql"))
                .param("from", window.t_from)
                .param("to", window.t_to)
                .param("relay", relay.unwrap_or(0))
                .fetch_each(|part: Part| {
                    of.add(part);
                    of.bytes <= most
                });
            read.await
                .map_err(ch_error("read how complete the history of a window is"))?;
            Ok((of.bytes <= most).then_some(of))
        })
        .await
    }

    fn add(&mut self, mut part: Part) {
        self.bytes += part.bytes();
        let next = self.skipped.len();
        let set = mem::take(&mut part.skipped);
        let bytes = 64 + set.len() * size_of::<Run>();
        let skipped = *self.skipped.entry(set).or_insert_with(|| {
            self.bytes += bytes;
            next
        });
        let relay = self.relays.entry(part.canonical).or_default();
        relay.add(part, skipped);
    }

    /// The instant up to which it is true, Unix ms.
    pub fn as_of_ms(&self) -> i64 {
        self.at_ms
    }

    /// Whether a second from `since` on came before it, so that it can say something of that time.
    pub fn is_after(&self, since: u64) -> bool {
        since < self.now()
    }

    /// About what it takes in memory.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Unix seconds.
    fn now(&self) -> u64 {
        u64::try_from(self.at_ms / 1000).unwrap_or(0)
    }

    /// The part of the time from `since` to `until`, both included, that history asks for.
    fn window(&self, (since, until): (u64, u64)) -> Option<Window> {
        let window = Window {
            t_from: since.max(self.asked.as_ref()?.since),
            t_to: until.saturating_add(1).min(self.now()),
        };
        (!window.is_empty()).then_some(window)
    }

    /// The history of `kinds`, none for every kind, from `since` to `until`, both included, on every relay or on the
    /// canonical relay `relay`. `None`: history asks for nothing of that time.
    pub fn covered(&self, time: (u64, u64), kinds: &[u16], relay: Option<u32>) -> Option<Covered> {
        let (asked, window) = (self.asked.as_ref()?, self.window(time)?);
        let is_read = |kind: &u16| !asked.skipped.iter().any(|(a, b)| (a..=b).contains(&kind));
        let of: Vec<u16> = kinds.iter().copied().filter(is_read).collect();
        if of.is_empty() && !kinds.is_empty() {
            return None;
        }
        let is_let_out = |(a, b): Run| match &of[..] {
            [] => asked.skipped.iter().any(|&(c, d)| c <= a && b <= d),
            kinds => !kinds.iter().any(|k| (a..=b).contains(k)),
        };
        let let_out = self.skipped.iter();
        let let_out = let_out.filter(|(set, _)| set.iter().all(|&run| is_let_out(run)));
        let let_out = let_out.map(|(_, &number)| number).collect();
        let from_ms = window.t_from.saturating_mul(1000);
        let (mut relays_collected, mut relays_covered) = (0, 0);
        // No session gives every event of a restricted kind (docs/spec/data.md#silence).
        let is_provable = !of.iter().any(|kind| Kind(*kind).is_restricted());
        let (first, last) = relay.map_or((0, u32::MAX), |relay| (relay, relay));
        for (_, relay) in self.relays.range(first..=last) {
            if relay.read_ms.is_some_and(|at| at >= from_ms) {
                relays_collected += 1;
                relays_covered +=
                    u64::from(is_provable && relay.gave(window, &let_out, is_let_out));
            }
        }
        Some(Covered {
            since: window.t_from,
            until: window.t_to - 1,
            relays_collected,
            relays_covered,
            low_coverage: relays_collected == 0 || relays_covered * 10 < relays_collected * 8,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property (`coverage::windows_say_nothing_of_a_later_second`): what was read in the middle of a second answers a time
    // that began before that second, and none that begins with it or after it, of which it has no whole second. Source of
    // truth: docs/spec/api.md#count-windows.
    #[test]
    fn windows_say_nothing_of_a_later_second() {
        let at = CoverageAt {
            at_ms: 1_000_500,
            asked: Some(Asked {
                since: 0,
                skipped: Vec::new(),
            }),
            ..CoverageAt::default()
        };
        for (since, says) in [(999, true), (1000, false), (1001, false), (u64::MAX, false)] {
            assert_eq!(at.is_after(since), says, "{since}");
            assert_eq!(
                at.covered((since, u64::MAX), &[], None).is_some(),
                says,
                "{since}"
            );
        }
    }
}
