//! How complete the history of a window of `created_at` is now (docs/spec/api.md#counts): the rule of the denominators of
//! a month, for the time that a count asks for.

use std::time::{SystemTime, UNIX_EPOCH};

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

#[derive(Row, Deserialize)]
struct Found {
    relays_collected: u64,
    relays_covered: u64,
    low_coverage: bool,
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
        let found: Found = door
            .clickhouse()
            .query(include_str!("../../sql/covered_window.sql"))
            .param("from", from)
            .param("to", to)
            .param("kinds", of)
            .param("cfg_skipped", asked.skipped)
            .param("relay", relay.unwrap_or(0))
            .fetch_one()
            .await
            .map_err(ch_error("read how complete the history of a window is"))?;
        Ok(Some(Covered {
            since: from,
            until: to - 1,
            relays_collected: found.relays_collected,
            relays_covered: found.relays_covered,
            low_coverage: found.low_coverage,
        }))
    })
    .await
}
