//! The rows of `copy_changes` and of `readings`: what a relay has and since when, and what was asked of it. A copy
//! vanished only where a reading looked, so such a row goes out with its reading, never alone.

use bigbrotr_core::keep::{Rule, pubkey8};
use bigbrotr_core::reading::{self, End, Reason};
use bigbrotr_core::{Access, EventId, Kind, KindRuns, Method, PubKey, RelayId, Window};
use serde::{Deserialize, Serialize};

use super::day;
use crate::Error;

/// A copy of an event appeared on a relay, vanished, or appeared again. Whose relay it is, and if it took auth, says the
/// reading that noticed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresenceChange {
    pub created_at: u64,
    pub id: EventId,
    pub kind: Kind,
    /// Who signed the event; `None`: only its id was at hand.
    pub pubkey: Option<PubKey>,
    /// 0: it appeared; each change after it adds one, so an odd number says that it vanished.
    pub seq: u16,
    /// `Neg`, of a copy that is there: the relay announced it and was not asked for it, or did not serve it.
    pub method: Method,
    pub noticed_ms: i64,
}

/// One reading of a relay as far as it got; the row of a later moment replaces it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub relay: RelayId,
    pub started_ms: i64,
    pub ended_ms: i64,
    pub of: What,
    pub access: Access,
    /// The kinds that were asked.
    pub kinds: KindRuns,
    /// The events of the answers.
    pub received: u64,
    /// Those that are not stored, by reason.
    pub rejected: Vec<(String, u32)>,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// What came from the start to the end. One that ends with the program, as it should, is `Whole`.
    Live(Stop),
    Past {
        /// The ids that the relay listed by NIP-77; `None`: it gave no list.
        listed: Option<u32>,
        /// The `created_at` that was asked.
        window: Window,
        /// All from this second up was read, and nothing below it.
        reached: u64,
        stop: Stop,
        judged: Judged,
    },
}

/// What is known of the end of a reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// None was seen: it goes on. After a kill this row stands, and is as true.
    Open,
    Short(Reason),
    Whole,
}

impl What {
    /// A reading of `window` that ended so.
    pub fn past(window: Window, end: End, listed: Option<u32>, judged: Judged) -> What {
        What::Past {
            listed,
            window,
            reached: end.read(window).t_from,
            stop: match end {
                End::Short { reason, .. } => Stop::Short(reason),
                End::Complete => Stop::Whole,
            },
            judged,
        }
    }
}

/// What a reading of the past found of the copies that were known, or announced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Judged {
    /// The seconds with more events than the relay shows, or than we compare: of these the reading says nothing.
    pub unread: Vec<u64>,
    /// The known copies that it found again, or gone.
    pub compared: u64,
    /// Announced, asked for, and not served.
    pub unserved: u32,
    /// Not in the answers, and served when asked by id.
    pub served_by_id: u32,
    /// Known before, not in the answers, and without an answer by id: nothing changes for them.
    pub unanswered: u32,
}

impl Reading {
    fn proves(&self, c: &PresenceChange) -> bool {
        match &self.of {
            What::Live(_) => false,
            What::Past {
                window,
                reached,
                judged,
                ..
            } => {
                let read = Window {
                    t_from: *reached,
                    ..*window
                };
                reading::proves(read, &self.kinds, c.created_at, c.kind)
                    && !judged.unread.contains(&c.created_at)
            }
        }
    }
}

/// A reading as far as it got, with what it found gone or there again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadingRows {
    pub(super) reading: ReadingRow,
    pub(super) changes: Vec<ChangeRow>,
}

impl ReadingRows {
    /// An error for a copy that vanished where the reading did not look: it would say that a relay dropped an event when
    /// nobody asked.
    pub fn new(r: &Reading, changes: &[PresenceChange]) -> Result<ReadingRows, Error> {
        if changes.iter().any(|c| c.seq % 2 == 1 && !r.proves(c)) {
            return Err(Error::Unproved { relay: r.relay.0 });
        }
        let row = |&c: &PresenceChange| ChangeRow::new(c, r.relay, r.access);
        Ok(ReadingRows {
            reading: ReadingRow::from(r),
            changes: changes.iter().map(row).collect(),
        })
    }

