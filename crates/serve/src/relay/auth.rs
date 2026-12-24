//! NIP-42 (docs/spec/api.md#archive-relay): a connection proves the keys of its user. One that a line of the tokens file
//! names opens a `private` installation as that token; each one is a party of its own events
//! (docs/spec/api.md#restricted-events).

use bigbrotr_core::{Event, PubKey, verify};
use bigbrotr_net::auth::KIND;

use super::Reader;
use crate::http::App;

/// How far `created_at` of an answer may be from now, in seconds (NIP-42).
const NEAR_S: u64 = 600;
/// The most keys that one connection proves: each is a condition of its reads (start value).
const KEYS: usize = 10;

/// The text that a client signs, new for each connection.
pub(super) fn challenge() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

/// The key that `event` proves at `now_s` on the connection that got `challenge`, or the reason of its refusal. The
/// signature costs the most, so it is checked behind the rest.
pub(super) fn proved(
    app: &App,
    challenge: &str,
    event: &Event,
    now_s: u64,
) -> Result<PubKey, &'static str> {
    if event.kind != KIND {
        return Err("invalid: an AUTH holds an event of kind 22242");
    }
    let value = |name: &str| {
        let tag = event
            .tags
            .iter()
            .find(|t| t.first().is_some_and(|n| n == name))?;
        tag.get(1).map(String::as_str)
    };
    if value("challenge") != Some(challenge) {
        return Err("invalid: the event has another challenge than this connection");
    }
    let Some(own) = app.relay().url() else {
        return Err(
            "invalid: the operator has not set the URL of this relay, so it can check no key; a token still opens a \
             private one",
        );
    };
    let named = value("relay").and_then(|url| bigbrotr_core::url::canonical(url).ok());
    if named.as_ref() != Some(own) {
        return Err("invalid: the event names another relay");
    }
    if event.created_at.abs_diff(now_s) > NEAR_S {
        return Err("invalid: created_at is more than 10 minutes from now");
    }
    if verify::stored(event).is_err() {
        return Err("invalid: the id or the signature of the event is wrong");
    }
    Ok(event.pubkey)
}

/// Counts `key`, which `proved` has given, among those of `reader`. A listed key also opens its token. One that is not
/// listed opens no `private` installation, and beside a token it is a party as any other. Only here serve says whether a
/// key is listed, so nobody learns it of a key that is not theirs.
pub(super) fn add(reader: &mut Reader, key: PubKey) -> Result<(), String> {
    let ticket = reader.app.access.ticket_of(&key);
    if ticket.is_none() && reader.is_known().is_err() {
        return Err("restricted: the operator of this relay has not listed this key".to_owned());
    }
    if !reader.party.has(&key) && reader.party.len() >= KEYS {
        return Err(format!("blocked: a connection proves at most {KEYS} keys"));
    }
    reader.party = reader.party.with(key);
    reader.ticket = ticket.or(reader.ticket.take());
    Ok(())
}
