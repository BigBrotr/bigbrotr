-- The spans of `created_at` that hold the events of a relay, each of `span_ids` ids, and more only by the ids of its
-- last second. They follow from the ids alone, so the same rows give the same files.
SELECT min(created_at) AS first, max(created_at) AS last
FROM (
  SELECT created_at, n, sum(n) OVER (ORDER BY created_at ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS run
  FROM (SELECT created_at, uniqExact(id) AS n FROM copy_changes
        WHERE relay_url_id IN (SELECT id FROM relay_urls
                        WHERE dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(id), id) = {relay:UInt32})
          AND created_at BETWEEN {from:UInt64} AND {to:UInt64} AND insert_day <= {as_of:UInt16}
        GROUP BY created_at)
)
GROUP BY intDiv(run - n, {span_ids:UInt64}) AS span
ORDER BY span
SETTINGS optimize_aggregation_in_order = 1, max_block_size = 8192
