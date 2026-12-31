//! Counts the statistics of `core::questions` from the record, one piece after the other: the closed days that a table lacks,
//! then, when it needs one, a month of a count of all. Each `INSERT` has a number of its own, and the last thing that a
//! piece does is to name its numbers in `counted`. Before that nothing changed for a reader, so a piece that is killed at
//! any of its statements is counted again, and nothing twice. It takes no lock: of two that run at once the first one names
//! its numbers, and the other sees that and does its piece again. The table counts on by its old rows until a count of all
//! ends.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::time::Duration;

use bigbrotr_core::clock;
use bigbrotr_core::questions::Count;
use bigbrotr_core::time::{Date, Partition};
use bigbrotr_store::Store;
use bigbrotr_store::client::Query;
use bigbrotr_store::counted::{self, Counted, Counts};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{self, Bulk, Turn, Turns};

use crate::Error;

const DAY_MS: i64 = 86_400_000;
/// How often a piece that waits asks the governor again.
const ASKS_EVERY: Duration = Duration::from_secs(1);

/// Who counts, up to which day.
#[derive(Clone, Copy)]
pub struct Counter<'a> {
    pub store: &'a Store,
    pub disk_free_min: DiskFreeMin,
    /// Those of the jobs of maintain: a statement takes one, so that another job goes between two. `None`: a person counts.
    pub turns: Option<&'a Turns>,
    /// The last closed day, days since 1970-01-01.
    pub closed: u16,
}

/// What a piece did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    /// The table got the closed days that it lacked.
    Days,
    /// A count of all got this month of `created_at`, as a partition value.
    Month(u32),
    /// A count of all is in the place of the numbers before it.
    All,
    /// The newest relay map changes no number, so the numbers are by it too.
    Map,
    /// A removal took a part of what the piece read, or another writer said meanwhile what counts: it is counted again.
    Again,
    /// The table lacks nothing.
    Nothing,
}

/// Whether `count` has something to do with the closed day `closed`.
pub async fn is_due(store: &Store, count: &Count, closed: u16) -> Result<bool, Error> {
    let (counts, now) = read(store, count, closed).await?;
    Ok(next(&counts, &now) != Next::Nothing)
}

/// By what the numbers have to be now.
#[derive(Debug)]
struct Now {
    /// The last closed day.
    closed: u16,
    /// The newest relay map.
    map: u32,
    /// `counted::rule`.
    rule: u64,
    /// The months of `created_at` of a count of all, in their order.
    months: Vec<u32>,
}

async fn read(store: &Store, count: &Count, closed: u16) -> Result<(Counts, Now), Error> {
    let counts = Counts::read(store, count).await?;
    let now = Now {
        closed,
        map: counted::map(store).await?,
        rule: counted::rule(count),
        months: counted::months(store, count.reads).await?,
    };
    Ok((counts, now))
}

/// What a count has to do.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// To look whether the newest relay map changes a number of what counts.
    Map(Counted),
    Work(Work),
    Nothing,
}

/// A piece, as a value.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Work {
    /// What counts after it, but for the numbers of its statements.
    to: Counted,
    /// The first and the last closed day on which the events count; the first one 0: all to the last one. None, where the
    /// first is after the last.
    days: (u16, u16),
    /// Of `created_at`; `None`: any.
    month: Option<u32>,
    /// Where the numbers stand of what a removal took from the record after it had counted; `None`: none are missed.
    taken: Option<Taken>,
    piece: Piece,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Taken {
    /// In the rows that count now.
    Rows,
    /// In the copies that the removals wrote, for no row counts now.
    Copies,
}

/// The days first, by the map that the table is of, so no page waits for a count of all. All is counted again when nothing
/// stands, by another rule, when a person asks, and by another relay map when that changes a number: no stranger brings more
/// than one of these in `canon::RELOAD_AGE`.
fn next(counts: &Counts, now: &Now) -> Next {
    let of_this_rule =
        |counted: &Option<Counted>| counted.clone().filter(|counted| counted.rule == now.rule);
    let answers = |counted: &Counted| counted.asked == counts.asked.number;
    let coming = of_this_rule(&counts.coming).filter(answers);
    match (of_this_rule(&counts.stands), coming) {
        (Some(stands), _) if stands.day < now.closed => Next::Work(Work {
            days: (stands.day + 1, now.closed),
            to: Counted {
                day: now.closed,
                ..stands
            },
            month: None,
            taken: None,
            piece: Piece::Days,
        }),
        (_, Some(coming)) => Next::Work(month_of_all(coming, counts, now)),
        (Some(stands), None) if answers(&stands) && stands.map == now.map => Next::Nothing,
        (Some(stands), None) if answers(&stands) => Next::Map(stands),
        _ => Next::Work(all_again(counts, now)),
    }
}

