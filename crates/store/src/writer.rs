//! The writer: the only code that inserts into `events` and `sightings` (docs/spec/code.md#interfaces). An epoch
//! holds the rows of one epoch length of its lane; `Writer::commit` writes it through both engines in the fixed order
//! of docs/spec/flow.md#epoch, and acknowledges it only after the PostgreSQL transaction
//! (docs/spec/data.md#write-chain). The rows of cold months wait in `Cold` (docs/spec/flow.md#epoch, "Hot and cold
//! months"). The census writes its own epochs through the same writer (`CensusEpoch`, `Writer::commit_census`). Collect
//! has two writers, one for each lane (`Lane`, docs/spec/flow.md#lanes).

mod census;
mod chain_id;
mod cold;
pub(crate) mod doubt;
mod import;
mod lane;
mod level;
mod live;
mod samples;
mod stopped;
mod transitions;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{Network, Provenance};
use bigbrotr_core::permit::Permit;
use bigbrotr_core::session::Status;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{
    Access, Event, EventId, Kind, Level, Method, PubKey, RelayId, SessionId, unix_ms,
};
use serde::de::IntoDeserializer;
use serde::{Deserialize, Serialize, Serializer};
use tokio::sync::{Mutex, watch};
use tracing::Instrument;

pub(crate) use census::{COLLECT_METHOD, StateLogRecord, reason};
pub use census::{
    CensusAck, CensusEpoch, CertRow, CheckKind, CheckRow, Checked, DocRow, Families, Family,
    HostCopy, IpInfoRow, Refused, RelayCopy, Round, RoundRow, StateLogRow, Tcp, Verify,
};
use census::{CheckRecord, HostRecord};
pub(crate) use chain_id::{ChainIds, Form, ImportIds};
pub use cold::{Cold, ColdBytes, Hot};
pub use import::{Block, BlockAck, Checkpoint, ImportSighting, ImportWriter, Turn};
pub(crate) use lane::Bodies;
pub use lane::{Lane, Lanes};
pub(crate) use level::{Lowering, REQUESTS, Rewrite};
#[cfg(feature = "testkit")]
pub(crate) use level::{lower, lower_to};
pub(crate) use live::journals as live_journals;
pub use live::whole_journal;
use live::{Kept, Unsynced};
use samples::SampleRecord;
pub use samples::{Claim, SampleOutcome, SampleRow};
pub(crate) use stopped::{Leaving, Runs};
pub use transitions::{Retention, Transition};
use transitions::{RetentionRecord, TransitionRecord};

use self::doubt::DOUBT;
use crate::calendar::{day, partition};
use crate::chain::Inputs;
use crate::client::Client;
use crate::coverage::{self, Closed};
use crate::dedupe::fallback::{self, Key, Stored};
use crate::dedupe::{KnownId, Seen};
use crate::disk_sync::{DiskSync, Ended, Since};
use crate::governor::ChainTimes;
use crate::metrics::{LaneLabel, StepLabel, StoreMetrics, TableLabel};
use crate::pg::rows::epoch_journal::{self, Entry, Held, Journal, Sample};
use crate::pg::rows::marked_day::{self, LOCATORS, Locator};
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::pg::rows::{live_journal, repeats, seen};
use crate::{Error, ch_error, count, pg, pg_error};

/// The bytes of `events` rows and the rows of one buffer at which the epochs of the two lanes are full together
/// (docs/spec/flow.md#epoch): `Lane::full_at` gives each its part.
const EPOCH_BYTES: u64 = 128_000_000;
const EPOCH_ROWS: u64 = 1_000_000;
/// The time limit of the PostgreSQL transaction of an epoch follows its measured time (docs/spec/flow.md#commit-limit):
/// `COMMIT_FACTOR` × the p99 of the last `COMMIT_WINDOW` attempts, between `COMMIT_FLOOR` and `COMMIT_CEILING`. A
/// transaction that does not answer in it does not confirm its epoch, and the epoch is sent again (at least once).
const COMMIT_WINDOW: usize = 100;
const COMMIT_FACTOR: u32 = 3;
const COMMIT_FLOOR: Duration = Duration::from_secs(5);
const COMMIT_CEILING: Duration = Duration::from_secs(60);
/// A locator insert that does not answer in this time is skipped, and its insert day marked (docs/spec/flow.md#epoch,
/// step 3).
const LOCATOR_DEADLINE: Duration = Duration::from_secs(2);
/// A locator insert is skipped while its table has more parts than this in one partition.
const LOCATOR_PARTS: u64 = 300;
/// The bytes of a sighting row in RAM, as its permit counts them (docs/spec/flow.md#permits, "about 48 B for a known
/// copy").
const SIGHTING_BYTES: u64 = 48;
/// The sessions per read of `final_rows`. The pairs go in the query text, which the engine takes up to 262,144 bytes
/// (`max_query_size`); a pair takes at most 34 bytes, so 4,096 take at most 139,264.
const FINALS_READ: usize = 4_096;

/// The rows of one epoch. Only the `push` methods add rows; only store makes an epoch (`chain::run`, the test kit),
/// because its number, its seal time and its W decide the `batch` row and the `ins` of every row.
#[derive(Debug, Serialize, Deserialize)]
pub struct Epoch {
    /// The number taken in `open_epoch` at the seal (`Writer::take_number`), 0 before it: an open epoch and a cold
    /// buffer have none (docs/spec/flow.md#epoch-number).
    #[serde(skip)]
    number: u64,
    /// W, the `w` of its `batch` row: the receive time up to which the producer had sent every live row when the
    /// epoch was sealed (docs/spec/collect.md, terms).
    w_ms: i64,
    /// The seal time: the `since` of an insert day that the epoch marks.
    sealed_ms: i64,
    ins: u16,
    /// One body row per id, at the richest level that a copy of the epoch brought.
    bodies: Vec<Body>,
    /// The index in `bodies` of each id.
    #[serde(skip)]
    body_at: HashMap<[u8; 32], usize>,
    #[serde(skip)]
    body_bytes: usize,
    /// One row per sighting key of this installation; a later copy of the same key keeps the earliest time.
    #[serde(with = "live::sightings")]
    sightings: HashMap<([u8; 32], u32, i8), SightingRow>,
    /// The `checks` rows of collect's own connections (docs/spec/collect.md#backoff).
    checks: Vec<CheckRecord>,
    /// The `samples` rows, each beside the final row of its session.
    samples: Vec<SampleRecord>,
    /// The `transitions` rows, each beside the `ok` final row of its session (`unproved`).
    transitions: Vec<TransitionRecord>,
    /// The `retention` rows of the sessions that found a horizon, each beside the `ok` final row of its session.
    retention: Vec<RetentionRecord>,
    /// The relay and the status of each session whose final row is in the epoch: the sessions that may have samples,
    /// and those with status `ok` transitions and a retention row.
    finals: HashMap<u64, (u32, Status)>,
    sessions: Vec<SessionRecord>,
    /// The moves of the cursor of each relay in this epoch, merged.
    #[serde(with = "live::cursors")]
    cursors: BTreeMap<RelayId, Move>,
    /// The permits of the copies whose rows it holds (`keep`). They give their bytes back when the epoch is dropped:
    /// the chain drops it once its commit is acknowledged (docs/spec/flow.md#permits, item 2).
    #[serde(skip)]
    permits: Vec<Permit>,
    /// `Off`: no sighting row, `neg` or other; a copy that brings no new body row is only counted in `copies`
    /// (docs/spec/collect.md#levels).
    provenance: Provenance,
    /// The copies counted and not written: with provenance `off`, every copy after the first of its id.
    copies: u64,
}

/// A body row, and the stored `ins` of its id when the body store already holds it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Body {
    row: EventRow,
    stored: Option<u16>,
    /// A copy of it came `Seen::Unsure`: no read decided whether `events` holds its key, so the chain reads that key
    /// before the `events` step (`Writer::unsure_found`).
    unsure: bool,
}

/// What `events` held of the ids of the `Unsure` bodies of an epoch, by id, before its first `events` insert.
type Found = HashMap<[u8; 32], Stored>;

impl Body {
    /// Whether the store holds it already, at its level or a richer one: a copy that came `Unsure` of an event that is
    /// no new one.
    fn repeats(&self, found: &Found) -> bool {
        let stored = found.get(&self.row.id);
        stored.is_some_and(|s| s.raised_by_value(self.row.level).is_none())
    }

    /// Whether it replaces a poorer row of a stored id.
    fn raises(&self, found: &Found) -> bool {
        found.get(&self.row.id).map_or(self.stored.is_some(), |s| {
            s.raised_by_value(self.row.level).is_some()
        })
    }
}

/// The merged moves of one cursor: the last `pos` and the last `pinned` change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Move {
    pub(crate) pos: Change,
    pub(crate) pinned: Change,
}

impl Epoch {
    /// An open epoch of a writer with `provenance`; `seal` sets its seal time.
    pub(crate) fn new(number: u64, provenance: Provenance) -> Epoch {
        Epoch {
            number,
            w_ms: 0,
            sealed_ms: 0,
            ins: 0,
            bodies: Vec::new(),
            body_at: HashMap::new(),
            body_bytes: 0,
            sightings: HashMap::new(),
            checks: Vec::new(),
            samples: Vec::new(),
            transitions: Vec::new(),
            retention: Vec::new(),
            finals: HashMap::new(),
            sessions: Vec::new(),
            cursors: BTreeMap::new(),
            permits: Vec::new(),
            provenance,
            copies: 0,
        }
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    /// An admitted copy: its body at the level of its kind when the dedupe map does not know the id, and its
    /// sighting. A known id writes only its sighting (docs/spec/data.md#events); with provenance `off` it is only
    /// counted (`push_copy`). The chain reads the key of the body of an `Unsure` copy first: when `events` holds it at
    /// the same level or a richer one, the body leaves the epoch and the copy is a sighting (`written`); a richer body
    /// takes the first insert day of the id.
    pub fn push(&mut self, a: Admitted, seen: Seen) {
        self.push_copy(&a, seen, None);
    }

    /// A body of an id that the body store already holds, at the level of its kind, and its sighting: a richer row
    /// (`refetch`, an import of full events). `ins` is the insert day of the stored id, as the fallback read on the
    /// `events` key gives it (`dedupe::fallback::Found`), so the row keeps the first insert day of the id: the version
    /// rule then keeps the richer row with that day (docs/spec/data.md#events, "`ins` of a stored id").
    pub fn push_stored(&mut self, a: Admitted, ins: u16) {
        // A read gave `ins`: the body is no `Unsure` one.
        self.push_copy(&a, Seen::New, Some(ins));
    }

    /// Returns the bytes that the rows of the copy hold in RAM: its sighting, and its body row when it brings one (any
    /// `seen` but `Known`); 0 for a copy of a `skip` kind, which stores nothing. With provenance `off` no sighting: a
    /// copy that brings no new body row of this epoch adds 1 to `copies`.
    fn push_copy(&mut self, a: &Admitted, seen: Seen, stored: Option<u16>) -> u64 {
        if a.level() == Level::Skip {
            return 0;
        }
        let e = a.event();
        let body = !matches!(seen, Seen::Known { .. });
        let unsure = seen == Seen::Unsure;
        if self.provenance == Provenance::Off {
            if !body || self.body_at.contains_key(&e.id.0) {
                self.copies += 1;
            }
            return if body {
                self.body(e, a.level(), content_len(e), stored, unsure)
            } else {
                0
            };
        }
        let mut bytes = SIGHTING_BYTES;
        if body {
            bytes += self.body(e, a.level(), content_len(e), stored, unsure);
        }
        if let Some(row) = self.sighting_of(a) {
            self.sighting(row);
        }
        bytes
    }

    /// The sighting of a copy, which `sighting` or a wait in `Cold` takes; `None` for a copy that writes none: of a
    /// `skip` kind, or with provenance `off`.
    fn sighting_of(&self, a: &Admitted) -> Option<SightingRow> {
        if a.level() == Level::Skip || self.provenance == Provenance::Off {
            return None;
        }
        let e = a.event();
        Some(SightingRow {
            created_at: e.created_at,
            id: e.id.0,
            relay: a.relay().0,
            method: sighting_method(a.method(), a.access()),
            src: 0,
            first_seen: a.recv_ms(),
            ins: self.ins,
            kind: e.kind.0,
        })
    }

    /// The body row of `e`, stripped to `level`; `content_len` is the length of the content as received. Returns the
    /// bytes of the row; 0 for `skip`, which stores nothing.
    fn body(
        &mut self,
        e: &Event,
        level: Level,
        content_len: u32,
        stored: Option<u16>,
        unsure: bool,
    ) -> u64 {
        let Some(value) = level_value(level) else {
            return 0;
        };
        let (sig, content) = match level {
            Level::Full => (e.sig, e.content.clone()),
            Level::Lean => (e.sig, String::new()),
            Level::Meta | Level::Skip => ([0; 64], String::new()),
        };
        let row = EventRow {
            kind: e.kind.0,
            pubkey: e.pubkey.0,
            created_at: e.created_at,
            id: e.id.0,
            sig,
            tags: level.tags(e.kind, &e.tags),
            content,
            content_len,
            level: value,
            ins: stored.unwrap_or(self.ins),
        };
        let bytes = u64::try_from(row_bytes(&row)).unwrap_or(u64::MAX);
        self.insert_body(Body {
            row,
            stored,
            unsure,
        });
        bytes
    }

    /// The bodies that the epoch writes, in every table that has a row of a body: all but those that `found` holds
    /// already (`Body::repeats`).
    fn written(&self, found: &Found) -> impl Iterator<Item = &Body> {
        self.bodies.iter().filter(|b| !b.repeats(found))
    }

    /// The bodies that replace a poorer row of a stored id, by kind.
    fn richer_kinds(&self, found: &Found) -> BTreeMap<u16, u64> {
        let mut kinds = BTreeMap::new();
        for b in self.bodies.iter().filter(|b| b.raises(found)) {
            *kinds.entry(b.row.kind).or_default() += 1;
        }
        kinds
    }

    /// A second body of the same id in this epoch keeps one row: the richer level, with the earliest stored `ins` of
    /// the two. The row is `unsure` when either is: it is one row, which repeats a stored key or not.
    fn insert_body(
        &mut self,
        Body {
            row,
            stored,
            unsure,
        }: Body,
    ) {
        let Some(&at) = self.body_at.get(&row.id) else {
            self.body_bytes += row_bytes(&row);
            self.body_at.insert(row.id, self.bodies.len());
            self.bodies.push(Body {
                row,
                stored,
                unsure,
            });
            return;
        };
        let b = &mut self.bodies[at];
        if row.level > b.row.level {
            self.body_bytes = self.body_bytes - row_bytes(&b.row) + row_bytes(&row);
            b.row = row;
        }
        b.stored = match (b.stored, stored) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        };
        b.row.ins = b.stored.unwrap_or(self.ins);
        b.unsure |= unsure;
    }

