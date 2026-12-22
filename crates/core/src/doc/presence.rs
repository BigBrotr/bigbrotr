//! The presence summary of one event (docs/spec/api.md#presence): the four words, which add up to the collected
//! relays; `unknown` split by its five reasons; `stopped` split by removal cause. A summary whose counts do not add up
//! is never built and never read.

use std::fmt;
use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The counts of a presence summary as given; `Presence::try_from` checks them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceCounts {
    /// The collected relays at `at`.
    pub relays: u64,
    pub served: u64,
    pub announced: u64,
    pub absent: u64,
    /// The relays among `absent` whose proof is a removal after they served the event; null before the audit
    /// (v0.5).
    pub stopped: Option<u64>,
    pub unknown: u64,
    /// `stopped` by removal cause; null with `stopped`.
    pub stopped_by_cause: Option<StoppedByCause>,
    pub unknown_by_reason: UnknownByReason,
}

/// A presence summary whose counts add up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "PresenceCounts", into = "PresenceCounts")]
pub struct Presence(PresenceCounts);

impl Deref for Presence {
    type Target = PresenceCounts;

    fn deref(&self) -> &PresenceCounts {
        &self.0
    }
}

impl From<Presence> for PresenceCounts {
    fn from(p: Presence) -> PresenceCounts {
        p.0
    }
}

impl TryFrom<PresenceCounts> for Presence {
    type Error = CountError;

    fn try_from(c: PresenceCounts) -> Result<Presence, CountError> {
        words_add_up(
            "relays",
            c.relays,
            [c.served, c.announced, c.absent, c.unknown],
        )?;
        let r = &c.unknown_by_reason;
        let reasons = [
            r.not_asked,
            r.refused,
            r.not_provable,
            r.restricted_kind,
            r.removed,
        ];
        add_up("unknown_by_reason", "unknown", c.unknown, &reasons)?;
        match (c.stopped, &c.stopped_by_cause) {
            (None, None) => {}
            (Some(stopped), Some(s)) => {
                let causes = [
                    s.retention,
                    s.superseded,
                    s.deleted,
                    s.expired,
                    s.not_classifiable,
                    s.unexplained,
                ];
                add_up("stopped_by_cause", "stopped", stopped, &causes)?;
            }
            // The audit gives both or neither.
            _ => return Err(CountError::OneNull),
        }
        Ok(Presence(c))
    }
}

/// The five reasons of an `unknown` presence (docs/spec/api.md#presence).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnknownByReason {
    /// No closed history session covers that time.
    pub not_asked: u64,
    /// The sessions over that time ended `refused_auth`, `refused_size` or `refused_age`.
    pub refused: u64,
    /// A session exists but cannot prove absence.
    pub not_provable: u64,
    /// A kind that relays serve only to a party of the event.
    pub restricted_kind: u64,
    /// The window was removed by `prune` or `keep`.
    pub removed: u64,
}

/// The removal causes of docs/spec/statistics.md#removal-causes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoppedByCause {
    pub retention: u64,
    pub superseded: u64,
    pub deleted: u64,
    pub expired: u64,
    pub not_classifiable: u64,
    pub unexplained: u64,
}

/// The author's write relays at the event's `created_at` as given; `WriteRelays::try_from` checks them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WriteRelayCounts {
    /// The id of the kind 10002 version that held at `created_at`.
    pub relay_list: String,
    pub list_created_at: u64,
    /// The relays with no marker or the `write` marker.
    pub declared: u64,
    pub served: u64,
    pub announced: u64,
    pub absent: u64,
    /// A declared relay that is not collected counts here.
    pub unknown: u64,
}

/// The presence words of the event on the author's write relays, which add up to `declared`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "WriteRelayCounts", into = "WriteRelayCounts")]
pub struct WriteRelays(WriteRelayCounts);

impl Deref for WriteRelays {
    type Target = WriteRelayCounts;

    fn deref(&self) -> &WriteRelayCounts {
        &self.0
    }
}

impl From<WriteRelays> for WriteRelayCounts {
    fn from(w: WriteRelays) -> WriteRelayCounts {
        w.0
    }
}

impl TryFrom<WriteRelayCounts> for WriteRelays {
    type Error = CountError;

    fn try_from(c: WriteRelayCounts) -> Result<WriteRelays, CountError> {
        words_add_up(
            "declared",
            c.declared,
            [c.served, c.announced, c.absent, c.unknown],
        )?;
        Ok(WriteRelays(c))
    }
}

/// The four words over a set of relays add up to its size: `served + announced + absent + unknown = total`.
fn words_add_up(total: &'static str, want: u64, words: [u64; 4]) -> Result<(), CountError> {
    add_up("the four words", total, want, &words)
}

/// `counts` add up to `want`, the value of `total`; else the error names both.
pub(super) fn add_up(
    parts: &'static str,
    total: &'static str,
    want: u64,
    counts: &[u64],
) -> Result<(), CountError> {
    let sum = sum(counts);
    if sum == Some(want) {
        Ok(())
    } else {
        Err(CountError::Sum {
            parts,
            total,
            want,
            sum,
        })
    }
}

/// The sum of counts; `None` past u64, which is no count and never equals a total, not even `u64::MAX`.
pub(super) fn sum(counts: &[u64]) -> Option<u64> {
    counts.iter().try_fold(0u64, |acc, n| acc.checked_add(*n))
}

/// Counts of a summary that do not fit together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CountError {
    /// Counts that should add up to a total and do not.
    Sum {
        parts: &'static str,
        total: &'static str,
        want: u64,
        /// `None`: the sum is past u64.
        sum: Option<u64>,
    },
    /// One of `stopped` and `stopped_by_cause` is null and the other is not.
    OneNull,
}

impl fmt::Display for CountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CountError::Sum {
                parts,
                total,
                want,
                sum,
            } => match sum {
                Some(sum) => write!(f, "{parts} add up to {sum}, not to {total} ({want})"),
                None => write!(
                    f,
                    "{parts} add up to more than u64 holds, not to {total} ({want})"
                ),
            },
            CountError::OneNull => {
                f.write_str("stopped and stopped_by_cause are both null or both counts")
            }
        }
    }
}

impl std::error::Error for CountError {}
