-- The rows of each of {tables} that has some, by the parts of the engine: no working table merges two rows into one
-- (docs/spec/statistics.md#pass-kept).
SELECT table, sum(rows)
FROM system.parts
WHERE database = currentDatabase() AND active AND table IN {tables:Array(String)}
GROUP BY table
ORDER BY table
