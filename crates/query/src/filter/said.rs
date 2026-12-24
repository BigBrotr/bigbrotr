//! A filter as the `cite` line of its count says it (docs/spec/api.md#cut): in words, and as the command that asks the
//! same.

use bigbrotr_core::doc::GroupBy;
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::time::Date;
use bigbrotr_core::{shell_word, visible_json};

use super::Filter;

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
        let start = |at: u64| match at % DAY {
            0 if is_dated(at) => day(at).to_string(),
            _ => at.to_string(),
        };
        let end = |at: u64| match at % DAY {
            LAST if is_dated(at) => day(at).to_string(),
            _ => at.to_string(),
        };
        let (since, until) = (self.since.map(start), self.until.map(end));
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
