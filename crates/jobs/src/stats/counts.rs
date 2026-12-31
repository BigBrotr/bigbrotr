//! The one place where the old jobs of the statistics meet `crate::count`: the day job does a piece of each count at its
//! end, and says of it in `derived` what the status, the doctor and the pages of the other tables read there. It goes with
//! the day job.

use std::time::Instant;

use bigbrotr_core::clock;
use bigbrotr_core::questions::{COUNTS, Count};
use bigbrotr_store::counted::Counts;
use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::ops::prune::statistics;
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use bigbrotr_store::pg::rows::job;

use super::day::{Failure, Report};
use super::failed::{self, Piece};
use super::rebuild::{Ended, Leaving, Said, Tell};
use super::run::{Job, Session};
use crate::Error;
use crate::count::{self, Before, Counter};

/// The count of the table `name`; `None`: an old job counts it.
pub(super) fn of(name: &str) -> Option<&'static Count> {
    COUNTS.iter().find(|count| count.table == name).copied()
}

fn counter(job: Job<'_>, closed: Day) -> Result<Counter<'_>, Error> {
    Ok(Counter {
        store: job.store,
        disk_free_min: job.disk_free_min,
        turns: job.turns.map(|turns| turns.of),
        closed: u16::try_from(closed).map_err(|_| Error::NoInsertDay { day: closed })?,
    })
}

/// Whether one of the counts has work with the closed day `closed`.
pub(super) async fn due(job: Job<'_>, session: &Session, closed: Day) -> Result<bool, Error> {
    let closed = counter(job, closed)?.closed;
    for count in COUNTS {
        if count::is_due(job.store, count, closed).await? || !is_said(job, session, count).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// One piece of each count, after the days of the other tables that `report` is of: another heavy job goes between two.
pub(super) async fn run(job: Job<'_>, session: &Session, report: &mut Report) -> Result<(), Error> {
    let Some(closed) = report.closed else {
        return Ok(());
    };
    let counter = counter(job, closed)?;
    for count in COUNTS {
        let table = count.table;
        // A table that lost its rows is counted again without being asked, and this is all that such a row asks for.
        let asked = format!("rebuild:{table}");
        if job::queued_args(&session.pg, &asked).await?.is_some() {
            let rows = job::take(&session.pg, &asked, clock::now()).await?;
            job::end(&session.pg, &rows, true, clock::now()).await?;
        }
        match counter.piece(count).await {
            Ok(piece) => {
                report.waits |= piece != count::Piece::Nothing;
                failed::settle_all(session, table).await?;
            }
            Err(Error::HistoryGuard) => {}
            Err(error) => {
                failed::note(session, table, Piece::Day, &error).await;
                report.failed.push(Failure {
                    table,
                    day: closed,
                    error,
                });
            }
        }
        say(job, session, count).await?;
    }
    Ok(())
}

/// What `derived` has to say of `count`, and what it says. The epoch is the day on which the numbers began, so it is another
/// one after a count of all.
async fn state(
    job: Job<'_>,
    session: &Session,
    count: &Count,
) -> Result<(Derived, Option<Derived>), Error> {
    let stands = Counts::read(job.store, count).await?.stands;
    let row = match stands {
        Some(stands) => Derived {
            done_ins: stands.day.into(),
            epoch: stands.began().into(),
            canon: i32::try_from(stands.map).unwrap_or(i32::MAX),
            ..Derived::first(count.table, State::Ok, clock::now())
        },
        None => Derived::first(count.table, State::Rebuilding, clock::now()),
    };
    Ok((row, derived::get(&session.pg, count.table).await?))
}

async fn is_said(job: Job<'_>, session: &Session, count: &Count) -> Result<bool, Error> {
    let (row, said) = state(job, session, count).await?;
    let of = |row: &Derived| (row.done_ins, row.epoch, row.canon, row.state);
    Ok(said.is_some_and(|said| of(&said) == of(&row)))
}

async fn say(job: Job<'_>, session: &Session, count: &Count) -> Result<(), Error> {
    if !is_said(job, session, count).await? {
        let (row, _) = state(job, session, count).await?;
        session.checkpoint(job, &row).await?;
    }
    Ok(())
}

/// Counts all of `count` again, as `rebuild::asked` does it for the other tables; the numbers of the removed months `drop`
/// go, and until the end the table has none.
pub(super) async fn asked(
    job: Job<'_>,
    count: &'static Count,
    drop: &[u32],
    closed: Day,
    tell: Tell<'_>,
) -> Result<Option<(Ended, u64)>, Error> {
    let (session, counter) = (Session::open(job).await?, counter(job, closed)?);
    let today = Day::try_from(clock::now_ms().div_euclid(86_400_000));
    tell(Said::Begins {
        epoch: today.unwrap_or(closed),
        day: closed,
        months: None,
    });
    statistics::forget(job.store, count.table, drop).await?;
    let before = if drop.is_empty() {
        Before::Stands
    } else {
        Before::Goes
    };
    counter.again(count, before).await?;
    loop {
        let start = Instant::now();
        match counter.piece(count).await? {
            count::Piece::Month(month) => tell(Said::Month {
                month,
                took: start.elapsed(),
            }),
            count::Piece::Again | count::Piece::Days | count::Piece::Map => {}
            count::Piece::All | count::Piece::Nothing => break,
        }
    }
    failed::settle_all(&session, count.table).await?;
    say(job, &session, count).await?;
    tell(Said::Ended);
    let stands = Counts::read(job.store, count).await?.stands;
    Ok(stands.map(|stands| {
        let ended = Ended {
            table: count.table,
            epoch: stands.began().into(),
            day: stands.day.into(),
            not_counted: drop.to_vec(),
        };
        (ended, stands.rows)
    }))
}

/// What `rebuild --drop-removed` takes away: the copies of the removed months.
pub(super) async fn leaving(job: Job<'_>, count: &Count) -> Result<Leaving, Error> {
    let copies = statistics::copies(job.store, count.table).await?;
    Ok(Leaving {
        months: copies.iter().map(|copy| copy.month).collect(),
        rows: copies.iter().map(|copy| copy.rows).sum(),
        ..Leaving::default()
    })
}
