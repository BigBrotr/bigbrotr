//! Counts the statistics of `core::questions` from the record, one piece after the other: the closed days that a table lacks,
//! then, when it needs one, a month of a count of all. Each `INSERT` has a number of its own, and the last thing that a
//! piece does is to name its numbers in `counted`. Before that nothing changed for a reader, so a piece that is killed at
//! any of its statements is counted again, and nothing twice. It takes no lock: of two that run at once the first one names
//! its numbers, and the other sees that and does its piece again. The table counts on by its old rows until a count of all
//! ends.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::time::{Duration, Instant};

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
    /// The numbers are by the newest relay map too, or a count of all is asked for that makes them so.
    Map,
    /// A removal took a part of what the piece read, or another writer said meanwhile what counts: it is counted again.
    Again,
    /// The table lacks nothing.
    Nothing,
}

/// What becomes of the numbers of now when all is counted again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Before {
    /// They count until the end, and what a removal took from the record comes from them.
    Stands,
    /// Nothing counts until the end.
    Goes,
}

/// Whether `count` has something to do with the closed day `closed`.
pub async fn is_due(store: &Store, count: &Count, closed: u16) -> Result<bool, Error> {
    let counts = Counts::read(store, count).await?;
    let map = counted::map(store).await?;
    Ok(next(count, &counts, closed, map) != Next::Nothing)
}

/// What a count has to do now.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Days(Counted),
    All(Counted),
    /// To look whether the newest relay map changes the numbers.
    Map(Counted),
    Nothing,
}

/// The days first, by the map that the table is of, so no page waits for a count of all. All is counted again when nothing
/// stands, by another rule, and by another relay map when that changes a number: no stranger brings more than one of these
/// in `canon::RELOAD_AGE`.
fn next(count: &Count, counts: &Counts, closed: u16, map: u32) -> Next {
    let rule = counted::rule(count);
    let of_this_rule =
        |counted: &Option<Counted>| counted.clone().filter(|counted| counted.rule == rule);
    let (stands, coming) = (of_this_rule(&counts.stands), of_this_rule(&counts.coming));
    match (stands, coming) {
        (Some(stands), _) if stands.day < closed => Next::Days(stands),
        (_, Some(coming)) => Next::All(coming),
        (Some(stands), None) if stands.map == map => Next::Nothing,
        (Some(stands), None) => Next::Map(stands),
        (None, None) => Next::All(from_nothing(count, closed, map)),
    }
}

/// A count of all with no month done.
fn from_nothing(count: &Count, closed: u16, map: u32) -> Counted {
    Counted {
        day: closed,
        map,
        rule: counted::rule(count),
        ..Counted::default()
    }
}

