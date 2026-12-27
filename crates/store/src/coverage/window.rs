//! How complete the history of a window of `created_at` is now (docs/spec/api.md#counts): the rule of the denominators of
//! a month (docs/spec/statistics.md#coverage), for the time that a count asks for. The rule is here and not in the
//! statement, as the engine takes longer to plan it than to read the rows.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::{Kind, Window};
use clickhouse::Row;
use serde::Deserialize;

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
    covered: u64,
    skipped: Vec<Run>,
    n: u64,
    kind: Option<u16>,
}

/// What the rows say of one relay.
#[derive(Default)]
struct Relay {
    is_read: bool,
    /// The seconds of the window below its horizons, and below those of one kind alone.
    gone: Vec<(Option<u16>, u64)>,
    has_found: bool,
    oldest: Option<u64>,
    /// Of each access and method: the seconds of the window that its sessions covered, and the kinds that one of them did
    /// not ask for.
    spans: Vec<(u64, Vec<Run>)>,
}

impl Relay {
    /// Its sessions gave the history of `asked`: those of one access and method covered 90% of it for every kind that is
    /// asked for. `is_let_out`: whether the count does not ask for a kind of the run. A relay whose oldest event is
    /// younger than the window held nothing of it; one that `relay_span` does not have yet held what the sessions since
    /// then found. A relay that lost what is below a horizon still gave the window when that is at most 10% of it, or
    /// when it is a horizon of a kind that the count does not ask for.
    fn gave(&self, asked: Window, is_let_out: impl Fn(Run) -> bool) -> bool {
        let held = self.oldest.map_or(self.has_found, |o| o < asked.t_to);
        let is_whole = |(covered, skipped): &(u64, Vec<Run>)| {
            u128::from(*covered) * 10 >= u128::from(asked.t_to - asked.t_from) * 9
                && skipped.iter().all(|&run| is_let_out(run))
        };
        let is_kept = |&(kind, gone): &(Option<u16>, u64)| {
            u128::from(gone) * 10 <= u128::from(asked.t_to - asked.t_from)
                || kind.is_some_and(|k| is_let_out((k, k)))
        };
        held && self.gone.iter().all(is_kept) && self.spans.iter().any(is_whole)
    }
}

/// The relays that `parts` name, each once.
fn relays(parts: Vec<Part>) -> BTreeMap<u32, Relay> {
    let mut relays = BTreeMap::<u32, Relay>::new();
    for p in parts {
        let relay = relays.entry(p.canonical).or_default();
        match p.part.as_str() {
            "read" => relay.is_read = true,
            "gone" => relay.gone.push((p.kind, p.covered)),
            "held" => relay.oldest = Some(p.n),
            _ => {
                relay.has_found |= p.n > 0;
                relay.spans.push((p.covered, p.skipped));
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
        let relays = relays(parts);
        let (mut relays_collected, mut relays_covered) = (0, 0);
        // No session gives every event of a restricted kind (docs/spec/data.md#silence).
        let is_provable = !of.iter().any(|kind| Kind(*kind).is_restricted());
        for relay in relays.values().filter(|r| r.is_read) {
            relays_collected += 1;
            relays_covered += u64::from(is_provable && relay.gave(asked_for, is_let_out));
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
