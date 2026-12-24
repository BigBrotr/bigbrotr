//! Hot and cold months (docs/spec/flow.md#epoch). Each month that an epoch touches adds a part per table, so the rows
//! of a month outside the hot set wait here, one buffer per month, until 8,192 rows or 300 s, and then go out at most
//! 4 parts per epoch, the buffer that waited longest first. While a relay has cold rows, its live cursor holds
//! `pinned`, the receive time of its oldest unwritten one; the final row of a session, with its change of the live
//! `pos`, waits for the cold rows of its relay received before it ended, and a cursor move that deletes `wanted` rows
//! for the cold rows of its relay sent before it (docs/spec/flow.md#cold-wait). A held row goes out only after every
//! row of its relay held before it that moves one of its cursors (docs/spec/flow.md#move-order).
//!
//! A sighting whose body is in the other lane and not acknowledged waits here too, by the same rules, whatever its
//! month (docs/spec/flow.md#lanes).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::permit::Permit;
use bigbrotr_core::session::Status;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, RelayId, SessionId};
use prometheus_client::metrics::gauge::Gauge;
use tokio::sync::watch;

use super::{
    Bodies, Change, CursorMove, Epoch, Lane, Retention, SIGHTING_BYTES, SampleRow, SessionRow,
    SightingRow, Stream, Transition, Writer,
};
use crate::calendar::{Month, partition};
use crate::dedupe::{KnownId, Seen};

/// A cold month goes out at this many rows in its larger table.
const COLD_ROWS: usize = 8_192;
/// Or when its first row has waited this long.
const COLD_AGE_MS: i64 = 300_000;
/// The cold parts of one epoch.
const COLD_PARTS: usize = 4;
/// The hot months of history windows, besides the current and the previous month.
const HISTORY_HOT: usize = 4;

/// The months whose rows go out in every epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hot {
    /// Every month: a producer with no history windows, as collect before its scheduler gives months.
    Every,
    /// The current and the previous month of the chain's clock, and the newest 4 of these months of history windows
    /// (`partition` numbers), which the scheduler gives (docs/spec/collect.md#scheduler).
    History(BTreeSet<u32>),
}

impl Hot {
    fn holds(&self, month: u32, now_ms: i64) -> bool {
        let Hot::History(history) = self else {
            return true;
        };
        let current = partition(u64::try_from(now_ms.div_euclid(1_000)).unwrap_or(0));
        let previous = previous(current);
        month == current
            || month == previous
            || history
                .iter()
                .rev()
                .filter(|&&m| m != current && m != previous)
                .take(HISTORY_HOT)
                .any(|&m| m == month)
    }
}

/// The partition of the month before the month of `month`. An overflow partition is its own previous month: the clock
/// of a running chain is in neither.
fn previous(month: u32) -> u32 {
    match month {
        0 | 1 => month,
        202_001 => 0,
        m => Month::of_value(m).previous().value(),
    }
}

/// The cold bytes that the writer publishes at each change (docs/spec/flow.md#cold-quota), and the `pinned` time of
/// each relay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColdBytes {
    /// The bytes on the total quota: of the cold rows that moved their bytes from their permits to it. A row that
    /// would take it past the quota, or that comes while it holds, keeps its permit instead and is not counted here,
    /// so it never passes the quota (docs/spec/flow.md#cold-quota, item 3).
    pub total: u64,
    /// The relays with cold rows, and the bytes of the cold rows of each: also those that keep their permits.
    pub relays: HashMap<RelayId, u64>,
    /// The total reached its quota, or a row did not fit in it, and it is not yet below 3/4 of it: no new history
    /// permit, the cold buffers go out without their wait, and a new cold row keeps its permit.
    pub hold: bool,
    /// Per relay with one, the receive time of its oldest cold row not yet acknowledged, Unix ms. It changes only with
    /// an acknowledgement. In the live lane it is the `pinned` time of its live cursor (docs/spec/data.md#postgresql),
    /// never one that a crash before the commit would lose; at the open of the writer, the times that a run which
    /// stopped without writing its cold rows left (docs/spec/collect.md#start-stop-crash). Collect copies that one into
    /// `relay_status.pinned` (docs/spec/flow.md#status). No live cursor covers the rows of the bulk lane.
    pub pinned: HashMap<RelayId, i64>,
}

