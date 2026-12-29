//! `bigbrotr.count/1` (docs/spec/api.md#counts): the stored events that match a filter, how they were counted, and how
//! complete the history of their time is.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Cost, Cut, KindRange, Links, Missing, MissingWord, thousands, without_tags};
use crate::time::Date;

use super::page::costed;
format_word!(CountFormat, "bigbrotr.count/1");
costed!(CountDoc: cost);

/// A count of the events that are stored here: each once, and none is an estimate. `coverage` says how many relays gave
/// their history of that time, so how far it can be from what was published.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CountDoc {
    pub format: CountFormat,
    /// Null when every kind of the filter is stored at `skip`, with `missing` `{"count": "not_collected"}`, and with
    /// `not_measured` when nothing is found and `untagged_kinds` names a kind.
    pub count: Option<u64>,
    pub basis: CountBasis,
    /// What the groups of `items` are; absent for the one number alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "GroupBy")]
    pub by: Option<GroupBy>,
    /// Only with `by`, and not when `count` is null: each group that has an event, the oldest first, or by kind. Their
    /// counts add up to `count`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<CountGroup>")]
    pub items: Option<Vec<CountGroup>>,
    /// The relays that gave the time that the filter asks for. Null when history asks for nothing of it
    /// (`not_collected`), when the count left no room to read it (`over_budget`), and for a filter with ids or
    /// coordinates, which asks for no time.
    pub coverage: Option<CountCoverage>,
    // A number that stops at the last closed day says so and carries its cut; one of now has neither, also where the
    // statistics gave it with what arrived since.
    /// The last insert day of the count; only when what arrived after it is not in the number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub complete_to: Option<String>,
    /// Only with `complete_to`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Cut")]
    pub cut: Option<Cut>,
    /// The line to cite the number with; null when `count` is null, and when the number left no time to read what it rests
    /// on (`over_budget`).
    pub cite: Option<String>,
    /// The kinds of the filter that `[collect.kinds]` stores at `skip`; `[]` when none.
    pub skipped_kinds: Vec<u16>,
    // docs/spec/statistics.md#untagged.
    /// The kinds of which a stored event can have lost a tag that the filter asks for, as at `meta`: `count` is then
    /// the least that it can be. Those of the filter, each a number; of every kind, as numbers and ranges, for a filter
    /// with no `kinds`. `[]` when none.
    pub untagged_kinds: Vec<KindRange>,
    // docs/spec/security.md#public-mode.
    /// The restricted kinds that the filter can match and that the count leaves out, stored or not, because the request
    /// has no token; `[]` with one.
    pub restricted_kinds: Vec<u16>,
    pub missing: Missing,
    /// The read path the plan chose.
    pub plan: String,
    pub cost: Cost,
    pub as_of_ms: i64,
    pub links: Links,
}

/// How complete the history of a count is: the rule of the denominators of a month, for the time of the filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CountCoverage {
    /// The instant up to which it is true, Unix ms: that of its read, which `serve` gives again for a minute at most. What
    /// a relay gave since then, and a relay that is read for the first time since then, is in none of its numbers.
    pub as_of_ms: i64,
    /// The first second of `created_at` of the filter that history asks for.
    pub since: u64,
    /// The last one; null when the time goes on to `as_of_ms`.
    pub until: Option<u64>,
    /// Those of `relays_collected` that could have held events of that time and whose sessions covered 90% of it, for
    /// each kind of the filter.
    pub relays_covered: u64,
    /// The relays that this installation read at any time since `since`.
    pub relays_collected: u64,
    /// Fewer than 80% of the relays covered it.
    pub low_coverage: bool,
}

impl CountCoverage {
    /// `month` when the time is one whole month, `day` when it is one whole day, else `time`.
    fn of(&self) -> &'static str {
        let Some(until) = self.until else {
            return "time";
        };
        let (day, after) = (self.since / 86_400, until.saturating_add(1) / 86_400);
        let is_whole = self.since.is_multiple_of(86_400) && until % 86_400 == 86_399;
        let date = Date::from_days(i64::try_from(day).unwrap_or(0));
        let month = [date, date.next_month()].map(|d| u64::try_from(d.days()).unwrap_or(0));
        if is_whole && after == day + 1 {
            "day"
        } else if is_whole && date == date.month_start() && month == [day, after] {
            "month"
        } else {
            "time"
        }
    }
}

/// What stands behind a number of stored events: how many relays gave their history of its time. `Err`: the word for no
/// answer; `None` for a filter with ids or coordinates, which asks for no time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Behind(pub Result<CountCoverage, Option<MissingWord>>);

impl Behind {
    /// The words of it in every text: `stored here so far; 1 of 427 relays read for this month`. `complete_to`: the last
    /// day of a number from a statistics table.
    // Not a parser: `complete_to` is a day that this program wrote, and it stands in the text as it is.
    pub fn said(&self, complete_to: Option<&str>) -> String {
        let stored = match complete_to {
            Some(day) => format!("stored here up to {day}"),
            None => "stored here so far".to_owned(),
        };
        let read = match self.0 {
            Ok(c) if c.relays_collected == 0 => format!("no relay was read for this {}", c.of()),
            Ok(c) => format!(
                "{} of {} {} read for this {}{}",
                thousands(c.relays_covered),
                thousands(c.relays_collected),
                if c.relays_collected == 1 {
                    "relay"
                } else {
                    "relays"
                },
                c.of(),
                if c.low_coverage {
                    " (low coverage)"
                } else {
                    ""
                }
            ),
            Err(None) => return stored,
            Err(Some(MissingWord::NotCollected)) => {
                "the history of this time is not collected".to_owned()
            }
            Err(Some(_)) => "how many relays gave it is not known".to_owned(),
        };
        format!("{stored}; {read}")
    }
}

impl CountDoc {
    /// What stands behind the number, in words.
    pub fn said(&self) -> String {
        let word = || {
            let mut words = self.missing.0.iter();
            words.find_map(|(field, word)| (field == "coverage").then_some(*word))
        };
        let said = Behind(self.coverage.ok_or_else(word)).said(self.complete_to.as_deref());
        match without_tags(&self.untagged_kinds) {
            Some(why) => format!("{said}; {why}"),
            None => said,
        }
    }

    /// Whether the record can hold more events of the filter than `count`.
    pub fn is_at_least(&self) -> bool {
        !self.untagged_kinds.is_empty()
    }
}

/// The groups of a count. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    /// UTC days of `created_at`.
    Day,
    /// UTC months of `created_at`.
    Month,
    Kind,
}

/// The events of one group: of a period, or of a kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum CountGroup {
    // before `Day`, which reads an object with no `start`
    Kind(KindCount),
    Day(DayCount),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DayCount {
    /// The first day of the period, `YYYY-MM-DD`; null for the events dated after the year 9999.
    pub start: Option<String>,
    /// The events of the period.
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindCount {
    /// The kind number.
    pub kind: u16,
    /// The events of the kind.
    pub count: u64,
}

/// How it was counted; the number is the same. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CountBasis {
    /// The distinct ids of the events, whole.
    DistinctIds,
    /// The distinct keys of the locators of the path that `plan` names: `created_at`, kind, and the first bytes of the
    /// author and of the id.
    Locator,
    /// An exact statistics table.
    Statistics,
    /// The number of the events that the record has got, as `bigbrotr status` shows it: that of a count with no
    /// condition.
    Stored,
}
