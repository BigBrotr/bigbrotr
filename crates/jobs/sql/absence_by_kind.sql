-- The events that each relay was expected to hold in the month {m}, and those missing there, per kind, from the working
-- table of the run (docs/spec/statistics.md#selective-absence).
INSERT INTO selective_absence_next
SELECT {m:UInt32}, relay, kind, count(), countIf(class = 'refused_or_never'), countIf(class = 'removed'),
       countIf(audited), {d:UInt16}
FROM expected_pairs
GROUP BY relay, kind