    pub(crate) fn is_live(&self) -> bool {
        self.reading.looks_at == LIVE
    }

    pub(super) fn relay(&self) -> RelayId {
        RelayId(self.reading.relay_url_id)
    }

    /// Unix milliseconds: what was received up to then goes out before the reading.
    pub(super) fn ended_ms(&self) -> i64 {
        self.reading.ended_at
    }
}

/// What stands once for a key, whole from the row that came first: the day of one row beside the time of another is a change
/// that nobody noticed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(from = "(u16, i64, [u8; 8])", into = "(u16, i64, [u8; 8])")]
pub(super) struct First {
    pub(super) insert_day: u16,
    /// Unix milliseconds.
    pub(super) noticed_at: i64,
    /// The start of the pubkey; zeros: only the id was known.
    pub(super) pubkey8: [u8; 8],
}

impl From<(u16, i64, [u8; 8])> for First {
    fn from((insert_day, noticed_at, pubkey8): (u16, i64, [u8; 8])) -> First {
        First {
            insert_day,
            noticed_at,
            pubkey8,
        }
    }
}

impl From<First> for (u16, i64, [u8; 8]) {
    fn from(f: First) -> (u16, i64, [u8; 8]) {
        (f.insert_day, f.noticed_at, f.pubkey8)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, Serialize, Deserialize)]
pub(super) struct ChangeRow {
    pub(super) created_at: u64,
    pub(super) id: [u8; 32],
    pub(super) relay_url_id: u32,
    pub(super) change_number: u16,
    pub(super) method: i8,
    pub(super) with_auth: bool,
    pub(super) import_id: u16,
    pub(super) first: First,
    pub(super) kind: u16,
}

/// 9 of 10 events come by live within a minute of their `created_at`. A copy that vanished and came back sooner than that
/// counts as vanished until the next reading, an hour later at most.
const LATE_MS: i64 = 60_000;

/// What makes two rows of one epoch the same: all of the key but `created_at`, which the id holds.
pub(super) type ChangeKey = ([u8; 32], u32, u16, i8, bool);

impl ChangeRow {
    pub(super) fn key(&self) -> ChangeKey {
        (
            self.id,
            self.relay_url_id,
            self.change_number,
            self.method,
            self.with_auth,
        )
    }

    pub(super) fn access(&self) -> Access {
        Access::of_auth(self.with_auth)
    }

    /// Live brought it, `LATE_MS` or more after the event was made, and nobody compared it with the record yet.
    pub(super) fn is_heard_late(&self) -> bool {
        let made_ms = i64::try_from(self.created_at)
            .unwrap_or(i64::MAX)
            .saturating_mul(1_000);
        self.method == method_value(Method::Live)
            && self.change_number == 0
            && self.first.noticed_at.saturating_sub(made_ms) >= LATE_MS
    }
}

/// The value of `method` in the record.
fn method_value(method: Method) -> i8 {
    match method {
        Method::Live => 1,
        Method::Req => 2,
        Method::Neg => 3,
        Method::Import => 4,
    }
}

impl ChangeRow {
    pub(super) fn new(c: PresenceChange, relay: RelayId, access: Access) -> ChangeRow {
        ChangeRow {
            created_at: c.created_at,
            id: c.id.0,
            relay_url_id: relay.0,
            change_number: c.seq,
            method: method_value(c.method),
            with_auth: access == Access::Auth,
            import_id: 0,
            first: First {
                // The seal sets it.
                insert_day: day(c.noticed_ms),
                noticed_at: c.noticed_ms,
                pubkey8: c.pubkey.map_or([0; 8], |p| pubkey8(&p.0)),
            },
            kind: c.kind.0,
        }
    }
}

/// The values of `looks_at` in the record.
const LIVE: i8 = 1;
const PAST: i8 = 2;
/// The value `complete` of `outcome`.
const WHOLE: i8 = 1;

