//! The cut of a statistics answer and its one `cite` line (docs/spec/api.md#cut), and the keys that every
//! statistics answer has (docs/spec/api.md#res-stats).

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::problem::Instead;
use super::stats::Period;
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

/// The most characters of `[identity] name` in the name of a file.
const SLUG: usize = 32;

impl Source {
    /// The installation in the name of a file: its name in the characters `a-z0-9-`, the 8 characters after `npub1` where
    /// it has none, or `unnamed`.
    pub fn slug(&self) -> String {
        let name = self.name.as_deref().map(|name| slug(name, SLUG));
        let key = || self.npub.as_ref()?.strip_prefix("npub1")?.get(..8);
        match name.filter(|name| !name.is_empty()) {
            Some(name) => name,
            None => key().unwrap_or("unnamed").to_owned(),
        }
    }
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

/// A statistics question as the CLI names it, with whether its tables keep each insert day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Question {
    Events,
    Replication(CountBy),
    Authors,
    AuthorVolume,
    Cited,
    /// v0.5.
    Delay,
    Deletions,
    Overlap,
    /// `stats relay <url>`.
    Relay,
    ArrivalSpread,
    SpotChecks,
    DeletionCompliance,
    NoHolderLeft,
    SelectiveAbsence,
    RelayReach,
    /// The relays as a population, per ended day of the census.
    RelayCensus,
    /// The events whose every holder is in one group of relays.
    OneGroup,
    Zaps,
    /// The headline numbers over time: no question of the statistics index.
    Summary,
}

/// The page that says how each question is counted (docs/spec/api.md#resources).
pub const METHODS: &str = "/docs/methods";

impl Question {
    /// The word of `bigbrotr stats <word>`.
    pub fn word(self) -> &'static str {
        match self {
            Question::Events => "events",
            Question::Replication(_) => "replication",
            Question::Authors => "authors",
            Question::AuthorVolume => "author-volume",
            Question::Cited => "cited",
            Question::Delay => "delay",
            Question::Deletions => "deletions",
            Question::Overlap => "overlap",
            Question::Relay => "relay",
            Question::ArrivalSpread => "arrival-spread",
            Question::SpotChecks => "spot-checks",
            Question::DeletionCompliance => "deletion-compliance",
            Question::NoHolderLeft => "no-holder-left",
            Question::SelectiveAbsence => "selective-absence",
            Question::RelayReach => "relay-reach",
            Question::RelayCensus => "relay-census",
            Question::OneGroup => "one-group",
            Question::Zaps => "zaps",
            Question::Summary => "summary",
        }
    }

    /// `bigbrotr stats <word> <args> --as-of <as_of>`.
    pub fn command(self, args: &str, as_of: Option<&str>) -> String {
        let command = joined(&format!("bigbrotr stats {}", self.word()), args);
        as_of.map_or(command.clone(), |day| format!("{command} --as-of {day}"))
    }

    /// Whether an answer at an earlier insert day is exact: false for the questions that keep only their last state
    /// ("Where it is not" of docs/spec/api.md#cut), which answer `as_of` with `422`. `relay` takes `as_of`: with one
    /// before the current cut, its parts from such tables are null with `not_kept_per_insert_day`.
    pub fn per_insert_day(self) -> bool {
        match self {
            Question::Replication(count_by) => count_by == CountBy::SeenAtAnyTime,
            Question::Authors
            | Question::AuthorVolume
            | Question::Overlap
            | Question::DeletionCompliance
            | Question::NoHolderLeft
            | Question::SelectiveAbsence
            | Question::RelayReach
            | Question::RelayCensus
            | Question::OneGroup => false,
            Question::Events
            | Question::Cited
            | Question::Delay
            | Question::Deletions
            | Question::Relay
            | Question::ArrivalSpread
            | Question::SpotChecks
            | Question::Zaps
            | Question::Summary => true,
        }
    }
}

impl Question {
    /// Where the installation says how the question is counted, `links.methods` of its document.
    pub fn methods(self) -> String {
        format!("{METHODS}#{}", self.word())
    }

    /// What answers in place of a question that keeps only its last state, asked at an earlier insert day ("Where it is
    /// not" of docs/spec/api.md#cut): the SQL recipe that counts it from the record, or how it is counted, never a recipe of
    /// another question.
    pub fn instead(self) -> Instead {
        match self {
            Question::Authors => Instead::Recipe(12),
            Question::Overlap => Instead::Recipe(13),
            _ => Instead::Methods(self.word()),
        }
    }
}

// docs/spec/statistics.md#replication-month.
/// What `replication` counts per event. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CountBy {
    /// The relays seen holding it at any time, a relay that removed it later included.
    SeenAtAnyTime,
    /// The same, less the relays whose latest removal has no `back`.
    HeldAtLastAudit,
    /// Distinct content groups.
    ContentGroups,
}

/// The denominator slot of `cite`, by the table of docs/spec/api.md#cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denominator<'a> {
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
    /// A v0.8 or v0.10 question: the `params` of the answer as `name value` pairs (`min_answers 20`), or
    /// `params none`: `params_slot` writes it.
    Params(&'a str),
}

