-- How the events, the kinds, the time between the first and the last created_at and the first insert month are spread
-- over the authors, and the keys with gift wraps only (docs/spec/statistics.md#author-dist), for the keys that start with
-- the byte {c}, from author_kind. An author can sign any date, and log2 of a number above 2^48 can round up to the next
-- whole one: the bits of `life` above 2^32 are counted apart. `greatest`: the engine can compute a branch that no row
-- takes, and refuses the infinity of log2(0) there.
INSERT INTO author_dist_next
SELECT m.1 AS metric, m.2 AS b, count(), {d:UInt16}
FROM (
  SELECT toUInt64(last - first) AS life,
         if(kinds = 0, [('gift_wrap_keys', toUInt32(0))],
            [('events', toUInt32(floor(log2(greatest(events, 1))) + 1)),
             ('kinds', toUInt32(least(kinds, 50))),
             ('lifetime', toUInt32(multiIf(life = 0, 0, life < 4294967296, floor(log2(greatest(life, 1))) + 1,
                                           floor(log2(greatest(intDiv(life, 4294967296), 1))) + 33))),
             ('first_ins', toUInt32(toYYYYMM(toDate(ins))))]) AS ms
  FROM (
    SELECT sumIf(n, kind != 1059) AS events, countIf(kind != 1059) AS kinds, minIf(first_ca, kind != 1059) AS first,
           maxIf(last_ca, kind != 1059) AS last, minIf(first_ins, kind != 1059) AS ins
    FROM (
      SELECT pubkey, kind, sum(n) AS n, min(first_ca) AS first_ca, max(last_ca) AS last_ca, min(first_ins) AS first_ins
      FROM author_kind
      WHERE pubkey BETWEEN toFixedString(char({c:UInt8}), 32)
                       AND toFixedString(concat(char({c:UInt8}), repeat(char(255), 31)), 32)
      GROUP BY pubkey, kind)
    GROUP BY pubkey))
ARRAY JOIN ms AS m
GROUP BY metric, b
SETTINGS optimize_aggregation_in_order = 1