#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, Serialize, Deserialize)]
pub(super) struct ReadingRow {
    pub(super) relay_url_id: u32,
    started_at: i64,
    looks_at: i8,
    with_auth: bool,
    kinds: KindRuns,
    created_from: u64,
    created_to: u64,
    read_back_to: u64,
    incomplete_created_at: Vec<u64>,
    ended_at: i64,
    outcome: i8,
    reason: String,
    events_received: u64,
    copies_compared: u64,
    events_rejected: Vec<(String, u32)>,
    listed: Option<u32>,
    ids_not_given: u32,
    events_given_by_id: u32,
    copies_unanswered: u32,
    bytes_received: u64,
    pub(super) insert_day: u16,
}

impl ReadingRow {
    /// It says only what the record keeps. One of live asked for no time. One of the past that was stopped below the oldest
    /// time that is kept is whole above it.
    pub(super) fn obey(&mut self, rule: &Rule) {
        let asked = Window {
            t_from: self.created_from,
            t_to: self.created_to,
        };
        let (kinds, asked) = match self.looks_at {
            LIVE => (self.kinds.within(rule.kinds().kept()), asked),
            _ => rule.read(&self.kinds, asked),
        };
        self.kinds = kinds;
        self.created_from = asked.t_from;
        self.read_back_to = self.read_back_to.max(asked.t_from);
        if self.looks_at == PAST && self.read_back_to == asked.t_from {
            (self.outcome, self.reason) = (WHOLE, String::new());
        }
    }
}

impl From<&Reading> for ReadingRow {
    fn from(r: &Reading) -> ReadingRow {
        let (looks_at, listed, asked, reached, stop, judged) = match r.of.clone() {
            What::Live(stop) => (LIVE, None, Window::EMPTY, 0, stop, Judged::default()),
            What::Past {
                listed,
                window,
                reached,
                stop,
                judged,
            } => {
                // One that got to its end is whole, whatever stopped it there.
                let is_whole = reached <= window.t_from;
                let stop = if is_whole { Stop::Whole } else { stop };
                (PAST, listed, window, reached, stop, judged)
            }
        };
        let (outcome, reason) = match stop {
            Stop::Whole => (WHOLE, String::new()),
            Stop::Short(why) if why.is_refusal() => (3, why.word()),
            Stop::Short(why) => (2, why.word()),
            Stop::Open => (4, String::new()),
        };
        ReadingRow {
            relay_url_id: r.relay.0,
            started_at: r.started_ms,
            looks_at,
            with_auth: r.access == Access::Auth,
            kinds: r.kinds.clone(),
            created_from: asked.t_from,
            created_to: asked.t_to,
            read_back_to: reached,
            incomplete_created_at: judged.unread,
            ended_at: r.ended_ms,
            outcome,
            reason,
            events_received: r.received,
            copies_compared: judged.compared,
            events_rejected: r.rejected.clone(),
            listed,
            ids_not_given: judged.unserved,
            events_given_by_id: judged.served_by_id,
            copies_unanswered: judged.unanswered,
            bytes_received: r.bytes,
            insert_day: day(r.ended_ms),
        }
    }
}

/// A time of a relay that the record holds as looked at, as a writer tells it after its epoch and as a start reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Looked {
    pub relay: RelayId,
    pub access: Access,
    /// A time counts as looked at for the kinds that were asked alone.
    pub kinds: KindRuns,
    pub at: LookedAt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookedAt {
    /// Live heard what came between the two, Unix milliseconds.
    Heard { from_ms: i64, until_ms: i64 },
    /// A reading between the last two read this `created_at`, and the relay listed `not_given` events of it that it was
    /// asked for and did not give.
    Read {
        window: Window,
        started_ms: i64,
        ended_ms: i64,
        not_given: u32,
    },
}

impl ReadingRow {
    pub(super) fn looked(&self) -> Looked {
        Looked {
            relay: RelayId(self.relay_url_id),
            access: Access::of_auth(self.with_auth),
            kinds: self.kinds.clone(),
            at: if self.looks_at == LIVE {
                LookedAt::Heard {
                    from_ms: self.started_at,
                    until_ms: self.ended_at,
                }
            } else {
                LookedAt::Read {
                    window: Window {
                        t_from: self.read_back_to,
                        t_to: self.created_to,
                    },
                    started_ms: self.started_at,
                    ended_ms: self.ended_at,
                    not_given: self.ids_not_given,
                }
            },
        }
    }
}

#[cfg(test)]
mod tests;
