//! What the nights counted: the results of `counted` in one state, by month, by kind and by relay. They change once a night, so
//! the callers of one class share what was read of a state (`Shared`), and the next night replaces it.

mod cited;
mod delays;
mod lists;
mod losses;
mod pubkeys;
mod sets;
mod tags;
mod zaps;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, PoisonError};

use bigbrotr_core::doc::ProblemField;
use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::page::{CountedTo, Step};
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::{Count, Counts, Course, EVENTS, Moved, OverTime, Thing, Value};
use clickhouse::Row;
use serde::Deserialize;
use tokio::sync::OnceCell;

pub(crate) use self::cited::WAYS;
pub(crate) use self::delays::Delays;
pub(crate) use self::losses::{Deleted, Lost, LostBy};
pub(crate) use self::pubkeys::{Cohort, Step as Volume};
pub(crate) use self::sets::{ForMost, Group};
pub(crate) use self::tags::{Facets, OfTag, OfValue, TAG_TEXT, TagsAsked};
use crate::ReadError;
use crate::error::invalid;
use crate::reader::{Reader, whole};

/// The first month of a chart: what is written in earlier ones is few and mostly not true.
const FIRST: (i32, u32) = (2021, 1);
/// So many kinds stand beside other things, and then the others as one.
const KINDS: usize = 8;
/// So many relays are compared, and only those with so many events.
const LARGEST: usize = 1_000;
const LEAST: u64 = 1_000;
/// A share of fewer events of a sample is not said.
const ENOUGH: u64 = 1_000;

/// The events of a month of `created_at`, or of a kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sum {
    /// The month as a partition value, or the kind.
    pub(crate) of: u32,
    pub(crate) events: u64,
    /// Those that one relay or more still has, and their copies.
    pub(crate) found: u64,
    pub(crate) copies: u64,
    pub(crate) on_one: u64,
}

impl Sum {
    pub(crate) fn of(all: &[Sum]) -> Sum {
        all.iter().fold(Sum::default(), |sum, one| Sum {
            of: 0,
            events: sum.events + one.events,
            found: sum.found + one.found,
            copies: sum.copies + one.copies,
            on_one: sum.on_one + one.on_one,
        })
    }

    /// The relays of an event, on average over those that one or more still has.
    pub(crate) fn average(&self) -> Option<f64> {
        (self.found > 0).then(|| num::float(self.copies) / num::float(self.found))
    }

    pub(crate) fn share_on_one(&self) -> Option<f64> {
        (self.found > 0).then(|| num::float(self.on_one) / num::float(self.found))
    }
}

/// A number of a month; `None` where nothing says it.
pub(crate) type Number = fn(&Sum) -> Option<f64>;

/// The events of a relay, by its number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OfRelay {
    pub(crate) relay: u32,
    /// Those that it ever had.
    pub(crate) events: u64,
    /// Of these, those that no other relay ever had.
    pub(crate) on_no_other: u64,
}

/// Two relays, by their numbers, the lower one first, and the events that both ever had.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pair {
    pub(crate) one: u32,
    pub(crate) other: u32,
    pub(crate) events: u64,
}

/// The events of each month and kind.
#[derive(Debug, Default)]
pub(crate) struct Cells(Vec<(u32, Sum)>);

impl Cells {
    /// By the month written in the events, in order; of the kinds that `is_of` takes. 0 is all time before 2020 and 1 all from
    /// 2040.
    pub(crate) fn months(&self, is_of: impl Fn(u16) -> bool) -> Vec<Sum> {
        let is_of = |sum: &Sum| u16::try_from(sum.of).is_ok_and(&is_of);
        let cells = self.0.iter().filter(|(_, sum)| is_of(sum));
        sums(cells.map(|(month, sum)| Sum { of: *month, ..*sum }))
    }

    /// By kind, the most events first.
    pub(crate) fn kinds(&self) -> Vec<Sum> {
        let mut kinds = sums(self.0.iter().map(|(_, sum)| *sum));
        kinds.sort_by_key(|one| (std::cmp::Reverse(one.events), one.of));
        kinds
    }
}

/// One of each `of`, in order.
fn sums(all: impl Iterator<Item = Sum>) -> Vec<Sum> {
    let mut by: BTreeMap<u32, Sum> = BTreeMap::new();
    for one in all {
        let sum = by.entry(one.of).or_default();
        *sum = Sum {
            of: one.of,
            ..Sum::of(&[*sum, one])
        };
    }
    by.into_values().collect()
}