    /// With provenance `off` a sighting is a bug of the caller: the row stays, so `Writer::commit` refuses the epoch.
    fn sighting(&mut self, row: SightingRow) {
        debug_assert!(
            self.provenance == Provenance::All,
            "a sighting in an epoch with provenance off"
        );
        self.sightings
            .entry((row.id, row.relay, row.method))
            .and_modify(|s| s.first_seen = s.first_seen.min(row.first_seen))
            .or_insert(row);
    }

    /// A `neg` sighting: `relay` announced `id` in a NIP-77 set at `recv_ms`, with the access of its session
    /// (`neg_auth` after AUTH). No body: only the dedupe map builds a `KnownId`, for an id whose body is stored or
    /// in an open epoch, so the sighting never comes before its body (docs/spec/code.md#interfaces). With provenance
    /// `off` there is no `neg` sighting: a call is a bug, and the commit refuses the epoch.
    pub fn push_announced(&mut self, id: KnownId, relay: RelayId, access: Access, recv_ms: i64) {
        let row = self.announced(id, relay, access, recv_ms);
        self.sighting(row);
    }

    fn announced(&self, id: KnownId, relay: RelayId, access: Access, recv_ms: i64) -> SightingRow {
        SightingRow {
            created_at: id.created_at(),
            id: id.id().0,
            relay: relay.0,
            method: sighting_method(Method::Neg, access),
            src: 0,
            first_seen: recv_ms,
            ins: self.ins,
            kind: id.kind().0,
        }
    }

    /// The open row or the final row of a session. A final row that covers nothing gets `t_from = t_to`
    /// (docs/spec/data.md#sessions).
    pub fn push_session(&mut self, s: SessionRow) {
        if s.status != Status::Open {
            self.finals.insert(s.id.0, (s.relay.0, s.status));
        }
        self.sessions.push(SessionRecord::from(s));
    }

    /// A `checks` row of one of collect's own connections: method 128 and above, round 0, a host
    /// (docs/spec/data.md#census-tables). The chain writes the copies of its host and relay before it (step 1).
    pub fn push_check(&mut self, c: CheckRow) -> Result<(), Refused> {
        census::collect_row(&c)?;
        self.checks.push(CheckRecord::from(c));
        Ok(())
    }

    /// A `samples` row, after the final row of its session on its relay in this epoch: a sample is the proof of a
    /// final status, so it never goes out without that row (docs/spec/data.md#samples).
    pub fn push_sample(&mut self, s: SampleRow) -> Result<(), Refused> {
        if self
            .finals
            .get(&s.session.0)
            .is_none_or(|&(relay, _)| relay != s.relay.0)
        {
            return Err(Refused::NoFinalRow {
                session: s.session.0,
            });
        }
        self.samples.push(SampleRecord::from(s));
        Ok(())
    }

    /// A `transitions` row. `Writer::commit` refuses an epoch that does not hold the `ok` final row of its session on
    /// its relay: without that proof the row would say that a relay dropped an event when it only failed to answer
    /// (docs/spec/data.md#transitions).
    pub fn push_transition(&mut self, t: Transition) {
        self.transitions.push(TransitionRecord::from(t));
    }

    /// A `retention` row, under the rule of `push_transition`: a session has one for each horizon that it found.
    pub fn push_retention(&mut self, r: Retention) {
        self.retention.push(RetentionRecord::from(r));
    }

    /// An error for an epoch of which no row may be written: a row of one relay with provenance `off`, or a
    /// `transitions` or `retention` row with no `ok` final row, both a bug of the producer.
    fn check(&self) -> Result<(), Error> {
        if self.provenance == Provenance::Off {
            let per_relay = [
                ("sightings", self.sightings.len()),
                ("samples", self.samples.len()),
                ("transitions", self.transitions.len()),
                ("retention", self.retention.len()),
            ];
            if let Some(&(table, rows)) = per_relay.iter().find(|(_, rows)| *rows > 0) {
                return Err(Error::ProvenanceOffRow {
                    table,
                    rows: count(rows),
                });
            }
        }
        match self.unproved() {
            Some((table, session)) => Err(Error::NoOkFinalRow { table, session }),
            None => Ok(()),
        }
    }

    /// The table and the session of a `transitions` or `retention` row whose session has no `ok` final row on the
    /// relay of the row in this epoch.
    fn unproved(&self) -> Option<(&'static str, u64)> {
        let transitions = self
            .transitions
            .iter()
            .map(|t| ("transitions", t.session, t.relay));
        let retention = self
            .retention
            .iter()
            .map(|r| ("retention", r.session, r.relay));
        transitions
            .chain(retention)
            .find(|(_, session, relay)| self.finals.get(session) != Some(&(*relay, Status::Ok)))
            .map(|(table, session, _)| (table, session))
    }

    /// A cursor move. Moves of one cursor in this epoch merge per column: the later `pos` change and the later
    /// `pinned` change win, and a `Change::Keep` changes nothing.
    pub fn push_cursor(&mut self, c: CursorMove) {
        let m = self.cursors.entry(c.relay).or_default();
        if c.pos != Change::Keep {
            m.pos = c.pos;
        }
        if c.pinned != Change::Keep {
            m.pinned = c.pinned;
        }
    }

    /// The open epoch of `lane` takes no more rows and must be sealed (`Lane::full_at`).
    pub(crate) fn full(&self, lane: Lane) -> bool {
        let (bytes, rows) = lane.full_at();
        count(self.body_bytes) >= bytes
            || self.bodies.len() >= rows
            || self.sightings.len() >= rows
            || self.sessions.len() >= rows
            || self.checks.len() >= rows
            || self.samples.len() >= rows
            || self.transitions.len() >= rows
    }

    /// Nothing is in it: neither a row nor a cursor move nor a copy to count.
    pub(crate) fn is_empty(&self) -> bool {
        self.rows(&Found::new()) == 0 && self.cursors.is_empty() && self.copies == 0
    }

    /// The ids of its bodies.
    pub(crate) fn body_ids(&self) -> impl Iterator<Item = &[u8; 32]> {
        self.bodies.iter().map(|b| &b.row.id)
    }

    /// Sets the `ins` of every row, the UTC day of the seal time `at_ms` whenever the commit runs, and W. W is not the
    /// seal time: a row received before the seal can still be on its way to the epoch. A body of a stored id keeps
    /// the stored `ins`.
    pub(crate) fn seal(&mut self, at_ms: i64, w_ms: i64) {
        self.w_ms = w_ms;
        self.sealed_ms = at_ms;
        self.ins = day(at_ms);
        for b in &mut self.bodies {
            b.row.ins = b.stored.unwrap_or(self.ins);
        }
        for s in self.sightings.values_mut() {
            s.ins = self.ins;
        }
        for s in &mut self.samples {
            s.ins = self.ins;
        }
        for s in &mut self.sessions {
            s.ins = self.ins;
        }
        for t in &mut self.transitions {
            t.ins = self.ins;
        }
        for r in &mut self.retention {
            r.ins = self.ins;
        }
    }

    /// The insert day of every row of this epoch.
    pub(crate) fn ins(&self) -> u16 {
        self.ins
    }

    /// The seal time.
    pub(crate) fn sealed_at(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(u64::try_from(self.sealed_ms).unwrap_or(0))
    }

    fn rows(&self, found: &Found) -> u64 {
        count(
            self.written(found).count()
                + self.sightings.len()
                + self.sessions.len()
                + self.checks.len()
                + self.samples.len()
                + self.transitions.len()
                + self.retention.len(),
        )
    }

    /// Keeps `permit` of a copy whose rows in this epoch hold `bytes` in RAM, shrunk to them: the received size
    /// returns at once, the bytes of the rows with the epoch (docs/spec/flow.md#permits, item 2).
    fn keep(&mut self, mut permit: Permit, bytes: u64) {
        permit.shrink_to(bytes);
        if permit.bytes() > 0 {
            self.permits.push(permit);
        }
    }

    /// The rows of the larger of its two tables: the part that a cold buffer of one month gives (`Cold`).
    fn part_rows(&self) -> usize {
        self.bodies.len().max(self.sightings.len())
    }

    /// Takes the bodies, sightings and permits of `other`, an epoch of no number: a cold buffer that goes out with
    /// this one. They merge by key, as the copies of one epoch do.
    fn absorb(&mut self, other: Epoch) {
        for b in other.bodies {
            self.insert_body(b);
        }
        for s in other.sightings.into_values() {
            self.sighting(s);
        }
        self.permits.extend(other.permits);
        self.copies += other.copies;
    }

    /// The rows pushed from now on follow provenance `off`; rows pushed before stay (`testkit::provenance_off`).
    #[cfg(feature = "testkit")]
    pub(crate) fn set_provenance_off(&mut self) {
        self.provenance = Provenance::Off;
    }

    /// What its `epoch_journal` rows hold (docs/spec/flow.md#epoch, step 1): every body row of this epoch with each sighting of
    /// its id, and every `samples` row. `None` for an epoch with neither. `found` tells the bodies that are no arrival.
    /// The epoch does not change between its tries, and `found` is read once, so each try gives the same rows in the
    /// same order, and finds those of an earlier try as its own.
    fn journal(&self, found: &Found) -> Option<Journal> {
        let level = |b: &Body| {
            if b.repeats(found) {
                epoch_journal::NO_ARRIVAL
            } else {
                b.row.level
            }
        };
        let mut entries: Vec<Entry> = self
            .sightings
            .values()
            .filter_map(|s| {
                let body = &self.bodies[*self.body_at.get(&s.id)?];
                let b = &body.row;
                Some(Entry {
                    kind: b.kind,
                    pubkey: b.pubkey,
                    created_at: b.created_at,
                    id: b.id,
                    relay: s.relay,
                    method: s.method,
                    first_seen: s.first_seen,
                    level: level(body),
                })
            })
            .collect();
        let sighted: HashSet<[u8; 32]> = entries.iter().map(|e| e.id).collect();
        let bare = self.bodies.iter().filter(|b| !sighted.contains(&b.row.id));
        entries.extend(bare.map(|b| Entry {
            kind: b.row.kind,
            pubkey: b.row.pubkey,
            created_at: b.row.created_at,
            id: b.row.id,
            relay: epoch_journal::NO_RELAY,
            method: 0,
            first_seen: 0,
            level: level(b),
        }));
        let samples: Vec<Sample> = self.samples.iter().map(SampleRecord::journaled).collect();
        if entries.is_empty() && samples.is_empty() {
            return None;
        }
        Some(Journal {
            epoch: self.number,
            ins: self.ins,
            entries,
            samples,
        })
    }

    /// The relays that the rows of this epoch cite: each needs its `relays` copy before them.
    fn relays(&self) -> HashSet<u32> {
        let sightings = self.sightings.values().map(|s| s.relay);
        let checks = self.checks.iter().map(|c| c.relay).filter(|&r| r != 0);
        sightings
            .chain(self.sessions.iter().map(|s| s.relay))
            .chain(checks)
            .collect()
    }

    /// The hosts that its `checks` rows cite, each with a relay of a row that cites it: each host needs its `hosts`
    /// copy before them.
    fn hosts(&self) -> HashMap<u32, u32> {
        self.checks.iter().map(|c| (c.host, c.relay)).collect()
    }

    /// The rows of the bodies of stored ids, by month partition: each repeats a stored `events` key
    /// (docs/spec/data.md#compaction).
    fn stored_bodies(&self, found: &Found) -> BTreeMap<u32, u64> {
        let mut out = BTreeMap::new();
        for b in self
            .written(found)
            .filter(|b| b.stored.is_some() || found.contains_key(&b.row.id))
        {
            *out.entry(partition(b.row.created_at)).or_default() += 1;
        }
        out
    }

    /// The `events` keys of the bodies that came `Unsure`.
    fn unsure_keys(&self) -> Vec<Key> {
        self.bodies
            .iter()
            .filter(|b| b.unsure)
            .map(|b| b.row.key())
            .collect()
    }

    /// What it tells once it is acknowledged; `found` as in `written`.
    fn acked(&self, found: &Found) -> Acked {
        let closed = self.sessions.iter().filter_map(SessionRecord::closed);
        let unsure = self.bodies.iter().filter(|b| b.unsure);
        Acked {
            closed: closed.collect(),
            unsure: unsure
                .map(|b| (EventId(b.row.id), found.contains_key(&b.row.id)))
                .collect(),
        }
    }

    pub(crate) fn cursors(&self) -> &BTreeMap<RelayId, Move> {
        &self.cursors
    }
}

/// The open row (`status = Open`, `ended_ms = 0`) or the final row of a session (docs/spec/data.md#sessions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub id: SessionId,
    pub relay: RelayId,
    pub access: Access,
    pub method: SessionMethod,
    /// The filter as JSON (docs/spec/collect.md#sessions).
    pub filter: String,
    pub t_from: u64,
    pub t_to: u64,
    pub started_ms: i64,
    pub ended_ms: i64,
    pub found: u64,
    pub missing: u64,
    pub remote_ids: u64,
    pub bytes: u64,
    pub messages: u64,
    pub pages: u32,
    /// Copies not stored, by reason.
    pub rejected: Vec<(String, u32)>,
    /// Up to 100 ids announced and never served.
    pub unserved: Vec<EventId>,
    /// `wss` with a valid chain.
    pub tls: bool,
    pub status: Status,
    /// The size of the local set that a `neg` audit compared with the relay; 0 for every other session.
    pub compared: u64,
    /// The known ids of the stretches of a history `req` walk that it did not return; 0 for every other session.
    pub missing_known: u64,
}

/// The methods of a session: an import writes no session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionMethod {
    Live,
    Req,
    Neg,
}

/// The two streams of collect: the live part of a relay, with the recoveries of its gaps, and its history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Stream {
    Live,
    History,
}

/// A move of the cursor of a relay in the transaction of the epoch (docs/spec/flow.md#epoch, step 5): the start of its
/// oldest gap that no recovery answered (docs/spec/collect.md#live), and its `pinned` time. A field that does not move
/// keeps the stored value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorMove {
    pub relay: RelayId,
    pub pos: Change,
    pub pinned: Change,
}

