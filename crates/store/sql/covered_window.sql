-- How complete the history of the created_at window [{from}, {to}) is now: the relays that collect read since {from}, and
-- those of them whose sessions covered it. The rule is that of a month in denominators.sql (docs/spec/statistics.md
-- #coverage), for any window and up to now: `coverage_span` has the days that its step has closed, `sessions` the rest.
-- A window can be shorter than the day after which a live session is renewed, so a relay counts as read up to the end
-- of its last session (`collect_span`), and one with an open session, whose row has no end yet, always.
-- {kinds}: the kinds of the count; empty: every kind that history asks for, all but the runs {cfg_skipped}. {relay}: the
-- one canonical relay that is asked for, 0 for all. It stands beside each count, so its plan is most of its cost: every
-- source is a branch of one union that is grouped once, in place of a join for each. `part` names the branch.
WITH
  (SELECT max(done_ins) FROM derived_state FINAL WHERE tbl = 'coverage_span') AS closed,
  if(closed = 0, toDateTime64(0, 3, 'UTC'), toDateTime64(toDate(closed) + 1, 3, 'UTC')) AS cut,
  toDateTime64(toUInt32(least({from:UInt64}, 4294967295)), 3, 'UTC') AS start
SELECT countIf(is_read) AS relays_collected,
       -- a relay whose oldest event is younger than the window held nothing of it; one that `relay_span` does not have yet
       -- has what the sessions since then gave
       countIf(is_read AND is_whole AND NOT is_gone AND if(is_held, first < {to:UInt64}, given > 0)) AS relays_covered,
       ifNull(relays_covered / nullIf(relays_collected, 0) < 0.8, 1) AS low_coverage
FROM (
  SELECT r, max(m_read) AS is_read, max(m_held) AS is_held, max(m_gone) AS is_gone, max(m_first) AS first, sum(m_given) AS given,
         max(covered_s >= 0.9 * ({to:UInt64} - {from:UInt64})
             AND if(empty({kinds:Array(UInt16)}),
                    arrayAll(k -> arrayExists(c -> c.1 <= k.1 AND k.2 <= c.2, {cfg_skipped:Array(Tuple(UInt16, UInt16))}), skips),
                    NOT arrayExists(k -> arrayExists(x -> x BETWEEN k.1 AND k.2, {kinds:Array(UInt16)}), skips))) AS is_whole
  FROM (
    -- of each access and method: its seconds inside the window, and the kinds that a session there did not ask for
    WITH greatest(t_from, {from:UInt64}) AS a, least(t_to, {to:UInt64}) AS b
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
           intervalLengthSumIf(a, b, a < b) AS covered_s, groupUniqArrayArrayIf(skipped, a < b) AS skips, sum(found) AS m_given,
           max(part = 'read') AS m_read, max(part = 'held') AS m_held, max(part = 'gone') AS m_gone,
           minIf(t_from, part = 'held') AS m_first
    FROM (
      SELECT 'span' AS part, relay, toString(access) AS access, toString(method) AS method,
             s.1 AS t_from, s.2 AS t_to, s.3 AS skipped, 0 AS found
      FROM coverage_span FINAL ARRAY JOIN spans AS s
      WHERE closed > 0 AND s.1 < {to:UInt64} AND s.2 > {from:UInt64}
      UNION ALL
      -- an open session, whose row has no end yet (0), covers nothing and its relay is read: `ended` alone finds both, by
      -- its index, so the months before the cut are not read
      SELECT if(status = 'open', 'read', 'session'), relay, access, method,
             if(status = 'open', 0, sessions.t_from), if(status = 'open', 0, sessions.t_to),
             if(JSONHas(filter, 'kept'),
                arrayFilter(k -> k.1 <= k.2, arrayZip(arrayPushFront(arrayMap(k -> k.2 + 1,
                                                        JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept), 0),
                                                      arrayPushBack(arrayMap(k -> k.1 - 1, kept), 65535))),
                JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')),
             if(status = 'open', 0, sessions.found)
      FROM sessions FINAL
      WHERE ended = toDateTime64(0, 3) OR ended >= cut AND method IN ('req', 'neg') AND sessions.t_from < {to:UInt64}
      UNION ALL
      -- one row of an address that is late enough is enough: no FINAL
      SELECT 'read', relay, '', '', 0, 0, [], 0 FROM collect_span WHERE last_at >= start
      UNION ALL
      SELECT 'held', relay, '', '', min(first_ca), 0, [], 0 FROM relay_span GROUP BY relay
      UNION ALL
      SELECT 'gone', relay, '', '', 0, 0, [], 0 FROM retention
      WHERE t_from < t_min AND t_from < {to:UInt64} AND t_min > {from:UInt64})
    WHERE {relay:UInt32} = 0 OR r = {relay:UInt32}
    GROUP BY r, access, method)
  GROUP BY r)
