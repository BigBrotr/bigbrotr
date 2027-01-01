-- The keys {p} to {q} of the run {run}, a converged one: the scores of the computation with the followers in its graph and
-- the counts of author_counts at its cut {cut} (docs/spec/statistics.md#rank).
INSERT INTO rank_slice
SELECT {run:UInt32}, s.position > {floor:UInt32}, n.pubkey, n.node, s.score, s.rank, s.position, n.followers,
       if(c.hit = 1, c.first_ca, 18446744073709551615), c.posts, c.replies, c.reactions_recd, c.reports_recd, c.reports_sent
FROM (SELECT * FROM rank_nodes WHERE pubkey BETWEEN unhex({p:String}) AND unhex({q:String})) AS n
INNER JOIN (
  SELECT * FROM rank_scores
  WHERE node BETWEEN (SELECT min(node) FROM rank_nodes WHERE pubkey BETWEEN unhex({p:String}) AND unhex({q:String}))
                 AND (SELECT max(node) FROM rank_nodes WHERE pubkey BETWEEN unhex({p:String}) AND unhex({q:String}))
) AS s ON s.node = n.node
LEFT JOIN (
  SELECT pubkey, 1 AS hit, min(first_ca) AS first_ca, sum(posts) AS posts, sum(replies) AS replies,
         sum(reactions_recd) AS reactions_recd, sum(reports_recd) AS reports_recd, sum(reports_sent) AS reports_sent
  FROM author_counts FINAL
  WHERE insert_day <= {cut:UInt16} AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
    AND pubkey IN (SELECT pubkey FROM rank_nodes WHERE pubkey BETWEEN unhex({p:String}) AND unhex({q:String}))
  GROUP BY pubkey
) AS c ON c.pubkey = n.pubkey
SETTINGS optimize_aggregation_in_order = 1
