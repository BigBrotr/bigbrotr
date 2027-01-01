-- What the rule of what is kept took of the events that were counted, as the text of an array: a time of `created_at` and the
-- kinds as runs. A kind that it does not keep went with all that was written until then.
SELECT toString(groupArray((created_from, until, kinds)))
FROM (
  SELECT created_from, max(least(created_to, toUInt64(toUnixTimestamp(at)))) AS until, kinds
  FROM not_read FINAL WHERE why = 'rule' GROUP BY created_from, kinds)