/// The first month of a new count of all.
fn all_again(counts: &Counts, now: &Now) -> Work {
    let nothing = Counted {
        day: now.closed,
        map: now.map,
        rule: now.rule,
        asked: counts.asked.number,
        ..Counted::default()
    };
    month_of_all(nothing, counts, now)
}

/// The month after those that `coming` has, or after the last one the days that closed meanwhile.
fn month_of_all(coming: Counted, counts: &Counts, now: &Now) -> Work {
    let is_open = |month: &u32| coming.month.is_none_or(|done| *month > done);
    let month = now.months.iter().copied().find(is_open);
    let taken = match counts.stands {
        _ if month.is_some_and(|month| counts.asked.drops.contains(&month)) => None,
        Some(_) => Some(Taken::Rows),
        None => Some(Taken::Copies),
    };
    let (days, day, piece) = match month {
        Some(month) => ((0, coming.day), coming.day, Piece::Month(month)),
        None => ((coming.day + 1, now.closed), now.closed, Piece::All),
    };
    Work {
        to: Counted {
            day,
            month,
            ..coming
        },
        days,
        month,
        taken,
        piece,
    }
}

/// The numbers `stands` when the newest relay map changes none of them.
fn same_by(map: u32, stands: Counted) -> Work {
    Work {
        to: Counted { map, ..stands },
        days: (1, 0),
        month: None,
        taken: None,
        piece: Piece::Map,
    }
}

impl Work {
    /// Says in `counts` that this piece is done.
    fn done(self, counts: &mut Counts) {
        match self.piece {
            Piece::Month(_) => counts.coming = Some(self.to),
            Piece::All => (counts.stands, counts.coming) = (Some(self.to), None),
            _ => counts.stands = Some(self.to),
        }
    }
}

impl Counter<'_> {
    /// Does the next piece of `count`.
    pub async fn piece(&self, count: &Count) -> Result<Piece, Error> {
        // Before all that the piece reads.
        let ground = counted::ground(self.store, count).await?;
        let (mut counts, now) = read(self.store, count, self.closed).await?;
        let mut work = match next(&counts, &now) {
            Next::Nothing => return Ok(Piece::Nothing),
            Next::Work(work) => work,
            Next::Map(stands) if self.moves(count, stands.map, now.map).await? => {
                all_again(&counts, &now)
            }
            Next::Map(stands) => same_by(now.map, stands),
        };
        if work.days.0 <= work.days.1 {
            self.fill(count, &mut work).await?;
            self.keep(count, &mut work).await?;
        }
        // A removal says what it takes before it takes the first row, and a statement reads the parts that it opened to
        // their end: so on the same ground all that was read was whole. Between this look and the write stands no lock: a
        // piece that another one names in that moment is lost, and counted again. A request has a row of its own.
        if counted::ground(self.store, count).await? != ground {
            return Ok(Piece::Again);
        }
        let piece = work.piece;
        work.done(&mut counts);
        counts.write(self.store, count).await?;
        if matches!(piece, Piece::Days | Piece::All) {
            // A reader that began before can still read what counted then.
            let yesterday = clock::now_ms() - DAY_MS;
            counted::sweep(self.store, count, counted::number(yesterday, 0)).await?;
        }
        Ok(piece)
    }

    /// Whether the relay map `map` changes a number that is by the map `from`.
    async fn moves(&self, count: &Count, from: u32, map: u32) -> Result<bool, Error> {
        let moved = self.store.job_query(count.reads.moved, count.table)?;
        let moved = moved.param("from", from).param("map", map);
        let _turn = self.turn(Bulk::MayStart).await?;
        let row: Option<u8> = moved.fetch_optional().await.map_err(failed(count))?;
        Ok(row.is_some())
    }

    /// Adds to `work` what counted before a removal took it from the record.
    async fn keep(&self, count: &Count, work: &mut Work) -> Result<(), Error> {
        let taken = match work.taken {
            None => return Ok(()),
            Some(Taken::Rows) => counted::taken_from_rows(count),
            Some(Taken::Copies) => counted::taken_from_copies(count),
        };
        let fill = counted::number(clock::now_ms(), RandomState::new().hash_one(work.month));
        let taken = self.store.job_query(&taken, count.table)?;
        let taken = taken.param("fill", fill).param("month", work.month);
        let taken = taken
            .param("first", came(count, work.days.0))
            .param("last", came(count, work.days.1));
        self.send(count, taken, Bulk::MayStart).await?;
        self.add(count, &mut work.to, vec![fill]).await
    }

    /// Counts the events of `work`. A statement that has not enough memory is cut in two, down to one event: that has no more
    /// rows than there are addresses, so one that does not fit is an error of this host and no work of a stranger.
    async fn fill(&self, count: &Count, work: &mut Work) -> Result<(), Error> {
        let (first, last) = work.days;
        let range = work.month.map_or(Ok(Range::ALL), Range::of_month)?;
        // The new days go on past the history guard. A count of all ends there, so that it holds up no job that frees the
        // disk.
        let needs = if first > 0 {
            Bulk::Days
        } else {
            Bulk::MayStart
        };
        let (mut waiting, mut fills) = (vec![range], Vec::new());
        while let Some(range) = waiting.pop() {
            let query = |sql| -> Result<Query, Error> {
                let query = self.store.job_query(sql, count.table)?;
                let query = query
                    .param("map", work.to.map)
                    .param("first", came(count, first));
                Ok(range.of(query.param("last", came(count, last))))
            };
            let fill = counted::number(clock::now_ms(), RandomState::new().hash_one(range));
            let sent = self
                .send(count, query(count.insert)?.param("fill", fill), needs)
                .await;
            match sent {
                Ok(()) => fills.push(fill),
                Err(Error::Store(e)) if e.is_over_memory() => {
                    let (from, end) = range.seconds;
                    let middle = if from < end {
                        let middle = query(count.reads.middle)?.fetch_one().await;
                        middle.map_err(failed(count))?
                    } else {
                        from
                    };
                    let Some((one, two)) = range.halves(middle) else {
                        return Err(Error::Store(e));
                    };
                    waiting.extend([two, one]);
                }
                Err(e) => return Err(e),
            }
        }
        self.add(count, &mut work.to, fills).await
    }

    async fn add(&self, count: &Count, to: &mut Counted, fills: Vec<u64>) -> Result<(), Error> {
        to.rows += counted::rows_of(self.store, count, &fills).await?;
        to.fills.extend(fills);
        Ok(())
    }

    async fn send(&self, count: &Count, query: Query, needs: Bulk) -> Result<(), Error> {
        let _turn = self.turn(needs).await?;
        query.execute().await.map_err(failed(count))
    }

    /// The turn of one statement, once the governor gives the go-ahead `needs`. Where only the new days may go on, a job of
    /// maintain ends and that of a person waits.
    async fn turn(&self, needs: Bulk) -> Result<Option<Turn<'_>>, Error> {
        let days = needs == Bulk::Days;
        loop {
            match governor::may_start(self.store, self.disk_free_min, self.turns, days).await {
                Ok(turn) => return Ok(turn),
                Err(Bulk::Days) if self.turns.is_some() => return Err(Error::HistoryGuard),
                Err(_) => tokio::time::sleep(ASKS_EVERY).await,
            }
        }
    }
}