/// The parts of a `cite` line that come from the question and its answer, not from the cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cited<'a> {
    pub question: Question,
    /// The filter as the text names it: `2026-11, kinds 1`; empty for none.
    pub filter: &'a str,
    /// The arguments of `bigbrotr stats <word>` that repeat the answer, `--as-of` left out:
    /// `--month 2026-11 --kinds 1`; empty for none.
    pub args: &'a str,
    /// The insert day of the oldest run in an answer of the monthly job, when it is before `cut.as_of`, the day of the
    /// newest one: the months of the answer end on more than one day.
    pub oldest_run: Option<&'a str>,
    pub denominator: Denominator<'a>,
}

impl Cut {
    /// The one `cite` format of docs/spec/api.md#cut:
    /// `<source> · bigbrotr <version> · <question> <filter> · as of insert day <as_of> · map <canon>[ (removed months
    /// <canon_removed>; <n> months by an older one)] · imports <list or none> · config <config_hash> · schema <schema> · <denominator> · <the CLI
    /// command that repeats the answer>`. The command ends with `--as-of <as_of>` only for a question kept per
    /// insert day, as any other gets `422 cut-not-kept` for it.
    pub fn cite(&self, cited: &Cited<'_>) -> String {
        let word = cited.question.word();
        let days = match cited.oldest_run {
            Some(first) => format!("insert days {first} to {}", self.as_of),
            None => format!("insert day {}", self.as_of),
        };
        let as_of = cited.question.per_insert_day().then_some(&*self.as_of);
        let command = cited.question.command(cited.args, as_of);
        self.line(
            &joined(word, cited.filter),
            &days,
            cited.denominator,
            &command,
        )
    }

    /// The same line for a count of the events of `filter`, in words, as of `at`: `insert day <as_of>` from the
    /// statistics, else the second of the newest event that it can hold, `2026-12-09 10:42:17 UTC`. The record grows, so
    /// `command` gives the same number again only from the statistics.
    // Not a parser: it puts the words of the core in a line, and reads nothing out of them.
    pub fn cite_count(
        &self,
        filter: &str,
        at: &str,
        denominator: Denominator<'_>,
        command: &str,
    ) -> String {
        self.line(&joined("count", filter), at, denominator, command)
    }

    fn line(&self, asked: &str, at: &str, denominator: Denominator<'_>, command: &str) -> String {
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
            Denominator::Params(pairs) => pairs.to_owned(),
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

/// `1,301`: the digits in groups of three, as every text for people writes a count (docs/spec/api.md#cut,
/// docs/spec/cli.md#output).
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// An amount as sats, `14,778,495.021`: with the part of a sat only where there is one.
pub fn sats(msat: u64) -> String {
    match (msat / 1_000, msat % 1_000) {
        (whole, 0) => thousands(whole),
        (whole, part) => format!("{}.{part:03}", thousands(whole)),
    }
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

/// The periods of a statistics answer, by their first day: an answer of days or weeks has two days here, `2026-11-28`,
/// one of months two months, `2026-11`. A request can write an end in the other form, and gets it back as written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnswerRange {
    /// Null: from the first period that there is.
    pub since: Option<String>,
    /// The last period, itself in the answer: the one of the request, else that of the last insert day of the answer.
    pub until: String,
    /// The request named no start, so the answer has the last 30 days, or the last 12 months of a question by week or
    /// month: the command that gives every period of the same insert day, as `since=all` does over HTTP. Null when a start
    /// was named.
    pub wider: Option<String>,
}

/// How complete the tables of a statistics answer are (docs/spec/api.md#res-stats).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Complete {
    /// The last insert day that the job finished, `YYYY-MM-DD`: the newest `as_of` that can be asked.
    pub complete_to: String,
    /// Null unless a table of the answer is being rebuilt; then the answer is its last good state.
    pub rebuilding: Option<Rebuilding>,
    /// Null unless the last run of a table of the answer failed, or waits for one that did; then the answer has the
    /// numbers of the runs before, which are right, and lacks what the failed one was to add. Null with
    /// the word of why nobody can say it in `missing`, as in `first_count`.
    pub failed: Option<FailedTable>,
}

/// What to cite of a statistics answer (docs/spec/api.md#cut).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Citation {
    pub cut: Cut,
    /// The line to cite the answer with.
    pub cite: String,
}

// docs/spec/statistics.md#month-kept.
/// A month that a removal of its source kept as it was computed before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeptMonth {
    /// `YYYY-MM`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`.
    pub as_of: String,
    /// `computed on <as_of>, before the removal of its source`.
    pub note: String,
}

impl KeptMonth {
    pub fn new(month: String, as_of: String) -> KeptMonth {
        KeptMonth {
            month,
            note: format!("computed on {as_of}, before the removal of its source"),
            as_of,
        }
    }
}

// docs/spec/statistics.md#rebuild.
/// A table being rebuilt: the answer holds its last good state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Rebuilding {
    /// The time the rebuild started.
    pub since_ms: i64,
    /// The last insert day of the state served, `YYYY-MM-DD`.
    pub good_as_of: String,
}
