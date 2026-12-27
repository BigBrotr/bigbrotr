//! The `refused` class and the host pause (docs/spec/collect.md#backoff, docs/spec/census.md#refused): one class for
//! collect and the census. A refusal sets a pause per host and never changes health. No clock and no random here:
//! the caller passes the time and the spread.

use std::time::Duration;

use crate::relay_state::CheckReason;
use crate::retry;
use crate::session::Status;

/// "The relay refused us". Every other close is a failure or a violation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Refusal {
    /// HTTP 429 or one of `NO` on the WebSocket upgrade, or 503 with a `Retry-After` header.
    Http(u16),
    /// `CLOSED` with the prefix `rate-limited:`.
    ClosedRateLimited,
    /// `CLOSED` with the prefix `blocked:` that answers the live `REQ` of collect or the `read` of the census
    /// (`from_read`): a relay uses the prefix for one filter too.
    ClosedBlocked,
    /// A `NOTICE` with a rate word and no other answer to the request.
    Notice(RateWord),
}

/// A word that makes a `NOTICE` a refusal, in any ASCII case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RateWord {
    Rate,
    Limit,
    Slow,
}

/// Each word as a `NOTICE` writes it: the first of this order that the text contains names the refusal.
const RATE_WORDS: [(&str, RateWord); 3] = [
    ("rate", RateWord::Rate),
    ("limit", RateWord::Limit),
    ("slow", RateWord::Slow),
];

/// The HTTP statuses by which a server that is alive says no to this installation, whatever its rate: a login, a
/// payment, a block, a legal reason.
const NO: [u16; 4] = [401, 402, 403, 451];

impl Refusal {
    /// The class of the HTTP status of a failed upgrade: 429 and `NO` always, 503 only with `Retry-After`. Every other
    /// status (`3xx`, 502, 503 without `Retry-After`) is a failure: `None`.
    pub fn from_upgrade(status: u16, has_retry_after: bool) -> Option<Refusal> {
        match status {
            429 => Some(Refusal::Http(status)),
            _ if NO.contains(&status) => Some(Refusal::Http(status)),
            503 if has_retry_after => Some(Refusal::Http(status)),
            _ => None,
        }
    }

    /// The class of a `CLOSED`, from its message as the relay sent it: a refusal only with the prefix
    /// `rate-limited:`. Every other `CLOSED` is a failure: `None`.
    pub fn from_closed(message: &str) -> Option<Refusal> {
        (Closed::parse(message) == Closed::RateLimited).then_some(Refusal::ClosedRateLimited)
    }

    /// `from_closed` for the `CLOSED` of a request that any reader may send, the live `REQ` of collect or the `read` of
    /// the census: `blocked:` refuses the reader there, not the filter (docs/spec/collect.md#backoff, rule 8).
    pub fn from_read(message: &str) -> Option<Refusal> {
        match Closed::parse(message) {
            Closed::Blocked => Some(Refusal::ClosedBlocked),
            _ => Refusal::from_closed(message),
        }
    }

    /// The class of a `NOTICE`, by its words only: a refusal when the text contains `rate`, `limit` or `slow` and
    /// the request got no other answer (`answered` false). The text is relay input: it is counted, never kept.
    pub fn from_notice(text: &str, answered: bool) -> Option<Refusal> {
        if answered {
            return None;
        }
        let text = text.as_bytes();
        let found = RATE_WORDS.iter().find(|(word, _)| {
            text.windows(word.len())
                .any(|w| w.eq_ignore_ascii_case(word.as_bytes()))
        });
        found.map(|&(_, word)| Refusal::Notice(word))
    }

    /// A flat no: a run of 7 days of nothing else puts the relay under the 403 rule (docs/spec/census.md#refusals).
    pub fn is_no(self) -> bool {
        match self {
            Refusal::Http(status) => NO.contains(&status),
            Refusal::ClosedBlocked => true,
            Refusal::ClosedRateLimited | Refusal::Notice(_) => false,
        }
    }

