-- The events of each key and kind (docs/spec/statistics.md#author-kind), from day_new. n is a sum: the rows of a day go
-- in place once (docs/spec/statistics.md#sum-once).
INSERT INTO author_kind_next
SELECT pubkey, kind, count(), min(created_at), max(created_at), min(fi)
FROM day_new
WHERE readded = 0
GROUP BY pubkey, kind
