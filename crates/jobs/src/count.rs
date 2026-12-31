//! Counts the statistics of `core::questions` from the record, one piece after the other: the closed days that a table lacks,
//! then, when it needs one, a month of a count of all. Each `INSERT` has a number of its own, and the last thing that a
//! piece does is to name its numbers in `counted`. Before that nothing changed for a reader, so a piece that is killed at
//! any of its statements is counted again, and nothing twice; and it takes no lock, because two that run at once name two
//! right answers. The table counts on by its old rows until a count of all ends.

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

/// The second of `created_at` in the middle of a piece, by a sample of its arrivals. It reads no id and groups nothing, so it
/// fits where the piece did not.
const MIDDLE: &str = "\
SELECT arraySort(groupArraySample(999)(created_at) AS some)[intDiv(length(some) + 1, 2)]
FROM sightings
WHERE created_at BETWEEN {from_s:UInt64} AND {to_s:UInt64} AND method IN ('live', 'live_auth') AND src = 0
  AND ({first:Date} = toDate(0) OR ins BETWEEN toUInt16({first:Date}) AND toUInt16({last:Date}) + 1)";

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
    /// A removal took a part of what the piece read: it is counted again without that.
    Again,
    /// The table lacks nothing.
    Nothing,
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
    Nothing,
}

/// The days first, by the map that the table is of, so no page waits for a count of all. All is counted again when nothing
/// stands, when the statement is another one, and when the relay map is, for that at most once for each closed day.
fn next(count: &Count, counts: &Counts, closed: u16, map: u32) -> Next {
    let rule = counted::rule(count);
    let of_this_rule =
        |counted: &Option<Counted>| counted.clone().filter(|counted| counted.rule == rule);
    let (stands, coming) = (of_this_rule(&counts.stands), of_this_rule(&counts.coming));
    match (stands, coming) {
        (Some(stands), _) if stands.day < closed => Next::Days(stands),
        (_, Some(coming)) => Next::All(coming),
        (Some(stands), None) if stands.map == map || stands.began == closed => Next::Nothing,
        _ => Next::All(from_nothing(count, closed, map)),
    }
}

/// A count of all with no month done.
fn from_nothing(count: &Count, closed: u16, map: u32) -> Counted {
    Counted {
        day: closed,
        began: closed,
        map,
        rule: counted::rule(count),
        ..Counted::default()
    }
}

