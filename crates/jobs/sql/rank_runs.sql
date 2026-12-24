-- The row of one run, which makes its rows in rank and rank_edges the ones that every reader takes
-- (docs/spec/statistics.md#rank).
INSERT INTO rank_runs (run, as_of, started, ended, seeds, seeds_hash, algorithm, nodes, listed, dangling, edges, aged_lists,
                       passes, l1, converged, floor, max_score, service_key)
SELECT {run:UInt32}, {cut:UInt16}, fromUnixTimestamp64Milli({started:Int64}), fromUnixTimestamp64Milli({ended:Int64}),
       (SELECT groupArray(pubkey) FROM (SELECT pubkey FROM rank_seeds ORDER BY pubkey)), unhex({seeds_hash:String}),
       {algorithm:UInt16}, {nodes:UInt32}, {listed:UInt32}, {dangling:UInt32}, {edges:UInt64}, {aged_lists:UInt32},
       {passes:UInt16}, {l1:Float64}, {converged:UInt8}, {floor:UInt32},
       if({converged:UInt8} = 1, (SELECT max(score) FROM rank_scores), 0), unhex({service_key:String})
