//! The evidence of the census rounds (docs/spec/census.md#health-evidence) as `core::relay_state` takes it: the rows of
//! `census_reads` by the slice of a round and by relay. The census judges each round by it, and the step of
//! `relay_health_day` judges the rounds of a day again.
//!
//! The rows are judged by time: an `open` with its `read` in the slice that holds its `at`, a `live` row in each slice
//! that `[at, last_at]` overlaps.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::relay_state::{Attempt, DOWN_DORMANT_MS, Slice};

use crate::census_reads::{CensusRow, Check, LIVE_BUCKET_MS};
use crate::{Error, Store};

/// How far back the counters of a relay are read again: past the longest time that the rule measures from the last
/// answered round. An older answer gives the same judgement as one of this age.
pub const WINDOW_MS: i64 = DOWN_DORMANT_MS + LIVE_BUCKET_MS;
/// The rounds of one read of the checks in `each_slice`: 6 hours, so the rows of a week are never in memory at once.
const ROUNDS_A_READ: usize = 72;

/// The slice of a round and how the round is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub round: u32,
    pub from_ms: i64,
    pub to_ms: i64,
    /// Nothing in the slice is evidence of a relay (docs/spec/census.md#canary).
    pub unknown: bool,
}

impl Span {
    /// The part of the slice from `since_ms` on, when the state of a relay began, with the rows of `e` in it; `None`
    /// when there is none: evidence from before the state of a relay began is not evidence of it.
    pub fn slice(&self, since_ms: i64, e: Option<&Evidence>) -> Option<Slice> {
        let from_ms = self.from_ms.max(since_ms);
        (from_ms < self.to_ms).then(|| Slice {
            round: self.round,
            from_ms,
            to_ms: self.to_ms,
            unknown: self.unknown,
            live: e.map(|e| e.live.clone()).unwrap_or_default(),
            attempts: e
                .into_iter()
                .flat_map(|e| &e.attempts)
                .filter(|a| a.at_ms >= from_ms)
                .copied()
                .collect(),
        })
    }
}

/// The rows of one relay in one slice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Evidence {
    pub attempts: Vec<Attempt>,
    pub live: Vec<(i64, i64)>,
}

/// The rows of `rows` by slice of `spans`, in the order of time, and by relay. A `read` joins the `open` of the same
/// writer and time. A row in no slice is no evidence: no round holds it.
pub fn evidence(spans: &[Span], rows: &[CensusRow]) -> Vec<HashMap<RelayId, Evidence>> {
    let mut out: Vec<HashMap<RelayId, Evidence>> = Vec::new();
    out.resize_with(spans.len(), HashMap::new);
    // The first slice that ends after a time: the one that holds it, or the next one.
    let after = |at_ms: i64| spans.partition_point(|s| s.to_ms <= at_ms);
    let holds = |at_ms: i64| {
        let i = after(at_ms);
        spans
            .get(i)
            .is_some_and(|s| s.from_ms <= at_ms)
            .then_some(i)
    };
    for r in rows {
        match r.check {
            Check::Open(open) => {
                if let Some(i) = holds(r.at_ms) {
                    out[i].entry(r.relay).or_default().attempts.push(Attempt {
                        at_ms: r.at_ms,
                        writer: r.writer,
                        open,
                        read: None,
                    });
                }
            }
            Check::Live { last_at_ms } => {
                for i in after(r.at_ms)..spans.len() {
                    if spans[i].from_ms > last_at_ms {
                        break;
                    }
                    let e = out[i].entry(r.relay).or_default();
                    e.live.push((r.at_ms, last_at_ms));
                }
            }
            Check::Read(_) => {}
        }
    }
    for r in rows {
        if let Check::Read(read) = r.check
            && let Some(e) = holds(r.at_ms).and_then(|i| out[i].get_mut(&r.relay))
            && let Some(a) = e
                .attempts
                .iter_mut()
                .find(|a| (a.writer, a.at_ms) == (r.writer, r.at_ms) && a.read.is_none())
        {
            a.read = Some(read);
        }
    }
    out
}

