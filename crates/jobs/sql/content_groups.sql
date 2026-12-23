-- The content groups of the month {m} (docs/spec/statistics.md#overlap): the connected components of the pairs of
-- overlap where each relay holds at least {group_containment} of the events of the other one and that share at least
-- {group_min_shared} events. One row per relay of the stored set: relay, and grp, the lowest relay id of its group. A
-- relay outside the stored set is a group of one.
WITH RECURSIVE
p AS (SELECT r1, r2, sum(n) AS n FROM overlap WHERE month = {m:UInt32} GROUP BY r1, r2),  -- sums the slices
ev AS (SELECT r1 AS relay, n FROM p WHERE r1 = r2),                -- the stored set, events per relay
e AS (           -- the pairs that join a group; stored both ways, so both edge directions are here
  SELECT p.r1 AS a, p.r2 AS b FROM p
  INNER JOIN ev AS ea ON ea.relay = p.r1
  INNER JOIN ev AS eb ON eb.relay = p.r2
  WHERE p.r1 != p.r2 AND p.n >= {group_min_shared:UInt64}
    AND p.n / ea.n >= {group_containment:Float64} AND p.n / eb.n >= {group_containment:Float64}),
pos AS (SELECT a AS relay, toUInt32(row_number() OVER (ORDER BY a)) AS i FROM (SELECT DISTINCT a FROM e)),
g AS (           -- ids[i]: the i-th relay in a pair, by id; adj[i]: the positions of its partners
  SELECT arrayMap(x -> x.2, s) AS ids, arrayMap(x -> x.3, s) AS adj
  FROM (SELECT arraySort(x -> x.1, groupArray((pa.i, pa.relay, nb))) AS s
        FROM (SELECT e.a AS a, groupArray(pb.i) AS nb FROM e INNER JOIN pos AS pb ON pb.relay = e.b GROUP BY e.a) AS q
        INNER JOIN pos AS pa ON pa.relay = q.a)),
r AS (           -- one row per round; lab[i]: a position in the group of ids[i]; it only goes down
  SELECT 0 AS round, arrayMap(i -> toUInt32(i), arrayEnumerate(ids)) AS lab, 1 AS changed FROM g
  UNION ALL
  SELECT round + 1,
         arrayFold((acc, t) ->                              -- 32 steps per round; one step:
           arrayMap(m -> acc[m],                            -- 2. then the label of that label
             arrayMap((l, nb) -> arrayMin(arrayPushBack(arrayMap(j -> acc[j], nb), l)),
                      acc, adj)),                           -- 1. the lowest label of the relay and its partners
           range(32), lab) AS nlab,
         nlab != lab
  FROM r CROSS JOIN g WHERE changed = 1)                   -- stops after the first round with no change
SELECT ev.relay AS relay, if(c.grp = 0, ev.relay, c.grp) AS grp    -- a relay in no pair is a group of one
FROM ev LEFT JOIN (
  SELECT x.1 AS relay, g.ids[x.2] AS grp
  FROM (SELECT lab FROM r WHERE changed = 0) AS f CROSS JOIN g
  ARRAY JOIN arrayZip(g.ids, f.lab) AS x) AS c ON c.relay = ev.relay
