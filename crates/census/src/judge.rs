//! The judgement of a round (docs/spec/census.md#health-evidence, #life-cycle, #registry-writes): the evidence of its
//! slice (`store::evidence`), which is the checks of the round and the rows of collect in it, goes through the one rule
//! of `core::relay_state`, and each change of state, health or outcome into the registry with its log row. A slice
//! stored `unknown` discards the rows of collect in it and ends both runs of failures of every relay, also of one with
//! no row in it.
//!
//! `Judge` keeps each relay as the rule left it, with the counters that no table holds: the failed rounds and the
//! failed connections of collect in a row, and the last answered round. A relay that it does not hold, or whose
//! registry row another writer changed (a `relay block`, a new address), is read from the registry and the head of its
//! state log, and its counters come from the stored rounds and checks since its state began (`Judge::load`): so a
//! census that starts again judges as one that never stopped.
//!
//! The run of refusals (docs/spec/census.md#refusals) is a counter that a table holds, `refused_since` of
//! `relay_status`, as other surfaces read it; its two facts, whether each refusal was a flat no and had `cf-mitigated`,
//! come from the stored checks of the run. A flat no in such a run of 7 days or more gives the host the
//! pause of the 403 rule, and the first round that is not ends it (`Rule403`).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::pace::{OPEN_READ_S, OwnHosts};
use bigbrotr_core::relay_state::{
    self, Attempt, ChangeReason, CheckReason, Open, Outcome, Read, Relay, Round, Slice, Words,
    Writer,
};
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{RelayId, retry, unix_ms};
use bigbrotr_net::dial::Resolve;
use bigbrotr_store::Store;
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::census_reads::{CensusRelay, CensusRow, Check, LogHead};
use bigbrotr_store::evidence::{Evidence, Span, WINDOW_MS, evidence};
use bigbrotr_store::pg::rows::health::Holds;
use bigbrotr_store::pg::rows::relay_state::{Change, Judged, Judgement};
use bigbrotr_store::writer::{CheckKind, CheckRow};

use futures_util::StreamExt;

use crate::Error;
use crate::canary::{Family, Tally};
use crate::checks::{DORMANT_MS, Net, PARALLEL, active_on, system_time};
use crate::cycle::SLICE_MS;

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
    /// The last round of the relay that this census judged.
    last: Option<Round>,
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
    /// A flat no (`Refusal::is_no`) in a run of 7 days or more that holds no other refusal: 24 h from that round.
    Pauses,
    /// The first round that is no flat no after such a run.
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
    /// With its last round of the slice, when it has one.
    after: HashMap<RelayId, (Relay, Option<Round>)>,
    judged: Vec<Judged>,
    /// Until when the word of each relay with evidence, or with a check that a pause left out, holds.
    holds: Vec<Holds>,
    /// By the time of the round, with the host.
    rules: Vec<(i64, u32, Rule403)>,
    pub tally: Tally,
}

/// The relays of a census run as its rounds judged them.
#[derive(Debug)]
pub struct Judge {
    known: HashMap<RelayId, Known>,
    /// The connections of an hour that the census opens to a host at most.
    part: u32,
    /// The hosts of the user, whose relays are planned each as if it stood alone.
    own: OwnHosts,
    /// The seconds between two checks of a relay in the plan of each host, at the last read of the registry.
    planned_s: HashMap<u32, u32>,
}

impl Judge {
    /// A judge that knows no relay yet, for a census whose part of a host is `part`, with the hosts `own` of the user.
    pub fn new(part: u32, own: OwnHosts) -> Judge {
        Judge {
            known: HashMap::new(),
            part,
            own,
            planned_s: HashMap::new(),
        }
    }

    /// How long the newest evidence keeps the word `health` of a relay of `host`: 3 of its longest intervals
    /// (docs/spec/census.md#health-word). No relay of a host is checked more often than the plan of the host says, and
    /// a `down` one waits up to the last step of the retry ladder.
    fn holds(&self, host: u32, health: Health) -> Duration {
        let host_s = u64::from(self.planned_s.get(&host).copied().unwrap_or(OPEN_READ_S));
        let longest_s = match health {
            Health::Down => host_s.max(retry::LATE_S),
            Health::Up | Health::Unknown => host_s,
        };
        Duration::from_secs(3 * longest_s)
    }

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
        let relays = store.census_relays().await.map_err(Error::Store)?.relays;
        let active_on = active_on(&relays);
        let hosts = relays
            .iter()
            .filter_map(|r| Some((r.host, r.url.host(), *active_on.get(&r.host)?)));
        self.planned_s = hosts
            .map(|(id, host, n)| (id, self.own.plan(host, n, self.part).interval_s))
            .collect();
        let registry: HashMap<RelayId, CensusRelay> =
            relays.into_iter().map(|r| (r.id, r)).collect();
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
        // A state that begins later than this read was written while the clock was ahead: it is older than the round.
        let ahead = span.to_ms.saturating_add(SLICE_MS);
        for k in self.known.values_mut().filter(|k| k.since_ms > ahead) {
            k.since_ms = span.from_ms;
        }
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

