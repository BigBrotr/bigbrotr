//! The validation of candidates by the census (docs/spec/census.md#validation): steps 1 to 3 of `net::validate` on
//! the `Net` of the run, then the alias test (`alias::Tester`), inside the budget that the census shares with collect
//! (docs/spec/collect.md#limits), the attempt ladder, and the write of each outcome on the session of the census lock
//! (docs/spec/census.md#registry-writes). The seeds of a release enter as candidates (`cycle::Held::seed`), and each
//! pass of the run validates the due ones.
//!
//! Budget, before each dial, in the turn of the host (`budget`, also of the alias test): the pause of
//! the host of the URL, its counts (`Coordination::url_host`), then the count of the dial (`Coordination::count_url`).
//! A host with no relay has no budget row yet: nothing counts its connections (docs/spec/collect.md#limits) but the
//! table of the process. A host whose budget is spent, there (`Turn::open`) or in its rows, or a budget that cannot be
//! read or counted, gets no connection and no write: the next pass tries again. A refused answer is no attempt: it
//! pauses the host for both roles, and the next attempt comes after the pause.
//!
//! Hostile relays: `net::validate` reads every answer within its timeouts; a relay text never enters a log or a row.

use std::collections::BTreeMap;
use std::time::SystemTime;

use bigbrotr_core::pace::{HOST_CONNS, RELAY_CONNS};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::addr::LIVE_PER_RELAY;
use bigbrotr_net::dial::Resolve;
use bigbrotr_net::validate::{self as steps, Failure, Validation as Step};
use bigbrotr_store::Store;
use bigbrotr_store::alias::Wrote;
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::chain;
use bigbrotr_store::discover::candidate;
use bigbrotr_store::pg::rows::candidate::{Attempt, Candidate, Status};
use bigbrotr_store::registry::Validation;
use futures_util::StreamExt;

use crate::Error;
use crate::alias::{Asks, PASS_MS, Tested, Tester, turn_of};
use crate::checks::{Net, PARALLEL, TOR_PARALLEL, system_time};
use crate::part::{Share, Use};

/// The attempts of a candidate, in ms after the first: +0, +10 min, +1 h, +1 day, +7 days (start values,
/// docs/spec/census.md#validation). After the failure of the last one the candidate is `expired`.
pub const LADDER_MS: [i64; 5] = [0, 600_000, 3_600_000, 86_400_000, 604_800_000];
/// The second attempt on a host name that does not exist comes this long after the first one, and is the last (start
/// value, docs/spec/census.md#validation).
pub const NO_NAME_MS: i64 = 86_400_000;
/// An attempt that found no route on this host, no Tor proxy, or no answer of its resolver, is no evidence on the relay:
/// it does not count, and it is made again this much later.
pub const AGAIN_MS: i64 = 3_600_000;
/// A discovery source that names an `expired` candidate this much after it expired makes it `waiting` again (start value,
/// docs/spec/census.md#validation).
pub const MENTION_MS: i64 = 30 * 86_400_000;
/// The candidates of one network in one pass at most: the oldest due ones first.
pub const PASS_MAX: u32 = 1_000;
/// The Tor hosts of a pass at once: half of the places on Tor stay with the checks of the rounds, for which a full
/// queue of attempts, of up to 40 s each, would be a wait of minutes.
const TOR_HOSTS: usize = TOR_PARALLEL / 2;

/// How one attempt ended, for its write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Steps 1 to 3 passed: the candidate enters the registry.
    Passed,
    /// A failed attempt: it counts on the ladder.
    Failed(Failure),
    /// No attempt counted: a refused answer, a pause of the host, or no evidence on the relay. The next attempt
    /// comes at this time.
    Later(SystemTime),
    /// No connection: `networks` of the file does not hold the network of the URL (docs/spec/census.md#networks). Nothing
    /// is written, so the candidate stays due, and the first pass that dials the network takes it.
    NotDialled,
    /// No connection: the budget of the host is spent, or that of the URL in the table of the process, or the budget
    /// was not read or counted. Nothing is written, and the next pass tries again.
    Late,
}

