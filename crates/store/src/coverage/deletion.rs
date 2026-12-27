//! The targets of the deletion requests that a relay gave: the pool of the spot check "deletion"
//! (docs/spec/collect.md#spot-checks). What a request names is the rule of the table `deletion`
//! (docs/spec/statistics.md#deletion, docs/spec/data.md#current-state), read here from the record: the table holds no
//! request and no time of its first sighting on a relay.

use std::collections::{BTreeMap, HashSet};
use std::time::SystemTime;

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, EventId, Kind, RelayId, unix_ms};
use serde::Deserialize;

use crate::writer::unseen;
use crate::{Error, Store, ch_error};

/// The requests of one statement: about 100 B of its text each, under the 256 KiB of `max_query_size`.
const REQUESTS: usize = 1_000;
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

/// A kind 5 or kind 62 of the record, with the time of its first sighting on the relay.
#[derive(clickhouse::Row, Deserialize)]
struct Request {
    created_at: u64,
    id: [u8; 32],
    request_kind: u16,
    at_ms: i64,
}

/// `Request` as a statement holds it: its `created_at`, id in hex, and first sighting.
type Asked = (u64, String, i64);

impl Request {
    fn asked(&self) -> Asked {
        (self.created_at, hex::encode(self.id), self.at_ms)
    }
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
    place: u64,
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
/// Each read is by a key: a request by the kinds 5 and 62 in the months of `asked`; an `e` target through `id_index`
/// and the whole key of `events`, with the author of the request; the versions of an `a` target by the kind and the
/// author; the events of the author of a kind 62 through `by_author`; the sightings and the transitions of a target by
/// `(created_at, id)`. `requests` and `targets` are arrays, so that the engine reads each once: it runs a subquery with
/// a name again at each use. `marks` and the last two conditions of `HAVING` are the removal in force of
/// docs/spec/data.md#presence at the first sighting `at` of the request: of two marks at one time, a sighting is after
/// a removal and a removal after a `back`. Mark 3 is a sighting behind AUTH: an anonymous horizon takes no event that
/// has no other one. The statement needs about 12 MB for each thread, and is not faster with one for each core of a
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
     WHERE e.kind IN (5, 62)
       AND (e.created_at, e.id) IN (SELECT a.1, toFixedString(unhex(a.2), 32) FROM (SELECT arrayJoin(asked) AS a))
     GROUP BY e.kind, e.pubkey, e.created_at, e.id)) AS requests,
  (SELECT groupArray((toUnixTimestamp64Milli(at), t_from, t_min, skipped, access = 'auth')) FROM retention WHERE relay IN addresses) AS horizons,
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
    SELECT created_at, id, toUnixTimestamp64Milli(min(first_seen)) AS at,
           if(endsWith(toString(method), '_auth'), 3, 2) AS mark
    FROM sightings
    WHERE (created_at, id) IN (SELECT t.1, t.2 FROM (SELECT arrayJoin(targets) AS t))
      AND relay IN addresses AND src = 0 AND NOT has(closed, toInt8(method))
    GROUP BY created_at, id, relay, method
    UNION ALL
    SELECT created_at, id, toUnixTimestamp64Milli(at), if(state = 'gone', 1, 0) FROM transitions
    WHERE (created_at, id) IN (SELECT t.1, t.2 FROM (SELECT arrayJoin(targets) AS t)) AND relay IN addresses)
SELECT id, any(kind) AS target_kind, created_at, sipHash64(id, toUInt64(?)) AS place
FROM (
  SELECT t.created_at AS created_at, t.id AS id, t.at AS asked_at, t.kind AS kind, max((m.at, m.mark)) AS last,
         countIf(m.mark = 2) > 0 AS open,
         arrayMax(h -> if(h.1 <= asked_at AND h.2 <= created_at AND created_at < h.3 AND (h.5 OR open)
                          AND NOT arrayExists(k -> k.1 <= t.kind AND t.kind <= k.2, h.4), h.1, 0), horizons) AS horizon
  FROM (SELECT x.1 AS created_at, x.2 AS id, x.3 AS kind, x.4 AS at FROM (SELECT arrayJoin(targets) AS x)) AS t
  INNER JOIN marks AS m ON m.created_at = t.created_at AND m.id = t.id
  WHERE m.at <= t.at
  GROUP BY t.created_at, t.id, t.at, t.kind
  HAVING countIf(m.mark >= 2 AND m.at < asked_at) > 0 AND last.2 != 1 AND (horizon, 1) < last)
GROUP BY created_at, id
ORDER BY place, id LIMIT ?
SETTINGS max_threads = 4";

