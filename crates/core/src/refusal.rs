//! The `refused` class and the host pause (docs/spec/collect.md#backoff, docs/spec/census.md#refused): one class for
//! collect and the census. A refusal sets a pause per host and never changes health. No clock and no random here:
//! the caller passes the time and the spread.

use std::time::Duration;

use crate::retry;

/// "The relay refused us". Every other close is a failure or a violation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Refusal {
    /// HTTP 429 or 403 on the WebSocket upgrade, or 503 with a `Retry-After` header.
    Http(u16),
    /// `CLOSED` with the prefix `rate-limited:`.
    ClosedRateLimited,
    /// A `NOTICE` with a rate word and no other answer to the request.
    Notice,
}

/// The machine-readable prefix of NIP-01 that marks a rate limit.
const RATE_LIMITED: &str = "rate-limited:";

/// A `NOTICE` that contains one of these, in any ASCII case, is a refusal.
const NOTICE_WORDS: [&str; 3] = ["rate", "limit", "slow"];

impl Refusal {
    /// The class of the HTTP status of a failed upgrade: 429 and 403 always, 503 only with `Retry-After`. Every other
    /// status (`3xx`, 502, 503 without `Retry-After`) is a failure: `None`.
    pub fn from_upgrade(status: u16, has_retry_after: bool) -> Option<Refusal> {
        match status {
            429 | 403 => Some(Refusal::Http(status)),
            503 if has_retry_after => Some(Refusal::Http(status)),
            _ => None,
        }
    }

    /// The class of a `CLOSED`, from its message as the relay sent it: a refusal only with the prefix
    /// `rate-limited:`. Every other `CLOSED` is a failure: `None`.
    pub fn from_closed(message: &str) -> Option<Refusal> {
        message
            .starts_with(RATE_LIMITED)
            .then_some(Refusal::ClosedRateLimited)
    }

    /// The class of a `NOTICE`, by its words only: a refusal when the text contains `rate`, `limit` or `slow` and
    /// the request got no other answer (`answered` false). The text is relay input: it is counted, never kept.
    pub fn from_notice(text: &str, answered: bool) -> Option<Refusal> {
        if answered {
            return None;
        }
        let text = text.as_bytes();
        let found = NOTICE_WORDS.iter().any(|word| {
            text.windows(word.len())
                .any(|w| w.eq_ignore_ascii_case(word.as_bytes()))
        });
        found.then_some(Refusal::Notice)
    }

    /// The part of the relay's own value (`Pause::next`) that a pause obeys: up to 24 h; a `NOTICE` carries none.
    pub fn obeyed_s(self, own_value_s: Option<u32>) -> u32 {
        match self {
            Refusal::Http(_) | Refusal::ClosedRateLimited => {
                own_value_s.unwrap_or(0).min(OWN_MAX_S)
            }
            Refusal::Notice => 0,
        }
    }
}

/// The first pause of a run of refusals, at least.
pub const FIRST_WAIT_S: u32 = 60;
/// A relay's own value is obeyed up to 24 h.
pub const OWN_MAX_S: u32 = 86_400;
/// Each further refusal in a row doubles the wait, up to 6 h.
pub const LADDER_MAX_S: u32 = 21_600;
/// The spread of the pause end, in thousandths of the wait: ±20%.
pub const SPREAD_PERMILLE: i32 = 200;

/// The pause of a host: no new connection and no new request to it before `until_ms`. `wait_s` is the wait
/// without the spread, the next `prev_wait_s` (`refused_wait` of `relay_status`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Pause {
    pub until_ms: i64,
    pub wait_s: u32,
}

impl Pause {
    /// The pause after `refusal`. `own_value_s`: the relay's own wait (`Retry-After`, or the `rate-limited`
    /// milliseconds parameter of NIP-01, in seconds); a `NOTICE` carries none, so it is not read for one.
    /// `prev_wait_s`: the wait of the refusal before in the same run, 0 for the first (a success resets it).
    /// `spread`: a random value in ±`SPREAD_PERMILLE`, so hosts refused together do not come back together; a
    /// value outside is clamped. The spread never ends the pause before the relay's own value: it is obeyed.
    pub fn next(
        refusal: Refusal,
        own_value_s: Option<u32>,
        prev_wait_s: u32,
        now_ms: i64,
        spread: i32,
    ) -> Pause {
        let ladder = match prev_wait_s {
            0 => FIRST_WAIT_S,
            prev => prev.saturating_mul(2).clamp(FIRST_WAIT_S, LADDER_MAX_S),
        };
        let own = refusal.obeyed_s(own_value_s);
        let wait_s = ladder.max(own);
        let wait = retry::spread(Duration::from_secs(u64::from(wait_s)), spread)
            .max(Duration::from_secs(u64::from(own)));
        Pause {
            until_ms: now_ms.saturating_add(i64::try_from(wait.as_millis()).unwrap_or(i64::MAX)),
            wait_s,
        }
    }
}
