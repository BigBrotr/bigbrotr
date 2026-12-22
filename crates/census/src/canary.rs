//! The canary and the mass-failure guard (docs/spec/census.md#canary): a round counts only when the network of this
//! host worked at its end and most of the relays that were `up` did not fail in it together.
//!
//! - `pick` chooses the pool of 9 relays each day, and `Pool` gives them in turn, 3 a probe; a short pool gives fewer
//!   (`first`), so that the hour of a relay has room for every probe.
//! - `Canary::probe` runs the `open` and the `read` of the checks on them, on addresses that a new resolver gives, and
//!   says which address families work (`Probe`).
//! - `guard` reads how the relays that were `up` did in the round.
//! - `unknown` and `without` are the verdict on the rows: a round that does not count keeps no failure of a relay, and
//!   a lost family no failure over it.
//!
//! A probe dials inside the budget of the relay and of its host and obeys its pause (`allowed`), and it never waits for
//! the next hour (`this_hour`): the loop of rounds would wait with it. It leaves out a relay at its ceiling. A relay that
//! the user blocked is never dialled. The connections of one probe go to different hosts, but for the second one that
//! settles a family, which comes after the first has ended. The log lines hold counts, never a relay URL.

use std::collections::{HashMap, HashSet};
use std::future::{Future, poll_fn};
use std::io;
use std::net::IpAddr;
use std::pin::pin;
use std::task::Poll;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, RelayState};
use bigbrotr_core::refusal::SPREAD_PERMILLE;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::addr::Table;
use bigbrotr_net::dial::{Dns, OPEN_TIMEOUT, Resolve, Tcp as Dialed};
use bigbrotr_store::Store;
use bigbrotr_store::census_reads::{CanaryCount, CensusRelay};
use bigbrotr_store::chain;
use bigbrotr_store::coordination::RelayLookup;
use bigbrotr_store::pg::rows::relay_status::{RelayStatus, Socket};
use bigbrotr_store::writer::{CheckKind, CheckRow, Families, Tcp};
use futures_util::future::join_all;

use crate::Error;
use crate::checks::{Checks, Net, OPEN_READ_MS, full, system_time};
use crate::monitor::{self, Check, Open, Read, Subject};
use crate::validate::{self, Budget};

/// The relays of the pool (start value).
pub const POOL: usize = 9;
/// The relays of one probe (start value).
pub const PROBE: usize = 3;
/// The probes of an hour: one at each end of a round.
const PROBES: usize = 12;
/// The connections of an hour that the probes of a pool take from each of its relays while all answer, of the 12 of a
/// relay (`addr::CONNECTIONS_PER_RELAY`; start value): the rest is for collect and for the probes in which a relay
/// does not answer.
const SHARE: usize = 8;
/// The time whose answered checks choose the pool, and the time of rounds that must exist before they do (start value).
pub const WINDOW_MS: i64 = 7 * DAY_MS;
/// The fewest relays that were `up` and had a round for the guard to speak (start value): in a round of a few relays,
/// one that stops is more than half of them.
pub const GUARD_MIN: usize = 10;
const DAY_MS: i64 = 86_400_000;
/// How far back a round proves that `WINDOW_MS` of rounds exist: the census may have been stopped for weeks.
const ROUNDS_BACK_MS: i64 = 30 * DAY_MS;
/// The checks of one relay in `WINDOW_MS` at the cadence of an `active` relay. More answers than these give no
/// advantage: the probes of a pool relay are checks too, and it would stay in the pool with failures that no relay
/// outside may have.
const CHECKS_MAX: u64 = WINDOW_MS.unsigned_abs() / OPEN_READ_MS.unsigned_abs();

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

