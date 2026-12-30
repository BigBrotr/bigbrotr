//! The loop of rounds (docs/spec/census.md#canary, "Round" and "Gaps"). A round is a slice of 5 min of the clock,
//! from `started` to `finished` of its `rounds` row; the loop closes the open round at each slice boundary and opens
//! the next, so the rounds of a run tile its time. A time with no `rounds` row judges nothing: the open round at a
//! stop is never stored, and a loop that wakes a whole slice late starts its next round at that time, not at the
//! boundary it missed, so no round claims a time in which the census did nothing.
//!
//! Each round runs the checks of its due relays from its start (`checks`), and its rows wait until it ends. Then the
//! canary says whether the network of this host worked (`canary`), the evidence of the slice moves the states and the
//! healths of the registry (`judge`), and the round is sent as one epoch, its checks before its `rounds` row, so a
//! round row never comes without its checks and a stopped round stores none (`epochs`). The rows go to the census chain
//! of the store (`chain::census`), which writes them in its 10 s epochs; when the chain is held, the next
//! judgement waits and the loop with it (docs/spec/flow.md#path, step 11).
//!
//! A run holds the census lock from `start` to its end (docs/spec/census.md#life-cycle, "Census not running"): its
//! rounds are numbered on from the last round of the database, and a lost lock ends it at once, whatever the run
//! waits for. With `relays = "discovered"` it validates the due candidates beside the rounds (`validate::pass`), then
//! makes the due alias tests (`alias::Tester::pass`): at its start and after each stored epoch, so one
//! pass of each a round, each one after the passes before have ended. The two passes run one after the other, so with
//! a round the census holds at most 2 connections to one host (docs/spec/census.md#pace, rule 2). With a list the run
//! first enters its URLs into the registry (`enter`); its rounds check only the listed relays, the candidates wait, and
//! no alias test runs: a random path is no listed relay (docs/spec/census.md#scope).
//!
//! Two versions never write at the same time (docs/spec/deploy.md#upgrade): a run holds the schema lock in shared mode
//! on a connection named `bigbrotr census`, and reads the announcement of a `migrate` on it at each governor tick. A
//! live announcement pauses the run: it stops as at a stop, the chain commits the last closed round, the lock goes,
//! and the census stores nothing until the announcement is gone; then it takes the lock again as at its start and
//! goes on with its rounds.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::Duration;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::path::Path;
use bigbrotr_core::sign::may_sign;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::dial::Resolve;
use bigbrotr_store::Store;
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::chain::{self, Clock};
use bigbrotr_store::evidence::Span;
use bigbrotr_store::governor;
use bigbrotr_store::lookup::Relays;
use bigbrotr_store::migrations::{self, Mode, SchemaLock};
use bigbrotr_store::writer::{CheckKind, CheckRow, RoundRow};
use serde_json::{Map, Value};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use crate::Error;
use crate::alias::Tester;
use crate::canary::tor::Tor;
use crate::canary::{self, Canary, Probe, Tally};
use crate::checks::{Checks, DORMANT_MS, Net, Seen, system_time};
use crate::discover::{Discoverer, Options};
use crate::epochs::{Epochs, OpenRound};
use crate::installation::Installation;
use crate::metrics::CensusMetrics;
use crate::own::Judged;
use crate::places::Places;
use crate::{own, status, validate};

/// The length of a round: one slice of the clock (start value, docs/spec/census.md#canary).
pub const SLICE_MS: i64 = 300_000;
/// How long after the end of a round the census reads the evidence of its slice (start value,
/// docs/spec/census.md#health-evidence): collect writes the `live` row of a slice once the slice has ended, and the
/// `read` row of a connection when its answer came, each in an epoch of up to 10 s.
pub const EVIDENCE_WAIT_MS: i64 = 60_000;
/// How often the loop looks whether the clock was set back.
const BACK_EVERY: Duration = Duration::from_secs(1);
/// An open round looks this often for the relays that a user unblocked (start value): as often as collect reads the
/// registry (docs/spec/collect.md#relays).
const UNBLOCKED_EVERY: Duration = Duration::from_secs(30);
/// How long the own events of a round wait beside the checks of the next one for the chain to commit it: an epoch of up
/// to 10 s and the engine. With a chain that stands still they wait for the next judgement, and the round and its probe
/// keep their times.
const COMMIT_WAIT: Duration = Duration::from_secs(30);
/// The first wait before the last reads of a judged round are made again; each next one doubles, up to `RETRY_MAX`.
const RETRY_FIRST: Duration = Duration::from_millis(100);
const RETRY_MAX: Duration = Duration::from_secs(5);
/// The vantage id of this census: one census per database (docs/spec/data.md#census-tables, `rounds.monitor`).
pub const MONITOR: u16 = 1;
/// The census on the connection of its schema lock: `bigbrotr census`, the name a `migrate` that gives up prints.
const ROLE: &str = "census";

