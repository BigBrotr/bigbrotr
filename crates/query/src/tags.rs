//! The names of tags, and one of them, from what the nights counted. The values of the 30 days are those that most pubkeys used.

use std::collections::{BTreeMap, HashMap};

use bigbrotr_core::doc::{ProblemField, Sought};
use bigbrotr_core::{clock, num};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::shape::{BY_MONTH, Count, Counts, EVENTS, Moved, PUBKEYS, Thing, Value};
use bigbrotr_pages::tag::Tag;
use bigbrotr_pages::tags::Tags;
use bigbrotr_pages::things::{Names, tags_in_nips};

use crate::counted::{
    Night, Number, OfTag, OfValue, Sum, TAG_TEXT, TagsAsked, by_month, kinds_of, over_months,
    summed,
};
use crate::error::invalid;
use crate::reader::{Pages, Reader, whole};
use crate::relay::standing::seconds;
use crate::{Budget, Query, ReadError};

/// The tags whose values stand on the page of all tags, and the empty name for the hosts of files.
const OF_VALUES: [&str; 4] = ["t", "client", "proxy", ""];
/// So many values stand there of each.
const FIRST: usize = 10;
/// The nights keep so many values of a tag.
const KEPT: usize = 1_000;

impl Query {
    /// The names of tags that `asked` chooses, by the names of `bigbrotr_pages::tags`.
    pub async fn tags(&self, asked: Asked, limit: u16, budget: Budget) -> Result<Tags, ReadError> {
        let pages = Pages::of(asked.get("after"), limit, &["tags"])?;
        let choices = choices(&asked)?;
        let db = Reader::new(self, Sought::Event, budget);
        let night = db.night_of(&asked).await?;
        let mut answer = Tags {
            as_of: seconds(clock::now_ms()),
            counted_to: night.as_ref().map(|night| night.to()),
            asked,
            known: None,
            tags: None,
            hashtags: None,
            clients: None,
            other_protocols: None,
            hosts_of_files: None,
        };
        let Some(night) = &night else {
            return Ok(answer);
        };
        let nips: HashMap<&str, &str> = tags_in_nips().collect();
        let in_nips: Vec<&str> = nips.keys().copied().collect();
        let all = TagsAsked::default();
        let (rows, known, sizes, values) = (
            night.tags(&choices, &in_nips, pages.part("tags"), db).await,
            db.part(|db| night.tags(&all, &[], (0, 1), db)).await,
            db.part(|db| night.tags_30_days(OF_VALUES.into_iter(), db))
                .await,
            db.part(|db| night.values(OF_VALUES.into_iter(), FIRST, db))
                .await,
        );
        let rows = rows?;
        let months = db.part(|db| night.tags_by_month(rows.iter().map(|row| row.tag.as_str()), db));
        let months = months.await;
        let whole = db.part(|db| events_of(night, &choices, db)).await;
        answer.known = known.map(|rows| rows.first().map_or(0, |row| row.total));
        let shown = |tag: &str| self.shown_cut(tag, TAG_TEXT);
        let all = names(night, &pages, &rows, months.as_deref(), &nips, shown);
        answer.tags = Some(Counts { whole, ..all });
        if let Some(values) = values {
            let different = |tag: &str| {
                let of = sizes.iter().flatten().find(|(of, ..)| of == tag);
                of.map_or(0, |(.., values)| *values)
            };
            let of = |tag: &str| Some(most_used(tag, &values, different(tag)));
            [
                answer.hashtags,
                answer.clients,
                answer.other_protocols,
                answer.hosts_of_files,
            ] = OF_VALUES.map(of);
        }
        Ok(answer)
    }