/// The pool of the day: the `active` clearnet relays of `relays` with the most answered census checks in `counts`, one
/// per host, at most `POOL`; then, while it is not full, the lines of `seeds` whose host is not in it. Between two
/// relays with the same answers the one with fewer other results comes first, then the lower id. An empty `counts`
/// gives the first `POOL` lines of the seed list.
///
/// The seed lines behind a short pool keep an installation of one or two relays from being its own canary: a relay
/// that stops would then make every round `unknown`, and never be `down`.
pub fn pick(relays: &[CensusRelay], counts: &[CanaryCount], seeds: &[RelayUrl]) -> Vec<RelayUrl> {
    let mut results: HashMap<RelayId, (u64, u64)> = HashMap::new();
    for c in counts {
        let (answered, other) = results.entry(c.relay).or_default();
        if monitor::answered(c.status, c.reason, c.auth_challenge) {
            *answered = answered.saturating_add(c.rows);
        } else {
            *other = other.saturating_add(c.rows);
        }
    }
    let mut best: Vec<(u64, u64, &CensusRelay)> = relays
        .iter()
        .filter(|r| r.state == RelayState::Active && r.network == Network::Clearnet)
        .filter_map(|r| {
            let (answered, other) = results.get(&r.id).copied()?;
            (answered > 0).then_some((answered.min(CHECKS_MAX), other, r))
        })
        .collect();
    best.sort_by_key(|(answered, other, r)| (std::cmp::Reverse(*answered), *other, r.id.0));
    let dormant: HashSet<&RelayUrl> = relays
        .iter()
        .filter(|r| r.state == RelayState::Dormant)
        .map(|r| &r.url)
        .collect();
    let mut hosts: HashSet<&str> = HashSet::new();
    best.iter()
        .map(|(_, _, r)| &r.url)
        // A `dormant` relay gets one check a day, and no probe.
        .chain(seeds.iter().filter(|s| !dormant.contains(s)))
        .filter(|url| hosts.insert(url.host()))
        .take(POOL)
        .cloned()
        .collect()
}

/// The relays that a probe can ask, and the one whose turn it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pool {
    urls: Vec<RelayUrl>,
    next: usize,
}

impl Pool {
    pub fn new(urls: Vec<RelayUrl>) -> Pool {
        Pool { urls, next: 0 }
    }

    pub fn len(&self) -> usize {
        self.urls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.urls.is_empty()
    }

    /// The relay whose turn it is; the turn goes to the next one. `None` for an empty pool.
    pub fn turn(&mut self) -> Option<RelayUrl> {
        let url = self.urls.get(self.next % self.urls.len().max(1))?.clone();
        self.next = (self.next + 1) % self.urls.len();
        Some(url)
    }
}

