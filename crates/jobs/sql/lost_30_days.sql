-- The copies that were found and in the 30 days up to {day} were not any more, and what else is known of their events: a copy can have more
-- than one reason, or none, and `any` has each once. `found_again`: copies that came back in these days. What was said of the month of
-- {day} before is taken away.
INSERT INTO lost_30_days (number, month, relay_id, kind, why, copies)
WITH
  {day:UInt16} * 86400 + 86399 AS until,
  moved AS (
    SELECT created_at, id FROM copy_changes
    WHERE insert_day BETWEEN {day:UInt16} - 29 AND {day:UInt16} AND change_number > 0 AND import_id = 0),
  copies AS (  -- with each URL of a relay, for it has the event while one of them has it
    SELECT created_at, id, any(kind) AS kind, if(m.relay_id = 0, c.relay_url_id, m.relay_id) AS relay, max(last % 2 = 0) AS held,
           max(since > {day:UInt16} - 30 AND last > 0) AS is_new
    FROM (
      SELECT created_at, id, relay_url_id, any(kind) AS kind, max(change_number) AS last, -max((change_number, -toInt32(insert_day))).2 AS since
      FROM copy_changes FINAL WHERE (created_at, id) IN (moved) AND insert_day <= {day:UInt16} AND import_id = 0
      GROUP BY created_at, id, relay_url_id) AS c
    LEFT JOIN (SELECT relay_url_id, argMax(relay_id, version) AS relay_id FROM relay_of_url WHERE version <= {map:UInt32} GROUP BY relay_url_id) AS m
      ON m.relay_url_id = c.relay_url_id
    GROUP BY created_at, id, relay HAVING is_new),
  known AS (  -- of each event, with its coordinate: a newer version, and the times of the requests of its author
    SELECT created_at, id, pubkey, kind,
           if(kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', tags)[2], '') AS d,
           kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999 AS has_versions,
           toUInt64OrZero(arrayFirst(t -> t[1] = 'expiration', tags)[2]) AS expires
    FROM events FINAL WHERE (created_at, id) IN (moved)),
  named AS (SELECT target, author, max(del_ca) AS asked FROM deletion WHERE tk != 'v' AND author IN (SELECT pubkey FROM known) GROUP BY target, author),
  vanished AS (SELECT author, groupArray((splitByChar(' ', scope), del_ca)) AS requests FROM deletion WHERE tk = 'v' GROUP BY author),
  oldest AS (
    SELECT relay_id, min(day) AS day
    FROM (SELECT relay_id, day FROM relay_day WHERE number IN {stand:Array(UInt32)} OR number = {number:UInt32}
          GROUP BY relay_id, day HAVING sum(held) > 0)
    GROUP BY relay_id)
SELECT {number:UInt32}, toYYYYMM(toDate({day:UInt16})), relay_id, kind, why, sum(n) AS copies
FROM (
  SELECT c.relay AS relay_id, c.kind AS kind, toInt64(count()) AS n,
         arrayJoin(if(c.held, ['found_again'], arrayFilter(w -> w != '', [
           'any',
           if(e.has_versions AND (c.created_at, bitNot(c.id)) < w.w, 'newer_version', ''),
           if(one.target != '' OR place.target != '' AND place.asked >= c.created_at AND e.has_versions
                OR arrayExists(r -> r.2 >= c.created_at AND (r.1 = [''] OR has(r.1, u.url)), v.requests), 'deletion_requested', ''),
           if(e.expires BETWEEN 1 AND until, 'expired', ''),
           if(intDiv(c.created_at, 86400) < o.day, 'older_than_the_relay', '')]))) AS why
  FROM copies AS c
  LEFT JOIN known AS e ON e.created_at = c.created_at AND e.id = c.id
  LEFT JOIN (SELECT kind, pubkey, d, max(w) AS w FROM current WHERE (kind, pubkey, d) IN (SELECT kind, pubkey, d FROM known) GROUP BY kind, pubkey, d) AS w
    ON w.kind = e.kind AND w.pubkey = e.pubkey AND w.d = e.d
  LEFT JOIN named AS one ON one.target = substring(c.id, 1, 32) AND one.author = e.pubkey
  LEFT JOIN named AS place ON place.target = concat(toString(e.kind), ':', lower(hex(e.pubkey)), ':', e.d) AND place.author = e.pubkey
  LEFT JOIN vanished AS v ON v.author = e.pubkey
  LEFT JOIN relay_urls AS u ON u.id = c.relay
  LEFT JOIN oldest AS o ON o.relay_id = c.relay
  GROUP BY relay_id, kind, why
  UNION ALL
  SELECT relay_id, kind, -copies, why FROM lost_30_days
  WHERE month = toYYYYMM(toDate({day:UInt16})) AND number IN {stand:Array(UInt32)})
GROUP BY relay_id, kind, why HAVING copies != 0
