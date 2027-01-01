//! All kinds and one, from what the nights counted. What no night counts yet, the pubkeys of all time, is
//! `None`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{ProblemField, Sought};
use bigbrotr_core::filter::Filter;
use bigbrotr_core::kinds::Family;
use bigbrotr_core::time::Date;
use bigbrotr_core::{Kind, clock, num};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::kind::Kind as One;
use bigbrotr_pages::kinds::{Kinds, share_of};
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::{
    AVERAGE_COPIES, BY_MONTH, Count, Counts, Course, EVENTS, Has, KINDS, OverTime, PUBKEYS, RELAYS,
    SHARE_ONE_RELAY, Thing, Value,
};
use bigbrotr_pages::things::{KindInfo, Names};

use crate::counted::{
    Cells, Facets, Night, Sum, Volume, by_month, copies, of_bits, over_months, summed,
};
use crate::error::invalid;
use crate::reader::{Pages, Reader, whole};
use crate::relay::standing::seconds;
use crate::{Budget, Query, ReadError};

/// So many families have a part of their own in the chart.
const LAYERS: usize = 4;
/// So many relays stand on the page of a kind.
const FIRST: usize = 10;

fn refused(name: &str, reason: &str) -> ReadError {
    invalid(vec![ProblemField::new(name, reason.to_owned())])
}

fn number(of: &Sum) -> u16 {
    u16::try_from(of.of).unwrap_or(u16::MAX)
}

impl Query {
    /// The kinds that `asked` chooses, in its order, by the names of `bigbrotr_pages::kinds`.
    pub async fn all_kinds(
        &self,
        asked: Asked,
        limit: u16,
        budget: Budget,
    ) -> Result<Kinds, ReadError> {
        let pages = Pages::of(asked.get("after"), limit, &["kinds"])?;
        let filters = filters(&asked)?;
        let db = Reader::new(self, Sought::Event, budget);
        let night = db.night_of(&asked).await?;
        let mut answer = Kinds {
            as_of: seconds(clock::now_ms()),
            counted_to: None,
            asked,
            known: None,
            with_name: None,
            kinds: None,
            families: None,
            families_by_month: None,
            nips: None,
        };
        let Some(night) = night else {
            return Ok(answer);
        };
        let cells = night.cells(db).await?;
        let on_relays = db.part(|db| night.on_relays(db)).await;
        let pubkeys = db.part(|db| night.pubkeys_by_kind(db)).await;
        let day = night.day();
        let all = cells.kinds();
        answer.counted_to = Some(night.to());
        answer.known = Some(whole(all.len()));
        let has_name = |one: &&Sum| !Kind(number(one)).name().is_empty();
        answer.with_name = Some(whole(all.iter().filter(has_name).count()));
        answer.families = Some(families(&all));
        answer.families_by_month = Some(families_by_month(day, cells, &all));
        answer.nips = Some(nips(day, cells, &all));

        let relays = |one: &Sum| on_relays.map(|all| all.get(&number(one)).copied().unwrap_or(0));
        let pubkeys = |one: &Sum| {
            let all = pubkeys.as_ref()?;
            Some(all.get(&number(one)).copied().unwrap_or(0))
        };
        let info = |one: &Sum| KindInfo::of(number(one));
        let is_chosen = |one: &Sum| filters.iter().all(|filter| filter(&info(one)));
        let mut chosen: Vec<Sum> = all.into_iter().filter(is_chosen).collect();
        match answer.asked.get("order") {
            None | Some("events") => {}
            Some("number") => chosen.sort_by_key(|one| one.of),
            Some("relays") => chosen.sort_by_key(|one| std::cmp::Reverse(relays(one))),
            Some("pubkeys") => chosen.sort_by_key(|one| std::cmp::Reverse(pubkeys(one))),
            Some(_) => return Err(refused("order", "events, pubkeys, relays or number")),
        }
        let row = |one: Sum| {
            let (kind, info) = (number(&one), info(&one));
            let values = vec![
                one.events.into(),
                by_month(day, &cells.months(|of| of == kind)),
                pubkeys(&one).map_or(Value::NoData, Value::from),
                relays(&one).map_or(Value::NoData, Value::from),
                one.average().map_or(Value::NoData, Value::from),
                one.share_on_one().map_or(Value::NoData, Value::from),
                Value::Thing(Thing::Word(info.class)),
                Value::Thing(Thing::Nip(info.nip.into())),
            ];
            (Thing::Kind(kind), values)
        };
        let columns = vec![
            EVENTS,
            BY_MONTH,
            PUBKEYS.note("30 days"),
            RELAYS,
            AVERAGE_COPIES,
            SHARE_ONE_RELAY,
            Count::new("class", "Class"),
            Count::new("nip", "NIP"),
        ];
        // the months of a row are made for the rows of this answer alone
        let (before, limit) = pages.part("kinds");
        let total = chosen.len();
        let rows = chosen.into_iter().skip(before).take(limit).map(row);
        let list = pages.list("kinds", rows.collect(), whole(total));
        answer.kinds = Some(Counts {
            first: list.first,
            next: list.next,
            ..Counts::first(columns, list.rows, whole(total))
        });
        Ok(answer)
    }