/// The newest row of `counted`.
#[derive(Clone, Debug)]
struct Newest {
    number: u32,
    day: u16,
    /// Up to when it counted that day, in Unix seconds, when it was not over.
    open_until: Option<u64>,
    parts: Vec<PartOf>,
}

/// One of the counts that stand together.
#[derive(Clone, Copy, Debug)]
struct PartOf {
    number: u32,
    day: u16,
    /// What it says of sets of relays is of one event in so many.
    sample: u8,
}

/// The same as the client library reads it: it knows no tuple with names.
#[derive(Debug, Row, Deserialize)]
struct Counted {
    number: u32,
    day: u16,
    open_until: u32,
    counts: Vec<u32>,
    days: Vec<u16>,
    samples: Vec<u8>,
}

/// One state of the counts, and what was read of it.
pub(crate) struct Night {
    newest: Newest,
    cells: OnceCell<Cells>,
    relays: OnceCell<HashMap<u32, OfRelay>>,
    on_relays: OnceCell<HashMap<u16, u64>>,
    pairs: OnceCell<Vec<Pair>>,
}

impl Night {
    fn new(newest: Newest) -> Night {
        Night {
            newest,
            cells: OnceCell::new(),
            relays: OnceCell::new(),
            on_relays: OnceCell::new(),
            pairs: OnceCell::new(),
        }
    }

    /// The last day that it holds.
    pub(crate) fn day(&self) -> Date {
        Date::from_days(self.newest.day.into())
    }

    /// Up to when its numbers are true.
    pub(crate) fn to(&self) -> CountedTo {
        match self.newest.open_until {
            Some(until) => CountedTo::Open(self.day(), until),
            None => CountedTo::Day(self.day()),
        }
    }

    /// `number IN (…)`, of the counts in which `is_in` is true for their day.
    fn numbers(&self, is_in: impl Fn(u16) -> bool) -> String {
        let numbers = self.newest.parts.iter().filter(|one| is_in(one.day));
        let numbers: Vec<String> = numbers.map(|one| one.number.to_string()).collect();
        format!("number IN ({})", numbers.join(", "))
    }

    pub(crate) fn all(&self) -> String {
        self.numbers(|_| true)
    }

    /// The same counts as they were at the end of `day`; `None`: the first count is of a later one.
    pub(crate) fn at(&self, day: Date) -> Option<Night> {
        let day = u16::try_from(day.days()).ok()?;
        let parts = self.newest.parts.iter().filter(|one| one.day <= day);
        let parts: Vec<PartOf> = parts.copied().collect();
        let PartOf { number, day, .. } = *parts.iter().max_by_key(|one| (one.day, one.number))?;
        Some(Night::new(Newest {
            number,
            day,
            open_until: self.newest.open_until.filter(|_| day == self.newest.day),
            parts,
        }))
    }

    /// The first day that was counted.
    pub(crate) fn first_day(&self) -> Date {
        let first = self.newest.parts.iter().map(|one| one.day).min();
        Date::from_days(first.unwrap_or(self.newest.day).into())
    }

    /// The last full month on its day, as a partition value.
    fn full_month(&self) -> u32 {
        value(self.full_month_start())
    }

    /// Its first day.
    pub(crate) fn full_month_start(&self) -> Date {
        let next = Date::from_days(self.day().days() + 1).month_start();
        Date::from_days(next.days() - 1).month_start()
    }

    /// What is counted of sets of relays is of one event in so many; 1: of all.
    pub(crate) fn one_in(&self) -> u8 {
        let number = self.newest.number;
        let own = self.newest.parts.iter().find(|one| one.number == number);
        own.map_or(1, |one| one.sample.max(1))
    }

    /// The share that `part` is of `all`, both events of the sample; `None` where there are too few to say it.
    pub(crate) fn share(&self, part: u64, all: u64) -> Option<f64> {
        let least = if self.one_in() > 1 { ENOUGH } else { 1 };
        (all >= least).then(|| num::float(part) / num::float(all))
    }

    /// The same as it stands in a table.
    pub(crate) fn share_value(&self, part: u64, all: u64) -> Value {
        match self.share(part, all) {
            Some(share) => share.into(),
            None if self.one_in() > 1 => Value::TooFew,
            None => Value::NoData,
        }
    }