/// A change of one column of a cursor (docs/spec/data.md#postgresql): `pos`, or `pinned`, the receive time of the
/// oldest unacknowledged row of a cold partition of the relay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    /// The stored value stays.
    #[default]
    Keep,
    Set(i64),
    /// The column becomes NULL.
    Clear,
}

/// An acknowledged epoch: every row of it is on disk and its `batch` row and cursors are committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ack {
    pub epoch: u64,
    /// W of the epoch, in milliseconds.
    pub w_ms: i64,
    pub rows: u64,
    pub chain_ms: u32,
    /// The copies that the epoch counted and did not write: with provenance `off`, every copy after the first of its
    /// id (docs/spec/collect.md#levels). 0 with provenance `all`.
    pub copies: u64,
    pub unsure: UnsureBodies,
    /// The slowest of the four locator steps, in milliseconds: the lag of the read indexes
    /// (docs/spec/flow.md#status). A skipped step counts the time it waited, so a deadline that passed counts whole.
    pub locators_ms: u32,
}

/// What an acknowledged epoch tells collect beside its `Ack`. Each epoch gives its own, as the watch of the
/// acknowledgements keeps only the newest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Acked {
    /// Its closed sessions, for the coverage of their relays.
    pub closed: Vec<Closed>,
    /// The ids of its bodies that came `Seen::Unsure`, each with whether an earlier epoch had stored a body of it.
    pub unsure: Vec<(EventId, bool)>,
}

/// The bodies that came `Seen::Unsure`, by what the chain read of their keys: the totals of the acknowledged epochs of
/// one writer, since the chain of collect started, as the watch of the acknowledgements keeps only the newest one. The
/// writer ends with its chain, so the chain of a resume after a pause starts again at 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnsureBodies {
    pub asked: u64,
    /// Those that an earlier epoch had stored at the same level or a richer one: each is a sighting and no body.
    pub known: u64,
    /// Those that an earlier epoch had stored poorer: the repeated bodies of docs/spec/cli.md#status.
    pub repeated: u64,
}

impl UnsureBodies {
    /// The known ones and the written ones that came after `before`, totals of the same writer.
    pub fn since(&self, before: &UnsureBodies) -> (u64, u64) {
        let known = self.known.saturating_sub(before.known);
        let asked = self.asked.saturating_sub(before.asked);
        (known, asked.saturating_sub(known))
    }
}

/// The writer of one lane of collect, or of the census: a ClickHouse client and a PostgreSQL connection of its own.
pub struct Writer {
    /// The lane of its epochs: their name in `open_epoch` and `batch`, their length and size, and their chain ids.
    pub(crate) lane: Lane,
    /// The bodies that the lanes of collect have not acknowledged. A writer alone has one of its own.
    pub(crate) bodies: Bodies,
    ch: Client,
    /// Shared with the `SessionIds` of the writer; the one of a lane of collect holds the collect lock.
    pg: Arc<Mutex<pg::Connection>>,
    /// The calls that put the rows of its epochs on the disk (docs/spec/flow.md#one-sync).
    disk: DiskSync,
    /// The acknowledged epochs of live whose rows are in `live_journal`, by age.
    unsynced: Vec<Unsynced>,
    /// The bytes of them that live keeps before it waits for a call (`live::MOST`).
    pub(crate) most: u64,
    /// The relays that have their `relays` copy.
    copied: HashSet<u32>,
    /// The hosts that have their `hosts` copy.
    hosts: HashSet<u32>,
    /// The epoch whose ClickHouse steps are acknowledged and whose transaction is not: its retry runs only the
    /// transaction. An epoch number names one epoch.
    written: Option<Written>,
    /// The epoch and the PostgreSQL transaction id of the last epoch transaction this writer sent. A
    /// retry asks PostgreSQL whether that transaction committed, so a lost answer is never taken for the `batch` row of
    /// another writer with the same epoch number.
    sent: Option<pg::Sent>,
    /// The time of the last `COMMIT_WINDOW` epoch transactions, oldest first: until the answer, or the limit of one
    /// that did not answer in it. They give the limit of the next one (`commit_limit`).
    commits: VecDeque<Duration>,
    metrics: StoreMetrics,
    /// `Ack::unsure`.
    unsure: UnsureBodies,
    /// What the last acknowledged epoch tells, until the chain takes it.
    pub(crate) last: Acked,
    /// The relays that the row `seen` of the lane names: those of the start, and of each epoch since.
    sighted: HashSet<i32>,
    /// What the chain reads besides the rows (`chain::run`).
    pub(crate) inputs: Inputs,
    /// The provenance of the epochs that `chain::run` makes for this writer (`with_provenance`).
    pub(crate) provenance: Provenance,
    /// The cold bytes that `Cold` publishes.
    pub(crate) cold: watch::Sender<ColdBytes>,
    /// The time at which `chain::run` took the epoch in flight; `None` while no epoch is in flight.
    pub(crate) taken: watch::Sender<Option<SystemTime>>,
    /// The chain times of the epochs that `chain::run` acknowledged.
    pub(crate) times: watch::Sender<ChainTimes>,
    /// The cursors with a `pinned` time when the writer opened: the cold rows of a run that stopped without
    /// writing them. The first epoch clears each one that no cold row of this run holds.
    pub(crate) pinned: Vec<(RelayId, i64)>,
    /// The query ids of the inserts of the chain of collect that have no deadline (docs/spec/data.md#writer-stopped).
    chain: ChainIds,
    /// The query ids of the inserts of the census epoch (docs/spec/data.md#writer-stopped, "The census ids").
    census: ChainIds,
}

/// An epoch of `epoch_journal` that `Writer::complete_journal` wrote and deleted: the sightings it wrote, and the bodies
/// of the epoch that `events` does not hold, whose sightings it did not write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completed {
    pub epoch: u64,
    pub sightings: u64,
    pub not_found: u64,
}

/// The ClickHouse steps of the epoch in flight, over its attempts: the rows of each step that the engine acknowledged,
/// the steps that failed, the locators it skipped, and the time of the steps and of the slowest locator.
struct Written {
    epoch: u64,
    /// Every ClickHouse step is acknowledged, and on the disk or in `live_journal`: a retry runs the transaction alone.
    all: bool,
    /// Before the first row of the epoch.
    since: Since,
    /// The journal rows went in with the number (`Writer::take_number`), and no attempt has run since.
    journaled: bool,
    /// The journal rows of the last attempt that wrote them, which the transaction deletes.
    journal: Option<Held>,
    /// Its rows in `live_journal`: the epoch waits for no call, and the transaction leaves them.
    kept: Option<Kept>,
    /// The end of its last insert, when it waits for no call.
    ended: Option<Ended>,
    /// The rows of each acknowledged step, by table, and of the copies. A retry of the epoch sends no acknowledged
    /// step again, so the plain `MergeTree` table `checks` gets each row once (docs/spec/flow.md#epoch). A skipped
    /// locator counts as acknowledged with no row.
    done: BTreeMap<&'static str, u64>,
    /// The steps that were sent and failed. The engine can have taken a failed insert (a lost answer, a timeout:
    /// docs/spec/data.md#writer-stopped), so the rows that a later attempt sends again repeat stored keys.
    failed: BTreeSet<&'static str>,
    skipped: Vec<Locator>,
    steps: Duration,
    locators: Duration,
    /// Empty until `asked`: the read of it has answered. One read per epoch: after an `events` insert that failed, a
    /// read could find the rows that the engine took anyway (docs/spec/data.md#writer-stopped).
    found: Found,
    asked: bool,
}

impl Written {
    fn new(epoch: u64, since: Since) -> Written {
        Written {
            epoch,
            all: false,
            since,
            journaled: false,
            journal: None,
            kept: None,
            ended: None,
            done: BTreeMap::new(),
            failed: BTreeSet::new(),
            skipped: Vec::new(),
            steps: Duration::ZERO,
            locators: Duration::ZERO,
            found: Found::new(),
            asked: false,
        }
    }

    fn has(&self, table: &str) -> bool {
        self.done.contains_key(table)
    }

    /// The disk did not take every row: the next attempt sends each step again. ClickHouse can still show the rows of
    /// this one, so they count as those of failed steps.
    fn lost(&mut self, since: Since) {
        self.since = since;
        self.failed
            .extend(std::mem::take(&mut self.done).into_keys());
        self.skipped.clear();
    }

    /// Takes the outcome of the step of `table`, `None` when it did not run. A locator that answers `Ok(None)` was
    /// skipped: it counts as acknowledged, and its insert day is marked in the transaction.
    fn step(&mut self, table: &'static str, out: Option<Result<u64, Error>>) -> Result<(), Error> {
        match out {
            None => Ok(()),
            Some(Ok(n)) => {
                self.done.insert(table, n);
                Ok(())
            }
            Some(Err(e)) => {
                self.failed.insert(table);
                Err(e)
            }
        }
    }

    /// `step` for a locator, with the time it took.
    fn locator(
        &mut self,
        table: Locator,
        out: Option<(Result<Option<u64>, Error>, Duration)>,
    ) -> Result<(), Error> {
        let Some((out, took)) = out else {
            return Ok(());
        };
        self.locators = self.locators.max(took);
        if let Ok(None) = out {
            tracing::warn!(
                table = table.as_str(),
                "locator insert skipped; its insert day is marked"
            );
            self.skipped.push(table);
        }
        self.step(table.as_str(), Some(out.map(Option::unwrap_or_default)))
    }

    /// The insert days to mark of the skipped locators: the day of the epoch, and of `tags` also those of the richer
    /// rows. Such a row keeps the first insert day of its id and can bring the first tags of it, and the rebuild of a
    /// marked day reads the `events` rows of that day (docs/spec/data.md#locators).
    fn marks(&self, epoch: &Epoch) -> Vec<(Locator, u16)> {
        let mut marks: Vec<(Locator, u16)> = self.skipped.iter().map(|&t| (t, epoch.ins)).collect();
        if self.skipped.contains(&Locator::Tags) {
            let raised = epoch.bodies.iter().filter(|b| b.raises(&self.found));
            let days: BTreeSet<u16> = raised.map(|b| first_ins(&b.row, &self.found)).collect();
            marks.extend(days.into_iter().map(|d| (Locator::Tags, d)));
        }
        in_order(marks)
    }

    /// The rows that this epoch writes again over stored keys, by table and month partition: the bodies of stored ids,
    /// the `Unsure` bodies whose key the store held, and every row of a record step that an earlier attempt sent and
    /// that failed (docs/spec/data.md#compaction).
    fn repeated(&self, epoch: &Epoch) -> Vec<(repeats::Table, i32, u64)> {
        let mut events: BTreeMap<u32, u64> = BTreeMap::new();
        let mut sightings: BTreeMap<u32, u64> = BTreeMap::new();
        let mut transitions: BTreeMap<u32, u64> = BTreeMap::new();
        if self.failed.contains("events") {
            for b in epoch.written(&self.found) {
                *events.entry(partition(b.row.created_at)).or_default() += 1;
            }
        } else {
            events = epoch.stored_bodies(&self.found);
        }
        if self.failed.contains("sightings") {
            for s in epoch.sightings.values() {
                *sightings.entry(partition(s.created_at)).or_default() += 1;
            }
        }
        if self.failed.contains("transitions") {
            for t in &epoch.transitions {
                *transitions.entry(partition(t.created_at)).or_default() += 1;
            }
        }
        let rows = |tbl: repeats::Table, parts: BTreeMap<u32, u64>| {
            parts
                .into_iter()
                .map(move |(part, n)| (tbl, i32::try_from(part).unwrap_or(i32::MAX), n))
        };
        rows(repeats::Table::Events, events)
            .chain(rows(repeats::Table::Sightings, sightings))
            .chain(rows(repeats::Table::Transitions, transitions))
            .collect()
    }
}

impl Writer {
    /// The writer of the live lane, or of the census, with no lane beside it.
    pub(crate) async fn open(
        ch: Client,
        connection: pg::Connection,
        disk: DiskSync,
    ) -> Result<Writer, Error> {
        Writer::of_lane(ch, connection, disk, Lane::Live, Bodies::new()).await
    }

    /// The two writers of collect, each with the connection of its lane.
    pub(crate) async fn lanes(
        clients: Lanes<Client>,
        connections: Lanes<pg::Connection>,
        disk: DiskSync,
    ) -> Result<Lanes<Writer>, Error> {
        let bodies = Bodies::new();
        let Lanes { live, bulk } = connections;
        Ok(Lanes {
            live: Writer::of_lane(clients.live, live, disk.clone(), Lane::Live, bodies.clone())
                .await?,
            bulk: Writer::of_lane(clients.bulk, bulk, disk, Lane::Bulk, bodies).await?,
        })
    }

    async fn of_lane(
        ch: Client,
        mut connection: pg::Connection,
        disk: DiskSync,
        lane: Lane,
        bodies: Bodies,
    ) -> Result<Writer, Error> {
        let ch = insert_client(ch);
        let pg = connection.client().await?;
        let (copied, hosts) = copied_ids(&ch).await?;
        let chain = ChainIds::read(&ch, pg, Form::Collect(lane)).await?;
        // Only the live lane moves the live cursors.
        let pinned: Vec<(RelayId, i64)> = match lane {
            Lane::Live => pinned(pg).await?.into_iter().collect(),
            Lane::Bulk => Vec::new(),
        };
        let sighted = seen::relays(pg, lane).await?;
        Ok(Writer {
            lane,
            bodies,
            ch,
            pg: Arc::new(Mutex::new(connection)),
            disk,
            unsynced: Vec::new(),
            most: live::MOST,
            copied,
            hosts,
            written: None,
            sent: None,
            commits: VecDeque::with_capacity(COMMIT_WINDOW),
            metrics: StoreMetrics::default(),
            unsure: UnsureBodies::default(),
            last: Acked::default(),
            sighted,
            inputs: Inputs::default(),
            provenance: Provenance::All,
            cold: watch::Sender::new(ColdBytes {
                pinned: pinned.iter().copied().collect(),
                ..ColdBytes::default()
            }),
            taken: watch::Sender::new(None),
            times: watch::Sender::new(ChainTimes::default()),
            pinned,
            census: chain.of(Form::Census),
            chain,
        })
    }

    /// Stops every insert with a chain id of either lane that an earlier process left running on the server, and
    /// returns after each has ended: the server goes on with an insert after its client died
    /// (docs/spec/data.md#writer-stopped). Before any request, the writer of collect holds the collect lock on its
    /// connection, as before each epoch. `Error::ChainHeld` when an insert did not end in 60 s or a query of another
    /// user holds a chain id.
    pub async fn stop_earlier_inserts(&self) -> Result<(), Error> {
        self.pg.lock().await.client().await?;
        self.chain.stop(&self.ch).await?;
        let other = self.chain.of(Form::Collect(self.lane.other()));
        other.stop(&self.ch).await
    }

