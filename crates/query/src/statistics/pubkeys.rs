//! The statistics of pubkeys, and of the hours in which events are written.

use std::collections::BTreeMap;

use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::{
    Count, Counts, EVENTS, Hours, Matrix, Measure, Moved, OverTime, PUBKEYS, Thing,
};
use bigbrotr_pages::statistics::{Block, Form, One};

use super::{block, fact, last_month};
use crate::ReadError;
use crate::counted::{Cohort, Night, Number, Volume, of_bits, over_months, summed};
use crate::reader::Reader;

/// The share of the events that so many pubkeys signed is the number of "most active".
const MOST: u64 = 100;
/// A pubkey with no event for so many days has signed its last one.
const SILENT: u16 = 90;
/// So many months of new pubkeys stand in the field.
const COHORTS: usize = 12;
const IN_30_DAYS: Count = Count::new("in_30_days", "In 30 days");

/// The pubkeys of each month.
fn by_month(steps: &[Volume]) -> Vec<(u32, u64)> {
    steps.iter().map(|one| (one.month, one.pubkeys)).collect()
}

fn months(day: Date, count: Count, all: impl Iterator<Item = (u32, u64)>) -> OverTime {
    let number: Number = |sum| Some(num::float(sum.events));
    over_months(day, &summed(all), &[(count, number)])
}

pub(super) fn active_over_time(day: Date, steps: &[Volume]) -> OverTime {
    months(day, PUBKEYS, by_month(steps).into_iter())
}

/// The share of the events of each month that its first pubkeys signed.
pub(super) fn most_active_over_time(day: Date, steps: &[Volume]) -> OverTime {
    let mut by: BTreeMap<u32, Vec<Volume>> = BTreeMap::new();
    for one in steps {
        by.entry(one.month).or_default().push(*one);
    }
    // a share as thousandths of a thousandth: the sums of the months are whole numbers
    const PARTS: f64 = 1e6;
    let share = |(month, steps): (u32, Vec<Volume>)| {
        let share = Volume::share_of_first(&steps, MOST)?;
        Some((month, num::whole(share * PARTS)))
    };
    let shares = summed(by.into_iter().filter_map(share));
    let number: Number = |sum| Some(num::float(sum.events) / PARTS);
    let count = Count::share("of_first_100", "Of the first 100");
    over_months(day, &shares, &[(count, number)])
}

/// The share of the new pubkeys of a month that signed an event in the month after it: of the newest month of which both are
/// over, and of the one before.
pub(super) fn after_one_month(day: Date, cohorts: &[Cohort]) -> Option<Moved> {
    let last = before(day.month_start(), 1);
    let share = |back: u32| {
        let (first, next) = (before(last, back + 1), before(last, back));
        again(cohorts, first, next)
    };
    Some(Moved {
        now: share(0)?,
        before: share(1),
    })
}

fn before(month: Date, months: u32) -> Date {
    (0..months).fold(month, |at, _| Date::from_days(at.days() - 1).month_start())
}

fn value(month: Date) -> u32 {
    let (year, month, _) = month.ymd();
    year.unsigned_abs() * 100 + month
}

/// The share of the pubkeys whose first event is of the month `first` that signed one in `later`.
fn again(cohorts: &[Cohort], first: Date, later: Date) -> Option<f64> {
    let (first, later) = (value(first), value(later));
    let of = |month: u32| -> u64 {
        let of = cohorts
            .iter()
            .filter(|one| one.first == first && one.month == month);
        of.map(|one| one.pubkeys).sum()
    };
    let new = of(first);
    (new > 0).then(|| num::float(of(later)) / num::float(new))
}

pub(super) async fn active(
    one: &mut One,
    night: &Night,
    kind: Option<u16>,
    db: Reader<'_>,
) -> Result<(), ReadError> {
    let steps = night.volume(kind, db).await?;
    let now = night.volume_30_days(kind, db).await?;
    let old = match night.a_month_ago() {
        Some(night) => {
            db.part(|db| async move { night.volume_30_days(kind, db).await })
                .await
        }
        None => None,
    };
    let over_time = active_over_time(night.day(), &steps);
    one.facts = vec![
        Measure {
            count: IN_30_DAYS,
            now: Some(Moved {
                now: num::float(Volume::pubkeys(&now)),
                before: old.map(|old| num::float(Volume::pubkeys(&old))),
            }),
            of: None,
        },
        last_month(&over_time),
    ];
    one.over_time = Some(over_time);
    one.blocks.push(block(
        "by-events",
        "By their events",
        "30 days.",
        Form::Counts("Events", Volume::by_events(&now)),
    ));
    if kind.is_none() {
        let cohorts = night.cohorts(db).await?;
        one.blocks.push(block(
            "new-and-back",
            "New and back",
            "By month.",
            Form::Layers(new_and_back(night.day(), &cohorts)),
        ));
    }
    Ok(())
}

