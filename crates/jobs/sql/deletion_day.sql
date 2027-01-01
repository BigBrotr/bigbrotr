-- What the relays do with the events that a request to delete (kind 5) names by their ids: by the day on which the relay had the request,
-- the copies that it had then, and those that it still has 30 days later. A request counts for the events of its own pubkey. A
-- night counts the day that is 30 days old, and a month from nothing each such day from {a} to {b}; what was said of them is taken away.
INSERT INTO deletion_day (number, month, day, kind, relay_id, copies, held)
WITH
  intDiv({a:UInt64}, 86400) - 1 AS from_day,
  least(intDiv({b:UInt64}, 86400), {day:UInt16} - 30) AS to_day,
  asked AS (
    SELECT created_at, id, relay, min(insert_day) AS on_day
    FROM (SELECT created_at, id, insert_day, if(m.relay_id = 0, c.relay_url_id, m.relay_id) AS relay
          FROM (SELECT created_at, id, relay_url_id, insert_day FROM copy_changes FINAL
                WHERE kind = 5 AND change_number = 0 AND import_id = 0 AND insert_day <= to_day) AS c
          LEFT JOIN (SELECT relay_url_id, argMax(relay_id, version) AS relay_id FROM relay_of_url WHERE version <= {map:UInt32} GROUP BY relay_url_id) AS m
            ON m.relay_url_id = c.relay_url_id)
    GROUP BY created_at, id, relay HAVING on_day >= from_day),
  requests AS (
    SELECT created_at, id, toFixedString(substring(pubkey, 1, 4), 4) AS pk4,
           arrayJoin(arrayDistinct(arrayMap(t -> toFixedString(unhex(t[2]), 32), arrayFilter(t -> t[1] = 'e' AND match(t[2], '^[0-9a-f]{64}$'), tags)))) AS target
    FROM events FINAL WHERE kind = 5 AND (created_at, id) IN (SELECT created_at, id FROM asked)),
  targets AS (
    SELECT DISTINCT i.created_at AS created_at, r.target AS id, a.relay AS relay, a.on_day AS on_day
    FROM requests AS r
    INNER JOIN (SELECT id8, created_at, pk4 FROM ids FINAL WHERE id8 IN (SELECT toFixedString(substring(target, 1, 8), 8) FROM requests)) AS i
      ON i.id8 = toFixedString(substring(r.target, 1, 8), 8) AND i.pk4 = r.pk4
    INNER JOIN asked AS a ON a.created_at = r.created_at AND a.id = r.id),
  copies AS (
    SELECT created_at, id, if(m.relay_id = 0, c.relay_url_id, m.relay_id) AS relay, any(c.kind) AS kind,
           groupArray((c.relay_url_id, change_number, insert_day)) AS rows
    FROM (SELECT created_at, id, relay_url_id, change_number, insert_day, kind FROM copy_changes FINAL
          WHERE (created_at, id) IN (SELECT created_at, id FROM targets) AND import_id = 0 AND insert_day <= {day:UInt16}) AS c
    LEFT JOIN (SELECT relay_url_id, argMax(relay_id, version) AS relay_id FROM relay_of_url WHERE version <= {map:UInt32} GROUP BY relay_url_id) AS m
      ON m.relay_url_id = c.relay_url_id
    GROUP BY created_at, id, relay),
  (rows, on) -> arrayExists(r -> r.2 % 2 = 0 AND NOT arrayExists(x -> x.1 = r.1 AND x.2 > r.2 AND x.3 <= on, rows), arrayFilter(r -> r.3 <= on, rows)) AS has_it
SELECT {number:UInt32}, month, day, kind, relay_id, sum(n) AS copies, sum(h) AS held
FROM (
  SELECT multiIf(t.created_at < 1577836800, 0, t.created_at >= 2208988800, 1, toYYYYMM(toDateTime(t.created_at, 'UTC'))) AS month, t.on_day AS day, c.kind AS kind, c.relay AS relay_id,
         toInt64(count()) AS n, toInt64(countIf(has_it(c.rows, t.on_day + 30))) AS h
  FROM targets AS t INNER JOIN copies AS c ON c.created_at = t.created_at AND c.id = t.id AND c.relay = t.relay
  WHERE has_it(c.rows, t.on_day) AND month NOT IN {closed:Array(UInt32)}
  GROUP BY month, day, kind, relay_id
  UNION ALL
  SELECT month, day, kind, relay_id, -copies, -held FROM deletion_day
  WHERE day BETWEEN from_day AND to_day AND month NOT IN {closed:Array(UInt32)} AND number IN {stand:Array(UInt32)})
GROUP BY month, day, kind, relay_id HAVING copies != 0 OR held != 0
