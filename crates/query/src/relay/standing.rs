//! How a relay stands, in the words of the pages: by its checks.

use bigbrotr_core::doc::RelayState as Life;
use bigbrotr_core::named::NamedIn;
use bigbrotr_pages::things::{RelayState, Standing};
use bigbrotr_store::lookup::Registered;

use super::rows::LastCheck;

/// Unix seconds.
pub(crate) fn seconds(ms: i64) -> u64 {
    u64::try_from(ms / 1_000).unwrap_or(0)
}

/// How a relay stands at `now_ms`, by its checks. One that nobody asks is not checked, whatever it said before.
pub(crate) fn standing(relay: &Registered, now_ms: i64) -> Standing {
    let is_asked = relay.state != Life::Excluded && relay.not_asked.is_none();
    let now = relay
        .stands
        .filter(|_| is_asked)
        .map(|last| last.at(now_ms));
    now.map_or(NOT_CHECKED, |now| of_state(now.state.word(), now.since_ms))
}

pub(crate) const NOT_CHECKED: Standing = Standing {
    state: RelayState::NotChecked,
    since: None,
};

/// The pages have the words of the record for each state.
pub(crate) fn of_state(word: &str, since_ms: i64) -> Standing {
    match RelayState::of_word(word) {
        None | Some(RelayState::NotChecked) => NOT_CHECKED,
        Some(state) => Standing {
            state,
            since: Some(seconds(since_ms)),
        },
    }
}

/// What came when it was no answer: the reason of a check, or of the last try of an address, which has the HTTP status
/// behind it (`http 502`).
pub(crate) fn words(reason: &str, http_status: u16) -> &'static str {
    let (reason, behind) = reason.split_once(' ').unwrap_or((reason, ""));
    match (reason, behind.parse().unwrap_or(http_status)) {
        ("timeout", _) => "no answer in time",
        ("no-name", _) => "host name not found",
        ("no-address", _) => "its host name has no address",
        ("dns", _) => "the name server gives an error",
        ("port-closed", _) => "connection refused",
        ("unreachable", _) => "no way to the host",
        ("tls", _) => "no secure connection (TLS)",
        ("http", 401) => "auth required (HTTP 401)",
        ("http", 402) => "payment required (HTTP 402)",
        ("http", 403) => "forbidden (HTTP 403)",
        ("http", 404) => "nothing at this address (HTTP 404)",
        ("http", 429) => "too many requests (HTTP 429)",
        ("http", 451) => "forbidden by law (HTTP 451)",
        ("http", 500..) => "an error of the server (HTTP 5xx)",
        ("http", 300..=399) => "it sends to another address (HTTP 3xx)",
        ("http", _) => "it answers, but not as a relay",
        ("protocol" | "no-websocket", _) => "it answers, but not as a relay",
        ("auth-required", _) => "auth required",
        ("payment-required", _) => "payment required",
        ("pow", _) => "proof of work required",
        ("restricted", _) => "restricted",
        ("blocked", _) => "blocked",
        ("slow-down" | "rate-limited", _) => "too many requests",
        ("forged-event", _) => "it sent an event with a wrong signature",
        ("closed" | "connection-lost", _) => "it closed the connection",
        ("mute" | "no-answer", _) => "connected, and no answer",
        ("blocked-address" | "private-address", _) => "not an address of the public internet",
        ("monitor", _) => "we could not check",
        _ => "an error",
    }
}

/// The words for the `detail` of a check: a word of NIP-01, `HTTP 404`, `http-404`, `no-name`, `tls: expired`.
pub(super) fn of_detail(detail: &str) -> &'static str {
    let status = ["HTTP ", "http-"]
        .iter()
        .find_map(|form| detail.strip_prefix(form)?.parse().ok());
    match status {
        Some(status) => words("http", status),
        None => words(detail.split(':').next().unwrap_or_default(), 0),
    }
}

impl LastCheck {
    /// What the newest one got in place of an answer.
    pub(crate) fn why(&self) -> Option<&'static str> {
        let has_answer = matches!(self.answer.as_str(), "online" | "auth_required");
        (!has_answer).then(|| of_detail(&self.detail))
    }
}

/// Where an address was first found.
pub(crate) fn found_in(source: &str) -> &'static str {
    let word = source.split(':').next().unwrap_or_default();
    if let Some(named) = NamedIn::of_word(word) {
        return named_in(named);
    }
    match word {
        "event" => "an event",
        "nip66" => "the events of a relay monitor",
        "directory" => "a directory of relays",
        "operator" => "the operator of this installation",
        _ => ANOTHER_SOURCE,
    }
}

pub(super) const ANOTHER_SOURCE: &str = "another source";

pub(super) fn named_in(named: NamedIn) -> &'static str {
    match named {
        NamedIn::RelayList => "a relay list",
        NamedIn::Monitor => "the events of a relay monitor",
        NamedIn::Tag => "an event",
        NamedIn::Seed => "the list that BigBrotr begins with",
        NamedIn::Import => "an import",
        NamedIn::Person => "the operator of this installation",
    }
}
