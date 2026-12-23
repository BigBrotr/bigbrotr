-- The events per number of distinct content groups among the relays seen holding them, and kind, for one slice {a} to
-- {b} of the month {m} with the ids {i} to {j} (docs/spec/statistics.md#replication-month). {relays} and {groups}: the
-- relays that are not the lowest one of their group in overlap of {m}, each with that lowest one; every other relay
-- stands for itself.
INSERT INTO replication_month_slice
SELECT {m:UInt32}, kind, 'content_groups', k, count(), {d:UInt16}
FROM (
  SELECT any(kind) AS kind,
         uniqExact(transform(dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canon,
                             {relays:Array(UInt32)}, {groups:Array(UInt32)}, canon)) AS k
  FROM sightings
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins <= {d:UInt16}
    AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
  GROUP BY created_at, id)
GROUP BY kind, k
SETTINGS optimize_aggregation_in_order = 1