/// The end of the slice that holds `at_ms`: the next multiple of `SLICE_MS` after it.
pub fn slice_end(at_ms: i64) -> i64 {
    (at_ms.div_euclid(SLICE_MS) + 1) * SLICE_MS
}

/// The start of the round after one that `finished`, when the loop is ready for it at `now_ms`: `finished` while the
/// clock is still in the slice that `finished` opens; else `now_ms`, and the time between holds no round.
pub fn next_start(finished: i64, now_ms: i64) -> i64 {
    if now_ms < slice_end(finished) {
        finished
    } else {
        now_ms
    }
}

/// Ends when `clock` stands more than a slice before `started`, the start of the open round: it was ahead and is set
/// right. Each wait of the round is for a time of the clock before, which can be hours away.
async fn set_back(clock: &dyn Clock, started: i64) {
    while clock.now_ms() >= started.saturating_sub(SLICE_MS) {
        tokio::time::sleep(BACK_EVERY).await;
    }
}

/// Runs the rounds of `held` into the chain of `epochs` until `stop` resolves. A round runs the checks of its due relays
/// (`Checks::round`) and waits for its end; then the canary makes its probe, after the delay of the installation
/// (`Installation::probe_delay_ms`), and collect has
/// `EVIDENCE_WAIT_MS` to commit its last rows of the slice. So the deadline of `clock` is the end of the open round
/// once its checks have ended, then the time of its judgement. The judgement comes once the chain has committed the
/// round before (`Epochs::open`): the evidence of the slice (`Judge::read`), the changes into the registry on the
/// session of the census lock, then the round as one epoch: its checks with the copies they cite, the copies of the
/// changes, `relay_latest` with the health after the round, and its `rounds` row
/// (docs/spec/census.md#registry-writes). The next round starts at the end of this one, and its checks after the
/// judgement: a relay that it made `dormant` is not checked.
///
/// A round is `unknown` when the probe failed or the mass-failure guard fires (docs/spec/census.md#canary): its failed
/// checks are stored `unknown`, and no state or health changes. The failed checks of the round after a failed probe are
/// taken back too, whatever the probe at its end says: they come after the judgement of the round before, and the
/// network can have come back between them and the probe at their end. A relay whose failure a failed probe took back
/// is checked again in the first round that a passed probe starts (`Checks::retry`). One whose failure the guard or a
/// lost family took back waits for its next check point, as no probe says that this fault is over; a new or a `dormant`
/// relay is due in each round until one of its checks counts (`Seen::keep`).
///
/// With a publication (`Net::with_publication`), the own events of a judged round are signed beside the checks of the
/// next one, once the chain has the round, or before the next judgement when the chain is late (`COMMIT_WAIT`); an
/// `unknown` round and one that is not stored give none (`own::Monitor`).
///
/// With the canary off (`Canary::off`) it makes no round and waits for the stop.
///
/// The first round starts at the time of the call. The round open at the stop is not stored, nor any of its checks, and
/// nothing is judged from it; a stop never cuts a judgement from its round. A round whose registry, evidence or copies
/// cannot be read is not stored either: its time is a gap, as at a stop, the next round takes its number, and the
/// relays it checked stay due as before it (`Checks::stored`). `Err(ChainEnded)` when the chain no longer takes rows.
#[allow(
    clippy::too_many_arguments,
    reason = "what a run gives its loop: its store, locks, dialers, chain, clock and stop"
)]
pub async fn rounds<R: Resolve + Sync>(
    store: &Store,
    held: &Held,
    checks: &mut Checks<'_, R>,
    canary: &mut Canary<R>,
    epochs: &mut Epochs,
    clock: &dyn Clock,
    metrics: &CensusMetrics,
    stop: impl Future<Output = ()>,
) -> Result<(), Error> {
    tokio::pin!(stop);
    if canary.is_off() {
        tracing::info!("[collect] relays is empty: the census makes no round and asks no relay");
        stop.await;
        return Ok(());
    }
    let net = checks.net();
    let mut judge = net.parts.judge();
    let seeds = canary.seeds().to_vec();
    let mut tor_works = true;
    // Whether the clock was right in the round before, as far as the census knows.
    let mut right = true;
    let mut started = clock.now_ms();
    // The rows of the last probe: their time is after the end of the round that it ended.
    let mut probed: Vec<CheckRow> = Vec::new();
    // Whether the last probe passed; a probe that could not be made did not.
    let mut sound = true;
    // The vantage of the round before, when it was judged and sent.
    let mut judged: Option<String> = None;
    loop {
        let finished = slice_end(started);
        let number = epochs.next();
        let span = Span {
            round: number,
            from_ms: started,
            to_ms: finished,
            unknown: false,
        };
        let mut before = std::mem::take(&mut probed);
        before.retain(|r| (started..finished).contains(&r.at_ms));
        checks.probed(&mut before);
        checks.pool(canary.pool());
        if sound {
            checks.retry();
        }
        let (stored, editions) = (epochs.stored(), checks.editions());
        let of = checks.installation();
        let told = std::mem::take(&mut judged);
        let closed = async {
            let publish = async || {
                own::expire(store, clock.now_ms()).await;
                if let (Some(monitor), Some(vantage)) = (&net.monitor, told.as_deref()) {
                    let judged = Judged {
                        judge: &judge,
                        editions: &editions,
                        vantage,
                    };
                    monitor.round(net, store, clock, of, judged).await;
                }
            };
            let dials_fail = async {
                let Some(pacer) = &net.pacer else {
                    return Ok(None);
                };
                tokio::select! {
                    () = clock.until(finished) => return Ok(None),
                    () = pacer.due() => {}
                }
                let at_ms = clock.now_ms();
                let probe = canary.probe((net, of), store, clock, at_ms, true).await?;
                pacer.judged((net, clock), &probe, false, at_ms).await;
                Ok::<_, Error>(Some(probe))
            };
            let early = async {
                let stored = tokio::time::timeout(COMMIT_WAIT, stored).await == Ok(true);
                if stored {
                    publish().await;
                }
                stored
            };
            let (checked, published, early_probe) = tokio::join!(
                checks.round(store, clock, started, finished),
                early,
                dials_fail
            );
            let mut early_probe = early_probe?.unwrap_or_default();
            let broke = early_probe.path().is_some_and(|path| path != Path::Works);
            let delay = of.probe_delay_ms();
            clock.until(finished.saturating_add(delay)).await;
            let proved = std::mem::replace(&mut sound, false);
            let made = checked.as_ref().map_or(&[][..], |c| &c.rows);
            let made = made.iter().chain(&before);
            // Side by side: a silent Tor takes most of the wait for the rows of collect.
            let tor = Tor::of(
                (net, of),
                store,
                clock,
                made,
                Some(&seeds),
                (tor_works, finished),
            );
            let (probe, tor) =
                tokio::join!(canary.probe((net, of), store, clock, finished, false), tor);
            let (mut probe, tor) = (probe?, tor?);
            sound = probe.passed();
            if let Some(pacer) = &net.pacer {
                pacer.judged((net, clock), &probe, true, finished).await;
            }
            probed = std::mem::take(&mut probe.rows);
            probed.extend(tor.rows);
            // A probe because dials failed can end after the slice.
            let (late, inside) = (early_probe.rows.drain(..)).partition(|r| r.at_ms >= finished);
            probed.extend::<Vec<_>>(late);
            before.extend::<Vec<_>>(inside);
            let tor_worked = std::mem::replace(&mut tor_works, tor.works);
            clock.until(finished.saturating_add(EVIDENCE_WAIT_MS)).await;
            let mut checked = checked?;
            let rows = &mut checked.rows;
            rows.append(&mut before);
            let failed = failures(rows);
            if !proved || broke {
                // The probe that started the round failed: the network can have come back after these checks. Or one
                // inside it did, and it can be back at the end.
                rows.iter_mut().for_each(canary::unknown);
            }
            if let Some(lost) = probe.lost() {
                rows.iter_mut().for_each(|r| canary::without(lost, r));
                canary::unreached(rows);
            }
            if !tor.lost.is_empty() {
                let relays = tor.lost.len();
                let how = if tor.works {
                    "came back"
                } else {
                    "reaches no relay"
                };
                tracing::warn!("census round {number}: Tor {how} · {relays} Tor relays not judged");
                let silent = rows
                    .iter_mut()
                    .filter(|r| tor.lost.contains(&RelayId(r.relay)));
                silent.for_each(canary::unknown);
            }
            let mut round = epochs.open().await?;
            if !published {
                publish().await;
            }
            let mut found = judge.read(store, &span, rows).await?;
            let live = found.iter().filter(|(_, e)| !e.live.is_empty());
            checked.seen.live = (started, live.map(|(id, _)| *id).collect());
            if let Some(lost) = probe.lost() {
                judge.without(net, lost, &mut found).await;
            }
            tor_works |= judge.without_silent_tor(tor_worked, tor.proved, &mut found);
            let decision = judge.decide(&span, &found);
            let tally = decision.tally;
            let unknown = !probe.passed() || broke || canary::guard(tally);
            say(
                number,
                (&probe, broke),
                proved,
                unknown.then_some((found.len(), tally)),
            );
            let decision = if unknown {
                rows.iter_mut().for_each(canary::unknown);
                judge.decide(&Span { unknown, ..span }, &found)
            } else {
                decision
            };
            let left = failures(rows);
            let seen = &mut checked.seen;
            seen.keep(|relay| !failed.contains(&relay) || left.contains(&relay));
            if broke || !(proved && probe.passed()) {
                seen.again = failed;
            }
            round.contents(checks.settle(store, &mut checked).await?);
            round.copies(&held.lock, &checked.through).await?;
            round.checks(&held.lock, checked.rows).await?;
            Ok((round, (probe, broke), unknown, decision, checked.seen))
        };
        let closed = tokio::select! {
            () = &mut stop => return Ok(()),
            () = set_back(clock, started) => {
                tracing::warn!(
                    "census round {number}: the clock was set back: this round is not stored, the next one starts now"
                );
                // What is known of the rounds before has the times of the clock before.
                (judge, right) = (net.parts.judge(), true);
                checks.clock_set_back(clock.now_ms());
                probed.clear();
                started = clock.now_ms();
                continue;
            }
            closed = closed => closed,
        };
        // From the write of the changes on, the round is stored: a stop does not cut the write, nor does a failed read
        // drop the round.
        let written = match closed {
            Ok((round, probe, unknown, decision, seen)) => judge
                .write(&held.lock, decision)
                .await
                .map(|()| (round, probe, unknown, seen)),
            Err(e) => Err(e),
        };
        let (mut round, probe, unknown, seen) = match written {
            Ok(written) => written,
            Err(Error::ChainEnded) => return Err(Error::ChainEnded),
            Err(e) => {
                tracing::warn!(round = number, error = %e, "a round that is not judged is not stored");
                started = next_start(finished, clock.now_ms());
                continue;
            }
        };
        let mut wait = RETRY_FIRST;
        while let Err(e) = close(store, &held.lock, &mut round, &seen).await {
            tracing::warn!(round = number, error = %e, "the copies of a judged round are not read; read again after the wait");
            tokio::select! {
                () = &mut stop => return Ok(()),
                () = tokio::time::sleep(wait) => {}
            }
            wait = (wait * 2).min(RETRY_MAX);
        }
        let (probe, broke) = probe;
        let canary_ok = probe.passed() && !broke;
        let (vantage, vantage_asn) = checks.vantage(&probe);
        let clock_offset_s = net.clock_offset_s();
        if let Some(s) = clock_offset_s.filter(|_| !may_sign(clock_offset_s)) {
            tracing::warn!("census round {number}: clock off by {s} s: nothing is signed");
        }
        // The checks have the times of that clock, and those of the round after can come from before it was set right:
        // no 30166 tells them.
        let was_right = std::mem::replace(&mut right, may_sign(clock_offset_s));
        if !(right && was_right) {
            judge.forget();
        }
        let place = vantage.clone();
        let row = RoundRow {
            started_ms: started,
            finished_ms: finished,
            canary_ok,
            unknown,
            subjects: round.subjects(),
            families: probe.families(),
            vantage,
            vantage_asn,
            clock_offset_s,
        };
        round.send(row, |relay| judge.health(relay)).await?;
        // The chain holds the round: it commits it, or the run ends. Only now are its checks done.
        checks.stored(seen);
        judged = (!unknown).then_some(place);
        metrics.round_closed(finished, canary_ok, clock_offset_s);
        started = next_start(finished, clock.now_ms());
    }
}

