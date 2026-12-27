//! `bigbrotr.stats.selective_absence/1`: the events that a relay was expected to hold and does not, per month,
//! relay and kind, and the (author, kind) cells that stand out (`selective_absence`, `selective_absence_author`,
//! docs/spec/statistics.md#selective-absence). The measurement cannot show why: the document lists the other
//! explanations of its section beside the numbers.

use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    AnalyticsError, Items, MonthRow, NotRecorded, PageItem, SelectiveAbsenceMeaning, same_share,
    share, sum,
};
use crate::doc::page::costed;
use crate::doc::{AnswerRange, Citation, Complete, KeptMonth, Missing, MissingWord, StatsPage};

format_word!(SelectiveAbsenceFormat, "bigbrotr.stats.selective_absence/1");
costed!(SelectiveAbsenceDoc: page.cost);

/// A page of the expected events missing on each relay per month and kind, the (author, kind) cells of those items
/// that pass the read thresholds, and the other explanations of a missing event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SelectiveAbsenceDoc {
    pub format: SelectiveAbsenceFormat,
    pub meaning: SelectiveAbsenceMeaning,
    pub params: SelectiveAbsenceParams,
    pub range: AnswerRange,
    /// The cells of the items of this page with at least 20 expected events on at least 5 distinct `created_at`
    /// days whose missing share is at least `params.author_share` while the share of their item is below
    /// `params.relay_share`: of each item the 1,000 with the most missing events at most, and `authors_standing_out` of the
    /// item says how many there are. In the order of the items, the most missing events first. Null as `items`.
    pub authors: Option<Items<AuthorCell>>,
    pub explanations: Explanations,
    /// The oldest month first, then by relay and kind. Null with its word in `missing` when none is known.
    pub items: Option<Items<SelectiveAbsenceItem>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    // docs/spec/statistics.md#month-kept.
    /// The months that a removal of their source kept as they were; `[]` when none.
    pub kept: Vec<KeptMonth>,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

