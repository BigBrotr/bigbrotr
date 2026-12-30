//! The alias test (docs/spec/census.md#alias-test): whether an address is a copy of another relay of its endpoint, or
//! of the `wss` relay of its host. Here the decision over measured answers; `plan` says which test of a host is due,
//! `run` makes the tests and writes their verdicts, `dial` asks the relays, `catch_all` holds the made-up path.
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

use crate::part::{Unit, Use};
use crate::validate::Outcome;

pub(crate) use run::Tested;
pub use run::{PASS_MS, Tester};

/// The events that a `REQ` of a comparison asks for, and the ids that its answer keeps.
pub const LIMIT: u32 = 50;
/// The `until` of a comparison is this far before it, so new events stay out of the window.
pub const UNTIL_S: i64 = 300;
/// Each side must give this many events for their overlap to say something.
pub const EVENTS: usize = 10;

/// What one URL answered to the `REQ` of a comparison.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    /// The access answer: `""`, `"auth"`, or the word of the `CLOSED` prefix.
    pub access: String,
    pub ids: BTreeSet<[u8; 32]>,
    /// The same `REQ`, sent again on the same connection, gave other events (`Side::twice`).
    pub shuffles: bool,
}

/// What a path that cannot exist answered (docs/spec/census.md#alias-test, the made-up path).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Path {
    /// The host refuses it, so it routes by path there.
    ByPath,
    NoResult,
    CatchAll(Answer),
}

/// What the `GET` of the NIP-11 document of a URL gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Document {
    /// A document, by its `doc_norm`.
    Of([u8; 32]),
    /// An answer of the host with none.
    None,
    /// No answer, or that of a fault: it says nothing of the URL.
    Unknown,
}

/// Why a test ends without a verdict: it runs again, and the attempt of a candidate does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// A `refused` answer, or a pause of the host, which runs to this time.
    Later(SystemTime),
    /// The budget let no connection go.
    Late,
}

/// A URL that a comparison asks, and its id when it is a relay of the registry.
#[derive(Clone, Copy, Debug)]
pub struct Side<'a> {
    pub url: &'a RelayUrl,
    pub relay: Option<RelayId>,
    /// The `REQ` goes out a second time on its connection, to see whether the relay agrees with itself.
    pub twice: bool,
}

/// What the tests ask of the relays: the census dials (`checks::Net`), and a test of the rules gives recorded answers.
pub trait Asks: Sync {
    /// Whether the URLs of `network` are dialled (`Guard::dials`): the candidates of another one wait.
    fn dials(&self, network: Network) -> bool;

    /// Steps 1 to 3 of the validation of `url` (`validate::attempt`).
    fn attempt(&self, url: &RelayUrl, at_ms: i64) -> impl Future<Output = Outcome> + Send;

    /// Whether a test on the host of the relay `url` may start: it leaves the live sockets there their part of the hour. A
    /// test that started ends.
    fn room(&self, url: &RelayUrl) -> impl Future<Output = Result<(), Held>> + Send;

    /// The `REQ` of a comparison with `until` to the made-up path `url`.
    fn random(&self, url: &RelayUrl, until: i64)
    -> impl Future<Output = Result<Path, Held>> + Send;

    fn document(&self, url: &RelayUrl) -> impl Future<Output = Result<Document, Held>> + Send;

    /// The `REQ` of a comparison with `until` to `side`; `None`: no valid NIP-01 answer.
    fn answer(
        &self,
        side: Side<'_>,
        until: i64,
    ) -> impl Future<Output = Result<Option<Answer>, Held>> + Send;

    /// As `answer`, of both `sides`, of one host, at the same moment. `None`: a side gave no valid answer, so there is
    /// nothing to compare.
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

/// The overlap of two answers, as the ids of both and the ids of either.
pub(crate) fn shared(one: &BTreeSet<[u8; 32]>, other: &BTreeSet<[u8; 32]>) -> [usize; 2] {
    [one.intersection(other).count(), one.union(other).count()]
}

/// Whether two answers give the same events: an overlap of 0.9 or more, between two URLs and between two answers of one.
pub(crate) fn alike([both, all]: [usize; 2]) -> bool {
    both * 10 >= all * 9
}

/// One comparison of two answers, the tested URL first.
#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    pub verdict: Verdict,
    /// `Document` for an alias by the access and the document, else `Content`.
    pub step: Step,
    pub events: [u16; 2],
    /// The Jaccard overlap of the two sets of ids; 0 for two empty ones.
    pub overlap: f32,
    pub access: [String; 2],
    /// It does not say alias, and another look can: the two sides gave other answers. A relay that shuffles too can give
    /// both the same at one moment.
    pub again: bool,
    /// A document that decides did not come: it says nothing.
    pub open: bool,
}

