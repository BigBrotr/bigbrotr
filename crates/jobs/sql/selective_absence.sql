-- The pairs of an event of one slice {a} to {b} with the ids {i} to {j} and a relay that could be expected to hold it: a
-- declared write relay of its author at created_at, or one that served it to this installation, with what the relay did
-- (docs/spec/statistics.md#selective-absence, conditions 1 to 5). The view expected_pairs ends condition 1: it needs the
-- whole month of the author.
INSERT INTO absence_pairs_slice
WITH
  toDateTime64(toDate({d:UInt16}) + 1, 3, 'UTC') AS cut,
  windows AS (
    SELECT r, groupArray((t_from, t_to, skipped, last, audit)) AS rows
    FROM (SELECT relay AS r, t_from, t_to, skipped, audit, max(ended) AS last
          FROM ok_windows(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}) GROUP BY r, t_from, t_to, skipped, audit)
    GROUP BY r),
  horizons AS (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, groupArray((t_from, t_min, skipped)) AS rows
    FROM retention WHERE t_from <= {b:UInt64} AND t_min > {a:UInt64} AND ins <= {d:UInt16} GROUP BY r),
  limits AS (
    SELECT relay AS r, JSONExtract(facts, 'limitation', 'max_content_length', 'Nullable(UInt64)') AS most FROM nip11_facts),
  pairs AS (
    SELECT created_at, id, kind, pubkey AS author, size, vanished, first, write_relays AS declared_on, copies.relay AS holders,
           arrayCount(x -> x.given, copies) AS givers,
           arrayJoin(arrayDistinct(arrayConcat(declared_on, arrayFilter((x, y) -> y, copies.relay, copies.served)))) AS r,
           indexOf(holders, r) AS place, place > 0 AS reached,
           reached AND copies.given[place] AS given, reached AND copies.served[place] AS served,
           if(reached, toString(copies.removed[place]), '') AS cause
    FROM month_events
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      -- an event with no body has no author
      AND pubkey != toFixedString('', 32)
      AND NOT restricted AND NOT superseded AND NOT deleted AND (expires = 0 OR expires >= toUnixTimestamp(cut)))
SELECT p.r, p.author, p.kind, p.created_at, p.id,
       multiIf(p.givers - p.given < 3, 'out', NOT p.reached, 'refused_or_never',
               p.cause = 'unexplained' AND p.given AND audited, 'removed', 'present') AS class,
       arrayExists(w -> w.5, asked) AS audited, has(p.declared_on, p.r) AS declared, p.served, p.reached
FROM pairs AS p
LEFT JOIN windows ON windows.r = p.r
LEFT JOIN limits ON limits.r = p.r
LEFT JOIN horizons ON horizons.r = p.r
-- the sessions that asked for the event an hour after it was first seen anywhere, or later
WHERE notEmpty(arrayFilter(w -> w.1 <= p.created_at AND p.created_at < w.2 AND w.4 >= p.first + toIntervalHour(1)
                                AND NOT arrayExists(s -> s.1 <= p.kind AND p.kind <= s.2, w.3), windows.rows) AS asked)
  AND NOT hasAny(p.vanished, [0, p.r]) AND ifNull(limits.most >= p.size, 1)
  -- below a horizon in force: any one, for a relay that never gave the event
  AND p.cause != 'retention' AND (p.reached OR NOT arrayExists(h -> h.1 <= p.created_at AND p.created_at < h.2
                                                             AND NOT arrayExists(s -> s.1 <= p.kind AND p.kind <= s.2, h.3),
                                                        horizons.rows))
