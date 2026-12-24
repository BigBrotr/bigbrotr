-- The follows of the graph at the cut {cut} whose followed key is {p} to {q}: that key by its place in rank_targets
-- (docs/spec/statistics.md#rank).
INSERT INTO rank_follows_slice
SELECT f.author, t.place
FROM named_at(kind = 3, cut = {cut:UInt16}) AS f
INNER JOIN (SELECT target, place FROM rank_targets WHERE target BETWEEN unhex({p:String}) AND unhex({q:String})) AS t
  ON t.target = f.target
WHERE f.target BETWEEN unhex({p:String}) AND unhex({q:String})
