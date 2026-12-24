//! How complete the history of a window of `created_at` is now (docs/spec/api.md#counts): the rule of the denominators of
//! a month (docs/spec/statistics.md#coverage), for the time that a count asks for. The rule is here and not in the
//! statement, as the engine takes longer to plan it than to read the rows.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::Window;
use clickhouse::Row;
use serde::Deserialize;

use super::history::cover;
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

/// A row of `covered_window.sql`, which says what each `part` has.
#[derive(Row, Deserialize)]
struct Part {
    part: String,
    canonical: u32,
    access: u8,
    method: u8,
    spans: Vec<(u64, u64, Vec<Run>)>,
    n: u64,
}

/// What the rows say of one relay.
#[derive(Default)]
struct Relay {
    is_read: bool,
    is_gone: bool,
    has_found: bool,
    oldest: Option<u64>,
    /// By access and method: what its sessions covered of the window, and the kinds that one of them did not ask for.
    spans: BTreeMap<(u8, u8), (Vec<Window>, Vec<Run>)>,
}

impl Relay {
    /// Its sessions gave the history of `asked`: those of one access and method covered 90% of it for every kind that is
    /// asked for. `is_let_out`: whether the count does not ask for a kind of the run. A relay whose oldest event is
    /// younger than the window held nothing of it; one that `relay_span` does not have yet held what the sessions since
    /// then found.
    fn gave(&self, asked: Window, is_let_out: impl Fn(Run) -> bool) -> bool {
        let held = self.oldest.map_or(self.has_found, |o| o < asked.t_to);
        let is_whole = |(covered, skipped): &(Vec<Window>, Vec<Run>)| {
            let seconds: u64 = covered.iter().map(|w| w.t_to - w.t_from).sum();
            u128::from(seconds) * 10 >= u128::from(asked.t_to - asked.t_from) * 9
                && skipped.iter().all(|&run| is_let_out(run))
        };
        held && !self.is_gone && self.spans.values().any(is_whole)
    }
}

/// The relays that `parts` name, each once.
fn relays(parts: Vec<Part>, asked: Window) -> BTreeMap<u32, Relay> {
    let mut relays = BTreeMap::<u32, Relay>::new();
    for p in parts {
        let relay = relays.entry(p.canonical).or_default();
        match p.part.as_str() {
            "read" => relay.is_read = true,
            "gone" => relay.is_gone = true,
            "held" => relay.oldest = Some(relay.oldest.map_or(p.n, |o| o.min(p.n))),
            _ => {
                relay.has_found |= p.n > 0;
                let (covered, skipped) = relay.spans.entry((p.access, p.method)).or_default();
                for (from, to, runs) in p.spans {
                    let window = Window {
                        t_from: from.max(asked.t_from),
                        t_to: to.min(asked.t_to),
                    };
                    if !window.is_empty() {
                        cover(covered, window);
                        skipped.extend(runs);
                    }
                }
            }
        }
    }
    relays
}

/// The history of `kinds`, none for every kind, from `since` to `until`, both included, on every relay or on the
/// canonical relay `relay`, at the time `now`. `None`: history asks for nothing of that time.
pub async fn window(
    door: impl Into<Door<'_>>,
    (since, until): (u64, u64),
    kinds: &[u16],
    relay: Option<u32>,
    now: SystemTime,
) -> Result<Option<Covered>, LookupError> {
    let door = door.into();
    door.within(async {
        let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let today = u16::try_from(now / 86_400).unwrap_or(u16::MAX);
        let Some(asked) = config_log::asked_at(&door.clickhouse(), today).await? else {
            return Ok(None);
        };
        let (from, to) = (since.max(asked.since), until.saturating_add(1).min(now));
        if from >= to {
            return Ok(None);
        }
        let is_read = |kind: &u16| !asked.skipped.iter().any(|(a, b)| (a..=b).contains(&kind));
        let of: Vec<u16> = kinds.iter().copied().filter(is_read).collect();
        if of.is_empty() && !kinds.is_empty() {
            return Ok(None);
        }
        let asked_for = Window {
            t_from: from,
            t_to: to,
        };
        let is_let_out = |(a, b): Run| match &of[..] {
            [] => asked.skipped.iter().any(|&(c, d)| c <= a && b <= d),
            kinds => !kinds.iter().any(|k| (a..=b).contains(k)),
        };
        let parts: Vec<Part> = door
            .clickhouse()
            .query(include_str!("../../sql/covered_window.sql"))
            .param("from", from)
            .param("to", to)
            .param("relay", relay.unwrap_or(0))
            .fetch_all()
            .await
            .map_err(ch_error("read how complete the history of a window is"))?;
        let relays = relays(parts, asked_for);
        let (mut relays_collected, mut relays_covered) = (0, 0);
        for relay in relays.values().filter(|r| r.is_read) {
            relays_collected += 1;
            relays_covered += u64::from(relay.gave(asked_for, is_let_out));
        }
        Ok(Some(Covered {
            since: from,
            until: to - 1,
            relays_collected,
            relays_covered,
            low_coverage: relays_collected == 0 || relays_covered * 10 < relays_collected * 8,
        }))
    })
    .await
}