    pub(crate) async fn cells(&self, db: Reader<'_>) -> Result<&Cells, ReadError> {
        let read = || async {
            let sum = |of: &str| format!("toUInt64(greatest({of}, 0))");
            let sql = format!(
                "SELECT month, toUInt32(kind) AS of, {}, {}, {}, {} FROM bigbrotr.copies_per_event WHERE {} \
                 GROUP BY month, of HAVING sumIf(events, by = 'ever') > 0 ORDER BY month, of",
                sum("sumIf(events, by = 'ever')"),
                sum("sumIf(events, by = 'now' AND relays > 0)"),
                sum("sumIf(events * relays, by = 'now')"),
                sum("sumIf(events, by = 'now' AND relays = 1)"),
                self.all()
            );
            let rows: Vec<(u32, u32, u64, u64, u64, u64)> =
                db.rows("the counted events", &sql).await?;
            let cell = |(month, of, events, found, copies, on_one)| {
                let sum = Sum {
                    of,
                    events,
                    found,
                    copies,
                    on_one,
                };
                (month, sum)
            };
            Ok(Cells(rows.into_iter().map(cell).collect()))
        };
        self.cells.get_or_try_init(read).await
    }

    /// The events by the number of relays that still have each, of every kind or of `kind`.
    pub(crate) async fn by_relays(
        &self,
        kind: Option<u16>,
        db: Reader<'_>,
    ) -> Result<Vec<(u32, u64)>, ReadError> {
        let only = kind.map_or(String::new(), |kind| format!(" AND kind = {kind}"));
        let sql = format!(
            "SELECT relays, toUInt64(sum(events)) FROM bigbrotr.copies_per_event WHERE {} AND by = 'now'{only} \
             GROUP BY relays HAVING sum(events) > 0 ORDER BY relays",
            self.all()
        );
        db.rows("events by their relays", &sql).await
    }

    /// On how many relays each kind is.
    pub(crate) async fn on_relays(&self, db: Reader<'_>) -> Result<&HashMap<u16, u64>, ReadError> {
        let read = || async {
            let sql = format!(
                "SELECT kind, count() FROM (SELECT kind, relay_id FROM bigbrotr.relay_kind_month WHERE {} \
                 GROUP BY kind, relay_id HAVING sum(held) > 0) GROUP BY kind",
                self.all()
            );
            let rows: Vec<(u16, u64)> = db.rows("relays of each kind", &sql).await?;
            Ok(rows.into_iter().collect())
        };
        self.on_relays.get_or_try_init(read).await
    }

    /// What each two of the `LARGEST` relays have in common, the most events first.
    pub(crate) async fn pairs(&self, db: Reader<'_>) -> Result<&[Pair], ReadError> {
        let read = || async {
            let largest = largest(self.relays(db).await?);
            if largest.len() < 2 {
                return Ok(Vec::new());
            }
            let ids: Vec<String> = largest.iter().map(|one| one.relay.to_string()).collect();
            let ids = ids.join(", ");
            let sql = format!(
                "SELECT relay_id, other, toUInt64(sum(events)) AS n FROM bigbrotr.events_in_common \
                 WHERE {} AND relay_id IN ({ids}) AND other IN ({ids}) \
                 GROUP BY relay_id, other HAVING sum(events) > 0 ORDER BY n DESC, relay_id, other",
                self.all()
            );
            let rows: Vec<(u32, u32, u64)> = db.rows("events in common", &sql).await?;
            let pair = |(one, other, events)| Pair { one, other, events };
            Ok(rows.into_iter().map(pair).collect())
        };
        self.pairs.get_or_try_init(read).await.map(Vec::as_slice)
    }

    /// By the number of the relay. One that is not there has no event.
    pub(crate) async fn relays(&self, db: Reader<'_>) -> Result<&HashMap<u32, OfRelay>, ReadError> {
        let read = || async {
            let sql = format!(
                "SELECT relay_id, toUInt64(greatest(sum(events), 0)), toUInt64(greatest(sumIf(events, others = 0), 0)) \
                 FROM bigbrotr.relay_others_month WHERE {} GROUP BY relay_id HAVING sum(events) > 0",
                self.all()
            );
            let rows: Vec<(u32, u64, u64)> = db.rows("events of each relay", &sql).await?;
            let of = |(relay, events, on_no_other)| {
                let of = OfRelay {
                    relay,
                    events,
                    on_no_other,
                };
                (relay, of)
            };
            Ok(rows.into_iter().map(of).collect())
        };
        self.relays.get_or_try_init(read).await
    }

