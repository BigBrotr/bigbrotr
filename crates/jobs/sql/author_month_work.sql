-- The events of each author and kind in the month {m} (docs/spec/statistics.md#author-volume-month, step 1), for the
-- kinds {first} to {last} of the authors {p} to {q}. A part is never a range of created_at or of ids: it would write an
-- author of a kind twice, and author_volume_month.sql would count two. The inner grouping takes each event once, in the
-- order of the events key, whatever the parts hold.
INSERT INTO author_month_work_slice
SELECT pubkey, kind, count()
FROM (
  SELECT kind, pubkey, created_at, id FROM events
  WHERE multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                toYYYYMM(toDateTime(least(created_at, 4294967295)))) = {m:UInt32}
    AND kind BETWEEN {first:UInt16} AND {last:UInt16} AND kind NOT IN one_time_kinds
    AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
    AND ins <= {d:UInt16}
  GROUP BY kind, pubkey, created_at, id)
GROUP BY kind, pubkey
SETTINGS optimize_aggregation_in_order = 1
