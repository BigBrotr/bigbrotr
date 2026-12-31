//! The rows of `presence_changes` and of `readings`: what a relay has and since when, and what was asked of it. A copy
//! vanished only where a reading looked, so such a row goes out with its reading, never alone.

use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::{Access, EventId, Kind, Method, RelayId, Window};
use serde::{Deserialize, Serialize};

use super::{access_value, day};
use crate::Error;

/// A copy of an event appeared on a relay, vanished, or appeared again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresenceChange {
    pub created_at: u64,
    pub id: EventId,
    pub kind: Kind,
    pub relay: RelayId,
    /// 0: it appeared; each change after it adds one, so an odd number says that it vanished.
    pub seq: u16,
    pub method: Method,
    pub access: Access,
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
    /// The kinds that were asked, as runs `[first, last]`.
    pub kinds: Vec<(u16, u16)>,
    /// The events of the answers.
    pub received: u64,
    /// Those that are not stored, by reason.
    pub rejected: Vec<(String, u32)>,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    /// What came from the start to the end; `None`: it goes on, or ended with the program as it should.
    Live(Option<Reason>),
    Past {
        /// The ids were compared by NIP-77, not asked for in pages.
        by_neg: bool,
        /// The `created_at` that was asked.
        window: Window,
        end: End,
        judged: Judged,
    },
}

/// What a reading of the past found of the copies that were known, or announced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Judged {
    /// The known copies that it found again, or gone.
    pub compared: u64,
    /// Announced, asked for, and not served.
    pub unserved: u32,
    /// Not in the answers, and served when asked by id.
    pub served_by_id: u32,
}

impl Reading {
    /// Whether it looked for `c`, so that what it did not find is gone.
    fn proves(&self, c: &PresenceChange) -> bool {
        let What::Past { window, end, .. } = self.of else {
            return false;
        };
        let asked = |&(first, last): &(u16, u16)| (first..=last).contains(&c.kind.0);
        self.relay == c.relay
            && self.access == c.access
            && end.read(window).contains(c.created_at)
            && self.kinds.iter().any(asked)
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
        if let Some(c) = changes.iter().find(|c| c.seq % 2 == 1 && !r.proves(c)) {
            return Err(Error::Unproved { relay: c.relay.0 });
        }
        Ok(ReadingRows {
            reading: ReadingRow::from(r),
            changes: changes.iter().map(|&c| ChangeRow::from(c)).collect(),
        })
    }

    pub(crate) fn is_live(&self) -> bool {
        self.reading.method == 1
    }

    pub(crate) fn changes(&self) -> u64 {
        crate::count(self.changes.len())
    }

    pub(super) fn relay(&self) -> RelayId {
        RelayId(self.reading.relay)
    }

    /// Unix milliseconds: what was received up to then goes out before the reading.
    pub(super) fn ended_ms(&self) -> i64 {
        self.reading.ended_at
    }
}

#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, Serialize, Deserialize)]
pub(super) struct ChangeRow {
    pub(super) created_at: u64,
    pub(super) id: [u8; 32],
    pub(super) relay: u32,
    pub(super) seq: u16,
    pub(super) method: i8,
    pub(super) access: i8,
    pub(super) import_id: u16,
    pub(super) noticed_at: i64,
    pub(super) insert_day: u16,
    pub(super) kind: u16,
}

/// What makes two rows of one epoch the same: all of the key but `created_at`, which the id holds.
pub(super) type ChangeKey = ([u8; 32], u32, u16, i8, i8);

impl ChangeRow {
    pub(super) fn key(&self) -> ChangeKey {
        (self.id, self.relay, self.seq, self.method, self.access)
    }
}

impl From<PresenceChange> for ChangeRow {
    fn from(c: PresenceChange) -> ChangeRow {
        ChangeRow {
            created_at: c.created_at,
            id: c.id.0,
            relay: c.relay.0,
            seq: c.seq,
            method: match c.method {
                Method::Live => 1,
                Method::Req => 2,
                Method::Neg => 3,
                Method::Import => 4,
            },
            access: access_value(c.access),
            import_id: 0,
            noticed_at: c.noticed_ms,
            // The seal sets it.
            insert_day: day(c.noticed_ms),
            kind: c.kind.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, Serialize, Deserialize)]
pub(super) struct ReadingRow {
    pub(super) relay: u32,
    started_at: i64,
    method: i8,
    access: i8,
    kinds: Vec<(u16, u16)>,
    t_from: u64,
    t_to: u64,
    reached: u64,
    ended_at: i64,
    outcome: i8,
    reason: String,
    received: u64,
    compared: u64,
    rejected: Vec<(String, u32)>,
    unserved: u32,
    served_by_id: u32,
    bytes: u64,
    pub(super) insert_day: u16,
}

impl From<&Reading> for ReadingRow {
    fn from(r: &Reading) -> ReadingRow {
        let (method, asked, reached, why, judged) = match r.of {
            What::Live(why) => (1, Window::EMPTY, 0, why, Judged::default()),
            What::Past {
                by_neg,
                window,
                end,
                judged,
            } => {
                let reached = end.read(window).t_from;
                let why = match end {
                    // One that got to its end is whole, whatever stopped it there.
                    End::Short { reason, .. } if reached > window.t_from => Some(reason),
                    _ => None,
                };
                (if by_neg { 3 } else { 2 }, window, reached, why, judged)
            }
        };
        ReadingRow {
            relay: r.relay.0,
            started_at: r.started_ms,
            method,
            access: access_value(r.access),
            kinds: r.kinds.clone(),
            t_from: asked.t_from,
            t_to: asked.t_to,
            reached,
            ended_at: r.ended_ms,
            outcome: match why {
                None => 1,
                Some(why) if why.is_refusal() => 3,
                Some(_) => 2,
            },
            reason: why.map(Reason::word).unwrap_or_default(),
            received: r.received,
            compared: judged.compared,
            rejected: r.rejected.clone(),
            unserved: judged.unserved,
            served_by_id: judged.served_by_id,
            bytes: r.bytes,
            insert_day: day(r.ended_ms),
        }
    }
}

/// A time of a relay that the record holds as looked at, as a writer tells it after its epoch and as a start reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Looked {
    pub relay: RelayId,
    pub access: Access,
    pub at: LookedAt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookedAt {
    /// Live heard what came between the two, Unix milliseconds.
    Heard { from_ms: i64, until_ms: i64 },
    /// A reading that began at `started_ms` read this `created_at`.
    Read { window: Window, started_ms: i64 },
}

impl ReadingRow {
    pub(super) fn looked(&self) -> Looked {
        Looked {
            relay: RelayId(self.relay),
            access: if self.access == access_value(Access::Auth) {
                Access::Auth
            } else {
                Access::Anon
            },
            at: if self.method == 1 {
                LookedAt::Heard {
                    from_ms: self.started_at,
                    until_ms: self.ended_at,
                }
            } else {
                LookedAt::Read {
                    window: Window {
                        t_from: self.reached,
                        t_to: self.t_to,
                    },
                    started_ms: self.started_at,
                }
            },
        }
    }
}