/// The cold buffers of a chain, its held rows and the `pinned` times it has written.
pub struct Cold {
    lane: Lane,
    hot: Hot,
    buffers: BTreeMap<u32, Buffer>,
    /// The sightings whose body the other lane has not acknowledged.
    waiting: Vec<Waiting>,
    bodies: Bodies,
    /// The bytes of each relay over all buffers.
    relays: HashMap<RelayId, u64>,
    total: u64,
    quota: u64,
    hold: bool,
    /// Per relay, the final rows and the `wanted` deletes that wait for its cold rows and the rows sent after one of
    /// them that move the same cursor, in the order they came.
    held: HashMap<RelayId, VecDeque<Held>>,
    /// What came for each session whose final row has not come yet: it goes out with that row
    /// (docs/spec/flow.md#cold-wait).
    beside: HashMap<SessionId, Beside>,
    /// The cold rows sent so far: the number of the next one.
    sent: u64,
    /// The `pinned` time of each relay as the epochs sealed so far leave it: the value of the cursor rows once the
    /// epoch in flight is acknowledged.
    pinned: HashMap<RelayId, i64>,
    published: watch::Sender<ColdBytes>,
    /// Both lanes count on it: each adds its own changes.
    gauge: Gauge,
    /// The bytes of this lane that `gauge` has.
    shown: i64,
    /// The provenance of the writer: its buffers follow it as its epochs do.
    provenance: Provenance,
}

/// The rows of one cold month.
struct Buffer {
    /// An epoch of no number: its rows merge by key as in any epoch, and it keeps the permits of the rows that came
    /// while the total held.
    rows: Epoch,
    /// The bytes of its rows that count on the total quota.
    counted: u64,
    /// The time its first row came.
    since_ms: i64,
    /// Per relay: its rows here.
    relays: HashMap<RelayId, Share>,
}

/// The rows of one relay in one cold buffer.
struct Share {
    bytes: u64,
    /// The receive time of its oldest row.
    oldest_ms: i64,
    /// The number of its first row (`Cold::sent`).
    first: u64,
}

/// A sighting that waits for the acknowledgement of its body in the other lane. It counts as a cold row of its relay.
struct Waiting {
    row: SightingRow,
    /// The permit of its copy; none for a `neg` sighting.
    permit: Option<Permit>,
    /// Its number (`Cold::sent`).
    sent: u64,
}

/// The rows of a session that are written only with its final row.
#[derive(Default)]
struct Beside {
    samples: Vec<SampleRow>,
    /// Written only when the final row is `ok`, as `retention`.
    transitions: Vec<Transition>,
    retention: Option<Retention>,
}

enum Held {
    /// A final row, the change of its relay's live `pos` that rides with it, and the rows beside it.
    Final(SessionRow, Change, Box<Beside>),
    /// A cursor move, and the number of cold rows sent before it that it waits for: 0 for a move without `wanted`
    /// deletes, which waits only for the held rows before it.
    Move(CursorMove, u64),
}

impl Held {
    /// The cursors of its relay whose moves keep their order through it: a held row holds each later row of its relay
    /// that moves one of them.
    fn streams(&self) -> Vec<Stream> {
        match self {
            Held::Final(s, pos, _) => s.streams(*pos).collect(),
            Held::Move(c, _) => vec![c.stream],
        }
    }
}

/// A final row, the change of its relay's live `pos` and the rows beside it into one epoch: the change commits in the
/// transaction that acknowledges the row (docs/spec/collect.md#live), and the samples are written with it
/// (docs/spec/data.md#samples). A sample of another relay than its session's is a fault of collect: it is logged and
/// not written. The transitions and the retention row of a session that did not end `ok` are dropped: what the session
/// found missing is no proof (docs/spec/data.md#transitions).
fn push_final(open: &mut Epoch, s: SessionRow, pos: Change, beside: Beside) {
    if pos != Change::Keep {
        open.push_cursor(live(s.relay, pos, Change::Keep));
    }
    let ok = s.status == Status::Ok;
    open.push_session(s);
    for sample in beside.samples {
        if let Err(e) = open.push_sample(sample) {
            tracing::error!(error = %e, "a sample of collect refused");
        }
    }
    if ok {
        for t in beside.transitions {
            open.push_transition(t);
        }
        if let Some(r) = beside.retention {
            open.push_retention(r);
        }
    }
}

