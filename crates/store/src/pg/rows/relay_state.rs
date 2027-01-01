//! `relay` and `relay_state_log`: a change of state, health or round outcome of a relay, with its log row
//! (docs/spec/data.md#relays, docs/spec/census.md#life-cycle), and the reads and marks of the copy of the log rows
//! (docs/spec/census.md#registry-writes). The census decides the change; this writes it.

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

pub(super) fn state_word(s: RelayState) -> &'static str {
    match s {
        RelayState::Active => "active",
        RelayState::Dormant => "dormant",
        RelayState::Alias => "alias",
        RelayState::Excluded => "excluded",
    }
}

fn health_word(h: Health) -> &'static str {
    match h {
        Health::Up => "up",
        Health::Down => "down",
        Health::Unknown => "unknown",
    }
}

/// A state read back: a word outside the four fails the read.
pub(super) struct State(pub(super) RelayState);

impl<'a> FromSql<'a> for State {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<State, BoxError> {
        let word = <&str as FromSql>::from_sql(ty, raw)?;
        [
            RelayState::Active,
            RelayState::Dormant,
            RelayState::Alias,
            RelayState::Excluded,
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

/// A change that the census judged from a read of the relay: it holds only while the row still has the state and
/// health of that read (docs/spec/census.md#registry-writes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judged {
    pub change: Change,
    /// The state and health of the row that the census judged from.
    pub from_state: RelayState,
    pub from_health: Health,
    /// The next dormant check of a relay that the change makes `dormant`; `None` keeps the column.
    pub recheck_at: Option<SystemTime>,
}

/// The outcome of one judged change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Judgement {
    /// The `relay` row and its log row are written.
    Written,
    /// The row no longer has the judged state and health, or no row has the id: nothing is written, and the census
    /// reads the relay again.
    Stale,
}

/// Writes `judged.change` into the `relay` row (state, health, `alias_of`, `recheck_at` when given; `state_at` moves
/// to `at` only when the state changes) and inserts its log row, with the state before it as `from_state`, only while
/// the row has the judged state and health. One statement, so the two writes are one transaction also on a plain
/// connection, and part of the caller's transaction inside one: a failure (a log row of the same relay and time, a
/// killed backend) leaves neither. The `UPDATE` locks the relay row: a change by another session (a `relay block`)
/// that holds the row makes it wait, and it then compares the row as that session left it, so it never writes over
/// a change that it did not judge.
pub async fn apply(c: &impl GenericClient, judged: &Judged) -> Result<Judgement, Error> {
    let change = &judged.change;
    let row = c
        .query_opt(
            "WITH changed AS ( \
               UPDATE relay_url SET state = $2, health = $3, alias_of = $4, \
                 state_at = CASE WHEN state = $2 THEN state_at ELSE $5 END, recheck_at = coalesce($9, recheck_at) \
               WHERE id = $1 AND state = $10 AND health = $11 RETURNING old.state AS from_state) \
             INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, alias_of, reason, round) \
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
                &judged.recheck_at,
                &state_word(judged.from_state),
                &health_word(judged.from_health),
            ],
        )
        .await
        .map_err(pg_error("apply a relay state change"))?;
    Ok(match row {
        Some(_) => Judgement::Written,
        None => Judgement::Stale,
    })
}

/// Sets `recheck_at` of `relay` to `at` while the row is `dormant`: the next daily check of a dormant relay
/// (docs/spec/census.md#cadence). Returns whether the row was `dormant`.
pub async fn recheck(c: &impl GenericClient, relay: i32, at: SystemTime) -> Result<bool, Error> {
    let changed = c
        .execute(
            "UPDATE relay_url SET recheck_at = $2 WHERE id = $1 AND state = 'dormant'",
            &[&relay, &at],
        )
        .await
        .map_err(pg_error("write the recheck of a dormant relay"))?;
    Ok(changed == 1)
}

/// Whether `relay` was `active` when it was blocked last.
pub async fn was_active(c: &impl GenericClient, relay: i32) -> Result<bool, Error> {
    let at = "read the state before a block";
    let row = c
        .query_opt(
            "SELECT from_state IS NOT DISTINCT FROM $2 FROM relay_state_log \
             WHERE relay_url_id = $1 AND to_state = 'excluded' ORDER BY at DESC LIMIT 1",
            &[&relay, &state_word(RelayState::Active)],
        )
        .await
        .map_err(pg_error(at))?;
    let was = row.map(|r| r.try_get(0)).transpose();
    Ok(was.map_err(pg_error(at))?.unwrap_or(false))
}

