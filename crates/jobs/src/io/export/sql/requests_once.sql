-- Each request of `named` once, and none that is a row of `events`. The rows come in the order of the key, so no group
-- waits for another one.
CREATE TEMPORARY TABLE request ENGINE = MergeTree ORDER BY (k1, k2, k3, k4) AS
SELECT k1, k2, k3, k4, max(weight) AS weight, max(level) AS level
FROM named
GROUP BY k1, k2, k3, k4
HAVING NOT max(inside)
SETTINGS optimize_aggregation_in_order = 1