    /// Writes the `by_arrival` rows, sightings and samples of each epoch that an earlier process of collect left in
    /// `epoch_journal`: the epochs whose bodies or final session rows it wrote and that it did not acknowledge
    /// (docs/spec/collect.md#start-stop-crash, step 3.0). First it stops what that process left running
    /// (`stop_earlier_inserts`), whose error is the error of the call, so no key or final row is read beside an insert
    /// that still lands. A row that cannot be read (a count that does not match its bytes) and an epoch that has not
    /// all its rows are an error before any write. Every request runs as this writer: PostgreSQL on the connection of
    /// the collect lock, the sightings and samples with their chain ids.
    ///
    /// At the end it releases the epoch numbers that the earlier process left open: its inserts have ended and its
    /// journal rows are complete, so no row can land under them (docs/spec/flow.md#epoch-number).
    pub async fn complete_journal(&mut self) -> Result<Vec<Completed>, Error> {
        self.stop_earlier_inserts().await?;
        // First: which windows history asks again, and which samples are written, is read from the sessions.
        doubt::whole(&self.ch, &self.disk, &doubt::OF_COLLECT).await?;
        let epochs = epoch_journal::each(self.pg.lock().await.client().await?, |_| ()).await?;
        let mut done = Vec::with_capacity(epochs.len());
        for epoch in epochs {
            done.push(self.complete(epoch).await?);
        }
        done.extend(self.finish_live().await?);
        for lane in Lane::ALL {
            let mut pg = self.pg.lock().await;
            open_epoch::release(pg.client().await?, BodyWriter::Collect(lane)).await?;
        }
        Ok(done)
    }

    /// The disk did not take every row, so each copy of a relay and of a host is written again before the next row that
    /// cites it.
    fn forget_copies(&mut self) {
        self.copied.clear();
        self.hosts.clear();
    }

    /// The completion of one epoch, `AT_ONCE` of its rows in memory at a time, under an open number (`open_epoch::reopen`), so
    /// the walk by arrival has each of its bodies; then the delete of its rows. The insert day of each body that it
    /// stored is marked for the four locators in the same transaction: the cut epoch can have ended before their rows,
    /// and a known body writes none later. A crash inside leaves the journal rows, and a second run writes the same keys
    /// again, which merge.
    async fn complete(&mut self, held: Held) -> Result<Completed, Error> {
        let cut = held.epoch;
        let since = self.disk.since();
        let now_ms = self.inputs.clock.now_ms();
        let held = open_epoch::reopen(self.pg.lock().await.client().await?, held, now_ms).await?;
        // Per id of the epoch, whether `events` holds its body: more than one row can hold sightings of it.
        let mut stored = HashMap::new();
        let mut sightings = 0;
        let mut days = BTreeSet::new();
        let mut again = BTreeMap::new();
        // Each body that is there goes onto the disk before the first row that says so, as in the chain.
        for parts in in_turns(&held) {
            let row = self.journal_rows(&held, parts).await?;
            for (part, rows) in doubt::bodies(&self.ch, &journal_keys(&row)).await? {
                *again.entry(part).or_default() += rows;
            }
        }
        self.disk.sync(since).await?;
        for parts in in_turns(&held) {
            let row = self.journal_rows(&held, parts).await?;
            sightings += self.complete_rows(&row, &mut stored, &mut days).await?;
        }
        self.disk.sync(since).await?;
        // Only the rows that were read: rows of other content with their number are a later writer's.
        let at = "delete the rows of a completed epoch";
        let mut connection = self.pg.lock().await;
        let pg = connection.client().await?;
        let tx = pg.transaction().await.map_err(pg_error(at))?;
        if !epoch_journal::delete(&tx, &held).await? {
            return Err(Error::CollectLocked);
        }
        let now = SystemTime::now();
        for (table, ins) in in_order(days.iter().flat_map(|&ins| LOCATORS.map(|t| (t, ins)))) {
            marked_day::mark(&tx, table, ins, now).await?;
        }
        for (part, rows) in again {
            repeats::add(&tx, repeats::Table::Events, part, rows).await?;
        }
        tx.commit().await.map_err(pg_error(at))?;
        Ok(Completed {
            epoch: cut,
            sightings,
            not_found: count(stored.values().filter(|stored| !**stored).count()),
        })
    }

    async fn journal_rows(&self, held: &Held, parts: Range<usize>) -> Result<Journal, Error> {
        let mut connection = self.pg.lock().await;
        let rows = epoch_journal::rows(connection.client().await?, held, parts).await?;
        rows.ok_or(Error::CollectLocked)
    }

    /// What `row`, journal rows of one epoch, still owes the record: the fallback read of its `events` keys, the `by_arrival`
    /// rows of the stored bodies, the missing relay copies, the sightings of the stored bodies with the journaled
    /// values, and the samples of the sessions whose final row `sessions` holds. A sighting whose body is not stored is
    /// not written: no sighting before its body. A sample whose session has no final row is not written: the close of
    /// the open sessions, after this step, ends that session `interrupted`, and such a session has no samples. `known`
    /// gets each new id of these rows, `days` the insert day of each body that the epoch stored: a richer one keeps that
    /// of the poorer. Returns the sightings written.
    async fn complete_rows(
        &mut self,
        row: &Journal,
        known: &mut HashMap<[u8; 32], bool>,
        days: &mut BTreeSet<i32>,
    ) -> Result<u64, Error> {
        // One sighting per key, the earliest `first_seen`, as an epoch keeps it: a journal that holds a key twice
        // writes one row.
        let mut sightings: HashMap<([u8; 32], u32, i8), Entry> = HashMap::new();
        for e in row.entries.iter().filter(|e| e.sighted()) {
            sightings
                .entry((e.id, e.relay, e.method))
                .and_modify(|s| s.first_seen = s.first_seen.min(e.first_seen))
                .or_insert(*e);
        }
        let stored: Found = fallback::stored(&self.ch, &journal_keys(row))
            .await?
            .into_iter()
            .map(|s| (s.id, s))
            .collect();
        // An event that the store held before the epoch has its arrival. A richer body that did not land is none.
        let arrives: HashMap<[u8; 32], &Entry> = row
            .entries
            .iter()
            .filter(|e| e.level != epoch_journal::NO_ARRIVAL && !known.contains_key(&e.id))
            .filter(|e| stored.get(&e.id).is_some_and(|s| s.holds(e.level)))
            .map(|e| (e.id, e))
            .collect();
        let stored_day = |id| stored.get(id).map(|s| i32::from(s.ins));
        days.extend(arrives.keys().filter_map(stored_day));
        let arrived: Vec<ByArrivalRow> = arrives
            .into_values()
            .map(|e| by_arrival_row(row.epoch, &e.id, e.kind, e.created_at, &e.pubkey))
            .collect();
        self.insert_chain("by_arrival", arrived.iter()).await?;
        known.extend(
            row.entries
                .iter()
                .map(|e| (e.id, stored.contains_key(&e.id))),
        );
        let rows: Vec<SightingRow> = sightings
            .into_values()
            .filter(|e| stored.contains_key(&e.id))
            .map(|e| SightingRow {
                created_at: e.created_at,
                id: e.id,
                relay: e.relay,
                method: e.method,
                src: 0,
                first_seen: e.first_seen,
                ins: row.ins,
                kind: e.kind,
            })
            .collect();
        let mut copies = Copies::default();
        let copied = self
            .copy_registry(
                rows.iter().map(|r| r.relay).collect(),
                HashMap::new(),
                &mut copies,
            )
            .await;
        self.copied.extend(copies.relays);
        self.hosts.extend(copies.hosts);
        copied?;
        let written = self.insert_chain("sightings", rows.iter()).await?;
        // The final rows of the samples' sessions: the stop of the earlier inserts ended every insert of the earlier
        // process, so none lands after this read. The relay copy of a sample is there: it went before the final row
        // of its session.
        let finals = final_rows(&self.ch, &row.samples).await?;
        let samples: Vec<SampleRecord> = row
            .samples
            .iter()
            .filter(|s| finals.contains(&(s.relay, s.session)))
            .map(|s| SampleRecord::of_journal(s, row.ins))
            .collect();
        self.insert_chain("samples", samples.iter()).await?;
        Ok(written)
    }

    /// The session ids of this writer, taken on its connection: those of collect only under the collect lock.
    pub fn session_ids(&self) -> pg::SessionIds {
        pg::SessionIds::new(Arc::clone(&self.pg))
    }

    /// The writer with the handles of the store metrics of a registry (`metrics::register`); without it they count
    /// on handles that no registry reads.
    pub fn with_metrics(mut self, metrics: StoreMetrics) -> Writer {
        self.metrics = metrics;
        self
    }

    /// The writer whose chain reads the hot months, the cold quota and the clock of `inputs`; without it every month is
    /// hot and the clock is the wall clock.
    pub fn with_inputs(mut self, inputs: Inputs) -> Writer {
        self.inputs = inputs;
        self
    }

    /// The writer whose chain makes epochs with `provenance` (`[collect] provenance`, docs/spec/config.md#provenance);
    /// without it `all`. With `off` no sighting is written and the copies after the first are only counted
    /// (`Ack::copies`).
    pub fn with_provenance(mut self, provenance: Provenance) -> Writer {
        self.provenance = provenance;
        self
    }

    /// The cold bytes, per relay and in total, at each change (docs/spec/flow.md#cold-quota): collect stops reading a
    /// relay at its quota and gives no history permit while the total holds. Also the `pinned` time of each live
    /// cursor that has one, at each acknowledged change (`ColdBytes::pinned`).
    pub fn cold(&self) -> watch::Receiver<ColdBytes> {
        self.cold.subscribe()
    }

    /// The time at which the chain of this writer (`chain::run`) took the epoch in flight, on the clock of its
    /// inputs; `None` at its acknowledgement, when the chain ends on `CollectLocked`, and while no epoch is in flight. A
    /// chain that ends on `ProvenanceOffRow` with an epoch in flight leaves the time of that take: collect exits then.
    /// An epoch sent again after a failure keeps the time of its first take. The governor reads the age of the chain from it (`Governor::new`).
    pub fn chain_running(&self) -> watch::Receiver<Option<SystemTime>> {
        self.taken.subscribe()
    }

    /// The times of the last chains of this writer (`chain::run`), each from before `chain_running` ends its flight.
    pub fn chain_times(&self) -> watch::Receiver<ChainTimes> {
        self.times.subscribe()
    }

    pub(crate) fn metrics(&self) -> &StoreMetrics {
        &self.metrics
    }

    /// The writer with `times` as the times of its last epoch transactions: a test starts at a limit that only slow
    /// commits give (`commit_limit`), without their wait.
    #[cfg(feature = "testkit")]
    pub fn with_commit_times(mut self, times: &[Duration]) -> Writer {
        self.commits = times.iter().copied().collect();
        self
    }

    /// Reads the keys of the `Unsure` bodies of `epoch`, sealed and not sent yet, as its journal says which of them
    /// arrive; then takes its number, on the connection of the collect lock. An epoch of live writes its rows in the
    /// same transaction, for one commit (`open_epoch::take_with_journal`); one of history writes them after
    /// (`write_journal`), because they can hold 77 MB, and live would wait for the lock of the numbers meanwhile. The
    /// time is in the chain time of the epoch. An error leaves the epoch with no number: nothing of it was sent, and
    /// the next take first deletes the rows that a lost answer can have left. `CollectLocked` when another writer has a
    /// journal row under the number.
    pub(crate) async fn take_number(&mut self, epoch: &mut Epoch) -> Result<(), Error> {
        epoch.check()?;
        let start = Instant::now();
        let is_live = self.lane == Lane::Live;
        let is_kept = is_live && self.disk.is_one_call();
        if is_kept {
            self.settle(self.most).await?;
        }
        let found = self.unsure_found(epoch, &self.metrics).await?;
        let whole = if is_kept { epoch.whole(&found)? } else { None };
        let mut connection = self.pg.lock().await;
        let pg = connection.client().await?;
        // A failed request, as a failed transaction: the next try opens a new connection, which takes the lock.
        let (number, journal) = timed(&self.metrics, self.lane.as_str(), "open_epoch", async {
            if is_kept {
                let (at, ins) = (epoch.sealed_ms, epoch.ins);
                let taken = open_epoch::take_whole(pg, at, ins, whole.as_deref()).await;
                taken.map(|number| (number, None))
            } else if is_live {
                let journal = epoch.journal(&found);
                open_epoch::take_with_journal(pg, self.lane, epoch.sealed_ms, journal.as_ref())
                    .await
            } else {
                let writer = BodyWriter::Collect(self.lane);
                let taken = open_epoch::take(pg, writer, epoch.sealed_ms, &[]).await;
                taken.map(|number| (number, None))
            }
        })
        .await
        .inspect_err(|_| connection.reset())?;
        epoch.number = number;
        self.written = Some(Written {
            steps: start.elapsed(),
            journaled: is_live,
            journal,
            kept: whole.map(|w| Kept {
                epoch: number,
                bytes: count(w.len()),
            }),
            found,
            asked: true,
            ..Written::new(number, self.disk.since())
        });
        Ok(())
    }

    /// The read of the `Unsure` keys -> hosts and relays copies and the `epoch_journal` row in parallel -> events
    /// (one INSERT) beside by_arrival -> sightings, transitions, retention, checks, id_index, tags, by_time and
    /// by_author in parallel -> sessions -> samples, each step acknowledged before the next; then the `batch` row, the
    /// cursors, the repeated rows, the marks of the skipped locators and the delete of the journal row and of the open
    /// number in one PostgreSQL transaction. An insert of those four locators past its deadline, or into a table above
    /// its parts limit, is skipped, and its insert day is marked; `by_arrival` is never skipped. `Err` means nothing
    /// was acknowledged: the same epoch can be sent again under its number, and a step that the engine acknowledged is
    /// not sent again.
    pub async fn commit(&mut self, epoch: &Epoch) -> Result<Ack, Error> {
        let span = tracing::info_span!("epoch", id = epoch.number);
        // On the heap: the steps hold the futures of every insert at once, and a caller holds this one in its own.
        Box::pin(self.commit_steps(epoch).instrument(span)).await
    }

