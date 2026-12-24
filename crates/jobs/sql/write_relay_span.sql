-- The relays of the lists of kind 10002 of the authors {p} to {q}, for the URL rules
-- (docs/spec/statistics.md#write-relay-span), from list_versions: one row with the url '' per version, and one per
-- relay with its marker, 'other' for a text that is not read or write, which declares nothing for writing. Only the
-- versions that are new since {d1}, or whose span ends at another time.
WITH changed AS (
  SELECT author, created_at, t_to, id, tags_known FROM list_versions
  WHERE kind = 10002 AND now = 1 AND author BETWEEN unhex({p:String}) AND unhex({q:String})
    AND (author, id, t_to) NOT IN (
      SELECT author, id, t_to FROM list_versions
      WHERE kind = 10002 AND now = 0 AND author BETWEEN unhex({p:String}) AND unhex({q:String})))
SELECT hex(author) AS author, '' AS url, '' AS marker, created_at AS t_from, t_to, hex(id) AS list, tags_known AS known
FROM changed
UNION ALL
SELECT hex(c.author), t[2], if(t[3] IN ('', 'read', 'write'), t[3], 'other'), c.created_at, c.t_to, hex(c.id), 1
FROM (
  SELECT pubkey, created_at, id, arrayJoin(tags) AS t FROM events
  WHERE kind = 10002 AND ins <= {d2:UInt16}
    AND (kind, pubkey, created_at, id) IN (SELECT 10002, author, created_at, id FROM changed WHERE tags_known = 1)
) AS e
INNER JOIN changed AS c ON c.author = e.pubkey AND c.created_at = e.created_at AND c.id = e.id
WHERE t[1] = 'r' AND t[2] != ''
