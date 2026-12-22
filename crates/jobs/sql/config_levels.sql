-- The kind levels of each start and reload of collect, the oldest first (docs/spec/statistics.md#level-raise).
SELECT toUnixTimestamp64Milli(at) AS ms, levels FROM config_log ORDER BY at
