//! The write probe (docs/spec/census.md#write-probe): whether a relay accepts, stores and keeps an event of an honest
//! key that it does not know. It is on when the dialer of the run has the probe key (`Net::with_probe`), and it runs
//! beside the checks of a round (`Checks::round`), whose rows it adds to.
//!
//! The day of a relay has four slots at fixed times of the installation, so a restart moves none: the first is `d`, the
//! others are `h`. Each slot has at most one write, in its first hour (`LATE_MS`). A slot whose time came before the
//! run began has none: the run cannot know whether the open round of the run before, which is not stored, had it.
//!
//! What a probe has to know of the ones before it (`Past`) comes from their `checks` rows: the rows of the runs before,
//! read at the first round, and then its own, taken in the same way. So a restart forgets neither the events to read
//! again, nor a rate limit, nor a run of refusals.
//!
//! Every key byte stays in the `Signer`. The message of an `OK` is relay text: its prefix is the reason, and its text
//! goes into `reason_text` as every relay text does (`monitor::clean`).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::refusal::{Closed, Refusal};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::sign::{Signer, Template, may_sign};
use bigbrotr_core::{Event, EventId, Kind, RelayId};
use bigbrotr_net::addr;
use bigbrotr_net::dial::Resolve;
use bigbrotr_net::publish::{self, Ack, Answer, Opened, Outgoing};
use bigbrotr_net::read_back::{Again, Ask, Found, ReadBack};
use bigbrotr_store::Store;
use bigbrotr_store::census_reads::{CensusRelay, ProbeRow};
use bigbrotr_store::chain::Clock;
use bigbrotr_store::writer::{CheckKind, CheckRow, ProbeSlot};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use serde_json::Value;
use tokio::sync::SemaphorePermit;

use crate::checks::{Net, PARALLEL, Turn, system_time};
use crate::installation::Installation;
use crate::monitor::{self, METHOD, NOTICE_TEXT};
use crate::part::{Share, Use};

/// NIP-78, addressable: a write replaces the event of its slot.
pub const KIND: Kind = Kind(30078);
/// What the event says to the operator who reads it.
pub const CONTENT: &str = "BigBrotr write probe. One event per slot, replaced every 6 h (slot h) or every day (slot \
     d). How BigBrotr reads relays: https://bigbrotr.com/operators";

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
/// A write each this long: four a day (start value).
const SLOT_MS: i64 = 6 * HOUR_MS;
/// A write that has to wait (a pause of the host, its budget) goes out this long after the time of its slot at the
/// latest: the read 1 h after it still comes before the next slot.
const LATE_MS: i64 = HOUR_MS;
/// The slots of a relay lie this long after its check points: the `open` and `read` of the relay do not wait for the
/// requests of its probe.
const SHIFT_MS: i64 = 15 * 60_000;
/// The event of slot `h` is read again this long after its write.
const H_READ_MS: i64 = HOUR_MS;
/// No probe on a relay this long after a write that it answered with `rate-limited`.
const RATE_LIMITED_MS: i64 = DAY_MS;
/// After this many writes in a row that a relay refused with one fixed answer, a write each `WEEK_MS` (start values).
const FIXED_RUN: u32 = 3;
const WEEK_MS: i64 = 7 * DAY_MS;
/// The rows of the runs before are read back this far: a run of three weekly refusals, and a week of a stopped census.
const PAST_MS: i64 = 4 * WEEK_MS;

/// The `d` tag of a slot.
fn d(slot: ProbeSlot) -> &'static str {
    match slot {
        ProbeSlot::H => "nip66-probe:h",
        ProbeSlot::D => "nip66-probe:d",
    }
}

/// The life of the event of a slot in its `expiration` tag: longer than the time to its second read.
fn life_s(slot: ProbeSlot) -> u64 {
    match slot {
        ProbeSlot::H => 3 * 3_600,
        ProbeSlot::D => 3 * 86_400,
    }
}

/// One slot of a relay: the time from which its write is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    start_ms: i64,
    slot: ProbeSlot,
}

