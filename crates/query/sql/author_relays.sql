-- The events of the author {P} of the last 90 days up to the insert day {T} by the number of relays that were seen
-- holding them (docs/spec/api.md#res-author): the newest {N}, those that the outbox check can count (sql/outbox.sql),
-- whatever became of them since. {OFF}: whether an event was first written on a day without provenance; the record then
-- names no relay of it, as after a prune of its sightings.
WITH
  (toUInt64({T}) + 1) * 86400 AS w_to,
  w_to - 7776000 AS w_from,               -- 90 days (start value)
  dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(id), id) AS canonical,
  known AS (SELECT id, url, canonical AS relay FROM bigbrotr.relay_urls FINAL WHERE network != 'import'),
  ev AS (
    SELECT created_at, id, {OFF} AS is_off, count() OVER () AS of_events
    FROM bigbrotr.events
    WHERE kind IN (SELECT kind FROM bigbrotr.author_kind WHERE pubkey = {P})
      AND kind NOT IN bigbrotr.one_time_kinds
      AND kind != 62 AND pubkey = {P} AND created_at >= w_from AND created_at < w_to AND insert_day <= {T}
    GROUP BY created_at, id
    ORDER BY created_at DESC, id LIMIT {N}),
  -- each write relay that a version names, 0 for one that the registry does not hold, and the time that the version held
  (SELECT groupUniqArray((k.relay, w.valid_from, w.valid_to))
   FROM bigbrotr.write_relay_span AS w FINAL LEFT JOIN known AS k ON k.url = w.url
   WHERE w.pubkey = {P} AND w.valid_from < w.valid_to AND w.valid_to > w_from AND w.valid_from < w_to
     AND w.url != '' AND w.marker IN ('', 'write')) AS lists,
  held AS (
    SELECT s.created_at AS created_at, s.id AS event, groupUniqArray(k.relay) AS relays
    FROM bigbrotr.sightings AS s INNER JOIN known AS k ON k.id = s.relay
    WHERE (s.created_at, s.id) IN (SELECT created_at, id FROM ev)
    GROUP BY created_at, event)
SELECT toUInt32(if(is_off, 0, length(h.relays))) AS relays, count() AS events, max(of_events) AS of_events,
       countIf(notEmpty(named)) AS declared, countIf(notEmpty(named) AND NOT hasAny(named, h.relays)) AS on_no_declared
FROM (
  SELECT *, arrayMap(l -> l.1, arrayFilter(l -> l.2 <= created_at AND created_at < l.3, lists)) AS named FROM ev) AS e
LEFT JOIN held AS h ON h.created_at = e.created_at AND h.event = e.id
GROUP BY relays ORDER BY relays
