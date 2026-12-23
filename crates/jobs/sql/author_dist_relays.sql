-- The authors per number of relays that an event of theirs was seen on (docs/spec/statistics.md#author-dist), for the
-- keys that start with the byte {c}, from author_relay.
INSERT INTO author_dist_next
SELECT 'seen_on_relays', toUInt32(least(relays, 100)) AS b, count(), {d:UInt16}
FROM (
  SELECT count() AS relays
  FROM (
    SELECT pk8, relay FROM author_relay FINAL
    WHERE pk8 BETWEEN toFixedString(char({c:UInt8}), 8)
                  AND toFixedString(concat(char({c:UInt8}), repeat(char(255), 7)), 8)
    GROUP BY pk8, relay
    HAVING sum(n) > 0)
  GROUP BY pk8)
GROUP BY b
SETTINGS optimize_aggregation_in_order = 1
