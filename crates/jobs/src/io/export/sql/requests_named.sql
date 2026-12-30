-- The requests to delete and to vanish that name a row of one file of `events`, from the whole record up to the cut, each
-- once for each way in which it names one; and with `inside` the requests that are rows of the file: a request that is a
-- row of any file stands in `events` already. A request to vanish from some relays is here too: the reads about these
-- relays mark by it (docs/spec/data.md#current-state). The sets follow from the rows of the file, as in `events.sql`.
INSERT INTO named (k1, k2, k3, k4, weight, level, inside)
WITH
{{own}},
  asked AS (
    SELECT kind, pubkey, created_at, id, toString(level) AS level, t[1] AS tag, t[2] AS target,
           toFixedString(unhex(if(match(target, '^[0-9a-f]{64}$'), target, repeat('0', 64))), 32) AS event,
           320 + if(events.level = 'full', content_len, 0)
             + arraySum(x -> 16 + arraySum(y -> 8 + length(y), x), tags) AS weight
    FROM events ARRAY JOIN tags AS t
    WHERE kind IN (5, 62) AND ins <= {as_of:UInt16}
      AND (kind = 5 AND t[1] IN ('e', 'a') OR kind = 62 AND t[1] = 'relay')
      AND pubkey BETWEEN unhex({author_from:String}) AND unhex({author_to:String}))
SELECT DISTINCT kind, pubkey, created_at, id, weight, level, false
FROM asked
WHERE kind = 5 AND tag = 'e' AND (pubkey, event) IN (SELECT k2, k4 FROM own WHERE k1 NOT IN (5, 62))
UNION ALL
SELECT DISTINCT a.kind, a.pubkey, a.created_at, a.id, a.weight, a.level, false
FROM asked AS a
INNER JOIN (SELECT k2, concat(toString(k1), ':', lower(hex(k2)), ':',
                              if(k1 >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')) AS coordinate, min(k3) AS first
            FROM own WHERE k1 IN (0, 3) OR k1 BETWEEN 10000 AND 19999 OR k1 BETWEEN 30000 AND 39999
            GROUP BY k2, coordinate) AS v
        ON v.k2 = a.pubkey AND v.coordinate = a.target
WHERE a.kind = 5 AND a.tag = 'a' AND v.first <= a.created_at
UNION ALL
SELECT DISTINCT a.kind, a.pubkey, a.created_at, a.id, a.weight, a.level, false
FROM asked AS a
INNER JOIN (SELECT k2, min(k3) AS first FROM own GROUP BY k2) AS v ON v.k2 = a.pubkey
WHERE a.kind = 62 AND v.first <= a.created_at
UNION ALL
SELECT k1, k2, k3, k4, 0, '', true
FROM own WHERE k1 IN (5, 62)