/// `bytes` less of the cold rows of `relay`.
fn less(relays: &mut HashMap<RelayId, u64>, relay: RelayId, bytes: u64) {
    if let Some(left) = relays.get_mut(&relay) {
        *left -= bytes;
        if *left == 0 {
            relays.remove(&relay);
        }
    }
}

/// A move of the live cursor of `relay`.
fn live(relay: RelayId, pos: Change, pinned: Change) -> CursorMove {
    CursorMove {
        relay,
        stream: Stream::Live,
        pos,
        pinned,
        wanted: Vec::new(),
    }
}

impl Cold {
    /// The cold state of a chain of `w`, with the quota of its inputs. Each relay with a `pinned` time when `w`
    /// opened gets it cleared by the first epoch, unless a cold row of this run sets it again.
    pub fn of(w: &Writer) -> Cold {
        Cold {
            lane: w.lane,
            hot: w.inputs.hot.borrow().clone(),
            buffers: BTreeMap::new(),
            waiting: Vec::new(),
            bodies: w.bodies.clone(),
            relays: HashMap::new(),
            total: 0,
            quota: w.inputs.cold_quota,
            hold: false,
            held: HashMap::new(),
            beside: HashMap::new(),
            sent: 0,
            pinned: w.pinned.iter().copied().collect(),
            published: w.cold.clone(),
            gauge: w.metrics().cold_bytes.clone(),
            shown: 0,
            provenance: w.provenance,
        }
    }

    /// The hot months from now on.
    pub fn set_hot(&mut self, hot: Hot) {
        self.hot = hot;
    }

    /// A copy and the permit of its bytes: into `open`, after the buffer of its month, when its month is hot at
    /// `now_ms`, and the permit with it; else into that buffer, where the bytes of its rows move from the permit to
    /// the total quota, or the permit stays with them (`add`).
    pub fn copy(&mut self, open: &mut Epoch, a: Admitted, seen: Seen, permit: Permit, now_ms: i64) {
        self.body(open, a, (seen, None), permit, now_ms);
    }

    /// A body that makes the stored row of its id richer, routed as a copy; `ins` is the insert day of that row
    /// (`Epoch::push_stored`).
    pub fn raised(&mut self, open: &mut Epoch, a: Admitted, ins: u16, permit: Permit, now_ms: i64) {
        self.body(open, a, (Seen::New, Some(ins)), permit, now_ms);
    }

    fn body(
        &mut self,
        open: &mut Epoch,
        a: Admitted,
        (seen, stored): (Seen, Option<u16>),
        permit: Permit,
        now_ms: i64,
    ) {
        if matches!(seen, Seen::Known { .. })
            && let Some(row) = open.sighting_of(&a)
            && self.bodies.elsewhere(self.lane, &row.id)
        {
            self.wait(row, Some(permit));
            return;
        }
        let month = partition(a.event().created_at);
        if self.goes_open(open, month, now_ms) {
            let bytes = open.push_copy(&a, seen, stored);
            open.keep(permit, bytes);
            return;
        }
        let (relay, recv) = (a.relay(), a.recv_ms());
        let rows = &mut self.buffer(month, now_ms).rows;
        let bytes = rows.push_copy(&a, seen, stored);
        self.add(month, relay, bytes, recv, Some(permit));
    }

    /// A `neg` sighting, routed as a copy.
    pub fn announced(
        &mut self,
        open: &mut Epoch,
        id: KnownId,
        relay: RelayId,
        access: Access,
        recv_ms: i64,
        now_ms: i64,
    ) {
        let row = open.announced(id, relay, access, recv_ms);
        if self.bodies.elsewhere(self.lane, &row.id) {
            self.wait(row, None);
            return;
        }
        let month = partition(row.created_at);
        if self.goes_open(open, month, now_ms) {
            open.sighting(row);
            return;
        }
        self.buffer(month, now_ms).rows.sighting(row);
        self.add(month, relay, SIGHTING_BYTES, recv_ms, None);
    }

