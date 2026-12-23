//! The alias test (docs/spec/census.md#alias-test): whether an address is a copy of another relay of its endpoint, or
//! of the `wss` relay of its host. Here the decision over measured answers; `plan` says which test of a host is due,
//! `run` makes the tests and writes their verdicts, `dial` asks the relays, `catch_all` holds step 1.
//!
//! Hostile relays: a relay can only make an address of its own host an alias, so a forged answer costs nobody else a
//! relay. An answer keeps at most `LIMIT` ids whatever comes, and no relay text enters a row or a log: an access answer
//! is `""`, `"auth"` or the word of a `CLOSED` prefix of `core::refusal::Closed`.

mod dial;
pub mod plan;
mod run;

use std::collections::{BTreeSet, HashSet};
use std::time::SystemTime;

use bigbrotr_core::RelayId;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_store::alias::{Step, Verdict};
use bigbrotr_store::pg::rows::endpoint::{Random, Step1};

use crate::part::{Unit, Use};
use crate::validate::Outcome;

pub(crate) use run::{Entry, First};
pub use run::{PASS_MS, Tester};

/// The events that a `REQ` of step 3 asks for, and the ids that its answer keeps.
pub const LIMIT: u32 = 50;
/// The `until` of step 3 is this far before the test, so new events stay out of the window.
pub const UNTIL_S: i64 = 300;
/// Each side must give this many events for their overlap to say something.
pub const EVENTS: usize = 10;

/// What one URL answered to the `REQ` of a comparison.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    /// The access answer: `""`, `"auth"`, or the word of the `CLOSED` prefix.
    pub access: String,
    pub ids: BTreeSet<[u8; 32]>,
}

/// Why a test ends without a verdict: it runs again, and the attempt of a candidate does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// A `refused` answer, or a pause of the host, which runs to this time.
    Later(SystemTime),
    /// The budget let no connection go.
    Late,
}

/// One side of a comparison: its URL, and its id when it is a relay of the registry.
#[derive(Clone, Copy, Debug)]
pub struct Side<'a> {
    pub url: &'a RelayUrl,
    pub relay: Option<RelayId>,
}

/// What the tests ask of the relays: the census dials (`checks::Net`), and a test of the rules gives recorded answers.
pub trait Asks: Sync {
    /// Whether the URLs of `network` are dialled (`Guard::dials`): the candidates of another one wait.
    fn dials(&self, network: Network) -> bool;

    /// Steps 1 to 3 of the validation of `url` (`validate::attempt`).
    fn attempt(&self, url: &RelayUrl, at_ms: i64) -> impl Future<Output = Outcome> + Send;

    /// Whether a test against the reference `url` may start: it leaves the live sockets of the host their part of the
    /// hour, as a host with many candidates asks its one reference again and again. A test that started ends.
    fn room(&self, url: &RelayUrl) -> impl Future<Output = Result<(), Held>> + Send;

    /// Step 1 on the random path `url`, with its NIP-11 GET after a valid answer.
    fn random(&self, url: &RelayUrl) -> impl Future<Output = Result<Step1, Held>> + Send;

    /// The `doc_norm` of the NIP-11 document of `url`; `None` with no document.
    fn document(
        &self,
        url: &RelayUrl,
    ) -> impl Future<Output = Result<Option<[u8; 32]>, Held>> + Send;

