-- What the deletion requests name of the public events {p} to {q} of the month by their id or their address, and until when: of
-- the requests of one author that name an event in one way, the last one (docs/spec/statistics.md#deletion-compliance). Only
-- of the events that `month_events` says are asked for, so `deletion` is looked at once for each. A target can be as long as
-- an event: a hash stands for it.
INSERT INTO deletion_hits_slice
WITH refs AS (
  SELECT created_at, id, pubkey, ref.1 AS tk, ref.2 AS target
  FROM (SELECT created_at, id, kind, pubkey, d FROM month_events
        WHERE deleted AND NOT restricted AND kind NOT IN (5, 62) AND id BETWEEN unhex({p:String}) AND unhex({q:String}))
  ARRAY JOIN arrayConcat(
    [('e', substring(id, 1, 32))],
    if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
       [('a', concat(toString(kind), ':', lower(hex(pubkey)), ':', d))], [])) AS ref)
SELECT t.created_at, t.id, t.pubkey, t.tk, sipHash128(t.target), d.until_ca
FROM refs AS t
INNER JOIN (SELECT toString(tk) AS tk, target, author, max(del_ca) AS until_ca FROM deletion
            WHERE (tk, target, author) IN (SELECT tk, target, pubkey FROM refs) GROUP BY tk, target, author) AS d
  ON d.tk = t.tk AND d.target = t.target AND d.author = t.pubkey
WHERE t.tk = 'e' OR d.until_ca >= t.created_at
