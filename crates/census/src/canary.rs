//! The canary and the mass-failure guard (docs/spec/census.md#canary): a round counts only when the network of this
//! host worked at its end and most of the relays that were `up` did not fail in it together.
//!
//! - `Pools` gives the pool of 9 relays at the end of a round (`pick`), and `Pool` whose turn it is, 3 a probe
//!   (`first`). Both depend on the record and the clock alone, so `status census` shows the pool that the census has.
//! - `Canary::probe` runs the `open` and the `read` of the checks on them, on addresses that a new resolver gives, and
//!   says which address families work (`Probe`).
//! - `guard` reads how the relays that were `up` did in the round.
//! - `tor` says whether Tor worked in a round where a Tor relay failed.
//! - `unknown` and `without` are the verdict on the rows: a round that does not count keeps no failure of a relay, and
//!   a lost family no failure over it.
//!
//! A probe dials in the turn of the host (`Net::turn`), inside the budget of the relay and of its host, and obeys its
//! pause (`allowed`). It never waits for a new connection, as the loop of rounds would wait with it: a relay that has
//! none left is not asked. A relay that the user blocked is never dialled. A probe holds one
//! connection to a host at a time, so with a validation pass beside it the census holds at most 2 (`draw`). The log
//! lines hold counts, never a relay URL.

pub(crate) mod tor;

pub(crate) use tor::silent as silent_tor;

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::IpAddr;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::pace::LIVE_OPEN_READ_MS;
use bigbrotr_core::refusal::SPREAD_PERMILLE;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::dial::{Dns, OPEN_TIMEOUT, Resolve, Tcp as Dialed};
use bigbrotr_store::Store;
use bigbrotr_store::census_reads::{CanaryCount, CensusRelay};
use bigbrotr_store::chain;
use bigbrotr_store::coordination::RelayLookup;
use bigbrotr_store::pg::rows::relay_status::{RelayStatus, Socket};
use bigbrotr_store::writer::{CheckKind, CheckRow, Families, Tcp};
use futures_util::future::join_all;

use crate::Error;
use crate::checks::{Net, Turn, system_time};
use crate::cycle::SLICE_MS;
use crate::installation::Installation;
use crate::monitor::{self, Check, Open, Read, Subject};
use crate::part::Share;
use crate::validate::{self, Budget};

/// The relays of the pool (start value).
pub const POOL: usize = 9;
/// The relays of one probe (start value).
pub const PROBE: usize = 3;
/// The probes in which each relay of a pool has one turn: 4 an hour for a relay (start value).
const TURN: usize = 3;
/// The smallest pool that has room to ask a relay twice in each probe, once per family: 24 connections an hour.
const TWICE: usize = 3;
/// The time whose answered checks choose the pool, and the time of rounds that must exist before they do (start value).
pub const WINDOW_MS: i64 = 7 * DAY_MS;
/// The fewest relays that were `up` and had a round for the guard to speak (start value): in a round of a few relays,
/// one that stops is more than half of them.
pub const GUARD_MIN: usize = 10;
/// The lines of the seed list among which an installation chooses its first pool (start value).
pub const FIRST_SEEDS: usize = 50;
const DAY_MS: i64 = 86_400_000;
/// How far back a round proves that `WINDOW_MS` of rounds exist: the census may have been stopped for weeks.
const ROUNDS_BACK_MS: i64 = 30 * DAY_MS;
/// The checks of one relay in `WINDOW_MS` at its longest interval on a host of its own. The share of a relay with fewer
/// is taken of these, so a few good checks do not beat a week of them.
const CHECKS_LEAST: u64 = WINDOW_MS.unsigned_abs() / LIVE_OPEN_READ_MS.unsigned_abs();

/// An IP family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}

impl Family {
    pub fn of(ip: &IpAddr) -> Family {
        match ip {
            IpAddr::V4(_) => Family::V4,
            IpAddr::V6(_) => Family::V6,
        }
    }
}

/// The pool of the day: the `active` clearnet relays of `relays` with the largest share of answered census checks in
/// `counts`, one per host, at most `POOL`; then, while it is not full, the lines of `seeds` whose host is not in it:
/// first the first `FIRST_SEEDS` lines in the order of the installation `of`, so that new installations do not all ask
/// the same 9 relays, then the others. Of two relays with the same share the lower id comes first.
///
/// The seed lines behind a short pool keep an installation of one or two relays from being its own canary: a relay
/// that stops would then make every round `unknown`, and never be `down`.
pub fn pick(
    relays: &[CensusRelay],
    counts: &[CanaryCount],
    of: Installation,
    seeds: &[RelayUrl],
) -> Vec<RelayUrl> {
    let mut results: HashMap<RelayId, (u64, u64)> = HashMap::new();
    for c in counts {
        let (answered, other) = results.entry(c.relay).or_default();
        if monitor::answered(c.status, c.reason, c.auth_challenge) {
            *answered = answered.saturating_add(c.rows);
        } else {
            *other = other.saturating_add(c.rows);
        }
    }
    let mut best: Vec<(u64, &CensusRelay)> = relays
        .iter()
        .filter(|r| r.state == RelayState::Active && r.network == Network::Clearnet)
        .filter_map(|r| {
            let (answered, other) = results.get(&r.id).copied()?;
            let of = answered.saturating_add(other).max(CHECKS_LEAST);
            // In parts of a million.
            (answered > 0).then_some((answered.saturating_mul(1_000_000) / of, r))
        })
        .collect();
    best.sort_by_key(|(share, r)| (std::cmp::Reverse(*share), r.id.0));
    let dormant: HashSet<&RelayUrl> = relays
        .iter()
        .filter(|r| r.state == RelayState::Dormant)
        .map(|r| &r.url)
        .collect();
    let (first, others) = seeds.split_at(seeds.len().min(FIRST_SEEDS));
    let mut first: Vec<&RelayUrl> = first.iter().collect();
    first.sort_by_key(|url| of.order(url));
    let mut hosts: HashSet<&str> = HashSet::new();
    best.iter()
        .map(|(_, r)| &r.url)
        // A `dormant` relay gets one check a day, and no probe.
        .chain(
            first
                .into_iter()
                .chain(others)
                .filter(|s| s.network() == Network::Clearnet && !dormant.contains(s)),
        )
        .filter(|url| hosts.insert(url.host()))
        .take(POOL)
        .cloned()
        .collect()
}

/// The pool at the end of a round, and the relay whose turn it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pool {
    urls: Vec<RelayUrl>,
    turn: usize,
}