/// The time of a change of the locked row of `relay`: `now`, or 1 ms after its newest log row when that is later. So two
/// changes of one millisecond have two rows, and the last change has the newest one also after the clock went back.
pub async fn after_newest(
    c: &impl GenericClient,
    relay: i32,
    now: SystemTime,
) -> Result<SystemTime, Error> {
    let at = "read the newest log row of a relay";
    let sql = "SELECT greatest($2::timestamptz, max(at) + interval '1 ms') FROM relay_state_log WHERE relay_url_id = $1";
    let row = c.query_one(sql, &[&relay, &now]).await;
    get(&row.map_err(pg_error(at))?, 0, at)
}

/// Inserts the log row of a user transition or of an entry (`validated`, `alias-test`, `relay-block`,
/// `relay-unblock`): no round wrote it, and the health after it is `unknown` (docs/spec/data.md#relays). `alias_of`:
/// the target of a relay that enters as an alias.
pub async fn log(
    c: &impl GenericClient,
    relay: i32,
    at: SystemTime,
    from: Option<RelayState>,
    to: RelayState,
    alias_of: Option<i32>,
    reason: &str,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, alias_of, reason) \
         VALUES ($1, $2, $3, $4, 'unknown', $5, $6)",
        &[
            &relay,
            &at,
            &from.map(state_word),
            &state_word(to),
            &alias_of,
            &reason,
        ],
    )
    .await
    .map_err(pg_error("insert a relay state log row"))?;
    Ok(())
}

/// An alias decision on the row of a relay, of the census or of the user.
#[derive(Clone, Copy, Debug)]
pub struct Decided<'a> {
    pub relay: i32,
    /// `Some`: the relay is an alias of it; `None`: it is `active`.
    pub alias_of: Option<i32>,
    /// `live-v1` or `operator`.
    pub method: &'a str,
    pub at: SystemTime,
    /// The next alias test, or with an undo of the user the first round; `None` keeps the column.
    pub recheck_at: Option<SystemTime>,
    /// The reason of its log row, when it changes the relay.
    pub reason: &'a str,
}

/// Writes `d` into its locked `relay` row: `alias_method`, `alias_at` and `recheck_at`. A decision that changes the
/// state or the target of the relay writes them too, with the health `unknown` and `state_at`, the time from which the
/// change waits for the relay map, and one log row; one that finds the relay as it was writes no log row. One
/// statement.
pub async fn decide(c: &impl GenericClient, d: &Decided<'_>) -> Result<(), Error> {
    let state = match d.alias_of {
        Some(_) => RelayState::Alias,
        None => RelayState::Active,
    };
    c.execute(
        "WITH decided AS ( \
           UPDATE relay_url SET alias_method = $4, alias_at = $5, recheck_at = coalesce($6, recheck_at), state = $2, \
             alias_of = $3, \
             health = CASE WHEN state = $2 AND alias_of IS NOT DISTINCT FROM $3 THEN health ELSE 'unknown' END, \
             state_at = CASE WHEN state = $2 AND alias_of IS NOT DISTINCT FROM $3 THEN state_at ELSE $5 END \
           WHERE id = $1 RETURNING old.state AS from_state, old.alias_of AS from_target) \
         INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, alias_of, reason) \
         SELECT $1, $5, from_state, $2, 'unknown', $3, $7 FROM decided \
         WHERE from_state <> $2 OR from_target IS DISTINCT FROM $3",
        &[
            &d.relay,
            &state_word(state),
            &d.alias_of,
            &d.method,
            &d.at,
            &d.recheck_at,
            &d.reason,
        ],
    )
    .await
    .map_err(pg_error("write an alias decision"))?;
    Ok(())
}

/// A health word read back: a word outside the three fails the read.
struct HealthWord(Health);

impl<'a> FromSql<'a> for HealthWord {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<HealthWord, BoxError> {
        let word = <&str as FromSql>::from_sql(ty, raw)?;
        [Health::Up, Health::Down, Health::Unknown]
            .into_iter()
            .find(|h| health_word(*h) == word)
            .map(HealthWord)
            .ok_or_else(|| format!("health word outside the three: {word}").into())
    }

    fn accepts(ty: &Type) -> bool {
        <&str as FromSql>::accepts(ty)
    }
}

/// A round outcome read back: a word outside the five fails the read.
struct OutcomeWord(Outcome);

