//! The made-up path of the alias test (docs/spec/census.md#alias-test): one connection to a random path below a parent
//! path says whether the host is catch-all there. Here the path, the reading of its answer and the time at which it is
//! asked again; `alias` asks it and writes the result into the `endpoint` row
//! (`Store::endpoint_result`), which also tells collect to walk the history of a catch-all endpoint once
//! (docs/spec/collect.md#one-walk).
//!
//! Hostile relays: no relay text enters a row: the access answer is `""`, `"auth"`, or the word of a `CLOSED` prefix of
//! `core::refusal::Closed`.

use bigbrotr_core::refusal::Closed;
use bigbrotr_core::unix_ms;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::dial::DialError;
use bigbrotr_store::pg::rows::endpoint::{Endpoint, Random, Step1};

use crate::alias::EVENTS;
use crate::monitor::{Open, Read, ReadEnd};

/// What a made-up path said is asked again after this time (start value, docs/spec/census.md#alias-retest).
pub const RETEST_MS: i64 = 30 * 86_400_000;
/// One with no result is asked again this much later (start value, docs/spec/census.md#alias-retest).
pub const NO_RESULT_MS: i64 = 86_400_000;
/// The start of the last segment of a made-up path, before its 16 hex digits.
pub const PREFIX: &str = "bb-";

/// Whether the row of a key asks for a made-up path at `now_ms`: no row, no result yet, or a result `RETEST_MS` old or older.
pub fn is_due(row: Option<&Endpoint>, now_ms: i64) -> bool {
    let Some(row) = row else { return true };
    match (&row.step1, row.catch_all_at) {
        (Step1::NoResult, _) | (_, None) => true,
        (_, Some(at)) => unix_ms(at).saturating_add(RETEST_MS) <= now_ms,
    }
}

/// The made-up path below `parent` on the endpoint of `relay`: its scheme, host and port, then
/// `<parent>/bb-<random as 16 hex digits>`. `None` when the URL rules refuse it: a parent path near the longest URL.
pub fn random_path(relay: &RelayUrl, parent: &str, random: u64) -> Option<RelayUrl> {
    let origin = relay.as_str().strip_suffix(relay.path())?;
    canonical(&format!("{origin}{parent}/{PREFIX}{random:016x}")).ok()
}

/// What the `open` and the `read` of a made-up path say (docs/spec/census.md#alias-test):
/// - no upgrade, with an HTTP status below 500 other than 429: the host routes by path there;
/// - an answer to the `REQ` that says what the path shows (`access`): catch-all, with its access and whether an `EVENT`
///   came;
/// - every other case is no result.
///
/// `None` when nothing was asked: the pause of the host began before the dial or the `REQ`.
pub fn reading(open: &Open, read: Option<&Read>) -> Option<Step1> {
    let read = match (open.failure, read) {
        (Some(DialError::Http(status)), _) => {
            return Some(if status == 429 || status >= 500 {
                Step1::NoResult
            } else {
                Step1::ByPath
            });
        }
        (Some(DialError::Paused(_) | DialError::Revisit), _) => return None,
        (Some(_), _) | (None, None) => return Some(Step1::NoResult),
        (None, Some(read)) => read,
    };
    if read.end == ReadEnd::Paused {
        return None;
    }
    Some(match access(read) {
        Some(access) => Step1::CatchAll(Random {
            access: access.to_owned(),
            event: read.events > 0,
            doc_norm: None,
        }),
        None => Step1::NoResult,
    })
}