impl Pool {
    /// The pool `urls` at `ended_ms`, the end of a round: each slice of the clock moves the turn `first` relays on, so
    /// a census that starts again and again does not ask the same relays each time.
    pub fn new(urls: Vec<RelayUrl>, ended_ms: i64) -> Pool {
        let len = u64::try_from(urls.len()).unwrap_or(1).max(1);
        let slice = ended_ms
            .div_euclid(SLICE_MS)
            .saturating_sub(1)
            .cast_unsigned();
        let asks = u64::try_from(first(urls.len())).unwrap_or(1);
        Pool {
            turn: usize::try_from((slice % len) * asks % len).unwrap_or(0),
            urls,
        }
    }

    pub fn len(&self) -> usize {
        self.urls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.urls.is_empty()
    }

    /// Every relay of the pool once, from the one whose turn it is on.
    pub fn turn(&self) -> Vec<RelayUrl> {
        let mut urls = self.urls.clone();
        urls.rotate_left(self.turn);
        urls
    }

    /// The relays that the probe asks first.
    pub fn now(&self) -> Vec<RelayUrl> {
        let mut urls = self.turn();
        urls.truncate(first(urls.len()));
        urls
    }
}

/// What gives the pool of a census: its list, its seed list, and the counts of the UTC day.
pub struct Pools {
    listed: Vec<RelayUrl>,
    seeds: Vec<RelayUrl>,
    /// The UTC day whose counts were read; empty counts while `WINDOW_MS` of rounds do not exist before it.
    day: Option<(i64, Vec<CanaryCount>)>,
}

impl Pools {
    /// The pool `listed` (`[census] canary`), or with none there the pool of each day (`pick`), which comes from the
    /// seed list `seeds` until `WINDOW_MS` of rounds exist before the day.
    pub fn new(listed: &[RelayUrl], seeds: &[RelayUrl]) -> Pools {
        Pools {
            listed: listed.to_vec(),
            seeds: seeds.to_vec(),
            day: None,
        }
    }

    /// The pool of the installation `of` at `ended_ms`, the end of a round, from the relays `registry` of now and the
    /// checks of the `WINDOW_MS` before the UTC day.
    pub async fn at(
        &mut self,
        store: &Store,
        registry: &[CensusRelay],
        of: Installation,
        ended_ms: i64,
    ) -> Result<Pool, bigbrotr_store::Error> {
        if !self.listed.is_empty() {
            return Ok(Pool::new(self.listed.clone(), ended_ms));
        }
        let day = ended_ms.div_euclid(DAY_MS);
        let counts = match &self.day {
            Some((d, counts)) if *d == day => counts,
            _ => {
                let to = day * DAY_MS;
                let from = to - WINDOW_MS;
                // A round that began at `from` or before it: `WINDOW_MS` of rounds exist.
                let older = store
                    .rounds(system_time(from - ROUNDS_BACK_MS), system_time(from + 1))
                    .await?;
                let counts = match older.is_empty() {
                    true => Vec::new(),
                    false => {
                        store
                            .canary_counts(system_time(from), system_time(to))
                            .await?
                    }
                };
                &self.day.insert((day, counts)).1
            }
        };
        Ok(Pool::new(pick(registry, counts, of, &self.seeds), ended_ms))
    }
}

/// The relays that a probe asks first in a pool of `pool` relays: a third of them, at most `PROBE`. So each relay of a
/// pool of 3 or more gets at most 4 probes an hour while all answer, and the rest of its hour is for collect and for
/// the probes in which another relay does not answer.
pub fn first(pool: usize) -> usize {
    (pool / TURN).clamp(1, PROBE)
}

/// The connections of a relay of a pool of `pool` that its `nip11` check leaves for its next probe: with no room the
/// pool has no relay to ask, and the round is `unknown`. In a pool below `TWICE` that is one in each slice of 5 min, in
/// a larger one two every 15 min, one per family; as many come back in that time (`pace::RELAY_CONNS`).
pub(crate) const fn kept(pool: usize) -> usize {
    if pool < TWICE { 1 } else { 2 }
}

/// How the relays that were `up` before a round did in it: those that had a round, and those whose last round failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub up: usize,
    pub failed: usize,
}

/// The mass-failure guard: whether so many relays failed together that the fault is on this side. More than half of
/// the relays that were `up` and had a round, when there are at least `GUARD_MIN` of them.
pub fn guard(round: Tally) -> bool {
    round.up >= GUARD_MIN && round.failed * 2 > round.up
}

/// The relays that a probe asked, in all or over one family, and those that answered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Asked {
    asked: usize,
    answered: usize,
}

impl Asked {
    fn add(&mut self, answered: bool) {
        self.asked += 1;
        self.answered += usize::from(answered);
    }

    /// Two relays did not answer. One alone can be at fault itself: it stopped, or has a broken address record.
    fn failed(self) -> bool {
        self.asked - self.answered > 1
    }

    /// A relay answered, which needs a network that works, and no two did not: 2 of 3 in a full pool.
    fn passed(self) -> bool {
        self.answered > 0 && !self.failed()
    }

    fn settled(self) -> bool {
        self.passed() || self.failed()
    }
}

/// What a probe found.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    relays: Asked,
    v4: Asked,
    v6: Asked,
    /// The host names that the new resolver was asked for, and those that DNS answered.
    names: Asked,
    /// The source address of a connection to a relay that answered, over IPv4 when one did. No row and no log holds it.
    egress: Option<IpAddr>,
    /// The `open` and `read` rows of the relays that the registry has, and the `http` row that each `open` gives.
    pub rows: Vec<CheckRow>,
}

impl Probe {
    /// The relays passed (`Asked::passed`), and DNS answered. An IP address needs no DNS.
    pub fn passed(&self) -> bool {
        self.relays.passed() && self.dns() != Some(false)
    }

    /// Two relays did not answer.
    pub(crate) fn failed(&self) -> bool {
        self.relays.failed()
    }

    /// The relays asked, and those of them that answered.
    pub fn relays(&self) -> (usize, usize) {
        (self.relays.asked, self.relays.answered)
    }

    /// Whether DNS answered; `None`: no name was asked for.
    pub fn dns(&self) -> Option<bool> {
        (self.names.asked > 0).then_some(self.names.answered > 0)
    }

    /// The address that this host goes out with, as the system picked it for a connection that a canary relay answered
    /// (docs/spec/nip66.md#announcement).
    pub(crate) fn egress(&self) -> Option<IpAddr> {
        self.egress
    }

    /// The families whose canary passed.
    pub fn families(&self) -> Option<Families> {
        match (self.v4.passed(), self.v6.passed()) {
            (true, true) => Some(Families::V4V6),
            (true, false) => Some(Families::V4),
            (false, true) => Some(Families::V6),
            (false, false) => None,
        }
    }

