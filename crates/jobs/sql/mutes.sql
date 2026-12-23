-- The public mutes of the authors whose key starts with the byte {c}: the valid p tags of the current kind 10000 of
-- each, no key twice, no self-mute and no key of 32 zero bytes (docs/spec/statistics.md#mutes). The encrypted part of a
-- list is in its content, which is never read.
INSERT INTO mutes_next
SELECT DISTINCT unhex(t[2]) AS dst, e.pubkey AS src
FROM events AS e ARRAY JOIN e.tags AS t
WHERE (e.kind, e.pubkey, e.created_at, e.id) IN (
    SELECT 10000, pubkey, w.1, bitNot(w.2)
    FROM (
      SELECT pubkey, max(w) AS w FROM current
      WHERE kind = 10000 AND pubkey BETWEEN toFixedString(char({c:UInt8}), 32)
                                        AND toFixedString(concat(char({c:UInt8}), repeat(char(255), 31)), 32)
      GROUP BY pubkey))
  AND e.kind = 10000
  AND t[1] = 'p' AND match(t[2], '^[0-9a-f]{64}$') AND t[2] != repeat('0', 64) AND unhex(t[2]) != e.pubkey