/// The access of what a relay answered to the `REQ` of the alias test, for the few answers that say what it shows
/// (docs/spec/census.md#no-answer): `""`, or `auth` after a login challenge, for an answer that came to its `EOSE` or has
/// events enough to compare; the word of a refusal that no wait changes. `None`: every other one, as two relays with one
/// fault would show the same.
pub(crate) fn access(read: &Read) -> Option<&'static str> {
    let served = if read.auth_challenge { "auth" } else { "" };
    match &read.end {
        ReadEnd::Eose => Some(served),
        ReadEnd::Event if usize::try_from(read.events).is_ok_and(|n| n >= EVENTS) => Some(served),
        ReadEnd::Closed { message, .. } => Some(Closed::parse(message))
            .filter(|c| c.is_fixed())
            .map(Closed::label),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::refusal::{Pause, RateWord, Refusal};
    use bigbrotr_net::dial::Dns;

    use super::*;

    const T: i64 = 1_796_853_600_000;

    fn failed(e: DialError) -> Open {
        Open {
            failure: Some(e),
            ..Open::default()
        }
    }

    fn read(end: ReadEnd, events: u32, auth_challenge: bool) -> Read {
        Read {
            end,
            ms: None,
            events,
            auth_challenge,
        }
    }

    fn closed(message: &str) -> ReadEnd {
        ReadEnd::Closed {
            message: message.to_owned(),
            params: None,
        }
    }

    fn catch_all(access: &str, event: bool) -> Option<Step1> {
        Some(Step1::CatchAll(Random {
            access: access.to_owned(),
            event,
            doc_norm: None,
        }))
    }

    // Property: a made-up path reads an upgrade refused with a status below 500 but 429 (404, 403, a redirect, 499) as "routes
    // by path"; 429, a status of 500 or more and a failed connection of any kind as no result; and a pause that held the
    // dial or the `REQ` as nothing asked. Of the answers to a `REQ` a few say what the relay shows, each with its access
    // and whether an `EVENT` came: an `EOSE`, 10 events, and a refusal that no wait changes. Every other one is no result,
    // with and without a login challenge: each other prefix, a word that no NIP has, a text with no prefix, none, events
    // cut before the tenth, silence. Source of truth: the prefixes of NIP-01 and NIP-42 with their meanings there; the
    // cases written out here.
    #[test]
    fn readings() {
        let pause = Pause {
            until_ms: T,
            wait_s: 60,
        };
        for status in [404, 403, 301, 400, 499] {
            assert_eq!(
                reading(&failed(DialError::Http(status)), None),
                Some(Step1::ByPath),
                "{status}"
            );
        }
        for e in [
            DialError::Http(429),
            DialError::Http(500),
            DialError::Http(502),
            DialError::Http(503),
            DialError::Dns(Dns::NoName),
            DialError::PortClosed,
            DialError::Unreachable,
            DialError::Timeout,
            DialError::Tls("handshake"),
            DialError::Closed,
            DialError::Protocol,
            DialError::Monitor,
        ] {
            assert_eq!(reading(&failed(e), None), Some(Step1::NoResult), "{e}");
        }
        for e in [DialError::Paused(pause), DialError::Revisit] {
            assert_eq!(reading(&failed(e), None), None, "{e}");
        }
        let up = Open::default();
        for (end, events, access) in [
            (ReadEnd::Eose, 0, None),
            (ReadEnd::Eose, 1, None),
            (ReadEnd::Event, 10, None),
            (
                closed("auth-required: members only"),
                0,
                Some("auth-required"),
            ),
            (closed("restricted: no"), 0, Some("restricted")),
            (closed("blocked: not you"), 0, Some("blocked")),
        ] {
            for (challenge, served) in [(false, ""), (true, "auth")] {
                let r = read(end.clone(), events, challenge);
                let want = catch_all(access.unwrap_or(served), events > 0);
                assert_eq!(reading(&up, Some(&r)), want, "{r:?}");
            }
        }
        let words = [
            "rate-limited",
            "error",
            "invalid",
            "unsupported",
            "pow",
            "mute",
            "duplicate",
            "payment-required",
            "whatever",
        ];
        let texts = words.map(|word| format!("{word}: no")).into_iter();
        let texts = texts.chain(["go away".to_owned(), String::new()]);
        let nothing = texts.map(|text| (closed(&text), 0)).chain([
            (ReadEnd::Event, 9),
            (ReadEnd::Silent, 0),
            (ReadEnd::Broken, 0),
            (ReadEnd::RefusedNotice(Refusal::Notice(RateWord::Rate)), 0),
        ]);
        for (end, events) in nothing {
            for challenge in [false, true] {
                let r = read(end.clone(), events, challenge);
                assert_eq!(reading(&up, Some(&r)), Some(Step1::NoResult), "{r:?}");
            }
        }
        assert_eq!(reading(&up, Some(&read(ReadEnd::Paused, 0, false))), None);
        assert_eq!(reading(&up, None), Some(Step1::NoResult));
    }

    // Property: the made-up path is the scheme, host and port of the relay (the default port left out, as R6 writes
    // it), the parent path, then `bb-` and 16 lower-case hex digits; a parent path that makes the URL longer than R1
    // allows gives none. Source of truth: "The made-up path" of docs/spec/census.md#alias-test, R1 and R6 of
    // docs/spec/census.md#url-rules; the URLs written out here.
    #[test]
    fn random_paths() {
        let url = |s: &str| canonical(s).unwrap();
        for (relay, parent, want) in [
            ("wss://a.example", "", "wss://a.example/bb-00000000000000ab"),
            (
                "wss://a.example/x",
                "",
                "wss://a.example/bb-00000000000000ab",
            ),
            (
                "ws://a.example:7777/v1/x",
                "/v1",
                "ws://a.example:7777/v1/bb-00000000000000ab",
            ),
            (
                "wss://a.example:443/r/s/t",
                "/r/s",
                "wss://a.example/r/s/bb-00000000000000ab",
            ),
        ] {
            assert_eq!(
                random_path(&url(relay), parent, 0xab).map(|u| u.as_str().to_owned()),
                Some(want.to_owned()),
                "{relay}"
            );
        }
        assert_eq!(
            random_path(&url("wss://a.example/x"), "", u64::MAX)
                .unwrap()
                .as_str(),
            "wss://a.example/bb-ffffffffffffffff"
        );
        let long = format!("/{}", "p".repeat(2_030));
        let relay = url(&format!("wss://a.example{long}/x"));
        assert_eq!(random_path(&relay, &long, 1), None);
    }
}
