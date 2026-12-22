-- For each relay, how many of the (event, relay) pairs of author_relay come from authors whose current kind 10002 lists
-- the relay, with any marker, and how many authors (docs/spec/statistics.md#relay-declared).
INSERT INTO relay_declared_next
SELECT ar.relay, sum(ar.n), sumIf(ar.n, d.relay IS NOT NULL), count(), countIf(d.relay IS NOT NULL)
FROM (
  SELECT pk8, relay, sum(n) AS n FROM author_relay FINAL GROUP BY pk8, relay HAVING n > 0
) AS ar
LEFT JOIN (
  SELECT DISTINCT toFixedString(substring(l.pubkey, 1, 8), 8) AS pk8,
                  dictGetOrDefault('canon', 'canonical', toUInt64(r.id), r.id) AS relay
  FROM relay_list AS l INNER JOIN relays AS r ON r.url = l.url
) AS d ON d.pk8 = ar.pk8 AND d.relay = ar.relay
GROUP BY ar.relay
SETTINGS join_use_nulls = 1
