//! `relay_health_day` (docs/spec/data.md#census-derived): one row per relay for each ended UTC day of the census checks.
//! Its days are those of `checks.at`, not insert days, so it is no step of the day job (`day`): it runs before it, with a
//! job lock and a checkpoint of its own, and `relay_census_day`, a step of that job, reads it. The outcomes of the rounds come from `core::relay_state`, the rule by which the
//! census judged them, over the stored rows; the other columns come from `sql/relay_health_day.sql`. A day is a function
//! of the stored rows alone, so a day written again has the same rows.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::RelayState;
use bigbrotr_core::relay_state::{self, Outcome, Relay};
use bigbrotr_core::{RelayId, clock, unix_ms};
use bigbrotr_store::evidence::{Evidence, Span, WINDOW_MS};
use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use bigbrotr_store::pg::rows::job;
use clickhouse::Row;
use serde::{Deserialize, Serialize};

use super::day::step;
use super::failed::{self, Piece};
use super::run::{self, Job, Session};
use super::sql;
use crate::Error;

pub(super) const TABLE: &str = "relay_health_day";
/// The job lock, and the job row by which a broken part of the table asks for all its days again.
const REBUILD: &str = "rebuild:relay_health_day";
const DAY_MS: i64 = 86_400_000;
/// How long after its end a day is written with no census round that ended after it (start value): the census has
/// stopped, and no round of that day is still to come.
const STOPPED_MS: i64 = DAY_MS;

/// Whether `run` has work at `now`: an ended day that the table lacks, a queued rebuild, or a run that failed.
pub async fn due(job: Job<'_>, now: SystemTime) -> Result<bool, Error> {
    let session = Session::open(job).await?;
    // a failed run that left no day to write is over: the next one says so
    if asked(&session).await? || failed::is_failed(&session, TABLE).await? {
        return Ok(true);
    }
    let done = derived::get(&session.pg, TABLE).await?;
    Ok(next(job, done.map(|d| d.done_insert_day), now)
        .await?
        .is_some())
}

/// Writes each ended day that the table lacks at `now`, the oldest first, and with a queued rebuild every day from the
/// first round on. Returns the days; `None`: another process writes them, and nothing changed.
pub async fn run(job: Job<'_>, now: SystemTime) -> Result<Option<Vec<Day>>, Error> {
    let session = Session::open(job).await?;
    if !session.try_lock(REBUILD).await? {
        return Ok(None);
    }
    match days(job, &session, now).await {
        Ok(days) => {
            session.unlock(REBUILD).await?;
            Ok(Some(days))
        }
        Err(error) => {
            failed::note(&session, TABLE, Piece::Day, &error).await;
            Err(error)
        }
    }
}

/// The work of `run`, under the lock of the table.
async fn days(job: Job<'_>, session: &Session, now: SystemTime) -> Result<Vec<Day>, Error> {
    let row = derived::get(&session.pg, TABLE).await?;
    let mut row = row.unwrap_or_else(|| Derived {
        epoch: 1,
        ..Derived::first(TABLE, State::Ok, now)
    });
    if asked(session).await? {
        let ids = job::take(&session.pg, REBUILD, now).await?;
        (row.done_insert_day, row.state) = (0, State::Rebuilding);
        row.epoch += 1;
        session.checkpoint(job, &row).await?;
        job::end(&session.pg, &ids, true, now).await?;
    }
    let mut days = Vec::new();
    while let Some(day) = next(job, Some(row.done_insert_day), now).await? {
        write(job, session, day, row.done_insert_day + 1 != day).await?;
        (row.done_insert_day, row.updated) = (day, clock::now());
        failed::settle(session, TABLE).await?;
        session.checkpoint(job, &row).await?;
        days.push(day);
    }
    failed::settle(session, TABLE).await?;
    if row.state != State::Ok {
        row.state = State::Ok;
        session.checkpoint(job, &row).await?;
    }
    Ok(days)
}

async fn asked(session: &Session) -> Result<bool, Error> {
    let states = job::states(&session.pg, &[REBUILD.to_owned()]).await?;
    Ok(states
        .iter()
        .any(|(_, state)| matches!(state, job::State::Queued | job::State::Running)))
}

/// The day after `done`, or the day of the first round when that is later, once it can be written at `now`: it has
/// ended, and so has the round that ran at its end, whose checks can have an `at` in it (docs/spec/statistics.md#reach-cut).
async fn next(job: Job<'_>, done: Option<Day>, now: SystemTime) -> Result<Option<Day>, Error> {
    #[derive(Row, Deserialize)]
    struct Ends {
        first: u16,
        finished: i64,
    }
    const FILE: &str = "census_rounds_ends";
    let Some(ends) = run::read::<Ends>(job, sql::load(FILE)?, &[], FILE)
        .await?
        .pop()
    else {
        return Ok(None);
    };
    let day = done.map_or(0, |d| d + 1).max(i32::from(ends.first));
    let end = i64::from(day + 1) * DAY_MS;
    let now = unix_ms(now);
    Ok((now >= end && (ends.finished >= end || now >= end + STOPPED_MS)).then_some(day))
}

/// The columns of a row that `sql/relay_health_day.sql` reads. `state` and `health` are empty, and a value is `None`,
/// for a relay with none.
#[derive(Debug, Default, Row, Serialize, Deserialize)]
struct Checked {
    relay_url_id: u32,
    day: u16,
    open_ok: u16,
    read_ok: u16,
    write_ok: u16,
    open_p50_ms: Option<u32>,
    read_p50_ms: Option<u32>,
    state: String,
    health: String,
    doc: Option<String>,
    doc_norm: Option<String>,
}

