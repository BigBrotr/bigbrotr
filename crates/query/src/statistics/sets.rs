//! The statistics of sets of relays: how few have most events, and which ones the pubkeys name in their relay lists.

use std::collections::HashMap;

use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use bigbrotr_pages::say::{self, Unit};
use bigbrotr_pages::shape::{Count, Counts, Measure, Moved, OverTime, PUBKEYS, Thing, Value};
use bigbrotr_pages::statistics::{Form, One};
use bigbrotr_store::upkeep::keep;

use super::{FIRST, block, fact, months};
use crate::counted::{ForMost, Night, in_steps, value};
use crate::reader::{Reader, whole};
use crate::{Query, ReadError};

/// The share of "most events".
const MOST: f64 = 0.9;
const FOR_MOST: Count = Count::new("for_90_percent", "For 90 % of the events");
const HALF: Count = Count::new("for_50_percent", "For 50 %");
const NEARLY_ALL: Count = Count::new("for_99_percent", "For 99 %");
const FOUND_THERE: Count = Count::share("found_there", "Events found there");

impl Query {
    /// Why a count of sets of relays has no number, when it `lacks` one: it is made of a whole month, and the record begins
    /// later. `None` also when nobody knows.
    pub(crate) async fn no_whole_month(
        &self,
        lacks: bool,
        night: &Night,
        db: Reader<'_>,
    ) -> Option<String> {
        if !lacks {
            return None;
        }
        let rule = db.part(|db| db.registry(keep::read(&self.store))).await??;
        let from = Date::from_days(i64::try_from(rule.floors.events / 86_400).ok()?);
        (from > night.full_month_start()).then(|| {
            format!(
                "What is counted of sets of relays needs a whole month, and this installation keeps events from {} on.",
                say::day(from)
            )
        })
    }
}

/// The newest of the numbers by month, and the one of the month before it.
pub(super) fn latest(months: &[(u32, f64)]) -> Option<Moved> {
    let (last, now) = months.last()?;
    let before = |(month, _): &&(u32, f64)| {
        let first = Date::new((last / 100).cast_signed(), last % 100, 1);
        first.is_some_and(|first| value(Date::from_days(first.days() - 1)) == *month)
    };
    Some(Moved {
        now: *now,
        before: months.iter().rev().nth(1).filter(before).map(|(_, n)| *n),
    })
}

/// The relays that are needed for most events, by month.
pub(super) async fn for_most_by_month(
    night: &Night,
    db: Reader<'_>,
) -> Result<Vec<(u32, f64)>, ReadError> {
    let found = night.relays_for([MOST], db).await?;
    let first = |of: ForMost| Some((of.month, num::float(*of.relays.first()?)));
    Ok(found.into_iter().filter_map(first).collect())
}

pub(super) fn for_most_over_time(day: Date, by_month: &[(u32, f64)]) -> OverTime {
    let all = by_month.iter().map(|(month, n)| (*month, num::whole(*n)));
    months(day, FOR_MOST, all)
}

pub(super) async fn for_most(
    one: &mut One,
    night: &Night,
    urls: &[(u32, String)],
    db: Reader<'_>,
) -> Result<(), ReadError> {
    let one_in = night.one_in();
    let found = night.relays_for([MOST, 0.5, 0.99], db).await?;
    let of = |n: usize| -> Vec<(u32, f64)> {
        let of = |of: &ForMost| Some((of.month, num::float(*of.relays.get(n)?)));
        found.iter().filter_map(of).collect()
    };
    let counts = [FOR_MOST.note("the last full month"), HALF, NEARLY_ALL];
    one.facts = counts
        .into_iter()
        .enumerate()
        .map(|(n, count)| Measure {
            count: count.one_in(one_in),
            now: latest(&of(n)),
            of: None,
        })
        .collect();
    one.over_time = Some(for_most_over_time(night.day(), &of(0)));
    let (first, events, relays) = night.first_for_most(FIRST, db).await?;
    let urls: HashMap<u32, &String> = urls.iter().map(|(id, url)| (*id, url)).collect();
    let mut together = 0;
    let rows = first.iter().filter_map(|(id, adds)| {
        together += adds;
        let url = (*urls.get(id)?).clone();
        let values = [together, *adds].map(|n| night.share_value(n, events));
        Some((Thing::Relay(url), values.into()))
    });
    let columns = vec![
        Count::share("together", "Together").one_in(one_in),
        Count::share("adds", "It adds").one_in(one_in),
    ];
    let counts = (relays > 0).then(|| Counts::first(columns, rows.collect(), relays));
    one.blocks.push(block(
        "in-order",
        "The first relays",
        "Each time the relay that adds the most events to those before it.",
        counts.map(|counts| Form::Counts("Relay", counts)),
    ));
    Ok(())
}

