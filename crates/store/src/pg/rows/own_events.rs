//! `own_events` and `own_event_send`: the events that this installation signs for the network, with their exact bytes,
//! and their delivery to each listed relay (docs/spec/nip66.md#own-events). The signer puts an event and its sends in
//! one statement; the deliverer reads the due sends and records each try. The caller decides the time of the next try
//! and which events expired.

use std::time::SystemTime;

use tokio_postgres::{GenericClient, Row};

use super::{Id, get};
use crate::{Error, pg_error};

/// One signed event. Meanings: docs/spec/data.md#postgresql.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnEvent {
    pub pubkey: [u8; 32],
    /// `kind:d` of the address.
    pub addr: String,
    pub id: [u8; 32],
    pub kind: i32,
    pub created_at: i64,
    /// The exact signed JSON.
    pub event: Vec<u8>,
    /// The end of the undelivered sends; `None`: no end.
    pub send_until: Option<SystemTime>,
}

/// One send that is due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Send {
    pub id: [u8; 32],
    pub relay_url: String,
    /// The exact bytes of the event: every try sends the same ones.
    pub event: Vec<u8>,
    /// The tries before this one.
    pub attempts: i16,
}

/// What one try of a send gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Try {
    /// `OK true` at this time: the send is done.
    Sent(SystemTime),
    /// Any other answer, or none: the next try is at this time.
    Again(SystemTime),
}

/// Puts `e` as the one event of its key and address, with one send that is due now for each of `relays`. The event
/// that it replaces goes with its sends. False, and nothing changes, when the address already holds this event or a
/// newer one: relays keep the highest `created_at`, and of two equal ones the lowest id (NIP-01).
pub async fn put(c: &impl GenericClient, e: &OwnEvent, relays: &[String]) -> Result<bool, Error> {
    // `new` reads `old`, so the row is locked before its id changes, and the sends that go are those of that id. The
    // foreign key is checked at the end of the statement, when they are gone.
    let put = c
        .execute(
            "WITH old AS (SELECT id FROM own_events WHERE pubkey = $1 AND addr = $2 FOR UPDATE), \
             new AS (INSERT INTO own_events AS o (pubkey, addr, id, kind, created_at, event, send_until) \
                       SELECT $1, $2, $3, $4, $5, $6, $7 FROM (SELECT count(*) FROM old) AS locked \
                     ON CONFLICT (pubkey, addr) DO UPDATE SET id = EXCLUDED.id, kind = EXCLUDED.kind, \
                       created_at = EXCLUDED.created_at, event = EXCLUDED.event, send_until = EXCLUDED.send_until \
                       WHERE EXCLUDED.created_at > o.created_at \
                          OR (EXCLUDED.created_at = o.created_at AND EXCLUDED.id < o.id) \
                     RETURNING id), \
             gone AS (DELETE FROM own_event_send WHERE event IN (SELECT id FROM old) AND EXISTS (SELECT FROM new)), \
             sends AS (INSERT INTO own_event_send (event, relay_url) \
                         SELECT DISTINCT new.id, u.relay FROM new, unnest($8::text[]) AS u(relay)) \
             SELECT FROM new",
            &[
                &&e.pubkey[..],
                &e.addr,
                &&e.id[..],
                &e.kind,
                &e.created_at,
                &e.event,
                &e.send_until,
                &relays,
            ],
        )
        .await
        .map_err(pg_error("put an own event"))?;
    Ok(put == 1)
}

/// The event of an address of `pubkey`.
pub async fn read(
    c: &impl GenericClient,
    pubkey: &[u8; 32],
    addr: &str,
) -> Result<Option<OwnEvent>, Error> {
    let at = "read an own event";
    c.query_opt(
        "SELECT id, kind, created_at, event, send_until FROM own_events WHERE pubkey = $1 AND addr = $2",
        &[&&pubkey[..], &addr],
    )
    .await
    .map_err(pg_error(at))?
    .map(|r| own_event(&r, pubkey, addr.to_owned(), at))
    .transpose()
}

/// The event of a row that starts with `id, kind, created_at, event, send_until`.
fn own_event(r: &Row, pubkey: &[u8; 32], addr: String, at: &str) -> Result<OwnEvent, Error> {
    Ok(OwnEvent {
        pubkey: *pubkey,
        addr,
        id: get::<Id>(r, 0, at)?.0,
        kind: get(r, 1, at)?,
        created_at: get(r, 2, at)?,
        event: get(r, 3, at)?,
        send_until: get(r, 4, at)?,
    })
}

/// Every event of `pubkey`, by address.
pub async fn of_key(c: &impl GenericClient, pubkey: &[u8; 32]) -> Result<Vec<OwnEvent>, Error> {
    let at = "read the own events of a key";
    c.query(
        "SELECT id, kind, created_at, event, send_until, addr FROM own_events WHERE pubkey = $1 \
         ORDER BY addr COLLATE \"C\"",
        &[&&pubkey[..]],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| own_event(r, pubkey, get(r, 5, at)?, at))
    .collect()
}

