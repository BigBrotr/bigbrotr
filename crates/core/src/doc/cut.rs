//! The cut of a statistics answer and its one `cite` line (docs/spec/api.md#cut), and the keys that every
//! statistics answer has (docs/spec/api.md#res-stats).

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{FailedTable, Missing, MissingWord, unknown_failure};
use crate::time::{age, at_second};

/// What a statistics answer was computed from: with the same cut, the same request gives the same number.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Cut {
    /// The last insert day included, `YYYY-MM-DD`.
    pub as_of: String,
    pub source: Source,
    /// The version of the relay map that the tables count by, the oldest one of them; for the reach of the relays the
    /// newest one.
    pub canon: u32,
    /// The months of the answer, `YYYY-MM`, that still count by an older map than `canon`: each runs again within 30 days.
    /// The key is absent when there is none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub canon_old_months: Vec<String>,
    /// The map version of the rows of removed months that a rebuild carried over; null when no removed month is
    /// kept.
    pub canon_removed: Option<u32>,
    /// The import runs whose rows are in the counts (the `src` values).
    pub imports: Vec<u16>,
    pub config_hash: String,
    /// The last migration of the record that the answer was read from.
    pub schema: u32,
    /// The version of the binary that built the answer.
    pub software: String,
}

/// The installation that the numbers come from: two installations give two numbers for one question.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Source {
    /// `[identity] name`; null when the operator set none.
    pub name: Option<String>,
    /// The public part of the identity key; null with no key file.
    pub npub: Option<String>,
}

/// `text` in lower case, each run of characters outside `a-z0-9` as one `-`, none at an end; at most `most` characters.
pub fn slug(text: &str, most: usize) -> String {
    let text = text.to_ascii_lowercase();
    let words = text.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()));
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    let slug: String = words.join("-").chars().take(most).collect();
    slug.trim_end_matches('-').to_owned()
}

impl fmt::Display for Source {
    /// The start of a `cite` line: `<name> (<npub>)`, the one of the two that is there, or `unnamed installation`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.name, &self.npub) {
            (Some(name), Some(npub)) => write!(f, "{name} ({npub})"),
            (Some(one), None) | (None, Some(one)) => f.write_str(one),
            (None, None) => f.write_str("unnamed installation"),
        }
    }
}

/// The page that says how each question is counted (docs/spec/api.md#resources).
pub const METHODS: &str = "/docs/methods";

/// The denominator slot of `cite`, by the table of docs/spec/api.md#cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denominator {
    /// `relays covered <covered> of <collected> in <month>`: the coverage of the month (and kind) that the table names. A
    /// count, which has no month, has it without its last words.
    Covered {
        covered: u64,
        collected: u64,
        /// YYYYMM.
        month: Option<u32>,
    },
    /// `denominator none`: the question counts what was seen.
    None,
}

impl Cut {
    /// The line to cite a count of the events of `filter`, in words, as of `at`: `insert day <as_of>` from the
    /// statistics, else the second of the newest event that it can hold, `2026-12-09 10:42:17 UTC`. The record grows, so
    /// `command` gives the same number again only from the statistics. Its form is that of docs/spec/api.md#cut.
    // Not a parser: it puts the words of the core in a line, and reads nothing out of them.
    pub fn cite_count(
        &self,
        filter: &str,
        at: &str,
        denominator: Denominator,
        command: &str,
    ) -> String {
        self.line(&joined("count", filter), at, denominator, command)
    }

    fn line(&self, asked: &str, at: &str, denominator: Denominator, command: &str) -> String {
        let old = match self.canon_old_months.len() {
            0 => None,
            1 => Some("1 month by an older one".to_owned()),
            n => Some(format!("{n} months by an older one")),
        };
        let removed = self.canon_removed.map(|v| format!("removed months {v}"));
        let others: Vec<String> = removed.into_iter().chain(old).collect();
        let others = match others.is_empty() {
            true => String::new(),
            false => format!(" ({})", others.join("; ")),
        };
        let imports = if self.imports.is_empty() {
            "none".to_owned()
        } else {
            // `, ` and never `,`: a list of ids must not read as one number with a thousands separator.
            let ids: Vec<String> = self.imports.iter().map(u16::to_string).collect();
            ids.join(", ")
        };
        let denominator = match denominator {
            Denominator::Covered {
                covered,
                collected,
                month,
            } => format!(
                "relays covered {} of {}{}",
                thousands(covered),
                thousands(collected),
                month.map_or_else(String::new, |month| {
                    format!(" in {:04}-{:02}", month / 100, month % 100)
                })
            ),
            Denominator::None => "denominator none".to_owned(),
        };
        format!(
            "{source} · bigbrotr {software} · {asked} · as of {at} · map {canon}{others} · imports {imports} · \
             config {config} · schema {schema} · {denominator} · {command}",
            source = self.source,
            software = self.software,
            canon = self.canon,
            config = self.config_hash,
            schema = self.schema,
        )
    }
}