    /// The copies of each relay that are no longer found and were `days` before, less those that were found again; the most
    /// first. `None`: no state is so old. Of 30 days `lost_30_days` says more, and has each copy that was found again apart.
    pub(crate) async fn lost(
        &self,
        days: u16,
        db: Reader<'_>,
    ) -> Result<Option<Vec<(u32, u64)>>, ReadError> {
        let Some(before) = self.newest.day.checked_sub(days) else {
            return Ok(None);
        };
        if !self.newest.parts.iter().any(|one| one.day <= before) {
            return Ok(None);
        }
        let sql = format!(
            "SELECT relay_id, toUInt64(sum(events - held)) AS lost FROM bigbrotr.relay_day WHERE {} \
             GROUP BY relay_id HAVING sum(events - held) > 0 ORDER BY lost DESC, relay_id",
            self.numbers(|day| day > before)
        );
        db.rows("copies no longer found", &sql).await.map(Some)
    }
}

impl<'q> Reader<'q> {
    /// The newest state of the counts; `None` before the first night.
    pub(crate) async fn night(self) -> Result<Option<Arc<Night>>, ReadError> {
        let sql = "WITH (SELECT (groupArray(number), groupArray(sample)) FROM bigbrotr.counted) AS of \
                   SELECT number, day, if(toUnixTimestamp(until) < (toUInt64(day) + 1) * 86400, toUnixTimestamp(until), 0) AS open_until, \
                          arrayMap(one -> one.1, numbers) AS counts, arrayMap(one -> one.2, numbers) AS days, \
                          arrayMap(one -> of.2[indexOf(of.1, one.1)], numbers) AS samples \
                   FROM bigbrotr.counted ORDER BY number DESC LIMIT 1";
        let newest: Vec<Counted> = self.rows("the newest count", sql).await?;
        let Some(newest) = newest.into_iter().next() else {
            return Ok(None);
        };
        let parts = newest.counts.into_iter().zip(newest.days);
        let parts = parts.zip(newest.samples);
        let part = |((number, day), sample)| PartOf {
            number,
            day,
            sample,
        };
        let newest = Newest {
            number: newest.number,
            day: newest.day,
            open_until: (newest.open_until > 0).then_some(newest.open_until.into()),
            parts: parts.map(part).collect(),
        };
        let Some(shared) = &self.query.shared else {
            return Ok(Some(Arc::new(Night::new(newest))));
        };
        let mut held = shared.night.lock().unwrap_or_else(PoisonError::into_inner);
        let same = held.as_ref();
        if let Some(night) = same.filter(|night| night.newest.number == newest.number) {
            return Ok(Some(Arc::clone(night)));
        }
        let night = Arc::new(Night::new(newest));
        *held = Some(Arc::clone(&night));
        Ok(Some(night))
    }

    /// The counts that `asked` names with `as_of`, a day; the newest ones without it.
    pub(crate) async fn night_of(self, asked: &Asked) -> Result<Option<Arc<Night>>, ReadError> {
        let newest = self.night().await?;
        let Some(day) = asked.get("as_of") else {
            return Ok(newest);
        };
        let wrong = |reason: String| invalid(vec![ProblemField::new("as_of", reason)]);
        let day = Date::parse_day(day).ok_or_else(|| wrong("a day, as 2026-11-30".to_owned()))?;
        let Some(newest) = newest else {
            return Err(wrong("nothing is counted yet".to_owned()));
        };
        let first = newest.first_day();
        let night = newest.at(day);
        let night = night.ok_or_else(|| wrong(format!("the first count is of {first}")))?;
        Ok(Some(Arc::new(night)))
    }
}

/// The largest relays by their events, the most first: with fewer events than `LEAST` two relays have much in common by chance.
pub(crate) fn largest(all: &HashMap<u32, OfRelay>) -> Vec<OfRelay> {
    let of = all.values().filter(|one| one.events >= LEAST);
    let mut of: Vec<OfRelay> = of.copied().collect();
    of.sort_by_key(|one| (std::cmp::Reverse(one.events), one.relay));
    of.truncate(LARGEST);
    of
}

