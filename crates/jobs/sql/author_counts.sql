-- The counts of each key per insert day (docs/spec/statistics.md#author-counts), from day_new and its facets: the notes
-- and reports that it signed, and the reactions and reports of others that name it. A key that others name can have no
-- event: then its first_ca is the largest number. An event signed with a one-time key has no author. One of a restricted
-- kind counts in nothing: these rows and the assertions made from them go to everybody, and its time would say that the
-- key has one. An event of a removed month that came again counts in nothing either. The key is a substring: a cast of
-- the FixedString cuts the zero bytes at its end, and the key that others name keeps them. {into}: author_counts_next,
-- or the author_counts_part of a rebuild (docs/spec/statistics.md#rebuild).
INSERT INTO {into:Identifier}
WITH signed AS (
  SELECT kind, pubkey, created_at, level, fi, facets FROM day_new
  WHERE readded = 0 AND kind NOT IN one_time_kinds AND NOT has({restricted:Array(UInt16)}, kind)
),
counts AS (
  SELECT substring(pubkey, 1, 32) AS key, fi, min(created_at) AS first, countIf(hasAny(facets, [('note', 'note'), ('note', 'quote')])) AS posts,
         countIf(has(facets, ('note', 'reply'))) AS replies, 0 AS reactions, 0 AS reports,
         countIf(kind = 1984 AND level != 'meta') AS sent
  FROM signed GROUP BY key, fi
  UNION ALL
  SELECT f.2 AS key, fi, 18446744073709551615, 0, 0, countIf(f.1 = 'reacted'), countIf(f.1 = 'reported'), 0
  FROM signed ARRAY JOIN facets AS f WHERE f.1 IN ('reacted', 'reported') GROUP BY key, fi)
SELECT toFixedString(key, 32), fi, min(first), sum(posts), sum(replies), sum(reactions), sum(reports), sum(sent)
FROM counts GROUP BY key, fi
