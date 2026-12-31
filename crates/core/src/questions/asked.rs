//! What a request asks of a question. The terminal, the API and the page give it as names with a text each, and this is the
//! one place that reads them.

use std::collections::BTreeSet;
use std::fmt;

use super::{Order, Question};
use crate::time::Date;

/// The rows of a page without `limit`, and the most of one.
const ROWS: u16 = 100;
const MOST_ROWS: u16 = 500;

/// What a question takes beside what every question does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    Months,
    Kinds,
}

#[derive(Clone, Copy, Debug)]
pub struct Parameter {
    /// In a request.
    pub name: &'static str,
    /// In a command.
    pub flag: &'static str,
    /// What its value is, in a word.
    pub value: &'static str,
    /// What it does, a sentence each.
    pub says: &'static str,
}

const fn parameter(name: &'static str, value: &'static str, says: &'static str) -> Parameter {
    Parameter {
        name,
        flag: name,
        value,
        says,
    }
}

const MONTHS: &[Parameter] = &[
    parameter(
        "since",
        "MONTH",
        "The first month of created_at, as 2026-11, or all. Without it the last 12 months",
    ),
    parameter("until", "MONTH", "The last month, itself included"),
    parameter(
        "month",
        "MONTH",
        "One month, in the place of since and until",
    ),
];
const KINDS: &[Parameter] = &[parameter(
    "kinds",
    "KINDS",
    "The kinds, with commas between them. Without it every kind",
)];
const OF_EVERY_QUESTION: &[Parameter] = &[
    Parameter {
        flag: "as-of",
        ..parameter(
            "as_of",
            "DAY",
            "The answer as it was at the end of this day, as 2026-12-09. Without it the last day that is counted",
        )
    },
    parameter("sort", "ORDER", "What the rows are sorted by"),
    parameter(
        "limit",
        "ROWS",
        "The most rows of a page, 1 to 500. Without it 100",
    ),
    parameter(
        "cursor",
        "NEXT",
        "The next of the page before: the rows after it",
    ),
    parameter(
        "format",
        "FORM",
        "Every row as one file, in the place of pages",
    ),
];

impl Question {
    pub fn parameters(&self) -> impl Iterator<Item = &'static Parameter> + Clone {
        let own = self.takes.iter().flat_map(|takes| match takes {
            Takes::Months => MONTHS,
            Takes::Kinds => KINDS,
        });
        own.chain(OF_EVERY_QUESTION)
    }

    /// The values of the parameter `of`; `None`: more than a list has.
    pub fn words(&self, of: &Parameter) -> Option<Vec<&'static str>> {
        match of.name {
            "sort" => Some(self.orders.iter().map(|order| order.word).collect()),
            "format" => Some(vec!["csv"]),
            _ => None,
        }
    }
}

/// The first month of an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Since {
    /// With the last one 12 months.
    LastYear,
    /// The first that there is.
    First,
    /// Its first day.
    Month(Date),
}

/// Where a page begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct After {
    /// The day that the numbers of the walk go to.
    pub as_of: Date,
    /// So many rows went by.
    pub rows: u64,
    /// The answer that the walk is of, as a number: another one when the numbers are others, or the request.
    pub of: u64,
}

impl fmt::Display for After {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}-{:016x}", self.as_of.days(), self.rows, self.of)
    }
}

