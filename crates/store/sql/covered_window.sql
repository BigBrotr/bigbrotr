-- How complete the history of the created_at window [{from}, {to}) is now: the relays that collect read since {from}, and
-- those of them whose sessions covered it. The rule is that of a month in denominators.sql (docs/spec/statistics.md
-- #coverage), for any window and up to now: `coverage_span` has the days that its step has closed, `sessions` the rest.
-- A window can be shorter than the day after which a live session is renewed, so a session counts here from its end and
-- not from its start, and an open one, whose row has no end yet, always.
-- {kinds}: the kinds of the count; empty: every kind that history asks for, all but the runs {cfg_skipped}. {relay}: the
-- one canonical relay that is asked for, 0 for all.
WITH
  (SELECT max(done_ins) FROM derived_state FINAL WHERE tbl = 'coverage_span') AS closed,
  if(closed = 0, toDateTime64(0, 3, 'UTC'), toDateTime64(toDate(closed) + 1, 3, 'UTC')) AS cut,
  toDateTime64(toUInt32(least({from:UInt64}, 4294967295)), 3, 'UTC') AS start,
  read AS (
    SELECT DISTINCT dictGetOrDefault('canon', 'canonical', toUInt64(address), address) AS r
    FROM (SELECT relay AS address FROM sessions FINAL WHERE ended >= start OR status = 'open'
          UNION ALL
          -- the projection `last_check` answers this: the rows of the census, the most of `checks`, are not read
          SELECT relay AS address FROM checks
          WHERE type IN ('open', 'read') AND method = 128 AND relay != 0 GROUP BY relay HAVING max(at) >= start)
    WHERE {relay:UInt32} = 0 OR r = {relay:UInt32}),
  windows AS (
    SELECT relay AS r, access, method, s.1 AS t_from, s.2 AS t_to, s.3 AS skipped, 0 AS found
    FROM coverage_span FINAL ARRAY JOIN spans AS s
    WHERE closed > 0 AND s.1 < {to:UInt64} AND s.2 > {from:UInt64}
    UNION ALL
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, access, method, t_from, t_to,
           if(JSONHas(filter, 'kept'),
              arrayFilter(k -> k.1 <= k.2, arrayZip(arrayPushFront(arrayMap(k -> k.2 + 1,
                                                      JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept), 0),
                                                    arrayPushBack(arrayMap(k -> k.1 - 1, kept), 65535))),
              JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped,
           found
    FROM sessions FINAL
    WHERE method IN ('req', 'neg') AND status != 'open' AND ended >= cut AND t_from < {to:UInt64}),
  -- of each access and method: its seconds inside the window, and the kinds that a session there did not ask for
  history AS (
    SELECT r, sum(greatest(0, toInt64(b) - toInt64(greatest(a, reach)))) AS covered_s,
           groupUniqArrayArrayIf(skipped, a < b) AS skips, sum(found) AS given
    FROM (SELECT r, access, method, skipped, found, greatest(t_from, {from:UInt64}) AS a, least(t_to, {to:UInt64}) AS b,
                 max(b) OVER (PARTITION BY r, access, method ORDER BY a, b
                              ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
          FROM windows)
    GROUP BY r, access, method),
  covering AS (
    SELECT r, sum(given) AS given,
           max(covered_s >= 0.9 * ({to:UInt64} - {from:UInt64})
               AND if(empty({kinds:Array(UInt16)}),
                      arrayAll(k -> arrayExists(c -> c.1 <= k.1 AND k.2 <= c.2, {cfg_skipped:Array(Tuple(UInt16, UInt16))}), skips),
                      NOT arrayExists(k -> arrayExists(x -> x BETWEEN k.1 AND k.2, {kinds:Array(UInt16)}), skips))) AS is_whole
    FROM history GROUP BY r),
  -- a relay whose oldest event is younger than the window held nothing of it; one that `relay_span` does not have yet
  -- has what the sessions since then gave
  held AS (SELECT relay AS r, 1 AS is_there, min(first_ca) AS first FROM relay_span GROUP BY relay),
  gone AS (
    SELECT DISTINCT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, 1 AS is_gone FROM retention
    WHERE t_from < t_min AND t_from < {to:UInt64} AND t_min > {from:UInt64})
SELECT count() AS relays_collected,
       countIf(c.is_whole AND NOT g.is_gone AND if(h.is_there, h.first < {to:UInt64}, c.given > 0)) AS relays_covered,
       ifNull(relays_covered / nullIf(relays_collected, 0) < 0.8, 1) AS low_coverage
FROM read
LEFT JOIN covering AS c ON c.r = read.r
LEFT JOIN held AS h ON h.r = read.r
LEFT JOIN gone AS g ON g.r = read.r