    /// What `epoch` adds to the row `seen`; `found` as in `stored_bodies`. A body that an insert of this epoch wrote
    /// twice is one new event.
    fn added(&self, epoch: &Epoch, found: &Found) -> seen::Added {
        let raised: u64 = epoch.stored_bodies(found).values().sum();
        let relays: HashSet<i32> = epoch
            .sightings
            .values()
            .filter_map(|s| i32::try_from(s.relay).ok())
            .filter(|relay| !self.sighted.contains(relay))
            .collect();
        seen::Added {
            events: count(epoch.written(found).count()).saturating_sub(raised),
            relays: relays.into_iter().collect(),
            ins: epoch.ins,
            at: epoch.sealed_at(),
        }
    }

    async fn commit_steps(&mut self, epoch: &Epoch) -> Result<Ack, Error> {
        let start = Instant::now();
        let m = self.metrics.clone();
        epoch.check()?;
        let mut w = match self.written.take() {
            Some(w) if w.epoch == epoch.number => w,
            _ => Written::new(epoch.number, self.disk.since()),
        };
        // The ClickHouse steps of earlier attempts of this epoch are in its chain time, so `locators_ms` stays within
        // `chain_ms`.
        let earlier = w.steps;
        // On the heap: the steps hold the futures of every insert at once.
        let steps = Box::pin(self.ch_steps(epoch, &mut w, &m)).await;
        w.steps += start.elapsed();
        let marks = w.marks(epoch);
        let repeated = w.repeated(epoch);
        let journal = w.journal.clone();
        let (kept, ended) = (w.kept, w.ended);
        let on_disk = self.on_disk();
        let added = self.added(epoch, &w.found);
        let richer = epoch.richer_kinds(&w.found);
        let asked = epoch.unsure_keys().len();
        let known = epoch.bodies.len() - epoch.written(&w.found).count();
        let unsure = UnsureBodies {
            asked: self.unsure.asked + count(asked),
            known: self.unsure.known + count(known),
            repeated: self.unsure.repeated + count(w.found.len() - known),
        };
        let rows = epoch.rows(&w.found);
        let locators = w.locators;
        self.written = Some(w);
        steps?;
        let ms = |d: Duration| u32::try_from(d.as_millis()).unwrap_or(u32::MAX);
        let ack = Ack {
            epoch: epoch.number,
            w_ms: epoch.w_ms,
            rows,
            chain_ms: ms(earlier + start.elapsed()),
            copies: epoch.copies
                + match epoch.provenance {
                    Provenance::Off => count(known),
                    Provenance::All => 0,
                },
            unsure,
            locators_ms: ms(locators),
        };
        let mut connection = self.pg.lock().await;
        let client = connection.client().await?;
        let limit = commit_limit(&self.commits);
        let limit_shown = m
            .epoch_commit_limit_seconds
            .get_or_create_owned(&LaneLabel::of(self.lane));
        limit_shown.set(limit.as_secs_f64());
        let begun = Instant::now();
        let done = timed(
            &m,
            self.lane.as_str(),
            "postgres",
            tokio::time::timeout(
                limit,
                pg::commit_epoch(
                    client,
                    limit,
                    self.lane,
                    &ack,
                    epoch,
                    journal.as_ref(),
                    kept.map(|k| k.epoch),
                    &on_disk,
                    &marks,
                    &repeated,
                    &added,
                    &richer,
                    &mut self.sent,
                ),
            ),
        )
        .await;
        if let Some(t) = commit_time(matches!(done, Ok(Ok(_))), begun.elapsed(), limit) {
            if self.commits.len() == COMMIT_WINDOW {
                self.commits.pop_front();
            }
            self.commits.push_back(t);
            limit_shown.set(commit_limit(&self.commits).as_secs_f64());
        }
        match done {
            Ok(Ok(())) => {
                self.unsure = ack.unsure;
                self.sighted.extend(added.relays);
                self.unsynced.retain(|u| !u.is_one_of(&on_disk));
                let kept = kept.zip(ended);
                self.unsynced
                    .extend(kept.map(|(kept, ended)| Unsynced::new(kept, ended)));
                self.count_unsynced();
            }
            Ok(Err(e)) => {
                // A failed transaction or a lost backend: the retry opens a new connection, and the close of this
                // one ends a transaction that is still open.
                connection.reset();
                return Err(e);
            }
            Err(_) => {
                connection.reset();
                return Err(Error::Timeout {
                    at: "epoch transaction".to_owned(),
                    after_s: limit.as_secs(),
                });
            }
        }
        // Counted once per acknowledged epoch: a retry wrote no acknowledged step again.
        if let Some(w) = self.written.take() {
            self.last = epoch.acked(&w.found);
            for (table, n) in w.done {
                m.epoch_rows_total
                    .get_or_create(&TableLabel {
                        table: table.to_owned(),
                    })
                    .inc_by(n);
            }
        }
        // After the transaction: a line names only an epoch with its `batch` row (docs/spec/code.md#logs).
        tracing::debug!(
            rows = ack.rows,
            chain_ms = ack.chain_ms,
            "epoch acknowledged"
        );
        Ok(ack)
    }

    /// The ClickHouse steps of the chain that no earlier attempt of `epoch` had acknowledged, each step after the one
    /// before (docs/spec/flow.md#epoch, steps 1 to 4): the read of the `Unsure` keys (`unsure_found`), once per epoch
    /// and most often with its number (`take_number`); the copies and the journal row in parallel; `by_arrival`, `events`
    /// and `transitions` in parallel; `sightings`, `retention`, `checks` and the four locators in parallel; `sessions`;
    /// `samples`.
    async fn ch_steps(
        &mut self,
        epoch: &Epoch,
        w: &mut Written,
        m: &StoreMetrics,
    ) -> Result<(), Error> {
        if w.all {
            return Ok(());
        }
        // Before any row of the epoch: the writer of collect holds the collect lock on its connection now.
        self.pg.lock().await.client().await?;
        // The journal row goes on the connection of the lock, before any body, at each attempt that sends a row, that
        // of live the first time with the number: a writer that finds the lock taken, or its lock session ended, sends
        // no row of the epoch. The same row again changes nothing. The copies are skipped by the copied sets.
        let journaled = std::mem::take(&mut w.journaled);
        let lane = self.lane.as_str();
        if !w.asked {
            w.found = self.unsure_found(epoch, m).await?;
            w.asked = true;
        }
        let mut copies = Copies::default();
        let (copied, journal) = tokio::join!(
            timed(
                m,
                lane,
                "relays",
                self.copy_registry(epoch.relays(), epoch.hosts(), &mut copies)
            ),
            maybe(
                !journaled,
                timed(
                    m,
                    lane,
                    "journal",
                    self.write_journal(epoch, &w.found, w.kept)
                )
            )
        );
        self.copied.extend(&copies.relays);
        self.hosts.extend(&copies.hosts);
        for (table, n) in [
            ("relays", copies.relays.len()),
            ("hosts", copies.hosts.len()),
        ] {
            *w.done.entry(table).or_default() += count(n);
        }
        copied?;
        if let Some(journal) = journal {
            w.journal = journal?;
        }
        // A body with no `by_arrival` row would never be on the walk by arrival (docs/spec/data.md#locators). Neither
        // waits for the other: the number is open until the epoch is acknowledged, and after a crash the journal row gives the
        // rows of the stored bodies before the number is released.
        let (by_arrival, events, transitions) = tokio::join!(
            maybe(
                !w.has("by_arrival"),
                timed(
                    m,
                    lane,
                    "by_arrival",
                    self.insert_by_arrival(epoch, &w.found)
                ),
            ),
            maybe(
                !w.has("events"),
                timed(m, lane, "events", self.insert_events(epoch, &w.found)),
            ),
            maybe(
                !w.has("transitions"),
                timed(
                    m,
                    lane,
                    "transitions",
                    self.insert_chain("transitions", epoch.transitions.iter())
                )
            )
        );
        // Every outcome is kept before the first error is returned: a step that the engine acknowledged is not sent
        // again.
        let data = [
            w.step("by_arrival", by_arrival),
            w.step("events", events),
            w.step("transitions", transitions),
        ];
        data.into_iter().collect::<Result<Vec<()>, Error>>()?;
        // An epoch of an earlier process can be in the journal where no call covers it now.
        let is_behind = w.kept.is_some() && self.disk.is_one_call();
        let waits = !is_behind && epoch.rows(&w.found) > 0;
        // One call keeps no order: of what it covers a power cut can leave any part. So the bodies and the removals go onto
        // the disk before a row that speaks for them: a sighting makes an id known, and a session its window covered, so
        // nobody would ask for what the cut took (docs/spec/flow.md#one-sync).
        if waits {
            self.wait_for_disk(w, m).await?;
        }
        let at = Instant::now();
        let this: &Writer = self;
        let locator = |table: Locator, rows| {
            let run = !w.has(table.as_str());
            maybe(run, async move {
                let out = timed(m, lane, table.as_str(), this.locator_rows(table, rows)).await;
                (out, at.elapsed())
            })
        };
        let (id_index, tags, by_time, by_author) = (
            locator(
                Locator::IdIndex,
                Rows::IdIndex(id_index_rows(epoch, &w.found)),
            ),
            locator(Locator::Tags, Rows::Tags(tag_rows(epoch, &w.found))),
            locator(Locator::ByTime, Rows::ByTime(by_time_rows(epoch, &w.found))),
            locator(
                Locator::ByAuthor,
                Rows::ByAuthor(by_author_rows(epoch, &w.found)),
            ),
        );
        let (sightings, retention, checks, id_index, tags, by_time, by_author) = tokio::join!(
            maybe(
                !w.has("sightings"),
                timed(m, lane, "sightings", self.insert_sightings(epoch))
            ),
            maybe(
                !w.has("retention"),
                timed(m, lane, "retention", self.insert_retention(epoch))
            ),
            maybe(
                !w.has("checks"),
                timed(m, lane, "checks", self.insert_checks(epoch))
            ),
            id_index,
            tags,
            by_time,
            by_author
        );
        let parallel = [
            w.step("sightings", sightings),
            w.step("retention", retention),
            w.step("checks", checks),
            w.locator(Locator::IdIndex, id_index),
            w.locator(Locator::Tags, tags),
            w.locator(Locator::ByTime, by_time),
            w.locator(Locator::ByAuthor, by_author),
        ];
        parallel.into_iter().collect::<Result<Vec<()>, Error>>()?;
        // `samples` only after `sessions` is acknowledged: a stop between the two leaves final rows whose samples the
        // journal row holds, and the start writes them; never samples of a session with no final row, which the start
        // closes `interrupted` (docs/spec/flow.md#epoch, step 4).
        let sessions = maybe(
            !w.has("sessions"),
            timed(m, lane, "sessions", self.insert_sessions(epoch)),
        );
        w.step("sessions", sessions.await)?;
        let samples = maybe(
            !w.has("samples"),
            timed(
                m,
                lane,
                "samples",
                self.insert_chain("samples", epoch.samples.iter()),
            ),
        );
        w.step("samples", samples.await)?;
        // The acknowledgement says that the epoch is on the disk. A call that waits for a slow disk makes this epoch longer,
        // as a slow insert does.
        if waits {
            self.wait_for_disk(w, m).await?;
        }
        if w.kept.is_some() {
            w.ended = Some(self.disk.ended(w.since));
        }
        w.all = true;
        Ok(())
    }

    /// Every row of `w` onto the disk; after an error the next attempt sends each step again.
    async fn wait_for_disk(&mut self, w: &mut Written, m: &StoreMetrics) -> Result<(), Error> {
        let call = timed(m, self.lane.as_str(), "disk", self.disk.sync(w.since)).await;
        call.inspect_err(|_| {
            w.lost(self.disk.since());
            self.forget_copies();
        })
    }

    /// Sets the clean-stop mark on the connection of the collect lock (`chain::run` at its normal end), under the
    /// limit of the next epoch transaction: on a disk where commits take longer than 5 s, the mark commits as the
    /// epochs before it did. A writer without the lock writes none.
    pub(crate) async fn mark_clean(&self) -> Result<(), Error> {
        self.pg
            .lock()
            .await
            .mark_clean(commit_limit(&self.commits))
            .await
    }

    /// Closes every `open` session at W (`Store::w_ms`), a `neg` one, which only the bulk lane writes, at the W of that
    /// lane, 0 before any epoch, or at the `pinned` time of its relay when that is earlier, as `interrupted`: after an
    /// unclean stop nothing confirms what they read after W, and the cold rows of the relay from `pinned` on were lost
    /// (docs/spec/collect.md#start-stop-crash). A `req` or `neg` session then covers nothing; a live one covers
    /// `[started, end)`. Returns the number of sessions closed.
    pub async fn close_open_sessions(&mut self) -> Result<u64, Error> {
        let (w, (relays, times)): (Lanes<i64>, (Vec<u32>, Vec<i64>)) = {
            let mut connection = self.pg.lock().await;
            let pg = connection.client().await?;
            let w = async |lane| pg::w_ms(pg, lane).await.map_err(pg_error("read W"));
            (
                Lanes {
                    live: w(Lane::Live).await?.unwrap_or(0),
                    bulk: w(Lane::Bulk).await?.unwrap_or(0),
                },
                pinned(pg).await?.into_iter().map(|(r, t)| (r.0, t)).unzip(),
            )
        };
        let open = self.open_sessions().await?;
        if open == 0 {
            return Ok(0);
        }
        let since = self.disk.since();
        // The final row wins the merge by `ended`; at least `started`, so it never covers time before it. Its insert day is
        // that of now, which this start keeps open: the day of `ended` can be closed.
        self.ch
            .query(
                "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, ins, \
                 found, missing, remote_ids, bytes, messages, pages, rejected, unserved, tls, status) \
                 SELECT id, relay, access, method, filter, if(method = 'live', t_from, t_to), t_to, started, \
                 greatest(started, fromUnixTimestamp64Milli(least(if(method = 'neg', toInt64(?), toInt64(?)), \
                   transform(relay, CAST(? AS Array(UInt32)), CAST(? AS Array(Int64)), toInt64(?))))), ?, \
                 found, missing, remote_ids, bytes, messages, pages, rejected, unserved, tls, 'interrupted' \
                 FROM sessions FINAL WHERE status = 'open'",
            )
            .bind(w.bulk)
            .bind(w.live)
            .bind(relays)
            .bind(times)
            .bind(w.live.max(w.bulk))
            .bind(day(unix_ms(SystemTime::now())))
            .execute()
            .await
            .map_err(ch_error("close the open sessions"))?;
        // Else a later start could find them open again, and close them at a W that they never reached.
        self.disk.sync(since).await?;
        Ok(open)
    }

