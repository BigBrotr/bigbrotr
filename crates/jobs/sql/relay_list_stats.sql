-- What the current relay lists of the authors {p} to {q} declare, one {class} per send
-- (docs/spec/statistics.md#relay-list-stats), at the end of the insert day {d2}: the engine reads nothing for the other
-- classes. The URLs of a list are those of relay_list, where one URL can stand with two markers; a list with none, the
-- age of a list and the authors with one are from `current`.
INSERT INTO relay_list_stats_slice
SELECT {class:String}, key, authors, declarations, write_authors, read_authors, {d2:UInt16}
FROM (
  SELECT toString(relay) AS key, count() AS authors, sum(urls) AS declarations, countIf(writes) AS write_authors,
         countIf(reads) AS read_authors
  FROM (
    SELECT l.pubkey, r.relay AS relay, uniqExact(l.url) AS urls, max(l.marker != 'read') AS writes,
           max(l.marker != 'write') AS reads
    FROM relay_list AS l
    INNER JOIN (
      SELECT url, dictGetOrDefault('canon', 'canonical', toUInt64(id), id) AS relay FROM relays
      WHERE {class:String} = 'relay') AS r ON r.url = l.url
    WHERE {class:String} = 'relay' AND l.pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
    GROUP BY l.pubkey, relay)
  GROUP BY relay

  UNION ALL
  SELECT toString(least(urls, 20)) AS key, count(), 0, 0, 0
  FROM (
    SELECT uniqExactIf(url, url != '') AS urls
    FROM (
      SELECT pubkey, url FROM relay_list
      WHERE {class:String} = 'size' AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
      UNION ALL
      SELECT pubkey, '' FROM current                                                     -- a list with no URL too
      WHERE {class:String} = 'size' AND kind = 10002 AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String}))
    GROUP BY pubkey)
  GROUP BY key

  UNION ALL
  SELECT toString(if(at < {d2:UInt16} * 86400 + 86400, intDiv({d2:UInt16} * 86400 + 86400 - at, 31536000), 0)) AS key,
         count(), 0, 0, 0
  FROM (
    SELECT max(w).1 AS at FROM current
    WHERE {class:String} = 'age' AND kind = 10002 AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
    GROUP BY pubkey)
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
    WHERE {class:String} = 'known' AND l.pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
    GROUP BY l.pubkey, key)
  GROUP BY key

  UNION ALL
  SELECT if(pk8 IN (SELECT toFixedString(substring(pubkey, 1, 8), 8) FROM current
                    WHERE {class:String} = 'active' AND kind = 10002
                      AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})), 'listed', 'not_listed') AS key,
         uniqExact(pk8), 0, 0, 0
  FROM author_day
  WHERE {class:String} = 'active' AND day >= toStartOfMonth(toDate({d2:UInt16})) - INTERVAL 1 MONTH
    AND day < toStartOfMonth(toDate({d2:UInt16}))
    AND pk8 BETWEEN toFixedString(unhex(substring({p:String}, 1, 16)), 8) AND toFixedString(unhex(substring({q:String}, 1, 16)), 8)
  GROUP BY key)
-- The end of a span has many values, so the engine takes the lists that stand for a few rows and would hold them for the
-- join, not the registry: 1,759 MiB for 1 M authors, and 465 so (measured)
SETTINGS query_plan_join_swap_table = 'false'