/// A month as a partition value.
pub(crate) fn value(month: Date) -> u32 {
    let (year, month, _) = month.ymd();
    year.unsigned_abs() * 100 + month
}

/// The months of a chart up to that of `day`, each with what is known of it.
fn steps<T: Copy>(day: Date, months: impl Iterator<Item = (u32, T)>) -> (Date, Vec<Option<T>>) {
    let (year, month) = FIRST;
    let start = Date::new(year, month, 1).unwrap_or(day);
    let by_month: HashMap<u32, T> = months.collect();
    let mut steps = Vec::new();
    let mut at = start;
    while at <= day.month_start() {
        steps.push(by_month.get(&value(at)).copied());
        at = at.next_month();
    }
    (start, steps)
}

/// The events of each month, as a cell of a table.
pub(crate) fn by_month(day: Date, months: &[Sum]) -> Value {
    number_by_month(
        day,
        months.iter().map(|one| (one.of, num::float(one.events))),
    )
}

/// The same of any number of the months.
pub(crate) fn number_by_month(day: Date, months: impl Iterator<Item = (u32, f64)>) -> Value {
    let (start, steps) = steps(day, months);
    Value::Months(start, steps)
}

/// The events by the relays that have each, in steps.
pub(crate) fn copies(by_relays: &[(u32, u64)]) -> Counts {
    const STEPS: [(u32, u32); 7] = [
        (0, 0),
        (1, 1),
        (2, 2),
        (3, 5),
        (6, 10),
        (11, 100),
        (101, u32::MAX),
    ];
    in_steps(&STEPS, by_relays)
}

/// The same where relays with nearly the same events count as one, from events of which one in `one_in` was counted.
fn copies_apart(by_copies: &[(u32, u64)], one_in: u8) -> Counts {
    const STEPS: [(u32, u32); 6] = [(1, 1), (2, 2), (3, 5), (6, 10), (11, 100), (101, u32::MAX)];
    Counts {
        columns: vec![EVENTS.one_in(one_in)],
        approximate: one_in > 1,
        ..in_steps(&STEPS, by_copies)
    }
}

/// The events by a number, in `steps` of it: from, to.
pub(crate) fn in_steps(steps: &[(u32, u32)], all: &[(u32, u64)]) -> Counts {
    let step = |(from, to): &(u32, u32)| {
        let of = all.iter().filter(|(n, _)| (*from..=*to).contains(n));
        let to = (*to < u32::MAX).then_some(u64::from(*to));
        let thing = Thing::Range(Some((*from).into()), to, Unit::Count);
        (thing, of.map(|(_, events)| events).sum())
    };
    let whole = all.iter().map(|(_, events)| events).sum();
    Counts::parts(EVENTS, steps.iter().map(step).collect(), whole)
}

/// `counts` of each month from `FIRST` to that of `day`, which is not over. What a count has now is its last month that is over.
pub(crate) fn over_months(day: Date, months: &[Sum], counts: &[(Count, Number)]) -> OverTime {
    let (start, steps) = steps(day, months.iter().map(|one| (one.of, *one)));
    let course = |(count, of): &(Count, Number)| {
        let values: Vec<Option<f64>> = steps.iter().map(|one| one.as_ref().and_then(of)).collect();
        let back = |n: usize| values.iter().rev().nth(n).copied().flatten();
        Course {
            count: *count,
            now: back(1).map(|now| Moved {
                now,
                before: back(2),
            }),
            values,
        }
    };
    OverTime {
        start,
        step: Step::Month,
        open: true,
        counts: counts.iter().map(course).collect(),
        read_from: None,
    }
}

/// The events of each month or kind, in their order.
pub(crate) fn summed(all: impl Iterator<Item = (u32, u64)>) -> Vec<Sum> {
    let mut sums: BTreeMap<u32, u64> = BTreeMap::new();
    for (of, events) in all {
        *sums.entry(of).or_default() += events;
    }
    let sum = |(of, events)| Sum {
        of,
        events,
        ..Sum::default()
    };
    sums.into_iter().map(sum).collect()
}