// docs/spec/api.md#res-stats.
/// The read parameters of `selective-absence`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SelectiveAbsenceParams {
    /// The least missing share of an (author, kind) cell; start value 0.9.
    pub author_share: f64,
    /// The share of the (relay, kind) item that a cell's item stays below; start value 0.1.
    pub relay_share: f64,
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
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    /// Canonical.
    pub relay: String,
    pub kind: u16,
    /// The events that the relay was expected to hold (conditions 1 to 5 of the section).
    pub expected: u64,
    /// Expected, and the relay has no sighting of it inside the window of condition 4.
    pub refused_or_never: u64,
    /// Expected, served before, and an audit of the relay later wrote a loss of cause `unexplained` with no `back`; null
    /// with `not_audited` in `missing` when `audited` is 0 of some that were expected.
    pub removed: Option<u64>,
    /// The expected events inside an `ok` audit of the relay: the denominator of `removed`.
    pub audited: u64,
    /// `(refused_or_never + removed) / expected`, the share that `params.relay_share` bounds, of what is known to be
    /// missing; null when `expected` is 0, and with `not_audited` in `missing` when `removed` is null and
    /// `refused_or_never` is 0: then nothing says that none is missing.
    pub missing_share: Option<f64>,
    /// The authors whose cell passes the two read thresholds; 0 when the share of the item is not below
    /// `params.relay_share`.
    pub authors_standing_out: u64,
    /// The limit of condition 5 that the relay's current NIP-11 document states, read at request time; null when it
    /// states none, or with `not_measured` in `missing` when the census does not run.
    pub stated_limit: Option<StatedLimit>,
    /// The word of each field that is null because it is not known: `removed`, `missing_share`, `stated_limit`.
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
            let limit = [("stated_limit".to_owned(), MissingWord::NotMeasured)];
            let not_audited = not_audited(f.expected, f.removed, f.missing_share);
            let is_of = |words: &[(String, MissingWord)]| {
                let known = not_audited.iter().map(|(field, word)| (*field, *word));
                let given = words.iter().map(|(field, word)| (field.as_str(), *word));
                known.eq(given)
            };
            let fits = match f.missing.0.strip_suffix(&limit) {
                Some(others) => f.stated_limit.is_none() && is_of(others),
                None => is_of(&f.missing.0),
            };
            (!fits).then_some(
                "missing names removed and missing_share where they are null with no audit, a null stated_limit not \
                 measured, and nothing else",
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

impl SelectiveAbsenceDoc {
    /// The relay of each item that was counted, and of each author cell.
    pub(in crate::doc) fn relays_mut(&mut self) -> impl Iterator<Item = &mut String> {
        let items = self.items.iter_mut().flat_map(Items::iter_mut);
        let items = items.filter_map(|item| match item {
            SelectiveAbsenceItem::Counted(row) => Some(&mut row.0.relay),
            SelectiveAbsenceItem::NotRecorded(_) => None,
        });
        let cells = self.authors.iter_mut().flat_map(Items::iter_mut);
        items.chain(cells.map(|cell| &mut cell.0.relay))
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
        "as_of",
        "relay",
        "kind",
        "expected",
        "refused_or_never",
        "removed",
        "audited",
        "missing_share",
        "authors_standing_out",
        "stated_limit",
    ];
}

/// `removed` as it is known: with no event audited of some that were expected, nothing says that none was removed.
pub fn known_removed(expected: u64, removed: u64, audited: u64) -> Option<u64> {
    (audited > 0 || expected == 0).then_some(removed)
}

/// The share of the expected events that is known to be missing; none where nothing says that none is.
pub fn known_share(expected: u64, refused_or_never: u64, removed: Option<u64>) -> Option<f64> {
    let missing = match removed {
        None if refused_or_never == 0 => return None,
        removed => refused_or_never.checked_add(removed.unwrap_or(0))?,
    };
    share(missing, expected)
}

/// The words of `removed` and `missing_share` of an item, or none.
pub fn not_audited(
    expected: u64,
    removed: Option<u64>,
    missing_share: Option<f64>,
) -> Vec<(&'static str, MissingWord)> {
    let is_null = [
        ("removed", removed.is_none()),
        ("missing_share", expected > 0 && missing_share.is_none()),
    ];
    let is_null = is_null.into_iter().filter(|(_, is_null)| *is_null);
    is_null
        .map(|(field, _)| (field, MissingWord::NotAudited))
        .collect()
}

/// The counts of an item or a cell fit together; else the rule they break.
fn counts_fit(
    expected: u64,
    refused_or_never: u64,
    removed: Option<u64>,
    audited: u64,
    missing_share: Option<f64>,
) -> Result<(), &'static str> {
    let gone = removed.unwrap_or(0);
    if sum(&[refused_or_never, gone]).is_none_or(|m| m > expected) {
        return Err("refused_or_never + removed is at most expected");
    }
    if gone > audited || audited > expected {
        return Err("removed is at most audited, and audited at most expected");
    }
    if removed != known_removed(expected, gone, audited) {
        return Err("removed is null when none of the expected events is audited, and only then");
    }
    if !same_share(
        missing_share,
        known_share(expected, refused_or_never, removed),
    ) {
        return Err(
            "missing_share is (refused_or_never + removed) / expected, null when expected is 0 and when nothing was \
             audited or refused",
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
    /// The events of the cell that the relay was expected to hold.
    pub expected: u64,
    /// The distinct `created_at` days of the expected events: twenty events on one day are one failure of one
    /// client.
    pub days: u64,
    /// The expected events that the relay refused or never had.
    pub refused_or_never: u64,
    /// The expected events that the relay held and dropped; null when none of them was audited: `missing` of the document
    /// then has `authors.removed` with `not_audited`.
    pub removed: Option<u64>,
    /// The events of the cell for which an audit gives an answer.
    pub audited: u64,
    /// `(refused_or_never + removed) / expected`, of what is known to be missing.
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
    /// The relay states that it asks for a payment.
    pub payment_required: bool,
    /// The relay states that it takes events only on some condition.
    pub restricted_writes: bool,
    /// The least proof of work of an event, in bits, as the relay states it.
    #[schemars(title = "Least proof of work")]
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

// docs/spec/statistics.md#selective-absence.
/// One of the other explanations of an expected event missing on a relay. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Explanation {
    #[serde(rename = "the author's client may not have sent the events to the relay")]
    NotSent,
    #[serde(
        rename = "the relay may admit writes per author (payment, allow lists, proof of work, NIP-70 protected events, size, rate or clock limits)"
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