/// One attempt on `url` at `at_ms`, the time of its write (`written`): the turn of its host (`Net::turn`), `HOST_GAP`
/// after any other open of the census to it, then the budget of the host at the time that the turn came, then steps 1
/// to 3 on `net`. A refused answer writes its pause into the rows of the host, for collect.
pub async fn attempt<R: Resolve + Sync>(net: &Net<R>, url: &RelayUrl, at_ms: i64) -> Outcome {
    let again = Outcome::Later(system_time(at_ms.saturating_add(AGAIN_MS)));
    if !net.guard.dials(url.network()) {
        return Outcome::NotDialled;
    }
    let turn = net.turn(url).await;
    let _place = net.tor_place(url.network()).await;
    // The dial counts at the time that the turn came, which can be long after `at_ms`.
    let at = system_time(net.clock.unix_ms());
    let kept = if net.beside_live { LIVE_PER_RELAY } else { 0 };
    match budget_beside(net, url, at, Share::Unit, (kept, 0)).await {
        Budget::Dial => {}
        Budget::Paused(until) => return Outcome::Later(until),
        Budget::Late(_) => return Outcome::Late,
    }
    // The attempt is one open of the census to its host: it holds the turn of the host to its end. On the heap: the
    // future of a dial is large, and each caller would hold it.
    let step = Box::pin(steps::attempt(url, &net.guard, &net.resolver, &net.table));
    let Ok(step) = turn.open(step).await else {
        return Outcome::Late;
    };
    match step {
        Step::Pass => Outcome::Passed,
        Step::Fail(f) if f.reason == CheckReason::Monitor => again,
        Step::Fail(f) => Outcome::Failed(f),
        Step::Paused(pause) => Outcome::Later(system_time(pause.until_ms)),
        // `steps::attempt` paused the host in the table of the process; its rows in PostgreSQL get it too.
        Step::Refused(..) => write_pause(net, url, at)
            .await
            .map_or(again, Outcome::Later),
    }
}

/// What the budget allows for one dial to a URL: a candidate, a URL of the alias test, or a relay of the canary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Budget {
    /// The dial is counted, or its host has no relay yet: nothing counts its connections.
    Dial,
    /// The pause of the host runs to this time: no dial.
    Paused(SystemTime),
    /// No dial: the budget of the relay or of its host is spent, and has the room at this time. `None`: it was not read or
    /// counted, or nothing counts the dial beside a check by hand.
    Late(Option<SystemTime>),
}

/// The budget of one dial to `url` at `at`: its room (`room`), then its count, in the part of the census with `share`
/// and in the shared budget (`Coordination::count_url`). It leaves the live socket of a relay its last connections
/// (`Net::for_live`).
pub(crate) async fn budget<R>(
    net: &Net<R>,
    url: &RelayUrl,
    at: SystemTime,
    share: Share,
) -> Budget {
    budget_beside(net, url, at, share, (net.for_live(), 0)).await
}

/// `budget`, for a dial that leaves `kept` new connections, of the relay and of its host (`room`).
pub(crate) async fn budget_beside<R>(
    net: &Net<R>,
    url: &RelayUrl,
    at: SystemTime,
    share: Share,
    kept: (usize, usize),
) -> Budget {
    let room = room(net, url, at, kept).await;
    if room != Budget::Dial {
        return room;
    }
    net.parts
        .count(url.host(), share, bigbrotr_core::unix_ms(at));
    match net.coordination.count_url(url, at).await {
        Ok(false) if !net.asks_uncounted() => Budget::Late(None),
        Ok(_) => Budget::Dial,
        Err(e) => {
            tracing::warn!(error = %e, "a connection is not counted: the dial waits");
            Budget::Late(None)
        }
    }
}