    /// One comparison: the `REQ` of step 3 with `until` to both `sides`, of one host, at the same moment. `None`: a side
    /// gave no valid NIP-01 answer, so there is nothing to compare.
    fn content(
        &self,
        sides: [Side<'_>; 2],
        until: i64,
    ) -> impl Future<Output = Result<Option<[Answer; 2]>, Held>> + Send;

    /// Opens a unit of the rest of `host` for `what`, to hold as long as its connections; `None`: there is no room now.
    fn unit(&self, _host: &str, _what: Use) -> Option<Unit> {
        Some(Unit::default())
    }

    /// The hosts whose part of the hour has no room for a unit.
    fn full(&self) -> Vec<String> {
        Vec::new()
    }

    /// The ids of the hosts of which a NIP-11 document changed since the last call.
    fn changed(&self) -> HashSet<u32>;
}

/// What the document rule reads beside the two answers of a comparison (docs/spec/census.md#document-rule).
#[derive(Clone, Copy, Debug)]
pub struct Rule<'a> {
    /// The answers of the random path of step 1; `None` when the tested URL is that path itself.
    pub random: Option<&'a Random>,
    /// The `doc_norm` of the tested URL, then of the reference.
    pub doc_norms: [Option<[u8; 32]>; 2],
}

impl Rule<'_> {
    /// Whether `url` gives an anonymous reader nothing that a path that cannot exist does not give. `reference` has the
    /// same access answer.
    fn says_alias(&self, url: &Answer, reference: &Answer) -> bool {
        let [doc, of_reference] = self.doc_norms;
        url.ids == reference.ids
            && doc.is_some()
            && doc == of_reference
            && self.random.is_none_or(|r| {
                r.access == url.access && r.event != url.ids.is_empty() && r.doc_norm == doc
            })
    }
}

/// One comparison of two answers, the tested URL first.
#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    pub verdict: Verdict,
    /// `Document` for a verdict by the document rule, else `Content`.
    pub step: Step,
    pub events: [u16; 2],
    /// The Jaccard overlap of the two sets of ids; 0 for two empty ones.
    pub overlap: f32,
    pub access: [String; 2],
}

/// Compares the answers of a URL and of its reference: other access answers are separate; with fewer than `EVENTS`
/// events on a side it is an alias by the document rule, in a test that has one, else inconclusive; else an overlap of
/// 0.9 or more is an alias, one below 0.5 separate, and one between them inconclusive.
pub fn compare(url: &Answer, reference: &Answer, rule: Option<&Rule<'_>>) -> Comparison {
    let both = url.ids.intersection(&reference.ids).count();
    let all = url.ids.union(&reference.ids).count();
    let few = url.ids.len().min(reference.ids.len()) < EVENTS;
    let by_document = url.access == reference.access
        && few
        && rule.is_some_and(|rule| rule.says_alias(url, reference));
    let verdict = if by_document {
        Verdict::Alias
    } else if url.access != reference.access {
        Verdict::Separate
    } else if few {
        Verdict::Inconclusive
    } else if both * 10 >= all * 9 {
        Verdict::Alias
    } else if both * 2 < all {
        Verdict::Separate
    } else {
        Verdict::Inconclusive
    };
    let n = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    Comparison {
        verdict,
        step: if by_document {
            Step::Document
        } else {
            Step::Content
        },
        events: [n(url.ids.len()), n(reference.ids.len())],
        overlap: match n(all) {
            0 => 0.0,
            all => f32::from(n(both)) / f32::from(all),
        },
        access: [url.access.clone(), reference.access.clone()],
    }
}

impl Comparison {
    /// Whether the test asks the same two `REQ`s once more: it does not say alias, and it had something to compare.
    fn again(&self) -> bool {
        let least = usize::from(self.events[0].min(self.events[1]));
        self.verdict != Verdict::Alias && (self.access[0] != self.access[1] || least >= EVENTS)
    }
}

/// Step 3 as a whole.
#[derive(Clone, Debug, PartialEq)]
pub struct Measured {
    /// Alias when a comparison says alias, separate when both say separate, else inconclusive.
    pub verdict: Verdict,
    /// The last comparison; `None`: a side gave no answer to the first one.
    pub comparison: Option<Comparison>,
}