/// The sends that are due at `now`, at most `per_relay` of each relay, the longest due first: not done, their next
/// try not after `now`, and their event not past its `send_until`. So a relay that is down holds back no other.
pub async fn due(
    c: &impl GenericClient,
    now: SystemTime,
    per_relay: i64,
) -> Result<Vec<Send>, Error> {
    let at = "read the due sends";
    c.query(
        "SELECT id, relay_url, event, attempts FROM \
           (SELECT e.id, s.relay_url, e.event, s.attempts, \
                   row_number() OVER (PARTITION BY s.relay_url \
                     ORDER BY s.next_try_at NULLS FIRST, e.created_at, e.id) AS n \
            FROM own_event_send s JOIN own_events e ON e.id = s.event \
            WHERE s.sent_at IS NULL AND (s.next_try_at IS NULL OR s.next_try_at <= $1) \
              AND (e.send_until IS NULL OR e.send_until > $1)) AS d \
         WHERE n <= $2 ORDER BY relay_url, n",
        &[&now, &per_relay],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        Ok(Send {
            id: get::<Id>(r, 0, at)?.0,
            relay_url: get(r, 1, at)?,
            event: get(r, 2, at)?,
            attempts: get(r, 3, at)?,
        })
    })
    .collect()
}

/// What `status census` counts of the NIP-66 publication (docs/spec/census.md#reading): the events that the table holds
/// now and their sends. An event that a newer one of its address replaced, or that expired, is in no count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub events: u64,
    /// The sends answered `OK true`.
    pub acknowledged: u64,
    /// The sends that wait for their first try or the next one.
    pub waiting: u64,
}

/// The `Counts` at `now`. A key signs NIP-66 when it has a 30166 or a 10166, which no other publication has: the kind 0
/// of a NIP-85 service key and that of the probe key have the kind of the profile of the monitor. A send waits by the
/// rule of `due`: it is not done, and its event is not past its `send_until`.
pub async fn counts(c: &impl GenericClient, now: SystemTime) -> Result<Counts, Error> {
    let at = "count the own events";
    let r = c
        .query_one(
            "WITH e AS (SELECT id, send_until FROM own_events \
                        WHERE pubkey IN (SELECT pubkey FROM own_events WHERE kind IN (30166, 10166))) \
             SELECT (SELECT count(*) FROM e), count(*) FILTER (WHERE s.sent_at IS NOT NULL), \
               count(*) FILTER (WHERE s.sent_at IS NULL AND (e.send_until IS NULL OR e.send_until > $1)) \
             FROM own_event_send s JOIN e ON e.id = s.event",
            &[&now],
        )
        .await
        .map_err(pg_error(at))?;
    let n = |i| get::<i64>(&r, i, at).map(|n| u64::try_from(n).unwrap_or(0));
    Ok(Counts {
        events: n(0)?,
        acknowledged: n(1)?,
        waiting: n(2)?,
    })
}

/// Records one try of the send of event `id` to `relay_url` with the last `answer`. False when the send is not there:
/// a newer event took the address while the try ran. The count stops at the largest `smallint`: a send with no end
/// tries again every 30 minutes for years.
pub async fn tried(
    c: &impl GenericClient,
    id: &[u8; 32],
    relay_url: &str,
    answer: &str,
    outcome: Try,
) -> Result<bool, Error> {
    let (sent_at, next_try_at) = match outcome {
        Try::Sent(at) => (Some(at), None),
        Try::Again(at) => (None, Some(at)),
    };
    let rows = c
        .execute(
            "UPDATE own_event_send SET sent_at = $3, next_try_at = $4, answer = $5, \
               attempts = least(attempts::integer + 1, 32767)::smallint \
             WHERE event = $1 AND relay_url = $2",
            &[&&id[..], &relay_url, &sent_at, &next_try_at, &answer],
        )
        .await
        .map_err(pg_error("record the try of a send"))?;
    Ok(rows == 1)
}

/// Removes the events of `kind` of `pubkey` whose `created_at` is below `before`, with their sends. Returns their
/// number.
pub async fn expire(
    c: &impl GenericClient,
    pubkey: &[u8; 32],
    kind: i32,
    before: i64,
) -> Result<u64, Error> {
    c.execute(
        "DELETE FROM own_events WHERE pubkey = $1 AND kind = $2 AND created_at < $3",
        &[&&pubkey[..], &kind, &before],
    )
    .await
    .map_err(pg_error("remove the expired own events"))
}

/// Removes every event of `pubkeys` with their sends, the delivered and the open ones. Returns their number.
pub async fn delete_keys(c: &impl GenericClient, pubkeys: &[[u8; 32]]) -> Result<u64, Error> {
    let pubkeys: Vec<&[u8]> = pubkeys.iter().map(|k| &k[..]).collect();
    c.execute(
        "DELETE FROM own_events WHERE pubkey = ANY($1::bytea[])",
        &[&pubkeys],
    )
    .await
    .map_err(pg_error("remove the own events of keys"))
}
