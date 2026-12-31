//! `bigbrotr.stats.selective_absence/1`: the events that a relay was expected to hold and does not, per month,
//! relay and kind, and the (author, kind) cells that stand out (`selective_absence`, `selective_absence_author`,
//! docs/spec/statistics.md#selective-absence). The measurement cannot show why: the document lists the other
//! explanations of its section beside the numbers.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{SelectiveAbsenceMeaning, share};
use crate::doc::page::costed;
use crate::doc::{
    AnswerRange, Citation, Complete, KeptMonth, Missing, MissingWord, RuleError, StatsPage,
};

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
    pub authors: Option<Vec<AuthorCell>>,
    pub explanations: Explanations,
    // docs/spec/statistics.md#rules, rule 7.
    /// The months of the filter that are not recorded: provenance was off on an insert day that wrote an event of the
    /// month, so no number of it is in the answer; `[]` when none.
    pub not_recorded: Vec<String>,
    /// The oldest month first, then by relay and kind. Null with its word in `missing` when none is known.
    pub items: Option<Vec<SelectiveAbsence>>,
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

/// The expected events of one month, relay and kind: `refused_or_never` and `removed` are apart and within `expected`,
/// `removed` is within `audited`, and `audited` within `expected`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SelectiveAbsence {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    /// Canonical.
    pub relay: String,
    pub kind: u16,
    /// The events that the relay was expected to hold (conditions 1 to 5 of the section).
    pub expected: u64,
    /// Expected, and the relay has no sighting of it inside the window of condition 4. Null where `missing_share` is not
    /// known: when all that was expected is what the relay had given, a count of 0 says nothing.
    pub refused_or_never: Option<u64>,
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
    /// `params.relay_share`, and null when that share is not known.
    pub authors_standing_out: Option<u64>,
    /// The limit of condition 5 that the relay's current NIP-11 document states, read at request time; null when it
    /// states none, or with `not_measured` in `missing` when the census does not run.
    pub stated_limit: Option<StatedLimit>,
    /// The word of each field that is null because it is not known.
    pub missing: Missing,
}

impl SelectiveAbsenceDoc {
    /// The relay of each item, and of each author cell.
    pub(in crate::doc) fn relays_mut(&mut self) -> impl Iterator<Item = &mut String> {
        let items = self.items.iter_mut().flatten().map(|item| &mut item.relay);
        let cells = self.authors.iter_mut().flatten();
        items.chain(cells.map(|cell| &mut cell.relay))
    }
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

/// The words of the numbers of an item that no audit gave.
pub fn not_audited(
    removed: Option<u64>,
    refused_or_never: Option<u64>,
) -> impl Iterator<Item = (&'static str, MissingWord)> {
    let of_removed = removed.is_none().then_some("removed");
    let of_all = ["missing_share", "refused_or_never", "authors_standing_out"];
    let of_all = of_all
        .into_iter()
        .filter(move |_| refused_or_never.is_none());
    let fields = of_removed.into_iter().chain(of_all);
    fields.map(|field| (field, MissingWord::NotAudited))
}

/// An (author, kind) cell of one month and relay, whose counts fit together as those of an item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorCell {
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

/// The three NIP-11 `limitation` keys of condition 5 as the relay's document states them, at least one of them a limit. `false`
/// or `0`: the document does not state that limit. The items of such a relay are reported apart, under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatedLimit {
    /// The relay states that it asks for a payment.
    pub payment_required: bool,
    /// The relay states that it takes events only on some condition.
    pub restricted_writes: bool,
    /// The least proof of work of an event, in bits, as the relay states it.
    #[schemars(title = "Least proof of work")]
    pub min_pow_difficulty: u64,
}

impl StatedLimit {
    /// None for a document that states no limit.
    pub fn of(
        payment_required: bool,
        restricted_writes: bool,
        min_pow_difficulty: u64,
    ) -> Option<StatedLimit> {
        let states_one = payment_required || restricted_writes || min_pow_difficulty > 0;
        states_one.then_some(StatedLimit {
            payment_required,
            restricted_writes,
            min_pow_difficulty,
        })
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
    type Error = RuleError;

    fn try_from(list: Vec<Explanation>) -> Result<Explanations, RuleError> {
        if list == Explanation::ALL {
            Ok(Explanations)
        } else {
            Err(RuleError(
                "explanations: every other explanation of the section, in its order",
            ))
        }
    }
}