/// `head tail`, or `head` alone when `tail` is empty.
fn joined(head: &str, tail: &str) -> String {
    if tail.is_empty() {
        head.to_owned()
    } else {
        format!("{head} {tail}")
    }
}

/// `part / whole`, `None` when `whole` is 0. Every integer of a document is below 2^53 (docs/spec/api.md#conventions),
/// so both counts are exact in f64 and the share is the one rounding of the division.
#[allow(clippy::as_conversions)]
pub fn share(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

/// `1,301`: the digits in groups of three, as every text for people writes a count (docs/spec/api.md#cut,
/// docs/spec/cli.md#output).
pub fn thousands(n: u64) -> String {
    grouped(&n.to_string())
}

fn grouped(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// An amount as sats, `14,778,495.021`: with the part of a sat only where there is one. Anybody can state any amount, so a sum
/// of them can be more than 64 bits hold.
pub fn sats(msat: i128) -> String {
    let sign = if msat < 0 { "-" } else { "" };
    let msat = msat.unsigned_abs();
    let whole = grouped(&(msat / 1_000).to_string());
    match msat % 1_000 {
        0 => format!("{sign}{whole}"),
        part => format!("{sign}{whole}.{part:03}"),
    }
}

/// How long the time of a number is. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    Day,
    Week,
    Month,
}

// docs/spec/web.md#first-day.
/// When the first numbers of an installation, or of a question that is counted by month, are there, and what answers
/// until then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FirstCount {
    /// What is counted first: `month` for a question of whole months where days are counted, else `day`.
    pub period: Period,
    /// 00:30 UTC after the first day; for a month the first run of the job of the months that can have one. Null once that
    /// time has passed, also after a restore: they are being counted now.
    pub at_ms: Option<i64>,
    /// The seconds to that time, or until it is worth to ask again.
    pub in_s: u32,
    /// The command that counts what is stored now.
    pub meanwhile: String,
    /// The table whose count failed: then `at_ms` is the next try, null while it is due or runs, and the first numbers
    /// are there when a try ends well. Null while nothing failed; null with a word in `missing` while nobody can say
    /// it: `not_measured` maintain does not run, `not_yet` it has not read the state of its jobs, `not_read` PostgreSQL
    /// does not answer.
    pub failed: Option<Box<FailedTable>>,
    pub missing: Missing,
}

impl FirstCount {
    /// From the midnight UTC that ends a day to the time at which its numbers are there: it is closed at 00:15.
    pub const AFTER_MIDNIGHT_MS: i64 = 30 * 60_000;

    /// `2026-11-16 00:30 UTC, in 11 h 20 min`; `None` while the day is being counted.
    pub fn at(&self) -> Option<String> {
        let at = at_second(self.at_ms?).replace(":00 UTC", " UTC");
        Some(format!("{at}, in {}", age(u64::from(self.in_s) * 1000)))
    }

    /// Its word: `failed` is no other form of `not_yet`.
    pub fn word(&self) -> MissingWord {
        match self.failed {
            Some(_) => MissingWord::Failed,
            None => MissingWord::NotYet,
        }
    }

    /// The word for why nobody can say that its count comes: maintain, which counts, does not run, or the time has passed
    /// and it is not known whether the count failed.
    fn doubt(&self) -> Option<MissingWord> {
        let (_, word) = self.missing.0.first()?;
        (self.at_ms.is_none() || *word == MissingWord::NotMeasured).then_some(*word)
    }

    pub fn is_in_doubt(&self) -> bool {
        self.doubt().is_some()
    }

    /// The clause that every surface says.
    pub fn when(&self) -> String {
        if let Some(failed) = &self.failed {
            let now_ms = (self.at_ms).map_or(i64::MAX, |at| at - i64::from(self.in_s) * 1000);
            let clause = failed.clause(now_ms);
            return match self.doubt() {
                Some(word) => format!(
                    "{clause}; {}, so nothing is counted now",
                    unknown_failure(word)
                ),
                None => clause,
            };
        }
        let ended = match self.period {
            Period::Month => "months",
            _ => "days",
        };
        match self.doubt() {
            Some(word @ MissingWord::NotMeasured) => {
                return format!("{}, so nothing is counted now", unknown_failure(word));
            }
            Some(word) => {
                return format!(
                    "the {ended} that ended are not counted yet, and it is not known now whether their count failed: {}",
                    unknown_failure(word)
                );
            }
            None => {}
        }
        match (self.period, self.at()) {
            (Period::Month, Some(at)) => {
                format!("a month is counted after its end, at the earliest at {at}")
            }
            (_, Some(at)) => format!("the first full day is counted at {at}"),
            (_, None) => format!("the {ended} that ended are being counted now"),
        }
    }
}
