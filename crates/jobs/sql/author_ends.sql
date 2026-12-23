-- The lowest and the highest of the authors {p} to {q} with an event of the kind {first} in the month {m}, up to the
-- insert day {d} (docs/spec/statistics.md#slice-cut).
SELECT min(pubkey) AS least, max(pubkey) AS most FROM events
WHERE multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
              toYYYYMM(toDateTime(least(created_at, 4294967295)))) = {m:UInt32}
  AND kind = {first:UInt16} AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String}) AND ins <= {d:UInt16}
