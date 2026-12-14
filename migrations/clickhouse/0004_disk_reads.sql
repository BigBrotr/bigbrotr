-- online
-- The reads of the disk volume by the user collect: doctor and the governor read system.disks and
-- system.storage_policies (crates/store/src/disk.rs, docs/spec/flow.md#disk), and 0001_record.sql grants collect only
-- the tables of its own database. Each grant names one system table, never system.* or *.*: the two hold no row of
-- any database, only the disks and their policies. Safe to run again, as every statement of a migration.

GRANT SELECT ON system.disks TO collect;
GRANT SELECT ON system.storage_policies TO collect;
