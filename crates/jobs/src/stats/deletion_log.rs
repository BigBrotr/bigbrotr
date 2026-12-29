//! `deletion_log` (docs/spec/statistics.md#deletion-log): what the requests to delete and to vanish ask for, counted once
//! at the end of the job of a closed insert day. `deletion` keeps what the record had of each event id that a request
//! names, so a day looks up its new requests and its new events, and no older one but after a removal.

use std::time::SystemTime;

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_core::unix_ms;
use bigbrotr_store::locator::{self, Look};
use bigbrotr_store::ops::doctor::{self, Day};
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use bigbrotr_store::pg::rows::marked_day::Locator;
use clickhouse::{RowOwned, RowRead};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;
use crate::stats::day::Failure;
use crate::stats::failed::{self, Piece};
use crate::stats::rebuild::loaded;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{
    self, Cut, Job, Keys, Params, Session, Statement, in_parts, is_over_memory,
};
use crate::stats::sql;

pub(super) const TABLE: &str = "deletion_log";
/// The table of the requests, with the state of each one.
pub(super) const REQUESTS: &str = "deletion";

/// The last look, the position of the job row `deletion_log`; none before the first one, which takes every request.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Looked {
    /// The insert day up to which it took the events.
    day: u16,
    /// The last action that had removed something.
    removal: u64,
}

/// Whether a day waits for its row.
pub(super) async fn due(session: &Session) -> Result<bool, Error> {
    Ok(next(session).await?.is_some())
}

/// The row of the log in `derived` as it is once the row of the day `done_ins` is written: the day at which the requests
/// and the current events stand, by their job or by a rebuild. Its `epoch` is that of the requests that it counts: a
/// rebuild of them, after a raise or the removal of an import, counts the same day again. `None`: no day waits.
async fn next(session: &Session) -> Result<Option<Derived>, Error> {
    let of = async |table| -> Result<Option<Derived>, Error> {
        let row = derived::get(&session.pg, table).await?;
        Ok(row.filter(|row| row.state == State::Ok && row.done_ins > 0))
    };
    let (Some(requests), Some(current)) = (of(REQUESTS).await?, of("current").await?) else {
        return Ok(None);
    };
    let row = derived::get(&session.pg, TABLE).await?;
    let row = row.unwrap_or_else(|| Derived::first(TABLE, State::Ok, SystemTime::now()));
    let (day, epoch) = (requests.done_ins, requests.epoch);
    let waits = day > row.done_ins || (day == row.done_ins && epoch != row.epoch);
    Ok((day == current.done_ins && waits).then_some(Derived {
        done_ins: day,
        epoch,
        ..row
    }))
}

/// Writes the row of the day that waits for it.
pub(super) async fn write(job: Job<'_>, session: &Session) -> Result<(), Failure> {
    let failure = |day: Day| {
        move |error| Failure {
            table: TABLE,
            day,
            error,
        }
    };
    if let Some(row) = next(session).await.map_err(failure(0))? {
        let day = row.done_ins;
        let counted = count(job, session, row).await;
        if let Err(error) = &counted {
            failed::note(session, TABLE, Piece::Day, error).await;
        }
        counted.map_err(failure(day))?;
    }
    Ok(())
}

async fn count(job: Job<'_>, session: &Session, mut row: Derived) -> Result<(), Error> {
    let day = row.done_ins;
    let d = u16::try_from(day).map_err(|_| Error::NoInsertDay { day })?;
    look_up(job, session, d).await?;
    let (stored, not_stored, coordinates, vanish) = targets(job).await?;
    let (by_id, by_coordinate, by_vanish) = marked(job).await?;
    let params: [(&str, Value); 8] = [
        ("d", d.into()),
        ("ids_stored", stored.into()),
        ("ids_not_stored", not_stored.into()),
        ("coordinates", coordinates.into()),
        ("vanish_requests", vanish.into()),
        ("marked_by_id", by_id.into()),
        ("marked_by_coordinate", by_coordinate.into()),
        ("marked_by_vanish", by_vanish.into()),
    ];
    run::statement(job, session, sql::load(TABLE)?, &params, TABLE).await?;
    // The row names no relay, but an answer gives the oldest map version of its tables.
    row.canon = loaded(job).await?;
    row.updated = SystemTime::now();
    failed::settle_all(session, TABLE).await?;
    session.checkpoint(job, &row).await
}

fn restricted() -> (&'static str, Value) {
    ("restricted", RESTRICTED.map(|kind| kind.0).to_vec().into())
}