/// Whether a dial to `url` at `at` has room: the pause of its host in the table of the process and in PostgreSQL, and
/// the budgets (`Coordination::url_host`). `kept`: the new connections that stay with the live sockets, of the relay of
/// `url` and of its host.
pub(crate) async fn room<R>(
    net: &Net<R>,
    url: &RelayUrl,
    at: SystemTime,
    kept: (usize, usize),
) -> Budget {
    if let Some(pause) = net.table.paused(url) {
        return Budget::Paused(system_time(pause.until_ms));
    }
    let (row, host) = match net.coordination.url_host(url, at).await {
        Err(e) => {
            tracing::warn!(error = %e, "the budget of a host is not read: the dial waits");
            return Budget::Late(None);
        }
        Ok(None) => return Budget::Dial,
        Ok(Some(found)) => found,
    };
    if let Some(until) = host.refused_until.filter(|u| *u > at) {
        return Budget::Paused(until);
    }
    // A URL that is no relay counts in the row of a relay of its host: that budget says only what is left to the live
    // socket of the relay.
    let of_relay = row
        .conns_full
        .filter(|_| row.url == url.as_str() || kept.0 > 0);
    // A host of the user has no budget of its own: the part of the census bounds the attempts there (`part::Parts`).
    let of_host = match net.table.is_own_host(url) {
        true => None,
        false => HOST_CONNS.room_at(host.conns_full, at, kept.1).err(),
    };
    match of_host.max(RELAY_CONNS.room_at(of_relay, at, kept.0).err()) {
        Some(back) => Budget::Late(Some(back)),
        None => Budget::Dial,
    }
}

/// Writes the pause that the table of the process holds for the host of `url` into the rows of that host in
/// PostgreSQL at `at`, for collect (`Coordination::pause_url`), and returns its end; `None` when the table holds none.
pub(crate) async fn write_pause<R>(
    net: &Net<R>,
    url: &RelayUrl,
    at: SystemTime,
) -> Option<SystemTime> {
    let pause = net.table.paused(url)?;
    let until = system_time(pause.until_ms);
    let wait = i32::try_from(pause.wait_s).unwrap_or(i32::MAX);
    if let Err(e) = net.coordination.pause_url(url, at, until, wait).await {
        tracing::warn!(error = %e, "the pause of a host is not written");
    }
    Some(until)
}

/// The write of `outcome` of an attempt at `at_ms` of a candidate that had `attempts` failed attempts before it;
/// `None` writes nothing. A failure counts, and the next step of the ladder comes its gap after this attempt; the last
/// one makes the candidate `expired`. `attempts` counts every written failure of the URL: a failure made on a count
/// that another attempt changed meanwhile (one of `relay add`) is written by neither writer (`CensusLock::validated`),
/// so it does not count. The next attempt of an `expired` candidate is the time from which a mention makes it `waiting`
/// again. The ladder starts again after each fifth: a mention then, or `relay add` at any time, makes it `waiting` with
/// its count, and its next failure is the first of a new ladder.
///
/// A host name that does not exist gets one more attempt, `NO_NAME_MS` later: `before` is the `last_reason` of the
/// attempt before this one, `None` when the caller does not know it.
pub fn written(
    attempts: i16,
    before: Option<&str>,
    outcome: &Outcome,
    at_ms: i64,
) -> Option<Validation> {
    match outcome {
        Outcome::Passed => Some(Validation::Passed),
        Outcome::Later(until) => Some(Validation::Refused(*until)),
        Outcome::NotDialled | Outcome::Late => None,
        Outcome::Failed(failure) => {
            let steps = i16::try_from(LADDER_MS.len()).unwrap_or(i16::MAX);
            // The failures of this ladder with this one: 1 to 5.
            let failed = usize::try_from(attempts.rem_euclid(steps)).unwrap_or(0) + 1;
            let reason = reason(failure);
            let wait = match failure.reason {
                CheckReason::NoName => (before != Some(reason.as_str())).then_some(NO_NAME_MS),
                _ => LADDER_MS.get(failed).map(|s| s - LADDER_MS[failed - 1]),
            };
            Some(Validation::Failed(Attempt {
                attempts: attempts.saturating_add(1),
                next_attempt_at: Some(system_time(
                    at_ms.saturating_add(wait.unwrap_or(MENTION_MS)),
                )),
                last_reason: Some(reason),
                status: wait.map_or(Status::Expired, |_| Status::Waiting),
            }))
        }
    }
}

