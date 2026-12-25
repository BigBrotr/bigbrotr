-- The events of the insert days {d1} to {d} whose id, from {p} to {q}, a request looked up before asks for
-- (docs/spec/statistics.md#deletion-log): what the look {at} of deletion_look.sql, which does not take these requests, says
-- of them.
INSERT INTO deletion_slice (tk, target, author, scope, del_ca, hit)
WITH
  asked AS (
    SELECT DISTINCT target FROM deletion
    WHERE tk = 'e' AND target BETWEEN unhex({p:String}) AND unhex({q:String})
      AND target IN (SELECT substring(id, 1, 32) FROM events
                     WHERE ins BETWEEN {d1:UInt16} AND {d:UInt16} AND id BETWEEN unhex({p:String}) AND unhex({q:String})
                       AND NOT has({restricted:Array(UInt16)}, kind)))
SELECT 'e', r.target, r.author, '', max(r.del_ca) AS last_ask,
       ({at:UInt64}, max(if(e.pubkey = r.author, 2, 1)), max(if(e.pubkey = r.author, toInt32(e.kind), -1)))
FROM deletion AS r
INNER JOIN (SELECT DISTINCT substring(id, 1, 32) AS id, pubkey, kind FROM events
            WHERE ins BETWEEN {d1:UInt16} AND {d:UInt16} AND id IN (SELECT toFixedString(target, 32) FROM asked)) AS e
  ON e.id = r.target
WHERE r.tk = 'e' AND r.target IN (SELECT target FROM asked)
GROUP BY r.target, r.author