    /// The tag `tag`, and its values of 30 days.
    pub async fn tag(
        &self,
        tag: &str,
        asked: Asked,
        limit: u16,
        budget: Budget,
    ) -> Result<Tag, ReadError> {
        let pages = Pages::of(asked.get("after"), limit, &["values"])?;
        let db = Reader::new(self, Sought::Event, budget);
        let night = db.night_of(&asked).await?;
        let mut answer = Tag {
            as_of: seconds(clock::now_ms()),
            counted_to: night.as_ref().map(|night| night.to()),
            asked,
            tag: tag.to_owned(),
            names: Names::new(),
            events: None,
            share_of_all: None,
            in_30_days: None,
            // of all time they are not counted, and neither is the most in one event
            pubkeys: None,
            pubkeys_in_30_days: None,
            tags_per_event: None,
            most_in_one_event: None,
            values_known: None,
            values_in_30_days: None,
            kinds: None,
            values: None,
            over_time: None,
        };
        let Some(night) = &night else {
            return Ok(answer);
        };
        let one = || [tag].into_iter();
        let before = night.a_month_ago();
        let (rows, cells, new, old, values) = (
            night.of_tag(tag, db).await,
            db.part(|db| night.cells(db)).await,
            db.part(|db| night.tags_30_days(one(), db)).await,
            db.part(|db| async move {
                match &before {
                    Some(night) => night.tags_30_days(one(), db).await.map(Some),
                    None => Ok(None),
                }
            })
            .await,
            db.part(|db| night.values(one(), KEPT, db)).await,
        );
        let rows = rows?;
        let events: u64 = rows.iter().map(|(.., events, _)| events).sum();
        let tags: u64 = rows.iter().map(|(.., tags)| tags).sum();
        let all = cells.map(|cells| Sum::of(&cells.kinds()).events);
        let all_months = cells.map(|cells| cells.months(|_| true));
        answer.events = Some(events);
        answer.share_of_all = all
            .filter(|all| *all > 0)
            .map(|all| num::float(events) / num::float(all));
        answer.tags_per_event = (events > 0).then(|| num::float(tags) / num::float(events));
        let mut kinds = summed(
            rows.iter()
                .map(|(_, kind, events, _)| ((*kind).into(), *events)),
        );
        kinds.sort_by_key(|one| std::cmp::Reverse(one.events));
        answer.kinds = Some(kinds_of(&kinds));
        let months = summed(rows.iter().map(|(month, _, events, _)| (*month, *events)));
        let number: Number = |sum| Some(num::float(sum.events));
        // `found` is all events of a month, so that the events of the tag are a share of them
        let of_all = |one: &Sum| {
            let all = all_months.iter().flatten().find(|all| all.of == one.of);
            Sum {
                found: all.map_or(0, |all| all.events),
                on_one: one.events,
                ..*one
            }
        };
        let months: Vec<Sum> = months.iter().map(of_all).collect();
        let share = Count::share("share_of_all", "Share of all events");
        let counts: [(Count, Number); 2] = [(EVENTS, number), (share, Sum::share_on_one)];
        answer.over_time = Some(over_months(night.day(), &months, &counts));
        if let Some(new) = new {
            let (events, pubkeys, different) = new
                .first()
                .map_or((0, 0, 0), |(_, events, pubkeys, values)| {
                    (*events, *pubkeys, *values)
                });
            let old = old.flatten();
            answer.in_30_days = Some(Moved {
                now: num::float(events),
                before: old.map(|old| old.first().map_or(0.0, |(_, n, ..)| num::float(*n))),
            });
            answer.pubkeys_in_30_days = Some(pubkeys);
            answer.values_in_30_days = Some(different);
        }
        answer.values = values.map(|values| {
            let rows = values.iter().map(|value| row_of(tag, value));
            pages.counts("values", vec![PUBKEYS, EVENTS], rows.collect())
        });
        Ok(answer)
    }
}

/// All events of the kind and the time that `asked` chooses: the whole of which the events with a tag are a part.
async fn events_of(night: &Night, asked: &TagsAsked, db: Reader<'_>) -> Result<u64, ReadError> {
    if asked.in_30_days {
        let all = night.volume_30_days(None, db).await?;
        return Ok(all.iter().map(|one| one.events).sum());
    }
    let months = night.cells(db).await?;
    let months = months.months(|kind| asked.kind.is_none_or(|of| of == kind));
    Ok(Sum::of(&months).events)
}

/// The names of a page, each with its months.
fn names(
    night: &Night,
    pages: &Pages,
    rows: &[OfTag],
    months: Option<&[(String, u32, u64)]>,
    nips: &HashMap<&str, &str>,
    shown: impl Fn(&str) -> String,
) -> Counts {
    let mut by_tag: BTreeMap<&str, Vec<(u32, u64)>> = BTreeMap::new();
    for (tag, month, events) in months.into_iter().flatten() {
        by_tag.entry(tag).or_default().push((*month, *events));
    }
    let row = |one: &OfTag| {
        let series = by_tag.get(one.tag.as_str());
        let series = series.map_or(Value::NoData, |of| {
            by_month(night.day(), &summed(of.iter().copied()))
        });
        let nip = nips.get(one.tag.as_str()).copied().unwrap_or_default();
        let values = vec![
            one.events.into(),
            series,
            one.pubkeys.into(),
            Value::Thing(Thing::Kind(one.first_kind)),
            Value::Thing(Thing::Nip(nip.to_owned())),
        ];
        (Thing::Tag(shown(&one.tag)), values)
    };
    let columns = vec![
        EVENTS,
        BY_MONTH,
        PUBKEYS.note("30 days"),
        Count::new("first_kind", "Most in"),
        Count::new("nip", "NIP"),
    ];
    let total = rows.first().map_or(0, |row| row.total);
    let list = pages.list("tags", rows.iter().map(row).collect(), total);
    Counts {
        first: list.first,
        next: list.next,
        ..Counts::first(columns, list.rows, total)
    }
}

