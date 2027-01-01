//! How a relay stands, in the words of the pages: from the registry, and from its checks where that says nothing.

use bigbrotr_core::doc::{Health, RelayState as Life};
use bigbrotr_core::refusal::Refusal;
use bigbrotr_pages::things::{RelayState, Standing};
use bigbrotr_store::lookup::Registered;

use super::rows::Latest;

/// Unix seconds.
pub(crate) fn seconds(ms: i64) -> u64 {
    u64::try_from(ms / 1_000).unwrap_or(0)
}

/// What one check says: its status, its reason, and the HTTP status of a connection that did not open (0: none).
pub(crate) fn of_check(status: &str, reason: &str, http_status: u16) -> RelayState {
    let is_refused = reason == "http" && Refusal::from_upgrade(http_status, false).is_some();
    match (status, reason) {
        ("ok", _) => RelayState::Online,
        ("fail", "auth-required" | "restricted") => RelayState::AuthRequired,
        ("fail", "rate-limited" | "blocked") => RelayState::Refuses,
        ("fail", _) if is_refused => RelayState::Refuses,
        // it answered, and not with events
        (
            "fail",
            "payment-required" | "pow" | "invalid" | "unsupported" | "duplicate" | "mute" | "error",
        ) => RelayState::Online,
        ("fail", _) => RelayState::NoAnswer,
        _ => RelayState::NotChecked,
    }
}

/// A run of refusals and the word of the last rounds come first: one check that failed is not yet a relay that is down.
pub(crate) fn standing(relay: &Registered, latest: Option<&Latest>) -> Standing {
    let is_asked = relay.state != Life::Excluded && relay.not_asked.is_none();
    let online = |state| match relay.auth_required {
        true => RelayState::AuthRequired,
        false => state,
    };
    let state = match (relay.refused_since_ms, relay.health) {
        _ if !is_asked => RelayState::NotChecked,
        (Some(_), _) => RelayState::Refuses,
        (None, Some(Health::Up)) => online(RelayState::Online),
        (None, Some(Health::Down)) => RelayState::NoAnswer,
        (None, Some(Health::Unknown) | None) => {
            match latest.map(|last| of_check(&last.status, &last.reason, last.http_status)) {
                Some(RelayState::Online) => online(RelayState::Online),
                Some(state) => state,
                None => RelayState::NotChecked,
            }
        }
    };
    let since = match state {
        RelayState::Refuses => relay.refused_since_ms,
        RelayState::NoAnswer => relay.silent_since_ms,
        _ => None,
    };
    // it is in the registry, so it answered once: with no time known, this is the last check
    let last = latest.map(|last| last.at_ms).filter(|at| *at > 0);
    let since = match state {
        RelayState::NoAnswer => since.or(last),
        _ => since,
    };
    Standing {
        state,
        since: since.map(seconds),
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
        ("rate-limited", _) => "too many requests",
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

/// Where an address was first found.
pub(crate) fn found_in(source: &str) -> &'static str {
    match source.split(':').next().unwrap_or_default() {
        "seed" => "the list that BigBrotr begins with",
        "event" => "an event",
        "nip66" => "the events of a relay monitor",
        "directory" => "a directory of relays",
        "operator" => "the operator of this installation",
        "import" => "an import",
        _ => "another source",
    }
}
