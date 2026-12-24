//! `own_events` and `own_event_send`: the events that this installation signs for the network, with their exact bytes,
//! and their delivery to each listed relay (docs/spec/nip66.md#own-events). The signer puts an event and its sends in
//! one statement; the deliverer reads the due sends and records each try. The caller decides the time of the next try
//! and which events expired.

use std::time::SystemTime;

use tokio_postgres::{GenericClient, Row};

use super::{Id, get, text_enum};
use crate::{Error, pg_error};

text_enum! {
    /// What an own event belongs to: the relays it goes to, and what a relay refuses together
    /// (docs/spec/nip66.md#own-events).
    Publication {
        /// The monitor: signed by the census with `identity_key` or `key_file`, and the kind 0 of the probe key.
        Nip66 = "nip66",
        /// The ranks: signed by maintain with the service key of a view.
        Nip85 = "nip85",
    }
}

/// One signed event. Meanings: docs/spec/data.md#postgresql.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnEvent {
    pub publication: Publication,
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
             new AS (INSERT INTO own_events AS o (pubkey, addr, id, kind, created_at, event, send_until, publication) \
                       SELECT $1, $2, $3, $4, $5, $6, $7, $9 FROM (SELECT count(*) FROM old) AS locked \
                     ON CONFLICT (pubkey, addr) DO UPDATE SET id = EXCLUDED.id, kind = EXCLUDED.kind, \
                       created_at = EXCLUDED.created_at, event = EXCLUDED.event, send_until = EXCLUDED.send_until, \
                       publication = EXCLUDED.publication \
                       WHERE EXCLUDED.created_at > o.created_at \
                          OR (EXCLUDED.created_at = o.created_at AND EXCLUDED.id < o.id) \
                     RETURNING id), \
             gone AS (DELETE FROM own_event_send WHERE event IN (SELECT id FROM old) AND EXISTS (SELECT FROM new)), \
             sends AS (INSERT INTO own_event_send (event, relay_url, publication, created_at) \
                         SELECT DISTINCT new.id, u.relay, $9, $5 FROM new, unnest($8::text[]) AS u(relay)) \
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
                &e.publication.as_str(),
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
        "SELECT id, kind, created_at, event, send_until, publication FROM own_events \
         WHERE pubkey = $1 AND addr = $2",
        &[&&pubkey[..], &addr],
    )
    .await
    .map_err(pg_error(at))?
    .map(|r| own_event(&r, pubkey, addr.to_owned(), at))
    .transpose()
}