    /// The `pos` statement of a start (docs/spec/collect.md#live): sets the live `pos` of each relay of `relays`, and
    /// of each relay with a cursor, to the earliest of W, its `pinned` time and its `pos`, in one statement that
    /// also reads W. The gap of the stop starts where it ended the live coverage of the relay: at W, or at `pinned`
    /// when the stop lost its cold rows; an older gap that no recovery answered keeps its start. With no `batch` row
    /// of collect, or a W of 0, it writes nothing: no live row was confirmed, and no gap is asked. Runs between
    /// epochs, on the connection of the collect lock. Returns the `pos` of each relay of `relays` that has one.
    pub async fn live_gaps(&mut self, relays: &[RelayId]) -> Result<HashMap<RelayId, i64>, Error> {
        let keys = relays
            .iter()
            .map(|&r| pg::relay_key(r))
            .collect::<Result<Vec<i32>, Error>>()?;
        let mut connection = self.pg.lock().await;
        let rows = connection
            .client()
            .await?
            .query(
                "WITH w AS (SELECT (extract(epoch FROM max(w)) * 1000)::bigint AS ms FROM batch \
                            WHERE writer = 'live') \
                 INSERT INTO cursor (relay, pos) \
                 SELECT r, w.ms \
                 FROM w, (SELECT unnest($1::integer[]) UNION SELECT relay FROM cursor) AS run(r) \
                 WHERE w.ms > 0 \
                 ON CONFLICT (relay) DO UPDATE SET pos = LEAST(EXCLUDED.pos, cursor.pinned, cursor.pos) \
                 RETURNING relay, pos",
                &[&keys],
            )
            .await
            .map_err(pg_error("set the live gap starts"))?;
        let pos: HashMap<i32, i64> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
        Ok(relays
            .iter()
            .zip(&keys)
            .filter_map(|(&relay, key)| Some((relay, *pos.get(key)?)))
            .collect())
    }

    /// The number of `open` sessions, with no write: the sign of an unclean stop (docs/spec/collect.md#start-stop-crash,
    /// step 3).
    pub async fn open_sessions(&self) -> Result<u64, Error> {
        self.ch
            .query("SELECT count() FROM sessions FINAL WHERE status = 'open'")
            .fetch_one()
            .await
            .map_err(ch_error("count the open sessions"))
    }

    /// Step 1: the copy of each relay of `relays` and each host of `hosts` that has none yet, from the registry, with
    /// the hosts of those relays: the hosts first, then the relays, as the census writes them, so no row cites a host
    /// or a relay before its copy. `copied` gets each id whose insert the engine acknowledged, also when a later
    /// insert fails, so a retry does not send it again. A relay or host that the registry does not hold is `NoRelay`
    /// of that relay, or of a relay of the epoch that cites the host.
    async fn copy_registry(
        &self,
        relays: HashSet<u32>,
        hosts: HashMap<u32, u32>,
        copied: &mut Copies,
    ) -> Result<(), Error> {
        if relays.is_subset(&self.copied) && hosts.keys().all(|h| self.hosts.contains(h)) {
            return Ok(());
        }
        let (new_hosts, new_relays) = {
            let mut connection = self.pg.lock().await;
            let pg = connection.client().await?;
            registry_rows(pg, &relays, hosts, (&self.copied, &self.hosts)).await?
        };
        self.insert_chain("hosts", new_hosts.iter()).await?;
        copied.hosts.extend(new_hosts.iter().map(|h| h.id));
        self.insert_chain("relays", new_relays.iter()).await?;
        copied.relays.extend(new_relays.iter().map(|r| r.id));
        Ok(())
    }

    /// Step 1, beside the relay copies: the `epoch_journal` rows of the epoch, on the connection of the collect lock.
    /// None for an epoch with no body row and no sample. A row of another writer with this epoch number, also for an
    /// epoch that writes none, is `CollectLocked`, before any body: that writer took the lock after this one opened,
    /// and replacing or deleting its rows would lose the sightings and samples they hold.
    ///
    /// The rows of an epoch in `live_journal` went in with its number. This only asks for them: none are there once
    /// another writer has sent the epoch again.
    async fn write_journal(
        &self,
        epoch: &Epoch,
        found: &Found,
        kept: Option<Kept>,
    ) -> Result<Option<Held>, Error> {
        let journal = match kept {
            None => epoch.journal(found),
            Some(_) => None,
        };
        let mut connection = self.pg.lock().await;
        let pg = connection.client().await?;
        let own = match journal {
            None if kept.is_some() => {
                let kept = kept.map_or(epoch.number, |k| k.epoch);
                let holds = live_journal::holds(pg, kept).await;
                holds.map(|holds| holds.then_some(None))
            }
            None => {
                let absent = epoch_journal::absent(pg, epoch.number).await;
                absent.map(|absent| absent.then_some(None))
            }
            Some(journal) => {
                let held = epoch_journal::write(pg, &journal).await;
                held.map(|held| held.map(Some))
            }
        };
        // A failed request, as a failed transaction: the next try opens a new connection, which takes the lock.
        own.inspect_err(|_| connection.reset())?
            .ok_or(Error::CollectLocked)
    }

    /// Before the number and its journal row: what the store holds of the `events` keys of the `Unsure` bodies of the
    /// epoch, by the fallback read as this writer. No body of the epoch is sent yet, so a key that the read finds was
    /// written before it: the body repeats that key. A lane runs one epoch at a time, so the epoch before has written
    /// its bodies, also those of a copy that came first; the dedupe map gives a body to one lane alone. No read, and no
    /// time in the step `unsure` of `bb_store_chain_seconds`, for an epoch with no `Unsure` body.
    async fn unsure_found(&self, epoch: &Epoch, m: &StoreMetrics) -> Result<Found, Error> {
        let keys = epoch.unsure_keys();
        if keys.is_empty() {
            return Ok(Found::new());
        }
        let found = timed(
            m,
            self.lane.as_str(),
            "unsure",
            fallback::stored(&self.ch, &keys),
        )
        .await?;
        let mut found: Found = found.into_iter().map(|s| (s.id, s)).collect();
        if self.lane == Lane::Live && self.disk.is_one_call() && !found.is_empty() {
            self.leave_open_blocks(&mut found).await?;
        }
        Ok(found)
    }

    /// Takes out of `found` the bodies of an import whose block is open: a power cut can take them until its call, and then
    /// the sighting of this epoch would speak for a body that is gone. The numbers after the bodies: one that is no longer
    /// open is acknowledged or freed, both after a call. History has a call of its own before its sightings.
    async fn leave_open_blocks(&self, found: &mut Found) -> Result<(), Error> {
        let open = open_epoch::of_imports(self.pg.lock().await.client().await?).await?;
        if open.is_empty() {
            return Ok(());
        }
        let id8 = |id: &[u8; 32]| u64::from_le_bytes(prefix(id));
        let ids: Vec<[u8; 8]> = found.keys().map(prefix).collect();
        let mut theirs: HashSet<u64> = HashSet::new();
        for part in ids.chunks(fallback::BATCH) {
            let (id8s, fields) = fallback::id8s_of(part);
            let sql = format!(
                "SELECT reinterpretAsUInt64(id8) FROM by_arrival WHERE epoch IN ? AND id8 IN {id8s}"
            );
            let read = fallback::with_fields(self.ch.query(&sql).bind(&open), &fields);
            let rows: Vec<u64> = read
                .fetch_all()
                .await
                .map_err(ch_error("read the bodies of the open blocks"))?;
            theirs.extend(rows);
        }
        found.retain(|id, _| !theirs.contains(&id8(id)));
        Ok(())
    }

    /// Step 2, beside the bodies: the `by_arrival` rows, one INSERT with no deadline and no skip.
    async fn insert_by_arrival(&self, epoch: &Epoch, found: &Found) -> Result<u64, Error> {
        self.insert_chain("by_arrival", by_arrival_rows(epoch, found).iter())
            .await
    }

    /// Step 2, beside `by_arrival`: the bodies, one INSERT, of which the server makes one part for each month. A kill
    /// can leave the parts of some months: the attempt that follows, or the next start, sends or asks every body again.
    /// A row of an id in `found` is a copy with the first insert day, for the time of the insert.
    async fn insert_events(&self, epoch: &Epoch, found: &Found) -> Result<u64, Error> {
        let rows: Vec<Cow<'_, EventRow>> = epoch
            .written(found)
            .map(|b| match first_ins(&b.row, found) {
                ins if ins == b.row.ins => Cow::Borrowed(&b.row),
                ins => Cow::Owned(EventRow {
                    ins,
                    ..b.row.clone()
                }),
            })
            .collect();
        self.insert_chain("events", rows.iter().map(Cow::as_ref))
            .await
    }

    async fn insert_sightings(&self, epoch: &Epoch) -> Result<u64, Error> {
        self.insert_chain("sightings", epoch.sightings.values())
            .await
    }

    /// The `checks` rows, outside of what the table remembers of its last inserts: that is for the census epoch
    /// (docs/spec/data.md#insert-token). Else ClickHouse would compare the content, and leave out the rows that go again
    /// after a failed call for the disk.
    async fn insert_checks(&self, epoch: &Epoch) -> Result<u64, Error> {
        let rows: Vec<&CheckRecord> = epoch.checks.iter().collect();
        if rows.is_empty() {
            return Ok(0);
        }
        let ch = self
            .ch
            .clone()
            .with_setting("deduplicate_insert", "disable");
        self.chain_send(&ch, "checks", "insert checks", &rows)
            .await?;
        Ok(count(rows.len()))
    }

    /// The `retention` rows, one INSERT whose token names the epoch: `retention` is a plain `MergeTree`, and the engine
    /// skips an insert with a token that it has taken, so an epoch sent again adds no second row.
    async fn insert_retention(&self, epoch: &Epoch) -> Result<u64, Error> {
        let rows: Vec<&RetentionRecord> = epoch.retention.iter().collect();
        if rows.is_empty() {
            return Ok(0);
        }
        let ch = self.ch.clone().with_setting(
            "insert_deduplication_token",
            format!("retention:{}", epoch.number),
        );
        self.chain_send(&ch, "retention", "insert retention", &rows)
            .await?;
        Ok(count(rows.len()))
    }

    /// One locator insert of `rows` within `LOCATOR_DEADLINE`; `None` when it is skipped: the deadline passed, or the
    /// table has more than `LOCATOR_PARTS` active parts in a partition. The parts are read inside the deadline, as a
    /// slow engine makes that read slow too. An engine error is an error of the epoch, as for the other steps.
    async fn locator<T: clickhouse::RowOwned + clickhouse::RowWrite>(
        &self,
        table: Locator,
        rows: Vec<T>,
    ) -> Result<Option<u64>, Error> {
        if rows.is_empty() {
            return Ok(Some(0));
        }
        let name = table.as_str();
        let insert = async {
            let parts: u64 = self
                .ch
                .query(
                    "SELECT max(n) FROM (SELECT count() AS n FROM system.parts \
                     WHERE database = currentDatabase() AND table = ? AND active GROUP BY partition_id)",
                )
                .bind(name)
                .fetch_one()
                .await
                .map_err(ch_error(format!("read the parts of {name}")))?;
            if parts > LOCATOR_PARTS {
                return Ok(None);
            }
            // No chain id: the live writer leaves a locator insert behind at its deadline, and the next epoch's insert
            // runs beside it (docs/spec/data.md#writer-stopped, "The inserts with none").
            insert_all(&self.ch, name, rows.iter()).await.map(Some)
        };
        tokio::time::timeout(LOCATOR_DEADLINE, insert)
            .await
            .unwrap_or(Ok(None))
    }

    /// `locator` of the rows of one locator table.
    async fn locator_rows(&self, table: Locator, rows: Rows) -> Result<Option<u64>, Error> {
        match rows {
            Rows::IdIndex(r) => self.locator(table, r).await,
            Rows::Tags(r) => self.locator(table, r).await,
            Rows::ByTime(r) => self.locator(table, r).await,
            Rows::ByAuthor(r) => self.locator(table, r).await,
        }
    }

    /// One INSERT of all `rows` into `table` with its chain id (`chain_send`); none when there is no row. Returns the
    /// rows inserted.
    async fn insert_chain<'a, T: clickhouse::RowOwned + clickhouse::RowWrite>(
        &self,
        table: &'static str,
        rows: impl Iterator<Item = &'a T>,
    ) -> Result<u64, Error> {
        let rows: Vec<&T> = rows.collect();
        if rows.is_empty() {
            return Ok(0);
        }
        self.chain_send(&self.ch, table, &format!("insert {table}"), &rows)
            .await?;
        Ok(count(rows.len()))
    }

    /// One INSERT of `rows` into `table` on `ch`, the client of this writer, with the chain id of `table`
    /// (docs/spec/data.md#writer-stopped). The server lists a query until a moment after its answer (#1518), so the
    /// insert can get code 216 from this writer's own ended request with that id (#1834). When every earlier request
    /// with that id was answered, code 216 waits until the server lists the id no more (`ChainIds::unlisted`), proves
    /// the collect lock with a request on its session, and sends the insert once more, with no replace. No step cancels
    /// a query: a live insert of another writer keeps its id, this writer fails with code 216 when that insert outlasts
    /// the wait, and after the wait it sends only on a session that holds the collect lock, so a writer that lost its
    /// lock to another one goes no further.
    async fn chain_send<T: clickhouse::RowOwned + clickhouse::RowWrite>(
        &self,
        ch: &Client,
        table: &'static str,
        at: &str,
        rows: &[&T],
    ) -> Result<(), Error> {
        let answered = self.chain.sent(table);
        let e = match send(ch, table, rows, Some(self.chain.id(table))).await {
            Ok(()) => {
                self.chain.answered(table);
                return Ok(());
            }
            Err(e) => e,
        };
        if !(answered && ChainIds::held(&e) && self.chain.unlisted(&self.ch, table).await?) {
            return Err(self.chain.error(table, at, e));
        }
        let mut connection = self.pg.lock().await;
        let proof = async {
            connection
                .client()
                .await?
                .batch_execute("SELECT 1")
                .await
                .map_err(pg_error("prove the collect lock"))
        }
        .await;
        // A failed request, as a failed transaction: the next try opens a new connection, which takes the lock.
        proof.inspect_err(|_| connection.reset())?;
        drop(connection);
        send(ch, table, rows, Some(self.chain.id(table)))
            .await
            .map_err(|e| self.chain.error(table, at, e))?;
        self.chain.answered(table);
        Ok(())
    }

    async fn insert_sessions(&self, epoch: &Epoch) -> Result<u64, Error> {
        self.insert_chain("sessions", epoch.sessions.iter()).await
    }
}

/// The ids that `Writer::copy_registry` copied.
#[derive(Default)]
struct Copies {
    relays: Vec<u32>,
    hosts: Vec<u32>,
}

