-- The lowest and the highest of the targets {p} to {q} of deletion_hits_part: a part of deletion_asked.sql that does not fit is
-- cut between them (docs/spec/statistics.md#slice-cut).
SELECT toFixedString(min(target), 32) AS least, toFixedString(max(target), 32) AS most FROM deletion_hits_part
WHERE target BETWEEN substring(unhex({p:String}), 1, 16) AND substring(unhex({q:String}), 1, 16)