fn new_and_back(day: Date, cohorts: &[Cohort]) -> OverTime {
    let of = |key, name, is_of: fn(&Cohort) -> bool| {
        let all = cohorts.iter().filter(|one| is_of(one));
        let all = all.map(|one| (one.month, one.pubkeys));
        months(day, Count::new(key, name), all)
    };
    let mut all = of("new", "New", |one| one.first == one.month);
    for more in [
        of("went_on", "Active in the month before too", |one| {
            one.first != one.month && one.went_on
        }),
        of("came_back", "Came back", |one| {
            one.first != one.month && !one.went_on
        }),
    ] {
        all.counts.extend(more.counts);
    }
    all
}

pub(super) async fn most_active(
    one: &mut One,
    night: &Night,
    kind: Option<u16>,
    db: Reader<'_>,
) -> Result<(), ReadError> {
    let steps = night.volume(kind, db).await?;
    let now = night.volume_30_days(kind, db).await?;
    let over_time = most_active_over_time(night.day(), &steps);
    let count = Count::share("of_first_100", "Of the first 100, 30 days");
    one.facts = vec![
        fact(count, Volume::share_of_first(&now, MOST)),
        last_month(&over_time),
    ];
    one.over_time = Some(over_time);
    let all = Volume::pubkeys(&now);
    let firsts = [1, 10, 100, 1_000, 10_000, 100_000];
    let row = |n: u64| {
        let share = Volume::share_of_first(&now, n)?;
        Some((
            Thing::Range(Some(1), Some(n), Unit::Count),
            vec![share.into()],
        ))
    };
    let rows: Vec<_> = firsts
        .into_iter()
        .filter(|n| *n <= all)
        .filter_map(row)
        .collect();
    let total = crate::reader::whole(rows.len());
    let share = Count::share("share_of_events", "Share of the events");
    one.blocks.push(block(
        "first",
        "The first pubkeys",
        "30 days, by the events that each signed.",
        Form::Counts("Pubkeys", Counts::first(vec![share], rows, total)),
    ));
    Ok(())
}

pub(super) async fn returning(
    one: &mut One,
    night: &Night,
    db: Reader<'_>,
) -> Result<(), ReadError> {
    let cohorts = night.cohorts(db).await?;
    one.facts = vec![Measure {
        count: Count::share("after_1_month", "After 1 month"),
        now: after_one_month(night.day(), &cohorts),
        of: None,
    }];
    one.blocks.push(block(
        "again",
        "Active again",
        "Months after the first event. Stronger is more.",
        Form::Matrix(Matrix {
            rows: field(night.day(), &cohorts),
        }),
    ));
    let lives = night.lives(SILENT, db).await?;
    let all = lives.iter().map(|(_, n)| n).sum();
    let rows = lives
        .iter()
        .map(|(bits, n)| (of_bits(u32::from(*bits), 1, Unit::Count), *n));
    one.blocks.push(block(
        "first-to-last",
        "First to last event",
        "Pubkeys with no event for 90 days.",
        Form::Counts("Days", Counts::parts(PUBKEYS, rows.collect(), all)),
    ));
    Ok(())
}

/// The last months with new pubkeys, each with the months after it that are over.
fn field(day: Date, cohorts: &[Cohort]) -> Vec<(Thing, Vec<Option<f64>>)> {
    let last = before(day.month_start(), 1);
    let mut rows = Vec::new();
    for back in (1..=COHORTS).rev() {
        let back = u32::try_from(back).unwrap_or(0);
        let first = before(last, back);
        let shares: Vec<Option<f64>> = (0..back)
            .rev()
            .map(|at| again(cohorts, first, before(last, at)))
            .collect();
        if shares.iter().any(Option::is_some) {
            rows.push((Thing::Month(first), shares));
        }
    }
    rows
}

/// The pubkeys of the newest ranking by their followers.
pub(super) struct Followers {
    /// By the number of bits of the number.
    by_bits: Vec<(u32, u64)>,
    /// Those with 10 followers or more.
    with_ten: u64,
}

