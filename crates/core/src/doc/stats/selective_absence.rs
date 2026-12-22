//! `bigbrotr.stats.selective_absence/1`: the events that a relay was expected to hold and does not, per month,
//! relay and kind, and the (author, kind) cells that stand out (`selective_absence`, `selective_absence_author`,
//! docs/spec/statistics.md#selective-absence). The measurement cannot show why: the document lists the other
//! explanations of its section beside the numbers.

use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AnalyticsError, Items, MonthRow, NotRecorded, PageItem, same_share, share, sum};
use crate::doc::{Citation, Complete, KeptMonth, Missing, MissingWord, StatsPage};

format_word!(SelectiveAbsenceFormat, "bigbrotr.stats.selective_absence/1");

sentence!(
    SelectiveAbsenceMeaning,
    "\"Author-selective absence\": events that relay R was expected to hold and does not, counted per (relay, kind) and per (relay, author, kind), so that an author whose events are missing on R while R keeps the events of others stands out."
);

/// A page of the expected events missing on each relay per month and kind, the (author, kind) cells of those items
/// that pass the read thresholds, and the other explanations of a missing event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SelectiveAbsenceDoc {
    pub format: SelectiveAbsenceFormat,
    pub meaning: SelectiveAbsenceMeaning,
    pub params: SelectiveAbsenceParams,
    /// The cells of the items of this page with at least 20 expected events on at least 5 distinct `created_at`
    /// days whose missing share is at least `params.author_share` while the share of their item is below
    /// `params.relay_share`.
    pub authors: Items<AuthorCell>,
    pub explanations: Explanations,
    pub items: Items<SelectiveAbsenceItem>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    /// The months that a removal of their source kept as they were (docs/spec/statistics.md#month-kept); `[]` when
    /// none.
    pub kept: Vec<KeptMonth>,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The read parameters of `selective-absence` (docs/spec/api.md#res-stats).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SelectiveAbsenceParams {
    /// The least missing share of an (author, kind) cell; start value 0.9.
    pub author_share: f64,
    /// The share of the (relay, kind) item that a cell's item stays below; start value 0.1.
    pub relay_share: f64,
}

impl SelectiveAbsenceParams {
    /// The denominator slot of `cite` (docs/spec/api.md#cut): `author_share 0.9 · relay_share 0.1`. Each share is
    /// written as `params` prints it (`1.0`, `1e-7`), never in the form of Rust (`1`, `0.0000001`).
    pub fn slot(&self) -> String {
        format!(
            "author_share {} · relay_share {}",
            serde_json::Value::from(self.author_share),
            serde_json::Value::from(self.relay_share)
        )
    }
}

/// One item: the expected events of a month, relay and kind, or a month that is not recorded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SelectiveAbsenceItem {
    Counted(SelectiveAbsence),
    NotRecorded(NotRecorded<SelectiveAbsence>),
}

/// The expected events of one month, relay and kind, as given; `SelectiveAbsence::try_from` checks them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SelectiveAbsenceFields {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// Canonical.
    pub relay: String,
    pub kind: u16,
    /// The events that the relay was expected to hold (conditions 1 to 5 of the section).
    pub expected: u64,
    /// Expected, and the relay has no sighting of it inside the window of condition 4.
    pub refused_or_never: u64,
    /// Expected, served before, and an audit of the relay later wrote a loss of cause `unexplained` with no `back`.
    pub removed: u64,
    /// The expected events inside an `ok` audit of the relay: the denominator of `removed`.
    pub audited: u64,
    /// `(refused_or_never + removed) / expected`, the share that `params.relay_share` bounds; null when `expected`
    /// is 0.
    pub missing_share: Option<f64>,
    /// The limit of condition 5 that the relay's current NIP-11 document states, read at request time; null when it
    /// states none, or with `not_measured` in `missing` when the census does not run.
    pub stated_limit: Option<StatedLimit>,
    /// `{"stated_limit": "not_measured"}` when the census does not run; else empty.
    pub missing: Missing,
}

