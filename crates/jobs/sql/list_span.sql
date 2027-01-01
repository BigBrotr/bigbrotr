-- What the versions of day_new changed in list_span, for the lists of the kinds {kinds} of the authors {p} to {q} and
-- the keys {s} to {t} that they name (docs/spec/statistics.md#list-span), from list_versions: the spans of now that
-- were not there before {d1}, or that end at another time, and with gone = 1 the spans of before that begin at another
-- version now. A span is the unbroken run of versions that name a key; with the zero key each version is a span of its
-- own. The valid p tags of a version: 64 hex digits, no key of 32 zero bytes and not the author.
INSERT INTO list_span_slice
SELECT kind, target, author, valid_from, list, if(is_now, to_now, to_before), insert_day, known, {d2:UInt16}, NOT is_now
FROM (
  SELECT kind, target, author, valid_from, list, any(fi) AS insert_day, any(tags_known) AS known,
         max(now) = 1 AS is_now, min(now) = 0 AS is_before, maxIf(valid_to, now = 1) AS to_now, maxIf(valid_to, now = 0) AS to_before
  FROM (
    SELECT kind, toFixedString('', 32) AS target, author, created_at AS valid_from, id AS list, insert_day AS fi, tags_known, now, valid_to
    FROM list_versions
    WHERE kind IN {kinds:Array(UInt16)} AND author BETWEEN unhex({p:String}) AND unhex({q:String})
      AND {s:String} = repeat('0', 64)
    UNION ALL
    SELECT r.kind, r.target, r.author, f.created_at, f.id, f.insert_day, 1, r.now, l.valid_to
    FROM (
      SELECT kind, target, author, now,
             arrayJoin(arrayMap(run -> (run[1], run[-1]),
                                arraySplit((n, gap) -> gap != 1, places, arrayDifference(places)))) AS run
      FROM (
        SELECT e.kind AS kind, toFixedString(unhex(e.key), 32) AS target, e.pubkey AS author, v.now AS now,
               arraySort(groupUniqArray(v.n)) AS places
        FROM (
          SELECT kind, pubkey, created_at, id, t[2] AS key
          FROM events ARRAY JOIN tags AS t
          WHERE kind IN {kinds:Array(UInt16)} AND events.insert_day <= {d2:UInt16}
            AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
            AND (kind, pubkey, created_at, id) IN (
              SELECT kind, author, created_at, id FROM list_versions
              WHERE tags_known = 1 AND author BETWEEN unhex({p:String}) AND unhex({q:String}))
            AND t[1] = 'p' AND match(key, '^[0-9a-f]{64}$') AND key BETWEEN {s:String} AND {t:String}
            AND key != repeat('0', 64) AND unhex(key) != pubkey
          SETTINGS max_block_size = 128, use_query_condition_cache = 0  -- as in day_bodies.sql
        ) AS e
        INNER JOIN (
          SELECT kind, author, now, created_at, id, n FROM list_versions
          WHERE author BETWEEN unhex({p:String}) AND unhex({q:String})
        ) AS v ON v.kind = e.kind AND v.author = e.pubkey AND v.created_at = e.created_at AND v.id = e.id
        GROUP BY kind, target, author, now)
    ) AS r
    INNER JOIN (
      SELECT kind, author, now, n, created_at, id, insert_day FROM list_versions
      WHERE author BETWEEN unhex({p:String}) AND unhex({q:String})
    ) AS f ON f.kind = r.kind AND f.author = r.author AND f.now = r.now AND f.n = r.run.1
    INNER JOIN (
      SELECT kind, author, now, n, valid_to FROM list_versions
      WHERE author BETWEEN unhex({p:String}) AND unhex({q:String})
    ) AS l ON l.kind = r.kind AND l.author = r.author AND l.now = r.now AND l.n = r.run.2)
  GROUP BY kind, target, author, valid_from, list)
WHERE NOT (is_now AND is_before AND to_now = to_before)