    /// Takes the silent connections of collect to Tor relays out of `found`, when nothing shows that Tor worked in the
    /// whole round (docs/spec/census.md#canary, "Tor"): it did not at the start (`worked`), or no Tor relay gave
    /// another result, to the census (`proved`) or to collect. Returns whether one gave one to collect.
    pub(crate) fn without_silent_tor(
        &self,
        worked: bool,
        proved: bool,
        found: &mut HashMap<RelayId, Evidence>,
    ) -> bool {
        let on_tor = |id: &RelayId| {
            let of = self.known.get(id);
            of.is_some_and(|k| k.url.network() == Network::Tor)
        };
        let silent = |a: &Attempt| {
            a.writer == Writer::Collect
                && a.open.status == CheckStatus::Fail
                && a.open.reason.is_some_and(crate::canary::silent_tor)
        };
        // A dial that the proxy did not take (`unknown`) is no result of a relay.
        let of_collect = |a: &Attempt| {
            a.writer == Writer::Collect && a.open.status != CheckStatus::Unknown && !silent(a)
        };
        let reached = found
            .iter()
            .any(|(id, e)| on_tor(id) && (!e.live.is_empty() || e.attempts.iter().any(of_collect)));
        if !(proved || (worked && reached)) {
            for (_, e) in found.iter_mut().filter(|(id, _)| on_tor(id)) {
                e.attempts.retain(|a| !silent(a));
            }
        }
        reached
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
            let Some(slice) = span.slice(k.since_ms, found.get(&id)) else {
                continue;
            };
            let (after, rounds, judged) = judge(id, &k.relay, k.logged, &slice);
            if k.relay.health == Health::Up
                && k.relay.failed_rounds == 0
                && let Some(last) = rounds.last()
            {
                out.tally.up += 1;
                out.tally.failed += usize::from(last.outcome == Outcome::Failed);
            }
            if let Some((at_ms, rule)) = Rule403::of(&k.relay, &after, &rounds) {
                out.rules.push((at_ms, k.host, rule));
            }
            let evidence_ms = relay_state::evidence_ms(&slice, after.health);
            if let Some(at_ms) = evidence_ms.or_else(|| relay_state::skipped_ms(&slice)) {
                out.holds.push(Holds {
                    relay: id.0.cast_signed(),
                    evidence_at: evidence_ms.map(system_time),
                    until: system_time(at_ms) + self.holds(k.host, after.health),
                });
            }
            out.after.insert(id, (after, rounds.last().copied()));
            out.judged.extend(judged);
        }
        // Two relays of one host can say the opposite in one round: the later one holds.
        out.rules
            .sort_unstable_by_key(|(at_ms, host, _)| (*at_ms, *host));
        out
    }

    /// Writes `decision` on the session of the census lock and keeps the relays as it left them: `refused_since` of
    /// each relay whose run of refusals began or ended, the pauses of the 403 rule, then the changes, in one
    /// transaction (`CensusLock::judge`), and until when the words hold (`CensusLock::hold`). A relay whose registry
    /// row changed since the read has no change written (`Stale`): it is forgotten, and read again with its next row.
    /// `Err`: no change is written. What was written of the refusals before it stays until the next round of the relay,
    /// which compares `refused_since` with the registry again.
    pub async fn write(&mut self, lock: &CensusLock, decision: Decision) -> Result<(), Error> {
        let Decision {
            after,
            judged,
            holds,
            rules,
            ..
        } = decision;
        for (id, (relay, _)) in &after {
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
        if !holds.is_empty() {
            lock.hold(&holds).await.map_err(Error::Store)?;
        }
        for (id, (relay, last)) in after {
            if let Some(k) = self.known.get_mut(&id) {
                k.relay = relay;
                k.last = last.or(k.last);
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
                        relay_id = id.0,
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

    /// Forgets the last round of each relay, so no 30166 rests on it.
    pub(crate) fn forget(&mut self) {
        self.known.values_mut().for_each(|k| k.last = None);
    }

    /// The last round of `relay` that was judged: what its 30166 rests on (docs/spec/nip66.md#rules, G1). `None`: this
    /// census has judged none since it started, or since another writer changed the relay.
    pub fn last(&self, relay: RelayId) -> Option<Round> {
        self.known.get(&relay)?.last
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
            refused_no_only: false,
            cf_mitigated: false,
            failed_rounds: 0,
            collect_failed_run: 0,
            outcome: None,
        },
        state_at: r.state_at,
        since_ms,
        logged: h.and_then(|h| h.newest.as_ref()).map(|c| c.at),
        last: None,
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
            k.relay.refused_no_only = run.relay.refused_no_only;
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
    let judge = |span: &Span, found: &HashMap<RelayId, Evidence>| {
        for (id, k) in active.iter_mut() {
            let e = found.get(id);
            if (e.is_some() || span.unknown)
                && let Some(slice) = span.slice(k.since_ms, e)
            {
                k.relay = relay_state::judge(&k.relay, &slice).0;
            }
        }
    };
    store
        .each_slice(system_time(since), system_time(until_ms), only, judge)
        .await
        .map_err(Error::Store)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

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
            to_ms: T + 300_000,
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
                (T + 1, Health::Unknown, Health::Unknown),
                (T + 2, Health::Unknown, Health::Up)
            ]
        );
    }
}
