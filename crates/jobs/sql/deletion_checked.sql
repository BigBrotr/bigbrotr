-- The checks of the targets {p} to {q} of the month, {first} to {last}, up to the insert day {d}: the ids that a relay was
-- asked for because their author had asked to delete them (docs/spec/statistics.md#deletion-compliance). `samples` is in the
-- order of its relays, so a slice would read it whole.
INSERT INTO deletion_checked_slice
SELECT created_at, id, relay, session, asked_at, outcome = 'served', outcome != 'not_checkable'
FROM samples FINAL
WHERE claim = 'deleted_target' AND ins <= {d:UInt16} AND created_at BETWEEN {first:UInt64} AND {last:UInt64}
  AND id BETWEEN unhex({p:String}) AND unhex({q:String})
