//! The presence summary of one event (docs/spec/api.md#presence): the four words, which add up to the collected
//! relays; `unknown` split by its five reasons; `gone` split by removal cause. A summary whose counts do not add up
//! is never built and never read.

use std::fmt;
use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The counts of a presence summary as given; `Presence::try_from` checks them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresenceCounts {
    /// The relays that collect had read by `at`, and each other one with a sighting of the event, as an import brings it.
    pub relays: u64,
    /// The relays that sent the event.
    pub served: u64,
    /// The relays that listed its id and never sent it.
    pub announced: u64,
    /// The relays that are proven not to have it.
    pub absent: u64,
    /// The relays among `absent` whose proof is a removal after they served the event.
    pub gone: u64,
    /// The relays of which nothing tells.
    pub unknown: u64,
    /// `gone` by removal cause.
    pub gone_by_cause: GoneByCause,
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

impl Presence {
    /// The same where the requests to delete are not known.
    pub fn without_requests(mut self) -> Presence {
        self.0.gone_by_cause.deleted = None;
        self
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
        let g = &c.gone_by_cause;
        let known = [g.retention, g.superseded, g.expired, g.unexplained];
        // with no number of `deleted` it can be what is left
        let left = || sum(&known).and_then(|known| c.gone.checked_sub(known));
        let deleted = g.deleted.or_else(left).unwrap_or(0);
        let causes = [&known[..], &[deleted]].concat();
        add_up("gone_by_cause", "gone", c.gone, &causes)?;
        Ok(Presence(c))
    }
}

// docs/spec/api.md#presence.
/// The five reasons of an `unknown` presence.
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

// docs/spec/statistics.md#removal-causes.
/// The relays that dropped the event, by cause.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GoneByCause {
    /// The relays that dropped it with every older event: it was older than they keep.
    pub retention: u64,
    /// The relays that dropped it after a newer version came.
    pub superseded: u64,
    /// The relays that dropped it after a deletion or vanish request; null while the targets of these requests are not
    /// known here, and those relays are then in `expired` or `unexplained`.
    pub deleted: Option<u64>,
    /// The relays that dropped it after its expiration time.
    pub expired: u64,
    /// The relays that dropped it for no cause that this installation can show.
    pub unexplained: u64,
}

impl GoneByCause {
    /// Whether a request to delete that is not known here can be the cause of some removal: `retention` and `superseded`
    /// come before it.
    pub fn can_be_deleted(&self) -> bool {
        self.expired > 0 || self.unexplained > 0
    }
}

/// The author's write relays at the event's `created_at` as given; `WriteRelays::try_from` checks them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WriteRelayCounts {
    /// The id of the kind 10002 version that held at `created_at`.
    pub relay_list: String,
    /// The `created_at` of the relay list that names them, in Unix seconds.
    pub list_created_at: u64,
    /// The relays with no marker or the `write` marker.
    pub declared: u64,
    /// The write relays that sent the event.
    pub served: u64,
    /// The write relays that listed its id and never sent it.
    pub announced: u64,
    /// The write relays that are proven not to have it.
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
        }
    }
}

impl std::error::Error for CountError {}