impl Slot {
    /// The slot of `relay` that holds `at_ms`.
    fn at(of: Installation, relay: RelayId, at_ms: i64) -> Slot {
        let phase = of.offset(relay, DAY_MS) + SHIFT_MS;
        let nth = (at_ms - phase).div_euclid(SLOT_MS);
        Slot {
            start_ms: phase + nth * SLOT_MS,
            slot: match nth.rem_euclid(DAY_MS / SLOT_MS) {
                0 => ProbeSlot::D,
                _ => ProbeSlot::H,
            },
        }
    }
}

/// An event that a relay took and that is not read a second time yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Taken {
    id: [u8; 32],
    /// The start of its write; its `created_at` is the second that holds it.
    at_ms: i64,
    /// The relay took it only after AUTH.
    after_auth: bool,
}

impl Taken {
    fn created_s(&self) -> u64 {
        u64::try_from(self.at_ms.div_euclid(1000)).unwrap_or(0)
    }
}

/// What the probes of a relay before this one say of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Past {
    /// The start of the last write.
    written_ms: Option<i64>,
    /// No probe before this time.
    quiet_until_ms: i64,
    h: Option<Taken>,
    d: Option<Taken>,
    /// The writes at the end that the relay refused with one fixed answer, and their number.
    refused: Option<(CheckReason, u32)>,
    /// The slot of a write of this run whose `stored` read did not come yet.
    unread: Option<ProbeSlot>,
}

/// What a round does on a relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The `stored` read that a round before left.
    Stored(ProbeSlot),
    /// The `retained` read of slot `h`.
    Retained,
    /// The write of a slot: the `retained` read of the event that it replaces before it, `stored` after it.
    Write(ProbeSlot),
}

impl Past {
    fn taken(&mut self, slot: ProbeSlot) -> &mut Option<Taken> {
        match slot {
            ProbeSlot::H => &mut self.h,
            ProbeSlot::D => &mut self.d,
        }
    }

    /// Takes a `write` or a `retained` row, in the order of their times.
    fn take(&mut self, row: &ProbeRow) {
        let Some(slot) = row.slot else { return };
        if row.kind == CheckKind::Retained {
            let read = |e: &Taken| Some(e.id) == row.event;
            self.taken(slot).take_if(|e| read(e));
            return;
        }
        self.written_ms = Some(row.at_ms);
        match (row.status, row.reason) {
            // No connection, or a fault of this host: it says nothing of the relay.
            (CheckStatus::Skip | CheckStatus::Unknown, _) => {}
            (CheckStatus::Ok, reason) => {
                self.refused = None;
                *self.taken(slot) = row.event.map(|id| Taken {
                    id,
                    at_ms: row.at_ms,
                    after_auth: reason == Some(CheckReason::AfterAuth),
                });
            }
            (CheckStatus::Fail, reason) => {
                *self.taken(slot) = None;
                if reason == Some(CheckReason::RateLimited) {
                    self.quiet_until_ms = row.at_ms.saturating_add(RATE_LIMITED_MS);
                }
                self.refused = reason.filter(|r| fixed(*r, row.authed)).map(|r| {
                    let before = self.refused.filter(|(b, _)| *b == r).map_or(0, |(_, n)| n);
                    (r, before.saturating_add(1))
                });
            }
        }
    }

    /// The start of the first slot after the last write that has a write.
    fn next_ms(&self, of: Installation, relay: RelayId) -> i64 {
        let Some(at) = self.written_ms else {
            return i64::MIN;
        };
        let weekly = self.refused.is_some_and(|(_, n)| n >= FIXED_RUN);
        Slot::at(of, relay, at).start_ms + if weekly { WEEK_MS } else { SLOT_MS }
    }