/// The relays that a probe asks first in a pool of `pool` relays: `PROBE`, and fewer in a short pool, so that its probes
/// take `SHARE` connections an hour from each relay. A pool of one gives its relay to each probe.
pub fn first(pool: usize) -> usize {
    (pool * SHARE / PROBES).clamp(1, PROBE)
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

/// The relays that a probe asked, in all or over one family, and those that answered: the best of `PROBE`.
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

    /// A relay answered, which needs a network that works, and no two did not: 2 of 3, and 1 of 2 or of 1 when the probe
    /// could ask no other.
    fn passed(self) -> bool {
        self.answered > 0 && !self.failed()
    }

    /// One relay did not answer, and the answer of another decides.
    fn open(self) -> bool {
        self.asked - self.answered == 1 && self.asked < PROBE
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
    /// The `open` and `read` rows of the relays that the registry has.
    pub rows: Vec<CheckRow>,
}

impl Probe {
    /// The relays passed (`Asked::passed`), and DNS answered. An IP address needs no DNS.
    pub fn passed(&self) -> bool {
        self.relays.passed() && self.dns()
    }

    fn dns(&self) -> bool {
        self.names.asked == 0 || self.names.answered > 0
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
            "asked no relay: each one is blocked, paused or at its hourly ceiling".to_owned()
        } else if self.passed() {
            format!("{answered}/{asked} ok")
        } else {
            let dns = if self.dns() { "ok" } else { "no answer" };
            format!("{answered}/{asked} reachable, DNS {dns}")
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

/// The verdict on a census row of a round whose canary lost the family `lost`: a failed TCP attempt over it is a local
/// fault (`monitor`), and an `open` that no other family failed is `unknown`. An `open` that the other family failed
/// too keeps its failure, with the reason of that family.
pub fn without(lost: Family, row: &mut CheckRow) {
    let failed =
        |t: Option<Tcp>| matches!(t, Some(Tcp::Timeout | Tcp::PortClosed | Tcp::Unreachable));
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
    /// `[census] canary`: the pool of every day when it has a relay.
    listed: bool,
    seeds: Vec<RelayUrl>,
    fresh: Fresh<R>,
    pool: Pool,
    /// The UTC day whose counts chose the pool; `None` for a pool of the seed list.
    day: Option<i64>,
}

impl<R: Resolve + Sync> Canary<R> {
    /// The canary with the pool `listed` (`[census] canary`), or with a pool chosen each day when it is empty, from
    /// the seed list `seeds` until `WINDOW_MS` of rounds exist.
    pub fn new(listed: &[RelayUrl], seeds: &[RelayUrl], fresh: Fresh<R>) -> Canary<R> {
        Canary {
            listed: !listed.is_empty(),
            seeds: seeds.to_vec(),
            fresh,
            pool: Pool::new(listed.to_vec()),
            day: None,
        }
    }

    /// The probe at the end of a round, from the time of `clock` on: the next relays of the pool that the budget and the
    /// registry let it dial (`allowed`), one per host. It asks `first` of them together, then one more while one did not
    /// answer (`Asked::open`). A dial that connects over IPv6 says nothing of IPv4, so the last of those asked together is
    /// asked over IPv4 alone when it and another one have an IPv6 address. Then a family that is not settled is asked of
    /// a relay that answered over the other one. The connections are checks of the relays of the registry, with their
    /// counts (`Checks::ended`) and their rows. `Err` when the registry, the budget or the counts of the pool cannot be
    /// read.
    pub async fn probe(
        &mut self,
        checks: &Checks<'_, R>,
        store: &Store,
        clock: &dyn chain::Clock,
    ) -> Result<Probe, Error> {
        let mut at_ms = clock.now_ms();
        // Two connections to one relay never share their time: it is the key of their rows.
        let later = |at_ms: i64| clock.now_ms().max(at_ms + 1);
        let registry = store.census_relays().await.map_err(Error::Store)?.relays;
        let relay = |url: &RelayUrl| registry.iter().find(|r| r.url == *url);
        self.choose(store, &registry, at_ms).await?;
        let resolver = (self.fresh)()
            .inspect_err(
                |e| tracing::warn!(error = %e, "the resolver of the canary does not start"),
            )
            .ok();
        let first = first(self.pool.len());
        let mut probe = Probe::default();
        let mut answers: Vec<Answer> = Vec::new();
        let mut left = self.pool.len();
        loop {
            let want = first
                .saturating_sub(probe.relays.asked)
                .max(usize::from(probe.relays.open()));
            let mut batch: Vec<Target> = Vec::new();
            while batch.len() < want && left > 0 {
                left -= 1;
                let Some(url) = self.pool.turn() else { break };
                let asked = answers.iter().map(|a| &a.of).chain(&batch);
                if asked.into_iter().any(|t| t.url.host() == url.host()) {
                    continue;
                }
                batch.extend(allowed(checks.net(), &url, relay(&url), at_ms).await?);
            }
            if batch.is_empty() {
                break;
            }
            let found = join_all(batch.iter().map(|t| find(resolver.as_ref(), &t.url))).await;
            let last = batch.len() - 1;
            let v4_alone = found[..last].iter().any(|f| f.has(Family::V6))
                && found[last].has(Family::V4)
                && found[last].has(Family::V6);
            let asks = batch.into_iter().zip(found).enumerate().map(|(i, (t, f))| {
                let over = (v4_alone && i == last).then_some(Family::V4);
                ask(checks, t, f, over, at_ms)
            });
            for a in join_all(asks).await.into_iter().flatten() {
                if !a.half() {
                    probe.relays.add(a.answered());
                }
                a.count(&mut probe);
                answers.push(a);
            }
            at_ms = later(at_ms);
        }
        if probe.passed() {
            for family in [Family::V4, Family::V6] {
                for i in 0..answers.len() {
                    let so_far = *probe.family(family);
                    // A pool of one or two relays has no connection for a family that no dial tried.
                    if !so_far.open() && (so_far.asked > 0 || first == 1) {
                        break;
                    }
                    let a = &answers[i];
                    if !a.answered() || !a.untried(family) {
                        continue;
                    }
                    let (url, ips) = (a.of.url.clone(), a.found.ips.clone());
                    let Some(target) = allowed(checks.net(), &url, relay(&url), at_ms).await?
                    else {
                        continue;
                    };
                    let found = Found { dns: None, ips };
                    if let Some(a) = ask(checks, target, found, Some(family), at_ms).await {
                        a.count(&mut probe);
                        answers.push(a);
                    }
                    at_ms = later(at_ms);
                }
            }
        }
        let (passed, lost) = (probe.passed(), probe.lost());
        for a in &answers {
            let Some((relay, host)) = a.of.relay else {
                continue;
            };
            let s = Subject {
                relay,
                host,
                at_ms: a.at_ms,
            };
            let mut rows = [
                Check::Open(a.open.clone()).row(s),
                Check::Read(a.read.clone()).row(s),
            ];
            for row in &mut rows {
                if !passed || a.half() {
                    unknown(row);
                }
                if let Some(lost) = lost {
                    without(lost, row);
                }
            }
            probe.rows.extend(rows);
        }
        Ok(probe)
    }

    /// Chooses the pool of the UTC day of `at_ms`: once from the counts, and at each probe until `WINDOW_MS` of rounds
    /// exist.
    async fn choose(
        &mut self,
        store: &Store,
        registry: &[CensusRelay],
        at_ms: i64,
    ) -> Result<(), Error> {
        let day = at_ms.div_euclid(DAY_MS);
        if self.listed || self.day == Some(day) {
            return Ok(());
        }
        let from = system_time(at_ms - WINDOW_MS);
        let older = store
            .rounds(system_time(at_ms - ROUNDS_BACK_MS), from)
            .await
            .map_err(Error::Store)?;
        // `rounds` gives a round that began before `from`: 7 days of rounds exist.
        let counts = match older.is_empty() {
            true => Vec::new(),
            false => store
                .canary_counts(from, system_time(at_ms))
                .await
                .map_err(Error::Store)?,
        };
        self.day = (!older.is_empty()).then_some(day);
        let chosen = pick(registry, &counts, &self.seeds);
        // The same relays keep their turn.
        if chosen != self.pool.urls {
            self.pool = Pool::new(chosen);
            tracing::info!(
                relays = self.pool.len(),
                measured = !counts.is_empty(),
                "a new canary pool is chosen"
            );
        }
        Ok(())
    }
}

/// A relay that a probe can dial.
struct Target {
    url: RelayUrl,
    /// Its id and its host in the registry; `None` when the registry does not have it.
    relay: Option<(RelayId, u32)>,
    /// Its row in the shared budget before the dial.
    status: Option<Box<RelayStatus>>,
}

/// `url`, the relay `relay` of the registry or none, when a probe can dial it at `at_ms`, with the connection counted.
/// `None` when it is blocked or an alias, or when its hourly ceiling, or the ceiling or the pause of its host, holds the
/// dial (`validate::budget`).
async fn allowed<R>(
    net: &Net<R>,
    url: &RelayUrl,
    relay: Option<&CensusRelay>,
    at_ms: i64,
) -> Result<Option<Target>, Error> {
    let lookup = net.coordination.relay(url).await.map_err(Error::Store)?;
    let status = match (relay, lookup) {
        // The registry of the census holds the `active` and the `dormant` relays.
        (None, RelayLookup::NoRow | RelayLookup::Row(_)) => return Ok(None),
        (_, RelayLookup::Row(s)) => Some(s),
        _ => None,
    };
    if full(status.as_deref(), at_ms)
        || validate::budget(net, url, system_time(at_ms)).await != Budget::Dial
    {
        return Ok(None);
    }
    Ok(Some(Target {
        url: url.clone(),
        relay: relay.map(|r| (r.id, r.host)),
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
    of: Target,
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
        self.over.is_some() && self.open.peer.is_none()
    }

    /// Counts the DNS answer and the families of the answer into `probe`. A family with no route on this host was not
    /// asked, nor was one that the dial did not try.
    fn count(&self, probe: &mut Probe) {
        match &self.found.dns {
            Some(Ok(_) | Err(Dns::NoName | Dns::NoAnswer)) => probe.names.add(true),
            Some(Err(Dns::Failed)) => probe.names.add(false),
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

/// The `open` and the `read` of the checks on `of` at `at_ms`, on the addresses of `found`; with `over`, on those of
/// that family alone, when it has the other one too. `None`: no connection, as the dial would wait for the next hour.
async fn ask<R: Resolve + Sync>(
    checks: &Checks<'_, R>,
    of: Target,
    found: Found,
    over: Option<Family>,
    at_ms: i64,
) -> Option<Answer> {
    let net = checks.net();
    let given = Given(match (over, &found.dns) {
        (None, Some(dns)) => dns.clone(),
        _ => Ok(found
            .ips
            .iter()
            .filter(|ip| over.is_none_or(|family| Family::of(ip) == family))
            .copied()
            .collect()),
    });
    let status = of.status.as_deref();
    let collect = status.is_some_and(|s| s.tick.socket == Socket::Connected);
    let sockets = u16::try_from(net.table.host_sockets(&of.url))
        .unwrap_or(u16::MAX)
        .saturating_add(u16::from(collect));
    let dial = Box::pin(net.open_read_on(&given, &of.url, sockets));
    let (mut open, read, requested) = this_hour(&net.table, &of.url, dial).await?;
    match over {
        Some(Family::V4) => open.families.v6 = Some(Dialed::NotTried),
        Some(Family::V6) => open.families.v4 = Some(Dialed::NotTried),
        None => {}
    }
    if let Some((relay, host)) = of.relay {
        let s = Subject { relay, host, at_ms };
        let result = (&open, read.as_ref(), requested);
        checks.ended(s, &of.url, status, result).await;
    } else if let Some((refusal, own)) = monitor::refusal(&open, read.as_ref(), at_ms) {
        // No row counts a relay that the registry does not have; its host is paused for both roles as any other.
        let spread = rand::random_range(-SPREAD_PERMILLE..=SPREAD_PERMILLE);
        net.table.refused(&of.url, refusal, own, spread);
        validate::write_pause(net, &of.url, system_time(at_ms)).await;
    } else if read.as_ref().is_some_and(Read::answered) {
        net.table.on_success(&of.url);
    }
    Some(Answer {
        of,
        found,
        over,
        at_ms,
        open,
        read,
    })
}

/// Runs `dial`, a dial to `url`, but ends it when it comes to wait for the next hour (`Table::holding`): the table of the
/// process has no new connection left for the URL or its host, which the budget rows do not always say, as none counts a
/// host with no relay. `None`: it ended so, with no connection.
async fn this_hour<T>(table: &Table, url: &RelayUrl, dial: impl Future<Output = T>) -> Option<T> {
    let mut dial = pin!(dial);
    // The table marks the wait in the poll in which the dial comes to it.
    poll_fn(|cx| match dial.as_mut().poll(cx) {
        Poll::Ready(done) => Poll::Ready(Some(done)),
        Poll::Pending if table.holding(url) => Poll::Ready(None),
        Poll::Pending => Poll::Pending,
    })
    .await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::time::UNIX_EPOCH;

    use bigbrotr_core::doc::Health;
    use bigbrotr_core::url::canonical;
    use bigbrotr_net::dial::{DialError, Outcomes};

    use super::*;
    use crate::monitor::ReadEnd;

    fn relay(id: u32, url: &str, state: RelayState) -> CensusRelay {
        let url = canonical(url).unwrap();
        CensusRelay {
            id: RelayId(id),
            host: id,
            host_name: url.host().to_owned(),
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

    // Property: the pool is the `active` clearnet relays by their answered checks, one per host. The answers count up to
    // 336, the checks of a week at one in 30 min: a pool relay with 700 answers and 300 failures comes after a relay
    // that answered all its 336 checks. `CLOSED auth-required:` is an answer; `rate-limited:` is none. A relay with no
    // answer, a `dormant` one and one on an overlay network are not in it. The seed lines fill a short pool, but for the
    // hosts that it has and the `dormant` relays. Source of truth: docs/spec/census.md#canary ("Canary relays"),
    // #cadence (30 min); the cases written here.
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
        ];
        let (ok, fail) = (CheckStatus::Ok, CheckStatus::Fail);
        let counts = [
            count(1, ok, None, 700),
            count(1, fail, Some(CheckReason::Timeout), 300),
            count(2, ok, None, 336),
            count(3, ok, None, 336),
            count(4, fail, Some(CheckReason::AuthRequired), 200),
            count(5, fail, Some(CheckReason::RateLimited), 336),
            count(6, ok, None, 336),
            count(7, ok, None, 336),
        ];
        let seeds: Vec<RelayUrl> = [
            "wss://a.example",
            "wss://asleep.example",
            "wss://limits.example",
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
        assert_eq!(
            texts(&pick(&relays, &counts, &seeds)),
            [
                "wss://b.example",
                "wss://a.example",
                "wss://members.example",
                "wss://limits.example",
                "wss://s1.example",
                "wss://s2.example",
                "wss://s3.example",
                "wss://s4.example",
                "wss://s5.example",
            ]
        );
        assert_eq!(texts(&pick(&relays, &counts, &[])).len(), 3);
        assert_eq!(texts(&pick(&[], &[], &seeds)).len(), POOL);
        assert_eq!(pick(&[], &[], &[]), []);
    }

    // Property: the relays of a pool take turns, so 3 a probe go through 9 in 3 probes and start again; an empty pool
    // has no turn. Source of truth: docs/spec/census.md#canary ("3 of them in turn").
    #[test]
    fn turns() {
        let urls: Vec<RelayUrl> = (0..9)
            .map(|i| canonical(&format!("wss://r{i}.example")).unwrap())
            .collect();
        let mut pool = Pool::new(urls.clone());
        let twice: Vec<RelayUrl> = (0..18).map(|_| pool.turn().unwrap()).collect();
        assert_eq!(twice, [urls.clone(), urls].concat());
        assert_eq!(Pool::default().turn(), None);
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
            of: Target {
                url: canonical("wss://a.example").unwrap(),
                relay: None,
                status: None,
            },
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

    // Property: in a pool that has relays enough, a probe asks 3 of them; the probes of a shorter one, 12 an hour, take at
    // most 8 connections an hour from each of its relays, and at least one of them each time. Source of truth:
    // docs/spec/census.md#canary ("Canary probe"), the counts worked out here; one relay gives each probe its answer.
    #[test]
    fn short_pools() {
        for (pool, asks) in [
            (0, 1),
            (1, 1),
            (2, 1),
            (3, 2),
            (4, 2),
            (5, 3),
            (9, 3),
            (18, 3),
        ] {
            assert_eq!(first(pool), asks, "{pool}");
            assert!(pool < 2 || 12 * asks <= 8 * pool, "{pool}");
        }
    }

    // Property: a probe passes when 2 of its 3 relays answer, and not at 1 of 3; when it could ask only 2 or 1, one
    // answer passes, and none does not. One relay that did not answer leaves it open while a third can be asked.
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
        for (asked, answered, passed, open) in [
            (0, 0, false, false),
            (1, 0, false, true),
            (1, 1, true, false),
            (2, 0, false, false),
            (2, 1, true, true),
            (2, 2, true, false),
            (3, 1, false, false),
            (3, 2, true, false),
            (3, 3, true, false),
        ] {
            let a = Asked { asked, answered };
            assert_eq!((a.passed(), a.open()), (passed, open), "{a:?}");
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
}
