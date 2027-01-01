-- The outbox check of the author {P} at the end of the insert day {T} (docs/spec/api.md#res-author): one row for each
-- relay of the current relay_list, with the events of the last 90 days that pass each test and the ones before it. Of
-- an author with more events than one check takes, the newest alone: down to {OLDEST}, its created_at {FROM}, its kind
-- and its id8, in this order. {FROM} is 0 when all of the 90 days count. An event that is expected and not seen is one
-- that bb.copy_at calls absent: the prunes and the sessions are read by its rules. Before the first test, the events
-- that the relay no longer has to hold go (#outbox-counted). The events, the lists, the sessions and the checks are
-- those up to {T}; the prunes, the horizons, the sightings, the current versions and the requests to delete are read
-- as they are now, as each can only take away a miss. So is {OFF_TO}, the last insert day without provenance: 0 when
-- it was never off, 65535 while it is.
WITH
  (toUInt64({T}) + 1) * 86400 AS w_to,
  w_to - 7776000 AS w_from,               -- 90 days (start value)
  greatest(w_from, {FROM}) AS e_from,
  fromUnixTimestamp64Milli(toInt64(w_from * 1000), 'UTC') AS open_from,
  fromUnixTimestamp64Milli(toInt64(w_to * 1000), 'UTC') AS cut,
  dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(id), id) AS canonical,
  known AS (SELECT url, canonical AS relay FROM bigbrotr.relay_urls FINAL),
  -- each url with its canonical relay, 0 when the registry has no such url, and the name that joins two addresses of one
  -- relay
  lst AS (
    SELECT l.url AS url, toString(l.marker) AS marker, k.relay AS relay, if(relay = 0, url, toString(relay)) AS name
    FROM bigbrotr.relay_list AS l LEFT JOIN known AS k ON k.url = l.url
    WHERE l.pubkey = {P}),
  addr AS (
    SELECT id, host, canonical AS relay FROM bigbrotr.relay_urls FINAL WHERE relay IN (SELECT relay FROM lst WHERE relay != 0)),
  -- each time that a version held, and each write relay that it names
  spans AS (
    SELECT DISTINCT if(k.relay = 0, w.url, toString(k.relay)) AS name, w.valid_from AS valid_from, w.valid_to AS valid_to
    FROM bigbrotr.write_relay_span AS w FINAL LEFT JOIN known AS k ON k.url = w.url
    WHERE w.pubkey = {P} AND w.valid_from < w.valid_to AND w.url != '' AND w.marker IN ('', 'write')),
  -- the first version of the run up to the newest one in which each names the relay
  since AS (
    SELECT name, arraySort(groupUniqArray(valid_from)) AS named,
           arrayFilter(t -> NOT has(named, t),
                       (SELECT groupUniqArray(valid_from) FROM bigbrotr.write_relay_span FINAL
                        WHERE pubkey = {P} AND valid_from < valid_to)) AS without,
           arrayFirstOrNull(t -> empty(without) OR t > arrayMax(without), named) AS declared_since
    FROM spans GROUP BY name),
  -- read by collect in the 90 days: a session open in that time, or a check
  collected AS (
    SELECT DISTINCT canonical AS relay FROM (
      SELECT relay AS id FROM bigbrotr.sessions FINAL
      WHERE relay IN (SELECT id FROM addr) AND started < cut AND (status = 'open' OR ended >= open_from)
        AND NOT JSONExtractBool(filter, 'lost')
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
  -- the events by the full key, so none of a key with the same first 8 bytes. A relay may drop a request to vanish. One
  -- value, read once: each use of a subquery of `events` would open the parts of these months again.
  (SELECT groupArray((created_at, id, kind, insert_day, d, expiration)) FROM (
     SELECT e.created_at AS created_at, e.id AS id, any(e.kind) AS kind, min(e.insert_day) AS insert_day,
            any(if(e.kind >= 30000, arrayFirst(t -> t[1] = 'd', e.tags)[2], '')) AS d,
            any(arrayFirst(t -> t[1] = 'expiration', e.tags)[2]) AS expiration
     FROM bigbrotr.events AS e
     WHERE e.kind IN (SELECT kind FROM bigbrotr.author_kind WHERE pubkey = {P})
       AND e.kind != 62 AND e.pubkey = {P} AND e.created_at >= e_from AND e.created_at < w_to
       AND (e.created_at, e.kind, substring(e.id, 1, 8)) >= {OLDEST} AND e.insert_day <= {T}
     GROUP BY created_at, id)) AS newest,
  ev AS (
    SELECT created_at, id, kind, d, insert_day > {OFF_TO} AS is_recorded,
           kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999 AS is_version,
           -- as bb.events: a number of more than 19 digits is never in the past, and 0 is no expiration
           match(expiration, '^0*[1-9][0-9]{0,18}$') AND toUInt64OrZero(expiration) <= {NOW}
             AS is_expired,
           toYYYYMM(toDateTime(created_at, 'UTC')) AS month,
           month NOT IN (SELECT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) FROM prunes
                         WHERE what IN ('months', 'provenance', 'keep'))
           AND lower(hex(id)) NOT IN (SELECT arrayJoin(JSONExtract(arg, 'Array(String)')) FROM prunes WHERE what = 'id')
           AND created_at > assumeNotNull((SELECT max(at) FROM prunes
                                           WHERE what = 'author' AND startsWith(arg, concat('"', lower(hex({P}))))))
           AND NOT arrayExists(p -> has(p.1, kind) AND if(p.2 > 0, month < p.2, created_at <= p.3), kinds_removed)
             AS is_kept
    FROM (SELECT arrayJoin(newest) AS e, e.1 AS created_at, e.2 AS id, e.3 AS kind, e.4 AS insert_day, e.5 AS d,
                 e.6 AS expiration)),
  -- the current version of each coordinate of the window
  winners AS (
    SELECT w.1 AS created_at, bitNot(w.2) AS id FROM (
      SELECT max(w) AS w FROM bigbrotr.current
      WHERE pubkey = {P} AND (kind, d) IN (SELECT kind, d FROM ev WHERE is_version) GROUP BY kind, d)),
  -- the events that the author asked to delete, by id or by coordinate; no request deletes another one. An id is anywhere
  -- in the key of `deletion`, so for an author with no request nothing is looked up.
  targets AS (
    SELECT id, created_at,
           arrayJoin([('e', if(kind = 5, '', substring(id, 1, 32))),
                      ('a', if(is_version, concat(toString(kind), ':', lower(hex({P})), ':', d), ''))]) AS target
    FROM ev WHERE (SELECT count() FROM bigbrotr.author_kind WHERE pubkey = {P} AND kind = 5) > 0),
  deleted AS (
    SELECT e.id AS id
    FROM targets AS e INNER JOIN (
      SELECT toString(tk) AS tk, target, del_ca FROM bigbrotr.deletion
      WHERE tk IN ('e', 'a') AND target != '' AND target IN (SELECT target.2 FROM targets) AND author = {P}) AS q
      ON q.tk = e.target.1 AND q.target = e.target.2
    WHERE q.tk = 'e' OR q.del_ca >= e.created_at),
  -- the last request to vanish of each relay that one names, by any address of it; the name '' is every relay, and the
  -- scope 'none' is the name of no relay
  vanished AS (
    SELECT if(v.url = '', '', if(k.relay = 0, v.url, toString(k.relay))) AS name, max(v.del_ca) AS until
    FROM (SELECT arrayJoin(splitByChar(' ', scope)) AS url, del_ca FROM bigbrotr.deletion
          WHERE tk = 'v' AND target = {P} AND author = {P}) AS v
    LEFT JOIN known AS k ON k.url = v.url GROUP BY name),
  -- each event with each relay that the version of its time names
  declared AS (
    SELECT ev.*, s.name AS name, s.until AS until
    FROM ev CROSS JOIN (
      SELECT s.*, v.until AS until FROM spans AS s LEFT JOIN vanished AS v ON v.name = s.name
      WHERE s.name IN (SELECT name FROM lst)) AS s
    WHERE s.valid_from <= ev.created_at AND ev.created_at < s.valid_to),
  -- the closed sessions that covered a part of the time of these events, any access: the kinds that the filter lists, as
  -- those kept or as those skipped, and what the session proves nothing of: its saturated seconds and the ids that the
  -- relay announced and did not serve, of which the row has the first 100
  walks AS (
    SELECT s.id AS session, toString(a.relay) AS name, s.valid_from AS valid_from, s.valid_to AS valid_to,
           JSONHas(s.filter, 'kept') AS is_kept_list,
           if(is_kept_list, JSONExtract(s.filter, 'kept', 'Array(Tuple(UInt16, UInt16))'),
                            JSONExtract(s.filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS listed,
           JSONExtract(s.filter, 'saturated', 'Array(Tuple(second UInt64, kinds Array(UInt16)))').second AS saturated,
           if(s.method = 'neg', s.unserved, []) AS unserved,
           s.method = 'neg' AND s.missing > length(s.unserved) AS has_more
    FROM bigbrotr.sessions AS s FINAL INNER JOIN addr AS a ON a.id = s.relay
    WHERE s.relay IN (SELECT id FROM addr) AND s.method IN ('req', 'neg') AND s.status != 'open' AND s.ended < cut
      AND s.valid_from < w_to AND s.valid_to > e_from),
  covered AS (
    SELECT DISTINCT d.created_at AS created_at, d.id AS event, d.name AS name
    FROM declared AS d
    INNER JOIN (SELECT session, name, valid_from, valid_to, is_kept_list, listed FROM walks WHERE NOT has_more) AS w
      ON w.name = d.name
    WHERE w.valid_from <= d.created_at AND d.created_at < w.valid_to
      AND arrayExists(r -> d.kind BETWEEN r.1 AND r.2, w.listed) = w.is_kept_list
      AND (w.session, d.created_at) NOT IN (SELECT session, arrayJoin(saturated) FROM walks)
      AND (w.session, d.id) NOT IN (SELECT session, arrayJoin(unserved) FROM walks)),
  horizons AS (
    SELECT toString(a.relay) AS name, groupArray((r.valid_from, r.t_min, r.skipped)) AS ranges
    FROM bigbrotr.retention AS r INNER JOIN addr AS a ON a.id = r.relay
    WHERE r.relay IN (SELECT id FROM addr) GROUP BY name),
  held AS (     -- any method and source
    SELECT DISTINCT s.created_at AS created_at, s.id AS event, toString(a.relay) AS name
    FROM bigbrotr.sightings AS s INNER JOIN addr AS a ON a.id = s.relay
    WHERE (s.created_at, s.id) IN (SELECT created_at, id FROM ev)),
  -- those that the relay still has to hold. `current` can lack the coordinate of a removed event, which the test of the
  -- prunes takes out. The filter is here and not in `ev`: each use of `ev` would read those tables again.
  passed AS (
    SELECT d.name AS name, d.is_recorded AS is_recorded, d.is_kept AS is_kept,
           (d.created_at, d.id, d.name) IN (SELECT created_at, event, name FROM covered) AS is_covered,
           NOT arrayExists(r -> r.1 <= d.created_at AND d.created_at < r.2
                                AND NOT arrayExists(k -> d.kind BETWEEN k.1 AND k.2, r.3), h.ranges) AS is_retained,
           (d.created_at, d.id, d.name) IN (SELECT created_at, event, name FROM held) AS is_seen
    FROM declared AS d LEFT JOIN horizons AS h ON h.name = d.name
    WHERE NOT d.is_expired AND d.id NOT IN (SELECT id FROM deleted) AND d.created_at > d.until
      AND d.created_at > assumeNotNull((SELECT max(until) FROM vanished WHERE name = ''))
      AND (NOT d.is_version OR NOT d.is_kept OR (d.created_at, d.id) IN (SELECT created_at, id FROM winners))),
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
