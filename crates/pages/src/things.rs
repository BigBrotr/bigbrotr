//! The things of Nostr as they stand in a line: a relay, a pubkey, an event, a kind, a tag, each with its link.

use std::collections::BTreeMap;

use bigbrotr_core::kinds::Family;
use bigbrotr_core::nip19::{self, Input, short};
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::url::HIDDEN_PATH;
use bigbrotr_core::{EventId, Kind, PubKey};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::page::{Bit, Line, Sign, care, quiet, sign, text};
use crate::say;
use crate::to::Place;

/// The names that the pubkeys of an answer give themselves (kind 0), by key.
pub type Names = BTreeMap<String, String>;

/// The name of a pubkey, or its npub, as a link to it.
pub(crate) fn pubkey(names: &Names, key: &str) -> Bit {
    let name = names.get(key).filter(|name| !name.trim().is_empty());
    let name = name.cloned().unwrap_or_else(|| npub(key));
    text(name).to(Place::Pubkey(key.to_owned()))
}

/// `npub1el2l…u7y6`
pub(crate) fn npub(key: &str) -> String {
    short(&npub_whole(key))
}

pub(crate) fn npub_whole(key: &str) -> String {
    let encoded = hex32(key).map(|bytes| nip19::encode(&Input::Author(PubKey(bytes))));
    encoded.unwrap_or_else(|| key.to_owned())
}

/// A relay by its address: a name can be the same for many, and a relay can take any.
pub(crate) fn relay(url: &str) -> Bit {
    let address = text(address(url));
    // who may not see the whole address has no page of the relay
    if url.ends_with(HIDDEN_PATH) {
        return address;
    }
    address.to(Place::Relay(url.to_owned()))
}

pub(crate) fn address(url: &str) -> &str {
    url.strip_prefix("wss://").unwrap_or(url)
}

pub(crate) fn event(id: &str) -> Bit {
    text(note(id)).to(Place::Event(id.to_owned()))
}

/// `note12ufj…p34d`
pub(crate) fn note(id: &str) -> String {
    let encoded = hex32(id).map(|bytes| nip19::encode(&Input::Event(EventId(bytes))));
    encoded.map_or_else(|| short(id), |note| short(&note))
}

pub(crate) fn hex32(hex: &str) -> Option<[u8; 32]> {
    match nip19::decode(hex).ok()? {
        Input::Hex(id) => Some(id.0),
        _ => None,
    }
}

/// Unix seconds of a time of this installation.
pub(crate) fn seconds(ms: i64) -> u64 {
    u64::try_from(ms / 1000).unwrap_or(0)
}

/// `1: Short text note`, `37001`
pub(crate) fn kind(kind: u16) -> Bit {
    let words = match kind_name(kind) {
        name if name.is_empty() => kind.to_string(),
        name => format!("{kind}: {name}"),
    };
    text(words).to(Place::Kind(kind))
}

/// Empty for a kind that no NIP names.
pub(crate) fn kind_name(kind: u16) -> String {
    say::capital(Kind(kind).name())
}

pub(crate) fn class(kind: u16) -> &'static str {
    match Kind(kind).class() {
        Some(KindClass::Regular) => "regular",
        Some(KindClass::Replaceable) => "replaceable",
        Some(KindClass::Ephemeral) => "ephemeral",
        Some(KindClass::Addressable) => "addressable",
        None => "no class",
    }
}

/// `NIP-25`
pub(crate) fn nip(nip: &str) -> String {
    if nip.is_empty() {
        "none".to_owned()
    } else {
        format!("NIP-{nip}")
    }
}

/// What the NIPs say of a kind, in the words of the pages.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct KindInfo {
    pub kind: u16,
    /// Empty for a kind that no NIP defines, as is `nip`.
    pub name: String,
    pub nip: &'static str,
    pub family: &'static str,
    pub class: &'static str,
}

impl KindInfo {
    pub fn of(kind: u16) -> KindInfo {
        KindInfo {
            kind,
            name: kind_name(kind),
            nip: Kind(kind).nip(),
            family: family(Kind(kind).family()),
            class: class(kind),
        }
    }
}

pub(crate) fn family(family: Family) -> &'static str {
    match family {
        Family::Profile => "metadata",
        Family::Note => "texts",
        Family::Reaction => "reactions",
        Family::Message => "chats",
        Family::List => "lists",
        Family::Payment => "payments",
        Family::Relay => "relays",
        Family::Moderation => "moderation",
        Family::Media => "media",
        Family::Market => "market",
        Family::Group => "groups",
        Family::Machine => "machines",
        Family::Other => "other",
    }
}

