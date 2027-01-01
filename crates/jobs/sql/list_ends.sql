-- The lowest and the highest of the authors {p} to {q} whose lists of the kinds {kinds} a statement reads, as in
-- list_weights.sql: a part that does not fit is cut between them (docs/spec/statistics.md#slice-cut).
SELECT min(pubkey) AS least, max(pubkey) AS most
FROM (
  SELECT pubkey FROM events
  WHERE kind IN {kinds:Array(UInt16)} AND insert_day BETWEEN {since:UInt16} AND {d2:UInt16}
    AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
    AND ({every:Bool} OR (kind, pubkey) IN (SELECT kind, pubkey FROM day_new WHERE kind IN {kinds:Array(UInt16)}))
  UNION ALL
  SELECT pubkey FROM {from:Identifier}
  WHERE {every:Bool} AND 10002 IN {kinds:Array(UInt16)} AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String}))