    /// The step of `relay` in the round that goes on from `begins` to `finished`, and its time. `from_ms`: a slot
    /// before it has no write. `signs`: whether the probe key may sign (`may_sign`); while it may not, the read-backs
    /// wait and hold up no slot.
    fn due(
        &self,
        of: Installation,
        relay: RelayId,
        from_ms: i64,
        (begins, finished): (i64, i64),
        signs: bool,
    ) -> Option<(i64, Step)> {
        if begins < self.quiet_until_ms {
            return None;
        }
        if let Some(slot) = self.unread.filter(|_| signs) {
            return Some((begins, Step::Stored(slot)));
        }
        if let Some(event) = self.h.filter(|_| signs) {
            let at = event.at_ms.saturating_add(H_READ_MS);
            if at < finished {
                return Some((at.max(begins), Step::Retained));
            }
        }
        let Slot { start_ms, slot } = Slot::at(of, relay, finished - 1);
        let due = start_ms >= self.next_ms(of, relay).max(from_ms)
            && begins < start_ms.saturating_add(LATE_MS);
        due.then(|| (start_ms.max(begins), Step::Write(slot)))
    }
}

/// Whether the relay gives `reason` to every write of the probe key: an answer to who writes or to the kind, not to the
/// moment. `auth-required` is one only when the write was `authed`.
fn fixed(reason: CheckReason, authed: bool) -> bool {
    match reason {
        CheckReason::Blocked
        | CheckReason::Restricted
        | CheckReason::PaymentRequired
        | CheckReason::Pow => true,
        CheckReason::AuthRequired => authed,
        _ => false,
    }
}

/// What the newest NIP-11 document of a relay declares, as the probe reads it; nothing for a relay with no document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Declared {
    /// NIP-40: the event carries an `expiration`.
    expiration: bool,
    /// NIP-42: the read-backs wait for a challenge.
    auth: bool,
    min_pow: Option<u64>,
}

impl Declared {
    /// Of `facts`, the JSON object of `docs.facts`.
    fn of(facts: &str) -> Declared {
        let facts: Value = serde_json::from_str(facts).unwrap_or_default();
        let nips = facts["declared_nips"].as_array();
        let lists = |nip: u64| nips.is_some_and(|n| n.iter().any(|v| v.as_u64() == Some(nip)));
        Declared {
            expiration: lists(40),
            auth: lists(42),
            min_pow: facts["limitation"]["min_pow_difficulty"].as_u64(),
        }
    }

    /// Whether the event `e` of `slot` is past its `expiration` at `now_ms`.
    fn expired(&self, slot: ProbeSlot, e: &Taken, now_ms: i64) -> bool {
        let now_s = u64::try_from(now_ms.div_euclid(1000)).unwrap_or(0);
        self.expiration && now_s >= e.created_s() + life_s(slot)
    }
}

/// The probes of a census run.
#[derive(Debug)]
pub struct Probes {
    of: Installation,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// The start of the first round; `None` until the rows of the runs before are read.
    from_ms: Option<i64>,
    relays: HashMap<RelayId, Past>,
}

/// A connection of a step: its start, itself, and its place on Tor.
type Placed<'n> = (i64, Result<Opened, Answer>, Option<SemaphorePermit<'n>>);

/// What a step works with: the dialer, the probe key, the clock and the end of the round.
struct Work<'w, R> {
    net: &'w Net<R>,
    signer: &'w Signer,
    clock: &'w dyn Clock,
    finished: i64,
    relay: CensusRelay,
    declared: Declared,
}

impl Probes {
    pub(crate) fn new(of: Installation) -> Probes {
        Probes {
            of,
            state: Mutex::default(),
        }
    }

    fn past<T>(&self, relay: RelayId, f: impl FnOnce(&mut Past) -> T) -> T {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        f(state.relays.entry(relay).or_default())
    }

