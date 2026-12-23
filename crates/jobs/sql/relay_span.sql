-- The first and the last created_at and local sighting of each relay (docs/spec/statistics.md#relay-span), from every
-- pair of day_pairs, not only the new ones: a local row can come after the first row of its pair, an imported one. The
-- same rows added again change nothing.
INSERT INTO relay_span_next
SELECT relay, min(created_at), max(created_at), min(fo), max(fo)
FROM day_pairs
WHERE readded = 0
GROUP BY relay