/// Step 3 of a test at `at_ms`: one comparison of `sides`, and a second one when the first asks for it. One comparison
/// decides only an alias, as a relay does not always give one answer twice. `rule` is of a path test alone: a pair test
/// has no random path.
pub async fn measure(
    asks: &impl Asks,
    sides: [Side<'_>; 2],
    rule: Option<&Rule<'_>>,
    at_ms: i64,
) -> Result<Measured, Held> {
    let until = at_ms.div_euclid(1_000) - UNTIL_S;
    let Some([url, reference]) = asks.content(sides, until).await? else {
        return Ok(Measured {
            verdict: Verdict::Inconclusive,
            comparison: None,
        });
    };
    let first = compare(&url, &reference, rule);
    if !first.again() {
        return Ok(Measured {
            verdict: first.verdict,
            comparison: Some(first),
        });
    }
    Ok(match asks.content(sides, until).await? {
        Some([url, reference]) => {
            let second = compare(&url, &reference, rule);
            Measured {
                verdict: match (first.verdict, second.verdict) {
                    (_, Verdict::Alias) => Verdict::Alias,
                    (Verdict::Separate, Verdict::Separate) => Verdict::Separate,
                    _ => Verdict::Inconclusive,
                },
                comparison: Some(second),
            }
        }
        None => Measured {
            verdict: Verdict::Inconclusive,
            comparison: Some(first),
        },
    })
}

/// The words that bots build paths of: the 52 that are a path word on 373 or more endpoints of the test corpus
/// (docs/spec/census.md#relay-identity). A hint, not a rule: a URL of them is tested first in a pass.
const BOT_WORDS: [&str; 52] = [
    "alpha", "anchor", "beacon", "bravo", "charlie", "cipher", "delta", "dynamo", "echo", "ember",
    "flint", "foxtrot", "glyph", "golf", "haven", "hotel", "india", "ivory", "jade", "juliet",
    "karma", "kilo", "lantern", "lima", "marble", "mike", "nexus", "november", "onyx", "oscar",
    "papa", "prism", "quartz", "quebec", "raven", "romeo", "sable", "sierra", "tango", "titan",
    "umbra", "uniform", "vertex", "victor", "warden", "whiskey", "xenon", "xray", "yankee",
    "yonder", "zenith", "zulu",
];

/// Whether the last path segment of `url` is one to three bot words.
fn bot(url: &str) -> bool {
    let Some((_, path)) = url
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'))
    else {
        return false;
    };
    let last = path.rsplit('/').next().unwrap_or(path);
    let words: Vec<&str> = last.split('-').collect();
    words.len() <= 3 && words.iter().all(|w| BOT_WORDS.contains(w))
}

/// The place of `url` in the order of a pass on its host: the root of an endpoint first, so that a path is compared
/// with it and not it with a path; then the URLs of bot words.
pub(crate) fn turn_of(url: &str) -> u8 {
    let root = url
        .split_once("://")
        .is_some_and(|(_, rest)| !rest.contains('/'));
    match (root, bot(url)) {
        (true, _) => 0,
        (false, true) => 1,
        (false, false) => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a URL is of bot words when its last segment is one to three words of the list joined by `-`, at any
    // depth; the root comes first in a pass, then those URLs, then the rest. Source of truth: the example words and
    // the row "last path segment is 1-3 words" of docs/spec/census.md#relay-identity; the cases written out here.
    #[test]
    fn bot_words() {
        for url in [
            "wss://h.example/yankee-ivory-whiskey",
            "wss://h.example/v1/xenon",
            "ws://h.example:7777/alpha-alpha",
        ] {
            assert_eq!(turn_of(url), 1, "{url}");
        }
        for url in [
            "wss://h.example/inbox",
            "wss://h.example/xenon/inbox",
            "wss://h.example/alpha-bravo-charlie-delta",
            "wss://h.example/alpha-",
            "wss://h.example/Alpha",
        ] {
            assert_eq!(turn_of(url), 2, "{url}");
        }
        assert_eq!(turn_of("wss://alpha.example"), 0);
        assert_eq!(turn_of("wss://h.example:7777"), 0);
    }
}
