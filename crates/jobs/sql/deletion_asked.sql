-- When each relay gave a deletion request that counts for the targets {p} to {q} in deletion_hits_part, one row for each of
-- them that names the target (docs/spec/statistics.md#deletion-compliance): the first sighting up to the insert day {d}.
INSERT INTO deletion_asked_slice
WITH requests AS (
  SELECT h.created_at AS created_at, h.id AS id, e.created_at AS asked_ca, e.id AS request
  FROM (SELECT created_at, id, pubkey, ref.1 AS tk, sipHash128(ref.2) AS target
        FROM (SELECT pubkey, created_at, id, argMax(tags, ver) AS tags FROM events
              WHERE kind = 5 AND ins <= {d:UInt16} AND (pubkey, created_at) IN (
                SELECT author, until_ca FROM deletion_hits_part WHERE id BETWEEN unhex({p:String}) AND unhex({q:String}))
              GROUP BY pubkey, created_at, id)
        ARRAY JOIN arrayMap(t -> if(t[1] = 'e', ('e', unhex(t[2])), ('a', t[2])),
                            arrayFilter(t -> t[1] = 'a' OR t[1] = 'e' AND match(t[2], '^[0-9a-f]{64}$'), tags)) AS ref) AS e
  INNER JOIN (SELECT * FROM deletion_hits_part WHERE id BETWEEN unhex({p:String}) AND unhex({q:String})) AS h
    ON h.author = e.pubkey AND h.until_ca = e.created_at AND h.tk = e.tk AND h.target = e.target)
SELECT q.created_at, q.id, s.r, s.at
FROM (SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, min(first_seen) AS at
      FROM sightings
      -- the kind of a request first: the engine reads no other id
      WHERE kind = 5 AND (created_at, id) IN (SELECT asked_ca, request FROM requests) AND src = 0 AND ins <= {d:UInt16}
      GROUP BY created_at, id, r) AS s
INNER JOIN requests AS q ON q.asked_ca = s.created_at AND q.request = s.id
