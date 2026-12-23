//! Step 1 of the path test of the alias test (docs/spec/census.md#alias-test): one connection to a random path below a
//! parent path says whether the host is catch-all there. Here the random path, the reading of its answer and the time
//! at which a stored result is made again; `alias` runs the step and writes the result into the `endpoint` row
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

use crate::monitor::{Open, Read, ReadEnd};

/// A result of step 1 is tested again after this time (start value, docs/spec/census.md#alias-retest).
pub const RETEST_MS: i64 = 30 * 86_400_000;
/// A test with no result is made again this much later (start value, docs/spec/census.md#alias-retest).
pub const NO_RESULT_MS: i64 = 86_400_000;
/// The start of the last segment of a random path, before its 16 hex digits.
pub const PREFIX: &str = "bb-";

/// Whether the row of a key asks for step 1 at `now_ms`: no row, no result yet, or a result `RETEST_MS` old or older.
pub fn is_due(row: Option<&Endpoint>, now_ms: i64) -> bool {
    let Some(row) = row else { return true };
    match (&row.step1, row.catch_all_at) {
        (Step1::NoResult, _) | (_, None) => true,
        (_, Some(at)) => unix_ms(at).saturating_add(RETEST_MS) <= now_ms,
    }
}

/// The random path below `parent` on the endpoint of `relay`: its scheme, host and port, then
/// `<parent>/bb-<random as 16 hex digits>`. `None` when the URL rules refuse it: a parent path near the longest URL.
pub fn random_path(relay: &RelayUrl, parent: &str, random: u64) -> Option<RelayUrl> {
    let origin = relay.as_str().strip_suffix(relay.path())?;
    canonical(&format!("{origin}{parent}/{PREFIX}{random:016x}")).ok()
}

/// What step 1 says from the `open` and the `read` of the random path (docs/spec/census.md#alias-test, step 1):
/// - no upgrade, with an HTTP status below 500 other than 429: the host routes by path there;
/// - a valid NIP-01 answer (`EOSE`, an `EVENT`, a `CLOSED` with a message, or an `AUTH` challenge, as validation step 2
///   reads it) other than `CLOSED` with `rate-limited:`: catch-all, with its access answer (the word of a `CLOSED`
///   prefix, else `auth` after a challenge, else `""`) and whether an `EVENT` came;
/// - every other case is no result: no HTTP answer, HTTP 429 or 500 and above, `CLOSED` with `rate-limited:`, a
///   refusing `NOTICE`, or an upgrade with no valid answer.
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

/// The access answer of a valid NIP-01 answer: the word of its `CLOSED` prefix, else `auth` after a challenge, else
/// `""`. `None`: no valid answer, or one of the `refused` class.
pub(crate) fn access(read: &Read) -> Option<&'static str> {
    let challenge = read.auth_challenge.then_some("auth");
    match &read.end {
        ReadEnd::Eose | ReadEnd::Event => Some(challenge.unwrap_or("")),
        ReadEnd::Closed { message, .. } => match Closed::parse(message) {
            Closed::RateLimited => None,
            // An empty `CLOSED` is no answer of its own.
            _ if message.is_empty() => challenge,
            prefix => Some(prefix.label()),
        },
        ReadEnd::Silent | ReadEnd::Broken => challenge,
        ReadEnd::RefusedNotice(_) | ReadEnd::Paused => None,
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

    // Property: step 1 reads an upgrade refused with a status below 500 but 429 (404, 403, a redirect, 499) as "routes
    // by path"; 429, a status of 500 or more, a failed connection of any kind, a `CLOSED` with `rate-limited:`, a
    // refusing `NOTICE`, an empty `CLOSED` and an upgrade with no answer as no result; any valid NIP-01 answer as
    // catch-all, with the word of its `CLOSED` prefix (`other` for none of the list), else `auth` after a challenge,
    // else `""`, and whether an `EVENT` came; and a pause that held the dial or the `REQ` as nothing asked. Source of
    // truth: the step 1 row of docs/spec/census.md#alias-test, validation step 2 of docs/spec/census.md#validation
    // (an `AUTH` challenge is an answer, a `NOTICE` alone is not), the column comment of `random_access` in
    // docs/spec/data.md#postgresql; the cases written out here.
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
        let cases = [
            (read(ReadEnd::Eose, 1, false), catch_all("", true)),
            (read(ReadEnd::Eose, 0, true), catch_all("auth", false)),
            (read(ReadEnd::Event, 1, true), catch_all("auth", true)),
            (
                read(closed("auth-required: members only"), 0, true),
                catch_all("auth-required", false),
            ),
            (
                read(closed("restricted: no"), 0, false),
                catch_all("restricted", false),
            ),
            (read(closed("go away"), 0, false), catch_all("other", false)),
            (read(closed(""), 0, true), catch_all("auth", false)),
            (read(ReadEnd::Silent, 0, true), catch_all("auth", false)),
            (read(ReadEnd::Broken, 0, true), catch_all("auth", false)),
            (
                read(closed("rate-limited: slow down"), 0, true),
                Some(Step1::NoResult),
            ),
            (read(closed(""), 0, false), Some(Step1::NoResult)),
            (
                read(
                    ReadEnd::RefusedNotice(Refusal::Notice(RateWord::Rate)),
                    0,
                    true,
                ),
                Some(Step1::NoResult),
            ),
            (read(ReadEnd::Silent, 0, false), Some(Step1::NoResult)),
            (read(ReadEnd::Broken, 0, false), Some(Step1::NoResult)),
            (read(ReadEnd::Paused, 0, false), None),
        ];
        for (r, want) in cases {
            assert_eq!(reading(&up, Some(&r)), want, "{r:?}");
        }
        assert_eq!(reading(&up, None), Some(Step1::NoResult));
    }

    // Property: the random path is the scheme, host and port of the relay (the default port left out, as R6 writes
    // it), the parent path, then `bb-` and 16 lower-case hex digits; a parent path that makes the URL longer than R1
    // allows gives none. Source of truth: the step 1 row of docs/spec/census.md#alias-test, R1 and R6 of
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