/// The `last_reason` of a failure: the reason word of docs/spec/census.md#check-result, with the HTTP status after it.
pub fn reason(failure: &Failure) -> String {
    let word = word(failure.reason);
    match failure.http_status {
        Some(status) => format!("{word} {status}"),
        None => word,
    }
}

/// `reason` as the `reason` column names it.
pub(crate) fn word(reason: CheckReason) -> String {
    serde_json::to_value(reason)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The candidates of `urls` that a seed of the shipped list enters at `at_ms`: source `seed`, due at once
/// (docs/spec/census.md#sources).
pub fn seeds(urls: &[RelayUrl], at_ms: i64) -> Vec<Candidate> {
    let at = system_time(at_ms);
    urls.iter()
        .map(|url| candidate(url.clone(), "seed", None, at))
        .collect()
}

/// One pass: the candidates due at the time of `clock` (`Store::due_candidates`) on the networks that the dialer dials,
/// the URLs of one host one after the other in the order of `alias::turn_of`, each in the turn of the host, at
/// most `PARALLEL` hosts at once, and `TOR_HOSTS` on Tor beside them; no attempt starts `PASS_MS` after the pass. The
/// pass reads past the candidates of a host whose part of the hour is spent (`Asks::full`). An attempt is a unit of that
/// part (`Asks::unit`): the alias test where one applies (`Tester::candidate`), then steps 1 to 3 of a URL that is no
/// alias. Each outcome is written as soon as its attempt ends, with the time
/// of `clock` at the start of the attempt. A candidate that another writer took meanwhile (a `relay block`, a listed
/// URL), or whose count another attempt changed meanwhile, gets no write (`CensusLock::validated`). Returns the tally
/// of the pass, which its log line gives; `Err` at the first read or write that fails.
pub async fn pass<A: Asks>(
    tester: &Tester<'_, A>,
    store: &Store,
    lock: &CensusLock,
    clock: &dyn chain::Clock,
) -> Result<Tally, Error> {
    let start = clock.now_ms();
    let full = tester.asks.full();
    let mut due = Vec::new();
    // Each network by itself: an attempt on Tor can take 40 s, and a backlog of them would leave no place to clearnet.
    for network in [Network::Clearnet, Network::Tor] {
        if tester.asks.dials(network) {
            let read = store
                .due_candidates(system_time(start), &[network], &full, PASS_MAX)
                .await;
            due.extend(read.map_err(Error::Store)?);
        }
    }
    if due.is_empty() {
        return Ok(Tally::default());
    }
    let mut by_host: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    for c in due {
        by_host.entry(c.url.host().to_owned()).or_default().push(c);
    }
    for candidates in by_host.values_mut() {
        candidates.sort_by_key(|c| turn_of(c.url.as_str()));
    }
    let until = start.saturating_add(PASS_MS);
    let (tor, clearnet): (Vec<_>, Vec<_>) = by_host.into_values().partition(|candidates| {
        let first = candidates.first();
        first.is_some_and(|c| c.url.network() == Network::Tor)
    });
    let hosts = |of: Vec<Vec<Candidate>>, at_once| {
        futures_util::stream::iter(of)
            .map(|candidates| host(tester, store, lock, clock, candidates, until))
            .buffer_unordered(at_once)
            .collect::<Vec<_>>()
    };
    let (clearnet, tor) = tokio::join!(hosts(clearnet, PARALLEL), hosts(tor, TOR_HOSTS));
    let mut tally = Tally::default();
    for done in clearnet.into_iter().chain(tor) {
        tally.add(&done?);
    }
    tracing::info!(
        passed = tally.passed,
        failed = tally.failed,
        expired = tally.expired,
        later = tally.later,
        late = tally.late,
        taken = tally.taken,
        "a validation pass ended"
    );
    Ok(tally)
}

/// The attempts of the due candidates of one host, one after the other; each takes the turn of the host.
async fn host<A: Asks>(
    tester: &Tester<'_, A>,
    store: &Store,
    lock: &CensusLock,
    clock: &dyn chain::Clock,
    candidates: Vec<Candidate>,
    until: i64,
) -> Result<Tally, Error> {
    let mut tally = Tally::default();
    let mut left = candidates.into_iter();
    while let Some(c) = left.next() {
        let at_ms = clock.now_ms();
        if at_ms >= until {
            break;
        }
        // With no room for one attempt the host has none for the next one.
        let Some(_unit) = tester.asks.unit(c.url.host(), Use::Validation) else {
            tally.late += u64::try_from(1 + left.len()).unwrap_or(u64::MAX);
            break;
        };
        // On the heap: the future of a test holds the dials of its steps.
        let tested = Box::pin(tester.candidate(store, lock, &c.url, at_ms)).await?;
        // The host has no room for a test now: that of its next candidate would end here too.
        let held = matches!(tested, Tested::Held(_));
        let mut outcome = match &tested {
            Tested::Held(until) => Outcome::Later(*until),
            // It answered as its relay does.
            Tested::Decided(decision) if decision.alias_of.is_some() => Outcome::Passed,
            Tested::Decided(_) | Tested::NoTest => tester.asks.attempt(&c.url, at_ms).await,
        };
        if !matches!(outcome, Outcome::Later(_) | Outcome::Late) {
            tester.forget(&c.url);
        }
        if let (Outcome::Passed, Tested::Decided(decision)) = (outcome, &tested) {
            let wrote = lock.tested(&c.url, system_time(at_ms), decision).await;
            match wrote.map_err(Error::Store)? {
                Wrote::Written => {
                    tally.passed += 1;
                    continue;
                }
                Wrote::Taken => {
                    tally.taken += 1;
                    continue;
                }
                Wrote::Dropped => outcome = Outcome::Late,
            }
        }
        let Some(v) = written(c.attempts, c.last_reason.as_deref(), &outcome, at_ms) else {
            tally.late += 1;
            continue;
        };
        if lock
            .validated(&c.url, system_time(at_ms), &v)
            .await
            .map_err(Error::Store)?
        {
            tally.count(&v);
        } else {
            tally.taken += 1;
        }
        if held {
            break;
        }
    }
    Ok(tally)
}

/// The attempts of a pass by how they ended: each attempt is in one column.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Written: the candidate entered the registry.
    pub passed: u64,
    /// Written: a failure, the candidate still `waiting`.
    pub failed: u64,
    /// Written: the last failure of a ladder, the candidate `expired`.
    pub expired: u64,
    /// Written: no attempt counted, the next one later (`Outcome::Later`).
    pub later: u64,
    /// Nothing to write: no dial (`Outcome::Late`).
    pub late: u64,
    /// Not written: another writer took the candidate meanwhile, or another attempt changed its count
    /// (`CensusLock::validated`).
    pub taken: u64,
}

