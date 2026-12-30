-- The lowest and the highest of the requests {i} to {j} that deletion_asked.sql reads for the targets {p} to {q}: a part of one
-- target that does not fit is cut between them (docs/spec/statistics.md#slice-cut).
SELECT min(id) AS least, max(id) AS most FROM events
WHERE kind = 5 AND ins <= {d:UInt16} AND id BETWEEN unhex({i:String}) AND unhex({j:String}) AND (pubkey, created_at) IN (
  SELECT author, until_ca FROM deletion_hits_part
  WHERE target BETWEEN substring(unhex({p:String}), 1, 16) AND substring(unhex({q:String}), 1, 16))
