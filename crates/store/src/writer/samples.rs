//! The `samples` rows: one per id that a spot check asked (docs/spec/data.md#samples). The chain writes them in the
//! step of their session's final row, after that row (docs/spec/flow.md#epoch, step 4), and the journal row of their
//! epoch holds them until the epoch is acknowledged.

use bigbrotr_core::{EventId, Kind, RelayId, SessionId};
use serde::{Deserialize, Serialize};

use crate::pg::rows::epoch_journal::Sample;

/// Why the id was asked (docs/spec/data.md#samples, `claim`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    Known,
    Announced,
    Elsewhere,
    DeletedTarget,
}

/// What the relay did with the request (docs/spec/data.md#samples, `outcome`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleOutcome {
    Served,
    NotServed,
    NotCheckable,
}

/// One `samples` row of a session. `Epoch::push_sample` takes it only beside the final row of `session`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampleRow {
    pub relay: RelayId,
    pub session: SessionId,
    pub id: EventId,
    pub created_at: u64,
    pub kind: Kind,
    pub claim: Claim,
    pub outcome: SampleOutcome,
    /// The last request for the id, in milliseconds.
    pub asked_at_ms: i64,
}

#[derive(Clone, Debug, clickhouse::Row, Serialize, Deserialize)]
pub(super) struct SampleRecord {
    relay: u32,
    session: u64,
    id: [u8; 32],
    created_at: u64,
    kind: u16,
    claim: i8,
    outcome: i8,
    asked_at: i64,
    pub(super) ins: u16,
}

impl From<SampleRow> for SampleRecord {
    fn from(s: SampleRow) -> SampleRecord {
        SampleRecord {
            relay: s.relay.0,
            session: s.session.0,
            id: s.id.0,
            created_at: s.created_at,
            kind: s.kind.0,
            claim: match s.claim {
                Claim::Known => 1,
                Claim::Announced => 2,
                Claim::Elsewhere => 3,
                Claim::DeletedTarget => 4,
            },
            outcome: match s.outcome {
                SampleOutcome::Served => 1,
                SampleOutcome::NotServed => 2,
                SampleOutcome::NotCheckable => 3,
            },
            asked_at: s.asked_at_ms,
            ins: 0,
        }
    }
}

impl SampleRecord {
    /// The row as the journal row of its epoch holds it: the stored values; its `ins` is the `ins` of that row.
    pub(super) fn journaled(&self) -> Sample {
        Sample {
            relay: self.relay,
            session: self.session,
            id: self.id,
            created_at: self.created_at,
            kind: self.kind,
            claim: self.claim,
            outcome: self.outcome,
            asked_at: self.asked_at,
        }
    }

    /// The row of a journaled sample, with the `ins` of its journal row.
    pub(super) fn of_journal(s: &Sample, ins: u16) -> SampleRecord {
        SampleRecord {
            relay: s.relay,
            session: s.session,
            id: s.id,
            created_at: s.created_at,
            kind: s.kind,
            claim: s.claim,
            outcome: s.outcome,
            asked_at: s.asked_at,
            ins,
        }
    }
}
