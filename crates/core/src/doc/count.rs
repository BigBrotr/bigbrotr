//! `bigbrotr.count/1` (docs/spec/api.md#counts): the stored events that match a filter, how they were counted, and how
//! complete the history of their time is.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Cost, Cut, Missing, MissingWord, thousands};
use crate::time::Date;

use super::page::costed;
format_word!(CountFormat, "bigbrotr.count/1");
costed!(CountDoc: cost);

/// A count of the events that are stored here: each once, and none is an estimate. `coverage` says how many relays gave
/// their history of that time, so how far it can be from what was published.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CountDoc {
    pub format: CountFormat,
    /// Null when every kind of the filter is stored at `skip`, with `missing` `{"count": "not_collected"}`.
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
    // A count from a statistics table says how complete it is and carries its cut; any other has neither.
    /// The last insert day that the job finished; only with a statistics table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub complete_to: Option<String>,
    /// Only with a statistics table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Cut")]
    pub cut: Option<Cut>,
    /// The line to cite the number with; null when `count` is null.
    pub cite: Option<String>,
    /// The kinds of the filter that `[collect.kinds]` stores at `skip`; `[]` when none.
    pub skipped_kinds: Vec<u16>,
    pub missing: Missing,
    /// The read path the plan chose.
    pub plan: String,
    pub cost: Cost,
    pub as_of_ms: i64,
}

/// How complete the history of a count is: the rule of the denominators of a month, for the time of the filter, now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CountCoverage {
    /// The first second of `created_at` of the filter that history asks for.
    pub since: u64,
    /// The last one; null when the time goes on to the request.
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

impl CountDoc {
    /// What stands behind the number in every text: `stored here so far; 1 of 427 relays read for this month`.
    pub fn said(&self) -> String {
        let stored = match &self.complete_to {
            Some(day) => format!("stored here up to {day}"),
            None => "stored here so far".to_owned(),
        };
        let read = self.coverage.map(|c| match c.relays_collected {
            0 => "no relay was read since then".to_owned(),
            all => format!(
                "{} of {} relays read for this {}{}",
                thousands(c.relays_covered),
                thousands(all),
                c.of(),
                if c.low_coverage {
                    " (low coverage)"
                } else {
                    ""
                }
            ),
        });
        let word = |(field, word): &(String, MissingWord)| match word {
            _ if field != "coverage" => None,
            MissingWord::NotCollected => Some("the history of this time is not collected"),
            _ => Some("how many relays gave it is not known"),
        };
        let read = read.or_else(|| self.missing.0.iter().find_map(word).map(str::to_owned));
        read.map_or(stored.clone(), |read| format!("{stored}; {read}"))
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
}