impl Counter<'_> {
    /// Does the next piece of `count`.
    pub async fn piece(&self, count: &Count) -> Result<Piece, Error> {
        // Before all that the piece reads.
        let ground = counted::ground(self.store, count).await?;
        let mut counts = Counts::read(self.store, count).await?;
        let map = counted::map(self.store).await?;
        let did = match next(count, &counts, self.closed, map) {
            Next::Nothing => return Ok(Piece::Nothing),
            Next::Map(stands) => {
                if self.moves(count, stands.map, map).await? {
                    counts.coming = Some(from_nothing(count, self.closed, map));
                } else {
                    counts.stands = Some(Counted { map, ..stands });
                }
                Piece::Map
            }
            Next::Days(mut stands) => {
                let days = (stands.day + 1, self.closed);
                self.fill(count, &mut stands, days, Range::ALL).await?;
                stands.day = self.closed;
                counts.stands = Some(stands);
                Piece::Days
            }
            Next::All(mut coming) => {
                let month = counted::next_month(self.store, count.reads, coming.month).await?;
                // After its last month the days that closed meanwhile.
                let (days, range) = match month {
                    Some(month) => ((0, coming.day), Range::of_month(month)?),
                    None => ((coming.day + 1, self.closed), Range::ALL),
                };
                if days.0 <= days.1 {
                    self.fill(count, &mut coming, days, range).await?;
                    let taken = if counts.stands.is_some() {
                        counted::taken_from_rows(count)
                    } else {
                        counted::taken_from_copies(count)
                    };
                    self.keep(count, &mut coming, days, month, &taken).await?;
                }
                coming.month = month;
                if let Some(month) = month {
                    counts.coming = Some(coming);
                    Piece::Month(month)
                } else {
                    coming.day = self.closed;
                    (counts.stands, counts.coming) = (Some(coming), None);
                    Piece::All
                }
            }
        };
        // A removal says what it takes before it takes the first row, and a statement reads the parts that it opened to
        // their end: so on the same ground all that was read was whole. Between this look and the write stands no lock:
        // what another one writes in that moment is lost, so a piece of it is counted again, and `all` asks once more.
        if counted::ground(self.store, count).await? != ground {
            return Ok(Piece::Again);
        }
        counts.write(self.store, count).await?;
        if matches!(did, Piece::Days | Piece::All) {
            // A reader that began before can still read what counted then.
            let yesterday = clock::now_ms() - DAY_MS;
            counted::sweep(self.store, count, counted::number(yesterday, 0)).await?;
        }
        Ok(did)
    }

    /// Asks for a count of all and does it to its end. `tell` hears of each piece, with its time. `Nothing`: another writer
    /// wrote over the request, so the numbers are of a count that began before it.
    pub async fn all(
        &self,
        count: &Count,
        before: Before,
        tell: impl Fn(Piece, Duration),
    ) -> Result<Piece, Error> {
        let begins = |counted: Option<Counted>| counted?.fills.first().copied();
        let known = Counts::read(self.store, count).await?;
        let known = [known.stands, known.coming].map(begins);
        self.again(count, before).await?;
        loop {
            let start = Instant::now();
            let did = self.piece(count).await?;
            tell(did, start.elapsed());
            if matches!(did, Piece::All | Piece::Nothing) {
                break;
            }
        }
        let stands = begins(Counts::read(self.store, count).await?.stands);
        let is_known = stands.is_some() && known.contains(&stands);
        Ok(if is_known { Piece::Nothing } else { Piece::All })
    }

    /// Asks for a count of all, which the next pieces do.
    pub async fn again(&self, count: &Count, before: Before) -> Result<(), Error> {
        let mut counts = Counts::read(self.store, count).await?;
        let map = counted::map(self.store).await?;
        counts.coming = Some(from_nothing(count, self.closed, map));
        if before == Before::Goes {
            counts.stands = None;
        }
        Ok(counts.write(self.store, count).await?)
    }

    /// Whether the relay map `map` changes a number that is by the map `from`.
    async fn moves(&self, count: &Count, from: u32, map: u32) -> Result<bool, Error> {
        let moved = self.store.job_query(count.reads.moved, count.table)?;
        let moved = moved.param("from", from).param("map", map);
        let _turn = self.turn(Bulk::MayStart).await?;
        let row: Option<u8> = moved.fetch_optional().await.map_err(failed(count))?;
        Ok(row.is_some())
    }

    /// Adds what counted on the days `first` to `last` before a removal took it from the record, of one month of `created_at`
    /// or of all, by the statement `taken`.
    async fn keep(
        &self,
        count: &Count,
        to: &mut Counted,
        (first, last): (u16, u16),
        month: Option<u32>,
        taken: &str,
    ) -> Result<(), Error> {
        let fill = counted::number(clock::now_ms(), RandomState::new().hash_one(month));
        let taken = self.store.job_query(taken, count.table)?;
        let taken = taken.param("fill", fill).param("month", month);
        let taken = taken
            .param("first", came(count, first))
            .param("last", came(count, last));
        self.send(count, taken, Bulk::MayStart).await?;
        self.add(count, to, vec![fill]).await
    }

    /// Counts the events of `range` on the days `first` to `last`, or on every day to `last` with a `first` of 0, and adds
    /// the numbers of the statements to `to`. A statement that has not enough memory is cut in two, down to one event: that
    /// has no more rows than there are addresses, so one that does not fit is an error of this host and no work of a
    /// stranger.
    async fn fill(
        &self,
        count: &Count,
        to: &mut Counted,
        (first, last): (u16, u16),
        range: Range,
    ) -> Result<(), Error> {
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
                    .param("map", to.map)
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
        self.add(count, to, fills).await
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