    /// `row` waits for its body.
    fn wait(&mut self, row: SightingRow, permit: Option<Permit>) {
        let relay = RelayId(row.relay);
        let permit = permit.map(|mut p| {
            p.shrink_to(SIGHTING_BYTES);
            p
        });
        let of_relay = self.relays.entry(relay).or_default();
        *of_relay += SIGHTING_BYTES;
        let of_relay = *of_relay;
        self.published.send_modify(|c| {
            c.relays.insert(relay, of_relay);
        });
        self.waiting.push(Waiting {
            row,
            permit,
            sent: self.sent,
        });
        self.sent += 1;
    }

    /// Moves into `open` the waiting sightings whose body the other lane has acknowledged. No second wait for a cold
    /// month: they are few.
    fn release(&mut self, open: &mut Epoch) {
        let (bodies, lane) = (self.bodies.clone(), self.lane);
        let ready = self
            .waiting
            .extract_if(.., |w| !bodies.elsewhere(lane, &w.row.id));
        for w in ready {
            less(&mut self.relays, RelayId(w.row.relay), SIGHTING_BYTES);
            open.sighting(w.row);
            if let Some(permit) = w.permit {
                open.keep(permit, SIGHTING_BYTES);
            }
        }
    }

    /// The other lane has a body that a row left here waits for, and no other row can go out: the buffers are empty, and
    /// every sighting waits.
    pub(crate) fn only_waits(&self) -> bool {
        let waits = |w: &Waiting| self.bodies.elsewhere(self.lane, &w.row.id);
        let deletes = || {
            self.held
                .values()
                .flatten()
                .any(|h| matches!(h, Held::Move(c, _) if self.body_elsewhere(c)))
        };
        self.buffers.is_empty()
            && self.waiting.iter().all(waits)
            && (!self.waiting.is_empty() || deletes())
    }

    /// The other lane has not acknowledged the body of a `wanted` row that `c` deletes.
    fn body_elsewhere(&self, c: &CursorMove) -> bool {
        self.bodies
            .any_elsewhere(self.lane, c.wanted.iter().map(|id| &id.0))
    }

    /// A session row, and the change of its relay's live `pos` that goes into the same epoch. A final row waits while
    /// its relay has a cold row received at or before its `ended`: a final row is coverage evidence, so it never goes
    /// out before the rows it covers. It also waits, whatever its `ended`, while an earlier held row of its relay moves
    /// one of its cursors: a clear of the live `pos` that passed a later set would lose the start of a gap
    /// (docs/spec/flow.md#move-order). A held row of the relay's other cursor does not hold it.
    pub fn session(&mut self, open: &mut Epoch, s: SessionRow, pos: Change) {
        let beside = match s.status {
            Status::Open => Beside::default(),
            _ => self.beside.remove(&s.id).unwrap_or_default(),
        };
        let wait = s.status != Status::Open
            && (s.streams(pos).any(|m| self.holds(s.relay, m))
                || self.oldest(s.relay).is_some_and(|p| p <= s.ended_ms));
        if wait {
            self.held
                .entry(s.relay)
                .or_default()
                .push_back(Held::Final(s, pos, Box::new(beside)));
        } else {
            push_final(open, s, pos, beside);
        }
    }

    /// A sample of a session, before its final row: it waits for that row and goes out with it. The samples of a
    /// session that never gets a final row (a crash, a stop) are never written (docs/spec/data.md#samples).
    pub fn sample(&mut self, s: SampleRow) {
        self.beside.entry(s.session).or_default().samples.push(s);
    }

    /// A `gone` or a `back` of a session, before its final row: it goes out with that row, and only when the row is
    /// `ok` (docs/spec/data.md#transitions).
    pub fn transition(&mut self, t: Transition) {
        self.beside
            .entry(t.session)
            .or_default()
            .transitions
            .push(t);
    }

    /// The horizon of a session, under the rule of `transition`.
    pub fn retention(&mut self, r: Retention) {
        self.beside.entry(r.session).or_default().retention = Some(r);
    }