/// Whether the events of the two answers prove nothing, so that the access and the document decide
/// (docs/spec/census.md#document-rule): the same few on both sides, or others of a reference that does not agree with
/// itself.
pub fn by_document(url: &Answer, reference: &Answer) -> bool {
    url.access == reference.access
        && match few(url, reference) {
            true => url.ids == reference.ids,
            false => reference.shuffles && !alike(shared(&url.ids, &reference.ids)),
        }
}

fn few(url: &Answer, reference: &Answer) -> bool {
    url.ids.len().min(reference.ids.len()) < EVENTS
}

/// Compares the answers of a URL and of its reference (docs/spec/census.md#alias-test, the comparison). `same_document`:
/// what the documents say, asked only where they decide (`by_document`); `None`: one of them did not come.
pub fn compare(url: &Answer, reference: &Answer, same_document: Option<bool>) -> Comparison {
    let [both, all] = shared(&url.ids, &reference.ids);
    let by_document = by_document(url, reference);
    let (step, verdict) = if url.access != reference.access {
        (Step::Content, Verdict::Separate)
    } else if by_document {
        match same_document {
            Some(true) => (Step::Document, Verdict::Alias),
            _ => (Step::Content, Verdict::Inconclusive),
        }
    } else if few(url, reference) {
        (Step::Content, Verdict::Inconclusive)
    } else if alike([both, all]) {
        (Step::Content, Verdict::Alias)
    } else if both * 2 < all {
        (Step::Content, Verdict::Separate)
    } else {
        (Step::Content, Verdict::Inconclusive)
    };
    let n = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    Comparison {
        verdict,
        step,
        events: [n(url.ids.len()), n(reference.ids.len())],
        overlap: match n(all) {
            0 => 0.0,
            all => f32::from(n(both)) / f32::from(all),
        },
        access: [url.access.clone(), reference.access.clone()],
        again: verdict != Verdict::Alias && !(by_document && few(url, reference)),
        open: by_document && same_document.is_none(),
    }
}

/// The words that bots build paths of: the 52 that are a path word on 373 or more endpoints of the test corpus
/// (docs/spec/census.md#relay-identity). A hint, not a rule: a URL of them is tested last in a pass.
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

/// The place of `url` in the order of a pass on its host: the root of an endpoint first, as it gives the name when a
/// made-up path reaches it; the URLs of bot words last, as nobody waits for them.
pub(crate) fn turn_of(url: &str) -> u8 {
    let root = url
        .split_once("://")
        .is_some_and(|(_, rest)| !rest.contains('/'));
    match (root, bot(url)) {
        (true, _) => 0,
        (false, false) => 1,
        (false, true) => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a URL is of bot words when its last segment is one to three words of the list joined by `-`, at any
    // depth; the root comes first in a pass, those URLs last. Source of truth: the example words and
    // the row "last path segment is 1-3 words" of docs/spec/census.md#relay-identity; the cases written out here.
    #[test]
    fn bot_words() {
        for url in [
            "wss://h.example/yankee-ivory-whiskey",
            "wss://h.example/v1/xenon",
            "ws://h.example:7777/alpha-alpha",
        ] {
            assert_eq!(turn_of(url), 2, "{url}");
        }
        for url in [
            "wss://h.example/inbox",
            "wss://h.example/xenon/inbox",
            "wss://h.example/alpha-bravo-charlie-delta",
            "wss://h.example/alpha-",
            "wss://h.example/Alpha",
        ] {
            assert_eq!(turn_of(url), 1, "{url}");
        }
        assert_eq!(turn_of("wss://alpha.example"), 0);
        assert_eq!(turn_of("wss://h.example:7777"), 0);
    }
}
