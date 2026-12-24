-- The keys of author_counts by the reports of others that name them, up to the insert day {d}
-- (docs/spec/statistics.md#author-dist). The buckets are those of `events`, and 0: none. With no report at all there is no
-- row: the record can lack them because the kind 1984 is not stored, or stored at `meta`.
INSERT INTO author_dist_next
SELECT 'reports_recd', if(reports = 0, 0, toUInt32(floor(log2(greatest(reports, 1))) + 1)) AS b, count(), {d:UInt16}
FROM (SELECT sum(reports_recd) AS reports FROM author_counts FINAL WHERE ins <= {d:UInt16} GROUP BY pubkey)
GROUP BY b
QUALIFY max(b) OVER () > 0
SETTINGS optimize_aggregation_in_order = 1