/// The relays of the failed `open` and `read` rows of `rows`, the evidence of a round.
fn failures(rows: &[CheckRow]) -> HashSet<RelayId> {
    rows.iter()
        .filter(|r| r.status == CheckStatus::Fail)
        .filter(|r| matches!(r.kind, CheckKind::Open | CheckKind::Read))
        .map(|r| RelayId(r.relay))
        .collect()
}

/// The log lines of the probe that ended round `number`, and of a round that is not judged: `unknown` has the number of
/// relays with a row in it and how those that were `up` did. `proved`: the probe before passed; `broke`: one inside the
/// round did not.
fn say(number: u32, (probe, broke): (&Probe, bool), proved: bool, unknown: Option<(usize, Tally)>) {
    match (probe.passed(), proved) {
        (false, _) => tracing::warn!("census round {number}: canary {}", probe.says()),
        (true, false) => {
            tracing::info!("census round {number}: canary {} · resumed", probe.says());
        }
        (true, true) => {}
    }
    let Some((relays, Tally { up, failed })) = unknown else {
        return;
    };
    if probe.passed() && !broke {
        tracing::warn!(
            "census round {number}: {failed} of {up} relays that were up failed together"
        );
    }
    tracing::warn!("round {number} unknown · {relays} relays not judged · nothing published");
}

