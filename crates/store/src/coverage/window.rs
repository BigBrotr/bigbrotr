//! How complete the history of a window of `created_at` is, from the readings. The rule is here and not in the statement, as
//! the engine takes longer to plan it than to read the rows, and `serve` answers many counts from one read.

use std::collections::{BTreeMap, HashMap};
use std::time::SystemTime;

use bigbrotr_core::policy::{KindRuns, Kinds};
use bigbrotr_core::{Kind, Window, unix_ms};
use clickhouse::Row;
use serde::Deserialize;

use crate::ch_error;
use crate::config_log::{self, Asked};
use crate::lookup::{Door, LookupError};

/// A live reading that goes on writes its row every 10 minutes: a relay whose last one is this much older than a time was
/// read at that time too.
const LIVE_ROW_MS: u64 = 15 * 60 * 1000;

/// The part of the asked time that history reads, and the relays that gave all of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Covered {
    /// The first and the last second of `created_at` of that part.
    pub since: u64,
    pub until: u64,
    /// The canonical relays that collect read since `since`.
    pub relays_collected: u64,
    /// Those of them whose readings got through that time, for the kinds that are asked.
    pub relays_covered: u64,
    pub low_coverage: bool,
}

/// `[from, to)` of `created_at`.
type Range = (u64, u64);

/// A row of `covered_window.sql`.
#[derive(Row, Deserialize)]
struct Part {
    canonical: u32,
    access: u8,
    method: u8,
    kinds: KindRuns,
    starts: Vec<u64>,
    ends: Vec<u64>,
    read_ms: u64,
}

impl Part {
    /// About what it takes in memory: with its share of the entry of its relay, and without its set of kinds.
    fn bytes(&self) -> usize {
        128 + self.starts.len() * size_of::<Range>()
    }
}

/// The windows that the readings of one access and method got through, sorted and apart, all of which asked for one set of
/// `CoverageAt::kinds`, by its number.
#[derive(Debug)]
struct Spans {
    way: (u8, u8),
    kinds: usize,
    windows: Vec<Range>,
}

/// What the rows say of one relay.
#[derive(Debug, Default)]
struct Relay {
    /// When collect read it last, Unix ms.
    read_ms: u64,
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
    /// Its readings of one access and method got through 90% of `asked`. `counts`: the sets of kinds that hold every kind
    /// that is asked for, by their numbers.
    fn gave(&self, asked: Window, counts: &[bool]) -> bool {
        let whole = u128::from(asked.t_to - asked.t_from);
        self.spans.chunk_by(|a, b| a.way == b.way).any(|of_way| {
            let of = of_way.iter().filter(|s| counts.get(s.kinds) == Some(&true));
            let covered = of.flat_map(|s| inside(&s.windows, asked)).collect();
            u128::from(seconds(covered)) * 10 >= whole * 9
        })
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
    /// The different sets of kinds that were asked, each with its number: hundreds of relays have the same one, which can
    /// have 2,000 runs.
    kinds: HashMap<KindRuns, usize>,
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
                at_ms: unix_ms(now),
                ..CoverageAt::default()
            };
            of.asked = config_log::asked_at(&door.clickhouse(), of.at_ms).await?;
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

    fn add(&mut self, part: Part) {
        self.bytes += part.bytes();
        let relay = self.relays.entry(part.canonical).or_default();
        if part.read_ms > 0 {
            relay.read_ms = part.read_ms;
            return;
        }
        let next = self.kinds.len();
        let bytes = 64 + size_of_val(part.kinds.runs());
        let kinds = *self.kinds.entry(part.kinds).or_insert_with(|| {
            self.bytes += bytes;
            next
        });
        let way = (part.access, part.method);
        let windows = part.starts.into_iter().zip(part.ends).collect();
        let at = relay.spans.partition_point(|s| s.way < way);
        relay.spans.insert(
            at,
            Spans {
                way,
                kinds,
                windows,
            },
        );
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
    /// canonical relay `relay`. `None`: history asks for nothing of that time. A count of every kind needs the kinds by
    /// which collect itself knows a time as read (`KindRuns::wanted`).
    pub fn covered(&self, time: (u64, u64), kinds: &[u16], relay: Option<u32>) -> Option<Covered> {
        let (asked, window) = (self.asked.as_ref()?, self.window(time)?);
        let skipped = Kinds::history(&asked.policy).skipped();
        let is_read = |kind: &Kind| !skipped.iter().any(|run| run.contains(&kind.0));
        let of: Vec<Kind> = kinds.iter().copied().map(Kind).filter(is_read).collect();
        if of.is_empty() && !kinds.is_empty() {
            return None;
        }
        // No reading gives every event of a restricted kind.
        let is_provable = !of.iter().any(|kind| kind.is_restricted());
        let needed = match kinds {
            [] => KindRuns::wanted(&asked.policy),
            _ => of.into_iter().collect(),
        };
        let mut counts = vec![false; self.kinds.len()];
        for (kinds, &number) in &self.kinds {
            counts[number] = kinds.covers(&needed);
        }
        let from_ms = window.t_from.saturating_mul(1000);
        let (mut relays_collected, mut relays_covered) = (0, 0);
        let (first, last) = relay.map_or((0, u32::MAX), |relay| (relay, relay));
        for (_, relay) in self.relays.range(first..=last) {
            if relay.read_ms.saturating_add(LIVE_ROW_MS) >= from_ms {
                relays_collected += 1;
                relays_covered += u64::from(is_provable && relay.gave(window, &counts));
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
mod tests;