/// The event of a row that starts with `id, kind, created_at, event, send_until, publication`.
fn own_event(r: &Row, pubkey: &[u8; 32], addr: String, at: &str) -> Result<OwnEvent, Error> {
    Ok(OwnEvent {
        publication: get(r, 5, at)?,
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
        "SELECT id, kind, created_at, event, send_until, publication, addr FROM own_events WHERE pubkey = $1 \
         ORDER BY addr COLLATE \"C\"",
        &[&&pubkey[..]],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| own_event(r, pubkey, get(r, 6, at)?, at))
    .collect()
}

/// The addresses of the events of `kind` of `pubkey`, each with the `created_at` of its event.
pub async fn times(
    c: &impl GenericClient,
    pubkey: &[u8; 32],
    kind: i32,
) -> Result<Vec<(String, i64)>, Error> {
    let at = "read the times of the own events";
    c.query(
        "SELECT addr, created_at FROM own_events WHERE pubkey = $1 AND kind = $2",
        &[&&pubkey[..], &kind],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| Ok((get(r, 0, at)?, get(r, 1, at)?)))
    .collect()
}

/// Gives the event `id` a send that is due now to each of `relays` that it has none to: a relay that the user listed
/// after the event was signed. Returns their number.
pub async fn send_to(
    c: &impl GenericClient,
    id: &[u8; 32],
    relays: &[String],
) -> Result<u64, Error> {
    c.execute(
        "INSERT INTO own_event_send (event, relay_url, publication, created_at) \
           SELECT DISTINCT e.id, u.relay, e.publication, e.created_at \
           FROM own_events e, unnest($2::text[]) AS u(relay) WHERE e.id = $1 \
         ON CONFLICT DO NOTHING",
        &[&&id[..], &relays],
    )
    .await
    .map_err(pg_error("add the sends of an own event"))
}

/// The sends of the events of `publication` to `relay_url` that are due at `now`, at most `limit`, the newest event
/// first: not done, their next try not after `now`, and their event not past its `send_until`.
pub async fn due(
    c: &impl GenericClient,
    now: SystemTime,
    relay_url: &str,
    publication: Publication,
    limit: i64,
) -> Result<Vec<Send>, Error> {
    let at = "read the due sends";
    c.query(
        "SELECT e.id, e.event, s.attempts FROM own_event_send s JOIN own_events e ON e.id = s.event \
         WHERE s.relay_url = $2 AND s.publication = $3 AND s.sent_at IS NULL \
           AND (s.next_try_at IS NULL OR s.next_try_at <= $1) AND (e.send_until IS NULL OR e.send_until > $1) \
         ORDER BY s.created_at DESC, s.event LIMIT $4",
        &[&now, &relay_url, &publication.as_str(), &limit],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        Ok(Send {
            id: get::<Id>(r, 0, at)?.0,
            event: get(r, 1, at)?,
            attempts: get(r, 2, at)?,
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

/// The `Counts` at `now`. A send waits by the rule of `due`: it is not done, and its event is not past its `send_until`.
pub async fn counts(c: &impl GenericClient, now: SystemTime) -> Result<Counts, Error> {
    let at = "count the own events";
    let r = c
        .query_one(
            "WITH e AS (SELECT id, send_until FROM own_events WHERE publication = $2) \
             SELECT (SELECT count(*) FROM e), count(*) FILTER (WHERE s.sent_at IS NOT NULL), \
               count(*) FILTER (WHERE s.sent_at IS NULL AND (e.send_until IS NULL OR e.send_until > $1)) \
             FROM own_event_send s JOIN e ON e.id = s.event",
            &[&now, &Publication::Nip66.as_str()],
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

/// Removes the events of `kind` whose `created_at` is below `before`, of every key, with their sends. Returns their
/// number.
pub async fn expire(c: &impl GenericClient, kind: i32, before: i64) -> Result<u64, Error> {
    c.execute(
        "DELETE FROM own_events WHERE kind = $1 AND created_at < $2",
        &[&kind, &before],
    )
    .await
    .map_err(pg_error("remove the expired own events"))
}

/// Removes the events of `publication` that another key than `pubkeys` signed, with their sends. Returns their number.
pub async fn keep_keys(
    c: &impl GenericClient,
    publication: Publication,
    pubkeys: &[[u8; 32]],
) -> Result<u64, Error> {
    let pubkeys: Vec<&[u8]> = pubkeys.iter().map(|k| &k[..]).collect();
    c.execute(
        "DELETE FROM own_events WHERE publication = $1 AND pubkey <> ALL($2::bytea[])",
        &[&publication.as_str(), &pubkeys],
    )
    .await
    .map_err(pg_error("remove the own events of earlier keys"))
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

/// The condition that the event `o` is of the publication that runs: its key signed the announcement of the monitor,
/// which every monitor has (docs/spec/nip66.md#announcement). The kind 0 of the probe key is so none.
const OF_THE_MONITOR: &str = "o.publication = 'nip66' AND EXISTS (SELECT FROM own_events s \
                              WHERE s.pubkey = o.pubkey AND s.addr = '10166:' AND s.publication = 'nip66')";

/// The key that signs the events of the monitor; `None`: it has announced nothing.
pub async fn signer(c: &impl GenericClient) -> Result<Option<[u8; 32]>, Error> {
    let at = "read the key of the own events";
    c.query_opt(
        "SELECT pubkey FROM own_events WHERE publication = 'nip66' AND addr = '10166:' \
         ORDER BY created_at DESC LIMIT 1",
        &[],
    )
    .await
    .map_err(pg_error(at))?
    .map(|r| Ok(get::<Id>(&r, 0, at)?.0))
    .transpose()
}

/// Those of `pubkeys` that sign the events of the monitor.
pub async fn signers(c: &impl GenericClient, pubkeys: &[[u8; 32]]) -> Result<Vec<[u8; 32]>, Error> {
    let at = "read the keys of the own events";
    let pubkeys: Vec<&[u8]> = pubkeys.iter().map(|k| &k[..]).collect();
    c.query(
        "SELECT pubkey FROM own_events \
         WHERE publication = 'nip66' AND addr = '10166:' AND pubkey = ANY($1::bytea[])",
        &[&pubkeys],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| Ok(get::<Id>(r, 0, at)?.0))
    .collect()
}

/// Which events of the monitor a read wants; an empty list and `None` leave their field open.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    pub pubkeys: Vec<[u8; 32]>,
    pub ids: Vec<[u8; 32]>,
    pub kinds: Vec<i32>,
    pub addrs: Vec<String>,
    /// `created_at`, both inclusive.
    pub since: Option<i64>,
    pub until: Option<i64>,
    /// Only what comes after this `created_at` and id.
    pub after: Option<(i64, [u8; 32])>,
    pub limit: i64,
}

/// One of them: its address and its exact bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    pub addr: String,
    pub event: Vec<u8>,
}

/// The events of the monitor that `w` names, newest first, the lower id first in one second.
pub async fn wanted(c: &impl GenericClient, w: &Wanted) -> Result<Vec<Stored>, Error> {
    let at = "read the own events";
    let keys = |of: &[[u8; 32]]| -> Vec<Vec<u8>> { of.iter().map(|k| k.to_vec()).collect() };
    let (after_at, after_id) = w.after.map(|(at, id)| (at, id.to_vec())).unzip();
    c.query(
        &format!(
            "SELECT o.addr, o.event FROM own_events o WHERE {OF_THE_MONITOR} \
               AND (cardinality($1::bytea[]) = 0 OR o.pubkey = ANY($1)) \
               AND (cardinality($2::bytea[]) = 0 OR o.id = ANY($2)) \
               AND (cardinality($3::int[]) = 0 OR o.kind = ANY($3)) \
               AND (cardinality($4::text[]) = 0 OR o.addr = ANY($4)) \
               AND ($5::bigint IS NULL OR o.created_at >= $5) AND ($6::bigint IS NULL OR o.created_at <= $6) \
               AND ($7::bigint IS NULL OR o.created_at < $7 OR (o.created_at = $7 AND o.id > $8::bytea)) \
             ORDER BY o.created_at DESC, o.id LIMIT $9"
        ),
        &[
            &keys(&w.pubkeys),
            &keys(&w.ids),
            &w.kinds,
            &w.addrs,
            &w.since,
            &w.until,
            &after_at,
            &after_id,
            &w.limit,
        ],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        Ok(Stored {
            addr: get(r, 0, at)?,
            event: get(r, 1, at)?,
        })
    })
    .collect()
}

/// The version of an address that the table holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub pubkey: [u8; 32],
    pub addr: String,
    pub created_at: i64,
    pub id: [u8; 32],
}

/// The versions of the monitor at `addrs` of `pubkeys`; with no `addrs`, at every address.
pub async fn versions(
    c: &impl GenericClient,
    pubkeys: &[[u8; 32]],
    addrs: Option<&[String]>,
) -> Result<Vec<Version>, Error> {
    let at = "read the versions of the own events";
    let pubkeys: Vec<&[u8]> = pubkeys.iter().map(|k| &k[..]).collect();
    c.query(
        &format!(
            "SELECT o.pubkey, o.addr, o.created_at, o.id FROM own_events o \
             WHERE o.pubkey = ANY($1::bytea[]) AND ($2::text[] IS NULL OR o.addr = ANY($2)) AND {OF_THE_MONITOR}"
        ),
        &[&pubkeys, &addrs],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        Ok(Version {
            pubkey: get::<Id>(r, 0, at)?.0,
            addr: get(r, 1, at)?,
            created_at: get(r, 2, at)?,
            id: get::<Id>(r, 3, at)?.0,
        })
    })
    .collect()
}
