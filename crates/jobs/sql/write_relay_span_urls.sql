-- The different URLs of the lists of kind 10002 of the authors {p} to {q} that are new since {d1}, for the URL
-- rules (docs/spec/statistics.md#relay-urls). One of more than 8,192 bytes is left out: the rules take 2,048
-- characters at most, so the rest of it would be the spaces at its ends, which they cut away.
INSERT INTO relay_urls_slice
SELECT t[2] AS url, '' AS canonical
FROM events ARRAY JOIN tags AS t
WHERE kind = 10002 AND insert_day BETWEEN {d1:UInt16} AND {d2:UInt16}
  AND (kind, pubkey, created_at, id) IN (
    SELECT kind, author, created_at, id FROM list_versions
    WHERE kind = 10002 AND now = 1 AND tags_known = 1 AND author BETWEEN unhex({p:String}) AND unhex({q:String}))
  AND t[1] = 'r' AND url != '' AND length(url) <= 8192
GROUP BY url
SETTINGS max_block_size = 128, use_query_condition_cache = 0  -- as in day_bodies.sql
