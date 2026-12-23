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
//!
//! The run of refusals (docs/spec/census.md#refusals) is a counter that a table holds, `refused_since` of
//! `relay_status`, as other surfaces read it; its two facts, whether each refusal was HTTP 403 and had `cf-mitigated`,
//! come from the stored checks of the run. A round that is HTTP 403 in such a run of 7 days or more gives the host the
//! pause of the 403 rule, and the first round that is not ends it (`Rule403`).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::relay_state::{
    self, Attempt, ChangeReason, CheckReason, DOWN_DORMANT_MS, Open, Outcome, Read, Relay, Round,
    Slice, Words, Writer,
};
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{RelayId, unix_ms};
use bigbrotr_net::dial::Resolve;
use bigbrotr_store::Store;
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::census_reads::{CensusRelay, CensusRow, Check, LogHead};
use bigbrotr_store::pg::rows::relay_state::{Change, Judged, Judgement};
use bigbrotr_store::writer::{CheckKind, CheckRow};

use futures_util::StreamExt;

use crate::Error;
use crate::canary::{Family, Tally};
use crate::checks::{DORMANT_MS, Net, PARALLEL, system_time};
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
    url: RelayUrl,
    host: u32,
    relay: Relay,
    /// `refused_since` of `relay_status` at the last read of the registry.
    refused_since: Option<SystemTime>,
    /// `relay.state_at` of the registry row that the census last read or wrote: another value is a change by another
    /// writer, also one that ended in the same state.
    state_at: SystemTime,
    /// The first time whose rows are evidence of the relay in this state.
    since_ms: i64,
    /// `at` of the newest row of its state log: each later change comes after it.
    logged: Option<SystemTime>,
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