    /// One kind, as `asked`, with its first relays.
    pub async fn one_kind(
        &self,
        kind: u16,
        asked: Asked,
        budget: Budget,
    ) -> Result<One, ReadError> {
        let now_ms = clock::now_ms();
        let db = Reader::new(self, Sought::Event, budget);
        let night = db.night_of(&asked).await?;
        let mut answer = One {
            as_of: seconds(now_ms),
            counted_to: night.as_ref().map(|night| night.to()),
            asked,
            info: KindInfo::of(kind),
            names: Names::new(),
            events: None,
            share_of_all: None,
            in_30_days: None,
            pubkeys: None,
            pubkeys_in_30_days: None,
            copies_per_event: None,
            on_one_relay_only: None,
            first_event: None,
            on_relays: None,
            over_time: None,
            relays: None,
            copies: None,
            tags: None,
            delay: None,
            pubkeys_by_events: None,
            replies: None,
            length: None,
            reasons: None,
            fields: None,
            example: None,
        };
        let of = Filter {
            kinds: vec![kind],
            ..Filter::default()
        };
        let newest = self.newest_events(&of, 1, &mut answer.names, db).await;
        answer.example = newest.and_then(|list| list.rows.into_iter().next());
        let Some(night) = night else {
            return Ok(answer);
        };
        let cells = night.cells(db).await?;
        let months = cells.months(|of| of == kind);
        let (of, all) = (Sum::of(&months), Sum::of(&cells.kinds()));
        answer.events = Some(of.events);
        answer.share_of_all =
            (all.events > 0).then(|| num::float(of.events) / num::float(all.events));
        answer.copies_per_event = of.average();
        answer.on_one_relay_only = of.share_on_one();
        let by_relays = db.part(|db| night.by_relays(Some(kind), db)).await;
        answer.copies = by_relays.map(|all| copies(&all));
        let mut over_time = over_months(
            night.day(),
            &months,
            &[
                (EVENTS, |one| Some(num::float(one.events))),
                (AVERAGE_COPIES, Sum::average),
                (SHARE_ONE_RELAY, Sum::share_on_one),
            ],
        );
        let (volume, tags, facets) = (
            db.part(|db| night.volume_30_days(Some(kind), db)).await,
            db.part(|db| night.tags_of_kind(kind, FIRST, db)).await,
            db.part(|db| night.facets(kind, db)).await,
        );
        answer.pubkeys_in_30_days = volume.as_deref().map(Volume::pubkeys);
        answer.pubkeys_by_events = volume.as_deref().map(Volume::by_events);
        answer.tags = tags.map(|(rows, total)| {
            let rows = rows.into_iter().map(|(tag, n)| (Thing::Tag(tag), n));
            Counts {
                total: Some(total),
                ..Counts::parts(EVENTS, rows.collect(), of.events)
            }
        });
        if let Some(facets) = facets {
            stands_in(&mut answer, facets, of.events);
        }
        let delays = db.part(|db| night.delays(1, Some(kind), db)).await;
        answer.delay = delays.map(|all| all.in_30_days.counts());
        let relays = db.part(|db| night.of_kind(kind, db)).await;
        let urls = db.part(|db| self.addresses(now_ms, db)).await;
        if let Some(relays) = &relays {
            over_time.counts.insert(1, on_relays(night.day(), relays));
        }
        answer.over_time = Some(over_time);
        if let (Some(relays), Some(urls)) = (relays, urls) {
            let mut by_relay: BTreeMap<u32, (u64, u64)> = BTreeMap::new();
            for (relay, _, events, held) in relays {
                let sum = by_relay.entry(relay).or_default();
                *sum = (sum.0 + events, sum.1 + held);
            }
            // that a relay has none is proved by no count
            let has = |(id, _): &(u32, String)| match by_relay.get(id) {
                Some((_, held)) if *held > 0 => Has::Found,
                _ => Has::NotChecked,
            };
            answer.on_relays = Some(urls.iter().map(has).collect());
            let urls: BTreeMap<u32, String> = urls.into_iter().collect();
            let mut rows: Vec<(u64, &String)> = by_relay
                .iter()
                .filter_map(|(id, (events, _))| Some((*events, urls.get(id)?)))
                .collect();
            rows.sort_by_key(|(events, url)| (std::cmp::Reverse(*events), *url));
            let total = whole(rows.len());
            let row = |(events, url): (u64, &String)| {
                (Thing::Relay(url.clone()), vec![Value::from(events)])
            };
            let rows = rows.into_iter().take(FIRST).map(row).collect();
            answer.relays = Some(Counts::first(vec![EVENTS], rows, total));
        }
        Ok(answer)
    }
}

