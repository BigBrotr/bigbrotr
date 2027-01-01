-- The rows of the lists of kind 10002 of the authors {p} to {q} with a (created_at, id) from ({a}, {i}) to ({b}, {j})
-- (docs/spec/statistics.md#write-relay-span), from list_versions: one per version with the url '', and one per relay that
-- it names and marker. Only the versions that are new since {d1}, or whose span ends at another time. The relays of a
-- version that the table {from} has are the ones of its rows there (list_versions.sql); those of a new one are read from
-- its tags, with the canonical form of relay_urls_part, so a URL that the rules reject has no row. The marker is 'other'
-- for a text that is not read or write, which declares nothing for writing; a relay that the version names with no marker
-- too has no such row.
INSERT INTO write_relay_span_slice
WITH changed AS (
  SELECT author, created_at, valid_to, id, tags_known, insert_day FROM list_versions
  WHERE kind = 10002 AND now = 1 AND author BETWEEN unhex({p:String}) AND unhex({q:String})
    AND (created_at, id) BETWEEN ({a:UInt64}, toFixedString(unhex({i:String}), 32))
                             AND ({b:UInt64}, toFixedString(unhex({j:String}), 32))
    AND (author, id, valid_to) NOT IN (
      SELECT author, id, valid_to FROM list_versions
      WHERE kind = 10002 AND now = 0 AND author BETWEEN unhex({p:String}) AND unhex({q:String})))
SELECT author, '' AS url, '' AS marker, created_at, id, valid_to, tags_known, insert_day FROM changed
UNION ALL
SELECT c.author, w.url, w.marker, c.created_at, c.id, c.valid_to, 1, c.insert_day
FROM (
  SELECT pubkey, url, marker, list FROM {from:Identifier}
  WHERE url != '' AND (pubkey, list) IN (SELECT author, id FROM changed)
) AS w
INNER JOIN changed AS c ON c.author = w.pubkey AND c.id = w.list
UNION ALL
SELECT author, url, arrayJoin(if(has(markers, ''), arrayFilter(m -> m != 'other', markers), markers)), created_at, id,
       valid_to, 1, insert_day
FROM (
  SELECT c.author AS author, u.canonical AS url, c.created_at AS created_at, c.id AS id, c.valid_to AS valid_to, c.insert_day AS insert_day,
         groupUniqArray(if(t[3] IN ('', 'read', 'write'), t[3], 'other')) AS markers
  FROM (
    SELECT pubkey, created_at, id, arrayJoin(arrayFilter(t -> t[1] = 'r', tags)) AS t FROM events
    WHERE kind = 10002 AND insert_day BETWEEN {d1:UInt16} AND {d2:UInt16}
      AND (kind, pubkey, created_at, id) IN (SELECT 10002, author, created_at, id FROM changed WHERE tags_known = 1)
    SETTINGS max_block_size = 128, use_query_condition_cache = 0  -- as in day_bodies.sql
  ) AS e
  INNER JOIN changed AS c ON c.author = e.pubkey AND c.created_at = e.created_at AND c.id = e.id
  INNER JOIN (SELECT url, canonical FROM relay_urls_part WHERE canonical != '') AS u ON u.url = e.t[2]
  GROUP BY author, id, created_at, valid_to, insert_day, url)
-- a merge join reads the URLs in their order: a hash join holds those of every author of the step
SETTINGS join_algorithm = 'full_sorting_merge'