/// The last reads and writes of a judged round before it is sent: the next daily check of each `dormant` relay that it
/// checked, the copies of the state log and the alias tests. Each can be made again.
async fn close(
    store: &Store,
    lock: &CensusLock,
    round: &mut OpenRound<'_>,
    seen: &Seen,
) -> Result<(), Error> {
    for (relay, at_ms) in &seen.dormant {
        let next = system_time(at_ms.saturating_add(DORMANT_MS));
        // `false`: the check brought the relay back, or a user changed it.
        lock.recheck(*relay, next).await.map_err(Error::Store)?;
    }
    round.copy_log(store, lock).await?;
    round.alias_tests(lock).await?;
    Ok(())
}

/// The census lock of a database, the schema lock in shared mode, and of the run that holds them the number of its
/// first round, the value of the installation and the counts that it read last.
pub struct Held {
    lock: CensusLock,
    schema: SchemaLock,
    of: Installation,
    first: u32,
    fields: watch::Sender<Map<String, Value>>,
}

impl Held {
    /// The number of the first round of the run: one above the last round of the database.
    pub fn first(&self) -> u32 {
        self.first
    }

    /// The installation of the run.
    pub fn installation(&self) -> Installation {
        self.of
    }

    /// The census lock, on whose session a round reads its copies and writes its judgement.
    pub fn lock(&self) -> &CensusLock {
        &self.lock
    }