    /// A cursor move: it waits behind the held rows of its relay that move its cursor, so it never lands before the
    /// final row that it follows (docs/spec/flow.md#move-order). A move that deletes `wanted` rows also waits for every
    /// cold row of its relay sent before it, and for each body of its ids that the other lane has not acknowledged: the
    /// `neg` sighting that replaces a `wanted` row may be one, or the row is the only trace of the body, so a crash in
    /// between would lose the announcement (docs/spec/collect.md#nip77).
    pub fn cursor(&mut self, open: &mut Epoch, c: CursorMove) {
        // Every cold row in a buffer now was sent before the move.
        let deletes = !c.wanted.is_empty();
        let before = if deletes { self.sent } else { 0 };
        if self.holds(c.relay, c.stream)
            || (deletes && (self.relays.contains_key(&c.relay) || self.body_elsewhere(&c)))
        {
            self.held
                .entry(c.relay)
                .or_default()
                .push_back(Held::Move(c, before));
        } else {
            open.push_cursor(c);
        }
    }

    /// Fills `open`, the epoch about to be sealed at `now_ms`: the waiting sightings whose body is stored now; every
    /// buffer of a month that is hot now; then at most
    /// 4 cold buffers, the longest waiting first, among those at 8,192 rows or 300 s old, or all of them while the
    /// total holds or when `drain` (a stop writes every cold row); then the held rows that may go, and the `pinned`
    /// moves of what stays.
    pub fn fill(&mut self, open: &mut Epoch, now_ms: i64, drain: bool) {
        self.release(open);
        let now_hot: Vec<u32> = self
            .buffers
            .keys()
            .copied()
            .filter(|&m| self.hot.holds(m, now_ms))
            .collect();
        for month in now_hot {
            self.take(open, month);
        }
        let mut due: Vec<(i64, u32)> = self
            .buffers
            .iter()
            .filter(|(_, b)| {
                drain
                    || self.hold
                    || b.rows.part_rows() >= COLD_ROWS
                    || now_ms - b.since_ms >= COLD_AGE_MS
            })
            .map(|(&m, b)| (b.since_ms, m))
            .collect();
        due.sort_unstable();
        for (_, month) in due.into_iter().take(COLD_PARTS) {
            self.take(open, month);
        }
        if self.total < self.quota / 4 * 3 {
            self.hold = false;
        }
        self.publish_all();

        // The receive time of the oldest cold row of each relay, and the number of its first.
        let pinned = self.least(|s| s.oldest_ms, |w| w.row.first_seen);
        let first = self.least(|s| s.first, |w| w.sent);
        let (bodies, lane) = (&self.bodies, self.lane);
        self.held.retain(|relay, queue| {
            // The cursors of the rows that stay: a later row that moves one of them stays too.
            let mut waiting: Vec<Stream> = Vec::new();
            for next in std::mem::take(queue) {
                let streams = next.streams();
                let wait = streams.iter().any(|m| waiting.contains(m))
                    || match &next {
                        Held::Final(s, ..) => pinned.get(relay).is_some_and(|&p| p <= s.ended_ms),
                        Held::Move(c, before) => {
                            first.get(relay).is_some_and(|n| n < before)
                                || bodies.any_elsewhere(lane, c.wanted.iter().map(|id| &id.0))
                        }
                    };
                if wait {
                    waiting.extend(streams);
                    queue.push_back(next);
                    continue;
                }
                match next {
                    Held::Final(s, pos, beside) => push_final(open, s, pos, *beside),
                    Held::Move(c, _) => open.push_cursor(c),
                }
            }
            !queue.is_empty()
        });
        // A crash loses the cold rows of history with the final rows that wait for them, so their windows are asked
        // again: only the live rows need the time from which a live cursor holds.
        if self.lane == Lane::Live {
            for (&relay, &p) in &pinned {
                if self.pinned.get(&relay) != Some(&p) {
                    open.push_cursor(live(relay, Change::Keep, Change::Set(p)));
                }
            }
            for &relay in self.pinned.keys() {
                if !pinned.contains_key(&relay) {
                    open.push_cursor(live(relay, Change::Keep, Change::Clear));
                }
            }
        }
        self.pinned = pinned;
    }

