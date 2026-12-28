//! Why this installation has no value where a reader looks for one (docs/spec/web.md#states). The word goes into the
//! `missing` of a document; the reason is for a person, on every surface the same. Unknown is not zero.

use bigbrotr_core::doc::{CollectionOf, CollectionRole, CollectionScope, MissingWord};
use bigbrotr_core::{Kind, Level};

use crate::Query;

/// What would have given the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The rounds of the census: health, checks, latency, reach.
    Census,
    /// The events of collect, and what the statistics jobs make of them.
    Record,
}

/// Why, as a clause after the label of the word, and the command that changes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reason {
    pub text: String,
    pub fix: Option<&'static str>,
}

/// When a number of the daily job is there: it runs half an hour after midnight UTC.
pub const FIRST_COUNT: &str =
    "counted once a day, after midnight UTC: the numbers of a day are there at 00:30 UTC";

/// The command that starts the census again.
pub const START_CENSUS: &str = "docker compose up -d --no-recreate census";

/// Why `part` has the `word` in an installation with `here`, the `collection` of its `bigbrotr.meta/1`.
pub fn reason(word: MissingWord, part: Part, here: &CollectionScope) -> Reason {
    let runs = |role| here.roles.contains(&role);
    let (text, fix) = match (word, part) {
        (MissingWord::NotCollected, _) if !runs(CollectionRole::Collect) => (
            if runs(CollectionRole::Census) {
                "this installation runs only the census".to_owned()
            } else {
                "this installation holds imported data only".to_owned()
            },
            None,
        ),
        (MissingWord::NotCollected, _) => (
            match (here.scope, here.relays) {
                (CollectionOf::List, Some(1)) => {
                    "outside the 1 relay and the kinds that this installation collects".to_owned()
                }
                (CollectionOf::List, Some(n)) => {
                    format!("outside the {n} relays and the kinds that this installation collects")
                }
                _ => "a kind that the configuration skips, or a relay that collect does not read"
                    .to_owned(),
            },
            None,
        ),
        (MissingWord::NotMeasured, Part::Census) if !runs(CollectionRole::Census) => {
            ("the census does not run".to_owned(), Some(START_CENSUS))
        }
        (MissingWord::NotMeasured, Part::Census) => {
            ("the census has not come to it yet".to_owned(), None)
        }
        (MissingWord::NotMeasured, Part::Record) if !runs(CollectionRole::Collect) => (
            "an import does not say whether it brought every event that this needs".to_owned(),
            None,
        ),
        (MissingWord::NotMeasured, Part::Record) => (
            "a kind that it needs is stored without its tags, at the level meta".to_owned(),
            None,
        ),
        (MissingWord::NotYet, _) => (FIRST_COUNT.to_owned(), None),
        (MissingWord::NotRecorded, _) => ("provenance was off for this period".to_owned(), None),
        (MissingWord::NotAudited, _) => ("no audit that ended ok covers it".to_owned(), None),
        (MissingWord::NotTested, _) => (
            "the write probe is off ([census] write_probe), or it has not come to the relay yet"
                .to_owned(),
            None,
        ),
        (MissingWord::NotKeptPerInsertDay, _) => (
            "only its last state is kept: ask without as_of".to_owned(),
            None,
        ),
        (MissingWord::OverBudget, _) => {
            ("it does not fit the budget of one request".to_owned(), None)
        }
        (MissingWord::NotRead, _) => (
            "ClickHouse is down or slow, or it refused the read".to_owned(),
            None,
        ),
        (MissingWord::NoLogin, _) => (
            "no password file of a ClickHouse user is here".to_owned(),
            None,
        ),
        (MissingWord::RestrictedKind, _) => (
            "events of these kinds (private messages and the data of applications) are shown only with a token"
                .to_owned(),
            None,
        ),
        (MissingWord::NotScanned, _) => (
            "the relays of the event are read by its id".to_owned(),
            None,
        ),
    };
    Reason { text, fix }
}

impl Query {
    /// Whether collect stores no event of `kinds`, none for all of them, so that an empty answer says nothing about the
    /// network: every one of them is at `skip`, or collect does not run here.
    pub(crate) fn never_collects(&self, kinds: &[u16]) -> bool {
        !self.collect.runs || self.skips(kinds)
    }

    /// Whether no event of `kinds` is stored, one of an import neither: each of them is at `skip`. No kind: of all.
    pub(crate) fn skips(&self, kinds: &[u16]) -> bool {
        let is_skipped = |k: &u16| self.kinds.level(Kind(*k)) == Level::Skip;
        !kinds.is_empty() && kinds.iter().all(is_skipped)
    }
}