    /// The `fields` of the `role_status` row of the census (`status::role_fields`) as the run read them last: at its
    /// start and after each stored epoch, with `bb_census_relays`. Empty until the first read of the run has ended.
    pub fn fields(&self) -> watch::Receiver<Map<String, Value>> {
        self.fields.subscribe()
    }

    /// What an earlier census left in doubt goes onto the disk with the call of `store` (`CensusLock::on_disk`).
    pub async fn on_disk(&self, store: &Store) -> Result<(), bigbrotr_store::Error> {
        self.lock.on_disk(store).await
    }

    /// Enters the seed list `urls` of `release` at `at_ms`, once per release (docs/spec/census.md#sources): each URL
    /// that has no row in `relay` or `candidate` becomes a candidate of source `seed`, due at once
    /// (`CensusLock::seed`). Returns the candidates entered: 0 at a later start of the same release.
    pub async fn seed(&self, urls: &[RelayUrl], release: &str, at_ms: i64) -> Result<u64, Error> {
        self.lock
            .seed(&validate::seeds(urls, at_ms), release, system_time(at_ms))
            .await
            .map_err(Error::Store)
    }
}

/// Takes the census lock of the database of `store`, which stops every insert of an earlier census
/// (`Store::census_lock`), then the schema lock in shared mode (`schema`, which waits on `clock` for `migrate`), then
/// reads the number of its last round, for a run of the installation `of`. `Err(CensusLocked)` when another census
/// holds the lock: the census exits 1, and it waits for no `migrate`. `Err(Newer)` or `Err(Changed)` on a schema that
/// this binary does not know: exit 2.
pub async fn start(
    store: &Store,
    clock: &dyn Clock,
    of: Installation,
) -> Result<Held, bigbrotr_store::Error> {
    let lock = store.census_lock().await?;
    let schema = schema(store, clock).await?;
    let last = store.last_round().await?;
    Ok(Held {
        lock,
        schema,
        of,
        // u32 rounds of 5 min last 40,000 years.
        first: last.saturating_add(1),
        fields: watch::Sender::new(Map::new()),
    })
}

/// The start step of every role (docs/spec/deploy.md#upgrade, the start table), also at the end of a pause: the schema
/// lock in shared mode, taken once no migration is announced and kept when both ledgers are those of this binary. The
/// announcement is read first on a connection with no lock, so a census that waits holds nothing that a `migrate`
/// waits for or names. The ledgers are read under the lock, so no `migrate` applies between the read and the run. A
/// migration announced, an announcement that cannot be read, or an older database: the census waits for `migrate` and
/// tries again one governor tick later on `clock`. A newer database or a changed migration is the error (exit 2).
async fn schema(store: &Store, clock: &dyn Clock) -> Result<SchemaLock, bigbrotr_store::Error> {
    let tick = i64::try_from(governor::TICK.as_millis()).unwrap_or(i64::MAX);
    let mut said = None;
    loop {
        let why = match migrations::announcement(store).await {
            Ok(Some(_)) => "a migration is announced",
            Err(e) => {
                tracing::warn!(error = %e, "the announcement of migrate is not read; read again at the next tick");
                "the announcement of migrate is not read"
            }
            Ok(None) => match SchemaLock::shared(store, ROLE).await? {
                None => "a migration is announced",
                Some(lock) => {
                    if migrations::migrate(store, Mode::Check).await?.is_empty() {
                        return Ok(lock);
                    }
                    lock.release().await?;
                    "the schema is older than this binary"
                }
            },
        };
        if said != Some(why) {
            tracing::warn!(why, "the census waits for migrate");
            said = Some(why);
        }
        clock.until(clock.now_ms().saturating_add(tick)).await;
    }
}

