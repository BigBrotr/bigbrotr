-- How complete the history of the created_at window [{from}, {to}) is now: the relays that collect read since {from}, and
-- those of them whose sessions covered it. The rule is that of a month in denominators.sql (docs/spec/statistics.md
-- #coverage), for any window and up to now: `coverage_span` has the days that its step has closed, `sessions` the rest.
-- A window can be shorter than the day after which a live session is renewed, so a relay counts as read up to the end
-- of its last session (`collect_span`), and one with an open session, whose row has no end yet, always.
-- {kinds}: the kinds of the count; empty: every kind that history asks for, all but the runs {cfg_skipped}. {relay}: the
-- one canonical relay that is asked for, 0 for all.
WITH
  (SELECT max(done_ins) FROM derived_state FINAL WHERE tbl = 'coverage_span') AS closed,
  if(closed = 0, toDateTime64(0, 3, 'UTC'), toDateTime64(toDate(closed) + 1, 3, 'UTC')) AS cut,
  toDateTime64(toUInt32(least({from:UInt64}, 4294967295)), 3, 'UTC') AS start,
  -- the closed windows after the cut, and with no window the open sessions: one read of `sessions` for both
  windows AS (
    SELECT relay AS r, access, method, s.1 AS t_from, s.2 AS t_to, s.3 AS skipped, 0 AS found, 0 AS is_open
    FROM coverage_span FINAL ARRAY JOIN spans AS s
    WHERE closed > 0 AND s.1 < {to:UInt64} AND s.2 > {from:UInt64}
    UNION ALL
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, access, method,
           if(is_open, 0, t_from), if(is_open, 0, t_to),
           if(JSONHas(filter, 'kept'),
              arrayFilter(k -> k.1 <= k.2, arrayZip(arrayPushFront(arrayMap(k -> k.2 + 1,
                                                      JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept), 0),
                                                    arrayPushBack(arrayMap(k -> k.1 - 1, kept), 65535))),
              JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped,
           if(is_open, 0, found), status = 'open' AS is_open
    FROM sessions FINAL
    WHERE status = 'open' OR method IN ('req', 'neg') AND ended >= cut AND sessions.t_from < {to:UInt64}),
  -- of each access and method: its seconds inside the window, and the kinds that a session there did not ask for
  history AS (
    SELECT r, sum(greatest(0, toInt64(b) - toInt64(greatest(a, reach)))) AS covered_s,
           groupUniqArrayArrayIf(skipped, a < b) AS skips, sum(found) AS given, max(is_open) AS is_read
    FROM (SELECT r, access, method, skipped, found, is_open,
                 greatest(t_from, {from:UInt64}) AS a, least(t_to, {to:UInt64}) AS b,
                 max(b) OVER (PARTITION BY r, access, method ORDER BY a, b
                              ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
          FROM windows)
    GROUP BY r, access, method),
  -- the relays that collect read since the start, each with whether its sessions covered the window
  read AS (
    SELECT r, sum(given) AS given, max(is_whole) AS is_whole
    FROM (SELECT r, given, is_read,
                 covered_s >= 0.9 * ({to:UInt64} - {from:UInt64})
                 AND if(empty({kinds:Array(UInt16)}),
                        arrayAll(k -> arrayExists(c -> c.1 <= k.1 AND k.2 <= c.2, {cfg_skipped:Array(Tuple(UInt16, UInt16))}), skips),
                        NOT arrayExists(k -> arrayExists(x -> x BETWEEN k.1 AND k.2, {kinds:Array(UInt16)}), skips)) AS is_whole
          FROM history
          UNION ALL
          -- one row of an address that is late enough is enough: no FINAL
          SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay), 0, 1, 0 FROM collect_span
          WHERE last_at >= start)
    WHERE {relay:UInt32} = 0 OR r = {relay:UInt32}
    GROUP BY r HAVING max(is_read)),
  -- a relay whose oldest event is younger than the window held nothing of it; one that `relay_span` does not have yet
  -- has what the sessions since then gave
  held AS (SELECT relay AS r, 1 AS is_there, min(first_ca) AS first FROM relay_span GROUP BY relay),
  gone AS (
    SELECT DISTINCT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, 1 AS is_gone FROM retention
    WHERE t_from < t_min AND t_from < {to:UInt64} AND t_min > {from:UInt64})
SELECT count() AS relays_collected,
       countIf(read.is_whole AND NOT g.is_gone AND if(h.is_there, h.first < {to:UInt64}, read.given > 0)) AS relays_covered,
       ifNull(relays_covered / nullIf(relays_collected, 0) < 0.8, 1) AS low_coverage
FROM read
LEFT JOIN held AS h ON h.r = read.r
LEFT JOIN gone AS g ON g.r = read.r