impl Store {
    /// The events that the deletion requests (kinds 5 and 62) whose first sighting on `relay` is after `from` and at or
    /// before `to` name, and that `relay` held at that first sighting: a sighting of the event there before it, and no
    /// removal in force then (docs/spec/data.md#presence). At most `limit`, in the order of a hash of the id under
    /// `seed`, so the cut is one that the relay cannot guess, as in `held_elsewhere`. The sightings are those that this
    /// installation made (`src = 0`) on every address that the relay map counts as the relay, and that a session of
    /// `access` sees: one with no key would take what the relay gave behind AUTH alone for deleted.
    ///
    /// Only events of the author of the request: the event of an `e` tag, the versions of an `a` coordinate at or
    /// before the request, and, for a kind 62 that names an address of the relay or `ALL_RELAYS`, the events of the
    /// author at or before it. No kind 5 and no kind 62 by an `e` tag: a kind 5 has no effect on a deletion
    /// (docs/spec/data.md#current-state) nor on a request to vanish (NIP-62). No kind of the restricted set, which no
    /// sample asks (docs/spec/collect.md#restricted, rule 1).
    ///
    /// The requests are found by their insert day (the skip index `ins_mm` of `sightings`), so a span costs the
    /// sightings of its days, and a caller gives the time since its last read, not 1970. The rest is read by key
    /// (`TARGETS`). While `id_index` or `by_author` is built again, a target whose row it lacks is not in the answer.
    pub async fn deletion_targets(
        &self,
        relay: RelayId,
        from: SystemTime,
        to: SystemTime,
        (limit, seed): (u32, u64),
        access: Access,
    ) -> Result<Vec<Target>, Error> {
        let (from_ms, to_ms) = (unix_ms(from), unix_ms(to));
        if from_ms >= to_ms {
            return Ok(Vec::new());
        }
        let addresses = self.addresses(relay).await?;
        let mut requests = self.requests(&addresses.ids, from_ms, to_ms).await?;
        let scoped = self.scoped(&requests, &addresses.urls).await?;
        requests.retain(|r| r.request_kind != VANISH || scoped.contains(&r.id));

        // By the place of each: the best `limit` of each statement hold the best `limit` of all.
        let mut found = BTreeMap::new();
        for some in requests.chunks(REQUESTS) {
            let rows: Vec<TargetRow> = self
                .clickhouse()
                .query(TARGETS)
                .bind(some.iter().map(Request::asked).collect::<Vec<Asked>>())
                .bind(&addresses.ids)
                .bind(RESTRICTED.map(|k| k.0))
                .bind(unseen(access))
                .bind(seed)
                .bind(limit)
                .fetch_all()
                .await
                .map_err(ch_error("read the targets of the deletion requests"))?;
            found.extend(rows.into_iter().map(|r| {
                let target = Target {
                    id: EventId(r.id),
                    kind: Kind(r.target_kind),
                    created_at: r.created_at,
                };
                ((r.place, r.id), target)
            }));
        }
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(found.into_values().take(limit).collect())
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

    /// The kind 5 and kind 62 events whose first sighting on `addresses`, by any method, is in `(from_ms, to_ms]`. The
    /// row of a sighting in the span has an insert day at or after the start of the span; an earlier sighting of the
    /// same event has another row, which only the read by the key finds.
    async fn requests(
        &self,
        addresses: &[u32],
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Vec<Request>, Error> {
        self.clickhouse()
            .query(
                "WITH ? AS addresses, toInt64(?) AS from_ms, toInt64(?) AS to_ms \
                 SELECT created_at, id, any(kind) AS request_kind, toUnixTimestamp64Milli(min(first_seen)) AS at_ms \
                 FROM sightings \
                 WHERE relay IN addresses AND src = 0 AND (created_at, id) IN ( \
                   SELECT created_at, id FROM sightings \
                   WHERE ins >= toUInt16(greatest(intDiv(from_ms, 86400000), 0)) AND kind IN (5, 62) \
                     AND relay IN addresses AND src = 0 \
                     AND toUnixTimestamp64Milli(first_seen) > from_ms AND toUnixTimestamp64Milli(first_seen) <= to_ms) \
                 GROUP BY created_at, id HAVING at_ms > from_ms AND at_ms <= to_ms ORDER BY created_at, id",
            )
            .bind(addresses)
            .bind(from_ms)
            .bind(to_ms)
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
        let vanish: Vec<Asked> = requests
            .iter()
            .filter(|r| r.request_kind == VANISH)
            .map(Request::asked)
            .collect();
        let mut scoped = HashSet::new();
        for some in vanish.chunks(REQUESTS) {
            let rows: Vec<Relays> = self
                .clickhouse()
                .query(
                    "WITH ? AS asked \
                     SELECT id, arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'relay', argMax(tags, ver))) AS named \
                     FROM events \
                     WHERE kind = 62 AND (created_at, id) IN ( \
                       SELECT a.1, toFixedString(unhex(a.2), 32) FROM (SELECT arrayJoin(asked) AS a)) \
                     GROUP BY kind, pubkey, created_at, id",
                )
                .bind(some)
                .fetch_all()
                .await
                .map_err(ch_error("read the relays of the requests to vanish"))?;
            let names = |tag: &String| {
                tag == ALL_RELAYS || canonical(tag).is_ok_and(|url| urls.contains(url.as_str()))
            };
            let named = rows.into_iter().filter(|r| r.named.iter().any(names));
            scoped.extend(named.map(|r| r.id));
        }
        Ok(scoped)
    }
}