/// What the events are like: their length, and the words of notes and of reports.
fn stands_in(answer: &mut One, facets: Facets, events: u64) {
    // 1 and 2 bits are one row, 3 and 4 the next one; no text is a row of its own
    let steps = facets
        .length
        .into_iter()
        .map(|(bits, n)| (bits.div_ceil(2), n));
    let steps = summed(steps);
    let row = |sum: &Sum| {
        let bits = (2 * sum.of).saturating_sub(1);
        (of_bits(bits, 2, Unit::Bytes), sum.events)
    };
    let counted = Sum::of(&steps).events;
    answer.length = Some(Counts::parts(
        EVENTS,
        steps.iter().map(row).collect(),
        counted,
    ));
    let words = facets.note.into_iter().filter_map(|(word, n)| {
        let word = match word.as_str() {
            "reply" => "reply",
            "quote" => "quote",
            "note" => "no reply",
            _ => return None,
        };
        Some((Thing::Word(word), n))
    });
    let words: Vec<_> = words.collect();
    let all = words.iter().map(|(_, n)| n).sum();
    answer.replies = Some(Counts::parts(EVENTS, words, all));
    // a report can say more than one word, so they are parts of all reports
    let words = facets.report;
    let total = whole(words.len());
    let words = words.into_iter().take(FIRST);
    answer.reasons = Some(Counts {
        total: Some(total),
        ..Counts::parts(
            EVENTS,
            words.map(|(word, n)| (Thing::Name(word), n)).collect(),
            events,
        )
    });
}

const NOT_COUNTED: &str = "not counted yet on this installation";

type Choice = Box<dyn Fn(&KindInfo) -> bool + Send + Sync>;

