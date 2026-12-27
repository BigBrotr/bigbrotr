//! `own_events` and `own_event_send`: the events that this installation signs for the network, with their exact bytes,
//! and their delivery to each listed relay (docs/spec/nip66.md#own-events). The signer puts an event and its sends in
//! one statement; the deliverer reads the due sends and records each try. The caller decides the time of the next try
//! and which events expired.

use std::collections::HashMap;
use std::time::SystemTime;

use bigbrotr_core::Event;
use bigbrotr_core::url::canonical;
use serde::Deserialize;
use tokio_postgres::types::ToSql;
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

impl OwnEvent {
    /// The row of `event` at the address `addr` (`kind:d`), with its exact bytes.
    pub fn of(
        publication: Publication,
        event: &Event,
        addr: String,
        send_until: Option<SystemTime>,
    ) -> OwnEvent {
        OwnEvent {
            publication,
            pubkey: event.pubkey.0,
            addr,
            id: event.id.0,
            kind: i32::from(event.kind.0),
            // The times of this installation are far below the bound of the column.
            created_at: i64::try_from(event.created_at).unwrap_or(i64::MAX),
            event: event.to_json(),
            send_until,
        }
    }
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

/// Whether `event` names a relay by a secret path, in one of the tags in which an own event names a relay: the `d` of a
/// 30166, the `r` of a 10002, the `relay` of a 62.
fn names_secret(event: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Tags {
        tags: Vec<Vec<String>>,
    }
    let names = |tag: &Vec<String>| match tag.as_slice() {
        [name, url, ..] => {
            matches!(name.as_str(), "d" | "r" | "relay")
                && canonical(url).is_ok_and(|relay| relay.secret_path())
        }
        _ => false,
    };
    serde_json::from_slice::<Tags>(event).is_ok_and(|event| event.tags.iter().any(names))
}

/// Puts `e` as the one event of its key and address, with one send that is due now for each of `relays`. The event
/// that it replaces goes with its sends. False, and nothing changes, when the address already holds this event or a
/// newer one: relays keep the highest `created_at`, and of two equal ones the lowest id (NIP-01).
pub async fn put(c: &impl GenericClient, e: &OwnEvent, relays: &[String]) -> Result<bool, Error> {
    Ok(put_all(c, std::slice::from_ref(e), relays).await? == 1)
}

/// `put` of each of `events`, of which no two have one address, in one statement. Returns how many took their address.
/// It is the one way into the table, and takes no event that names a relay by a secret path: each event goes to every
/// listed relay and to every reader of the relay interface, and from there into any record.
pub async fn put_all(
    c: &impl GenericClient,
    events: &[OwnEvent],
    relays: &[String],
) -> Result<u64, Error> {
    if let Some(e) = events.iter().find(|e| names_secret(&e.event)) {
        return Err(Error::SecretNamed { kind: e.kind });
    }
    let column = |of: fn(&OwnEvent) -> &[u8]| -> Vec<&[u8]> { events.iter().map(of).collect() };
    let publications: Vec<&str> = events.iter().map(|e| e.publication.as_str()).collect();
    let (pubkeys, ids) = (column(|e| &e.pubkey), column(|e| &e.id));
    let bytes = column(|e| &e.event);
    let addrs: Vec<&str> = events.iter().map(|e| e.addr.as_str()).collect();
    let kinds: Vec<i32> = events.iter().map(|e| e.kind).collect();
    let times: Vec<i64> = events.iter().map(|e| e.created_at).collect();
    let ends: Vec<Option<SystemTime>> = events.iter().map(|e| e.send_until).collect();
    // `new` reads `old`, so the rows are locked before their ids change, and the sends that go are those of the old ids.
    // The foreign key is checked at the end of the statement, when they are gone.
    c.execute(
        "WITH e AS (SELECT * FROM unnest($1::text[], $2::bytea[], $3::text[], $4::bytea[], $5::integer[], \
                                         $6::bigint[], $7::bytea[], $8::timestamptz[]) \
                      AS e(publication, pubkey, addr, id, kind, created_at, event, send_until)), \
              old AS (SELECT o.pubkey, o.addr, o.id FROM own_events o JOIN e ON o.pubkey = e.pubkey AND o.addr = e.addr \
                      ORDER BY o.pubkey, o.addr FOR UPDATE OF o), \
              new AS (INSERT INTO own_events AS o (publication, pubkey, addr, id, kind, created_at, event, send_until) \
                        SELECT e.* FROM e, (SELECT count(*) FROM old) AS locked \
                      ON CONFLICT (pubkey, addr) DO UPDATE SET id = EXCLUDED.id, kind = EXCLUDED.kind, \
                        created_at = EXCLUDED.created_at, event = EXCLUDED.event, send_until = EXCLUDED.send_until, \
                        publication = EXCLUDED.publication \
                        WHERE EXCLUDED.created_at > o.created_at \
                           OR (EXCLUDED.created_at = o.created_at AND EXCLUDED.id < o.id) \
                      RETURNING pubkey, addr, id, publication, created_at), \
              gone AS (DELETE FROM own_event_send s USING old JOIN new USING (pubkey, addr) WHERE s.event = old.id), \
              sends AS (INSERT INTO own_event_send (event, relay_url, publication, created_at) \
                          SELECT DISTINCT new.id, u.relay, new.publication, new.created_at \
                          FROM new, unnest($9::text[]) AS u(relay)) \
              SELECT FROM new",
        &[
            &publications,
            &pubkeys,
            &addrs,
            &ids,
            &kinds,
            &times,
            &bytes,
            &ends,
            &relays,
        ],
    )
    .await
    .map_err(pg_error("put own events"))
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

/// The id, the `created_at` and the kind of the event at each of `addrs` of `pubkey` that has one, by address.
pub async fn held(
    c: &impl GenericClient,
    pubkey: &[u8; 32],
    addrs: &[String],
) -> Result<HashMap<String, Held>, Error> {
    let at = "read the ids of the own events";
    c.query(
        "SELECT addr, id, created_at, kind FROM own_events WHERE pubkey = $1 AND addr = ANY($2)",
        &[&&pubkey[..], &addrs],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        let held = Held {
            id: get::<Id>(r, 1, at)?.0,
            created_at: get(r, 2, at)?,
            kind: get(r, 3, at)?,
        };
        Ok((get(r, 0, at)?, held))
    })
    .collect()
}

/// What `held` says of a stored event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    pub id: [u8; 32],
    pub created_at: i64,
    pub kind: i32,
}

