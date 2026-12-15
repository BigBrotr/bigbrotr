//! `relay` and `relay_state_log`: a change of state, health or round outcome of a relay, with its log row
//! (docs/spec/data.md#relays, docs/spec/census.md#life-cycle). The census decides the change; this writes it.

use std::time::SystemTime;

use bigbrotr_core::doc::{Health, RelayState};
use bigbrotr_core::relay_state::Outcome;
use tokio_postgres::GenericClient;
use tokio_postgres::types::{FromSql, Type};

use super::{BoxError, get};
use crate::{Error, pg_error};

/// One change, as the log row holds it. `state`, `health` and `alias_of` are the values after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub relay: i32,
    pub at: SystemTime,
    pub state: RelayState,
    pub health: Health,
    pub alias_of: Option<i32>,
    /// `None` when no round wrote the row.
    pub round_outcome: Option<Outcome>,
    /// `round`, `down-7d`, `validated`, `operator`, ... (docs/spec/data.md#relays).
    pub reason: String,
    pub round: Option<i32>,
}

fn state_word(s: RelayState) -> &'static str {
    match s {
        RelayState::Active => "active",
        RelayState::Dormant => "dormant",
        RelayState::Alias => "alias",
        RelayState::Blocked => "blocked",
    }
}

fn health_word(h: Health) -> &'static str {
    match h {
        Health::Up => "up",
        Health::Flaky => "flaky",
        Health::Down => "down",
        Health::Unknown => "unknown",
    }
}

/// A state read back: a word outside the four fails the read.
struct State(RelayState);

impl<'a> FromSql<'a> for State {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<State, BoxError> {
        let word = <&str as FromSql>::from_sql(ty, raw)?;
        [
            RelayState::Active,
            RelayState::Dormant,
            RelayState::Alias,
            RelayState::Blocked,
        ]
        .into_iter()
        .find(|s| state_word(*s) == word)
        .map(State)
        .ok_or_else(|| format!("{word} is no relay state").into())
    }

    fn accepts(ty: &Type) -> bool {
        <&str as FromSql>::accepts(ty)
    }
}

/// Writes `change` into the `relay` row (state, health, `alias_of`; `state_at` moves to `at` only when the state
/// changes) and inserts its log row, with the state before it as `from_state`. Returns that state.
///
/// One statement, so the two writes are one transaction also on a plain connection, and part of the caller's
/// transaction inside one: a failure (a log row of the same relay and time, a killed backend) leaves neither. The
/// `UPDATE` locks the relay row, so a second change of the relay at the same moment waits and logs the state that the
/// first one wrote. `Err(NoRelay)` when the registry has no such relay.
pub async fn apply(c: &impl GenericClient, change: &Change) -> Result<RelayState, Error> {
    let at = "apply a relay state change";
    let row = c
        .query_opt(
            "WITH changed AS ( \
               UPDATE relay SET state = $2, health = $3, alias_of = $4, \
                 state_at = CASE WHEN state = $2 THEN state_at ELSE $5 END \
               WHERE id = $1 RETURNING old.state AS from_state) \
             INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, alias_of, reason, round) \
             SELECT $1, $5, from_state, $2, $3, $6, $4, $7, $8 FROM changed \
             RETURNING from_state",
            &[
                &change.relay,
                &state_word(change.state),
                &health_word(change.health),
                &change.alias_of,
                &change.at,
                &change.round_outcome.map(Outcome::as_str),
                &change.reason,
                &change.round,
            ],
        )
        .await
        .map_err(pg_error(at))?;
    let Some(row) = row else {
        return Err(Error::NoRelay {
            relay: u32::try_from(change.relay).unwrap_or(0),
        });
    };
    Ok(get::<State>(&row, 0, at)?.0)
}