/// The expected events of one month, relay and kind whose counts fit together: `refused_or_never` and `removed` are
/// apart and within `expected`, `removed` is within `audited`, `audited` within `expected`, and `missing_share` is
/// the one its counts give.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "SelectiveAbsenceFields", into = "SelectiveAbsenceFields")]
pub struct SelectiveAbsence(SelectiveAbsenceFields);

impl Deref for SelectiveAbsence {
    type Target = SelectiveAbsenceFields;

    fn deref(&self) -> &SelectiveAbsenceFields {
        &self.0
    }
}

impl From<SelectiveAbsence> for SelectiveAbsenceFields {
    fn from(s: SelectiveAbsence) -> SelectiveAbsenceFields {
        s.0
    }
}

impl TryFrom<SelectiveAbsenceFields> for SelectiveAbsence {
    type Error = AnalyticsError;

    fn try_from(f: SelectiveAbsenceFields) -> Result<SelectiveAbsence, AnalyticsError> {
        let rule = counts_fit(
            f.expected,
            f.refused_or_never,
            f.removed,
            f.audited,
            f.missing_share,
        )
        .err()
        .or_else(|| {
            let not_measured = [("stated_limit".to_owned(), MissingWord::NotMeasured)];
            let fits =
                f.missing.0.is_empty() || (f.missing.0 == not_measured && f.stated_limit.is_none());
            (!fits).then_some(
                "missing is empty, or names a null stated_limit not measured, and nothing else",
            )
        });
        match rule {
            Some(rule) => Err(AnalyticsError {
                row: format!("{} {} kind {}", f.month, f.relay, f.kind),
                rule,
            }),
            None => Ok(SelectiveAbsence(f)),
        }
    }
}

impl PageItem for SelectiveAbsenceItem {
    type Key = (String, u16);

    fn key(&self) -> (&str, Option<(String, u16)>) {
        match self {
            SelectiveAbsenceItem::Counted(r) => (&r.month, Some((r.relay.clone(), r.kind))),
            SelectiveAbsenceItem::NotRecorded(m) => (&m.month, None),
        }
    }
}

impl MonthRow for SelectiveAbsence {
    const NAME: &'static str = "SelectiveAbsence";
    const COLUMNS: &'static [&'static str] = &[
        "relay",
        "kind",
        "expected",
        "refused_or_never",
        "removed",
        "audited",
        "missing_share",
        "stated_limit",
    ];
}

/// The counts of an item or a cell fit together; else the rule they break.
fn counts_fit(
    expected: u64,
    refused_or_never: u64,
    removed: u64,
    audited: u64,
    missing_share: Option<f64>,
) -> Result<(), &'static str> {
    let missing = sum(&[refused_or_never, removed]);
    if missing.is_none_or(|m| m > expected) {
        return Err("refused_or_never + removed is at most expected");
    }
    if removed > audited || audited > expected {
        return Err("removed is at most audited, and audited at most expected");
    }
    if !same_share(missing_share, missing.and_then(|m| share(m, expected))) {
        return Err(
            "missing_share is (refused_or_never + removed) / expected, null when expected is 0",
        );
    }
    Ok(())
}

/// An (author, kind) cell of one month and relay, as given; `AuthorCell::try_from` checks it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorCellFields {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// Canonical.
    pub relay: String,
    /// Hex, lower case.
    pub author: String,
    pub kind: u16,
    pub expected: u64,
    /// The distinct `created_at` days of the expected events: twenty events on one day are one failure of one
    /// client.
    pub days: u64,
    pub refused_or_never: u64,
    pub removed: u64,
    pub audited: u64,
    /// `(refused_or_never + removed) / expected`.
    pub missing_share: f64,
}

impl PageItem for AuthorCell {
    type Key = (String, String, u16);

    fn key(&self) -> (&str, Option<(String, String, u16)>) {
        (
            &self.month,
            Some((self.relay.clone(), self.author.clone(), self.kind)),
        )
    }
}