/// The keys of `publication` that still sign: those with an event whose sends have no end. The last events of a view
/// that ended have one (docs/spec/nip85.md#signing).
pub async fn signing_keys(
    c: &impl GenericClient,
    publication: Publication,
) -> Result<Vec<[u8; 32]>, Error> {
    let at = "read the keys of the own events";
    c.query(
        "SELECT DISTINCT pubkey FROM own_events WHERE publication = $1 AND send_until IS NULL ORDER BY pubkey",
        &[&publication.as_str()],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| get::<Id>(r, 0, at).map(|key| key.0))
    .collect()
}

/// Removes the events of `publication` that say an end, each when every relay that it goes to took it, or when its
/// `send_until` is past; one that goes to no relay stays until then. Returns their number.
pub async fn forget_ended(
    c: &impl GenericClient,
    publication: Publication,
    now: SystemTime,
) -> Result<u64, Error> {
    c.execute(
        "DELETE FROM own_events e WHERE publication = $1 AND send_until IS NOT NULL \
           AND (send_until <= $2 OR (EXISTS (SELECT FROM own_event_send s WHERE s.event = e.id) \
             AND NOT EXISTS (SELECT FROM own_event_send s WHERE s.event = e.id AND s.sent_at IS NULL)))",
        &[&publication.as_str(), &now],
    )
    .await
    .map_err(pg_error("remove the last events of ended views"))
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

/// Makes `relays` the relays of `publication`: each of its events gets a send that is due now to each of them that it has
/// none to, and the sends to any other relay that are not done go. The last events of an ended view, which each go to
/// the relays of their time, get no new one. Returns how many came and how many went.
pub async fn route(
    c: &impl GenericClient,
    publication: Publication,
    relays: &[String],
) -> Result<(u64, u64), Error> {
    let at = "bring the sends of a publication to its relays";
    let gone = c
        .execute(
            "DELETE FROM own_event_send WHERE publication = $1 AND sent_at IS NULL AND relay_url <> ALL($2)",
            &[&publication.as_str(), &relays],
        )
        .await
        .map_err(pg_error(at))?;
    let came = c
        .execute(
            "INSERT INTO own_event_send (event, relay_url, publication, created_at) \
               SELECT DISTINCT e.id, u.relay, e.publication, e.created_at \
               FROM own_events e, unnest($2::text[]) AS u(relay) \
               WHERE e.publication = $1 AND e.send_until IS NULL \
             ON CONFLICT DO NOTHING",
            &[&publication.as_str(), &relays],
        )
        .await
        .map_err(pg_error(at))?;
    Ok((came, gone))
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

/// The sends of the NIP-66 publication to one relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelaySends {
    pub relay_url: String,
    /// Answered `OK true`.
    pub taken: u64,
    /// Tried, and the relay does not have the event.
    pub refused: u64,
    /// Not tried yet.
    pub untried: u64,
    /// The last answer to the most of `refused`.
    pub answer: Option<String>,
    /// The first next try of `refused`.
    pub next_try_at: Option<SystemTime>,
}

/// The `RelaySends` at `now` of each relay that has one, the most refused first. A send waits by the rule of `counts`.
pub async fn by_relay(c: &impl GenericClient, now: SystemTime) -> Result<Vec<RelaySends>, Error> {
    let at = "count the sends of the own events by relay";
    c.query(
        "WITH s AS (SELECT s.*, s.sent_at IS NULL AND (e.send_until IS NULL OR e.send_until > $1) AS waits \
                    FROM own_event_send s JOIN own_events e ON e.id = s.event WHERE e.publication = $2) \
         SELECT relay_url, count(*) FILTER (WHERE sent_at IS NOT NULL), \
           count(*) FILTER (WHERE waits AND attempts > 0) AS refused, count(*) FILTER (WHERE waits AND attempts = 0), \
           mode() WITHIN GROUP (ORDER BY answer) FILTER (WHERE waits AND attempts > 0), \
           min(next_try_at) FILTER (WHERE waits AND attempts > 0) \
         FROM s GROUP BY relay_url ORDER BY refused DESC, relay_url COLLATE \"C\"",
        &[&now, &Publication::Nip66.as_str()],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        let n = |i| get::<i64>(r, i, at).map(|n| u64::try_from(n).unwrap_or(0));
        Ok(RelaySends {
            relay_url: get(r, 0, at)?,
            taken: n(1)?,
            refused: n(2)?,
            untried: n(3)?,
            answer: get(r, 4, at)?,
            next_try_at: get(r, 5, at)?,
        })
    })
    .collect()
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

/// The condition that the event `o` is of a publication of `$1`, the names of those that run. Of the monitor only what
/// the key of its announcement signed, which every monitor has (docs/spec/nip66.md#announcement): the kind 0 of the
/// probe key is so none.
const RUNS: &str = "o.publication = ANY($1::text[]) AND (o.publication <> 'nip66' OR EXISTS (SELECT FROM own_events s \
                    WHERE s.pubkey = o.pubkey AND s.addr = '10166:' AND s.publication = 'nip66'))";

/// The names of `publications`.
fn names(publications: &[Publication]) -> Vec<&'static str> {
    publications.iter().map(|p| p.as_str()).collect()
}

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

