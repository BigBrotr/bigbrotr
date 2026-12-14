-- online
-- The reads of the governor by the user collect: each tick reads system.parts (P and the "auto" disk thresholds,
-- crates/store/src/disk.rs), system.metrics (M) and system.events (the delayed and rejected inserts,
-- crates/store/src/governor.rs), docs/spec/flow.md#governor. 0004_disk_reads.sql granted only the disk tables. Each
-- grant names one system table, never system.* or *.*: system.parts shows only the parts of tables the user may
-- read, and the other two hold server counters, no row of any database. Safe to run again.

GRANT SELECT ON system.parts TO collect;
GRANT SELECT ON system.metrics TO collect;
GRANT SELECT ON system.events TO collect;
