-- The authors by the age of their current follow list, in whole years of 365 days at the end of the insert day {d}; 0 for a
-- list dated after it (docs/spec/statistics.md#author-dist). A list at `meta` has its date, so it counts. FINAL gives one
-- row per author in the order of the key, with no group in memory.
INSERT INTO author_dist_next
SELECT 'list_age', toUInt32(if(w.1 < {d:UInt16} * 86400 + 86400, intDiv({d:UInt16} * 86400 + 86400 - w.1, 31536000), 0)) AS b,
       count(), {d:UInt16}
FROM current FINAL
WHERE kind = 3
GROUP BY b
