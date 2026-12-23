-- The relay map of every written version, whether or not the dictionary loaded it: each address with its canonical
-- relay in the newest version that names it (docs/spec/data.md#canonical).
SELECT relay, argMax(canonical, version)
FROM relay_canon
GROUP BY relay
