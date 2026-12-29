-- What the current relay lists declare, one {class} per send (docs/spec/statistics.md#relay-list-stats), at the end of
-- the insert day {d2}: the engine reads nothing for the other classes. The class `relay` is in relay_list_relays.sql.
-- The URLs of a list are those of relay_list, where one URL can stand with two markers; a list with none, the age of a
-- list and the authors with one are from `current`.
INSERT INTO relay_list_stats_next
SELECT {class:String}, key, authors, declarations, write_authors, read_authors, {d2:UInt16}
FROM (
  SELECT toString(least(urls, 20)) AS key, count() AS authors, 0 AS declarations, 0 AS write_authors, 0 AS read_authors
  FROM (
    SELECT uniqExactIf(url, url != '') AS urls
    FROM (
      SELECT pubkey, url FROM relay_list WHERE {class:String} = 'size'
      UNION ALL
      SELECT pubkey, '' FROM current WHERE {class:String} = 'size' AND kind = 10002)     -- a list with no URL too
    GROUP BY pubkey)
  GROUP BY key

  UNION ALL
  SELECT toString(if(at < {d2:UInt16} * 86400 + 86400, intDiv({d2:UInt16} * 86400 + 86400 - at, 31536000), 0)) AS key,
         count(), 0, 0, 0
  FROM (SELECT max(w).1 AS at FROM current WHERE {class:String} = 'age' AND kind = 10002 GROUP BY pubkey)
  GROUP BY key

  UNION ALL
  SELECT key, count(), sum(urls), 0, 0
  FROM (
    SELECT l.pubkey, if(r.id = 0, 'not_known', r.stands) AS key, uniqExact(l.url) AS urls
    FROM relay_list AS l
    LEFT JOIN (
      SELECT a.url AS url, a.id AS id,
             multiIf(s.now.1 IN ('dormant', 'blocked'), toString(s.now.1),
                     s.now.1 = 'active' AND s.now.2 != '', toString(s.now.2), 'unknown') AS stands
      FROM relays AS a
      LEFT JOIN (
        SELECT relay, argMax((to_state, health), (at, round)) AS now
        FROM relay_state_log WHERE {class:String} = 'known' AND at < toDateTime64(toDate({d2:UInt16} + 1), 3, 'UTC')
        GROUP BY relay) AS s ON s.relay = dictGetOrDefault('canon', 'canonical', toUInt64(a.id), a.id)
      WHERE {class:String} = 'known') AS r ON r.url = l.url
    WHERE {class:String} = 'known'
    GROUP BY l.pubkey, key)
  GROUP BY key

  UNION ALL
  SELECT if(pk8 IN (SELECT toFixedString(substring(pubkey, 1, 8), 8) FROM current
                    WHERE {class:String} = 'active' AND kind = 10002), 'listed', 'not_listed') AS key,
         uniqExact(pk8), 0, 0, 0
  FROM author_day
  WHERE {class:String} = 'active' AND day >= toStartOfMonth(toDate({d2:UInt16})) - INTERVAL 1 MONTH
    AND day < toStartOfMonth(toDate({d2:UInt16}))
  GROUP BY key)