    /// The rows of the probes of the round `[started, finished)` on `relays`, those that the run measures: none with no
    /// probe key. Only an `active` relay with health `up` or `flaky` that does not refuse this installation is
    /// probed, on a network that the guard of the run dials. The probe is no evidence of the round: a read of the store that fails leaves the round without it.
    pub(crate) async fn round<R: Resolve + Sync>(
        &self,
        net: &Net<R>,
        store: &Store,
        clock: &dyn Clock,
        relays: Vec<CensusRelay>,
        started: i64,
        finished: i64,
    ) -> Vec<CheckRow> {
        let Some(signer) = net.probe_key() else {
            return Vec::new();
        };
        let read = async {
            let from_ms = self.before(store, started).await?;
            let begins = clock.now_ms().max(started);
            let signs = may_sign(net.clock_offset_s());
            let mut due: Vec<(i64, Step, CensusRelay)> = relays
                .into_iter()
                .filter(|r| net.guard.dials(r.network) && probed(r))
                .filter_map(|r| {
                    let past = self.past(r.id, |p| p.clone());
                    let (at, step) = past.due(self.of, r.id, from_ms, (begins, finished), signs)?;
                    Some((at, step, r))
                })
                .collect();
            due.sort_by_key(|(at, _, r)| (*at, r.id));
            let ids: Vec<(RelayId, u32)> = due.iter().map(|(_, _, r)| (r.id, r.host)).collect();
            let declared: HashMap<RelayId, Declared> = store
                .nip11_facts(&ids)
                .await?
                .into_iter()
                .map(|(relay, facts)| (relay, Declared::of(&facts)))
                .collect();
            Ok::<_, bigbrotr_store::Error>((due, declared))
        };
        let (due, declared) = match read.await {
            Ok(read) => read,
            Err(e) => {
                tracing::warn!(error = %e, "the past of the write probe is not read: this round probes no relay");
                return Vec::new();
            }
        };
        let mut due = due.into_iter().peekable();
        let mut running = FuturesUnordered::new();
        let mut rows = Vec::new();
        loop {
            let next = due.peek().map(|(at, _, _)| *at);
            tokio::select! {
                biased;
                Some(done) = running.next(), if !running.is_empty() => rows.extend::<Vec<CheckRow>>(done),
                () = clock.until(next.unwrap_or_default()), if next.is_some() && running.len() < PARALLEL => {
                    if let Some((_, step, relay)) = due.next() {
                        let work = Work {
                            net,
                            signer,
                            clock,
                            finished,
                            declared: declared.get(&relay.id).copied().unwrap_or_default(),
                            relay,
                        };
                        running.push(self.step(work, step));
                    }
                }
                else => return rows,
            }
        }
    }

    /// The time from which a slot has a write, once the rows of the runs before are taken: the start of the first
    /// round of this run.
    async fn before(&self, store: &Store, started: i64) -> Result<i64, bigbrotr_store::Error> {
        let known = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .from_ms;
        if let Some(from_ms) = known {
            return Ok(from_ms);
        }
        let rows = store.probe_rows(system_time(started - PAST_MS)).await?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for row in rows {
            state.relays.entry(row.relay).or_default().take(&row);
        }
        Ok(*state.from_ms.insert(started))
    }

    /// The rows of one step. A step that has to wait gives none, and the next round takes it again.
    ///
    /// While the clock of this host is wrong the probe key signs nothing: a slot has a `write` row that says so, and a
    /// read-back waits, as the AUTH that it may need states the time too and the refusal of it would be no fact of the
    /// relay (docs/spec/nip66.md#enable, "The clock").
    async fn step<R: Resolve + Sync>(&self, w: Work<'_, R>, step: Step) -> Vec<CheckRow> {
        if !may_sign(w.net.clock_offset_s()) {
            let Step::Write(slot) = step else {
                return Vec::new();
            };
            let mut row = w.row(CheckKind::Write, w.clock.now_ms(), slot, None);
            (row.status, row.reason) = (CheckStatus::Skip, Some(CheckReason::Monitor));
            self.past(w.relay.id, |p| p.take(&fact(&row)));
            return vec![row];
        }
        let (host, now_ms) = (w.relay.url.host(), w.clock.now_ms());
        let Some(_unit) = w.net.parts.unit(host, Use::Probe, now_ms) else {
            return Vec::new();
        };
        match step {
            Step::Stored(slot) => self.stored(&w, slot).await.into_iter().collect(),
            Step::Retained => self.retained(&w, ProbeSlot::H).await.into_iter().collect(),
            Step::Write(slot) => {
                let mut rows = Vec::new();
                if self.past(w.relay.id, |p| p.taken(slot).is_some()) {
                    match self.retained(&w, slot).await {
                        Some(row) => rows.push(row),
                        // Its event is replaced only once it was read.
                        None => return rows,
                    }
                }
                rows.extend(self.write(&w, slot).await);
                if self.past(w.relay.id, |p| p.unread == Some(slot)) {
                    rows.extend(self.stored(&w, slot).await);
                }
                rows
            }
        }
    }