/// Runs the rounds of `held` on `clock` until `stop` resolves, with the checks of each round on `net`, through a census
/// chain on the writer of `store`, and sets the census metrics and `Held::fields`: the registry counts from a read at
/// the start and one after each stored epoch. A read runs beside the rounds, which never wait for it, and it has no
/// timer: an epoch stored while a read still runs drops that read for a new one. `listed` is the list of `[collect]
/// relays`, read at the start of the run (docs/spec/census.md#scope): the run enters its URLs into the registry before
/// the first round (`enter`; `Err(Store)` when one is not entered), the rounds check only its relays, and the
/// candidates wait. With
/// `None` (`relays = "discovered"`) the rounds check every relay of the registry, and a validation pass, then a pass
/// of the re-tests of the alias test (`alias::Tester::pass`), on `net` run beside them, at the start and after each
/// stored epoch once the passes before have ended. Discovery runs beside them too, with a list as without one, as
/// `discovery` says (`discover::Discoverer::run`). `places` holds the address databases and the vantage. `canary`
/// makes the probe at the end of each round. After the stop the chain commits the last closed round, then the run
/// ends. `Err(LockLost)` as soon as the session of the lock
/// ends, whatever the run waits for then: an open round or its checks, a held chain, a read of the registry counts, a
/// validation pass or a pass of step 1, the chain that sends an epoch again, or a pause. The chain is stopped first, so
/// the run sends no insert after the loss; an insert that the server took before it still lands
/// (docs/spec/data.md#writer-stopped).
///
/// At each tick of `ticks` (`governor::Every` in the role: every 10 s) the run reads the announcement of a `migrate`
/// on the connection of its schema lock. A live one pauses it (docs/spec/deploy.md#upgrade, step 2): the run stops as
/// at a stop (the open round is not stored, the chain commits the last closed round), releases the schema lock and
/// writes nothing until the announcement is gone (`schema`, on `clock`); then its rounds go on, numbered on from the
/// last stored round. `Err(SchemaLost)` when the hold cannot be read: the run ends at once with no clean stop, as at a
/// lost lock. A schema that this binary does not know after the pause is `Err(Store)`. A source of ticks that ends
/// ends the run as `stop` does.
#[allow(
    clippy::too_many_arguments,
    reason = "what the role injects: its store, locks, dialer, list, clocks and stop"
)]
pub async fn run<R: Resolve + Sync>(
    store: &Store,
    held: Held,
    net: &Net<R>,
    listed: Option<&[RelayUrl]>,
    places: Places,
    discovery: Options,
    mut canary: Canary<R>,
    clock: &dyn Clock,
    metrics: &CensusMetrics,
    mut ticks: impl governor::Clock,
    stop: impl Future<Output = ()>,
) -> Result<(), Error> {
    tokio::pin!(stop);
    let measured = listed.map_or(Relays::Discovered, |l| Relays::List(l.to_vec()));
    let checks = Checks::new(net, held.of, listed).with_places(places);
    let mut checks = checks.with_unblocked(UNBLOCKED_EVERY);
    // Kept over a pause, as the checks are: the waits of the tests with no result, and what discovery heard.
    let tester = Tester::new(net);
    let discoverer = Discoverer {
        store,
        net,
        clock,
        metrics,
        options: &discovery,
        listed,
        heard: Mutex::default(),
    };
    net.learned(clock).await?;
    let mut held = held;
    if let Some(urls) = listed {
        tokio::select! {
            entered = enter(store, urls) => entered?,
            () = &mut stop => return Ok(()),
            () = held.lock.lost() => return Err(Error::LockLost),
            () = held.schema.lost() => return Err(Error::SchemaLost),
        }
    }
    loop {
        // On the heap: with its rounds and passes it is nearly the whole future of a run, which each caller would hold.
        let paused = Box::pin(stretch(
            store,
            &held,
            (&tester, &discoverer),
            (&mut checks, &mut canary),
            (&measured, clock, metrics),
            &mut ticks,
            stop.as_mut(),
        ))
        .await?;
        if !paused {
            return Ok(());
        }
        let Held {
            lock,
            schema: hold,
            of,
            fields,
            ..
        } = held;
        if let Err(e) = hold.release().await {
            tracing::warn!(error = %e, "the schema lock ended with its connection");
        }
        tracing::warn!(
            "the census pauses for a migration: its last closed round is committed, and it stores nothing until the \
             announcement is gone"
        );
        let hold = tokio::select! {
            () = &mut stop => return Ok(()),
            () = lock.lost() => return Err(Error::LockLost),
            hold = schema(store, clock) => hold.map_err(Error::Store)?,
        };
        // The chain committed every round it took: the last one stored is the last of the database.
        let last = store.last_round().await.map_err(Error::Store)?;
        held = Held {
            lock,
            schema: hold,
            of,
            first: last.saturating_add(1),
            fields,
        };
        tracing::info!(
            round = held.first,
            "the census goes on after the migration announcement"
        );
    }
}

