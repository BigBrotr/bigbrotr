-- When each relay first gave a deletion request that counts, up to the insert day {d}, for the targets of deletion_hits_part
-- with the hashes {p} to {q} (docs/spec/statistics.md#deletion-compliance). Once for each target and not beside each event:
-- an address can have many versions, and one second many requests that name it: a part of one target reads the requests {i}
-- to {j}.
INSERT INTO deletion_asked_slice
WITH wanted AS (
  SELECT DISTINCT author, until_ca, tk, target FROM deletion_hits_part
  WHERE target BETWEEN substring(unhex({p:String}), 1, 16) AND substring(unhex({q:String}), 1, 16))
SELECT q.author, q.until_ca, q.tk, q.target,
       dictGetOrDefault('canon', 'canonical', toUInt64(s.relay), s.relay) AS r, min(s.first_seen)
FROM (SELECT created_at, id, relay, first_seen FROM sightings
      -- the kind of a request first: the engine reads no other id
      WHERE kind = 5 AND created_at IN (SELECT until_ca FROM wanted) AND src = 0 AND ins <= {d:UInt16}
        AND id BETWEEN unhex({i:String}) AND unhex({j:String})) AS s
INNER JOIN (
  SELECT pubkey AS author, created_at AS until_ca, id AS request, ref.1 AS tk, ref.2 AS target
  FROM (SELECT pubkey, created_at, id,
               argMax(arrayMap(t -> if(t[1] = 'e', ('e', sipHash128(unhex(t[2]))), ('a', sipHash128(t[2]))),
                               arrayFilter(t -> t[1] = 'a' OR t[1] = 'e' AND match(t[2], '^[0-9a-f]{64}$'), tags)), ver) AS named
        FROM events
        WHERE kind = 5 AND ins <= {d:UInt16} AND (pubkey, created_at) IN (SELECT author, until_ca FROM wanted)
          AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        GROUP BY pubkey, created_at, id)
  ARRAY JOIN named AS ref
  WHERE (pubkey, created_at, ref.1, ref.2) IN (SELECT author, until_ca, tk, target FROM wanted)) AS q
  ON q.until_ca = s.created_at AND q.request = s.id
GROUP BY q.author, q.until_ca, q.tk, q.target, r