    /// The family whose canary failed while the other one passed: no failure over it is a relay's.
    pub fn lost(&self) -> Option<Family> {
        match (self.v4.passed(), self.v6.passed()) {
            (true, false) if self.v6.failed() => Some(Family::V6),
            (false, true) if self.v4.failed() => Some(Family::V4),
            _ => None,
        }
    }

    fn family(&mut self, family: Family) -> &mut Asked {
        match family {
            Family::V4 => &mut self.v4,
            Family::V6 => &mut self.v6,
        }
    }

    /// `3/3 ok`, or `0/3 reachable, DNS no answer`.
    pub fn says(&self) -> String {
        let Asked { asked, answered } = self.relays;
        if asked == 0 {
            "asked no relay: each one is blocked, paused or has no new connection left".to_owned()
        } else if self.passed() {
            format!("{answered}/{asked} ok")
        } else {
            let dns = match self.dns() {
                Some(true) => ", DNS ok",
                Some(false) => ", DNS no answer",
                None => "",
            };
            format!("{answered}/{asked} reachable{dns}")
        }
    }
}

/// The verdict on a census row of a round that does not count, or that a failed probe started: a failure is `unknown`
/// with reason `monitor`; any other row stays as it is.
pub fn unknown(row: &mut CheckRow) {
    if row.status == CheckStatus::Fail {
        (row.status, row.reason) = (CheckStatus::Unknown, Some(CheckReason::Monitor));
    }
}

/// Whether a TCP attempt that ended so is a failure of the relay, unless this host has no way out over the family.
pub(crate) fn is_failure(tcp: Tcp) -> bool {
    matches!(tcp, Tcp::Timeout | Tcp::PortClosed | Tcp::Unreachable)
}

/// The verdict on a census row of a round whose canary lost the family `lost`: a failed TCP attempt over it is a local
/// fault (`monitor`), and an `open` that no other family failed is `unknown`. An `open` that the other family failed
/// too keeps its failure, with the reason of that family.
pub fn without(lost: Family, row: &mut CheckRow) {
    let failed = |t: Option<Tcp>| t.is_some_and(is_failure);
    let (gone, other) = match lost {
        Family::V4 => (&mut row.tcp_v4, row.tcp_v6),
        Family::V6 => (&mut row.tcp_v6, row.tcp_v4),
    };
    if row.kind != CheckKind::Open || !failed(*gone) {
        return;
    }
    *gone = Some(Tcp::Monitor);
    // A connection was made, over the other family: what came after it is the relay's.
    if row.status != CheckStatus::Fail || row.ip.is_some() {
        return;
    }
    row.reason = match other {
        Some(Tcp::Timeout) => Some(CheckReason::Timeout),
        Some(Tcp::PortClosed) => Some(CheckReason::PortClosed),
        Some(Tcp::Unreachable) => Some(CheckReason::Unreachable),
        _ => {
            row.status = CheckStatus::Unknown;
            Some(CheckReason::Monitor)
        }
    };
}

/// The verdict on the `nip11` and the `ssl` rows of such a round, after `without` on its `open` rows: the `GET` to a
/// relay whose `open` is `unknown`, and the handshake with its host that made no connection, had no family left either.
pub fn unreached(rows: &mut [CheckRow]) {
    let (relays, hosts): (HashSet<u32>, HashSet<u32>) = rows
        .iter()
        .filter(|r| r.kind == CheckKind::Open && r.status == CheckStatus::Unknown)
        .map(|r| (r.relay, r.host))
        .unzip();
    rows.iter_mut()
        .filter(|r| match r.kind {
            CheckKind::Nip11 => relays.contains(&r.relay),
            CheckKind::Ssl => r.ip.is_none() && hosts.contains(&r.host),
            _ => false,
        })
        .for_each(unknown);
}

/// Makes the resolver of one probe: one with an empty cache asks DNS.
pub type Fresh<R> = Box<dyn Fn() -> io::Result<R> + Send + Sync>;

/// The addresses of one host as the resolver of the probe gave them.
struct Given(Result<Vec<IpAddr>, Dns>);

impl Resolve for Given {
    async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
        self.0.clone()
    }
}

/// The canary of a census run.
pub struct Canary<R> {
    pools: Pools,
    fresh: Fresh<R>,
    /// The relays of the last probe, for the log.
    pool: Vec<RelayUrl>,
    /// `[collect] relays` is empty: no relay may be asked, and the census makes no round.
    off: bool,
}

impl<R: Resolve + Sync> Canary<R> {
    /// The canary with the pools of `listed` and `seeds` (`Pools::new`).
    pub fn new(listed: &[RelayUrl], seeds: &[RelayUrl], fresh: Fresh<R>) -> Canary<R> {
        Canary {
            pools: Pools::new(listed, seeds),
            fresh,
            pool: Vec::new(),
            off: false,
        }
    }

    /// With `off` the census makes no round: a probe is a connection to a relay (docs/spec/census.md#scope).
    #[must_use]
    pub fn off(self, off: bool) -> Canary<R> {
        Canary { off, ..self }
    }

    pub(crate) fn is_off(&self) -> bool {
        self.off
    }

    /// The relays of the last probe; before the first one, those of `[census] canary`.
    pub fn pool(&self) -> &[RelayUrl] {
        match self.pool.is_empty() {
            true => &self.pools.listed,
            false => &self.pool,
        }
    }

    /// The seed list behind the pools.
    pub(crate) fn seeds(&self) -> &[RelayUrl] {
        &self.pools.seeds
    }

