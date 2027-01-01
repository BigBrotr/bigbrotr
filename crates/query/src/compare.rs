//! Two to four relays side by side, each as its own page has it, and the events that they have in common, from what the nights
//! counted of each two.

use std::collections::HashMap;

use bigbrotr_core::doc::Sought;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{clock, num};
use bigbrotr_pages::compare::Compare;
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::relay::Relay;
use bigbrotr_pages::shape::{Count, Counts, EVENTS, OverTime, Thing};

use crate::counted::{Night, Sum, over_months};
use crate::reader::Reader;
use crate::relay::{RelayAsked, standing::seconds};
use crate::{Budget, Query, ReadError};

/// What the line of each relay behind the first one is called.
const OTHERS: [Count; 3] = [
    Count::share("with", "On the second relay"),
    Count::share("and", "On the third relay"),
    Count::share("and_also", "On the fourth relay"),
];

/// By the numbers of two relays, the lower one first, and the month.
type Common = HashMap<(u32, u32), Vec<Sum>>;

impl Query {
    /// The relays of `urls`, at most four, in their order. `asked` says them as the reader wrote them.
    pub async fn compare(
        &self,
        urls: &[RelayUrl],
        asked: Asked,
        budget: Budget,
    ) -> Result<Compare, ReadError> {
        let now_ms = clock::now_ms();
        let db = Reader::new(self, Sought::Relay, budget);
        let night = db.night_of(&asked).await?;
        let mut answer = Compare {
            as_of: seconds(now_ms),
            counted_to: night.as_ref().map(|night| night.to()),
            asked,
            relays: Vec::new(),
            in_common: None,
            of_the_first: None,
            over_time: None,
        };
        // of a list only the first rows are compared
        let few = RelayAsked {
            chosen: Asked::default(),
            limit: 1,
        };
        for url in urls {
            let relay = Box::pin(self.one_relay(url, &few, db.rest.left())).await?;
            answer.relays.push(relay);
        }
        let (Some(night), true) = (night, urls.len() > 1) else {
            return Ok(answer);
        };
        let all = self.registry(db, now_ms).await?;
        // an address that never answered is no relay yet, and has nothing in common
        let id = |relay: &Relay| {
            let found = all.iter().find(|one| one.url == relay.url);
            found.map_or(0, |one| one.id)
        };
        let ids: Vec<u32> = answer.relays.iter().map(id).collect();
        let Some((months, common)) = db.part(|db| night.in_common(&ids, db)).await else {
            return Ok(answer);
        };
        answer.in_common = Some(shares(&ids, &months, &common));
        if let [first, second] = ids[..] {
            answer.of_the_first = Some(of_the_first(
                &answer.relays[1].url,
                total(months.get(&first)),
                total(common.get(&pair(first, second))),
            ));
        }
        answer.over_time = over_time(&night, &ids, &months, &common);
        Ok(answer)
    }
}

fn pair(one: u32, other: u32) -> (u32, u32) {
    (one.min(other), one.max(other))
}

fn total(months: Option<&Vec<Sum>>) -> u64 {
    months.map_or(0, |months| Sum::of(months).events)
}

/// For each relay, the share of its events that each other one has.
fn shares(ids: &[u32], months: &HashMap<u32, Vec<Sum>>, common: &Common) -> Vec<Vec<Option<f64>>> {
    let share = |one: u32, other: u32| {
        let all = total(months.get(&one));
        let both = || num::float(total(common.get(&pair(one, other)))) / num::float(all);
        (one != other && all > 0).then(both)
    };
    let row = |one: &u32| ids.iter().map(|other| share(*one, *other)).collect();
    ids.iter().map(row).collect()
}

fn of_the_first(second: &str, all: u64, both: u64) -> Counts {
    let rows = vec![
        (Thing::Relay(second.to_owned()), both),
        (Thing::Word("neither"), all.saturating_sub(both)),
    ];
    Counts::parts(EVENTS, rows, all)
}

/// The share of the events of the first relay that each other one has, by the month written in them.
fn over_time(
    night: &Night,
    ids: &[u32],
    months: &HashMap<u32, Vec<Sum>>,
    common: &Common,
) -> Option<OverTime> {
    let (first, others) = ids.split_first()?;
    let of_first = months.get(first)?;
    let mut all: Option<OverTime> = None;
    for (other, count) in others.iter().zip(OTHERS) {
        let both: HashMap<u32, u64> = common
            .get(&pair(*first, *other))
            .into_iter()
            .flatten()
            .map(|one| (one.of, one.events))
            .collect();
        // `found` is the whole and `on_one` the part, so that the share is that of a month
        let of = |one: &Sum| Sum {
            found: one.events,
            on_one: both.get(&one.of).copied().unwrap_or(0),
            ..*one
        };
        let of: Vec<Sum> = of_first.iter().map(of).collect();
        let made = over_months(night.day(), &of, &[(count, Sum::share_on_one)]);
        match &mut all {
            Some(all) => all.counts.extend(made.counts),
            None => all = Some(made),
        }
    }
    all
}

impl Night {
    /// The events of each of `ids` by month, and those that each two of them have in common.
    async fn in_common(
        &self,
        ids: &[u32],
        db: Reader<'_>,
    ) -> Result<(HashMap<u32, Vec<Sum>>, Common), ReadError> {
        let list: Vec<String> = ids.iter().map(u32::to_string).collect();
        let list = list.join(", ");
        let all = self.all();
        let sql = format!(
            "SELECT relay_id, month, toUInt64(sum(events)) FROM bigbrotr.relay_others_month \
             WHERE relay_id IN ({list}) AND {all} GROUP BY relay_id, month HAVING sum(events) > 0 ORDER BY month"
        );
        let months: Vec<(u32, u32, u64)> = db.rows("events of these relays", &sql).await?;
        let sql = format!(
            "SELECT relay_id, other, month, toUInt64(sum(events)) FROM bigbrotr.events_in_common \
             WHERE relay_id IN ({list}) AND other IN ({list}) AND {all} \
             GROUP BY relay_id, other, month HAVING sum(events) > 0 ORDER BY month"
        );
        let common: Vec<(u32, u32, u32, u64)> = db.rows("events in common", &sql).await?;
        let sum = |of, events| Sum {
            of,
            events,
            ..Sum::default()
        };
        let mut of_each: HashMap<u32, Vec<Sum>> = HashMap::new();
        for (relay, month, events) in months {
            of_each.entry(relay).or_default().push(sum(month, events));
        }
        let mut of_both = Common::new();
        for (one, other, month, events) in common {
            let months = of_both.entry(pair(one, other)).or_default();
            months.push(sum(month, events));
        }
        Ok((of_each, of_both))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_is_of_the_events_of_the_relay_of_its_row() {
        let sum = |of, events| Sum {
            of,
            events,
            ..Sum::default()
        };
        let months = HashMap::from([(8, vec![sum(0, 10), sum(1, 30)]), (3, vec![sum(1, 50)])]);
        let common = HashMap::from([((3, 8), vec![sum(1, 20)])]);
        // the last one has no event
        assert_eq!(
            shares(&[8, 3, 5], &months, &common),
            [
                vec![None, Some(0.5), Some(0.0)],
                vec![Some(0.4), None, Some(0.0)],
                vec![None, None, None],
            ]
        );
    }
}
