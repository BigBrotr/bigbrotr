//! NIP-42 (docs/spec/api.md#archive-relay): a connection to a `private` installation proves a key that a line of the
//! tokens file names, and reads as that token from then on.

use bigbrotr_core::{Event, verify};
use bigbrotr_net::auth::KIND;

use crate::access::Ticket;
use crate::http::App;

/// How far `created_at` of an answer may be from now, in seconds (NIP-42).
const NEAR_S: u64 = 600;

/// The text that a client signs, new for each connection.
pub(super) fn challenge() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

/// The token that `event` opens at `now_s` on the connection that got `challenge`, or the reason of its refusal. The
/// signature costs the most, so it is checked behind the rest; the key behind it, so that nobody learns whether a key
/// that is not theirs is listed.
pub(super) fn proved(
    app: &App,
    challenge: Option<&str>,
    event: &Event,
    now_s: u64,
) -> Result<Ticket, &'static str> {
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
    let Some(challenge) = challenge else {
        return Err("invalid: this relay gave no challenge");
    };
    if value("challenge") != Some(challenge) {
        return Err("invalid: the event has another challenge than this connection");
    }
    let Some(own) = app.relay().url() else {
        return Err("invalid: this relay has no URL to check the event with; use a token");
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
    let ticket = app.access.ticket_of(&event.pubkey);
    ticket.ok_or("restricted: the operator of this relay has not listed this key")
}