/// Whether the table holds an event of `publication`.
pub async fn has(c: &impl GenericClient, publication: Publication) -> Result<bool, Error> {
    let at = "look for the events of a publication";
    let row = c
        .query_one(
            "SELECT EXISTS (SELECT FROM own_events WHERE publication = $1)",
            &[&publication.as_str()],
        )
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// Those of `pubkeys` that sign for `publication`: a key signs for one alone (docs/spec/security.md#secrets).
pub async fn signers_of(
    c: &impl GenericClient,
    publication: Publication,
    pubkeys: &[[u8; 32]],
) -> Result<Vec<[u8; 32]>, Error> {
    let at = "read the keys of the own events";
    let pubkeys: Vec<&[u8]> = pubkeys.iter().map(|k| &k[..]).collect();
    c.query(
        &format!(
            "SELECT o.pubkey FROM unnest($2::bytea[]) AS k(key) CROSS JOIN LATERAL \
               (SELECT pubkey, publication FROM own_events WHERE pubkey = k.key LIMIT 1) AS o WHERE {RUNS}"
        ),
        &[&names(&[publication]), &pubkeys],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| Ok(get::<Id>(r, 0, at)?.0))
    .collect()
}

/// Which own events a read wants; an empty list and `None` leave their field open.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    /// Those of these publications alone.
    pub publications: Vec<Publication>,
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

/// One of them: its publication, its address and its exact bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    pub publication: Publication,
    pub addr: String,
    pub event: Vec<u8>,
}

impl Wanted {
    /// The conditions on `own_events o`, whose parameters `$1` to `$9` are those of `with`.
    fn conditions() -> String {
        format!(
            "{RUNS} \
               AND (cardinality($3::bytea[]) = 0 OR o.id = ANY($3)) \
               AND (cardinality($4::int[]) = 0 OR o.kind = ANY($4)) \
               AND (cardinality($5::text[]) = 0 OR o.addr = ANY($5)) \
               AND ($6::bigint IS NULL OR -o.created_at <= -$6) AND ($7::bigint IS NULL OR -o.created_at >= -$7) \
               AND ($8::bigint IS NULL OR (-o.created_at, o.id) > (-$8, $9::bytea))"
        )
    }

