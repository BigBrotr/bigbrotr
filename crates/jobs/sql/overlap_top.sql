-- The stored set of overlap for the month {m} (docs/spec/statistics.md#overlap): the {top_relays} canonical relays with
-- the most events up to the insert day {d}, from relay_day; a tie goes to the lower id.
SELECT relay FROM relay_day FINAL
WHERE multiIf(day < '2020-01-01', 0, day >= '2040-01-01', 1, toYYYYMM(day)) = {m:UInt32} AND ins <= {d:UInt16}
GROUP BY relay
ORDER BY sum(n) DESC, relay
LIMIT {top_relays:UInt32}
