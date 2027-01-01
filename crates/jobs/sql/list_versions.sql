-- The versions of the lists of the kinds {kinds} of the authors {p} to {q}, each with the end of the span in which it
-- held (docs/spec/statistics.md#lists), in two states: now, with every version up to the insert day {d2}, and before
-- {d1}. A version competes by the rules of current: not more than 86,400 s after its arrival, and at an equal
-- created_at the lowest id last, so the other ones hold for no time. n: the place among the versions of the author that
-- hold; one that does not has a place apart, next to no other one.
-- {every}: of every author, from the record, as a rebuild reads them, and for kind 10002 with the lists of the removed
-- months, which {from} = write_relay_span_next has. Else of those with a version in day_new, and then no row of the
-- record is read: day_new has the arrival of a new version, and an older one competes when the table of its lists has a
-- row of it ({from} = write_relay_span). A version that came again after its month was removed is the one of that table.
INSERT INTO list_versions_slice
WITH
  recent AS (
    SELECT kind, pubkey, created_at, id, fi, level != 'meta' AS known, arrival FROM day_new
    WHERE NOT {every:Bool} AND kind IN {kinds:Array(UInt16)} AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})),
  stored AS (
    SELECT kind, pubkey, created_at, id, argMax(level, ver) != 'meta' AS known, min(events.insert_day) AS fi,
           toDateTime64(toDate(fi) + 1, 3, 'UTC') AS day_end
    FROM events
    WHERE {every:Bool} AND kind IN {kinds:Array(UInt16)} AND events.insert_day <= {d2:UInt16}
      AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
    GROUP BY kind, pubkey, created_at, id),
  -- the versions whose arrival can refuse them: one with an early copy, and one that its insert day refuses
  doubtful AS (
    SELECT created_at, id, fi FROM stored
    WHERE (created_at, id) IN (SELECT created_at, id FROM list_early_part)
       OR created_at > toUInt64(toUnixTimestamp(day_end)) + 86400),
  -- as in day_events: the earliest time up to the first insert day of the version, and the end of that day when no
  -- relay had it for the first time on it
  arrived AS (
    SELECT p.created_at AS created_at, p.id AS id, min(p.noticed_at) AS fs
    FROM (
      SELECT created_at, id, min(first) AS f, f.noticed_at AS noticed_at, f.insert_day AS insert_day FROM copy_changes
      WHERE {every:Bool} AND change_number = 0 AND kind IN {kinds:Array(UInt16)} AND (created_at, id) IN (SELECT created_at, id FROM doubtful)
        AND relay_url_id NOT IN (SELECT id FROM relay_urls WHERE network = 'import')
      GROUP BY created_at, id, relay_url_id, change_number, method, with_auth, import_id) AS p
    INNER JOIN doubtful AS s ON s.created_at = p.created_at AND s.id = p.id
    WHERE p.insert_day <= s.fi
    GROUP BY p.created_at, p.id HAVING max(p.insert_day) = any(s.fi)),
  versions AS (
    SELECT kind, pubkey, created_at, id, min(day) AS fi, argMin(is_known, day) AS known
    FROM (
      SELECT kind, pubkey, created_at, id, fi AS day, known AS is_known FROM recent
      WHERE created_at <= toUInt64(toUnixTimestamp(arrival)) + 86400
      UNION ALL
      SELECT kind, author, valid_from, list, insert_day, tags_known FROM list_span FINAL
      WHERE NOT {every:Bool} AND kind IN {kinds:Array(UInt16)} AND target = toFixedString('', 32) AND insert_day < {d1:UInt16}
        AND author BETWEEN unhex({p:String}) AND unhex({q:String}) AND (kind, author) IN (SELECT kind, pubkey FROM recent)
      UNION ALL
      SELECT 10002, pubkey, valid_from, list, insert_day, tags_known FROM {from:Identifier} FINAL
      WHERE 10002 IN {kinds:Array(UInt16)} AND url = '' AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
        AND ({every:Bool} OR (insert_day < {d1:UInt16} AND pubkey IN (SELECT pubkey FROM recent)))
      UNION ALL
      SELECT s.kind, s.pubkey, s.created_at, s.id, s.fi, s.known
      FROM stored AS s LEFT JOIN arrived AS a ON a.created_at = s.created_at AND a.id = s.id
      WHERE s.created_at <= toUInt64(toUnixTimestamp(ifNull(a.fs, s.day_end))) + 86400)
    GROUP BY kind, pubkey, created_at, id),
  ends AS (
    SELECT now, kind, pubkey, created_at, id, fi, known,
           leadInFrame(created_at, 1, toUInt64(18446744073709551615))
             OVER (PARTITION BY now, kind, pubkey ORDER BY created_at ASC, id DESC
                   ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) AS valid_to
    FROM (SELECT *, arrayJoin(if(fi < {d1:UInt16}, [0, 1], [1])) AS now FROM versions))
SELECT kind, pubkey, now, created_at, id, fi, known,
       if(valid_to > created_at,
          countIf(valid_to > created_at) OVER (PARTITION BY now, kind, pubkey ORDER BY created_at ASC, id DESC
                                           ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW),
          2147483648 + 2 * row_number() OVER (PARTITION BY now, kind, pubkey ORDER BY created_at ASC, id DESC)) AS n,
       valid_to
FROM ends
SETTINGS join_use_nulls = 1