    /// The probe at `ended_ms`, the end of a round, from the time of `clock` on. It asks the next `first` relays of the
    /// pool together, then one more until the answers settle it (`Asked`). A dial that connects over IPv6 says nothing
    /// of IPv4, so then it settles each family: it asks a relay that answered over the other one again, over this one
    /// alone (not in a pool below `TWICE`), and once a relay did not answer over it also the next relays of the pool.
    /// A relay with no connection left in the hour, or that must not be dialled (`allowed`), is not asked, and the next
    /// one is. The connections are checks of the relays of the registry, with their counts (`Net::ended`) and their
    /// rows. `Err` when the registry, the budget or the counts of the pool cannot be read.
    pub async fn probe(
        &mut self,
        (net, of): (&Net<R>, Installation),
        store: &Store,
        clock: &dyn chain::Clock,
        ended_ms: i64,
        at_once: bool,
    ) -> Result<Probe, Error> {
        let registry = store.census_relays().await.map_err(Error::Store)?.relays;
        let relay = |url: &RelayUrl| registry.iter().find(|r| r.url == *url);
        let pool = self
            .pools
            .at(store, &registry, of, ended_ms)
            .await
            .map_err(Error::Store)?;
        if pool.urls != self.pool {
            tracing::info!(relays = pool.len(), "the census has a new canary pool");
            self.pool.clone_from(&pool.urls);
        }
        let resolver = (self.fresh)()
            .inspect_err(
                |e| tracing::warn!(error = %e, "the resolver of the canary does not start"),
            )
            .ok();
        let resolver = resolver.as_ref();
        let mut waiting = pool.turn();
        let pool = pool.len();
        let first = first(pool);
        let how = How {
            leaves: net.for_census(pool),
            at_once,
        };
        let mut probe = Probe::default();
        let mut answers: Vec<Answer> = Vec::new();
        loop {
            let want = first
                .saturating_sub(probe.relays.asked)
                .max(usize::from(!probe.relays.settled()));
            let mut batch: Vec<RelayUrl> = Vec::new();
            while batch.len() < want
                && let Some(url) = draw(&mut waiting, &answers, &batch)
            {
                batch.push(url);
            }
            if batch.is_empty() {
                break;
            }
            let asks = batch.iter().map(|url| async {
                let found = find(resolver, url).await;
                ask(net, (url, relay(url)), found, None, (clock, 0), how).await
            });
            for a in join_all(asks).await {
                if let Some(a) = a? {
                    probe.relays.add(a.answered());
                    a.count(&mut probe);
                    answers.push(a);
                }
            }
        }
        if probe.relays.passed() {
            for family in [Family::V4, Family::V6] {
                let mut next = 0;
                loop {
                    let so_far = *probe.family(family);
                    if so_far.settled() || (so_far.asked == 0 && pool < TWICE) {
                        break;
                    }
                    // In a pool below `TWICE` the hour of a relay has no room for it.
                    let again = answers
                        .iter()
                        .enumerate()
                        .skip(next)
                        .find(|(_, a)| pool >= TWICE && a.answered() && a.untried(family));
                    let (url, found, from_ms) = if let Some((i, a)) = again {
                        next = i + 1;
                        let ips = a.found.ips.clone();
                        // Its rows have a time of their own: the time is in their key.
                        (a.url.clone(), Found { dns: None, ips }, a.at_ms + 1)
                    } else if so_far.asked > 0
                        && let Some(url) = draw(&mut waiting, &answers, &[])
                    {
                        let found = find(resolver, &url).await;
                        if !found.has(family) {
                            continue;
                        }
                        (url, found, 0)
                    } else {
                        break;
                    };
                    let of = (&url, relay(&url));
                    let when = (clock, from_ms);
                    if let Some(a) = ask(net, of, found, Some(family), when, how).await? {
                        a.count(&mut probe);
                        answers.push(a);
                    }
                }
            }
        }
        let (passed, lost) = (probe.passed(), probe.lost());
        probe.rows = answers
            .iter()
            .filter_map(|a| a.rows(passed, lost))
            .flatten()
            .collect();
        Ok(probe)
    }
}

/// The next relay of `waiting` that joins `batch`, the relays that a probe asks together: the first one on another host
/// than those of `answers` and of `batch`, as two relays of one host stop together. With none left, the first one, but
/// alone: a probe holds one connection to a host at a time.
fn draw(waiting: &mut Vec<RelayUrl>, answers: &[Answer], batch: &[RelayUrl]) -> Option<RelayUrl> {
    let asked = |url: &RelayUrl| {
        let mut asked = answers.iter().map(|a| &a.url).chain(batch);
        asked.any(|a| a.host() == url.host())
    };
    let next = match waiting.iter().position(|url| !asked(url)) {
        None if batch.is_empty() && !waiting.is_empty() => 0,
        next => next?,
    };
    Some(waiting.remove(next))
}

/// The dial that a probe can make to a relay: counted in the budget at `at_ms`, in the turn of its host.
struct Allowed {
    turn: Turn,
    at_ms: i64,
    /// The row of the relay in the shared budget before the dial.
    status: Option<Box<RelayStatus>>,
}

/// How the canary dials.
#[derive(Clone, Copy, Default)]
pub(crate) struct How {
    /// The new connections that a dial leaves its relay, beside those of its live socket.
    pub(crate) leaves: usize,
    /// It waits for no other open of the census to the host.
    pub(crate) at_once: bool,
}

/// The dial to `url`, the relay `relay` of the registry or none, once the turn of its host has come, at the time of
/// `clock` but not before `from_ms`. `None`, with no connection counted: it is blocked or an alias, or its budget, or
/// the budget or the pause of its host, holds the dial (`validate::budget`).
async fn allowed<R>(
    net: &Net<R>,
    (url, relay): (&RelayUrl, Option<&CensusRelay>),
    (clock, from_ms): (&dyn chain::Clock, i64),
    how: How,
) -> Result<Option<Allowed>, Error> {
    let turn = match how.at_once {
        true => net.turn_at_once(url),
        false => net.turn(url).await,
    };
    let at_ms = clock.now_ms().max(from_ms);
    let lookup = net.coordination.relay(url).await.map_err(Error::Store)?;
    let status = match (relay, lookup) {
        // The registry of the census holds the `active` and the `dormant` relays.
        (None, RelayLookup::NoRow | RelayLookup::Row(_)) => return Ok(None),
        (_, RelayLookup::Row(s)) => Some(s),
        _ => None,
    };
    let kept = (net.for_live() + how.leaves, 0);
    let budget = validate::budget_beside(net, url, system_time(at_ms), Share::Outside, kept);
    if budget.await != Budget::Dial {
        return Ok(None);
    }
    Ok(Some(Allowed {
        turn,
        at_ms,
        status,
    }))
}

/// The addresses of a relay of a probe.
struct Found {
    /// What DNS gave; `None` when it was not asked: for an IP address, and for a second connection.
    dns: Option<Result<Vec<IpAddr>, Dns>>,
    ips: Vec<IpAddr>,
}

impl Found {
    fn has(&self, family: Family) -> bool {
        self.ips.iter().any(|ip| Family::of(ip) == family)
    }
}

/// The new resolution of the host of `url`.
async fn find<R: Resolve>(resolver: Option<&R>, url: &RelayUrl) -> Found {
    if let Some(ip) = url.ip() {
        return Found {
            dns: None,
            ips: vec![ip],
        };
    }
    let dns = match resolver {
        None => Err(Dns::Failed),
        Some(r) => tokio::time::timeout(OPEN_TIMEOUT, r.lookup(url.host()))
            .await
            .unwrap_or(Err(Dns::Failed)),
    };
    Found {
        ips: dns.clone().unwrap_or_default(),
        dns: Some(dns),
    }
}