/// The rounds of a day that judged a relay, by outcome.
#[derive(Clone, Copy, Debug, Default, Serialize)]
struct Rounds {
    answered: u16,
    limited: u16,
    failed: u16,
    refused: u16,
    unknown: u16,
}

impl Rounds {
    fn add(&mut self, outcome: Outcome) {
        let n = match outcome {
            Outcome::Answered => &mut self.answered,
            Outcome::Limited => &mut self.limited,
            Outcome::Failed => &mut self.failed,
            Outcome::Refused => &mut self.refused,
            Outcome::Unknown => &mut self.unknown,
        };
        *n = n.saturating_add(1);
    }
}

#[derive(Serialize)]
struct HealthDay {
    #[serde(flatten)]
    checked: Checked,
    #[serde(flatten)]
    rounds: Rounds,
}

/// Writes the rows of `day`: a relay has one when it has a state or a document at the end of the day, a census check in
/// the day, or a round of the day that judged it. `first`: the table does not have the day before.
async fn write(job: Job<'_>, session: &Session, day: Day, first: bool) -> Result<(), Error> {
    let insert_day = u16::try_from(day).map_err(|_| Error::NoInsertDay { day })?;
    let params = [("d", insert_day.into()), ("first", first.into())];
    let checked: Vec<Checked> = run::rows(job, sql::load(TABLE)?, &params, TABLE).await?;
    let mut rounds = rounds(job, i64::from(day) * DAY_MS).await?;
    let mut rows: Vec<HealthDay> = checked
        .into_iter()
        .map(|checked| HealthDay {
            rounds: rounds
                .remove(&RelayId(checked.relay_url_id))
                .unwrap_or_default(),
            checked,
        })
        .collect();
    rows.extend(rounds.into_iter().map(|(relay, rounds)| HealthDay {
        checked: Checked {
            relay_url_id: relay.0,
            day: insert_day,
            ..Checked::default()
        },
        rounds,
    }));
    step::insert(job, session, "relay_health_day_rows", &rows).await
}

/// A time from which the rows of a relay are evidence of it (`sql/relay_state_since.sql`).
#[derive(Debug, Row, Deserialize)]
struct Since {
    relay_url_id: u32,
    at_ms: i64,
    state: String,
    by_round: bool,
    validated: bool,
}

/// A relay between two rounds of the replay.
struct Replayed {
    relay: Relay,
    since_ms: i64,
    /// The changes of its state to come that no round makes, the next one last.
    changes: Vec<Since>,
}

impl Replayed {
    /// A relay with no change of state yet: no answered round makes it `active` before its validation.
    fn new(mut changes: Vec<Since>) -> Replayed {
        changes.reverse();
        Replayed {
            relay: Relay {
                state: RelayState::Dormant,
                last_answered_ms: None,
                ..Relay::validated(0)
            },
            since_ms: i64::MIN,
            changes,
        }
    }

    /// Takes the changes before `to_ms`. After one, the rule starts with no counters, as in the census.
    fn enter(&mut self, to_ms: i64) {
        while let Some(c) = self.changes.pop_if(|c| c.at_ms < to_ms) {
            let state = match c.state.as_str() {
                "active" => RelayState::Active,
                "alias" => RelayState::Alias,
                "excluded" => RelayState::Excluded,
                _ => RelayState::Dormant,
            };
            self.relay = Relay {
                state,
                last_answered_ms: c.validated.then_some(c.at_ms),
                ..Relay::validated(c.at_ms)
            };
            // The round that wrote a change judged the row at that time.
            self.since_ms = c.at_ms + i64::from(c.by_round);
        }
    }
}

/// The outcomes of the rounds of the UTC day that begins at `from`: the stored rounds and checks up to its end, from
/// `WINDOW_MS` before it on, through the rule from the state that each relay had then. A round in a slice stored
/// `unknown` says nothing of a relay and is not counted.
async fn rounds(job: Job<'_>, from: i64) -> Result<HashMap<RelayId, Rounds>, Error> {
    const FILE: &str = "relay_state_since";
    let (floor, to) = (from - WINDOW_MS, from + DAY_MS);
    let params = [("from", floor.into()), ("to", to.into())];
    let mut changes: BTreeMap<u32, Vec<Since>> = BTreeMap::new();
    for since in run::rows::<Since>(job, sql::load(FILE)?, &params, FILE).await? {
        changes.entry(since.relay_url_id).or_default().push(since);
    }
    let mut relays: HashMap<RelayId, Replayed> = changes
        .into_iter()
        .map(|(relay, changes)| (RelayId(relay), Replayed::new(changes)))
        .collect();
    let mut counts: HashMap<RelayId, Rounds> = HashMap::new();
    let judge = |span: &Span, found: &HashMap<RelayId, Evidence>| {
        // A slice stored `unknown` ends the runs of failures of every relay, also of one with no row in it.
        let ids: Vec<RelayId> = match span.unknown {
            true => relays.keys().copied().collect(),
            false => found.keys().copied().collect(),
        };
        for id in ids {
            let r = relays
                .entry(id)
                .or_insert_with(|| Replayed::new(Vec::new()));
            r.enter(span.to_ms);
            let Some(slice) = span.slice(r.since_ms, found.get(&id)) else {
                continue;
            };
            let (after, judged, _) = relay_state::judge(&r.relay, &slice);
            r.relay = after;
            for round in judged {
                if !span.unknown && (from..to).contains(&round.at_ms) {
                    counts.entry(id).or_default().add(round.outcome);
                }
            }
        }
    };
    job.store.each_slice(ms(floor), ms(to), None, judge).await?;
    Ok(counts)
}

fn ms(t: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(t.max(0).cast_unsigned())
}