/// The day on which the events came first that count on `day`; 1970-01-01 for the day 0.
fn came(count: &Count, day: u16) -> String {
    Date::from_days(day.saturating_sub(count.waits_days).into()).to_string()
}

fn failed(count: &Count) -> impl FnOnce(clickhouse::error::Error) -> Error {
    let at = format!("count {}", count.table);
    move |source| Error::Store(bigbrotr_store::Error::ClickHouse { at, source })
}

/// The events of one statement: `created_at` and the first 8 bytes of the id, each from one value to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Range {
    seconds: (u64, u64),
    ids: (u64, u64),
}

impl Range {
    const ALL: Range = Range {
        seconds: (0, u64::MAX),
        ids: (0, u64::MAX),
    };

    fn of_month(month: u32) -> Result<Range, Error> {
        let seconds = Partition::new(month)
            .ok_or(Error::NoMonth { month })?
            .seconds();
        Ok(Range {
            seconds: (*seconds.start(), *seconds.end()),
            ..Range::ALL
        })
    }

    fn of(self, query: Query) -> Query {
        let id = |start: u64, rest: &str| format!("{start:016x}{}", rest.repeat(24));
        query
            .param("from_s", self.seconds.0)
            .param("to_s", self.seconds.1)
            .param("from_id", id(self.ids.0, "00"))
            .param("to_id", id(self.ids.1, "ff"))
    }

    /// Two smaller ranges that are this one together, cut behind the second `middle`, or in one second between the ids, which
    /// lie even. `None`: this is one event.
    fn halves(self, middle: u64) -> Option<(Range, Range)> {
        let ((from, end), (first, last)) = (self.seconds, self.ids);
        if from < end {
            let middle = middle.clamp(from, end - 1);
            let of = |seconds| Range { seconds, ..self };
            return Some((of((from, middle)), of((middle + 1, end))));
        }
        let middle = first + (last - first) / 2;
        let of = |ids| Range { ids, ..self };
        (first < last).then(|| (of((first, middle)), of((middle + 1, last))))
    }
}

#[cfg(test)]
mod tests;
