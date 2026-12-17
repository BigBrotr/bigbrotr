-- online
-- The read of the parts that the engine set aside by the user collect: doctor in the collect service counts the
-- broken parts of the record tables in system.detached_parts (docs/spec/cli.md#doctor, docs/spec/data.md#write-chain).
-- 0004_disk_reads.sql and 0005_governor_reads.sql granted the other system tables of doctor. One system table, never
-- system.* or *.*: system.detached_parts shows only the parts of tables the user may read, and holds no query and no
-- error text. Safe to run again.

GRANT SELECT ON system.detached_parts TO collect;