impl After {
    fn read(text: &str) -> Option<After> {
        let mut parts = text.splitn(3, '-');
        Some(After {
            as_of: Date::from_days(parts.next()?.parse::<u16>().ok()?.into()),
            rows: parts.next()?.parse().ok()?,
            of: u64::from_str_radix(parts.next()?, 16).ok()?,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Asked {
    pub since: Since,
    /// The first day of the last month; `None`: the month of the last day that is counted.
    pub until: Option<Date>,
    /// Each once, in their order; empty: every kind.
    pub kinds: Vec<u16>,
    /// `None`: the last day that is counted.
    pub as_of: Option<Date>,
    pub order: Order,
    pub limit: u16,
    pub after: Option<After>,
    /// Every row as a file, without pages.
    pub is_file: bool,
}

impl Asked {
    /// Nothing given: the first page of the last 12 months.
    pub fn nothing(question: &Question) -> Asked {
        Asked {
            since: Since::LastYear,
            until: None,
            kinds: Vec::new(),
            as_of: None,
            order: question.orders[0],
            limit: ROWS,
            after: None,
            is_file: false,
        }
    }

    /// What `given` asks of `question`. `Err`: each name that is wrong, with the reason.
    pub fn of(
        question: &Question,
        given: &[(String, String)],
    ) -> Result<Asked, Vec<(String, String)>> {
        let mut asked = Asked::nothing(question);
        let (mut wrong, mut names) = (Vec::new(), BTreeSet::new());
        for (name, value) in given {
            let read = match names.insert(name.as_str()) {
                true => asked.read(question, name, value),
                false => Err("it is given twice".to_owned()),
            };
            wrong.extend(read.err().map(|why| (name.clone(), why)));
        }
        if names.contains("month") && (names.contains("since") || names.contains("until")) {
            let why = "it stands in the place of since and until";
            wrong.push(("month".to_owned(), why.to_owned()));
        } else if let (Since::Month(since), Some(until)) = (asked.since, asked.until)
            && since > until
        {
            wrong.push(("since".to_owned(), "it is after until".to_owned()));
        }
        for name in ["limit", "cursor"] {
            if asked.is_file && names.contains(name) {
                wrong.push((name.to_owned(), "a file has every row".to_owned()));
            }
        }
        if wrong.is_empty() {
            Ok(asked)
        } else {
            Err(wrong)
        }
    }

    fn read(&mut self, question: &Question, name: &str, value: &str) -> Result<(), String> {
        if !question.parameters().any(|of| of.name == name) {
            let names: Vec<&str> = question.parameters().map(|of| of.name).collect();
            let (name, names) = (question.name, names.join(", "));
            return Err(format!("there is no such parameter: {name} takes {names}"));
        }
        match name {
            "since" if value == "all" => self.since = Since::First,
            "since" => self.since = Since::Month(month(value).map_err(|e| format!("{e}, or all"))?),
            "until" => self.until = Some(month(value)?),
            "month" => {
                let month = month(value)?;
                (self.since, self.until) = (Since::Month(month), Some(month));
            }
            "kinds" => {
                let kinds = value.split(',').map(|kind| {
                    let kind = kind.trim();
                    kind.parse()
                        .map_err(|_| format!("{kind:?} is no kind from 0 to 65535"))
                });
                self.kinds = kinds
                    .collect::<Result<BTreeSet<u16>, String>>()?
                    .into_iter()
                    .collect();
            }
            "as_of" => {
                let day = Date::parse_day(value).filter(|day| is_counted(*day));
                self.as_of = Some(day.ok_or("not a day as 2026-12-09")?);
            }
            "sort" => {
                let order = question.orders.iter().find(|order| order.word == value);
                let words = || question.orders.iter().map(|order| order.word);
                self.order = *order.ok_or_else(|| words().collect::<Vec<_>>().join(" or "))?;
            }
            "limit" => {
                let limit = value
                    .parse()
                    .ok()
                    .filter(|rows| (1..=MOST_ROWS).contains(rows));
                self.limit = limit.ok_or_else(|| format!("not a number from 1 to {MOST_ROWS}"))?;
            }
            "cursor" => self.after = Some(After::read(value).ok_or("not the next of a page")?),
            _ if value == "csv" => self.is_file = true,
            _ => return Err("not csv".to_owned()),
        }
        Ok(())
    }

    /// The first days of the first and the last month of an answer that goes to `as_of`.
    pub fn months(&self, as_of: Date) -> (Date, Date) {
        let until = self.until.unwrap_or(as_of.month_start());
        let since = match self.since {
            Since::LastYear => until.months_ago(11),
            Since::First => Date::from_days(0),
            Since::Month(month) => month,
        };
        (since, until)
    }

    /// The parameters of `question` that give the same rows again, also when more days are counted, from the first page on.
    pub fn repeated(&self, question: &Question, as_of: Date) -> Vec<(&'static str, String)> {
        let (since, until) = self.months(as_of);
        let mut given = match self.since {
            _ if since == until => vec![("month", month_of(until))],
            Since::First => vec![("since", "all".to_owned()), ("until", month_of(until))],
            _ => vec![("since", month_of(since)), ("until", month_of(until))],
        };
        if !self.kinds.is_empty() {
            let kinds: Vec<String> = self.kinds.iter().map(u16::to_string).collect();
            given.push(("kinds", kinds.join(",")));
        }
        if self.order.word != question.orders[0].word {
            given.push(("sort", self.order.word.to_owned()));
        }
        given.push(("as_of", as_of.to_string()));
        given
    }
}

/// `YYYY-MM`.
pub fn month_of(day: Date) -> String {
    day.to_string().split_at(7).0.to_owned()
}

fn month(text: &str) -> Result<Date, String> {
    let month = Date::parse_month(text).filter(|month| is_counted(*month));
    month.ok_or_else(|| "not a month as 2026-11".to_owned())
}

/// Whether the tables can hold the day: 1970-01-01 to 2149-06-06.
fn is_counted(day: Date) -> bool {
    u16::try_from(day.days()).is_ok()
}

#[cfg(test)]
mod tests;
