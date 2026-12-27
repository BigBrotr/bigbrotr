-- The different URLs of the vanish requests (kind 62) of day_new, of one slice {a} to {b} of created_at with the ids {i}
-- to {j}, for the URL rules (docs/spec/statistics.md#relay-urls). One of more than 8,192 bytes is left out, as in
-- write_relay_span_urls.sql.
INSERT INTO relay_urls_slice
SELECT t[2] AS url, '' AS canonical
FROM day_new ARRAY JOIN tags AS t
WHERE kind = 62 AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND t[1] = 'relay' AND url NOT IN ('', 'ALL_RELAYS') AND length(url) <= 8192
GROUP BY url
