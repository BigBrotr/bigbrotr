//! `[keep] events` and `[keep] text`: how much of the past the record has, and from when on with its text.

use bigbrotr_core::keep::{Events, Keep, Since};

use super::size;
use super::table::KeepSettings;
use super::value::{Item, Value, Wrong, quoted, string};
use crate::date::Date;

/// The shortest time in the file, in months.
const NEWEST: u32 = 3;

/// The time from which history reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    All,
    /// No history.
    LiveOnly,
    From(Date),
}

impl Window {
    /// The oldest `created_at` that history asks for; `None`: it asks nothing.
    pub(crate) fn first_s(self) -> Option<u64> {
        match self {
            Window::All => Some(0),
            Window::LiveOnly => None,
            Window::From(day) => Some(u64::try_from(day.days()).unwrap_or(0) * 86_400),
        }
    }
}

impl std::fmt::Display for Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Window::All => f.write_str("all"),
            Window::LiveOnly => f.write_str("none"),
            Window::From(day) => write!(f, "{day}"),
        }
    }
}

/// `all`, `18mo`, `2y`, `2024-01-01`. An error with no text: `text` is none of these.
fn since(text: &str) -> Result<Since, String> {
    if text == "all" {
        return Ok(Since::All);
    }
    if let Some(day) = Date::parse_day(text).or_else(|| Date::parse_month(text)) {
        return if day > crate::date::today() {
            Err(format!("{day} is in the future"))
        } else {
            Ok(Since::Day(day))
        };
    }
    let months = bigbrotr_core::time::quantity(text).and_then(|(n, unit)| match unit {
        "mo" | "month" | "months" => Some(n),
        "y" | "year" | "years" => n.checked_mul(12),
        _ => None,
    });
    match months {
        Some(n) if n < NEWEST => Err(format!("the newest {NEWEST} months always stay")),
        Some(n) => Ok(Since::Months(n)),
        None => Err(String::new()),
    }
}

/// What `since` reads, `new`, or `500GB`, as the file and `--keep` take it.
pub(crate) fn parse(text: &str) -> Result<Events, String> {
    match since(text) {
        Ok(since) => Ok(Events::Since(since)),
        Err(why) if !why.is_empty() => Err(why),
        Err(_) if text == "new" => Ok(Events::New),
        Err(_) => match size::parse(text) {
            Ok(bytes) if bytes > 0 => Ok(Events::Size(bytes)),
            _ => Err(String::new()),
        },
    }
}

/// The same for `text`.
pub(crate) fn word_of(since: Since) -> String {
    match since {
        Since::All => "all".into(),
        Since::Months(n) => format!("{n}mo"),
        Since::Day(day) => day.to_string(),
    }
}

/// The word of the file.
pub(crate) fn word(events: Events) -> String {
    match events {
        Events::Since(since) => word_of(since),
        Events::New => "new".into(),
        Events::Size(bytes) => size::text(bytes),
    }
}

impl KeepSettings {
    /// The rule that the file asks for, as the store holds it: the store decides whether it is in force.
    pub(crate) fn rule(&self) -> Keep {
        Keep {
            events: self.events,
            text: self.text,
            text_max: self
                .text_max
                .0
                .map(|most| u32::try_from(most).unwrap_or(u32::MAX)),
            kinds: self.kinds.rules().to_vec(),
            others: self.kinds.others(),
        }
    }

    /// What history reads on the day `today` once the rule is in force. A month is kept whole.
    pub(crate) fn window(&self, today: Date) -> Window {
        match self.events {
            Events::Since(Since::All) | Events::Size(_) => Window::All,
            Events::New => Window::LiveOnly,
            Events::Since(since) => {
                let day = i64::try_from(since.oldest(today) / 86_400).unwrap_or(0);
                Window::From(Date::from_days(day))
            }
        }
    }
}

impl Value for Events {
    fn takes() -> String {
        "\"all\", \"new\" (from now on), a time, as \"18mo\" or \"2y\", a day, as \"2024-01-01\", or a room on the \
         disk, as \"500GB\""
            .into()
    }
    fn read(item: &Item<'_>) -> Result<Events, Wrong> {
        parse(string(item)?).map_err(Wrong::from)
    }
    fn write(&self) -> String {
        quoted(&word(*self))
    }
}

impl Value for Since {
    fn takes() -> String {
        "\"all\", a time, as \"18mo\" or \"2y\", or a day, as \"2024-01-01\"".into()
    }
    fn read(item: &Item<'_>) -> Result<Since, Wrong> {
        since(string(item)?).map_err(Wrong::from)
    }
    fn write(&self) -> String {
        quoted(&word_of(*self))
    }
}
