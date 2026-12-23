-- What each relay did with the ids that the spot checks written on {d1} to {d2} asked it, per claim, for the asked_at
-- months {m1} to {m2} (docs/spec/statistics.md#id-checks). A row written again has the same asked_at, so FINAL merges the
-- partitions of these months alone: with its default the engine would read every month of samples.
INSERT INTO id_checks_next
SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canonical, toYYYYMM(asked_at) AS month, claim,
       ins, countIf(outcome = 'served'), countIf(outcome = 'not_served'), countIf(outcome = 'not_checkable')
FROM samples FINAL
WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16}
  AND toYYYYMM(asked_at) IN (SELECT toYYYYMM(asked_at) FROM samples
                             WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16}
                               AND toYYYYMM(asked_at) BETWEEN {m1:UInt32} AND {m2:UInt32})
GROUP BY canonical, month, claim, ins
SETTINGS defer_partition_pruning_after_final = 0