    /// The epoch sealed last is acknowledged: its `pinned` moves are in the cursor rows, so they are published. One
    /// epoch is in flight at a time, so the `pinned` times of the last `fill` are those of that epoch.
    pub fn acknowledged(&self) {
        self.published.send_if_modified(|c| {
            let changed = c.pinned != self.pinned;
            if changed {
                c.pinned.clone_from(&self.pinned);
            }
            changed
        });
    }

    /// Whether a held row of `relay` moves its cursor `stream`.
    fn holds(&self, relay: RelayId, stream: Stream) -> bool {
        self.held
            .get(&relay)
            .is_some_and(|q| q.iter().any(|h| h.streams().contains(&stream)))
    }

    /// No cold row, no waiting sighting and no held row.
    pub fn is_empty(&self) -> bool {
        self.buffers.is_empty() && self.waiting.is_empty() && self.held.is_empty()
    }

    /// Whether a row of `month` goes into `open` at `now_ms`: the month is hot. Its buffer goes first, so the row
    /// never goes out before an older row of its month, such as the body of a sighting. The hot set at the seal
    /// cannot decide this: the scheduler or the clock can turn a month hot and cold again inside one epoch.
    fn goes_open(&mut self, open: &mut Epoch, month: u32, now_ms: i64) -> bool {
        if !self.hot.holds(month, now_ms) {
            return false;
        }
        if self.buffers.contains_key(&month) {
            self.take(open, month);
            self.publish_all();
        }
        true
    }

    fn buffer(&mut self, month: u32, now_ms: i64) -> &mut Buffer {
        self.buffers.entry(month).or_insert_with(|| Buffer {
            rows: Epoch::new(0, self.provenance),
            counted: 0,
            since_ms: now_ms,
            relays: HashMap::new(),
        })
    }

    /// Counts `bytes` of `relay` received at `recv_ms` in the buffer of `month`; a copy of a `skip` kind holds none.
    /// The bytes move from `permit` to the total quota while the total does not hold and they fit in it; else the row
    /// keeps its permit until it is written, and the total holds (docs/spec/flow.md#cold-quota, item 3). A `neg`
    /// sighting of a fetched body has no permit (`None`): one that does not fit waits outside the total too.
    fn add(
        &mut self,
        month: u32,
        relay: RelayId,
        bytes: u64,
        recv_ms: i64,
        permit: Option<Permit>,
    ) {
        let Some(buffer) = self.buffers.get_mut(&month) else {
            return;
        };
        if bytes == 0 {
            if buffer.relays.is_empty() {
                self.buffers.remove(&month);
            }
            return;
        }
        let share = buffer.relays.entry(relay).or_insert(Share {
            bytes: 0,
            oldest_ms: recv_ms,
            first: self.sent,
        });
        share.bytes += bytes;
        share.oldest_ms = share.oldest_ms.min(recv_ms);
        self.sent += 1;
        *self.relays.entry(relay).or_default() += bytes;
        let fits = !self.hold && self.total.saturating_add(bytes) <= self.quota;
        if fits {
            buffer.counted += bytes;
            self.total += bytes;
        } else if let Some(permit) = permit {
            buffer.rows.keep(permit, bytes);
        }
        if !fits || self.total >= self.quota {
            self.hold = true;
        }
        let (total, hold, of_relay) = (self.total, self.hold, self.relays[&relay]);
        self.published.send_modify(|c| {
            c.total = total;
            c.hold = hold;
            c.relays.insert(relay, of_relay);
        });
        self.show();
    }

    /// The change of `total` since the last call, on the gauge.
    fn show(&mut self) {
        let total = i64::try_from(self.total).unwrap_or(i64::MAX);
        self.gauge.inc_by(total - self.shown);
        self.shown = total;
    }

    /// Moves the buffer of `month` into `open`.
    fn take(&mut self, open: &mut Epoch, month: u32) {
        let Some(buffer) = self.buffers.remove(&month) else {
            return;
        };
        self.total -= buffer.counted;
        for (relay, share) in buffer.relays {
            less(&mut self.relays, relay, share.bytes);
        }
        open.absorb(buffer.rows);
    }

    /// Publishes the cold bytes; the `pinned` times wait for their acknowledgement (`acknowledged`).
    fn publish_all(&mut self) {
        self.published.send_if_modified(|c| {
            let changed = c.total != self.total || c.hold != self.hold || c.relays != self.relays;
            if changed {
                c.total = self.total;
                c.hold = self.hold;
                c.relays.clone_from(&self.relays);
            }
            changed
        });
        self.show();
    }

