//! The hostile relay modes that act on the socket or on single messages (docs/spec/code.md#replay): what each
//! one sends, built from `core` types and test keys. `lib.rs` applies them to the relay that plays the mode.

use std::time::Duration;

use bigbrotr_core::{Event, EventId, Kind, PubKey};
use secp256k1::Keypair;
use serde_json::Value;
use tokio_tungstenite::tungstenite::handshake::server::ErrorResponse;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};

use crate::fixtures::{self, SYNTHETIC_BASE};
use crate::wire;

/// The start value of `max_event_size` (docs/spec/config.md#event-size): the `too_large` case of `Malformed` is
/// one byte over it.
pub(crate) const MAX_EVENT_SIZE: usize = 512 << 10;

/// One hostile relay. `Config::hostile[j]` is played by relay `Config::relays + j`, after the normal relays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hostile {
    /// Also holds `months` months of 30 days of history before `fixtures::SYNTHETIC_BASE`, one event a day, and
    /// pushes new signed events live at `per_s` a second (`Pushed` has each one).
    Flood {
        months: u32,
        per_s: u32,
    },
    /// Answers each `REQ` first with one `EVENT` message of `bytes` bytes, a validly signed event.
    Huge {
        bytes: usize,
    },
    /// Pushes live at `per_s` a second new events whose id is right and whose signature is wrong.
    BadSigs {
        per_s: u32,
    },
    /// Sends each event of a `REQ` answer twice: valid, then with another, invalid signature.
    ForgedCopy,
    /// Writes its frames at `bytes_per_s` bytes a second of the tokio clock.
    Slow {
        bytes_per_s: usize,
    },
    /// Answers each `REQ` first with one message per reject reason of docs/spec/collect.md#verification and one
    /// with an unknown extra key, each made from the first stored event that matches the `REQ`.
    Malformed,
    /// Never answers a ping.
    NoPong,
    Refuse(Refusal),
    /// Keeps at most `buffer` live events per connection that the socket has not taken, and skips the rest
    /// (`Counters::skipped`), like strfry for a client that does not read.
    DropWhenUnread {
        buffer: usize,
    },
}

/// The answers of the refused class, and its neighbour (docs/spec/collect.md#backoff).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The upgrade gets HTTP `status` (400 to 599) instead of 101, with `Retry-After` when set and
    /// `cf-mitigated: challenge` when `challenge`.
    Upgrade {
        status: u16,
        retry_after_s: Option<u32>,
        challenge: bool,
    },
    /// A request (`REQ`, `COUNT`, `NEG-OPEN`) after `per_minute` requests in the last 60 s of the tokio clock gets
    /// `CLOSED` (`NEG-ERR` for `NEG-OPEN`) with `rate-limited:`. Every request counts, the refused ones too.
    RateLimited { per_minute: usize },
    /// Answers every request with a `NOTICE` about its rate, and nothing else.
    Notice,
}

pub(crate) const RATE_LIMITED: &str = "rate-limited: more than the requests allowed in a minute";
pub(crate) const RATE_NOTICE: &str = "rate limit: slow down";
pub(crate) const MINUTE: Duration = Duration::from_secs(60);

/// The answer of a `Refusal::Upgrade`; `None` for a status outside 400 to 599, which `Server::spawn` refuses.
pub(crate) fn upgrade_refusal(
    status: u16,
    retry_after_s: Option<u32>,
    challenge: bool,
) -> Option<ErrorResponse> {
    let status = StatusCode::from_u16(status)
        .ok()
        .filter(|s| s.is_client_error() || s.is_server_error())?;
    let mut answer = ErrorResponse::new(None);
    *answer.status_mut() = status;
    let headers = answer.headers_mut();
    if let Some(s) = retry_after_s {
        headers.insert("retry-after", HeaderValue::from(s));
    }
    if challenge {
        headers.insert("cf-mitigated", HeaderValue::from_static("challenge"));
    }
    headers.insert("content-length", HeaderValue::from_static("0"));
    headers.insert("connection", HeaderValue::from_static("close"));
    Some(answer)
}

/// The history of `Flood`: one event a day for `months` × 30 days before `SYNTHETIC_BASE`, newest first.
pub(crate) fn flood_history(months: u32) -> Vec<Event> {
    let keys = fixtures::keys();
    (1..=u64::from(months) * 30)
        .map(|day| {
            let key = &keys[usize::try_from(day).unwrap_or(0) % keys.len()];
            let at = SYNTHETIC_BASE.saturating_sub(day * 86_400);
            fixtures::signed(key, at, Kind(1), Vec::new(), format!("flood history {day}"))
        })
        .collect()
}

