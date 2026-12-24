-- The nodes of the seeds (docs/spec/statistics.md#rank).
SELECT node FROM rank_nodes WHERE pubkey IN (SELECT pubkey FROM rank_seeds) ORDER BY node
