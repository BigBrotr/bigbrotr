-- The r tags of the current kind 10002 of the authors whose key starts with the byte {c}, for the URL rules
-- (docs/spec/statistics.md#relay-list). A marker other than read and write is ''.
SELECT hex(e.pubkey) AS author, t[2] AS url, if(t[3] IN ('read', 'write'), t[3], '') AS marker
FROM events AS e ARRAY JOIN e.tags AS t
WHERE (e.kind, e.pubkey, e.created_at, e.id) IN (
    SELECT 10002, pubkey, w.1, bitNot(w.2)
    FROM (
      SELECT pubkey, max(w) AS w FROM current
      WHERE kind = 10002 AND pubkey BETWEEN toFixedString(char({c:UInt8}), 32)
                                        AND toFixedString(concat(char({c:UInt8}), repeat(char(255), 31)), 32)
      GROUP BY pubkey))
  AND e.kind = 10002
  AND t[1] = 'r' AND t[2] != ''
