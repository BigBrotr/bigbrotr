-- The events per number of holders and kind, counted in two ways, for one slice {a} to {b} of the month {m} with the ids
-- {i} to {j} (docs/spec/statistics.md#replication-month). content_groups: the distinct content groups among the relays
-- seen holding the event; {relays} and {groups} are the relays that are not the lowest one of their group in overlap of
-- {m}, each with that lowest one, and every other relay stands for itself. held_at_last_audit: these relays less those
-- with a removal of the event in force at the end of {d}; an event that every one of them removed counts at k = 0.
INSERT INTO replication_month_slice
SELECT {m:UInt32}, e.kind, c.1 AS count_by, c.2 AS k, count(), {d:UInt16}
FROM (
  SELECT created_at, id, any(kind) AS kind,
         uniqExact(dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canon) AS held,
         uniqExact(transform(canon, {relays:Array(UInt32)}, {groups:Array(UInt32)}, canon)) AS content
  FROM sightings
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins <= {d:UInt16}
    AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
  GROUP BY created_at, id) AS e
LEFT JOIN (
  SELECT created_at, id, count() AS removed
  FROM removals_in_force(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String}, d = {d:UInt16})
  GROUP BY created_at, id) AS r ON r.created_at = e.created_at AND r.id = e.id
ARRAY JOIN [('content_groups', e.content), ('held_at_last_audit', toUInt64(e.held - r.removed))] AS c
GROUP BY e.kind, count_by, k
SETTINGS optimize_aggregation_in_order = 1, join_use_nulls = 0