/// The numbers of `bits` bits to `bits + more - 1` bits, as from and to; of 0 bits is the 0 alone.
pub(crate) fn of_bits(bits: u32, more: u32, unit: Unit) -> Thing {
    let Some(low) = bits.checked_sub(1) else {
        return Thing::Range(Some(0), Some(0), unit);
    };
    let top = 1_u64.checked_shl(low + more).map_or(u64::MAX, |n| n - 1);
    Thing::Range(
        Some(1_u64.checked_shl(low).unwrap_or(u64::MAX)),
        Some(top),
        unit,
    )
}

/// The first kinds by their events, and the others together.
pub(crate) fn kinds_of(kinds: &[Sum]) -> Counts {
    let (first, others) = kinds.split_at(KINDS.min(kinds.len()));
    let kind = |one: &Sum| Some((Thing::Kind(u16::try_from(one.of).ok()?), one.events));
    let mut rows: Vec<(Thing, u64)> = first.iter().filter_map(kind).collect();
    if !others.is_empty() {
        rows.push((Thing::Others(whole(others.len())), Sum::of(others).events));
    }
    Counts {
        total: Some(whole(kinds.len())),
        ..Counts::parts(EVENTS, rows, Sum::of(kinds).events)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_bits_of_a_number_are_a_range() {
        let of = |bits, more| match super::of_bits(bits, more, super::Unit::Bytes) {
            super::Thing::Range(from, to, _) => (from, to),
            _ => (None, None),
        };
        for (bits, more, from, to) in [(0, 1, 0, 0), (1, 1, 1, 1), (5, 1, 16, 31), (7, 2, 64, 255)]
        {
            assert_eq!(of(bits, more), (Some(from), Some(to)), "{bits} {more}");
        }
        assert_eq!(of(64, 1), (Some(1 << 63), Some(u64::MAX)));
    }

    use bigbrotr_pages::shape::{AVERAGE_COPIES, Value};

    use super::*;

    #[test]
    fn a_month_has_its_place_and_the_open_one_is_not_now() {
        let sum = |of, events, found, copies| Sum {
            of,
            events,
            found,
            copies,
            on_one: 0,
        };
        // the months 0, 202012 and 202104 are not in a chart up to March 2021
        let months = [
            sum(0, 9, 9, 9),
            sum(202_012, 8, 8, 8),
            sum(202_101, 4, 4, 6),
            sum(202_103, 5, 0, 0),
            sum(202_104, 7, 7, 7),
        ];
        let day = Date::new(2021, 3, 9).unwrap();
        let events = |one: &Sum| Some(num::float(one.events));
        let made = over_months(
            day,
            &months,
            &[(EVENTS, events), (AVERAGE_COPIES, Sum::average)],
        );
        let values: Vec<_> = made.counts.iter().map(|one| one.values.clone()).collect();
        assert_eq!(
            values,
            [[Some(4.0), None, Some(5.0)], [Some(1.5), None, None]]
        );
        // February is over and has no event
        assert!(made.counts.iter().all(|one| one.now.is_none()));

        let day = Date::new(2021, 2, 1).unwrap();
        let made = over_months(day, &months, &[(EVENTS, events)]);
        let now = made.counts[0].now.unwrap();
        assert_eq!((now.now, now.before), (4.0, None));
    }

    #[test]
    fn a_state_of_the_past_is_the_numbers_up_to_its_day() {
        let night = Night::new(Newest {
            number: 9,
            day: 40,
            open_until: None,
            parts: [(3, 31), (8, 39), (9, 40)]
                .map(|(number, day)| PartOf {
                    number,
                    day,
                    sample: 1,
                })
                .into(),
        });
        assert_eq!(night.all(), "number IN (3, 8, 9)");
        assert_eq!(night.numbers(|day| day > 31), "number IN (8, 9)");
    }

    #[test]
    fn the_rows_of_the_kinds_are_all_events() {
        for (kinds, rows, last) in [(3, 3, 1), (8, 8, 1), (9, 9, 1), (12, 9, 4)] {
            let sum = |of| Sum {
                of,
                events: 1,
                ..Sum::default()
            };
            let all: Vec<Sum> = (0..kinds).map(sum).collect();
            let made = kinds_of(&all);
            let of = u64::from(kinds);
            assert_eq!((made.total, made.whole), (Some(of), Some(of)));
            assert_eq!(made.rows.len(), rows, "{kinds}");
            let (_, values) = made.rows.last().unwrap();
            let is = matches!(values[..], [Value::Number(n)] if num::whole(n) == last);
            assert!(is, "{kinds}: {values:?}");
        }
    }
}