fn row_of(tag: &str, one: &OfValue) -> (Thing, Vec<Value>) {
    let thing = match tag {
        "" => Thing::Name(one.value.clone()),
        tag => Thing::Value(tag.to_owned(), one.value.clone()),
    };
    (thing, vec![one.pubkeys.into(), one.events.into()])
}

/// The first values of `tag`, which has so many `different` ones, about.
fn most_used(tag: &str, values: &[OfValue], different: u64) -> Counts {
    let rows = values.iter().filter(|one| one.tag == tag);
    let rows: Vec<_> = rows.map(|one| row_of(tag, one)).collect();
    let total = different.max(whole(rows.len()));
    Counts::first(vec![PUBKEYS, EVENTS], rows, total)
}

fn refused(name: &str, reason: &str) -> ReadError {
    invalid(vec![ProblemField::new(name, reason.to_owned())])
}

fn choices(asked: &Asked) -> Result<TagsAsked, ReadError> {
    let mut choices = TagsAsked::default();
    for (name, value) in &asked.0 {
        match (*name, value.as_str()) {
            (_, "") | ("after" | "as_of", _) => {}
            ("name", value) => choices.name = Some(value.to_owned()),
            ("kind", value) => {
                let kind = value.parse();
                let kind = kind.map_err(|_| refused("kind", "the number of a kind, 0 to 65535"))?;
                choices.kind = Some(kind);
            }
            ("nip", "any") => choices.in_a_nip = Some(true),
            ("nip", "none") => choices.in_a_nip = Some(false),
            ("nip", _) => return Err(refused("nip", "any or none")),
            ("period", "30d") => choices.in_30_days = true,
            ("period", "7d") => {
                return Err(refused("period", "not counted yet on this installation"));
            }
            ("period", _) => return Err(refused("period", "30d or 7d")),
            ("order", "events") => {}
            ("order", "pubkeys") => choices.order = "pubkeys DESC",
            // the name ends each order
            ("order", "name") => choices.order = "a.tag",
            ("order", _) => return Err(refused("order", "events, pubkeys or name")),
            (name, _) => return Err(refused(name, "no filter of the tags")),
        }
    }
    if choices.in_30_days && choices.kind.is_some() {
        return Err(refused("kind", "the 30 days are not counted by kind"));
    }
    Ok(choices)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(asked: &[(&'static str, &str)]) -> Result<TagsAsked, ReadError> {
        let asked = asked
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()));
        choices(&Asked(asked.collect()))
    }

    #[test]
    fn a_choice_is_a_condition_or_it_is_refused() {
        assert_eq!(
            of(&[("name", ""), ("order", "events")]).unwrap_or_else(|_| panic!("the usual")),
            TagsAsked::default()
        );
        let asked = of(&[
            ("name", "e'"),
            ("kind", "1"),
            ("nip", "none"),
            ("order", "name"),
        ]);
        let wanted = TagsAsked {
            name: Some("e'".to_owned()),
            kind: Some(1),
            in_a_nip: Some(false),
            in_30_days: false,
            order: "a.tag",
        };
        assert_eq!(asked.ok(), Some(wanted));
        for asked in [
            &[("kind", "x")][..],
            &[("nip", "1")],
            &[("period", "7d")],
            &[("period", "30d"), ("kind", "1")],
            &[("order", "tag; DROP")],
        ] {
            assert!(of(asked).is_err(), "{asked:?}");
        }
    }

    #[test]
    fn the_values_of_a_tag_are_as_many_as_the_night_found() {
        let value = |tag: &str, value: &str| OfValue {
            tag: tag.to_owned(),
            value: value.to_owned(),
            events: 9,
            pubkeys: 3,
        };
        let all = [value("t", "ferry"), value("", "img.example")];
        let hashtags = most_used("t", &all, 800);
        assert_eq!((hashtags.rows.len(), hashtags.total), (1, Some(800)));
        // of the hosts nobody counted how many they are in all
        let hosts = most_used("", &all, 0);
        assert!(matches!(&hosts.rows[0].0, Thing::Name(name) if name == "img.example"));
        assert_eq!(hosts.total, Some(1));
    }
}
