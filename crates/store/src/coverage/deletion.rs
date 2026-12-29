//! The targets of the deletion requests that a relay gave: the pool of the spot check "deletion"
//! (docs/spec/collect.md#spot-checks). What a request names is the rule of the table `deletion`
//! (docs/spec/statistics.md#deletion, docs/spec/data.md#current-state), read here from the record: the table holds no
//! request and no time of its first sighting on a relay.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::SystemTime;

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, EventId, Kind, RelayId, unix_ms};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::TARGETS_TO;
use crate::writer::unseen;
use crate::{Error, Store, ch_error};

/// The kind of a request to vanish (NIP-62).
const VANISH: u16 = 62;
/// The `relay` tag of a request to vanish that is for every relay.
const ALL_RELAYS: &str = "ALL_RELAYS";

/// An event that a relay held when it first gave a deletion request of the author of the event that names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub id: EventId,
    pub kind: Kind,
    pub created_at: u64,
}

/// A kind 5 or kind 62 that a relay gave, and when, in Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Given {
    pub created_at: u64,
    pub id: EventId,
    pub at_ms: i64,
}

/// What the record says of the deletion requests that came before a process (`Store::deletion_requests`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GivenBefore {
    /// Of each relay, the time up to which a session asked the targets, Unix milliseconds. A relay with no such session is
    /// not in it.
    pub asked: HashMap<RelayId, i64>,
    /// Of each relay, its requests after that time, those that are old (`is_old`) apart, in the order of their `place`.
    pub requests: HashMap<(RelayId, bool), Vec<Given>>,
}

/// A request older than this when its relay gave it is old (start value): the recent window of a revisit.
const OLD_S: i64 = 2 * 86_400;

/// Whether the request of `created_at` was old when it came at `at_ms`. A walk down the past gives a request before the
/// older event that it names, so most of these name nothing that the relay held then.
pub fn is_old(created_at: u64, at_ms: i64) -> bool {
    let created = i64::try_from(created_at).unwrap_or(i64::MAX);
    created.saturating_add(OLD_S).saturating_mul(1_000) < at_ms
}

/// The place of the request `id` in the order of the samples of deletion requests, which no relay can guess. The record
/// is read in the same order (`Store::deletion_requests`).
pub fn place(seed: u64, id: &EventId) -> u64 {
    let mut hash = Sha256::new();
    hash.update(seed.to_be_bytes());
    hash.update(id.0);
    let hash: [u8; 32] = hash.finalize().into();
    hash[..8].iter().fold(0, |n, b| n << 8 | u64::from(*b))
}

/// A row of `Store::deletion_requests`.
#[derive(clickhouse::Row, Deserialize)]
struct GivenRow {
    relay: u32,
    old: bool,
    created_at: u64,
    id: [u8; 32],
    at_ms: i64,
}

/// A kind 5 or kind 62 of the record, with the time of its first sighting on the relay.
#[derive(clickhouse::Row, Deserialize)]
struct Request {
    created_at: u64,
    id: [u8; 32],
    request_kind: u16,
    at_ms: i64,
    /// The first 4 bytes of its author, in hex; empty: `id_index` has no row of it.
    author: String,
}

/// `Request` as a statement holds it: its `created_at`, id in hex, and first sighting.
type Asked = (u64, String, i64);

impl Request {
    fn asked(&self) -> Asked {
        (self.created_at, hex::encode(self.id), self.at_ms)
    }
}

/// The rows of `events` that can be `requests`, by the start of its key. Without the author of one the read goes through
/// every request of its months.
fn by_author(requests: &[Request]) -> String {
    let of: BTreeSet<String> = requests
        .iter()
        .map(|r| match r.author.as_str() {
            "" => format!("kind = {}", r.request_kind),
            author => format!(
                "(kind = {} AND startsWith(pubkey, unhex('{author}')))",
                r.request_kind
            ),
        })
        .collect();
    of.into_iter().collect::<Vec<_>>().join(" OR ")
}

/// The values of the `relay` tags of a kind 62.
#[derive(clickhouse::Row, Deserialize)]
struct Relays {
    id: [u8; 32],
    named: Vec<String>,
}