/// The answer of one relay of a probe.
struct Answer {
    url: RelayUrl,
    /// Its id and its host in the registry; `None` when the registry does not have it.
    relay: Option<(RelayId, u32)>,
    found: Found,
    /// The one family that it was asked over; `None`: over each address that it has.
    over: Option<Family>,
    at_ms: i64,
    open: Open,
    read: Option<Read>,
}

impl Answer {
    fn answered(&self) -> bool {
        self.read.as_ref().is_some_and(Read::answered)
    }

    /// Whether it has an address of `family` that no dial tried.
    fn untried(&self, family: Family) -> bool {
        let tcp = match family {
            Family::V4 => self.open.families.v4,
            Family::V6 => self.open.families.v6,
        };
        tcp == Some(Dialed::NotTried) && self.found.has(family)
    }

    /// Whether no connection was made over the one family that it was asked over, while it has the other one too: that
    /// is no failure of the relay (docs/spec/census.md#health-evidence, "Both address families").
    fn half(&self) -> bool {
        self.over
            .is_some_and(|family| self.found.has(other(family)))
            && self.open.peer.is_none()
    }

    /// Its `open`, `read` and `http` rows with the verdict of its probe: whether it `passed`, and the family that it
    /// `lost`. `None` when the registry does not have the relay.
    fn rows(&self, passed: bool, lost: Option<Family>) -> Option<[CheckRow; 3]> {
        let (relay, host) = self.relay?;
        let s = Subject {
            relay,
            host,
            at_ms: self.at_ms,
        };
        let mut rows = [
            Check::Open(self.open.clone()).row(s),
            Check::Read(self.read.clone()).row(s),
            Check::http(&self.open).row(s),
        ];
        for row in &mut rows {
            if !passed || self.half() {
                unknown(row);
            }
            if let Some(lost) = lost {
                without(lost, row);
            }
        }
        Some(rows)
    }

    /// Counts the DNS answer and the families of the answer into `probe`. A family with no route on this host was not
    /// asked, nor was one that the dial did not try.
    fn count(&self, probe: &mut Probe) {
        if self.answered()
            && let Some(local) = self.open.local
            && probe.egress.is_none_or(|had| had.is_ipv6())
        {
            probe.egress = Some(local);
        }
        match &self.found.dns {
            Some(Ok(_) | Err(Dns::NoName | Dns::NoAnswer)) => probe.names.add(true),
            Some(Err(Dns::Error | Dns::Failed)) => probe.names.add(false),
            None => {}
        }
        for (tcp, family) in [
            (self.open.families.v4, Family::V4),
            (self.open.families.v6, Family::V6),
        ] {
            match tcp {
                None | Some(Dialed::NotTried | Dialed::Monitor) => {}
                // The family that carried the connection has the answer of the relay.
                Some(Dialed::Ok) => {
                    let carried = self.open.peer.is_none_or(|ip| Family::of(&ip) == family);
                    probe.family(family).add(self.answered() || !carried);
                }
                Some(_) => probe.family(family).add(false),
            }
        }
    }
}

fn other(family: Family) -> Family {
    match family {
        Family::V4 => Family::V6,
        Family::V6 => Family::V4,
    }
}