impl Counter<'_> {
    /// Does the next piece of `count`.
    pub async fn piece(&self, count: &Count) -> Result<Piece, Error> {
        let mut counts = Counts::read(self.store, count).await?;
        let map = counted::map(self.store).await?;
        let gone = counted::gone(self.store).await?;
        let did = match next(count, &counts, self.closed, map) {
            Next::Nothing => return Ok(Piece::Nothing),
            Next::Days(mut stands) => {
                let days = (stands.day + 1, self.closed);
                self.fill(count, &mut stands, days, Range::ALL).await?;
                stands.day = self.closed;
                counts.stands = Some(stands);
                Piece::Days
            }
            Next::All(mut coming) => {
                let month = counted::next_month(self.store, coming.month).await?;
                // After its last month the days that closed meanwhile.
                let (days, range) = match month {
                    Some(month) => ((0, coming.day), Range::of_month(month)?),
                    None => ((coming.day + 1, self.closed), Range::ALL),
                };
                if days.0 <= days.1 {
                    self.fill(count, &mut coming, days, range).await?;
                    let stands = counts.stands.is_some();
                    self.keep(count, &mut coming, days, month, stands).await?;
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
        // their end: so with nothing more gone, all that was read was whole.
        if counted::gone(self.store).await? != gone {
            return Ok(Piece::Again);
        }
        counts.write(self.store, count).await?;
        if !matches!(did, Piece::Month(_)) {
            // A reader that began before can still read what counted then.
            let yesterday = clock::now_ms() - DAY_MS;
            counted::sweep(self.store, count, number(yesterday, 0)).await?;
        }
        Ok(did)
    }

    /// Asks for a count of all, which the next pieces do. `keeps`: with what a removal took from the record; without it
    /// nothing counts until the end.
    pub async fn again(&self, count: &Count, keeps: bool) -> Result<(), Error> {
        let mut counts = Counts::read(self.store, count).await?;
        counts.coming = Some(from_nothing(
            count,
            self.closed,
            counted::map(self.store).await?,
        ));
        counts.stands = counts.stands.filter(|_| keeps);
        Ok(counts.write(self.store, count).await?)
    }

    /// Adds what counted on the days `first` to `last` before a removal took it from the record, of one month of `created_at`
    /// or of all (`counted::kept`).
    async fn keep(
        &self,
        count: &Count,
        to: &mut Counted,
        (first, last): (u16, u16),
        month: Option<u32>,
        stands: bool,
    ) -> Result<(), Error> {
        let fill = number(clock::now_ms(), RandomState::new().hash_one(month));
        let kept = self
            .store
            .job_query(&counted::kept(count, stands), count.table)?;
        let kept = kept.param("fill", fill).param("month", month);
        let kept = kept
            .param("first", came(count, first))
            .param("last", came(count, last));
        self.send(count, kept, false).await?;
        self.add(count, to, vec![fill]).await
    }

    /// Counts the events of `range` on the days `first` to `last`, or on every day to `last` with a `first` of 0, and adds
    /// the numbers of the statements to `to`. A statement that has not enough memory is cut in two; one event that has not
    /// is named in `left_out`, and the others count.
    async fn fill(
        &self,
        count: &Count,
        to: &mut Counted,
        (first, last): (u16, u16),
        range: Range,
    ) -> Result<(), Error> {
        let (mut waiting, mut fills) = (vec![range], Vec::new());
        while let Some(range) = waiting.pop() {
            let query = |sql| -> Result<Query, Error> {
                let query = self.store.job_query(sql, count.table)?;
                let query = query
                    .param("map", to.map)
                    .param("first", came(count, first));
                Ok(range.of(query.param("last", came(count, last))))
            };
            let fill = number(clock::now_ms(), RandomState::new().hash_one(range));
            let sent = self
                .send(count, query(count.insert)?.param("fill", fill), first > 0)
                .await;
            match sent {
                Ok(()) => fills.push(fill),
                Err(Error::Store(e)) if e.is_over_memory() => {
                    let (from, end) = range.seconds;
                    let middle = match from < end {
                        true => query(MIDDLE)?.fetch_one().await.map_err(failed(count))?,
                        false => from,
                    };
                    match range.halves(middle) {
                        Some((one, two)) => waiting.extend([two, one]),
                        None => to.left_out.push(format!("{from}:{:016x}", range.ids.0)),
                    }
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

    /// Sends one statement once the governor lets it go. The new days go on past the history guard and a count of all ends
    /// there, so that it holds up no job that frees the disk; that of a person waits.
    async fn send(&self, count: &Count, query: Query, days: bool) -> Result<(), Error> {
        let _turn: Option<Turn<'_>> = loop {
            match governor::may_start(self.store, self.disk_free_min, self.turns, days).await {
                Ok(turn) => break turn,
                Err(Bulk::Days) if self.turns.is_some() => return Err(Error::HistoryGuard),
                Err(_) => tokio::time::sleep(ASKS_EVERY).await,
            }
        };
        query.execute().await.map_err(failed(count))
    }
}

/// The day on which the events came first that count on `day`; 1970-01-01 for the day 0.
fn came(count: &Count, day: u16) -> String {
    Date::from_days(day.saturating_sub(count.waits_days).into()).to_string()
}

/// The number of a statement of the time `ms`: its day, and 47 random bits. So one of an older day is smaller.
fn number(ms: i64, random: u64) -> u64 {
    ms.div_euclid(DAY_MS).cast_unsigned() << 47 | random >> 17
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
