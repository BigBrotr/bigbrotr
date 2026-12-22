//! The judgement of a round (docs/spec/census.md#health-evidence, #life-cycle, #registry-writes): the evidence of its
//! slice, which is the checks of the round and the rows of collect in it, goes through the one rule of
//! `core::relay_state`, and each change of state, health or outcome into the registry with its log row.
//!
//! The rows are judged by time: an `open` with its `read` in the slice that holds its `at`, a `live` row in each slice
//! that `[at, last_at]` overlaps. A slice stored `unknown` discards the rows of collect in it and ends both runs of
//! failures of every relay, also of one with no row in it.
//!
//! `Judge` keeps each relay as the rule left it, with the counters that no table holds: the failed rounds and the
//! failed connections of collect in a row, and the last answered round. A relay that it does not hold, or whose
//! registry row another writer changed (a `relay block`, a new address), is read from the registry and the head of its
//! state log, and its counters come from the stored rounds and checks since its state began (`Judge::load`): so a
//! census that starts again judges as one that never stopped. Evidence from before the state of a relay began is not
//! evidence of it.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{Health, RelayState};
use bigbrotr_core::relay_state::{
    self, Attempt, DOWN_DORMANT_MS, Open, Read, Relay, Slice, Writer,
};
use bigbrotr_store::Store;
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::census_reads::{CensusRelay, CensusRow, Check, LogHead};
use bigbrotr_store::pg::rows::relay_state::{Change, Judged, Judgement};
use bigbrotr_store::writer::{CheckKind, CheckRow};

use crate::Error;
use crate::checks::{DORMANT_MS, system_time, unix_ms};
use crate::cycle::SLICE_MS;

/// How far back the counters of a relay are read again: past the longest time that the rule measures from the last
/// answered round. An older answer gives the same judgement as one of this age.
const WINDOW_MS: i64 = DOWN_DORMANT_MS + SLICE_MS;
/// The rounds of one read of the checks in `Judge::load`: 6 hours, so the rows of a week are never in memory at once.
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

/// The rows of one relay in one slice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Evidence {
    attempts: Vec<Attempt>,
    live: Vec<(i64, i64)>,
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
        spans.get(i).is_some_and(|s| s.from_ms <= at_ms).then_some(i)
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

/// A check of the open round as the rule reads it: what `Store::census_rows` gives of its stored row.
fn stored(c: &CheckRow) -> Option<CensusRow> {
    let check = match c.kind {
        CheckKind::Open => Check::Open(Open {
            status: c.status,
            reason: c.reason,
            http_status: c.http_status,
            retry_after: c.retry_after.is_some(),
            cf_mitigated: c.cf_mitigated.is_some(),
            host_sockets: c.host_sockets,
        }),
        CheckKind::Read => Check::Read(Read {
            status: c.status,
            reason: c.reason,
            auth_challenge: c.auth_challenge,
        }),
        _ => return None,
    };
    Some(CensusRow {
        relay: RelayId(c.relay),
        host: c.host,
        at_ms: c.at_ms,
        round: c.round,
        writer: Writer::Census,
        check,
    })
}

/// A relay between two rounds.
#[derive(Clone, Debug)]
struct Known {
    relay: Relay,
    /// `relay.state_at` of the registry row that the census last read or wrote: another value is a change by another
    /// writer, also one that ended in the same state.
    state_at: SystemTime,
    /// The first time whose rows are evidence of the relay in this state.
    since_ms: i64,
}

