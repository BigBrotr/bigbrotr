-- The versions of the lists of the kinds {kinds} of the authors {p} to {q}, each with the end of the span in which it
-- held (docs/spec/statistics.md#lists), in two states: now, with every version up to the insert day {d2}, and before
-- {d1}. A version competes by the rules of current: not more than 86,400 s after its arrival, and at an equal
-- created_at the lowest id last, so the other ones hold for no time. The arrival is the one of day_new: each pair on
-- its first insert day, and only the pairs known by the first insert day of the version. n: the place among the
-- versions of the author that hold; one that does not has a place apart, next to no other one. {every}: of every
-- author, as a rebuild reads them; else of those with a version in day_new. The versions are those of the record from
-- the insert day {since} on, and for kind 10002 those that the table {from} has: write_relay_span, or in a rebuild
-- write_relay_span_next with the removed months.
INSERT INTO list_versions_slice
WITH
  stored AS (
    SELECT kind, pubkey, created_at, id, argMax(level, ver) != 'meta' AS known, min(events.ins) AS fi
    FROM events
    WHERE kind IN {kinds:Array(UInt16)} AND events.ins BETWEEN {since:UInt16} AND {d2:UInt16}
      AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
      AND ({every:Bool} OR (kind, pubkey) IN (SELECT kind, pubkey FROM day_new WHERE kind IN {kinds:Array(UInt16)}))
    GROUP BY kind, pubkey, created_at, id),
  arrived AS (
    SELECT p.created_at AS created_at, p.id AS id, min(p.fs) AS fs
    FROM (
      SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
             min(ins) AS mi, argMin(first_seen, (ins, first_seen)) AS fs
      FROM sightings
      WHERE (created_at, id) IN (SELECT created_at, id FROM stored)
        AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
      GROUP BY created_at, id, r) AS p
    INNER JOIN stored AS s ON s.created_at = p.created_at AND s.id = p.id
    WHERE p.mi <= s.fi
    GROUP BY p.created_at, p.id),
  versions AS (
    -- a version that came again after its month was removed is the one that the table has
    SELECT kind, pubkey, created_at, id, argMin(is_known, ins) AS known, min(ins) AS fi
    FROM (
      SELECT s.kind AS kind, s.pubkey AS pubkey, s.created_at AS created_at, s.id AS id, s.known AS is_known, s.fi AS ins
      FROM stored AS s LEFT JOIN arrived AS a ON a.created_at = s.created_at AND a.id = s.id
      WHERE s.created_at
            <= toUInt64(toUnixTimestamp(ifNull(a.fs, toDateTime64(toDate(s.fi) + 1, 3, 'UTC')))) + 86400
      UNION ALL
      SELECT toUInt16(10002), pubkey, t_from, list, tags_known, ins FROM {from:Identifier}
      WHERE has({kinds:Array(UInt16)}, 10002) AND url = '' AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
        AND ({every:Bool} OR pubkey IN (SELECT pubkey FROM day_new WHERE kind = 10002)))
    GROUP BY kind, pubkey, created_at, id),
  ends AS (
    SELECT now, kind, pubkey, created_at, id, fi, known,
           leadInFrame(created_at, 1, toUInt64(18446744073709551615))
             OVER (PARTITION BY now, kind, pubkey ORDER BY created_at ASC, id DESC
                   ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) AS t_to
    FROM (
      SELECT kind, pubkey, created_at, id, fi, known, arrayJoin(if(fi < {d1:UInt16}, [0, 1], [1])) AS now
      FROM versions))
SELECT kind, pubkey, now, created_at, id, fi, known,
       if(t_to > created_at,
          countIf(t_to > created_at) OVER (PARTITION BY now, kind, pubkey ORDER BY created_at ASC, id DESC
                                           ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW),
          2147483648 + 2 * row_number() OVER (PARTITION BY now, kind, pubkey ORDER BY created_at ASC, id DESC)) AS n,
       t_to
FROM ends
SETTINGS join_use_nulls = 1
