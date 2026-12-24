-- The new events per facet value, author, day of created_at and kind (docs/spec/statistics.md#day-tags), one slice {a}
-- to {b} of created_at, from the facets of day_new. Two slices that cut a day give two rows of a key: a step adds them up.
-- The facets reacted and reported name an author and cited an event, not a value: author_counts and cited_day read them
-- from day_new.
INSERT INTO day_tags_slice
SELECT f.1 AS facet, f.2 AS value, toFixedString(substring(pubkey, 1, 8), 8) AS pk8,
       toDate(toDateTime(least(created_at, 4294967295))) AS day, kind, fi, count()
FROM day_new
ARRAY JOIN facets AS f
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND readded = 0 AND f.1 NOT IN ('reacted', 'reported', 'cited')
GROUP BY facet, value, pk8, day, kind, fi