/// An (author, kind) cell whose counts fit together as those of an item, with at least one expected event on at
/// least one day and no more days than events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "AuthorCellFields", into = "AuthorCellFields")]
pub struct AuthorCell(AuthorCellFields);

impl Deref for AuthorCell {
    type Target = AuthorCellFields;

    fn deref(&self) -> &AuthorCellFields {
        &self.0
    }
}

impl From<AuthorCell> for AuthorCellFields {
    fn from(c: AuthorCell) -> AuthorCellFields {
        c.0
    }
}

impl TryFrom<AuthorCellFields> for AuthorCell {
    type Error = AnalyticsError;

    fn try_from(f: AuthorCellFields) -> Result<AuthorCell, AnalyticsError> {
        let rule = if f.days == 0 || f.days > f.expected {
            Err("days is at least 1 and at most expected")
        } else {
            counts_fit(
                f.expected,
                f.refused_or_never,
                f.removed,
                f.audited,
                Some(f.missing_share),
            )
        };
        match rule {
            Err(rule) => Err(AnalyticsError {
                row: format!("{} {} {} kind {}", f.month, f.relay, f.author, f.kind),
                rule,
            }),
            Ok(()) => Ok(AuthorCell(f)),
        }
    }
}

/// The three NIP-11 `limitation` keys of condition 5 as the relay's document states them, as given;
/// `StatedLimit::try_from` checks that one is a limit. `false` or `0`: the document does not state that limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatedLimitFields {
    pub payment_required: bool,
    pub restricted_writes: bool,
    pub min_pow_difficulty: u64,
}

/// A limit that the relay states: `payment_required`, `restricted_writes`, or a `min_pow_difficulty` above 0. The
/// items of such a relay are reported apart, under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "StatedLimitFields", into = "StatedLimitFields")]
pub struct StatedLimit(StatedLimitFields);

impl Deref for StatedLimit {
    type Target = StatedLimitFields;

    fn deref(&self) -> &StatedLimitFields {
        &self.0
    }
}

impl From<StatedLimit> for StatedLimitFields {
    fn from(l: StatedLimit) -> StatedLimitFields {
        l.0
    }
}

impl TryFrom<StatedLimitFields> for StatedLimit {
    type Error = AnalyticsError;

    fn try_from(f: StatedLimitFields) -> Result<StatedLimit, AnalyticsError> {
        if f.payment_required || f.restricted_writes || f.min_pow_difficulty > 0 {
            Ok(StatedLimit(f))
        } else {
            Err(AnalyticsError {
                row: "stated_limit".to_owned(),
                rule: "a relay that states none of the three limits has stated_limit null",
            })
        }
    }
}

/// One of the other explanations of an expected event missing on a relay (docs/spec/statistics.md#selective-absence).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Explanation {
    #[serde(rename = "the author's client may not have sent the events to R")]
    NotSent,
    #[serde(
        rename = "R may admit writes per author (payment, allow lists, proof of work, NIP-70 protected events, size, rate or clock limits)"
    )]
    AdmitsPerAuthor,
    #[serde(rename = "a removal can have a cause that no event records")]
    UnrecordedCause,
}

impl Explanation {
    /// The explanations in the order of their section.
    pub const ALL: [Explanation; 3] = [
        Explanation::NotSent,
        Explanation::AdmitsPerAuthor,
        Explanation::UnrecordedCause,
    ];
}

/// `explanations`: every other explanation, in the order of the section; no other list reads as it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Vec<Explanation>", into = "Vec<Explanation>")]
pub struct Explanations;

impl From<Explanations> for Vec<Explanation> {
    fn from(_: Explanations) -> Vec<Explanation> {
        Explanation::ALL.to_vec()
    }
}

impl TryFrom<Vec<Explanation>> for Explanations {
    type Error = AnalyticsError;

    fn try_from(list: Vec<Explanation>) -> Result<Explanations, AnalyticsError> {
        if list == Explanation::ALL {
            Ok(Explanations)
        } else {
            Err(AnalyticsError {
                row: "explanations".to_owned(),
                rule: "every other explanation of the section, in its order",
            })
        }
    }
}
