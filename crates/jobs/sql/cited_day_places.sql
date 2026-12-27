-- Takes out of cited_day_next the events of the insert day {d} that have a place among a range of the targets and none
-- among all of them (docs/spec/statistics.md#cited-day): the statement of a day ran for ranges of them.
DELETE FROM cited_day_next
WHERE ins = {d:UInt16} AND (ref, target) NOT IN (
  SELECT ref, target FROM cited_day_next WHERE ins = {d:UInt16}
  ORDER BY authors DESC, target
  LIMIT {places:UInt64} BY ref)