/// `relay`, the relay `id`, after `slice`, its rounds in it and its changes, both in the order of `at`. Pure: the rule
/// is `core::relay_state::judge`; here its changes become the conditional writes of the registry. A change in the ms
/// of the one before it, or of the newest row of the log (`logged`), comes 1 ms after it: `(relay, at)` is the key of
/// the log, and its copy in ClickHouse holds ms.
pub fn judge(
    id: RelayId,
    relay: &Relay,
    logged: Option<SystemTime>,
    slice: &Slice,
) -> (Relay, Vec<Round>, Vec<Judged>) {
    let (after, rounds, changes) = relay_state::judge(relay, slice);
    let mut from = (relay.state, relay.health);
    let mut last = logged;
    let judged = changes
        .into_iter()
        .map(|c| {
            let at = last.map_or(system_time(c.at_ms), |l| {
                system_time(c.at_ms).max(l + Duration::from_millis(1))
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
    (after, rounds, judged)
}

/// What a round of a relay does to the pause of its host by the 403 rule (docs/spec/census.md#refusals).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule403 {
    /// HTTP 403 in a run of 7 days or more that holds no other refusal: 24 h from that round.
    Pauses,
    /// The first round that is no HTTP 403 after such a run.
    Ends,
}

impl Rule403 {
    /// What `rounds`, which took a relay from `before` to `after`, do, with the time of the round that does it.
    fn of(before: &Relay, after: &Relay, rounds: &[Round]) -> Option<(i64, Rule403)> {
        let holds = |r: &Relay, at_ms| relay_state::words(r, at_ms).is_some_and(Words::daily);
        let refused = rounds.iter().rfind(|r| r.outcome == Outcome::Refused);
        if let Some(refused) = refused.filter(|r| holds(after, r.at_ms)) {
            return Some((refused.at_ms, Rule403::Pauses));
        }
        let last = rounds.last()?.at_ms;
        (holds(before, last) && !holds(after, last)).then_some((last, Rule403::Ends))
    }
}

/// What a round decided: each relay that it judged as it is after it, the changes to write, the hosts whose pause the
/// 403 rule begins, renews or ends, and how the relays that were `up` before it did.
#[derive(Debug, Default)]
pub struct Decision {
    after: HashMap<RelayId, Relay>,
    judged: Vec<Judged>,
    /// By the time of the round, with the host.
    rules: Vec<(i64, u32, Rule403)>,
    pub tally: Tally,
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
        for (id, k) in &mut self.known {
            k.refused_since = registry.get(id).and_then(|r| r.refused_since);
        }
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
    /// `active` or an alias. A run of refusals that began before those rounds, and that of a `dormant` relay, comes
    /// from the checks of that relay since its first refusal (`refusals`).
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
        let mut loaded: HashMap<RelayId, Known> = relays
            .iter()
            .map(|r| (r.id, known(r, heads.get(&r.id), floor)))
            .collect();
        refusals(store, &mut loaded, floor, until_ms).await?;
        let (mut active, mut loaded): (HashMap<RelayId, Known>, HashMap<RelayId, Known>) = loaded
            .into_iter()
            .partition(|(_, k)| k.relay.state == RelayState::Active);
        replay(store, &mut active, floor, until_ms, None).await?;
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

    /// Takes out of `found` the failed connections of collect to the relays that only the family `lost` reaches, in a
    /// round whose canary lost it (docs/spec/census.md#canary, "Per family"). A row of collect does not say which
    /// families it tried, so the resolver of the checks says which ones the host has; a host with no answer keeps its
    /// rows. So does a relay of an overlay network: no address family reaches it, and its name is never resolved
    /// (docs/spec/census.md#dial-guard, rule 1).
    pub async fn without<R: Resolve + Sync>(
        &self,
        net: &Net<R>,
        lost: Family,
        found: &mut HashMap<RelayId, Evidence>,
    ) {
        let failed = |a: &Attempt| {
            a.writer == Writer::Collect
                && a.open.status == CheckStatus::Fail
                && matches!(
                    a.open.reason,
                    Some(CheckReason::Timeout | CheckReason::PortClosed | CheckReason::Unreachable)
                )
        };
        let urls: Vec<(RelayId, RelayUrl)> = found
            .iter()
            .filter(|(_, e)| e.attempts.iter().any(failed))
            .filter_map(|(id, _)| Some((*id, self.known.get(id)?.url.clone())))
            .filter(|(_, url)| url.network() == Network::Clearnet)
            .collect();
        let only = futures_util::stream::iter(urls)
            .map(|(id, url)| async move {
                let ips = match url.ip() {
                    Some(ip) => vec![ip],
                    None => net.resolver.lookup(url.host()).await.unwrap_or_default(),
                };
                let only = !ips.is_empty() && ips.iter().all(|ip| Family::of(ip) == lost);
                only.then_some(id)
            })
            .buffer_unordered(PARALLEL)
            .collect::<Vec<_>>()
            .await;
        for id in only.into_iter().flatten() {
            if let Some(e) = found.get_mut(&id) {
                e.attempts.retain(|a| !failed(a));
            }
        }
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
            let (after, rounds, judged) = judge(id, &k.relay, k.logged, &slice);
            if k.relay.health == Health::Up
                && let Some(last) = rounds.last()
            {
                out.tally.up += 1;
                out.tally.failed += usize::from(last.outcome == Outcome::Failed);
            }
            if let Some((at_ms, rule)) = Rule403::of(&k.relay, &after, &rounds) {
                out.rules.push((at_ms, k.host, rule));
            }
            out.after.insert(id, after);
            out.judged.extend(judged);
        }
        // Two relays of one host can say the opposite in one round: the later one holds.
        out.rules
            .sort_unstable_by_key(|(at_ms, host, _)| (*at_ms, *host));
        out
    }

    /// Writes `decision` on the session of the census lock and keeps the relays as it left them: `refused_since` of
    /// each relay whose run of refusals began or ended, the pauses of the 403 rule, then the changes, in one
    /// transaction (`CensusLock::judge`). A relay whose registry row changed since the read has no change written
    /// (`Stale`): it is forgotten, and read again with its next row. `Err`: no change is written. What was written of
    /// the refusals before it stays until the next round of the relay, which compares `refused_since` with the registry
    /// again.
    pub async fn write(&mut self, lock: &CensusLock, decision: Decision) -> Result<(), Error> {
        let Decision {
            after,
            judged,
            rules,
            ..
        } = decision;
        for (id, relay) in &after {
            let since = relay.refused_since_ms.map(system_time);
            if self.known.get(id).is_some_and(|k| k.refused_since != since) {
                lock.refused_since(*id, since).await.map_err(Error::Store)?;
            }
        }
        for (at_ms, host, rule) in rules {
            let at = system_time(at_ms);
            match rule {
                Rule403::Pauses => lock.pause_403(host, at).await,
                Rule403::Ends => lock.end_403(host, at).await,
            }
            .map_err(Error::Store)?;
        }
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
                    if let Some(k) = self.known.get_mut(&id) {
                        k.logged = Some(j.change.at);
                        if j.change.state != j.from_state {
                            k.state_at = j.change.at;
                        }
                    }
                }
                Judgement::Stale => {
                    tracing::info!(
                        relay = id.0,
                        "a relay changed while its round was judged: the round changes nothing of it"
                    );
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

/// `r` before its stored rounds are read (`replay`), from its registry row and the head `h` of its log: the
/// last answered round is the change that made it `active`, or `floor` when that is older. A run of refusals from
/// before its state is no evidence of it, as every other row (a relay that a user blocked for a month and took back),
/// but the run whose 30 days made it `dormant`.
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
    let made_dormant = entry.is_some_and(|c| c.reason == ChangeReason::Refused30d.as_str());
    let refused_since_ms = r
        .refused_since
        .map(unix_ms)
        .filter(|since| made_dormant || *since >= since_ms);
    Known {
        url: r.url.clone(),
        host: r.host,
        refused_since: r.refused_since,
        relay: Relay {
            state: r.state,
            health: r.health,
            reason: entry.map(|c| c.reason.clone()).unwrap_or_default(),
            last_answered_ms,
            refused_since_ms,
            refused_403_only: false,
            cf_mitigated: false,
            failed_rounds: 0,
            collect_failed_run: 0,
            outcome: None,
        },
        state_at: r.state_at,
        since_ms,
        logged: h.and_then(|h| h.newest.as_ref()).map(|c| c.at),
    }
}

/// Gives each relay of `loaded` whose run of refusals `replay` cannot give, as it began before the rounds of
/// `[floor, until_ms)` or the relay is `dormant`, that run as the rule has it from its first refusal on; an `active`
/// relay with a later run starts with none.
async fn refusals(
    store: &Store,
    loaded: &mut HashMap<RelayId, Known>,
    floor: i64,
    until_ms: i64,
) -> Result<(), Error> {
    let mut runs: HashMap<RelayId, Known> = HashMap::new();
    for (id, k) in loaded.iter_mut() {
        let Some(since_ms) = k.relay.refused_since_ms.take() else {
            continue;
        };
        if k.relay.state == RelayState::Active && since_ms >= k.since_ms.max(floor) {
            continue;
        }
        // Never validated and `dormant`: no round moves its state, so the rule gives the run alone.
        let relay = Relay {
            state: RelayState::Dormant,
            last_answered_ms: None,
            ..k.relay.clone()
        };
        let run = Known {
            relay,
            since_ms,
            ..k.clone()
        };
        runs.insert(*id, run);
    }
    let only: Vec<(RelayId, u32)> = runs.iter().map(|(id, k)| (*id, k.host)).collect();
    replay(store, &mut runs, i64::MIN, until_ms, Some(&only)).await?;
    for (id, run) in runs {
        if let Some(k) = loaded.get_mut(&id) {
            k.relay.refused_since_ms = run.relay.refused_since_ms;
            k.relay.refused_403_only = run.relay.refused_403_only;
            k.relay.cf_mitigated = run.relay.cf_mitigated;
        }
    }
    Ok(())
}

/// Runs the relays of `active` through the stored rounds of `[floor, until_ms)` since their state began; with `only`,
/// those relays and their hosts, the read is of their rows alone.
async fn replay(
    store: &Store,
    active: &mut HashMap<RelayId, Known>,
    floor: i64,
    until_ms: i64,
    only: Option<&[(RelayId, u32)]>,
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
    let rounds_a_read = match only {
        None => ROUNDS_A_READ,
        Some(_) => spans.len().max(1),
    };
    for part in spans.chunks(rounds_a_read) {
        let from = system_time(part[0].from_ms);
        let to = system_time(part[part.len() - 1].to_ms);
        let rows = match only {
            None => store.census_rows(from, to).await,
            Some(only) => store.census_rows_of(only, from, to).await,
        }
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::UNIX_EPOCH;

    use bigbrotr_core::url::canonical;

    use super::*;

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

    // Property: a change never has the time of another log row of its relay: a check in the ms of the validation of the
    // relay gives a change 1 ms after it, and a second change in that ms one ms more, each from the state and health
    // that the one before left. Source of truth: the key `(relay, at)` of `relay_state_log`
    // (docs/spec/data.md#postgresql) and the ms of its copy (docs/spec/data.md#relays); the case worked out here.
    #[test]
    fn changes_never_share_a_time() {
        let failed = |writer| Attempt {
            at_ms: T,
            writer,
            open: open(CheckStatus::Fail, Some(CheckReason::Timeout)),
            read: None,
        };
        let answered = Attempt {
            open: open(CheckStatus::Ok, None),
            read: Some(Read {
                status: CheckStatus::Ok,
                reason: None,
                auth_challenge: false,
            }),
            ..failed(Writer::Census)
        };
        let slice = Slice {
            round: 7,
            from_ms: T,
            to_ms: T + SLICE_MS,
            unknown: false,
            live: Vec::new(),
            attempts: vec![failed(Writer::Census), answered],
        };
        let logged = Some(system_time(T));
        let (after, rounds, judged) = judge(RelayId(1), &Relay::validated(T), logged, &slice);
        assert_eq!((after.health, rounds.len()), (Health::Up, 2));
        let got: Vec<_> = judged
            .iter()
            .map(|j| (unix_ms(j.change.at), j.from_health, j.change.health))
            .collect();
        assert_eq!(
            got,
            [
                (T + 1, Health::Unknown, Health::Flaky),
                (T + 2, Health::Flaky, Health::Up)
            ]
        );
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
        let known = Known {
            url: canonical("wss://r.example").unwrap(),
            host: 1,
            refused_since: None,
            relay: Relay::validated(T),
            state_at: UNIX_EPOCH,
            since_ms: T + 100,
            logged: None,
        };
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
        let slice = known.slice(&span(1, T, T + SLICE_MS), Some(&e));
        assert_eq!(
            slice.map(|s| (s.from_ms, s.attempts.len(), s.attempts[0].at_ms)),
            Some((T + 100, 1, T + 100))
        );
        assert_eq!(known.slice(&span(1, T - SLICE_MS, T + 100), Some(&e)), None);
    }
}
