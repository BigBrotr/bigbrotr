-- The rows of relay_removal_month from the slices of its step and from its windows
-- (docs/spec/statistics.md#relay-removal-month): each of them can have a part of one key.
INSERT INTO relay_removal_month_next
SELECT relay, month, w_month, ins, sum(retention), sum(superseded), sum(deleted), sum(expired), sum(unexplained),
       sum(back), sum(audited)
FROM relay_removal_month_part GROUP BY relay, month, w_month, ins