impl Store {
    /// Gives `each` every stored round slice that overlaps `[from, to)`, in the order of time, with the evidence of each
    /// relay in it; with `only`, those relays with their hosts, the read is of their rows alone.
    pub async fn each_slice(
        &self,
        from: SystemTime,
        to: SystemTime,
        only: Option<&[(RelayId, u32)]>,
        mut each: impl FnMut(&Span, &HashMap<RelayId, Evidence>) + Send,
    ) -> Result<(), Error> {
        let mut spans: Vec<Span> = self
            .rounds(from, to)
            .await?
            .into_iter()
            .map(|r| Span {
                round: r.round,
                from_ms: r.started_ms,
                to_ms: r.finished_ms,
                unknown: r.unknown,
            })
            .collect();
        spans.sort_by_key(|s| s.from_ms);
        let rounds_a_read = match only {
            None => ROUNDS_A_READ,
            Some(_) => spans.len().max(1),
        };
        for part in spans.chunks(rounds_a_read) {
            let from = system_time(part[0].from_ms);
            let to = system_time(part[part.len() - 1].to_ms);
            let rows = match only {
                None => self.census_rows(from, to).await,
                Some(only) => self.census_rows_of(only, from, to).await,
            }?;
            for (span, found) in part.iter().zip(evidence(part, &rows)) {
                each(span, &found);
            }
        }
        Ok(())
    }
}

fn system_time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms.max(0).cast_unsigned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::doc::CheckStatus;
    use bigbrotr_core::relay_state::{CheckReason, Open, Read, Writer};

    use super::*;

    const SLICE_MS: i64 = 300_000;
    const T: i64 = 1_796_774_400_000;

    fn open(status: CheckStatus, reason: Option<CheckReason>) -> Open {
        Open {
            status,
            reason,
            http_status: None,
            retry_after: false,
            cf_mitigated: false,
            host_sockets: 0,
        }
    }

    fn row(at_ms: i64, writer: Writer, check: Check) -> CensusRow {
        CensusRow {
            relay: RelayId(1),
            host: 1,
            at_ms,
            round: 0,
            writer,
            check,
        }
    }

    fn span(round: u32, from_ms: i64, to_ms: i64) -> Span {
        Span {
            round,
            from_ms,
            to_ms,
            unknown: false,
        }
    }

    // Property: a connection is evidence of the slice that holds its `at`, the end not included, with the `read` of the
    // same writer and time; a `live` row of each slice that `[at, last_at]` overlaps; and a row in a time with no round
    // of none. Source of truth: docs/spec/census.md#health-evidence ("Rows are judged by time"), #canary ("Gaps").
    #[test]
    fn rows_by_time() {
        let (a, b, gap) = (T, T + SLICE_MS, T + 2 * SLICE_MS);
        let spans = [
            span(1, a, b),
            span(2, b, gap),
            span(3, gap + SLICE_MS, gap + 2 * SLICE_MS),
        ];
        let ok = Check::Open(open(CheckStatus::Ok, None));
        let read = |auth_challenge| {
            Check::Read(Read {
                status: CheckStatus::Ok,
                reason: None,
                auth_challenge,
            })
        };
        let live = |last_at_ms| Check::Live { last_at_ms };
        let rows = [
            row(a, Writer::Census, ok),
            row(a, Writer::Collect, ok),
            row(a, Writer::Census, read(true)),
            row(b, Writer::Collect, ok),
            row(b - 1, Writer::Collect, live(b)),
            row(gap, Writer::Collect, ok),
            row(gap, Writer::Collect, live(gap + SLICE_MS - 1)),
        ];
        let found = evidence(&spans, &rows);
        let of = |i: usize| found[i].get(&RelayId(1)).cloned().unwrap_or_default();
        let attempts = |i: usize| -> Vec<(i64, Writer, bool)> {
            let of = of(i).attempts;
            of.iter()
                .map(|a| (a.at_ms, a.writer, a.read.is_some()))
                .collect()
        };
        assert_eq!(
            attempts(0),
            [(a, Writer::Census, true), (a, Writer::Collect, false)]
        );
        assert_eq!(attempts(1), [(b, Writer::Collect, false)]);
        assert_eq!((of(0).live.len(), of(1).live.len()), (1, 1));
        assert_eq!(of(2), Evidence::default());
    }

    // Property: evidence from before the state of a relay began is none of it: in the slice in which a user unblocked it,
    // only the rows after that time count, and a slice that ended before it judges nothing. Source of truth:
    // docs/spec/census.md#life-cycle ("Every change is logged": the log holds each state from its time on).
    #[test]
    fn evidence_starts_with_the_state() {
        let attempt = |at_ms| Attempt {
            at_ms,
            writer: Writer::Census,
            open: open(CheckStatus::Ok, None),
            read: None,
        };
        let e = Evidence {
            attempts: vec![attempt(T + 99), attempt(T + 100)],
            live: Vec::new(),
        };
        let slice = span(1, T, T + SLICE_MS).slice(T + 100, Some(&e));
        assert_eq!(
            slice.map(|s| (s.from_ms, s.attempts.len(), s.attempts[0].at_ms)),
            Some((T + 100, 1, T + 100))
        );
        assert_eq!(
            span(1, T - SLICE_MS, T + 100).slice(T + 100, Some(&e)),
            None
        );
    }
}