/// The one order of the row locks of `marked_day`: no two transactions that mark the same days wait in a cycle.
pub(crate) fn in_order<Day: Ord + Copy>(
    marks: impl IntoIterator<Item = (Locator, Day)>,
) -> Vec<(Locator, Day)> {
    let mut marks: Vec<(Locator, Day)> = marks.into_iter().collect();
    marks.sort_unstable_by_key(|&(table, ins)| (ins, table.as_str()));
    marks
}

/// The output of `f` when `run`, else `None` and `f` never runs.
async fn maybe<F: Future>(run: bool, f: F) -> Option<F::Output> {
    if run { Some(f.await) } else { None }
}

/// A registry network name as a `Network`; `None` for a name that is none (`import`).
fn network(name: &str) -> Option<Network> {
    Network::deserialize(name.into_deserializer())
        .map_err(|_: serde::de::value::Error| ())
        .ok()
}

/// The parts of `held`, `AT_ONCE` in memory at a time.
fn in_turns(held: &Held) -> impl Iterator<Item = Range<usize>> + use<> {
    let parts = held.parts();
    let turn = epoch_journal::AT_ONCE;
    (0..parts)
        .step_by(turn)
        .map(move |from| from..parts.min(from + turn))
}

/// The `events` keys of `row`, each once.
fn journal_keys(row: &Journal) -> Vec<Key> {
    let keys: BTreeSet<Key> = row.entries.iter().map(entry_key).collect();
    keys.into_iter().collect()
}

/// The `events` key of a journal entry.
fn entry_key(e: &Entry) -> Key {
    Key {
        kind: Kind(e.kind),
        pubkey: PubKey(e.pubkey),
        created_at: e.created_at,
        id: EventId(e.id),
    }
}

/// The sessions of `samples` that have a final row in `sessions`, as `(relay, id)`: a row of any status but `open`.
/// One read per `FINALS_READ` sessions; none for no sample.
async fn final_rows(ch: &Client, samples: &[Sample]) -> Result<HashSet<(u32, u64)>, Error> {
    let asked: BTreeSet<(u32, u64)> = samples.iter().map(|s| (s.relay, s.session)).collect();
    let asked: Vec<(u32, u64)> = asked.into_iter().collect();
    let mut finals = HashSet::new();
    for part in asked.chunks(FINALS_READ) {
        let rows: Vec<(u32, u64)> = ch
            .query("SELECT DISTINCT relay, id FROM sessions WHERE (relay, id) IN ? AND status != 'open'")
            .bind(part)
            .fetch_all()
            .await
            .map_err(ch_error("read the final rows of the journaled samples"))?;
        finals.extend(rows);
    }
    Ok(finals)
}

/// One INSERT of all `rows` into `table`, with no query id; none when there is no row. Returns the rows inserted.
async fn insert_all<'a, T: clickhouse::RowOwned + clickhouse::RowWrite>(
    ch: &Client,
    table: &'static str,
    rows: impl Iterator<Item = &'a T>,
) -> Result<u64, Error> {
    let rows: Vec<&T> = rows.collect();
    if rows.is_empty() {
        return Ok(0);
    }
    send(ch, table, &rows, None)
        .await
        .map_err(ch_error(format!("insert {table}")))?;
    Ok(count(rows.len()))
}

/// One INSERT of `rows` into `table`, with the query id `id` when there is one.
async fn send<T: clickhouse::RowOwned + clickhouse::RowWrite>(
    ch: &Client,
    table: &'static str,
    rows: &[&T],
    id: Option<String>,
) -> Result<(), clickhouse::error::Error> {
    let id = id.as_deref().map(|id| ("query_id", id));
    ch.insert::<T>(table, rows, id.as_slice()).await
}

/// `ch` for the inserts of a writer of bodies. Each insert is acknowledged after its part is on disk, never from a buffer
/// (docs/spec/flow.md#epoch). ClickHouse refuses an insert into more than 100 partitions by default, and an epoch has no
/// bound on its months: one relay can send valid events of every month in one epoch, and the chain would send it again
/// for ever. `sightings` and `events` have at most 242 partitions (docs/spec/data.md#partitions).
fn insert_client(ch: Client) -> Client {
    ch.with_setting("async_insert", "0")
        .with_setting("max_partitions_per_insert_block", "0")
}

/// The relays and the hosts that have a copy on the disk of ClickHouse. One whose copy is in doubt gets another with the
/// next row that cites it.
async fn copied_ids(ch: &Client) -> Result<(HashSet<u32>, HashSet<u32>), Error> {
    let ids = async |table: &str| -> Result<HashSet<u32>, Error> {
        let ids: Vec<u32> = ch
            .query(&format!(
                "SELECT DISTINCT id FROM {table} WHERE NOT {DOUBT}"
            ))
            .fetch_all()
            .await
            .map_err(ch_error(format!("read the {table} copies")))?;
        Ok(ids.into_iter().collect())
    };
    Ok((ids("relays").await?, ids("hosts").await?))
}

/// The registry rows, for their copies, of the relays of `relays` and the hosts of `hosts` (each with a relay that
/// cites it) that are not in `copied` (relays, hosts), with the hosts of those relays. A relay or host that the registry
/// does not hold is `NoRelay` of that relay, or of a relay that cites the host.
async fn registry_rows(
    pg: &tokio_postgres::Client,
    relays: &HashSet<u32>,
    hosts: HashMap<u32, u32>,
    copied: (&HashSet<u32>, &HashSet<u32>),
) -> Result<(Vec<HostRecord>, Vec<RelayRow>), Error> {
    let ids = |v: &[u32]| -> Vec<i32> { v.iter().filter_map(|r| i32::try_from(*r).ok()).collect() };
    let mut missing: Vec<u32> = relays.difference(copied.0).copied().collect();
    missing.sort_unstable();
    let mut new_relays: Vec<RelayRow> = Vec::new();
    if !missing.is_empty() {
        let rows = pg
            .query(
                "SELECT r.id, r.url, r.network, coalesce(r.host, 0), r.norm_version, r.secret_path, \
                 floor(extract(epoch FROM r.discovered_at) * 1000)::bigint, r.discovered_source \
                 FROM relay r WHERE r.id = ANY($1) ORDER BY r.id",
                &[&ids(&missing)],
            )
            .await
            .map_err(pg_error("read the registry rows of new relays"))?;
        new_relays = rows
            .iter()
            .map(|r| RelayRow {
                id: u32::try_from(r.get::<_, i32>(0)).unwrap_or(0),
                url: r.get(1),
                network: network_value(network(r.get(2))),
                host: u32::try_from(r.get::<_, i32>(3)).unwrap_or(0),
                norm_version: u8::try_from(r.get::<_, i16>(4)).unwrap_or(0),
                secret_path: u8::from(r.get::<_, bool>(5)),
                discovered_at: r.get(6),
                discovered_source: r.get(7),
            })
            .collect();
        let found: HashSet<u32> = new_relays.iter().map(|r| r.id).collect();
        if let Some(&relay) = missing.iter().find(|id| !found.contains(id)) {
            return Err(Error::NoRelay { relay });
        }
    }
    // Each host to copy, with a relay that cites it; an import pseudo relay has no host.
    let mut cited: BTreeMap<u32, u32> = hosts.into_iter().collect();
    cited.extend(
        new_relays
            .iter()
            .filter(|r| r.host != 0)
            .map(|r| (r.host, r.id)),
    );
    cited.retain(|h, _| !copied.1.contains(h));
    if cited.is_empty() {
        return Ok((Vec::new(), new_relays));
    }
    let wanted: Vec<u32> = cited.keys().copied().collect();
    let rows = pg
        .query(
            "SELECT id, name, network FROM host WHERE id = ANY($1) ORDER BY id",
            &[&ids(&wanted)],
        )
        .await
        .map_err(pg_error("read the registry rows of new hosts"))?;
    let new_hosts: Vec<HostRecord> = rows
        .iter()
        .map(|r| HostRecord {
            id: u32::try_from(r.get::<_, i32>(0)).unwrap_or(0),
            name: r.get(1),
            network: network_value(network(r.get(2))),
        })
        .collect();
    if let Some((_, &relay)) = cited
        .iter()
        .find(|(h, _)| !new_hosts.iter().any(|c| c.id == **h))
    {
        return Err(Error::NoRelay { relay });
    }
    Ok((new_hosts, new_relays))
}

/// The insert day of `row`: of an id in `found`, the day of its first body (docs/spec/data.md#events, "`ins` of a stored
/// id").
fn first_ins(row: &EventRow, found: &Found) -> u16 {
    found.get(&row.id).map_or(row.ins, |s| s.ins)
}

/// The `id_index` row of each body row (docs/spec/data.md#locators): every level.
fn id_index_rows(epoch: &Epoch, found: &Found) -> Vec<IdIndexRow> {
    epoch
        .written(found)
        .map(|b| &b.row)
        .map(|b| IdIndexRow {
            id8: prefix(&b.id),
            created_at: b.created_at,
            kind: b.kind,
            pk4: prefix(&b.pubkey),
        })
        .collect()
}

/// The `by_arrival` row of each body row, under the number of the epoch: every level (docs/spec/data.md#locators).
fn by_arrival_rows(epoch: &Epoch, found: &Found) -> Vec<ByArrivalRow> {
    epoch
        .written(found)
        .map(|b| {
            let b = &b.row;
            by_arrival_row(epoch.number, &b.id, b.kind, b.created_at, &b.pubkey)
        })
        .collect()
}

fn by_arrival_row(
    epoch: u64,
    id: &[u8; 32],
    kind: u16,
    created_at: u64,
    pubkey: &[u8; 32],
) -> ByArrivalRow {
    ByArrivalRow {
        epoch,
        id8: prefix(id),
        kind,
        created_at,
        pk4: prefix(pubkey),
    }
}

/// The `by_time` row of each body row: every level (docs/spec/data.md#locators).
fn by_time_rows(epoch: &Epoch, found: &Found) -> Vec<ByTimeRow> {
    epoch
        .written(found)
        .map(|b| ByTimeRow {
            kind: b.row.kind,
            created_at: b.row.created_at,
            id8: prefix(&b.row.id),
            pk4: prefix(&b.row.pubkey),
        })
        .collect()
}

/// The `by_author` row of each body row: every level.
fn by_author_rows(epoch: &Epoch, found: &Found) -> Vec<ByAuthorRow> {
    epoch
        .written(found)
        .map(|b| ByAuthorRow {
            pk8: prefix(&b.row.pubkey),
            created_at: b.row.created_at,
            kind: b.row.kind,
            id8: prefix(&b.row.id),
        })
        .collect()
}

/// The rows of one locator insert.
enum Rows {
    IdIndex(Vec<IdIndexRow>),
    Tags(Vec<TagRow>),
    ByTime(Vec<ByTimeRow>),
    ByAuthor(Vec<ByAuthorRow>),
}

/// The `tags` rows: the single-letter tags with a value that each body row keeps.
fn tag_rows(epoch: &Epoch, found: &Found) -> Vec<TagRow> {
    epoch
        .written(found)
        .map(|b| &b.row)
        .flat_map(|b| {
            b.tags.iter().filter_map(move |t| match t.as_slice() {
                [name, value, ..] if is_single_letter(name) => Some(TagRow {
                    name: [name.as_bytes()[0]],
                    value: value.clone(),
                    created_at: b.created_at,
                    kind: b.kind,
                    pk4: prefix(&b.pubkey),
                    id4: prefix(&b.id),
                }),
                _ => None,
            })
        })
        .collect()
}

/// The `pinned` time of each cursor that has one.
async fn pinned(pg: &tokio_postgres::Client) -> Result<HashMap<RelayId, i64>, Error> {
    let rows = pg
        .query(
            "SELECT relay, pinned FROM cursor WHERE pinned IS NOT NULL",
            &[],
        )
        .await
        .map_err(pg_error("read the pinned times"))?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                RelayId(u32::try_from(r.get::<_, i32>(0)).unwrap_or(0)),
                r.get(1),
            )
        })
        .collect())
}

/// The time limit of the next epoch transaction after the transaction times `commits` (docs/spec/flow.md#commit-limit):
/// `COMMIT_FACTOR` × their p99 (the nearest rank), between `COMMIT_FLOOR` and `COMMIT_CEILING`. Under 100 times the
/// p99 is the slowest one, so one transaction that did not answer raises the limit of the next at once: with a fixed
/// limit, a disk on which each commit takes longer would never confirm an epoch. A whole number of milliseconds,
/// rounded up: PostgreSQL takes its `statement_timeout` in milliseconds, and it must not end a statement before the
/// writer's own wait ends (`commit_time`).
fn commit_limit(commits: &VecDeque<Duration>) -> Duration {
    let limit = (crate::governor::nearest_rank(commits, 99) * COMMIT_FACTOR)
        .clamp(COMMIT_FLOOR, COMMIT_CEILING);
    Duration::from_millis(u64::try_from(limit.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX))
}

/// The time that an attempt of the epoch transaction under `limit`, which ended after `took`, adds to the times of
/// `commit_limit`: `took` if it committed; the limit if it ended without a commit at or past the limit; none if it
/// failed earlier, which tells nothing of the time of a commit. The writer's wait and PostgreSQL's `statement_timeout`
/// both run to the limit, and either can reach the writer first: the error of the server (57014) comes after the
/// limit too, because the two have one limit in whole milliseconds and the writer starts its wait before the server
/// starts its statement. With a limit of 5.444921 s the server got 5,444 ms, and its error came up to 1 ms early.
fn commit_time(committed: bool, took: Duration, limit: Duration) -> Option<Duration> {
    if committed {
        Some(took)
    } else if took >= limit {
        Some(limit)
    } else {
        None
    }
}

/// Runs one step of the chain of `lane` and observes its time in `bb_store_chain_seconds{lane, step}`, also when it
/// fails.
async fn timed<F: Future>(m: &StoreMetrics, lane: &str, step: &str, f: F) -> F::Output {
    let start = Instant::now();
    let out = f.await;
    m.chain_seconds
        .get_or_create(&StepLabel {
            lane: lane.to_owned(),
            step: step.to_owned(),
        })
        .observe(start.elapsed().as_secs_f64());
    out
}

#[derive(Clone, Debug, clickhouse::Row, Serialize, Deserialize)]
struct EventRow {
    kind: u16,
    pubkey: [u8; 32],
    created_at: u64,
    id: [u8; 32],
    #[serde(serialize_with = "fixed", deserialize_with = "live::fixed")]
    sig: [u8; 64],
    tags: Vec<Vec<String>>,
    content: String,
    content_len: u32,
    level: i8,
    ins: u16,
}