/// Brings `deletion.hit` to the insert day `d`. After an error the next run does it again.
async fn look_up(job: Job<'_>, session: &Session, d: u16) -> Result<(), Error> {
    let looked = session.position(TABLE).await?;
    let looked: Option<Looked> = looked
        .map(serde_json::from_value)
        .transpose()
        .map_err(Error::Json)?;
    let removed = looked.map(|last| last.removal);
    // Read before the first statement: what a prune takes after it, or while it runs, has the look of the next day.
    let removal = doctor::last_removal(job.store).await?;
    let before = index(session).await?;
    let every = match looked {
        None => true,
        Some(last) => many(job, last.day + 1, d).await?,
    };
    let last = looked.filter(|_| !every).map_or(d, |last| last.day);
    let params = [
        ("d", d.into()),
        // no day after a look at every request: it finds what arrived too
        ("d1", (last + 1).into()),
        ("at", unix_ms(SystemTime::now()).into()),
        ("every", every.into()),
        ("again", (removal.is_none() || removal != removed).into()),
        ("removed", (removal != Some(0)).into()),
        restricted(),
    ];
    let next = place::next(job.store, REQUESTS).await?;
    for file in ["deletion_look", "deletion_arrived"] {
        let statement = Statement {
            target: Target::Next(REQUESTS),
            sql: sql::load(file)?,
            params: &params,
        };
        let cut = |part: Keys| -> Cut<'_, Keys> { Box::pin(async move { Ok(part.halves()) }) };
        in_parts(job, session, statement, Keys::ALL, Keys::bounds, cut).await?;
    }
    // With a gap in the index an event that is stored would count as one that is not.
    if before.proves_miss(&index(session).await?).is_err() {
        return Err(waits());
    }
    let next = run::settled(job, session, next).await?;
    session.prove().await?;
    place::attach(job.store, next, d.into()).await?;
    let looked = Looked {
        day: d,
        removal: removal.or(removed).unwrap_or(0),
    };
    let looked = serde_json::to_value(looked).map_err(Error::Json)?;
    session.set_position(TABLE, &looked).await
}

/// Whether so many events arrived from `d1` to `d`, by an import, that a look at every request costs less.
async fn many(job: Job<'_>, d1: u16, d: u16) -> Result<bool, Error> {
    const FILE: &str = "deletion_many";
    let params = [("d1", d1.into()), ("d", d.into())];
    let found: Vec<bool> = run::rows(job, sql::load(FILE)?, &params, FILE).await?;
    Ok(found.first() == Some(&true))
}

/// The signs of `id_index`, when it lacks no row and no rebuild of it waits: until its end it can have rows of removed
/// events.
async fn index(session: &Session) -> Result<Look, Error> {
    let is_queued = locator::is_queued(&session.pg, &[Locator::IdIndex]).await?;
    let look = Look::take(&session.pg, Locator::IdIndex).await?;
    if is_queued || look.complete().is_err() {
        return Err(waits());
    }
    Ok(look)
}

fn waits() -> Error {
    Error::Waits {
        table: TABLE.to_owned(),
    }
}

/// The distinct targets of the requests' own authors: the ids that are stored, those that are not, the coordinates, and
/// the authors who asked to vanish.
async fn targets(job: Job<'_>) -> Result<(u64, u64, u64, u64), Error> {
    let found: Vec<(u64, u64, u64, u64)> = in_ranges(job, "deletion_targets", &[]).await?;
    Ok(found.into_iter().fold((0, 0, 0, 0), |sum, n| {
        (sum.0 + n.0, sum.1 + n.1, sum.2 + n.2, sum.3 + n.3)
    }))
}

/// The current events that a request marks by id, by coordinate and by a request to vanish.
async fn marked(job: Job<'_>) -> Result<(u64, u64, u64), Error> {
    let found: Vec<(u64, u64, u64)> = in_ranges(job, "deletion_marked", &[restricted()]).await?;
    Ok(found
        .into_iter()
        .fold((0, 0, 0), |sum, n| (sum.0 + n.0, sum.1 + n.1, sum.2 + n.2)))
}

/// The rows of `file` over all of its keys: one, or one of each part where one statement does not fit.
async fn in_ranges<T: RowOwned + RowRead>(
    job: Job<'_>,
    file: &'static str,
    params: Params<'_>,
) -> Result<Vec<T>, Error> {
    let mut rows = Vec::new();
    let mut parts = vec![Keys::ALL];
    while let Some(part) = parts.pop() {
        let params = [&part.bounds()[..], params].concat();
        match run::rows(job, sql::load(file)?, &params, file).await {
            Ok(found) => rows.extend(found),
            Err(error) => {
                let halves = part.halves();
                if halves.is_empty() || !is_over_memory(&error) {
                    return Err(error);
                }
                parts.extend(halves);
            }
        }
    }
    Ok(rows)
}
