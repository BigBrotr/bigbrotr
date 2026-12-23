-- The content groups of the month {m} (docs/spec/statistics.md#overlap): the connected components of the pairs of
-- overlap where each relay holds at least {group_containment} of the events of the other one and that share at least
-- {group_min_shared} events. One row per relay of the stored set: relay, and grp, the lowest relay id of its group. A
-- relay outside the stored set is a group of one.
WITH
p AS (SELECT r1, r2, sum(n) AS n FROM overlap WHERE month = {m:UInt32} GROUP BY r1, r2),  -- sums the slices
ev AS (SELECT r1 AS relay, n FROM p WHERE r1 = r2),                -- the stored set, events per relay
e AS (           -- the pairs that join a group, both ways, and each relay of the set with itself
  SELECT p.r1 AS a, p.r2 AS b FROM p
  INNER JOIN ev AS ea ON ea.relay = p.r1
  INNER JOIN ev AS eb ON eb.relay = p.r2
  WHERE p.r1 = p.r2 OR (p.n >= {group_min_shared:UInt64}
    AND p.n / ea.n >= {group_containment:Float64} AND p.n / eb.n >= {group_containment:Float64})),
g AS (           -- ids[i]: the i-th relay of the set, by id; adj[i]: the positions of its partners and its own
  SELECT arrayMap(x -> x.1, s) AS ids, arrayMap(x -> x.2, s) AS adj
  FROM (SELECT arraySort(groupArray((a, nb))) AS s
        FROM (SELECT a, groupArray(i) AS nb FROM (SELECT a, dense_rank() OVER (ORDER BY b) AS i FROM e) GROUP BY a))),
f AS (           -- lab[i]: the lowest relay of the group of ids[i] in the pairs so far; at first each one is alone
  SELECT ids, arrayFold(
    (lab, nb) -> arrayMap(l -> if(has(arrayDistinct(arrayMap(j -> lab[j], nb)) AS met, l), arrayMin(met), l), lab),
    adj, ids) AS lab FROM g)    -- one step per relay: the groups that its partners are in become one
SELECT x.1 AS relay, x.2 AS grp FROM f ARRAY JOIN arrayZip(ids, lab) AS x