impl Known {
    /// The part of `span` after the state of the relay began, with the rows of `e` in it; `None` when there is none.
    fn slice(&self, span: &Span, e: Option<&Evidence>) -> Option<Slice> {
        let from_ms = span.from_ms.max(self.since_ms);
        (from_ms < span.to_ms).then(|| Slice {
            round: span.round,
            from_ms,
            to_ms: span.to_ms,
            unknown: span.unknown,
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

/// The changes of `relay`, the relay `id`, in `slice`, in the order of `at`, and the relay after them. Pure: the rule
/// is `core::relay_state::judge`; here its changes become the conditional writes of the registry. Two changes in one
/// ms are 1 µs apart, because `(relay, at)` is the key of the log.
pub fn judge(id: RelayId, relay: &Relay, slice: &Slice) -> (Relay, Vec<Judged>) {
    let (after, _, changes) = relay_state::judge(relay, slice);
    let mut from = (relay.state, relay.health);
    let mut last: Option<SystemTime> = None;
    let judged = changes
        .into_iter()
        .map(|c| {
            let at = last.map_or(system_time(c.at_ms), |l| {
                system_time(c.at_ms).max(l + Duration::from_micros(1))
            });
            last = Some(at);
            let (from_state, from_health) = std::mem::replace(&mut from, (c.to_state, c.health));
            Judged {
                change: Change {
                    // The id of a `relay` row, whose key is an i32.
                    relay: id.0.cast_signed(),
                    at,
                    state: c.to_state,
                    health: c.health,
                    alias_of: None,
                    round_outcome: Some(c.outcome),
                    reason: c.reason.as_str().to_owned(),
                    round: Some(c.round.cast_signed()),
                },
                from_state,
                from_health,
                recheck_at: (c.to_state == RelayState::Dormant)
                    .then(|| system_time(c.at_ms.saturating_add(DORMANT_MS))),
            }
        })
        .collect();
    (after, judged)
}

/// What a round decided: each relay that it judged as it is after it, and the changes to write.
#[derive(Debug, Default)]
pub struct Decision {
    after: HashMap<RelayId, Relay>,
    judged: Vec<Judged>,
}

/// The relays of a census run as its rounds judged them.
#[derive(Debug, Default)]
pub struct Judge {
    known: HashMap<RelayId, Known>,
}

impl Judge {
    /// The evidence of the slice `[from_ms, to_ms)`: `rows`, the checks of its round, and the stored rows of collect.
    /// The registry is read here, after the last check of the round, so a relay that a user blocked meanwhile is not
    /// judged, and one that another writer changed is loaded again.
    pub async fn read(
        &mut self,
        store: &Store,
        span: &Span,
        rows: &[CheckRow],
    ) -> Result<HashMap<RelayId, Evidence>, Error> {
        let collect = store
            .census_rows(system_time(span.from_ms), system_time(span.to_ms))
            .await
            .map_err(Error::Store)?
            .into_iter()
            .filter(|r| r.writer == Writer::Collect);
        let rows: Vec<CensusRow> = rows.iter().filter_map(stored).chain(collect).collect();
        let mut found = evidence(std::slice::from_ref(span), &rows)
            .pop()
            .unwrap_or_default();
        let registry: HashMap<RelayId, CensusRelay> = store
            .census_relays()
            .await
            .map_err(Error::Store)?
            .relays
            .into_iter()
            .map(|r| (r.id, r))
            .collect();
        self.known.retain(|id, k| {
            registry.get(id).is_some_and(|r| {
                (r.state, r.health, r.state_at) == (k.relay.state, k.relay.health, k.state_at)
            })
        });
        found.retain(|id, _| registry.contains_key(id));
        let load: Vec<&CensusRelay> = found
            .keys()
            .filter(|id| !self.known.contains_key(id))
            .filter_map(|id| registry.get(id))
            .collect();
        self.load(store, &load, span.from_ms).await?;
        Ok(found)
    }

    /// Reads `relays` as the rule left them at `until_ms`: state, health and the last outcome from the registry and
    /// the heads of the state log; the counters of an `active` relay from the rounds and checks stored since its state
    /// began, at most `WINDOW_MS` back. A `dormant` relay has none: one answered round brings it back, if it was ever
    /// `active` or an alias.
    async fn load(
        &mut self,
        store: &Store,
        relays: &[&CensusRelay],
        until_ms: i64,
    ) -> Result<(), Error> {
        if relays.is_empty() {
            return Ok(());
        }
        let ids: Vec<RelayId> = relays.iter().map(|r| r.id).collect();
        let heads: HashMap<RelayId, LogHead> = store
            .state_log_heads(&ids)
            .await
            .map_err(Error::Store)?
            .into_iter()
            .map(|h| (h.relay, h))
            .collect();
        let floor = until_ms.saturating_sub(WINDOW_MS);
        let (mut active, mut loaded): (HashMap<RelayId, Known>, HashMap<RelayId, Known>) = relays
            .iter()
            .map(|r| (r.id, known(r, heads.get(&r.id), floor)))
            .partition(|(_, k)| k.relay.state == RelayState::Active);
        replay(store, &mut active, floor, until_ms).await?;
        loaded.extend(active);
        for r in relays {
            let Some(k) = loaded.get_mut(&r.id) else {
                continue;
            };
            // The stored rows are what the census judged from, and the registry is what it wrote.
            (k.relay.state, k.relay.health) = (r.state, r.health);
            k.relay.outcome = heads
                .get(&r.id)
                .and_then(|h| h.newest.as_ref())
                .and_then(|c| c.round_outcome);
        }
        self.known.extend(loaded);
        Ok(())
    }

    /// Judges `span` with the evidence `found` of it, and writes nothing: each relay with a row in it, and in a slice
    /// stored `unknown` each relay that the census knows, whose runs of failures it ends. The same evidence gives the
    /// same decision: the caller can judge a slice again as `unknown`.
    pub fn decide(&self, span: &Span, found: &HashMap<RelayId, Evidence>) -> Decision {
        let ids: HashSet<RelayId> = match span.unknown {
            true => self.known.keys().copied().collect(),
            false => found.keys().copied().collect(),
        };
        let mut out = Decision::default();
        for id in ids {
            let Some(k) = self.known.get(&id) else {
                continue;
            };
            let Some(slice) = k.slice(span, found.get(&id)) else {
                continue;
            };
            let (after, judged) = judge(id, &k.relay, &slice);
            out.after.insert(id, after);
            out.judged.extend(judged);
        }
        out
    }

    /// Writes the changes of `decision` on the session of the census lock (`CensusLock::judge`), in one transaction,
    /// and keeps the relays as it left them. A relay whose registry row changed since the read has no change written
    /// (`Stale`): it is forgotten, and read again with its next row. `Err`: nothing is written.
    pub async fn write(&mut self, lock: &CensusLock, decision: Decision) -> Result<(), Error> {
        let Decision { after, judged } = decision;
        let written = match judged.is_empty() {
            true => Vec::new(),
            false => lock.judge(&judged).await.map_err(Error::Store)?,
        };
        for (id, relay) in after {
            if let Some(k) = self.known.get_mut(&id) {
                k.relay = relay;
            }
        }
        for (j, result) in judged.iter().zip(written) {
            let id = RelayId(j.change.relay.cast_unsigned());
            match result {
                Judgement::Written => {
                    if j.change.state != j.from_state
                        && let Some(k) = self.known.get_mut(&id)
                    {
                        k.state_at = j.change.at;
                    }
                }
                Judgement::Stale => {
                    tracing::info!(relay = id.0, "a relay changed while its round was judged: the round changes nothing of it");
                    self.known.remove(&id);
                }
            }
        }
        Ok(())
    }

    /// The health of `relay` after the last round; `unknown` for a relay that the census does not judge.
    pub fn health(&self, relay: RelayId) -> Health {
        self.known
            .get(&relay)
            .map_or(Health::Unknown, |k| k.relay.health)
    }
}

/// `r` before its stored rounds are read (`Judge::replay`), from its registry row and the head `h` of its log: the
/// last answered round is the change that made it `active`, or `floor` when that is older.
fn known(r: &CensusRelay, h: Option<&LogHead>, floor: i64) -> Known {
    let entry = h.and_then(|h| h.state_change.as_ref());
    let entered_ms = unix_ms(entry.map_or(r.state_at, |c| c.at));
    let since_ms = match entry {
        // The round that wrote the change judged the row at that time.
        Some(c) if c.round.is_some() => entered_ms.saturating_add(1),
        Some(_) => entered_ms,
        None => i64::MIN,
    };
    let last_answered_ms = match r.state {
        RelayState::Active => Some(entered_ms.max(floor)),
        _ => h.filter(|h| h.ever_active_or_alias).map(|_| entered_ms),
    };
    Known {
        relay: Relay {
            state: r.state,
            health: r.health,
            reason: entry.map(|c| c.reason.clone()).unwrap_or_default(),
            last_answered_ms,
            refused_since_ms: r.refused_since.map(unix_ms),
            refused_403_only: false,
            cf_mitigated: false,
            failed_rounds: 0,
            collect_failed_run: 0,
            outcome: None,
        },
        state_at: r.state_at,
        since_ms,
    }
}

/// Runs `active`, relays that are `active`, through the stored rounds of `[floor, until_ms)` since their state began.
async fn replay(
    store: &Store,
    active: &mut HashMap<RelayId, Known>,
    floor: i64,
    until_ms: i64,
) -> Result<(), Error> {
    let since = active.values().map(|k| k.since_ms.max(floor)).min();
    let Some(since) = since.filter(|s| *s < until_ms) else {
        return Ok(());
    };
    let mut spans: Vec<Span> = store
        .rounds(system_time(since), system_time(until_ms))
        .await
        .map_err(Error::Store)?
        .into_iter()
        .map(|r| Span {
            round: r.round,
            from_ms: r.started_ms,
            to_ms: r.finished_ms,
            unknown: r.unknown,
        })
        .collect();
    spans.sort_by_key(|s| s.from_ms);
    for part in spans.chunks(ROUNDS_A_READ) {
        let (from, to) = (part[0].from_ms, part[part.len() - 1].to_ms);
        let rows = store
            .census_rows(system_time(from), system_time(to))
            .await
            .map_err(Error::Store)?;
        for (span, found) in part.iter().zip(evidence(part, &rows)) {
            for (id, k) in active.iter_mut() {
                let e = found.get(id);
                if (e.is_some() || span.unknown)
                    && let Some(slice) = k.slice(span, e)
                {
                    k.relay = relay_state::judge(&k.relay, &slice).0;
                }
            }
        }
    }
    Ok(())
}
