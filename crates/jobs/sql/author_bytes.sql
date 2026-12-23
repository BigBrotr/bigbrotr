-- The first bytes of the keys of author_kind and author_relay: the chunks of author_dist
-- (docs/spec/statistics.md#author-dist).
SELECT DISTINCT c FROM (
  SELECT DISTINCT reinterpretAsUInt8(substring(pubkey, 1, 1)) AS c FROM author_kind
  UNION ALL
  SELECT DISTINCT reinterpretAsUInt8(substring(pk8, 1, 1)) FROM author_relay)
ORDER BY c