    /// The rows of `sql`, whose parameter `$10` is `limit` where there is one.
    async fn with(
        &self,
        c: &impl GenericClient,
        sql: &str,
        limit: Option<i64>,
    ) -> Result<Vec<Row>, Error> {
        let keys = |of: &[[u8; 32]]| -> Vec<Vec<u8>> { of.iter().map(|k| k.to_vec()).collect() };
        let (after_at, after_id) = self.after.map(|(at, id)| (at, id.to_vec())).unzip();
        let publications = names(&self.publications);
        let (pubkeys, ids) = (keys(&self.pubkeys), keys(&self.ids));
        let mut with: Vec<&(dyn ToSql + Sync)> = vec![
            &publications,
            &pubkeys,
            &ids,
            &self.kinds,
            &self.addrs,
            &self.since,
            &self.until,
            &after_at,
            &after_id,
        ];
        if let Some(limit) = &limit {
            with.push(limit);
        }
        let rows = c.query(sql, &with).await;
        rows.map_err(pg_error("read the own events"))
    }

    /// The `columns` of the rows that it names, newest first, the lower id first in one second. With `pubkeys` each key is
    /// one range of the index `own_events_newest`, whose order is this one: a page costs its rows, however many the key has
    /// signed.
    async fn page(&self, c: &impl GenericClient, columns: &str) -> Result<Vec<Row>, Error> {
        const NEWEST: &str = "ORDER BY -o.created_at, o.id LIMIT $10";
        let of = format!("FROM own_events o WHERE {}", Wanted::conditions());
        let sql = match self.pubkeys.is_empty() {
            // `$2` has a place in each form
            true => format!("SELECT {columns} {of} AND cardinality($2::bytea[]) = 0 {NEWEST}"),
            false => format!(
                "SELECT {columns} FROM unnest($2::bytea[]) AS k(key) CROSS JOIN LATERAL \
                   (SELECT o.* {of} AND o.pubkey = k.key {NEWEST}) AS o {NEWEST}"
            ),
        };
        self.with(c, &sql, Some(self.limit)).await
    }
}

/// The own events that `w` names, in the order of an answer.
pub async fn wanted(c: &impl GenericClient, w: &Wanted) -> Result<Vec<Stored>, Error> {
    let at = "read the own events";
    let rows = w.page(c, "o.publication, o.addr, o.event").await?;
    rows.iter()
        .map(|r| {
            Ok(Stored {
                publication: get(r, 0, at)?,
                addr: get(r, 1, at)?,
                event: get(r, 2, at)?,
            })
        })
        .collect()
}

/// The `created_at` and the id of the same events.
pub async fn wanted_keys(
    c: &impl GenericClient,
    w: &Wanted,
) -> Result<Vec<(i64, [u8; 32])>, Error> {
    let at = "read the ids of the own events";
    let rows = w.page(c, "o.created_at, o.id").await?;
    rows.iter()
        .map(|r| Ok((get(r, 0, at)?, get::<Id>(r, 1, at)?.0)))
        .collect()
}

/// The number of the own events of its `pubkeys` that `w` names, whatever its `limit`.
pub async fn wanted_count(c: &impl GenericClient, w: &Wanted) -> Result<u64, Error> {
    let at = "count the own events";
    let sql = format!(
        "SELECT count(*) FROM own_events o WHERE o.pubkey = ANY($2::bytea[]) AND {}",
        Wanted::conditions()
    );
    let rows = w.with(c, &sql, None).await?;
    let n: Option<i64> = rows.first().map(|r| get(r, 0, at)).transpose()?;
    Ok(n.map_or(0, i64::unsigned_abs))
}

/// The version of an address that the table holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub pubkey: [u8; 32],
    pub addr: String,
    pub created_at: i64,
    pub id: [u8; 32],
}

/// The versions of `publications` at `addrs` of `pubkeys`; with no `addrs`, at every address.
pub async fn versions(
    c: &impl GenericClient,
    publications: &[Publication],
    pubkeys: &[[u8; 32]],
    addrs: Option<&[String]>,
) -> Result<Vec<Version>, Error> {
    let at = "read the versions of the own events";
    let pubkeys: Vec<&[u8]> = pubkeys.iter().map(|k| &k[..]).collect();
    c.query(
        &format!(
            "SELECT o.pubkey, o.addr, o.created_at, o.id FROM own_events o \
             WHERE o.pubkey = ANY($2::bytea[]) AND ($3::text[] IS NULL OR o.addr = ANY($3)) AND {RUNS}"
        ),
        &[&names(publications), &pubkeys, &addrs],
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

/// The keys that signed an own event, of every publication.
pub async fn signers(c: &impl GenericClient) -> Result<Vec<[u8; 32]>, Error> {
    let at = "read the keys of the own events";
    let rows = c
        .query(
            "SELECT DISTINCT pubkey FROM own_events ORDER BY pubkey",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| get::<Id>(r, 0, at).map(|id| id.0))
        .collect()
}