impl Tally {
    fn count(&mut self, v: &Validation) {
        match v {
            Validation::Passed => self.passed += 1,
            Validation::Failed(a) if a.status == Status::Expired => self.expired += 1,
            Validation::Failed(_) => self.failed += 1,
            Validation::Refused(_) => self.later += 1,
        }
    }

    fn add(&mut self, other: &Tally) {
        self.passed += other.passed;
        self.failed += other.failed;
        self.expired += other.expired;
        self.later += other.later;
        self.late += other.late;
        self.taken += other.taken;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use super::*;

    const T: i64 = 1_796_853_600_000;

    fn failed(reason: CheckReason, http_status: Option<u16>) -> Outcome {
        Outcome::Failed(Failure {
            reason,
            http_status,
        })
    }

    // Property: five failures in a row from a new candidate are written with the next attempt at +10 min, +1 h, +1 day
    // and +7 days after the first, then `expired`, for a mention from 30 days later; the sixth failure (after `relay add`
    // or a mention made the candidate `waiting` again) is the first of a new ladder, next at +10 min. A refused answer moves the next attempt
    // and does not count; a late attempt writes nothing; a pass enters the relay. Source of truth: the ladder of
    // docs/spec/census.md#validation ("+0, +10 min, +1 h, +1 day, +7 days", "30 days or more after it expired", "a refused
    // answer ... does not count"),
    // the sums worked out here.
    #[test]
    fn ladder_steps() {
        let mut at = T;
        let mut nexts = Vec::new();
        for attempts in 0..5i16 {
            let Some(Validation::Failed(a)) =
                written(attempts, None, &failed(CheckReason::Timeout, None), at)
            else {
                panic!("a failure writes an attempt");
            };
            assert_eq!(a.attempts, attempts + 1);
            assert_eq!(a.last_reason.as_deref(), Some("timeout"));
            let last = attempts == 4;
            assert_eq!(a.status == Status::Expired, last);
            let next = a.next_attempt_at.unwrap();
            let next = next.duration_since(SystemTime::UNIX_EPOCH).unwrap();
            let next = i64::try_from(next.as_millis()).unwrap();
            nexts.push((next - if last { at } else { T }) / 60_000);
            at = next;
        }
        assert_eq!(nexts, [10, 60, 24 * 60, 7 * 24 * 60, 30 * 24 * 60]);
        let Some(Validation::Failed(again)) =
            written(5, None, &failed(CheckReason::Http, Some(404)), T)
        else {
            panic!("a failure writes an attempt");
        };
        assert_eq!(
            (again.attempts, again.status, again.last_reason.as_deref()),
            (6, Status::Waiting, Some("http 404"))
        );
        assert_eq!(
            again.next_attempt_at,
            Some(system_time(T) + Duration::from_secs(600))
        );
        let until = system_time(T + 120_000);
        assert_eq!(
            written(2, None, &Outcome::Later(until), T),
            Some(Validation::Refused(until))
        );
        assert_eq!(written(2, None, &Outcome::Late, T), None);
        assert_eq!(
            written(4, None, &Outcome::Passed, T),
            Some(Validation::Passed)
        );
    }

    // Property: a failure on a host name that does not exist gives one more attempt, a day later; with the same reason
    // before it the candidate is `expired`; another failure before or after it takes the ladder of its count. Source of
    // truth: docs/spec/census.md#validation ("Attempts"), the times worked out here.
    #[test]
    fn two_attempts_on_no_name() {
        let (no_name, timeout) = (CheckReason::NoName, CheckReason::Timeout);
        let day = 86_400_000;
        for (attempts, before, reason, status, wait) in [
            (0, None, no_name, Status::Waiting, day),
            (1, Some("no-name"), no_name, Status::Expired, 30 * day),
            (1, Some("timeout"), no_name, Status::Waiting, day),
            (4, Some("timeout"), no_name, Status::Waiting, day),
            (1, Some("no-name"), timeout, Status::Waiting, 50 * 60_000),
        ] {
            let Some(Validation::Failed(a)) = written(attempts, before, &failed(reason, None), T)
            else {
                panic!("a failure writes an attempt");
            };
            let got = (a.attempts, a.status, a.next_attempt_at, a.last_reason);
            let next = Some(system_time(T + wait));
            assert_eq!(got, (attempts + 1, status, next, Some(word(reason))));
        }
    }
}
