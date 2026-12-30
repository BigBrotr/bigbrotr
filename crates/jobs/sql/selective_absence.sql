-- The pairs of an event of one slice {a} to {b} with the ids {i} to {j} and a relay that could be expected to hold it: a
-- declared write relay of its author at created_at, or one that served it to this installation, with what the relay did
-- (docs/spec/statistics.md#selective-absence, conditions 1 to 5). The view expected_pairs ends condition 1: it needs the
-- whole month of the author.
INSERT INTO absence_pairs_slice
WITH
  toDateTime64(toDate({d:UInt16}) + 1, 3, 'UTC') AS cut,
  windows AS (
    SELECT r, groupArray((t_from, t_to, skipped, last, audit)) AS rows
    FROM (SELECT relay AS r, t_from, t_to, skipped, audit, max(asked_at) AS last
          FROM ok_windows(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}) GROUP BY r, t_from, t_to, skipped, audit)
    GROUP BY r),
  limits AS (
    SELECT relay AS r, JSONExtract(facts, 'limitation', 'max_content_length', 'Nullable(UInt64)') AS most FROM nip11_facts),
  -- a relay that holds the event, or that its author declares: one array of them, joined in blocks. An expression that
  -- looks into the copies, the list or the vanished relays once for each relay would hold them k times for an event
  -- with k relays, and a list or a request to vanish can name every relay. So the relays of the three stand in one
  -- order, and each looks at the one before it and the one after it: 0 vanished, 1 a copy, 2 declared
  pairs AS (
    SELECT created_at, id, kind, author, size, first, givers,
           pair.1.1 AS r, pair.1.3 AS given, pair.1.4 AS served, pair.1.5 AS cause, pair.1.6 AS reached,
           pair.1.2 = 2 OR pair.2 = r AS declared
    FROM (
      SELECT created_at, id, kind, pubkey AS author, size, first, arrayCount(copies.given) AS givers,
             arraySort(arrayConcat(
               arrayMap(r -> (r, 0, 0, 0, '', 0), arrayDistinct(vanished)),
               arrayMap((r, given, served, removed) -> (r, 1, given, served, toString(removed), 1),
                        copies.relay, copies.given, copies.served, copies.removed),
               arrayMap(r -> (r, 2, 0, 0, '', 0), arrayDistinct(write_relays)))) AS every,
             arrayPopBack(arrayPushFront(every.1, 0)) AS before,
             arrayPopFront(arrayPushBack(every.1, 0)) AS after,
             arrayMap(p -> (p.1, p.2),
                      arrayFilter((p, b) -> p.1.2 != 0 AND b != p.1.1, arrayZip(every, after), before)) AS all_pairs
      FROM month_events
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        -- an event with no body has no author
        AND pubkey != toFixedString('', 32)
        AND NOT restricted AND NOT superseded AND NOT deleted AND (expires = 0 OR expires >= toUnixTimestamp(cut))
        AND NOT has(vanished, 0))
    ARRAY JOIN all_pairs AS pair
    WHERE served OR declared)
SELECT p.r, p.author, p.kind, p.created_at, p.id,
       multiIf(p.givers - p.given < 3, 'out', NOT p.reached, 'refused_or_never',
               p.cause = 'unexplained' AND p.given AND audited, 'removed', 'present') AS class,
       arrayExists(w -> w.5, asked) AS audited, p.declared, p.served, p.reached
FROM pairs AS p
LEFT JOIN windows ON windows.r = p.r
LEFT JOIN limits ON limits.r = p.r
ASOF LEFT JOIN horizon_kinds(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}) AS q ON q.r = p.r AND q.k_from <= p.kind
ASOF LEFT JOIN horizon_steps(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}) AS s
  ON s.r = p.r AND s.k_from = q.k_from AND s.t_from <= p.created_at
-- the sessions that began to ask for the event an hour after it was first seen anywhere, or later
WHERE notEmpty(arrayFilter(w -> w.1 <= p.created_at AND p.created_at < w.2 AND w.4 >= p.first + toIntervalHour(1)
                                AND NOT arrayExists(s -> s.1 <= p.kind AND p.kind <= s.2, w.3), windows.rows) AS asked)
  AND ifNull(limits.most >= p.size, 1)
  -- below a horizon in force: any one, for a relay that never gave the event
  AND p.cause != 'retention' AND (p.reached OR s.last = toDateTime64(0, 3, 'UTC'))
SETTINGS max_block_size = 8192
