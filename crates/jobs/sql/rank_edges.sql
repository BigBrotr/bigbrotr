-- The edges of the run {run} by node number, those of the followers {p} to {q} (docs/spec/statistics.md#rank).
INSERT INTO rank_edges_slice
SELECT {run:UInt32}, s.node, t.node
FROM rank_follows AS f
INNER JOIN (SELECT pubkey, node FROM rank_nodes WHERE pubkey BETWEEN unhex({p:String}) AND unhex({q:String})) AS s
  ON s.pubkey = f.author
INNER JOIN (SELECT place, node FROM rank_nodes WHERE followers > 0) AS t ON t.place = f.place
WHERE f.author BETWEEN unhex({p:String}) AND unhex({q:String})