pub(super) fn lists_over_time(day: Date, by_month: Vec<(u32, u64)>) -> OverTime {
    months(day, PUBKEYS, by_month.into_iter())
}

pub(super) async fn relay_lists(
    one: &mut One,
    night: &Night,
    urls: &[(u32, String)],
    db: Reader<'_>,
) -> Result<(), ReadError> {
    const WRITES: Count = Count::new("for_writing", "For writing");
    const SIZES: [(u32, u32); 6] = [(1, 1), (2, 2), (3, 5), (6, 10), (11, 20), (21, u32::MAX)];
    let lists = night.relay_lists(db).await?;
    let (all, writes) = lists.all();
    let is_there = all > 0;
    let number = |n: u64| is_there.then(|| num::float(n));
    let named = lists.sizes.iter();
    let named: u64 = named.map(|(n, (pubkeys, _))| u64::from(*n) * pubkeys).sum();
    let average = Count::of(Unit::Average, "relays_in_a_list", "Relays in a list");
    let on_lists = lists.on_lists.get(&0).copied();
    let found = on_lists.and_then(|(events, found)| night.share(found, events));
    let found_there = Count::share("on_their_relays", "Events on the relays of the list")
        .note("30 days")
        // without a row there is no event, not too few
        .one_in(on_lists.map_or(1, |_| night.one_in()));
    one.facts = vec![
        fact(Count::new("pubkeys", "Pubkeys with a list"), number(all)),
        fact(
            average.note("on average"),
            number(named).map(|n| n / num::float(all)),
        ),
        fact(
            Count::new("for_writing", "That name a relay for writing"),
            number(writes),
        ),
        fact(
            Count::new("not_known_here", "With a relay not known here"),
            number(lists.unknown.map_or(0, |(pubkeys, _)| pubkeys)),
        ),
        fact(found_there, found),
    ];
    let by_month = night.with_a_list(db).await?;
    one.over_time = Some(lists_over_time(night.day(), by_month));
    let urls: HashMap<u32, &String> = urls.iter().map(|(id, url)| (*id, url)).collect();
    let row = |(id, (pubkeys, writes)): &(u32, (u64, u64))| {
        let url = (*urls.get(id)?).clone();
        let found = lists.on_lists.get(id);
        let found = found.map_or(Value::NoData, |(all, found)| {
            night.share_value(*found, *all)
        });
        let values = vec![(*pubkeys).into(), (*writes).into(), found];
        Some((Thing::Relay(url), values))
    };
    let rows = lists.relays.iter().filter_map(row).take(FIRST).collect();
    let columns = vec![PUBKEYS, WRITES, FOUND_THERE.one_in(night.one_in())];
    let relays = Counts::first(columns, rows, whole(lists.relays.len()));
    let sizes: Vec<(u32, u64)> = lists.sizes.iter().map(|(n, of)| (*n, of.0)).collect();
    let sizes = Counts {
        columns: vec![PUBKEYS],
        ..in_steps(&SIZES, &sizes)
    };
    one.blocks = vec![
        block(
            "relays",
            "The relays that they name",
            "Found there: of the events of 30 days of those who name the relay for writing.",
            is_there.then_some(Form::Counts("Relay", relays)),
        ),
        block(
            "sizes",
            "By the relays in a list",
            "",
            is_there.then_some(Form::Counts("Relays", sizes)),
        ),
    ];
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_compared_with_the_month_before_it_alone() {
        let of = |months: &[(u32, f64)]| latest(months).map(|one| (one.now, one.before));
        assert_eq!(of(&[]), None);
        assert_eq!(of(&[(202_612, 4.0)]), Some((4.0, None)));
        let two = [(202_612, 4.0), (202_701, 5.0)];
        assert_eq!(of(&two), Some((5.0, Some(4.0))));
        assert_eq!(of(&[(202_611, 4.0), (202_701, 5.0)]), Some((5.0, None)));
    }
}