/// One condition for each choice that is not the usual one.
fn filters(asked: &Asked) -> Result<Vec<Choice>, ReadError> {
    let mut all: Vec<Choice> = Vec::new();
    for (name, value) in &asked.0 {
        let words = value.trim().to_lowercase();
        all.push(match *name {
            "name" => Box::new(move |info| {
                info.kind.to_string() == words || info.name.to_lowercase().contains(&words)
            }),
            "family" => Box::new(move |info| info.family == words),
            "class" => Box::new(move |info| info.class == words),
            "nip" if words == "none" => Box::new(|info| info.nip.is_empty()),
            "nip" => {
                // `1` is NIP-01
                let words = format!("{:0>2}", words.trim_start_matches("nip-"));
                Box::new(move |info| info.nip.eq_ignore_ascii_case(&words))
            }
            "period" => return Err(refused("period", NOT_COUNTED)),
            _ => continue,
        });
    }
    Ok(all)
}

/// The events and the number of kinds of each group of `all`, the most events first.
fn grouped<K: Ord>(all: &[Sum], key: impl Fn(Kind) -> K) -> Vec<(K, u64, u64)> {
    let mut by: BTreeMap<K, (u64, u64)> = BTreeMap::new();
    for one in all {
        let sum = by.entry(key(Kind(number(one)))).or_default();
        *sum = (sum.0 + one.events, sum.1 + 1);
    }
    let mut groups: Vec<(K, u64, u64)> = by
        .into_iter()
        .map(|(key, (events, kinds))| (key, events, kinds))
        .collect();
    groups.sort_by_key(|(_, events, _)| std::cmp::Reverse(*events));
    groups
}

pub(crate) fn families(all: &[Sum]) -> Counts {
    let row = |(family, events, kinds): (Family, u64, u64)| {
        (Thing::Family(family), vec![events.into(), kinds.into()])
    };
    let rows: Vec<_> = grouped(all, Kind::family).into_iter().map(row).collect();
    let total = whole(rows.len());
    Counts::first(vec![EVENTS, KINDS], rows, total).of(Sum::of(all).events)
}

/// The share of the largest families and of the others in the events of each month.
fn families_by_month(day: Date, cells: &Cells, all: &[Sum]) -> OverTime {
    let largest = grouped(all, Kind::family).into_iter().take(LAYERS);
    let largest: Vec<Family> = largest.map(|(family, ..)| family).collect();
    let every = over_months(
        day,
        &cells.months(|_| true),
        &[(EVENTS, |one| Some(num::float(one.events)))],
    );
    let course = |count: Count, is_of: &dyn Fn(Family) -> bool| {
        let months = cells.months(|kind| is_of(Kind(kind).family()));
        let of = over_months(
            day,
            &months,
            &[(EVENTS, |one| Some(num::float(one.events)))],
        );
        let of = of.counts.into_iter().flat_map(|one| one.values);
        let every = every.counts.iter().flat_map(|one| &one.values);
        // a month with events and none of this family has a share of 0
        let values = of
            .zip(every)
            .map(|(of, all)| Some(of.unwrap_or(0.0) / (*all)?));
        Course {
            count,
            now: None,
            values: values.collect(),
        }
    };
    let mut counts: Vec<Course> = largest
        .iter()
        .map(|family| course(share_of(*family), &|of| of == *family))
        .collect();
    counts.push(course(Count::share("others", "Others"), &|of| {
        !largest.contains(&of)
    }));
    OverTime { counts, ..every }
}

/// The use of each NIP over all the kinds that it defines; those of no NIP are a line too.
pub(crate) fn nips(day: Date, cells: &Cells, all: &[Sum]) -> Counts {
    let row = |(nip, events, kinds): (&'static str, u64, u64)| {
        let months = by_month(day, &cells.months(|kind| Kind(kind).nip() == nip));
        let values = vec![events.into(), kinds.into(), months];
        (Thing::Nip(nip.to_owned()), values)
    };
    let rows: Vec<_> = grouped(all, Kind::nip).into_iter().map(row).collect();
    let total = whole(rows.len());
    Counts::first(vec![EVENTS, KINDS, BY_MONTH], rows, total).of(Sum::of(all).events)
}

