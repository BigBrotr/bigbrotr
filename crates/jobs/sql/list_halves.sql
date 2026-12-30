-- Where the lists of kind 10002 of the authors {p} to {q} with a (created_at, id) from ({a}, {i}) to ({b}, {j}) are cut
-- in two (docs/spec/statistics.md#lists-of-one): the last one of the first half and the first one of the other. One list
-- alone has no such rows.
SELECT created_at, id
FROM (
  SELECT created_at, id, row_number() OVER (ORDER BY created_at, id) AS place, count() OVER () AS n
  FROM list_versions
  WHERE kind = 10002 AND now = 1 AND author BETWEEN unhex({p:String}) AND unhex({q:String})
    AND (created_at, id) BETWEEN ({a:UInt64}, toFixedString(unhex({i:String}), 32))
                             AND ({b:UInt64}, toFixedString(unhex({j:String}), 32)))
WHERE n > 1 AND place IN (intDiv(n, 2), intDiv(n, 2) + 1)
ORDER BY place
