-- The outbox check of the author {P} at the end of the insert day {T} (docs/spec/api.md#res-author): one row for each
-- relay of the current relay_list, with the events of the last 90 days that pass each test and the ones before it. An
-- event that is expected and not seen is one that bb.presence calls absent: the prunes and the sessions are read by its
-- rules. The events, the lists, the sessions and the checks are those up to {T}; the prunes, the starts of collect, the
-- horizons and the sightings are read as they are now, as each can only take away a miss.
WITH
  (toUInt64({T}) + 1) * 86400 AS w_to,
  w_to - 7776000 AS w_from,               -- 90 days (start value)
  fromUnixTimestamp64Milli(toInt64(w_from * 1000), 'UTC') AS open_from,
  fromUnixTimestamp64Milli(toInt64(w_to * 1000), 'UTC') AS cut,
  dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) AS canonical,
  -- the insert day on which provenance was last off: 0 when it never was, 65535 while it is
  (SELECT max(at) FROM bigbrotr.config_log WHERE provenance = 'off') AS off,
  (SELECT if(off = 0, 0, ifNull(toUInt16(toDate(minOrNull(at), 'UTC')), 65535))
   FROM bigbrotr.config_log WHERE at > off) AS off_to,
  known AS (SELECT url, canonical AS relay FROM bigbrotr.relays FINAL),
  -- each url with its canonical relay, 0 when the registry has no such url, and the name that joins two addresses of one
  -- relay
  lst AS (
    SELECT l.url AS url, toString(l.marker) AS marker, k.relay AS relay, if(relay = 0, url, toString(relay)) AS name
    FROM bigbrotr.relay_list AS l LEFT JOIN known AS k ON k.url = l.url
    WHERE l.pubkey = {P}),
  addr AS (
    SELECT id, host, canonical AS relay FROM bigbrotr.relays FINAL WHERE relay IN (SELECT relay FROM lst WHERE relay != 0)),
  -- each time that a version held, and each write relay that it names
  spans AS (
    SELECT DISTINCT if(k.relay = 0, w.url, toString(k.relay)) AS name, w.t_from AS t_from, w.t_to AS t_to
    FROM bigbrotr.write_relay_span AS w LEFT JOIN known AS k ON k.url = w.url
    WHERE w.pubkey = {P} AND w.t_from < w.t_to AND w.url != ''),
  -- the first version of the run up to the newest one in which each names the relay
  since AS (
    SELECT name, arraySort(groupUniqArray(t_from)) AS named,
           arrayFilter(t -> NOT has(named, t),
                       (SELECT groupUniqArray(t_from) FROM bigbrotr.write_relay_span
                        WHERE pubkey = {P} AND t_from < t_to)) AS without,
           arrayFirstOrNull(t -> empty(without) OR t > arrayMax(without), named) AS declared_since
    FROM spans GROUP BY name),
  -- read by collect in the 90 days: a session open in that time, or a check
  collected AS (
    SELECT DISTINCT canonical AS relay FROM (
      SELECT relay AS id FROM bigbrotr.sessions FINAL
      WHERE relay IN (SELECT id FROM addr) AND started < cut AND (status = 'open' OR ended >= open_from)
      UNION ALL
      SELECT relay AS id FROM bigbrotr.checks
      WHERE type IN ('open', 'read', 'live') AND host IN (SELECT host FROM addr) AND relay IN (SELECT id FROM addr)
        AND method >= 128 AND at >= open_from AND at < cut)),
  -- the prunes that remove an event or its sightings, done or running. One of a kind with no month, and one of an
  -- author, end at their start: an event that is newer came after them.
  prunes AS (
    SELECT toString(what) AS what, arg, toUnixTimestamp(at) AS at FROM bigbrotr.prune_log FINAL
    WHERE what IN ('months', 'provenance', 'keep', 'kind', 'author', 'id')),
  (SELECT groupArray((JSONExtract(arg, 'kinds', 'Array(UInt16)'),
                      if(JSONHas(arg, 'before'), JSONExtractUInt(arg, 'before'), 0), at))
   FROM prunes WHERE what = 'kind') AS kinds_removed,
  -- the events by the full key, so none of a key with the same first 8 bytes
  ev AS (
    SELECT created_at, id, kind, ins > off_to AS is_recorded,
           toYYYYMM(toDateTime(created_at, 'UTC')) AS month,
           month NOT IN (SELECT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) FROM prunes
                         WHERE what IN ('months', 'provenance', 'keep'))
           AND lower(hex(id)) NOT IN (SELECT arrayJoin(JSONExtract(arg, 'Array(String)')) FROM prunes WHERE what = 'id')
           AND created_at > assumeNotNull((SELECT max(at) FROM prunes
                                           WHERE what = 'author' AND startsWith(arg, concat('"', lower(hex({P}))))))
           AND NOT arrayExists(p -> has(p.1, kind) AND if(p.2 > 0, month < p.2, created_at <= p.3), kinds_removed)
             AS is_kept
    FROM (
      SELECT e.created_at AS created_at, e.id AS id, any(e.kind) AS kind, min(e.ins) AS ins FROM bigbrotr.events AS e
      WHERE e.kind IN (SELECT kind FROM bigbrotr.author_kind WHERE pubkey = {P}) AND e.kind NOT IN {RESTRICTED}
        AND e.pubkey = {P} AND e.created_at >= w_from AND e.created_at < w_to AND e.ins <= {T}
      GROUP BY created_at, id)),
  -- each event with each relay that the version of its time names
  declared AS (
    SELECT ev.*, s.name AS name
    FROM ev CROSS JOIN (SELECT * FROM spans WHERE name IN (SELECT name FROM lst)) AS s
    WHERE s.t_from <= ev.created_at AND ev.created_at < s.t_to),
  -- the closed sessions that covered a part of the 90 days, any access: the kinds that the filter lists, as those kept or
  -- as those skipped, and what the session proves nothing of: its saturated seconds and the ids that the relay announced
  -- and did not serve, of which the row has the first 100
  walks AS (
    SELECT s.id AS session, toString(a.relay) AS name, s.t_from AS t_from, s.t_to AS t_to,
           JSONHas(s.filter, 'kept') AS is_kept_list,
           if(is_kept_list, JSONExtract(s.filter, 'kept', 'Array(Tuple(UInt16, UInt16))'),
                            JSONExtract(s.filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS listed,
           JSONExtract(s.filter, 'saturated', 'Array(Tuple(second UInt64, kinds Array(UInt16)))').second AS saturated,
           if(s.method = 'neg', s.unserved, []) AS unserved,
           s.method = 'neg' AND s.missing > length(s.unserved) AS has_more
    FROM bigbrotr.sessions AS s FINAL INNER JOIN addr AS a ON a.id = s.relay
    WHERE s.relay IN (SELECT id FROM addr) AND s.method IN ('req', 'neg') AND s.status != 'open' AND s.ended < cut
      AND s.t_from < w_to AND s.t_to > w_from),
  covered AS (
    SELECT DISTINCT d.created_at AS created_at, d.id AS event, d.name AS name
    FROM declared AS d
    INNER JOIN (SELECT session, name, t_from, t_to, is_kept_list, listed FROM walks WHERE NOT has_more) AS w
      ON w.name = d.name
    WHERE w.t_from <= d.created_at AND d.created_at < w.t_to
      AND arrayExists(r -> d.kind BETWEEN r.1 AND r.2, w.listed) = w.is_kept_list
      AND (w.session, d.created_at) NOT IN (SELECT session, arrayJoin(saturated) FROM walks)
      AND (w.session, d.id) NOT IN (SELECT session, arrayJoin(unserved) FROM walks)),
  horizons AS (
    SELECT toString(a.relay) AS name, groupArray((r.t_from, r.t_min)) AS ranges
    FROM bigbrotr.retention AS r INNER JOIN addr AS a ON a.id = r.relay
    WHERE r.relay IN (SELECT id FROM addr) GROUP BY name),
  held AS (     -- any method and source
    SELECT DISTINCT s.created_at AS created_at, s.id AS event, toString(a.relay) AS name
    FROM bigbrotr.sightings AS s INNER JOIN addr AS a ON a.id = s.relay
    WHERE (s.created_at, s.id) IN (SELECT created_at, id FROM ev)),
  passed AS (
    SELECT d.name AS name, d.is_recorded AS is_recorded, d.is_kept AS is_kept,
           (d.created_at, d.id, d.name) IN (SELECT created_at, event, name FROM covered) AS is_covered,
           NOT arrayExists(r -> r.1 <= d.created_at AND d.created_at < r.2, h.ranges) AS is_retained,
           (d.created_at, d.id, d.name) IN (SELECT created_at, event, name FROM held) AS is_seen
    FROM declared AS d LEFT JOIN horizons AS h ON h.name = d.name),
  counts AS (
    SELECT name, count() AS declared, countIf(is_recorded) AS recorded, countIf(is_recorded AND is_kept) AS kept,
           countIf(is_recorded AND is_kept AND is_covered) AS covered,
           countIf(is_recorded AND is_kept AND is_covered AND is_retained) AS expected,
           countIf(is_recorded AND is_kept AND is_covered AND is_retained AND is_seen) AS seen
    FROM passed GROUP BY name)
SELECT l.url AS url, l.marker AS marker, l.relay IN (SELECT relay FROM collected) AS collected, n.declared AS declared,
       n.recorded AS recorded, n.kept AS kept, n.covered AS covered, n.expected AS expected, n.seen AS seen,
       s.declared_since AS declared_since
FROM lst AS l LEFT JOIN counts AS n ON n.name = l.name LEFT JOIN since AS s ON s.name = l.name
ORDER BY url, marker
