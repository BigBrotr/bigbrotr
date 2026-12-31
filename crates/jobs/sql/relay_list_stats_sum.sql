-- The rows of relay_list_stats from those of its parts of the authors (docs/spec/statistics.md#relay-list-stats): an
-- author is in one part, so every number is their sum.
INSERT INTO relay_list_stats_next
SELECT class, key, sum(authors), sum(declarations), sum(write_authors), sum(read_authors), any(as_of)
FROM relay_list_stats_part
GROUP BY class, key