/// The `open` and the `read` of the checks on `of`, a URL and its relay in the registry, on the addresses of `found`;
/// with `over`, on those of that family alone. `None`: not asked, with no connection, as `allowed` does not let it, or
/// as its dial would wait for a new connection (`Turn::open`). `when`: as in `allowed`.
async fn ask<R: Resolve + Sync>(
    net: &Net<R>,
    of: (&RelayUrl, Option<&CensusRelay>),
    found: Found,
    over: Option<Family>,
    when: (&dyn chain::Clock, i64),
    how: How,
) -> Result<Option<Answer>, Error> {
    let (url, relay) = of;
    let Some(Allowed {
        turn,
        at_ms,
        status,
    }) = allowed(net, of, when, how).await?
    else {
        return Ok(None);
    };
    let _place = net.tor_place(url.network()).await;
    let given = Given(match (over, &found.dns) {
        (None, Some(dns)) => dns.clone(),
        _ => Ok(found
            .ips
            .iter()
            .filter(|ip| over.is_none_or(|family| Family::of(ip) == family))
            .copied()
            .collect()),
    });
    let status = status.as_deref();
    let collect = status.is_some_and(|s| s.tick.socket == Socket::Connected);
    let sockets = u16::try_from(net.table.host_sockets(url))
        .unwrap_or(u16::MAX)
        .saturating_add(u16::from(collect));
    let counts = relay.map(|r| (r.id, at_ms));
    let on = (&given, &net.table.ahead());
    let dial = Box::pin(net.open_read_on(turn, on, (url, counts), sockets));
    let Some((mut open, read)) = dial.await else {
        return Ok(None);
    };
    if let Some(left_out) = over.map(other).filter(|family| found.has(*family)) {
        *match left_out {
            Family::V4 => &mut open.families.v4,
            Family::V6 => &mut open.families.v6,
        } = Some(Dialed::NotTried);
    }
    let relay = relay.map(|r| (r.id, r.host));
    if let Some((relay, host)) = relay {
        let s = Subject { relay, host, at_ms };
        net.ended(s, url, status, (&open, read.as_ref())).await;
    } else if let Some((refusal, own)) = monitor::refusal(&open, read.as_ref(), at_ms) {
        // No row counts a relay that the registry does not have; its host is paused for both roles as any other.
        let spread = rand::random_range(-SPREAD_PERMILLE..=SPREAD_PERMILLE);
        net.table.refused(url, refusal, own, spread);
        validate::write_pause(net, url, system_time(at_ms)).await;
    } else if read.as_ref().is_some_and(Read::answered) {
        net.table.on_success(url);
    }
    Ok(Some(Answer {
        url: url.clone(),
        relay,
        found,
        over,
        at_ms,
        open,
        read,
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::pace::RELAY_CONNS;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::time::UNIX_EPOCH;

    use bigbrotr_core::path::Path;
    use bigbrotr_core::url::canonical;
    use bigbrotr_net::addr::LIVE_ONLY;
    use bigbrotr_net::dial::{DialError, Outcomes};

    use super::*;
    use crate::monitor::ReadEnd;

    fn relay(id: u32, url: &str, state: RelayState) -> CensusRelay {
        let url = canonical(url).unwrap();
        CensusRelay {
            id: RelayId(id),
            host: id,
            network: url.network(),
            url,
            state,
            health: Health::Up,
            state_at: UNIX_EPOCH,
            recheck_at: None,
            refused_since: None,
        }
    }

    fn count(
        relay: u32,
        status: CheckStatus,
        reason: Option<CheckReason>,
        rows: u64,
    ) -> CanaryCount {
        CanaryCount {
            relay: RelayId(relay),
            host: relay,
            status,
            reason,
            auth_challenge: false,
            rows,
        }
    }

    fn texts(urls: &[RelayUrl]) -> Vec<&str> {
        urls.iter().map(RelayUrl::as_str).collect()
    }

    // Property: the pool is the `active` clearnet relays by the share of their checks that were answered, one per host: a
    // relay beside a live socket that answered all its 84 checks of a week comes before a pool relay with 700 answers and
    // 300 failures, and this one before a new relay with 58 answers of 58, which has the share of 84. `CLOSED
    // auth-required:` is an answer; `rate-limited:` is none. A relay with no answer, a `dormant` one and one on an overlay
    // network are not in it. The clearnet seed lines fill a short pool, but for the hosts that it has and the `dormant`
    // relays. Source of truth: docs/spec/census.md#canary ("Canary relays"), #cadence (2 h); the cases written here.
    #[test]
    fn picks() {
        let active = RelayState::Active;
        let relays = [
            relay(1, "wss://a.example", active),
            relay(2, "wss://b.example", active),
            relay(3, "wss://b.example/path", active),
            relay(4, "wss://members.example", active),
            relay(5, "wss://limits.example", active),
            relay(6, "wss://asleep.example", RelayState::Dormant),
            relay(
                7,
                "ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion",
                active,
            ),
            relay(8, "wss://new.example", active),
        ];
        let (ok, fail) = (CheckStatus::Ok, CheckStatus::Fail);
        let counts = [
            count(1, ok, None, 700),
            count(1, fail, Some(CheckReason::Timeout), 300),
            count(2, ok, None, 84),
            count(3, ok, None, 336),
            count(4, fail, Some(CheckReason::AuthRequired), 200),
            count(5, fail, Some(CheckReason::RateLimited), 336),
            count(6, ok, None, 336),
            count(7, ok, None, 336),
            count(8, ok, None, 58),
        ];
        let seeds: Vec<RelayUrl> = [
            "wss://a.example",
            "wss://asleep.example",
            "wss://limits.example",
            "ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion",
            "wss://s1.example",
            "wss://s1.example/more",
            "wss://s2.example",
            "wss://s3.example",
            "wss://s4.example",
            "wss://s5.example",
            "wss://s6.example",
        ]
        .iter()
        .map(|u| canonical(u).unwrap())
        .collect();
        let of = Installation::new(1);
        let measured = [
            "wss://b.example",
            "wss://members.example",
            "wss://a.example",
            "wss://new.example",
        ];
        let pool = pick(&relays, &counts, of, &seeds);
        let (best, fill) = pool.split_at(4);
        assert_eq!(texts(best), measured);
        let hosts: HashSet<&str> = fill.iter().map(RelayUrl::host).collect();
        assert_eq!((fill.len(), hosts.len()), (5, 5), "{fill:?}");
        let fills = "limits s1 s2 s3 s4 s5 s6";
        assert!(
            hosts
                .iter()
                .all(|h| fills.split(' ').any(|f| *h == format!("{f}.example"))),
            "{hosts:?}"
        );
        assert_eq!(texts(&pick(&relays, &counts, of, &[])), measured);
        assert_eq!(pick(&[], &[], of, &[]), []);
    }

    // Property: with no counts, two installations have different pools of 9 of the first 50 lines of the seed list, one
    // URL per host, and one installation has the same pool again; the pools of 200 installations have each of the 50
    // lines, and none after them; a list whose first 50 lines are on 8 hosts gives them and the line after them.
    // Source of truth: docs/spec/census.md#canary ("9 of the first 50 lines of `seeds.txt` (one URL per host), chosen
    // by the installation value"); the lists written here.
    #[test]
    fn first_pools() {
        let list = |url: &dyn Fn(usize) -> String| -> Vec<RelayUrl> {
            (0..60).map(|i| canonical(&url(i)).unwrap()).collect()
        };
        let seeds = list(&|i| format!("wss://s{i}.example"));
        let of = |value| pick(&[], &[], Installation::new(value), &seeds);
        assert_eq!(of(1), of(1));
        assert_ne!(
            of(1).iter().collect::<HashSet<_>>(),
            of(2).iter().collect::<HashSet<_>>()
        );
        let mut chosen: HashSet<RelayUrl> = HashSet::new();
        for value in 0..200 {
            let pool = of(value);
            assert_eq!(pool.iter().collect::<HashSet<_>>().len(), POOL);
            chosen.extend(pool);
        }
        assert_eq!(chosen, seeds[..FIRST_SEEDS].iter().cloned().collect());

        let few = list(&|i| format!("wss://h{}.example/{i}", if i < 50 { i % 8 } else { i }));
        let pool = pick(&[], &[], Installation::new(1), &few);
        let hosts: HashSet<&str> = pool.iter().map(RelayUrl::host).collect();
        assert_eq!((pool.len(), hosts.len()), (POOL, POOL));
        assert_eq!(pool[8], few[50]);
    }

    // Property: the relays of a pool take turns by the clock, so 3 a probe go through 9 in 3 probes and start again,
    // and each probe has the others after its own; in one hour no relay of a pool of 3 or more has more than 4 turns;
    // an empty pool has no turn. Source of truth: docs/spec/census.md#canary ("3 of them in turn", "at most 4 probes an
    // hour", "12 or 6 probes an hour").
    #[test]
    fn turns() {
        let urls: Vec<RelayUrl> = (0..9)
            .map(|i| canonical(&format!("wss://r{i}.example")).unwrap())
            .collect();
        // 2026-12-09 00:00 UTC, the end of slice 5,989,248 of the clock, a multiple of 3.
        let t0 = 1_796_774_400_000;
        for (k, from) in [(1, 0), (2, 3), (3, 6), (4, 0)] {
            let pool = Pool::new(urls.clone(), t0 + k * SLICE_MS);
            assert_eq!(pool.turn(), [&urls[from..], &urls[..from]].concat());
            assert_eq!(pool.now(), urls[from..from + 3]);
            // A census that starts again has the same turn.
            assert_eq!(pool, Pool::new(urls.clone(), t0 + k * SLICE_MS));
        }
        for n in 1..9 {
            let mut asked = vec![0; n];
            for k in 0..12 {
                for url in Pool::new(urls[..n].to_vec(), t0 + k * SLICE_MS).now() {
                    asked[urls.iter().position(|u| *u == url).unwrap()] += 1;
                }
            }
            let most = if n < 3 { 12 / n } else { 4 };
            assert!(asked.iter().all(|a| *a <= most), "{n}: {asked:?}");
        }
        assert_eq!(Pool::new(Vec::new(), t0).turn(), []);
    }

    // Property: the guard fires above half of the relays that were `up` and had a round, never at half, and never for
    // fewer than 10 such relays. Source of truth: docs/spec/census.md#canary ("Mass-failure guard").
    #[test]
    fn guards() {
        for (up, failed, fires) in [
            (0, 0, false),
            (1, 1, false),
            (9, 9, false),
            (10, 5, false),
            (10, 6, true),
            (101, 50, false),
            (101, 51, true),
        ] {
            assert_eq!(guard(Tally { up, failed }), fires, "{failed} of {up}");
        }
    }

    /// The answer of a canary relay with an address of each family, whose dial had the outcomes `v4` and `v6`.
    fn answer(v4: Option<Dialed>, v6: Option<Dialed>) -> Answer {
        let peer = match (v4, v6) {
            (_, Some(Dialed::Ok)) => Some(IpAddr::V6(Ipv6Addr::LOCALHOST)),
            (Some(Dialed::Ok), _) => Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            _ => None,
        };
        Answer {
            url: canonical("wss://a.example").unwrap(),
            relay: None,
            found: Found {
                dns: Some(Ok(Vec::new())),
                ips: Vec::new(),
            },
            over: None,
            at_ms: 0,
            open: Open {
                failure: peer.is_none().then_some(DialError::Timeout),
                families: Outcomes { v4, v6 },
                peer,
                ..Open::default()
            },
            read: peer.map(|_| Read {
                end: ReadEnd::Eose,
                ms: None,
                events: 0,
                auth_challenge: false,
            }),
        }
    }

    fn probe(answers: &[Answer]) -> Probe {
        let mut p = Probe::default();
        for a in answers {
            p.relays.add(a.answered());
            a.count(&mut p);
        }
        p
    }

    // Property: a probe asks 3 relays of a full pool and a third of a shorter one, so that the 12 probes of an hour give
    // each relay at most 4 turns; a pool of 1 or 2 gives one relay a probe. Source of truth: docs/spec/census.md#canary
    // ("Canary relays", "Canary probe"), the counts worked out here.
    #[test]
    fn short_pools() {
        for (pool, asks) in [
            (0, 1),
            (1, 1),
            (2, 1),
            (3, 1),
            (5, 1),
            (6, 2),
            (8, 2),
            (9, 3),
            (18, 3),
        ] {
            assert_eq!(first(pool), asks, "{pool}");
            assert!(pool < 3 || 12 * asks <= 4 * pool, "{pool}");
        }
    }

    // Property: a probe of the canary always finds room at a relay of its pool, however often the `nip11` check asks: it
    // takes a connection only while it leaves those of the next probe, both above the last ones, which are for live. Source of truth: docs/spec/census.md#canary, by
    // hand: in a pool of 1 or 2 each relay is asked once in each slice of 5 min, in a larger one twice every 15 min.
    #[test]
    fn a_get_leaves_room_for_the_next_probe() {
        const MIN: i64 = 60_000;
        for (pool, asks, every) in [(1, 1, 5), (2, 1, 5), (3, 2, 15), (9, 2, 15)] {
            let (mut full_ms, mut gets) = (0, 0);
            for minute in 0..48 * 60 {
                let now = 1_800_000_000_000 + minute * MIN;
                if minute % every == 0 {
                    for _ in 0..asks {
                        let room = RELAY_CONNS.room(full_ms, now, LIVE_ONLY);
                        assert!(room.is_ok(), "pool {pool}, minute {minute}: {room:?}");
                        full_ms = RELAY_CONNS.taken(full_ms, now);
                    }
                }
                if RELAY_CONNS
                    .room(full_ms, now, LIVE_ONLY + kept(pool))
                    .is_ok()
                {
                    full_ms = RELAY_CONNS.taken(full_ms, now);
                    gets += 1;
                }
            }
            assert!(gets > 0, "pool {pool}: no check had room");
        }
    }

    // Property: a probe passes when 2 of its 3 relays answer, and not at 1 of 3; a shorter one passes with the first
    // answer and fails with the second relay that does not answer, and one relay that did not answer settles nothing.
    // `families` has each family that passed by the same rule. A family is lost when the other one passed and 2 relays
    // failed over it: one relay with a broken address record loses no family, nor does a host with no route for it
    // (`monitor`), and with no answer at all none is lost, the probe failed. DNS that gives no answer for any name fails
    // the probe. Source of truth: docs/spec/census.md#canary ("Canary probe", "Per family"), the cases worked out here.
    #[test]
    fn probes() {
        let (ok, no, none) = (
            Some(Dialed::Ok),
            Some(Dialed::Timeout),
            Some(Dialed::Monitor),
        );
        let of = |cases: [(Option<Dialed>, Option<Dialed>); 3]| {
            let p = probe(&cases.map(|(v4, v6)| answer(v4, v6)));
            (p.passed(), p.families(), p.lost())
        };
        // What it says of the path (docs/spec/collect.md#learned-pace): a host with no IPv6, or with one that does not
        // work, is not broken.
        let path = |cases: &[(Option<Dialed>, Option<Dialed>)]| {
            let answers: Vec<Answer> = cases.iter().map(|(v4, v6)| answer(*v4, *v6)).collect();
            probe(&answers).path()
        };
        for (cases, want) in [
            (vec![(ok, none); 3], Some(Path::Works)),
            (vec![(ok, no); 3], Some(Path::Works)),
            (vec![(no, ok); 3], Some(Path::BrokenV4)),
            (vec![(no, None); 3], Some(Path::Broken)),
            (vec![(no, None)], None),
            (vec![], None),
        ] {
            assert_eq!(path(&cases), want, "{cases:?}");
        }
        for (asked, answered, passed, settled) in [
            (0, 0, false, false),
            (1, 0, false, false),
            (1, 1, true, true),
            (2, 0, false, true),
            (2, 1, true, true),
            (2, 2, true, true),
            (3, 1, false, true),
            (3, 2, true, true),
            (3, 3, true, true),
        ] {
            let a = Asked { asked, answered };
            assert_eq!((a.passed(), a.settled()), (passed, settled), "{a:?}");
        }
        let (v4, v6) = (Some(Families::V4), Some(Families::V6));
        let four = (ok, None);
        assert_eq!(of([four, four, four]), (true, v4, None));
        assert_eq!(of([four, four, (no, None)]), (true, v4, None));
        assert_eq!(of([four, (no, None), (no, None)]), (false, None, None));
        assert_eq!(of([(ok, no), (ok, no), four]), (true, v4, Some(Family::V6)));
        assert_eq!(of([(ok, no), four, four]), (true, v4, None));
        assert_eq!(of([(ok, none), (ok, none), (ok, none)]), (true, v4, None));
        assert_eq!(
            of([
                (Some(Dialed::NotTried), ok),
                (Some(Dialed::NotTried), ok),
                four
            ]),
            (true, Some(Families::V4V6), None)
        );
        assert_eq!(of([(None, ok), (None, ok), (no, None)]), (true, v6, None));
        assert_eq!(
            of([(no, ok), (no, ok), (None, ok)]),
            (true, v6, Some(Family::V4))
        );
        assert_eq!(of([(no, no), (no, no), (no, no)]), (false, None, None));

        let mut dns = [four, four, four].map(|(v4, v6)| answer(v4, v6));
        for a in &mut dns {
            a.found.dns = Some(Err(Dns::Failed));
        }
        let p = probe(&dns);
        assert!(!p.passed());
        assert_eq!(p.says(), "3/3 reachable, DNS no answer");
        assert!(probe(&[]).says().starts_with("asked no relay: "));
        assert!(!probe(&[]).passed());
    }

    // Property: with the IPv6 family lost, an `open` that failed over it alone is `unknown` `monitor`; one that IPv4
    // failed too keeps its failure with the reason of IPv4; one that IPv4 answered, or that failed after its IPv4
    // connection, keeps its result; each has `tcp_v6 = monitor`. A row with no IPv6 failure and a `read` row stay as they
    // are; and the same with the families changed over. Source of truth: docs/spec/census.md#canary ("Per family"),
    // #health-evidence ("Both address families").
    #[test]
    fn lost_family() {
        let row = |status, reason, v4: Option<Tcp>, v6: Option<Tcp>, ip: Option<Ipv6Addr>| {
            let mut r = CheckRow::new(CheckKind::Open, 1, 1, 0, status);
            (r.reason, r.tcp_v4, r.tcp_v6, r.ip) = (reason, v4, v6, ip);
            r
        };
        let (fail, unknown) = (CheckStatus::Fail, CheckStatus::Unknown);
        let monitor = Some(CheckReason::Monitor);
        let http = Some(CheckReason::Http);
        let timeout = Some(CheckReason::Timeout);
        let (closed, late, ok) = (Some(Tcp::PortClosed), Some(Tcp::Timeout), Some(Tcp::Ok));
        let gone = Some(Tcp::Monitor);
        let peer = Some(Ipv4Addr::LOCALHOST.to_ipv6_mapped());
        let cases = [
            (
                row(fail, timeout, None, late, None),
                row(unknown, monitor, None, gone, None),
            ),
            (
                row(fail, timeout, closed, late, None),
                row(fail, Some(CheckReason::PortClosed), closed, gone, None),
            ),
            (
                row(CheckStatus::Ok, None, ok, late, peer),
                row(CheckStatus::Ok, None, ok, gone, peer),
            ),
            (
                row(fail, http, ok, late, peer),
                row(fail, http, ok, gone, peer),
            ),
            (
                row(fail, http, None, ok, peer),
                row(fail, http, None, ok, peer),
            ),
            (
                row(fail, timeout, late, None, None),
                row(fail, timeout, late, None, None),
            ),
            (
                row(fail, Some(CheckReason::Dns), None, None, None),
                row(fail, Some(CheckReason::Dns), None, None, None),
            ),
        ];
        for (mut before, after) in cases {
            let mut swapped = before.clone();
            std::mem::swap(&mut swapped.tcp_v4, &mut swapped.tcp_v6);
            without(Family::V6, &mut before);
            assert_eq!(before, after);
            without(Family::V4, &mut swapped);
            std::mem::swap(&mut swapped.tcp_v4, &mut swapped.tcp_v6);
            assert_eq!(swapped, after);
        }
        let mut read = CheckRow::new(CheckKind::Read, 1, 1, 0, fail);
        let before = read.clone();
        without(Family::V6, &mut read);
        assert_eq!(read, before);
    }

    // Property: with a lost family the failed `GET` of a relay whose `open` is `unknown` is `unknown` too; that of a
    // relay whose `open` failed over the other family, or passed, and a `GET` that got its document, stay. Source of
    // truth: docs/spec/census.md#canary ("Per family"), the cases worked out here.
    #[test]
    fn a_lost_family_takes_its_documents() {
        use CheckStatus::{Fail, Ok, Unknown};
        let cases = [
            (Unknown, Fail, Unknown),
            (Unknown, Ok, Ok),
            (Fail, Fail, Fail),
            (Ok, Fail, Fail),
        ];
        let mut rows = Vec::new();
        for (relay, (open, nip11, _)) in (1..).zip(cases) {
            rows.push(CheckRow::new(CheckKind::Nip11, 1, relay, 0, nip11));
            rows.push(CheckRow::new(CheckKind::Open, 1, relay, 0, open));
        }
        unreached(&mut rows);
        let got: Vec<CheckStatus> = rows.iter().step_by(2).map(|r| r.status).collect();
        assert_eq!(got, cases.map(|c| c.2));
    }

    // Property: with a lost family the failed `ssl` check of a host whose `open` is `unknown` is `unknown` too when it
    // reached no address; one that reached an address, one of another host, and a `dns` row, which needs no connection to
    // the relay, stay. Source of truth: docs/spec/census.md#canary ("Per family"), the cases worked out here.
    #[test]
    fn a_lost_family_takes_its_handshakes() {
        use CheckStatus::{Fail, Unknown};
        let reached = Some(std::net::Ipv6Addr::LOCALHOST);
        let cases = [
            (CheckKind::Ssl, 1, None, Unknown),
            (CheckKind::Ssl, 1, reached, Fail),
            (CheckKind::Ssl, 2, None, Fail),
            (CheckKind::Dns, 1, None, Fail),
        ];
        let mut rows = cases
            .map(|(kind, host, ip, _)| {
                let mut row = CheckRow::new(kind, host, 0, 0, Fail);
                row.ip = ip;
                row
            })
            .to_vec();
        rows.push(CheckRow::new(CheckKind::Open, 1, 1, 0, Unknown));
        rows.push(CheckRow::new(CheckKind::Open, 2, 2, 0, Fail));
        unreached(&mut rows);
        let got: Vec<CheckStatus> = rows.iter().take(4).map(|r| r.status).collect();
        assert_eq!(got, cases.map(|c| c.3));
    }
}
