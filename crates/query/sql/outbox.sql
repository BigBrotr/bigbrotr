-- The outbox check of the author {P} at the end of the insert day {T} (docs/spec/api.md#res-author): one row for each
-- relay of the current relay_list, with the events of the last 90 days that pass each test and the ones before it. The
-- prunes, the horizons and the sightings are read as they are now, also after {T}: each can only take away a miss.
WITH
  (toUInt64({T}) + 1) * 86400 AS w_to,
  w_to - 7776000 AS w_from,               -- 90 days (start value)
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
  addr AS (SELECT id, canonical AS relay FROM bigbrotr.relays FINAL WHERE relay IN (SELECT relay FROM lst)),
  -- every version that held at some time, and each write relay that it names
  versions AS (
    SELECT t_from, groupArray(url) AS urls FROM bigbrotr.write_relay_span
    WHERE pubkey = {P} AND t_from < t_to GROUP BY t_from),
  spans AS (
    SELECT DISTINCT if(k.relay = 0, w.url, toString(k.relay)) AS name, w.t_from AS t_from, w.t_to AS t_to
    FROM bigbrotr.write_relay_span AS w LEFT JOIN known AS k ON k.url = w.url
    WHERE w.pubkey = {P} AND w.t_from < w.t_to AND w.url != ''),
  -- the first version of the run up to the newest one in which each names the relay
  since AS (
    SELECT name, arraySort(groupUniqArray(t_from)) AS named,
           arrayFilter(t -> NOT has(named, t), (SELECT groupArray(t_from) FROM versions)) AS without,
           arrayFirstOrNull(t -> empty(without) OR t > arrayMax(without), named) AS declared_since
    FROM spans GROUP BY name),
  -- read by collect in the 90 days: a session open in that time, or a check
  collected AS (
    SELECT DISTINCT canonical AS relay FROM (
      SELECT relay AS id FROM bigbrotr.sessions FINAL
      WHERE relay IN (SELECT id FROM addr) AND started < fromUnixTimestamp64Milli(toInt64(w_to * 1000), 'UTC')
        AND (status = 'open' OR ended >= fromUnixTimestamp64Milli(toInt64(w_from * 1000), 'UTC'))
      UNION ALL
      SELECT relay AS id FROM bigbrotr.checks
      WHERE relay IN (SELECT id FROM addr) AND method >= 128
        AND at >= fromUnixTimestamp64Milli(toInt64(w_from * 1000), 'UTC')
        AND at < fromUnixTimestamp64Milli(toInt64(w_to * 1000), 'UTC'))),
  -- the events by the full key, so none of a key with the same first 8 bytes; one that a running prune takes is gone
  ev AS (
    SELECT e.created_at AS created_at, e.id AS id, any(e.kind) AS kind, min(e.ins) AS ins FROM bigbrotr.events AS e
    WHERE e.kind IN (SELECT kind FROM bigbrotr.author_kind WHERE pubkey = {P}) AND e.kind NOT IN {RESTRICTED}
      AND e.pubkey = {P} AND e.created_at >= w_from AND e.created_at < w_to AND e.ins <= {T}
      AND (e.created_at, e.id) NOT IN (
        SELECT created_at, id FROM bigbrotr.prune_keys
        WHERE run IN (SELECT id FROM bigbrotr.prune_log FINAL WHERE state = 'running' AND what != 'level'))
    GROUP BY created_at, id),
  removed AS (
    SELECT DISTINCT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) AS month FROM bigbrotr.prune_log FINAL
    WHERE what IN ('months', 'provenance', 'keep')),
  -- each event with each relay that the version of its time names
  declared AS (
    SELECT ev.created_at AS created_at, ev.id AS id, ev.kind AS kind, ev.ins AS ins, s.name AS name
    FROM ev CROSS JOIN (SELECT * FROM spans WHERE name IN (SELECT name FROM lst)) AS s
    WHERE s.t_from <= ev.created_at AND ev.created_at < s.t_to),
  covers AS (   -- any access and method
    SELECT toString(relay) AS name, groupArray((spans, holes)) AS windows FROM bigbrotr.coverage_span FINAL
    WHERE relay IN (SELECT relay FROM lst) GROUP BY name),
  horizons AS (
    SELECT toString(a.relay) AS name, groupArray((r.t_from, r.t_min)) AS ranges
    FROM bigbrotr.retention AS r INNER JOIN addr AS a ON a.id = r.relay GROUP BY name),
  held AS (     -- any method and source
    SELECT DISTINCT s.created_at AS created_at, s.id AS event, toString(a.relay) AS name
    FROM bigbrotr.sightings AS s INNER JOIN addr AS a ON a.id = s.relay
    WHERE (s.created_at, s.id) IN (SELECT created_at, id FROM ev)),
  passed AS (
    SELECT d.name AS name, d.ins > off_to AS is_recorded,
           toYYYYMM(toDateTime(d.created_at, 'UTC')) NOT IN (SELECT month FROM removed) AS is_kept,
           arrayExists(w -> NOT has(w.2, d.created_at)
                            AND arrayExists(s -> s.1 <= d.created_at AND d.created_at < s.2
                                                 AND NOT arrayExists(k -> d.kind BETWEEN k.1 AND k.2, s.3), w.1),
                       c.windows) AS is_covered,
           NOT arrayExists(r -> r.1 <= d.created_at AND d.created_at < r.2, h.ranges) AS is_retained,
           (d.created_at, d.id, d.name) IN (SELECT created_at, event, name FROM held) AS is_seen
    FROM declared AS d LEFT JOIN covers AS c ON c.name = d.name LEFT JOIN horizons AS h ON h.name = d.name),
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
