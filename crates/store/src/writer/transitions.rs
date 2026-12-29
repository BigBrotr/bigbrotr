//! The `transitions` and `retention` rows: what a relay stopped serving, and what it served again
//! (docs/spec/data.md#transitions). An `ok` session proves them, so they are written only in the epoch of its final
//! row.

use bigbrotr_core::doc::TransitionState;
use bigbrotr_core::{Access, EventId, RelayId, SessionId};
use serde::{Deserialize, Serialize};

/// One `transitions` row of a session: `relay` no longer has the event, or has it again. Collect sends none for a kind
/// of the restricted set (docs/spec/collect.md#restricted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition {
    pub created_at: u64,
    pub id: EventId,
    pub relay: RelayId,
    /// The start of `session`, or of the first one that it goes on for, in milliseconds.
    pub at_ms: i64,
    /// Its end.
    pub ended_ms: i64,
    pub state: TransitionState,
    pub session: SessionId,
}

/// A `retention` row of an audit session: `relay` holds nothing with a `created_at` in `[t_from, t_min)`, but of the
/// kinds `skipped`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retention {
    pub relay: RelayId,
    /// The start of `session`, in milliseconds.
    pub at_ms: i64,
    /// Its end.
    pub ended_ms: i64,
    pub session: SessionId,
    pub access: Access,
    pub t_from: u64,
    pub t_min: u64,
    /// The ids of the local set in that range that the session proves gone.
    pub n: u64,
    /// The kinds that the session did not ask or has a row of their own for, as runs `[first, last]`.
    pub skipped: Vec<(u16, u16)>,
}

#[derive(Clone, Debug, clickhouse::Row, Serialize, Deserialize)]
pub(super) struct TransitionRecord {
    pub(super) created_at: u64,
    id: [u8; 32],
    pub(super) relay: u32,
    at: i64,
    ended: i64,
    state: i8,
    pub(super) session: u64,
    /// 0 until the seal, as in `RetentionRecord`.
    pub(super) ins: u16,
}

impl From<Transition> for TransitionRecord {
    fn from(t: Transition) -> TransitionRecord {
        TransitionRecord {
            created_at: t.created_at,
            id: t.id.0,
            relay: t.relay.0,
            at: t.at_ms,
            ended: t.ended_ms,
            state: match t.state {
                TransitionState::Gone => 1,
                TransitionState::Back => 2,
            },
            session: t.session.0,
            ins: 0,
        }
    }
}

#[derive(Clone, Debug, clickhouse::Row, Serialize, Deserialize)]
pub(super) struct RetentionRecord {
    pub(super) relay: u32,
    at: i64,
    ended: i64,
    pub(super) session: u64,
    access: i8,
    t_from: u64,
    t_min: u64,
    n: u64,
    skipped: Vec<(u16, u16)>,
    pub(super) ins: u16,
}

impl From<Retention> for RetentionRecord {
    fn from(r: Retention) -> RetentionRecord {
        RetentionRecord {
            relay: r.relay.0,
            at: r.at_ms,
            ended: r.ended_ms,
            session: r.session.0,
            access: super::access_value(r.access),
            t_from: r.t_from,
            t_min: r.t_min,
            n: r.n,
            skipped: r.skipped,
            ins: 0,
        }
    }
}