    /// `write`: the new event of `slot`, and the answer of the relay. `None`: it has to wait.
    async fn write<R: Resolve + Sync>(&self, w: &Work<'_, R>, slot: ProbeSlot) -> Option<CheckRow> {
        // An `EVENT` is no request of docs/spec/collect.md#limits: its turn asks for no room.
        let turn = w.net.host_turn(&w.relay.url).await;
        let (at_ms, opened, _place) = w.open(turn).await?;
        let event = event(w.signer, slot, at_ms, w.declared.expiration);
        let mut row = w.row(CheckKind::Write, at_ms, slot, Some(event.id));
        match opened {
            Err(why) => w.dependency(&mut row, why).await,
            Ok(opened) => {
                // Before the event goes out: a round that ends here, at a pause of the run, writes no second one.
                self.past(w.relay.id, |p| p.written_ms = Some(at_ms));
                let outgoing = Outgoing::of(&event.to_json()).ok()?;
                let (url, table) = (&w.relay.url, &w.net.table);
                let (ack, ms) = opened.send(&outgoing, Some(w.signer), url, table).await;
                row.ms = ms;
                if let Some(refusal) = written(&mut row, ack, w.declared.min_pow) {
                    w.refused(at_ms, refusal, false).await;
                }
            }
        }
        self.past(w.relay.id, |p| {
            p.take(&fact(&row));
            p.unread = (row.status == CheckStatus::Ok).then_some(slot);
        });
        Some(row)
    }

    /// `stored`: the event of the last write of `slot`, on a second connection. `None`: it has to wait.
    async fn stored<R: Resolve + Sync>(
        &self,
        w: &Work<'_, R>,
        slot: ProbeSlot,
    ) -> Option<CheckRow> {
        let e = self.past(w.relay.id, |p| *p.taken(slot))?;
        let (at_ms, read) = self.read_back(w, slot, &e, Again::Id).await?;
        let mut row = w.row(CheckKind::Stored, at_ms, slot, Some(EventId(e.id)));
        if let Some(back) = w.answered(&mut row, read).await {
            (row.status, row.reason) = match back {
                Found::Event => (CheckStatus::Ok, None),
                _ => absent(&e),
            };
        }
        self.past(w.relay.id, |p| p.unread = None);
        Some(row)
    }

    /// `retained`: the event of `slot` some time after its write. `None`: it has to wait.
    async fn retained<R: Resolve + Sync>(
        &self,
        w: &Work<'_, R>,
        slot: ProbeSlot,
    ) -> Option<CheckRow> {
        const EXPIRED: (CheckStatus, Option<CheckReason>) =
            (CheckStatus::Skip, Some(CheckReason::NotApplicable));
        let e = self.past(w.relay.id, |p| *p.taken(slot))?;
        let now_ms = w.clock.now_ms();
        let row = if w.declared.expired(slot, &e, now_ms) {
            let mut row = w.row(CheckKind::Retained, now_ms, slot, Some(EventId(e.id)));
            (row.status, row.reason) = EXPIRED;
            row
        } else {
            let (at_ms, read) = self.read_back(w, slot, &e, Again::Address).await?;
            let mut row = w.row(CheckKind::Retained, at_ms, slot, Some(EventId(e.id)));
            if let Some(back) = w.answered(&mut row, read).await {
                (row.status, row.reason) = match back {
                    Found::Event => {
                        let now_s = u64::try_from(at_ms.div_euclid(1000)).unwrap_or(0);
                        let age = now_s.saturating_sub(e.created_s());
                        row.probe_age_s = Some(u32::try_from(age).unwrap_or(u32::MAX));
                        (CheckStatus::Ok, None)
                    }
                    // It expired while it was read.
                    _ if w.declared.expired(slot, &e, w.clock.now_ms()) => EXPIRED,
                    Found::Other => (CheckStatus::Fail, Some(CheckReason::Replaced)),
                    _ => absent(&e),
                };
            }
            row
        };
        self.past(w.relay.id, |p| p.take(&fact(&row)));
        Some(row)
    }