impl EventRow {
    fn key(&self) -> Key {
        Key {
            kind: Kind(self.kind),
            pubkey: PubKey(self.pubkey),
            created_at: self.created_at,
            id: EventId(self.id),
        }
    }
}

#[derive(Clone, Debug, clickhouse::Row, Serialize, Deserialize)]
struct SightingRow {
    created_at: u64,
    id: [u8; 32],
    relay: u32,
    method: i8,
    src: u16,
    first_seen: i64,
    ins: u16,
    kind: u16,
}

#[derive(Clone, Debug, clickhouse::Row, Serialize, Deserialize)]
struct SessionRecord {
    id: u64,
    relay: u32,
    access: i8,
    method: i8,
    filter: String,
    t_from: u64,
    t_to: u64,
    started: i64,
    ended: i64,
    /// 0 until the seal.
    ins: u16,
    found: u64,
    missing: u64,
    remote_ids: u64,
    bytes: u64,
    messages: u64,
    pages: u32,
    rejected: Vec<(String, u32)>,
    unserved: Vec<[u8; 32]>,
    tls: i8,
    status: i8,
    compared: u64,
    missing_known: u64,
}

impl From<SessionRow> for SessionRecord {
    fn from(s: SessionRow) -> SessionRecord {
        // The written window is what the session covers: nothing for a refusal, a violation, an inconsistency, and
        // for a `neg` session that neither ended `ok` nor was cut, which ends `no_credit` with the stretch that it
        // finished. Unserved ids do not take that window: collect already made a session with too many of them a
        // `violation` (docs/spec/collect.md#nip77).
        let nothing = s.status != Status::Open
            && (s.status.covers_nothing()
                || (s.method == SessionMethod::Neg
                    && !matches!(s.status, Status::Ok | Status::NoCredit)));
        SessionRecord {
            id: s.id.0,
            relay: s.relay.0,
            access: access_value(s.access),
            method: match s.method {
                SessionMethod::Live => 1,
                SessionMethod::Req => 2,
                SessionMethod::Neg => 3,
            },
            filter: s.filter,
            t_from: if nothing { s.t_to } else { s.t_from },
            t_to: s.t_to,
            started: s.started_ms,
            ended: s.ended_ms,
            ins: 0,
            found: s.found,
            missing: s.missing,
            remote_ids: s.remote_ids,
            bytes: s.bytes,
            messages: s.messages,
            pages: s.pages,
            rejected: s.rejected,
            unserved: s.unserved.into_iter().map(|id| id.0).collect(),
            tls: i8::from(s.tls),
            // The eleven stored numbers are 0 to 10.
            status: i8::try_from(u8::from(s.status)).unwrap_or(i8::MAX),
            compared: s.compared,
            missing_known: s.missing_known,
        }
    }
}

impl SessionRecord {
    /// The row as the coverage of its relay takes it (`coverage::History`); `None`: it is open.
    fn closed(&self) -> Option<Closed> {
        let note: coverage::Note = serde_json::from_str(&self.filter).unwrap_or_default();
        coverage::Row {
            id: self.id,
            relay: self.relay,
            of_method: self.method,
            of_status: self.status,
            revisit: note.revisit,
            present: note.present,
            sync: note.sync,
            retry: note.retry,
            since: note.since,
            t_from: self.t_from,
            t_to: self.t_to,
            started_ms: self.started,
            ended_ms: self.ended,
            found: self.found,
            bytes: self.bytes,
            missing: self.missing,
        }
        .closed()
    }
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct RelayRow {
    id: u32,
    url: String,
    network: i8,
    host: u32,
    norm_version: u8,
    secret_path: u8,
    discovered_at: i64,
    discovered_source: String,
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct IdIndexRow {
    id8: [u8; 8],
    created_at: u64,
    kind: u16,
    pk4: [u8; 4],
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct ByArrivalRow {
    epoch: u64,
    id8: [u8; 8],
    kind: u16,
    created_at: u64,
    pk4: [u8; 4],
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct ByTimeRow {
    kind: u16,
    created_at: u64,
    id8: [u8; 8],
    pk4: [u8; 4],
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct ByAuthorRow {
    pk8: [u8; 8],
    created_at: u64,
    kind: u16,
    id8: [u8; 8],
}

#[derive(Clone, Debug, clickhouse::Row, Serialize)]
struct TagRow {
    name: [u8; 1],
    value: String,
    created_at: u64,
    kind: u16,
    pk4: [u8; 4],
    id4: [u8; 4],
}

/// A `FixedString(N)` is a tuple of N bytes for the RowBinary serializer; serde derives it only up to 32 bytes.
fn fixed<S: Serializer, const N: usize>(bytes: &[u8; N], s: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeTuple;
    let mut t = s.serialize_tuple(N)?;
    for b in bytes {
        t.serialize_element(b)?;
    }
    t.end()
}

fn prefix<const N: usize>(bytes: &[u8; 32]) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(&bytes[..N]);
    out
}

/// NIP-01 indexes the tags whose name is one letter, a to z or A to Z.
fn is_single_letter(name: &str) -> bool {
    name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic()
}

/// The stored number of a level: meta 10, lean 20, full 30; `skip` stores nothing.
pub(crate) fn level_value(level: Level) -> Option<i8> {
    match level {
        Level::Full => Some(30),
        Level::Lean => Some(20),
        Level::Meta => Some(10),
        Level::Skip => None,
    }
}

/// The stored number of an access.
fn access_value(access: Access) -> i8 {
    match access {
        Access::Anon => 1,
        Access::Auth => 2,
    }
}

/// The `method` of the sightings that an authenticated session gave.
pub(crate) const AUTHENTICATED: [i8; 3] = [
    sighting_method(Method::Live, Access::Auth),
    sighting_method(Method::Req, Access::Auth),
    sighting_method(Method::Neg, Access::Auth),
];

/// The methods of the sightings that a read for a session of `access` leaves out: what a relay gave behind AUTH alone
/// (docs/spec/collect.md#auth) is no id that a session with no key has to find.
pub(crate) const fn unseen(access: Access) -> &'static [i8] {
    match access {
        Access::Anon => &AUTHENTICATED,
        Access::Auth => &[],
    }
}

/// The `method` of a sighting: what a relay gave only behind AUTH stays apart (docs/spec/data.md#sightings).
const fn sighting_method(m: Method, access: Access) -> i8 {
    match (m, access) {
        (Method::Live, Access::Anon) => 1,
        (Method::Req, Access::Anon) => 2,
        (Method::Neg, Access::Anon) => 3,
        (Method::Import, _) => 4,
        (Method::Live, Access::Auth) => 5,
        (Method::Req, Access::Auth) => 6,
        (Method::Neg, Access::Auth) => 7,
    }
}

fn content_len(e: &Event) -> u32 {
    u32::try_from(e.content.len()).unwrap_or(u32::MAX)
}

/// The bytes of a body row that the epoch bound counts: the fixed columns, the content and the tag values.
fn row_bytes(r: &EventRow) -> usize {
    200 + r.content.len() + r.tags.iter().flatten().map(String::len).sum::<usize>()
}

/// The value of a network in the `network` enum of `relays` (docs/spec/data.md); `None`, a registry name that is no
/// `Network`, is 5, `import`.
fn network_value(network: Option<Network>) -> i8 {
    match network {
        Some(Network::Clearnet) => 1,
        Some(Network::Tor) => 2,
        Some(Network::I2p) => 3,
        Some(Network::Loki) => 4,
        None => 5,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::time::Duration;

    use super::{commit_limit, commit_time};

    // Property: the limit of the next epoch transaction is 3 x the nearest-rank p99 of the last transaction times,
    // within 5 s and 60 s: 5 s with no time; one transaction that did not answer in 5 s gives 15 s, then 45 s, then the
    // 60 s that a hung server never passes; among 100 times the slowest one alone does not move it, two do.
    // Source of truth: the nearest-rank definition (for 100 values the 99th) and docs/spec/flow.md#commit-limit, by hand.
    #[test]
    fn commit_limit_cases() {
        let times = |parts: &[(usize, u64)]| -> VecDeque<Duration> {
            parts
                .iter()
                .flat_map(|&(n, ms)| std::iter::repeat_n(Duration::from_millis(ms), n))
                .collect()
        };
        // (transaction times, limit in ms)
        let cases: [(VecDeque<Duration>, u64); 10] = [
            (times(&[]), 5_000),
            (times(&[(1, 8)]), 5_000),
            (times(&[(1, 1_666)]), 5_000),
            (times(&[(1, 2_000)]), 6_000),
            (times(&[(1, 5_000)]), 15_000),
            (times(&[(1, 5_000), (1, 15_000)]), 45_000),
            (times(&[(1, 5_000), (1, 15_000), (1, 45_000)]), 60_000),
            (times(&[(50, 10), (1, 7_000)]), 21_000),
            (times(&[(99, 10), (1, 20_000)]), 5_000),
            (times(&[(98, 10), (2, 20_000)]), 60_000),
        ];
        for (commits, want) in cases {
            assert_eq!(
                commit_limit(&commits),
                Duration::from_millis(want),
                "{commits:?}"
            );
        }
        // A committed time is not a whole number of ms: the limit is, rounded up, never under 3 x the time, and
        // within 5 s and 60 s as before. (the slowest time in ns, 3 x it in ns by hand, the limit in ms)
        let part: [(u64, u64, u64); 6] = [
            (1_814_973_667, 5_444_921_001, 5_445),
            (1_666_666_667, 5_000_000_001, 5_001),
            (1_666_666_666, 4_999_999_998, 5_000),
            (2_000_000_000, 6_000_000_000, 6_000),
            (19_999_999_999, 59_999_999_997, 60_000),
            (20_000_000_001, 60_000_000_003, 60_000),
        ];
        for (slowest, three, want) in part {
            let limit = commit_limit(&VecDeque::from([Duration::from_nanos(slowest)]));
            assert_eq!(limit, Duration::from_millis(want), "{slowest} ns");
            assert!(
                limit >= Duration::from_nanos(three).min(Duration::from_secs(60)),
                "{slowest} ns"
            );
        }
    }

    // Property: an attempt of the epoch transaction adds its time if it committed, also just past the limit (the wait
    // reads the transaction first); the limit if it ended without a commit at or past the limit, whether the writer's
    // wait ended it or PostgreSQL's `statement_timeout` (57014), which reaches the writer after the limit; nothing if
    // it failed before the limit (a cancel by hand, a lost backend). Source of truth: docs/spec/flow.md#commit-limit,
    // by hand per case; the 57014 case is the input of the review of PR #1908: the server's error came before the
    // writer's wait in 1 of 10 runs, and the limit stayed 5 s.
    #[test]
    fn commit_time_cases() {
        // (committed, took in ms, limit in ms, the time added in ms)
        let cases: [(bool, u64, u64, Option<u64>); 7] = [
            (true, 120, 5_000, Some(120)),
            (true, 5_003, 5_000, Some(5_003)),
            (false, 5_000, 5_000, Some(5_000)),
            (false, 5_004, 5_000, Some(5_000)),
            (false, 15_001, 15_000, Some(15_000)),
            (false, 4_999, 5_000, None),
            (false, 30, 5_000, None),
        ];
        let ms = Duration::from_millis;
        for (committed, took, limit, want) in cases {
            assert_eq!(
                commit_time(committed, ms(took), ms(limit)),
                want.map(ms),
                "committed {committed}, {took} ms of {limit} ms"
            );
        }
    }

    // Property: on a server where every epoch transaction needs a fixed time, the epoch confirms once the limit adapts:
    // 7 s at the second attempt (5 s, then 15 s), 20 s at the third (45 s), 50 s at the fourth (60 s); one that needs
    // over 60 s never confirms, and the limit stays 60 s. The same after commits whose times are not whole ms (a disk
    // that was slow, then slower): 1.814973667 s gives 5.445 s, and the 7 s transaction confirms at the second attempt
    // (16.335 s). An attempt that does not commit in its limit ends at it, by the writer's wait or by PostgreSQL's
    // `statement_timeout`: the limit in whole ms as `pg::commit_epoch` sends it, and its error 0.6 ms later (the round
    // trips before the statement and the way back, measured in the review of PR #1908). The same attempts either way.
    // Before the fixes of that review, an attempt that PostgreSQL ended added no time: the 7 s server never confirmed
    // when its error came first (round 1), then only after the 1.814973667 s commit, whose limit of 5.444921001 s
    // PostgreSQL got as 5,444 ms (round 2: the time lost in 6 of 20 runs on the engines). Source of truth:
    // docs/spec/flow.md#commit-limit ("one transaction that did not answer in 5 s gives the next one 15 s, then 45 s,
    // then 60 s"), by hand per case.
    #[test]
    fn slow_commits_confirm_once_the_limit_adapts() {
        let ms = Duration::from_millis;
        // The attempt, of at most 10, at which a transaction that needs `need` confirms after the commits `before`,
        // and the limit after it.
        let attempts = |before: &[u64], need: Duration, server_first: bool| {
            let mut commits: VecDeque<Duration> =
                before.iter().copied().map(Duration::from_nanos).collect();
            for attempt in 1..=10 {
                let limit = commit_limit(&commits);
                let committed = need < limit;
                let statement_timeout = ms(u64::try_from(limit.as_millis()).unwrap());
                let took = match (committed, server_first) {
                    (true, _) => need,
                    (false, true) => statement_timeout + Duration::from_micros(600),
                    (false, false) => limit,
                };
                commits.extend(commit_time(committed, took, limit));
                if committed {
                    return (Some(attempt), commit_limit(&commits));
                }
            }
            (None, commit_limit(&commits))
        };
        // (the times in ns of the commits before, the time a transaction then needs in ms, the attempt that
        // confirms, the limit after it in ms)
        let cases: [(&[u64], u64, Option<u32>, u64); 7] = [
            (&[], 100, Some(1), 5_000),
            (&[], 7_000, Some(2), 21_000),
            (&[], 20_000, Some(3), 60_000),
            (&[], 50_000, Some(4), 60_000),
            (&[], 70_000, None, 60_000),
            (&[1_814_973_667], 7_000, Some(2), 21_000),
            (&[1_814_973_667], 20_000, Some(3), 60_000),
        ];
        for (before, need, attempt, limit) in cases {
            for server_first in [false, true] {
                assert_eq!(
                    attempts(before, ms(need), server_first),
                    (attempt, ms(limit)),
                    "{before:?} ns, then {need} ms, PostgreSQL first: {server_first}"
                );
            }
        }
    }
}