impl<'a> FromSql<'a> for OutcomeWord {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<OutcomeWord, BoxError> {
        let word = <&str as FromSql>::from_sql(ty, raw)?;
        [
            Outcome::Answered,
            Outcome::Limited,
            Outcome::Failed,
            Outcome::Refused,
            Outcome::Unknown,
        ]
        .into_iter()
        .find(|o| o.as_str() == word)
        .map(OutcomeWord)
        .ok_or_else(|| format!("round outcome outside the five: {word}").into())
    }

    fn accepts(ty: &Type) -> bool {
        <&str as FromSql>::accepts(ty)
    }
}

/// One log row as stored, with `at_ms`, its time cut to whole milliseconds as `DateTime64(3)` of the ClickHouse copy
/// holds it. `(relay, at)` is its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Logged {
    pub relay: i32,
    pub at: SystemTime,
    pub at_ms: i64,
    pub from_state: Option<RelayState>,
    pub to_state: RelayState,
    pub health: Option<Health>,
    pub round_outcome: Option<Outcome>,
    pub alias_of: Option<i32>,
    pub reason: String,
    pub round: Option<i32>,
}

/// The columns of a `Logged`, with `at` in milliseconds rounded down: `floor` of the exact `numeric` epoch.
const LOGGED: &str = "relay_url_id, at, floor(extract(epoch FROM at) * 1000)::bigint, from_state, to_state, health, \
                      round_outcome, alias_of, reason, round";

fn logged(r: &tokio_postgres::Row, at: &str) -> Result<Logged, Error> {
    Ok(Logged {
        relay: get(r, 0, at)?,
        at: get(r, 1, at)?,
        at_ms: get(r, 2, at)?,
        from_state: get::<Option<State>>(r, 3, at)?.map(|s| s.0),
        to_state: get::<State>(r, 4, at)?.0,
        health: get::<Option<HealthWord>>(r, 5, at)?.map(|h| h.0),
        round_outcome: get::<Option<OutcomeWord>>(r, 6, at)?.map(|o| o.0),
        alias_of: get(r, 7, at)?,
        reason: get(r, 8, at)?,
        round: get(r, 9, at)?,
    })
}

/// The first `limit` rows that are not copied with a key after `after`, in key order, through the partial index of
/// those rows.
pub async fn not_copied(
    c: &impl GenericClient,
    after: (i32, SystemTime),
    limit: usize,
) -> Result<Vec<Logged>, Error> {
    let at = "read the log rows not copied";
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = c
        .query(
            &format!(
                "SELECT {LOGGED} FROM relay_state_log WHERE NOT copied AND (relay_url_id, at) > ($1, $2) \
                 ORDER BY relay_url_id, at LIMIT $3"
            ),
            &[&after.0, &after.1, &limit],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter().map(|r| logged(r, at)).collect()
}

/// The copied rows of each `(relay, ms)` of `keys`: the rows whose time falls in that millisecond, by the primary key.
pub async fn copied_in(c: &impl GenericClient, keys: &[(i32, i64)]) -> Result<Vec<Logged>, Error> {
    let at = "read the copied log rows of a millisecond";
    let (relays, ms): (Vec<i32>, Vec<i64>) = keys.iter().copied().unzip();
    let rows = c
        .query(
            &format!(
                "SELECT {LOGGED} FROM relay_state_log l \
                 JOIN unnest($1::integer[], $2::bigint[]) AS k(key_relay, key_ms) ON l.relay_url_id = k.key_relay \
                   AND l.at >= timestamptz 'epoch' + k.key_ms * interval '1 millisecond' \
                   AND l.at < timestamptz 'epoch' + (k.key_ms + 1) * interval '1 millisecond' \
                 WHERE l.copied"
            ),
            &[&relays, &ms],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter().map(|r| logged(r, at)).collect()
}

/// Marks copied the rows of `keys`, each `(relay, at)` as read: never the rows not copied as a whole, so a row
/// committed after the read stays for the next copy. One statement. Returns the rows marked.
pub async fn mark_copied(c: &impl GenericClient, keys: &[(i32, SystemTime)]) -> Result<u64, Error> {
    let (relays, ats): (Vec<i32>, Vec<SystemTime>) = keys.iter().copied().unzip();
    c.execute(
        "UPDATE relay_state_log l SET copied = true FROM unnest($1::integer[], $2::timestamptz[]) AS k(relay_url_id, at) \
         WHERE l.relay_url_id = k.relay_url_id AND l.at = k.at",
        &[&relays, &ats],
    )
    .await
    .map_err(pg_error("mark log rows copied"))
}