    /// The receive time of the oldest cold row of `relay`.
    fn oldest(&self, relay: RelayId) -> Option<i64> {
        let cold = self
            .buffers
            .values()
            .filter_map(|b| b.relays.get(&relay).map(|s| s.oldest_ms));
        let waiting = self.waiting.iter().filter(|w| w.row.relay == relay.0);
        cold.chain(waiting.map(|w| w.row.first_seen)).min()
    }

    /// The least `of` its shares over all buffers and `of_waiting` of its waiting sightings, for each relay that has a
    /// cold row.
    fn least<T: Ord + Copy>(
        &self,
        of: impl Fn(&Share) -> T,
        of_waiting: impl Fn(&Waiting) -> T,
    ) -> HashMap<RelayId, T> {
        let cold = self
            .buffers
            .values()
            .flat_map(|b| b.relays.iter().map(|(&relay, s)| (relay, of(s))));
        let waiting = self.waiting.iter();
        let waiting = waiting.map(|w| (RelayId(w.row.relay), of_waiting(w)));
        let mut out: HashMap<RelayId, T> = HashMap::new();
        for (relay, v) in cold.chain(waiting) {
            out.entry(relay)
                .and_modify(|n| *n = (*n).min(v))
                .or_insert(v);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{Hot, previous};
    use crate::testkit::TempDb;

    // Property: `previous` gives the partition of the month before, across a year and from the first month after
    // the lower overflow partition. Source of truth: ClickHouse, the PARTITION BY expression of the events DDL
    // applied to the first second of each month minus one second.
    #[tokio::test]
    async fn previous_month_equals_the_ddl() {
        let db = TempDb::new().await;
        let firsts: Vec<u64> = (0..300u64).map(|i| 1_577_836_800 + i * 2_629_746).collect();
        let pairs: Vec<(u32, u32)> = db
            .clickhouse()
            .query(
                "SELECT arrayMap(c -> (toUInt32(toYYYYMM(toDateTime(c))), \
                 toUInt32(multiIf(c - 86400 * toDayOfMonth(toDateTime(c)) < 1577836800, 0, \
                 toYYYYMM(toDateTime(c - 86400 * toDayOfMonth(toDateTime(c))))))), ?)",
            )
            .bind(&firsts)
            .fetch_one()
            .await
            .unwrap();
        for (month, before) in pairs.into_iter().filter(|&(m, _)| m < 204_000) {
            assert_eq!(previous(month), before, "{month}");
        }
    }

    // Property: at a clock in December 2026 the hot months are 2026-12, 2026-11 and the newest four history months
    // that are neither, or all of them when at most four are given; `Every` holds every month. Source of truth:
    // docs/spec/flow.md#epoch, "Hot and cold months".
    #[test]
    fn hot_months_case_table() {
        // 2026-12-10 00:00:00 UTC.
        let now = 1_796_860_800_000;
        let hot = |given: &[u32]| -> Vec<u32> {
            let history = Hot::History(given.iter().copied().collect());
            [
                0, 1, 202_001, 202_305, 202_401, 202_502, 202_509, 202_607, 202_610, 202_611,
                202_612, 202_701,
            ]
            .into_iter()
            .filter(|&m| history.holds(m, now))
            .collect()
        };
        // Six that are neither, with the previous and the current month, which take no place of the four.
        assert_eq!(
            hot(&[
                202_001, 202_612, 202_305, 202_611, 202_401, 202_607, 202_502, 202_509
            ]),
            [202_401, 202_502, 202_509, 202_607, 202_611, 202_612]
        );
        assert_eq!(
            hot(&[0, 202_001, 202_305, 202_401]),
            [0, 202_001, 202_305, 202_401, 202_611, 202_612]
        );
        assert!(Hot::History(BTreeSet::new()).holds(202_611, now));
        assert!(!Hot::History(BTreeSet::new()).holds(202_610, now));
        assert!([0, 1, 202_001].iter().all(|&m| Hot::Every.holds(m, now)));
    }
}