/// The relays that have an event of a month, of the rows of `of_kind`.
fn on_relays(day: Date, rows: &[(u32, u32, u64, u64)]) -> Course {
    let mut months: BTreeMap<u32, Sum> = BTreeMap::new();
    for (_, month, ..) in rows {
        let sum = months.entry(*month).or_default();
        sum.of = *month;
        sum.events += 1;
    }
    let months: Vec<Sum> = months.into_values().collect();
    let course = over_months(
        day,
        &months,
        &[(RELAYS, |one| Some(num::float(one.events)))],
    );
    let empty = Course {
        count: RELAYS,
        now: None,
        values: Vec::new(),
    };
    course.counts.into_iter().next().unwrap_or(empty)
}

impl Night {
    /// The events of `kind` on each relay by month: the relay, the month, those that it ever had and those that it still has.
    async fn of_kind(
        &self,
        kind: u16,
        db: Reader<'_>,
    ) -> Result<Vec<(u32, u32, u64, u64)>, ReadError> {
        let sql = format!(
            "SELECT relay_id, month, toUInt64(sum(events)), toUInt64(greatest(sum(held), 0)) \
             FROM bigbrotr.relay_kind_month WHERE kind = {kind} AND {} \
             GROUP BY relay_id, month HAVING sum(events) > 0",
            self.all()
        );
        db.rows("relays of a kind", &sql).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(of: u16, events: u64) -> Sum {
        Sum {
            of: of.into(),
            events,
            ..Sum::default()
        }
    }

    #[test]
    fn each_choice_looks_at_what_it_names() {
        let finds = |name: &'static str, value: &str, kind: u16| {
            let all = filters(&Asked(vec![(name, value.to_owned())])).unwrap();
            all.iter().all(|filter| filter(&KindInfo::of(kind)))
        };
        for (name, value, kind, is) in [
            ("name", "7", 7, true),
            // a number is a whole number
            ("name", "7", 17, false),
            ("name", "REACT", 7, true),
            ("nip", "1", 1, false),
            ("nip", "NIP-25", 7, true),
            ("nip", "none", 7, false),
            ("nip", "none", 37_001, true),
            ("class", "ephemeral", 22_242, true),
            ("class", "ephemeral", 1, false),
            ("family", "reactions", 7, true),
            ("as_of", "2026-11-30", 7, true),
        ] {
            assert_eq!(finds(name, value, kind), is, "{name}={value} {kind}");
        }
        let period = filters(&Asked(vec![("period", "7d".to_owned())]));
        assert!(matches!(period, Err(ReadError::InvalidFilter { .. })));
    }

    #[test]
    fn every_event_is_of_one_family_and_of_one_line_of_the_nips() {
        let all = [sum(7, 50), sum(1, 30), sum(6, 5), sum(37_001, 2)];
        let events = |counts: &Counts| -> Vec<u64> {
            let first = |(_, values): &(Thing, Vec<Value>)| match values[0] {
                Value::Number(n) => num::whole(n),
                _ => panic!("no number"),
            };
            counts.rows.iter().map(first).collect()
        };
        let families = families(&all);
        assert_eq!(families.whole, Some(87));
        assert_eq!(events(&families).iter().sum::<u64>(), 87);
        assert!(events(&families).is_sorted_by(|a, b| a >= b));
        let day = Date::new(2021, 2, 9).unwrap();
        let nips = nips(day, &Cells::default(), &all);
        assert_eq!(events(&nips).iter().sum::<u64>(), 87);
        let last = nips.rows.last().unwrap();
        assert!(matches!(&last.0, Thing::Nip(nip) if nip.is_empty()));
    }
}