    /// The name of the answer in the refusal counters and in the reason of a refused outcome
    /// (docs/spec/data.md#postgresql, `refusals_day`).
    pub fn key(self) -> &'static str {
        match self {
            Refusal::Http(429) => "429",
            Refusal::Http(401) => "401",
            Refusal::Http(402) => "402",
            Refusal::Http(403) => "403",
            Refusal::Http(451) => "451",
            // The class holds one more status (`from_upgrade`).
            Refusal::Http(_) => "503",
            Refusal::ClosedRateLimited => "rate-limited",
            Refusal::ClosedBlocked => "blocked",
            Refusal::Notice(RateWord::Rate) => "notice_rate",
            Refusal::Notice(RateWord::Limit) => "notice_limit",
            Refusal::Notice(RateWord::Slow) => "notice_slow",
        }
    }

    /// The part of the relay's own value (`Pause::next`) that a pause obeys: up to 24 h; a `NOTICE` and `blocked:`
    /// carry none.
    pub fn obeyed_s(self, own_value_s: Option<u32>) -> u32 {
        match self {
            Refusal::Http(_) | Refusal::ClosedRateLimited => {
                own_value_s.unwrap_or(0).min(OWN_MAX_S)
            }
            Refusal::ClosedBlocked | Refusal::Notice(_) => 0,
        }
    }
}

/// The machine-readable prefix of a `CLOSED` text, read in this one place for a live session, a history walk and a
/// probe. NIP-01: "a machine-readable single-word prefix followed by a `:`"; the list is the relay-answer row of
/// docs/spec/census.md#check-result ("NIP-01 `OK` and `CLOSED` prefixes, as written"). So a word counts only as
/// written, in its case and with its `:`; a word with no `:` after it is no prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Closed {
    AuthRequired,
    PaymentRequired,
    Pow,
    Restricted,
    Blocked,
    RateLimited,
    Invalid,
    Unsupported,
    Duplicate,
    Mute,
    Error,
    /// No prefix of the list: an unknown word, no `:`, another case, or an empty text.
    Other,
}

/// Each prefix of `Closed` with its word, as NIP-01 writes it before the `:`.
const PREFIXES: [(&str, Closed); 11] = [
    ("auth-required", Closed::AuthRequired),
    ("payment-required", Closed::PaymentRequired),
    ("pow", Closed::Pow),
    ("restricted", Closed::Restricted),
    ("blocked", Closed::Blocked),
    ("rate-limited", Closed::RateLimited),
    ("invalid", Closed::Invalid),
    ("unsupported", Closed::Unsupported),
    ("duplicate", Closed::Duplicate),
    ("mute", Closed::Mute),
    ("error", Closed::Error),
];

impl Closed {
    /// The prefix of `text`, the message of a `CLOSED` as the relay sent it: the word before the first `:`.
    pub fn parse(text: &str) -> Closed {
        text.split_once(':')
            .and_then(|(word, _)| PREFIXES.iter().find(|(p, _)| *p == word))
            .map_or(Closed::Other, |&(_, closed)| closed)
    }

    /// The status of a session that the relay ended with this `CLOSED` (docs/spec/collect.md#sessions):
    /// `rate-limited:` is a refusal, `auth-required:` and `restricted:` are `refused_auth`, every other text ends it
    /// `interrupted`.
    pub fn status(self) -> Status {
        match self {
            Closed::RateLimited => Status::Refused,
            Closed::AuthRequired | Closed::Restricted => Status::RefusedAuth,
            Closed::PaymentRequired
            | Closed::Pow
            | Closed::Blocked
            | Closed::Invalid
            | Closed::Unsupported
            | Closed::Duplicate
            | Closed::Mute
            | Closed::Error
            | Closed::Other => Status::Interrupted,
        }
    }

    /// An answer that does not change by waiting (docs/spec/collect.md#backoff, rule 8): the relay refuses this reader,
    /// or this filter from it.
    pub fn is_fixed(self) -> bool {
        matches!(
            self,
            Closed::AuthRequired | Closed::Restricted | Closed::Blocked
        )
    }

    /// The reason of docs/spec/census.md#check-result: the prefix, and `error` for no prefix of the list ("An unknown
    /// prefix from a relay is stored as `error`").
    pub fn reason(self) -> CheckReason {
        match self {
            Closed::AuthRequired => CheckReason::AuthRequired,
            Closed::PaymentRequired => CheckReason::PaymentRequired,
            Closed::Pow => CheckReason::Pow,
            Closed::Restricted => CheckReason::Restricted,
            Closed::Blocked => CheckReason::Blocked,
            Closed::RateLimited => CheckReason::RateLimited,
            Closed::Invalid => CheckReason::Invalid,
            Closed::Unsupported => CheckReason::Unsupported,
            Closed::Duplicate => CheckReason::Duplicate,
            Closed::Mute => CheckReason::Mute,
            Closed::Error | Closed::Other => CheckReason::Error,
        }
    }

    /// The name of the prefix in a log line: its word, or `other`. The text itself is relay bytes, which never enter a
    /// log (docs/spec/code.md#logs).
    pub fn label(self) -> &'static str {
        PREFIXES
            .iter()
            .find(|(_, c)| *c == self)
            .map_or("other", |(word, _)| word)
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