/// The tags that a NIP names: what the value is, and the NIP.
const TAGS: [(&str, &str, &str); 33] = [
    ("-", "only its author may publish it", "70"),
    ("L", "the namespace of a label", "32"),
    ("P", "the pubkey that paid", "57"),
    ("a", "an addressable event", "01"),
    ("alt", "a text for programs that do not know the kind", "31"),
    ("amount", "how much to pay", "57"),
    ("bolt11", "a Lightning invoice", "57"),
    ("client", "the client", "89"),
    ("content-warning", "a warning before it is shown", "36"),
    ("d", "the identifier of an addressable event", "01"),
    ("description", "the zap request", "57"),
    ("e", "an event", "01"),
    ("emoji", "a custom emoji", "30"),
    ("expiration", "when the event expires", "40"),
    ("g", "a geohash", "52"),
    ("h", "a group", "29"),
    ("image", "a picture", "23"),
    ("imeta", "metadata of a file", "92"),
    ("k", "the kind of the event named", "25"),
    ("l", "a label", "32"),
    ("nonce", "proof of work", "13"),
    ("p", "a pubkey", "01"),
    ("preimage", "the preimage of the payment", "57"),
    ("proxy", "the protocol it came from", "48"),
    ("published_at", "the first time it was published", "23"),
    ("q", "a quoted event", "18"),
    ("r", "a web URL", "24"),
    ("relay", "a relay", "65"),
    ("relays", "relays for the receipt", "57"),
    ("summary", "a short text", "23"),
    ("t", "a hashtag", "24"),
    ("title", "a title", "23"),
    ("url", "the URL of a file", "94"),
];

/// What the value of a tag is, and the NIP that says so; empty for a name that no NIP has.
pub(crate) fn tag_meaning(name: &str) -> (&'static str, &'static str) {
    let found = TAGS.iter().find(|(tag, _, _)| *tag == name);
    found.map_or(("", ""), |(_, what, nip)| (what, nip))
}

/// The names of tags that a NIP defines, each with the NIP.
pub fn tags_in_nips() -> impl Iterator<Item = (&'static str, &'static str)> {
    TAGS.iter().map(|(tag, _, nip)| (*tag, *nip))
}

/// `t a hashtag`
pub(crate) fn tag(name: &str) -> Line {
    let name_ = of_tag(name, Place::Tag(name.to_owned()));
    match tag_meaning(name).0 {
        "" => vec![name_],
        what => vec![name_, quiet(format!(" {what}"))],
    }
}

/// `ferry`, a value of the tag `t`.
pub(crate) fn value(tag: &str, value: &str) -> Bit {
    of_tag(value, Place::TagValue(tag.to_owned(), value.to_owned()))
}

/// The name or a value of a tag, which opens its page; one that lost a secret path opens nothing.
fn of_tag(words: &str, place: Place) -> Bit {
    match words.contains(HIDDEN_PATH) {
        true => text(words),
        false => text(words).to(place),
    }
}

/// `ferry hashtag`, `Pier client`
pub(crate) fn value_of(tag: &str, of: &str) -> Line {
    let what = match tag_meaning(tag).0 {
        "" => tag,
        what => what.trim_start_matches("a ").trim_start_matches("the "),
    };
    vec![value(tag, of), quiet(format!(" {what}"))]
}

/// How a relay stands at its last check.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct Standing {
    pub state: RelayState,
    /// Since when; `null` for a relay that is not checked.
    pub since: Option<u64>,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RelayState {
    Online,
    AuthRequired,
    Refuses,
    /// Its host answers, and not as a relay: HTTP 404, 502.
    Error,
    NoAnswer,
    NotChecked,
}

impl RelayState {
    pub(crate) const ALL: [RelayState; 6] = [
        RelayState::Online,
        RelayState::AuthRequired,
        RelayState::Refuses,
        RelayState::Error,
        RelayState::NoAnswer,
        RelayState::NotChecked,
    ];

    pub(crate) fn sign(self) -> Sign {
        match self {
            RelayState::Online => Sign::Yes,
            RelayState::AuthRequired => Sign::Part,
            RelayState::Refuses => Sign::Refuses,
            RelayState::Error => Sign::Error,
            RelayState::NoAnswer => Sign::NoAnswer,
            RelayState::NotChecked => Sign::Unknown,
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            RelayState::Online => "online",
            RelayState::AuthRequired => "online, auth required",
            RelayState::Refuses => "refuses us",
            RelayState::Error => "answers with an error",
            RelayState::NoAnswer => "no answer",
            RelayState::NotChecked => "not checked yet",
        }
    }

    pub fn of_word(word: &str) -> Option<RelayState> {
        RelayState::ALL
            .into_iter()
            .find(|state| state.key() == word)
    }

    /// Its word in the JSON and in an address.
    pub(crate) fn key(self) -> &'static str {
        match self {
            RelayState::Online => "online",
            RelayState::AuthRequired => "auth_required",
            RelayState::Refuses => "refuses",
            RelayState::Error => "error",
            RelayState::NoAnswer => "no_answer",
            RelayState::NotChecked => "not_checked",
        }
    }
}

/// `online`, `no answer since 3 Dec`
pub(crate) fn standing(now: &Standing, at: u64) -> Bit {
    let words = match (now.state, now.since) {
        (RelayState::NoAnswer, None) => "never answered".to_owned(),
        (state @ (RelayState::NoAnswer | RelayState::Error | RelayState::Refuses), Some(since)) => {
            format!("{} since {}", state.words(), say::short_day(since, at))
        }
        (state, _) => state.words().to_owned(),
    };
    match now.state {
        RelayState::NoAnswer | RelayState::Error | RelayState::Refuses => care(words),
        state => sign(state.sign(), words),
    }
}