/// Enters the URLs of the list of `[collect] relays` into the registry, as the start of collect does: the list is the
/// user's permission (docs/spec/census.md#scope). A URL with no relay row becomes an `active` relay; a row that exists
/// keeps its state. It waits for another writer of the same URL (`Store::relay_id`), and stops at the first URL that is
/// not entered.
async fn enter(store: &Store, urls: &[RelayUrl]) -> Result<(), Error> {
    for url in urls {
        store
            .relay_id(url, "operator")
            .await
            .map_err(Error::Store)?;
    }
    Ok(())
}

/// The run of `held` from its start, or from the end of a pause, to a stop or a pause (`run`), on a census chain of its
/// own. Returns whether a live announcement ended it, once the chain has committed what it took.
async fn stretch<R: Resolve + Sync>(
    store: &Store,
    held: &Held,
    (tester, discoverer): (&Tester<'_, Net<R>>, &Discoverer<'_, R>),
    (checks, canary): (&mut Checks<'_, R>, &mut Canary<R>),
    (measured, clock, metrics): (&Relays, &dyn Clock, &CensusMetrics),
    ticks: &mut impl governor::Clock,
    stop: Pin<&mut impl Future<Output = ()>>,
) -> Result<bool, Error> {
    let schema = &held.schema;
    // With a list the candidates wait.
    let validate = *measured == Relays::Discovered;
    let net = checks.net();
    let writer = store.writer().await.map_err(Error::Store)?;
    let (acks, mut acked) = watch::channel(None);
    let (rows, rows_rx) = mpsc::channel(1);
    let mut chain = Chain(tokio::spawn(chain::census::run(rows_rx, writer, acks)));
    let mut epochs = Epochs::new(rows, acked.clone(), held.first);
    let pause = Notify::new();
    // The write of the day counters. Its statement waits for the one connection that the checks, the passes and the
    // discovery of this task use too, so the loop drives it beside them: an arm that waited for it would leave the
    // holder of the connection with nothing that drives it. It is out of the loop, whose end does not cut it.
    let write = net.write_asks();
    tokio::pin!(write);
    let mut writing = false;
    let until_end = async {
        // A pause and the end of the ticks end the loop as the stop does: none cuts a judgement from its round.
        let ends = async {
            tokio::select! {
                () = stop => {}
                () = pause.notified() => {}
            }
        };
        // On the heap: the future of a round is the largest part of a run.
        let mut looped = Box::pin(rounds(
            store,
            held,
            checks,
            canary,
            &mut epochs,
            clock,
            metrics,
            ends,
        ));
        let read = counts(store, clock, net, measured, metrics, &held.fields);
        let pass = passes(store, &held.lock, tester, clock);
        // It never ends, so its branch below only drives it.
        let (ticked, to_discovery) = watch::channel(());
        let mut discovering = Box::pin(discoverer.run(to_discovery));
        // It never ends, as the one above, and with no publication it does nothing.
        let mut delivering = Box::pin(async {
            let mut routes = Vec::new();
            if let Some(monitor) = &net.monitor {
                monitor.claim(net.probe_key(), store, clock).await;
                routes.push(monitor.route());
            }
            if let Some(relays) = &net.ranks {
                routes.push(own::ranks(store, clock, relays).await);
            }
            own::deliver(net, store, clock, &routes).await;
        });
        let mut ticks_of_dials = ticked.subscribe();
        let mut counting = Box::pin(async {
            while ticks_of_dials.changed().await.is_ok() {
                net.count_dials(clock).await;
            }
            std::future::pending::<()>().await;
        });
        tokio::pin!(read, pass);
        let mut reading = true;
        let mut passing = validate;
        let (mut ticking, mut paused) = (true, false);
        loop {
            tokio::select! {
                ended = &mut looped => return ended.map(|()| paused),
                () = &mut read, if reading => reading = false,
                () = &mut pass, if passing => passing = false,
                () = &mut discovering => {}
                () = &mut delivering => {}
                () = &mut counting => {}
                () = &mut write, if writing => writing = false,
                Ok(()) = acked.changed() => {
                    read.set(counts(store, clock, net, measured, metrics, &held.fields));
                    reading = true;
                    if validate && !passing {
                        pass.set(passes(store, &held.lock, tester, clock));
                        passing = true;
                    }
                }
                tick = ticks.tick(), if ticking => match tick {
                    None => {
                        ticking = false;
                        pause.notify_one();
                    }
                    Some(_) => {
                        ticked.send_replace(());
                        match schema.announced().await {
                            Ok(None) if writing => {}
                            Ok(None) => {
                                write.set(net.write_asks());
                                writing = true;
                            }
                            Ok(Some(_)) => {
                                paused = true;
                                pause.notify_one();
                            }
                            Err(e) => {
                                tracing::error!(
                                    error = %e,
                                    "the schema lock is not read: the census ends with no clean stop"
                                );
                                return Err(Error::SchemaLost);
                            }
                        }
                    }
                },
                () = schema.lost() => return Err(Error::SchemaLost),
            }
        }
    };
    let paused = tokio::select! {
        ended = until_end => match ended {
            Ok(paused) => paused,
            Err(e) => {
                chain.stop().await;
                return Err(e);
            }
        },
        () = held.lock.lost() => return Err(chain.lost().await),
    };
    if writing {
        write.await;
    }
    net.write_asks().await;
    // The clean stop, and the pause: the chain commits what it holds once the sender is gone.
    drop(epochs);
    let committed = tokio::select! {
        ended = &mut chain.0 => ended,
        () = held.lock.lost() => return Err(chain.lost().await),
        () = schema.lost() => {
            chain.stop().await;
            return Err(Error::SchemaLost);
        }
    };
    committed.map_err(|_| Error::ChainEnded)?;
    Ok(paused)
}

/// The task of the census chain of a run. It never outlives the run: a run that ends another way stops it.
struct Chain(JoinHandle<()>);

impl Chain {
    /// Stops the chain and waits until it has stopped, so it sends no insert after the lock is lost. This does not
    /// stop an insert that the server already took.
    async fn lost(&mut self) -> Error {
        self.stop().await;
        Error::LockLost
    }

    /// Stops the chain and waits until it has stopped: the run ends with no clean stop.
    async fn stop(&mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One validation pass, then one pass of the re-tests of the alias test. One after the other: each pass keeps one
/// connection to a host at a time, or the two of a comparison, whose turn holds back every other open of the census to
/// the host, so the census holds at most 2 connections to one host at the same time (docs/spec/census.md#pace, rule 2).
/// A pass that fails is said in the log: the next one comes after the next stored epoch.
async fn passes<R: Resolve + Sync>(
    store: &Store,
    lock: &CensusLock,
    tester: &Tester<'_, Net<R>>,
    clock: &dyn Clock,
) {
    if let Err(e) = validate::pass(tester, store, lock, clock).await {
        tracing::warn!(error = %e, "a validation pass ended early");
    }
    if let Err(e) = tester.pass(store, lock, clock).await {
        tracing::warn!(error = %e, "a pass of the alias tests ended early");
    }
}

/// Reads the registry counts into `bb_census_relays` and the fields of the `role_status` row into `fields`. A read
/// that fails keeps the last ones: both wait for the read after the next stored epoch.
async fn counts<R>(
    store: &Store,
    clock: &dyn Clock,
    net: &Net<R>,
    measured: &Relays,
    metrics: &CensusMetrics,
    fields: &watch::Sender<Map<String, Value>>,
) {
    let mut networks = Network::ALL.to_vec();
    networks.retain(|network| net.guard.dials(*network));
    let read = async {
        let now = system_time(clock.now_ms());
        let read = store.census_status(measured, &networks, now, true).await?;
        metrics.set_relays(&read.relays);
        let clock_offset_s = net.clock_offset_s();
        let ended = read.newest_round.as_ref().map(|r| r.row.finished_ms);
        status::role_fields(
            store,
            (measured, &networks),
            (read.last_check_ms, ended),
            clock_offset_s,
        )
        .await
    };
    match read.await {
        Ok(read) => {
            fields.send_replace(read);
        }
        Err(e) => tracing::warn!(error = %e, "the registry counts are not read"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a slice end is the next multiple of 5 min after a time, also for a time on a boundary and before
    // 1970; the next round starts at the end of the last one while the clock is in the next slice, else at the
    // clock. Source of truth: docs/spec/census.md#canary ("Round", "Gaps"), the cases worked out here by hand.
    #[test]
    fn slices() {
        assert_eq!(slice_end(0), 300_000);
        assert_eq!(slice_end(299_999), 300_000);
        assert_eq!(slice_end(300_000), 600_000);
        assert_eq!(slice_end(-1), 0);
        assert_eq!(slice_end(1_796_854_512_345), 1_796_854_800_000);
        assert_eq!(next_start(300_000, 300_000), 300_000);
        assert_eq!(next_start(300_000, 599_999), 300_000);
        assert_eq!(next_start(300_000, 600_000), 600_000);
        assert_eq!(next_start(300_000, 1_500_001), 1_500_001);
        // A clock set back keeps the tile: the next round starts at the end of the last one.
        assert_eq!(next_start(300_000, 100_000), 300_000);
    }
}