    /// The read of `e` on a connection of its own. It waits for a challenge of a relay that may serve the event only to
    /// its author: one that took it after AUTH or declares NIP-42. `None`: it has to wait.
    async fn read_back<R: Resolve + Sync>(
        &self,
        w: &Work<'_, R>,
        slot: ProbeSlot,
        e: &Taken,
        again: Again,
    ) -> Option<(i64, Result<ReadBack, Answer>)> {
        let turn = w.net.turn(&w.relay.url).await;
        let (at_ms, opened, _place) = w.open(turn).await?;
        let opened = match opened {
            Ok(opened) => opened,
            Err(why) => return Some((at_ms, Err(why))),
        };
        let ask = Ask {
            id: EventId(e.id),
            kind: KIND,
            author: w.signer.public_key(),
            d: d(slot),
            again,
            challenge: e.after_auth || w.declared.auth,
        };
        let back = opened
            .read_back(&ask, w.signer, &w.relay.url, &w.net.table)
            .await;
        w.net.requests(w.relay.id, at_ms, back.requests).await;
        match back.found {
            Found::Paused(_) => None,
            _ => Some((at_ms, Ok(back))),
        }
    }
}

impl<R: Resolve + Sync> Work<'_, R> {
    /// The start of one connection to the relay in `turn`, which the shared budget counts, the connection, and its place
    /// on Tor, to hold as long as it. `None`: it has to wait: the round ended, the host is paused, or the relay or the
    /// host has no connection left in the hour.
    async fn open(&self, turn: Turn) -> Option<Placed<'_>> {
        let place = self.net.tor_place(self.relay.network).await;
        let at_ms = self.clock.now_ms();
        if at_ms >= self.finished {
            return None;
        }
        let budget = self.net.budget(&self.relay, at_ms, 0, Share::Unit);
        budget.await.ok()?;
        let net = self.net;
        let opened = turn
            .open(publish::open(
                &self.relay.url,
                addr::Kind::Other,
                &net.guard,
                &net.resolver,
                &net.table,
            ))
            .await?;
        match opened {
            Err(Answer::Paused(_)) => None,
            opened => Some((at_ms, opened, place)),
        }
    }

    /// `event`: the one that the check is about; `None`: none was made.
    fn row(
        &self,
        kind: CheckKind,
        at_ms: i64,
        slot: ProbeSlot,
        event: Option<EventId>,
    ) -> CheckRow {
        let (host, relay) = (self.relay.host, self.relay.id.0);
        CheckRow {
            method: METHOD,
            probe_event: event.map(|e| e.0),
            probe_slot: Some(slot),
            ..CheckRow::new(kind, host, relay, at_ms, CheckStatus::Ok)
        }
    }

    /// `row` is of a check with no answer: nothing was asked, or the relay did not say what it has.
    async fn dependency(&self, row: &mut CheckRow, why: Answer) {
        (row.status, row.reason) = (CheckStatus::Skip, Some(CheckReason::Dependency));
        if let Answer::Refused(refusal, _) = why {
            // The relay is `up` or `flaky`: it answered in its last rounds.
            let after_success = matches!(refusal, Refusal::Http(_));
            self.refused(row.at_ms, refusal, after_success).await;
        }
    }

    /// The pause that `refusal` set in the table of the process is for both roles.
    async fn refused(&self, at_ms: i64, refusal: Refusal, after_success: bool) {
        if let Some(pause) = self.net.table.paused(&self.relay.url) {
            self.net
                .refusal(self.relay.id, at_ms, pause, refusal, after_success)
                .await;
        }
    }

    /// What the relay serves by `read`; `None` when the read failed: `row` says so.
    async fn answered(&self, row: &mut CheckRow, read: Result<ReadBack, Answer>) -> Option<Found> {
        let why = match read {
            Ok(back) => match back.found {
                Found::Failed(failure) => Answer::Failed(failure),
                Found::Refused(refusal, own) => Answer::Refused(refusal, own),
                Found::Paused(pause) => Answer::Paused(pause),
                found => {
                    row.ms = back.ms;
                    self.net.table.on_success(&self.relay.url);
                    return Some(found);
                }
            },
            Err(why) => why,
        };
        self.dependency(row, why).await;
        None
    }
}

