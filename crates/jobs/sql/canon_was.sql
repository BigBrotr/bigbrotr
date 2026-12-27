-- The relay map of an earlier version beside the loaded one (docs/spec/statistics.md#moved), made as `canon` in
-- migrations/clickhouse/0001_record.sql. No parameter reaches the query of a source, so the job writes the version and
-- its database here.
CREATE OR REPLACE DICTIONARY canon_was (relay UInt64, canonical UInt32)
PRIMARY KEY relay
SOURCE(CLICKHOUSE(USER 'canon_loader'
                  QUERY 'SELECT toUInt64(relay), argMax(canonical, version) FROM {{database}}.relay_canon
                         WHERE version <= {{version}} GROUP BY relay'))
LAYOUT(HASHED()) LIFETIME(0)