/// Live event `n` of `Flood` or `BadSigs`: its `created_at` is the second of `SYNTHETIC_BASE` at which a push at
/// `per_s` sends it. `BadSigs` gets the right id and, as signature, the id twice: not a Schnorr signature of it.
pub(crate) fn streamed(keys: &[Keypair], n: u64, per_s: u32, valid: bool) -> Event {
    let key = &keys[usize::try_from(n).unwrap_or(0) % keys.len()];
    let at = SYNTHETIC_BASE + n / u64::from(per_s.max(1));
    if valid {
        return fixtures::signed(key, at, Kind(1), Vec::new(), format!("flood {n}"));
    }
    // Not signed: `BadSigs` sends thousands a second, and a signature would be thrown away.
    let mut event = Event {
        id: EventId([0; 32]),
        pubkey: PubKey(key.x_only_public_key().0.to_byte_array()),
        created_at: at,
        kind: Kind(1),
        tags: Vec::new(),
        content: format!("bad signature {n}"),
        sig: [0; 64],
    };
    event.id = event.computed_id();
    event.sig[..32].copy_from_slice(&event.id.0);
    event.sig[32..].copy_from_slice(&event.id.0);
    event
}

/// The signed event of `Huge` whose `EVENT` message for `sub` has `bytes` bytes, or the smallest such message when
/// `bytes` is below it.
pub(crate) fn huge(bytes: usize, sub: &str) -> Event {
    let keys = fixtures::keys();
    let base = fixtures::signed(&keys[0], SYNTHETIC_BASE, Kind(1), Vec::new(), String::new());
    let pad = bytes.saturating_sub(wire::event_msg(sub, &base).len());
    fixtures::signed(
        &keys[0],
        SYNTHETIC_BASE,
        Kind(1),
        Vec::new(),
        "x".repeat(pad),
    )
}

/// The copy of `ForgedCopy`: the same event with the first signature byte changed.
pub(crate) fn forged(e: &Event) -> Event {
    let mut copy = e.clone();
    copy.sig[0] ^= 1;
    copy
}

/// The `EVENT` messages of `Malformed` for `sub`, built from `base`: one per reject reason, in the order of the
/// chain, then the valid copy of `base` with an unknown extra key.
pub(crate) fn malformed(sub: &str, base: &Event) -> (Vec<Vec<u8>>, Vec<u8>) {
    let msg = |event: &[u8]| {
        let mut m = b"[\"EVENT\",".to_vec();
        m.extend_from_slice(&serde_json::to_vec(sub).unwrap_or_default());
        m.push(b',');
        m.extend_from_slice(event);
        m.push(b']');
        m
    };
    let json = base.to_json();
    let object =
        || serde_json::from_slice::<serde_json::Map<String, Value>>(&json).unwrap_or_default();
    let with = |change: &dyn Fn(&mut serde_json::Map<String, Value>)| {
        let mut o = object();
        change(&mut o);
        serde_json::to_vec(&o).unwrap_or_default()
    };
    // bad_json: a string where the event object goes.
    let bad_json = b"\"not an event\"".to_vec();
    // duplicate_key: `kind` once more, before the canonical members.
    let duplicate = [
        format!("{{\"kind\":{},", base.kind.0).as_bytes(),
        &json[1..],
    ]
    .concat();
    let missing = with(&|o| {
        o.remove("sig");
    });
    let bad_field = with(&|o| {
        o.insert("kind".to_owned(), Value::String(base.kind.0.to_string()));
    });
    let mut large = base.clone();
    large.content = String::new();
    large.content = "x".repeat((MAX_EVENT_SIZE + 1).saturating_sub(large.canonical_size()));
    let mut bad_id = base.clone();
    bad_id.content.push_str(" changed");
    let extra = with(&|o| {
        o.insert("extra".to_owned(), Value::from(1));
    });
    let rejected = [
        bad_json,
        duplicate,
        missing,
        bad_field,
        large.to_json(),
        bad_id.to_json(),
        forged(base).to_json(),
    ];
    (rejected.iter().map(|c| msg(c)).collect(), msg(&extra))
}

#[cfg(test)]
mod tests;
