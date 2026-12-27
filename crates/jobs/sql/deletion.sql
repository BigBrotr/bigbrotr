-- The events and the coordinates that each author asked to delete (docs/spec/statistics.md#deletion), from the kind 5
-- of day_new, of one slice {a} to {b} of created_at with the ids {i} to {j}. A target is stored whoever its author is: the read keeps those of the author of the request. An e target
-- is an id in lower-case hex: the bytes of another text are no id. The rows with readded = 1 too: a mark is about a stored
-- event, and counts nothing.
INSERT INTO deletion_slice (tk, target, author, scope, del_ca)
SELECT if(t[1] = 'e', 'e', 'a') AS tk, if(t[1] = 'e', unhex(t[2]), t[2]) AS target, pubkey, '', max(created_at)
FROM day_new ARRAY JOIN tags AS t
WHERE kind = 5 AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND length(t) >= 2
  AND (t[1] = 'a' OR (t[1] = 'e' AND match(t[2], '^[0-9a-f]{64}$')))
GROUP BY tk, target, pubkey
