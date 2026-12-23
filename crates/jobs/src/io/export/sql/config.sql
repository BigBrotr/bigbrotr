-- The starts of collect up to the end of an insert day, each with its configuration.
SELECT toUnixTimestamp64Milli(at) AS from_ms, lower(hex(substring(config_hash, 1, 6))) AS hash,
       toString(provenance) AS provenance, levels
FROM config_log
WHERE toUInt16(toDate(at, 'UTC')) <= {as_of:UInt16}
ORDER BY at