impl Followers {
    /// `None` when there is no ranking, whose graph has the followers.
    pub(super) async fn read(db: Reader<'_>) -> Result<Option<Followers>, ReadError> {
        let Some(run) = db.query.newest_run(db).await? else {
            return Ok(None);
        };
        let sql = format!(
            "SELECT toUInt32(if(followers = 0, 0, floor(log2(followers)) + 1)) AS bits, count() AS n, \
                    countIf(followers >= 10) AS ten FROM bigbrotr.rank WHERE run = {} GROUP BY bits ORDER BY bits",
            run.run
        );
        let rows: Vec<(u32, u64, u64)> = db.rows("pubkeys by their followers", &sql).await?;
        Ok(Some(Followers {
            with_ten: rows.iter().map(|(_, _, ten)| ten).sum(),
            by_bits: rows.into_iter().map(|(bits, n, _)| (bits, n)).collect(),
        }))
    }

    pub(super) fn with_ten(&self) -> u64 {
        self.with_ten
    }
}

pub(super) async fn followers(one: &mut One, db: Reader<'_>) -> Result<(), ReadError> {
    let all = Followers::read(db).await?;
    let ten = Count::new("with_10_or_more", "With 10 or more");
    one.facts = vec![fact(ten, all.as_ref().map(|all| num::float(all.with_ten)))];
    let counts = all.map(|all| {
        let sum = all.by_bits.iter().map(|(_, n)| n).sum();
        let rows = all.by_bits.into_iter();
        let rows = rows.map(|(bits, n)| (of_bits(bits, 1, Unit::Count), n));
        Counts::parts(PUBKEYS, rows.collect(), sum)
    });
    let form = counts.map(|counts| Form::Counts("Followers", counts));
    one.blocks.push(Block {
        id: "by-followers",
        name: "By their followers",
        note: "At the newest ranking.",
        form,
        all: None,
    });
    Ok(())
}

pub(super) async fn hours(
    one: &mut One,
    night: &Night,
    (kind, weeks): (Option<u16>, u16),
    db: Reader<'_>,
) -> Result<(), ReadError> {
    let hours = Hours(night.hours(kind, weeks, db).await?);
    let week = Count::new("in_a_week", "In a week");
    one.facts = vec![
        fact(
            Count::new("in_the_busiest_hour", "In the busiest hour"),
            hours.0.iter().max().map(|n| num::float(*n)),
        ),
        fact(week, Some(num::float(hours.0.iter().sum()))),
    ];
    one.blocks.push(block(
        "hours",
        EVENTS.name,
        "Stronger is more.",
        Form::Hours(hours),
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cohort(month: u32, first: u32, went_on: bool, pubkeys: u64) -> Cohort {
        Cohort {
            month,
            first,
            went_on,
            pubkeys,
        }
    }

    /// 200 came in October 2026, 100 in November; of those of October 50 went on in November and 20 came back in December.
    fn cohorts() -> Vec<Cohort> {
        vec![
            cohort(202_610, 202_610, false, 200),
            cohort(202_611, 202_610, true, 50),
            cohort(202_611, 202_611, false, 100),
            cohort(202_612, 202_610, false, 20),
            cohort(202_612, 202_610, true, 10),
            cohort(202_612, 202_611, true, 30),
            // the month that is not over
            cohort(202_701, 202_611, true, 1),
        ]
    }

    #[test]
    fn a_month_that_is_not_over_says_nothing() {
        let day = Date::new(2027, 1, 9).expect("a day");
        let one = after_one_month(day, &cohorts()).expect("November is followed by December");
        assert_eq!((one.now, one.before), (0.3, Some(0.25)));
        let rows = field(day, &cohorts());
        let shares: Vec<&[Option<f64>]> = rows.iter().map(|(_, shares)| &shares[..]).collect();
        assert_eq!(shares, [&[Some(0.25), Some(0.15)][..], &[Some(0.3)]]);
        assert!(after_one_month(day, &[]).is_none());
    }

    #[test]
    fn each_active_pubkey_is_new_went_on_or_came_back() {
        let day = Date::new(2026, 12, 31).expect("a day");
        let all = new_and_back(day, &cohorts());
        let last: Vec<Option<f64>> = all
            .counts
            .iter()
            .map(|one| one.values.last().copied().flatten())
            .collect();
        assert_eq!(last, [None, Some(40.0), Some(20.0)]);
    }
}
