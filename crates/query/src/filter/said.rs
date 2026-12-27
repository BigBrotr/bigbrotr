//! A filter as its answers say it: in the `cite` line of its count (docs/spec/api.md#cut) in words and as the command
//! that asks the same, and as the path of the request in `links.self` (#documents).

use bigbrotr_core::doc::{GroupBy, Link, Links};
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::time::{Date, End, Time, created};
use bigbrotr_core::{shell_word, visible_json};
use serde_json::Value;

use super::{Bound, EventSort, Filter};
use crate::Cursor;

/// The longest filter that a line repeats, in bytes of its JSON.
const REPEATED: usize = 1_000;
/// The most values that the words give one by one.
const NAMED: usize = 5;

const DAY: u64 = 86_400;
/// The last second of a day.
const LAST: u64 = DAY - 1;

impl Filter {
    /// `2026-11, kinds 1, 7, 3 authors`: its time, its kinds, and how many values each other field has; empty for the
    /// whole record. A text of the filter is in the command alone, and that the restricted kinds are left out in the words
    /// alone: no command asks so.
    pub(crate) fn words(&self) -> String {
        let mut words: Vec<String> = self.time().into_iter().collect();
        if (1..=NAMED).contains(&self.kinds.len()) {
            let kinds: Vec<String> = self.kinds.iter().map(u16::to_string).collect();
            words.push(format!("kinds {}", kinds.join(", ")));
        }
        if self.without_restricted {
            let kinds = RESTRICTED.map(|kind| kind.0.to_string());
            words.push(format!("kinds all but {}", kinds.join(", ")));
        }
        if let [author] = self.authors.as_slice() {
            words.push(format!("author {}", nip19::encode(&Input::Author(*author))));
        }
        let many = [
            (self.kinds.len(), NAMED, "kinds"),
            (self.authors.len(), 1, "authors"),
            (self.ids.len(), 0, "ids"),
            (self.coordinates.len(), 0, "addresses"),
        ];
        let many = many.into_iter().filter(|(n, named, _)| n > named);
        words.extend(many.map(|(n, _, what)| format!("{n} {what}")));
        for (letter, values) in &self.tags {
            words.push(format!("{} of #{letter}", values.len()));
        }
        if let Some(relay) = &self.relay {
            words.push(format!("on {}", relay.shown()));
        }
        if self.search.is_some() {
            words.push("with the words of a search".to_owned());
        }
        words.join(", ")
    }

    fn time(&self) -> Option<String> {
        if self.since.is_none() && self.until.is_none() {
            return None;
        }
        let day = |second: u64| Date::from_days(i64::try_from(second / DAY).unwrap_or(0));
        // a later time has no date of four digits
        let is_dated = |second: u64| second < 253_402_300_800;
        // a whole day is its date
        let text = |at: u64, edge: u64| match at % DAY {
            _ if !is_dated(at) => at.to_string(),
            of_day if of_day == edge => day(at).to_string(),
            _ => format!("{} UTC", created(at)),
        };
        let since = self.since.map(|at| text(at, 0));
        let until = self.until.map(|at| text(at, LAST));
        if let (Some(from), Some(to)) = (self.since, self.until)
            && from.is_multiple_of(DAY)
            && is_dated(from)
            && day(from) == day(from).month_start()
            && to % DAY == LAST
            && i64::try_from(to / DAY).ok() == Some(day(from).next_month().days() - 1)
        {
            return since.map(|first| first[..7].to_owned());
        }
        Some(format!(
            "{}..{}",
            since.unwrap_or_default(),
            until.unwrap_or_default()
        ))
    }

    /// The path of the page of this filter after the cursor `after`.
    pub(crate) fn link(&self, after: Option<&Cursor>) -> Links {
        let mut link = self.parameters("/v1/events");
        if self.sort != EventSort::default() {
            link = link.with("sort", self.sort.as_str());
        }
        if self.with_relays {
            link = link.with("with", "relays");
        }
        let after = after.map(ToString::to_string);
        link.page(self.limit.into(), after.as_deref()).into()
    }

    /// The path of the count of this filter in the groups of `by`.
    pub(crate) fn link_of_count(&self, by: Option<GroupBy>) -> Links {
        let link = self.parameters("/v1/events/count");
        let by = by.into_iter();
        by.fold(link, |link, by| link.word("by", &by)).into()
    }

    /// `path` with the fields that select events, as the parameters that `of_parameters` reads.
    fn parameters(&self, path: &str) -> Link {
        let of = |link: Link, (name, value): (&String, &Value)| match value {
            // a coordinate and the value of a tag can hold a comma
            Value::Array(values) if name == "coordinates" || name.starts_with('#') => {
                let values = values.iter().filter_map(Value::as_str);
                values.fold(link, |link, value| link.with(name, value))
            }
            Value::Array(values) => {
                let text = |value: &Value| value.as_str().map_or(value.to_string(), str::to_owned);
                link.with(name, &values.iter().map(text).collect::<Vec<_>>().join(","))
            }
            Value::String(text) => link.with(name, text),
            instant => {
                let end = match name.as_str() {
                    // the clock, in milliseconds
                    since if since == Bound::ArrivedSince.as_str() => Some(End::First),
                    until if until == Bound::ArrivedUntil.as_str() => Some(End::Last),
                    _ => None,
                };
                let ms = instant.as_u64().map(Time::At);
                let on_the_clock = ms.zip(end).map(|(at, end)| at.written(end));
                link.with(name, &on_the_clock.unwrap_or_else(|| instant.to_string()))
            }
        };
        self.map().iter().fold(Link::to(path), of)
    }

    /// `bigbrotr query '{"kinds":[1]}' --count`; the hash of the filter in the place of one that is too long for a line,
    /// or that names a relay whose path is a secret.
    pub(crate) fn command(&self, by: Option<GroupBy>) -> String {
        let is_secret = self.relay.as_ref().is_some_and(|relay| relay.secret_path());
        let text = visible_json(&self.canonical());
        let by = match by {
            None => "",
            Some(GroupBy::Day) => " --by day",
            Some(GroupBy::Month) => " --by month",
            Some(GroupBy::Kind) => " --by kind",
        };
        if is_secret || text.len() > REPEATED {
            return format!(
                "filter {} of bigbrotr query --count{by}",
                hex::encode(self.hash())
            );
        }
        format!("bigbrotr query {} --count{by}", shell_word(&text))
    }
}