/// The relays that a probe may write to.
fn probed(r: &CensusRelay) -> bool {
    r.state == RelayState::Active
        && matches!(r.health, Health::Up | Health::Flaky)
        && r.refused_since.is_none()
}

/// The result of an answer without the event: after a write that needed AUTH the relay may serve it on terms that the
/// probe cannot see.
fn absent(e: &Taken) -> (CheckStatus, Option<CheckReason>) {
    match e.after_auth {
        true => (CheckStatus::Skip, Some(CheckReason::NotApplicable)),
        false => (CheckStatus::Fail, Some(CheckReason::Missing)),
    }
}

/// The event of `slot`, created in the second that holds `at_ms`.
fn event(signer: &Signer, slot: ProbeSlot, at_ms: i64, expiration: bool) -> Event {
    let created_at = u64::try_from(at_ms.div_euclid(1000)).unwrap_or(0);
    let mut tags = vec![vec!["d".to_owned(), d(slot).to_owned()]];
    if expiration {
        let end = created_at + life_s(slot);
        tags.push(vec!["expiration".to_owned(), end.to_string()]);
    }
    let template = Template {
        created_at,
        kind: KIND,
        tags,
        content: CONTENT.to_owned(),
    };
    signer.sign(template, rand::random())
}

/// Puts the answers to an `EVENT` into its `write` row: the last one is the result, and `auth_challenge` says that it
/// came after AUTH, so the row holds the `auth-required` before it too. Returns the refusal that pauses the host.
fn written(row: &mut CheckRow, ack: Ack, min_pow: Option<u64>) -> Option<Refusal> {
    let authed = ack.after_auth.is_some();
    row.auth_challenge = authed;
    let fail = |reason| (CheckStatus::Fail, Some(reason));
    match ack.after_auth.unwrap_or(ack.first) {
        Answer::Ok { accepted, message } => {
            let prefix = Closed::parse(&message);
            if accepted || prefix == Closed::Duplicate {
                row.reason = authed.then_some(CheckReason::AfterAuth);
                return None;
            }
            (row.status, row.reason) = fail(prefix.reason());
            row.reason_text = monitor::clean(&message);
            let says = message.bytes().any(|b| b.is_ascii_digit());
            if let Some(bits) = min_pow.filter(|_| prefix == Closed::Pow && !says) {
                row.reason_text = monitor::clean(&format!("{message} (min_pow_difficulty {bits})"));
            }
            None
        }
        Answer::Failed(failure) => {
            (row.status, row.reason) = fail(failure.reason);
            None
        }
        Answer::Refused(refusal, _) => {
            (row.status, row.reason) = fail(CheckReason::RateLimited);
            row.reason_text = NOTICE_TEXT.to_owned();
            Some(refusal)
        }
        // The pause runs before the connection only (`publish::open`).
        Answer::Paused(_) => {
            (row.status, row.reason) = (CheckStatus::Skip, Some(CheckReason::Monitor));
            None
        }
    }
}

/// `row` as `Store::probe_rows` gives it once it is stored.
fn fact(row: &CheckRow) -> ProbeRow {
    ProbeRow {
        relay: RelayId(row.relay),
        kind: row.kind,
        at_ms: row.at_ms,
        status: row.status,
        reason: row.reason,
        authed: row.auth_challenge,
        event: row.probe_event,
        slot: row.probe_slot,
    }
}
