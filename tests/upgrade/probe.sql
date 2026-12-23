-- online
-- The migration that only the `-next` build has (docs/spec/code.md#artefacts): the upgrade tests read its ledger row.
CREATE TABLE IF NOT EXISTS upgrade_probe (x UInt8 CODEC(LZ4)) ENGINE = MergeTree ORDER BY x;
