-- The addresses that count as another relay in the version {now} of the relay map than in the version {was}
-- (docs/spec/statistics.md#moved).
INSERT INTO map_part
SELECT relay, if(countIf(version <= {was:UInt32}) = 0, relay, argMaxIf(canonical, version, version <= {was:UInt32})) AS was,
       argMax(canonical, version) AS now
FROM relay_canon
WHERE version <= {now:UInt32}
GROUP BY relay
HAVING was != now