#[derive(clickhouse::Row, Deserialize)]
struct TargetRow {
    id: [u8; 32],
    target_kind: u16,
    created_at: u64,
}

#[derive(clickhouse::Row, Deserialize)]
struct IdRow {
    id: [u8; 32],
}

/// The addresses that the relay map counts as one relay, and their URLs.
pub(super) struct Addresses {
    ids: Vec<u32>,
    pub(super) urls: HashSet<String>,
}

/// The events that the requests of the first parameter name and that the relay held at their first sighting there.
///
/// Each read is by a key: a request by its kind and the start of its author (`by_author`); an `e` target through `id_index`
/// and the whole key of `events`, with the author of the request; the versions of an `a` target by the kind and the
/// author; the events of the author of a kind 62 through `by_author`; the sightings and the transitions of a target by
/// `(created_at, id)`. `requests` and `targets` are arrays, so that the engine reads each once: it runs a subquery with
/// a name again at each use. `marks` and the last two conditions of `HAVING` are the removal in force of
/// docs/spec/data.md#presence at the first sighting `at` of the request: of two marks at one time, a sighting is after
/// a removal and a removal after a `back`. A removal has its place at the start of its session, a `back` at the end, and
/// neither is `known` before the end (docs/spec/data.md#two-times): the relay can have dropped the target for a request
/// that came while the audit ran. Mark 3 is a sighting behind AUTH: an anonymous horizon takes no event that has no other
/// one. The statement needs about 12 MB for each thread, and is not faster with one for each core of a
/// host of 28 (measured: 1 M events, 10 M sightings), so it takes 4.
const TARGETS: &str = "
WITH
  ? AS asked,
  ? AS addresses,
  ? AS restricted,
  ? AS closed,
  (SELECT groupArray((author, until, at, vanish, ids, coordinates)) FROM (
     SELECT e.pubkey AS author, e.created_at AS until, any(q.at) AS at, e.kind = 62 AS vanish,
            if(vanish, [], argMax(e.tags, e.ver)) AS its_tags,
            arrayMap(t -> toFixedString(unhex(t[2]), 32),
                     arrayFilter(t -> t[1] = 'e' AND match(t[2], '^[0-9a-f]{64}$'), its_tags)) AS ids,
            arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'a', its_tags)) AS coordinates
     FROM events AS e
     INNER JOIN (SELECT a.1 AS created_at, toFixedString(unhex(a.2), 32) AS id, a.3 AS at
                 FROM (SELECT arrayJoin(asked) AS a)) AS q ON q.created_at = e.created_at AND q.id = e.id
     WHERE ({requests})
       AND (e.created_at, e.id) IN (SELECT a.1, toFixedString(unhex(a.2), 32) FROM (SELECT arrayJoin(asked) AS a))
     GROUP BY e.kind, e.pubkey, e.created_at, e.id)) AS requests,
  (SELECT groupArray((toUnixTimestamp64Milli(at), t_from, t_min, skipped, access = 'auth', toUnixTimestamp64Milli(ended)))
   FROM retention WHERE relay IN addresses) AS horizons,
  by_id AS (
    SELECT DISTINCT r.1 AS author, r.3 AS at, arrayJoin(r.5) AS id, toFixedString(substring(id, 1, 8), 8) AS id8
    FROM (SELECT arrayJoin(requests) AS r)),
  named_ids AS (
    SELECT i.kind AS kind, n.author AS pubkey, i.created_at AS created_at, n.id AS id, n.at AS at
    FROM by_id AS n
    INNER JOIN (SELECT DISTINCT id8, kind, created_at FROM id_index WHERE id8 IN (SELECT id8 FROM by_id)) AS i
            ON i.id8 = n.id8
    WHERE i.kind NOT IN (5, 62)),
  by_coordinate AS (
    SELECT DISTINCT r.1 AS author, r.2 AS until, r.3 AS at, arrayJoin(r.6) AS coordinate,
           toUInt16OrNull(substringIndex(coordinate, ':', 1)) AS kind
    FROM (SELECT arrayJoin(requests) AS r)),
  by_vanish AS (
    SELECT DISTINCT r.1 AS author, r.2 AS until, r.3 AS at, toFixedString(substring(author, 1, 8), 8) AS pk8
    FROM (SELECT arrayJoin(requests) AS r) WHERE r.4),
  named AS (
    SELECT kind, created_at, id, at FROM named_ids
    WHERE (kind, pubkey, created_at, id) IN (
      SELECT kind, pubkey, created_at, id FROM events
      WHERE (kind, pubkey, created_at, id) IN (SELECT kind, pubkey, created_at, id FROM named_ids))
    UNION DISTINCT
    SELECT e.kind, e.created_at, e.id, c.at
    FROM (SELECT DISTINCT kind, pubkey, created_at, id,
                 concat(toString(kind), ':', lower(hex(pubkey)), ':',
                        if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')) AS coordinate
          FROM events
          WHERE (kind, pubkey) IN (
            SELECT assumeNotNull(kind), author FROM by_coordinate
            WHERE kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999)) AS e
    INNER JOIN by_coordinate AS c ON c.author = e.pubkey AND c.coordinate = e.coordinate
    WHERE e.created_at <= c.until
    UNION DISTINCT
    SELECT e.kind, e.created_at, e.id, v.at
    FROM (SELECT DISTINCT kind, pubkey, created_at, id FROM events
          WHERE (kind, pubkey, created_at) IN (
            SELECT a.kind, v.author, a.created_at
            FROM (SELECT pk8, created_at, kind FROM by_author WHERE pk8 IN (SELECT pk8 FROM by_vanish)) AS a
            INNER JOIN by_vanish AS v ON v.pk8 = a.pk8
            WHERE a.created_at <= v.until)) AS e
    INNER JOIN by_vanish AS v ON v.author = e.pubkey
    WHERE e.created_at <= v.until),
  (SELECT groupArray((created_at, id, kind, at)) FROM named WHERE kind NOT IN restricted) AS targets,
  marks AS (
    SELECT created_at, id, toUnixTimestamp64Milli(min(first_seen)) AS at, at AS known,
           if(endsWith(toString(method), '_auth'), 3, 2) AS mark
    FROM sightings
    WHERE (created_at, id) IN (SELECT t.1, t.2 FROM (SELECT arrayJoin(targets) AS t))
      AND relay IN addresses AND src = 0 AND NOT has(closed, toInt8(method))
    GROUP BY created_at, id, relay, method
    UNION ALL
    SELECT created_at, id, toUnixTimestamp64Milli(if(state = 'gone', t.at, ended)), toUnixTimestamp64Milli(ended),
           if(state = 'gone', 1, 0) FROM transitions AS t
    WHERE (created_at, id) IN (SELECT t.1, t.2 FROM (SELECT arrayJoin(targets) AS t)) AND relay IN addresses)
SELECT id, any(kind) AS target_kind, created_at
FROM (
  SELECT t.created_at AS created_at, t.id AS id, t.at AS asked_at, t.kind AS kind, max((m.at, m.mark)) AS last,
         countIf(m.mark = 2) > 0 AS open,
         arrayMax(h -> if(h.6 <= asked_at AND h.2 <= created_at AND created_at < h.3 AND (h.5 OR open)
                          AND NOT arrayExists(k -> k.1 <= t.kind AND t.kind <= k.2, h.4), h.1, 0), horizons) AS horizon
  FROM (SELECT x.1 AS created_at, x.2 AS id, x.3 AS kind, x.4 AS at FROM (SELECT arrayJoin(targets) AS x)) AS t
  INNER JOIN marks AS m ON m.created_at = t.created_at AND m.id = t.id
  WHERE m.known <= t.at
  GROUP BY t.created_at, t.id, t.at, t.kind
  HAVING countIf(m.mark >= 2 AND m.at < asked_at) > 0 AND last.2 != 1 AND (horizon, 1) < last)
GROUP BY created_at, id
ORDER BY sipHash64(id, toUInt64(?)), id LIMIT ?
SETTINGS max_threads = 4";

impl Store {
    /// The deletion requests (kinds 5 and 62) that every relay gave since `oldest`, for a process that starts: of each relay
    /// the `most` old ones and the `most` others (`is_old`) with the lowest `place` under `seed` whose sighting is after its
    /// `GivenBefore::asked`. That time is what the newest session says that asked targets (`TARGETS_TO`); one after `before`
    /// is of a clock that was ahead, and counts for nothing. A relay gets the requests of every address that the relay
    /// map counts as it, as in `deletion_targets`. One request can be there twice, from two methods or two addresses, and
    /// one that a sighting before `oldest` has too: `deletion_targets` leaves that out.
    ///
    /// The requests are found by their insert day (the skip index `ins_mm` of `sightings`), so this read goes through every
    /// sighting of these days, whatever the number of relays: it is for the start of a process, and never for a session.
    /// Each thread holds the lowest places of each relay, so it takes 4.
    pub async fn deletion_requests(
        &self,
        (oldest, before): (SystemTime, SystemTime),
        (most, seed): (u32, u64),
    ) -> Result<GivenBefore, Error> {
        let (oldest_ms, before_ms) = (unix_ms(oldest), unix_ms(before));
        // The note comes with the final row alone, so no row before it has to go (`FINAL`).
        let last = format!(
            "SELECT relay, max({TARGETS_TO}) AS asked_ms FROM sessions \
             WHERE method IN ('req', 'neg') AND started >= fromUnixTimestamp64Milli({oldest_ms}) \
               AND {TARGETS_TO} BETWEEN 1 AND {before_ms} \
             GROUP BY relay"
        );
        let asked: Vec<(u32, i64)> = self
            .clickhouse()
            .query(&last)
            .fetch_all()
            .await
            .map_err(ch_error("read up to when targets were asked"))?;
        let rows: Vec<GivenRow> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay, old, r.2 AS created_at, r.3 AS id, r.4 AS at_ms FROM ( \
                   SELECT address AS relay, old, arrayJoin(groupArraySorted({most})(( \
                     reinterpretAsUInt64(reverse(substring(SHA256(concat(unhex('{seed:016x}'), id)), 1, 8))), \
                     created_at, id, at_ms))) AS r \
                   FROM ( \
                     SELECT s.created_at AS created_at, s.id AS id, toUnixTimestamp64Milli(s.first_seen) AS at_ms, \
                            (toInt64(least(s.created_at, 4294967295)) + {OLD_S}) * 1000 < at_ms AS old, \
                            arrayJoin(if(empty(m.addresses), [s.relay], m.addresses)) AS address \
                     FROM sightings AS s \
                     LEFT JOIN ( \
                       SELECT arrayJoin(addresses) AS relay, addresses FROM ( \
                         SELECT arrayDistinct(arrayPushBack(groupArray(toUInt32(relay)), canonical)) AS addresses \
                         FROM canon GROUP BY canonical)) AS m ON m.relay = s.relay \
                     WHERE s.ins >= toUInt16(greatest(intDiv({oldest_ms}, 86400000), 0)) AND s.kind IN (5, 62) \
                       AND s.src = 0) AS given \
                   LEFT JOIN ({last}) AS l ON l.relay = given.address \
                   WHERE at_ms > greatest(l.asked_ms, toInt64({oldest_ms})) \
                   GROUP BY address, old) \
                 ORDER BY relay, old, r SETTINGS max_threads = 4"
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the deletion requests before the start"))?;
        let mut requests: HashMap<(RelayId, bool), Vec<Given>> = HashMap::new();
        for row in rows {
            let of = (RelayId(row.relay), row.old);
            requests.entry(of).or_default().push(Given {
                created_at: row.created_at,
                id: EventId(row.id),
                at_ms: row.at_ms,
            });
        }
        let asked = asked.into_iter().map(|(relay, at)| (RelayId(relay), at));
        Ok(GivenBefore {
            asked: asked.collect(),
            requests,
        })
    }

    /// The events that the deletion requests `given` (kinds 5 and 62, by `created_at` and id) name, and that `relay` held
    /// when it first gave the request: a sighting of the event there before it, and no removal in force then
    /// (docs/spec/data.md#presence). A request that `relay` first gave at or before `from` is a repeat, and names nothing.
    /// At most `limit`, in the order of a hash of the id under `seed`, so the cut is one that the relay cannot guess, as
    /// in `held_elsewhere`. The sightings are those that this installation made (`src = 0`) on every address that the relay
    /// map counts as the relay, and that a session of `access` sees: one with no key would take what the relay gave
    /// behind AUTH alone for deleted.
    ///
    /// Only events of the author of the request: the event of an `e` tag, the versions of an `a` coordinate at or
    /// before the request, and, for a kind 62 that names an address of the relay or `ALL_RELAYS`, the events of the
    /// author at or before it. No kind 5 and no kind 62 by an `e` tag: a kind 5 has no effect on a deletion
    /// (docs/spec/data.md#current-state) nor on a request to vanish (NIP-62). No kind of the restricted set, which no
    /// sample asks (docs/spec/collect.md#restricted, rule 1).
    ///
    /// Every read is by a key, so it costs what `given` holds, not what the installation does; only a request whose row
    /// `id_index` lacks costs a read of every request of its months. While `id_index` or `by_author` is built again, a target
    /// whose row it lacks is not in the answer. A statement holds about
    /// 100 B of each request, and the engine takes 256 KiB of one (`max_query_size`).
    pub async fn deletion_targets(
        &self,
        relay: RelayId,
        given: &[(u64, EventId)],
        from: SystemTime,
        (limit, seed): (u32, u64),
        access: Access,
    ) -> Result<Vec<Target>, Error> {
        if given.is_empty() {
            return Ok(Vec::new());
        }
        let addresses = self.addresses(relay).await?;
        let mut requests = self.requests(&addresses.ids, given, unix_ms(from)).await?;
        let scoped = self.scoped(&requests, &addresses.urls).await?;
        requests.retain(|r| r.request_kind != VANISH || scoped.contains(&r.id));
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<TargetRow> = self
            .clickhouse()
            .query(&TARGETS.replace("{requests}", &by_author(&requests)))
            .bind(requests.iter().map(Request::asked).collect::<Vec<Asked>>())
            .bind(&addresses.ids)
            .bind(RESTRICTED.map(|k| k.0))
            .bind(unseen(access))
            .bind(seed)
            .bind(limit)
            .fetch_all()
            .await
            .map_err(ch_error("read the targets of the deletion requests"))?;
        let targets = rows.into_iter().map(|r| Target {
            id: EventId(r.id),
            kind: Kind(r.target_kind),
            created_at: r.created_at,
        });
        Ok(targets.collect())
    }

    /// The targets of deletion requests with a `created_at` in `[from, to)` that `relay` served by id at the last check
    /// that it answered. Some relays leave a deleted event out of their lists and serve it still, so of such a target only
    /// a new check tells whether it is gone (docs/spec/collect.md#spot-checks, "Deleted targets").
    pub async fn served_targets(
        &self,
        relay: RelayId,
        (from, to): (u64, u64),
    ) -> Result<HashSet<EventId>, Error> {
        let rows: Vec<IdRow> = self
            .clickhouse()
            .query(
                "SELECT id FROM samples \
                 WHERE relay = ? AND claim = 'deleted_target' AND outcome != 'not_checkable' \
                   AND created_at >= ? AND created_at < ? \
                 GROUP BY id HAVING argMax(outcome, asked_at) = 'served'",
            )
            .bind(relay.0)
            .bind(from)
            .bind(to)
            .fetch_all()
            .await
            .map_err(ch_error("read the deleted events that a relay serves"))?;
        Ok(rows.into_iter().map(|row| EventId(row.id)).collect())
    }

    /// The addresses of the relay that the loaded relay map counts `relay` as (docs/spec/data.md#canonical). The map is
    /// read as a table: the user `collect` has no `dictGet`.
    pub(super) async fn addresses(&self, relay: RelayId) -> Result<Addresses, Error> {
        let rows: Vec<(u32, String)> = self
            .clickhouse()
            .query(
                "WITH (SELECT any(canonical) FROM canon WHERE relay = ?) AS mapped, \
                   if(mapped = 0, toUInt32(?), mapped) AS main \
                 SELECT DISTINCT id, url FROM relays \
                 WHERE id = main OR id IN (SELECT toUInt32(relay) FROM canon WHERE canonical = main)",
            )
            .bind(relay.0)
            .bind(relay.0)
            .fetch_all()
            .await
            .map_err(ch_error("read the addresses of a relay"))?;
        let mut ids: Vec<u32> = rows.iter().map(|(id, _)| *id).chain([relay.0]).collect();
        ids.sort_unstable();
        ids.dedup();
        Ok(Addresses {
            ids,
            urls: rows.into_iter().map(|(_, url)| url).collect(),
        })
    }

    /// Those of `given` whose first sighting on `addresses`, by any method, is after `from_ms`.
    async fn requests(
        &self,
        addresses: &[u32],
        given: &[(u64, EventId)],
        from_ms: i64,
    ) -> Result<Vec<Request>, Error> {
        let given: Vec<(u64, String)> = given
            .iter()
            .map(|(created_at, id)| (*created_at, hex::encode(id.0)))
            .collect();
        self.clickhouse()
            .query(
                "WITH ? AS given, ? AS addresses \
                 SELECT q.created_at AS created_at, q.id AS id, q.request_kind AS request_kind, q.at_ms AS at_ms, \
                        if(i.is_there = 1, lower(hex(i.pk4)), '') AS author \
                 FROM ( \
                   SELECT created_at, id, any(kind) AS request_kind, toUnixTimestamp64Milli(min(first_seen)) AS at_ms \
                   FROM sightings \
                   WHERE relay IN addresses AND src = 0 AND (created_at, id) IN ( \
                     SELECT g.1, toFixedString(unhex(g.2), 32) FROM (SELECT arrayJoin(given) AS g)) \
                   GROUP BY created_at, id HAVING at_ms > ?) AS q \
                 LEFT JOIN ( \
                   SELECT DISTINCT id8, created_at, kind, pk4, 1 AS is_there FROM id_index \
                   WHERE kind IN (5, 62) AND id8 IN ( \
                     SELECT toFixedString(unhex(substring(g.2, 1, 16)), 8) FROM (SELECT arrayJoin(given) AS g))) AS i \
                   ON i.id8 = toFixedString(substring(q.id, 1, 8), 8) AND i.created_at = q.created_at \
                      AND i.kind = q.request_kind \
                 ORDER BY created_at, id",
            )
            .bind(given)
            .bind(addresses)
            .bind(from_ms)
            .fetch_all()
            .await
            .map_err(ch_error("read the deletion requests of a relay"))
    }

    /// The kind 62 of `requests` that name `ALL_RELAYS` or a relay of `urls`, each `relay` tag in its canonical form,
    /// as the day job reads them for `deletion`. One with no `relay` tag is for no relay.
    async fn scoped(
        &self,
        requests: &[Request],
        urls: &HashSet<String>,
    ) -> Result<HashSet<[u8; 32]>, Error> {
        let vanish = requests.iter().filter(|r| r.request_kind == VANISH);
        let asked: Vec<Asked> = vanish.map(Request::asked).collect();
        if asked.is_empty() {
            return Ok(HashSet::new());
        }
        let rows: Vec<Relays> = self
            .clickhouse()
            .query(&format!(
                "WITH ? AS asked \
                 SELECT id, arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'relay', argMax(tags, ver))) AS named \
                 FROM events \
                 WHERE kind = {VANISH} AND ({}) AND (created_at, id) IN ( \
                   SELECT a.1, toFixedString(unhex(a.2), 32) FROM (SELECT arrayJoin(asked) AS a)) \
                 GROUP BY kind, pubkey, created_at, id",
                by_author(requests)
            ))
            .bind(asked)
            .fetch_all()
            .await
            .map_err(ch_error("read the relays of the requests to vanish"))?;
        let names = |tag: &String| {
            tag == ALL_RELAYS || canonical(tag).is_ok_and(|url| urls.contains(url.as_str()))
        };
        let named = rows.into_iter().filter(|r| r.named.iter().any(names));
        Ok(named.map(|r| r.id).collect())
    }
}
