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
  events AS (
    SELECT created_at, id, kind, pubkey AS author, size, first, vanished, write_relays, copies
    FROM month_events
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      -- an event with no body has no author
      AND pubkey != toFixedString('', 32)
      AND NOT restricted AND NOT superseded AND NOT deleted AND (expires = 0 OR expires >= toUnixTimestamp(cut))
      AND NOT has(vanished, 0)),
  -- a relay that holds the event: one array of them, joined in blocks. An expression that looks into the copies or the
  -- list once for each relay would hold them k times for an event with k relays. So the relays of the three stand in one
  -- order, and each looks at the one before it and the one after it: 0 vanished, 1 a copy, 2 declared
  holders AS (
    SELECT created_at, id, kind, author, size, first, givers,
           pair.1.1 AS r, pair.1.3 AS given, pair.1.4 AS served, pair.1.5 AS cause, 1 AS reached, pair.2 = r AS declared
    FROM (
      SELECT created_at, id, kind, author, size, first, arrayCount(copies.given) AS givers,
             arraySort(arrayConcat(
               arrayMap(r -> (r, 0, 0, 0, ''), vanished),
               arrayMap((r, given, served, removed) -> (r, 1, given, served, toString(removed)),
                        copies.relay, copies.given, copies.served, copies.removed),
               arrayMap(r -> (r, 2, 0, 0, ''), write_relays))) AS every,
             arrayPopBack(arrayPushFront(every.1, 0)) AS before,
             arrayPopFront(arrayPushBack(every.1, 0)) AS after,
             arrayMap(p -> (p.1, p.2),
                      arrayFilter((p, b) -> p.1.2 = 1 AND b != p.1.1, arrayZip(every, after), before)) AS all_pairs
      FROM events)
    ARRAY JOIN all_pairs AS pair
    WHERE served OR declared),
  -- a relay that the author declared and that does not hold it. The list stands once for the author, with those of its
  -- relays that were asked: a list can name every relay
  absent AS (
    SELECT e.created_at AS created_at, e.id AS id, e.kind AS kind, e.author AS author, e.size AS size, e.first AS first,
           e.givers AS givers, l.relay AS r, 0 AS given, 0 AS served, '' AS cause, 0 AS reached, 1 AS declared
    FROM (
      SELECT e.created_at AS created_at, e.id AS id, e.kind AS kind, e.author AS author, e.size AS size, e.first AS first,
             e.givers AS givers, v.t_from AS list
      FROM (SELECT created_at, id, kind, author, size, first, arrayCount(copies.given) AS givers FROM events) AS e
      ASOF INNER JOIN (SELECT pubkey, t_from FROM month_lists_part
                       WHERE relay = 0 AND t_from <= {b:UInt64} AND t_to > {a:UInt64} AND pubkey IN (SELECT author FROM events)) AS v
        ON v.pubkey = e.author AND v.t_from <= e.created_at) AS e
    INNER JOIN (
      SELECT DISTINCT pubkey, t_from, relay FROM month_lists_part
      WHERE relay != 0 AND t_from <= {b:UInt64} AND t_to > {a:UInt64} AND pubkey IN (SELECT author FROM events)
        AND relay IN (SELECT r FROM windows)) AS l ON l.pubkey = e.author AND l.t_from = e.list
    LEFT JOIN (
      SELECT author, relay, until_ca, 1 AS hit FROM month_vanished_part
      WHERE relay != 0 AND author IN (SELECT author FROM events)) AS v ON v.author = e.author AND v.relay = l.relay
    WHERE (v.hit = 0 OR v.until_ca < e.created_at)
      AND (e.created_at, e.id, l.relay) NOT IN (SELECT created_at, id, arrayJoin(write_relays) FROM events)),
  pairs AS (SELECT * FROM holders UNION ALL SELECT * FROM absent)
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
SETTINGS max_block_size = 8192, join_use_nulls = 0
