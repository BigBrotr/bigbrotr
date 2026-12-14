-- Option A of the study "Write path at p95 1 s" (#526): the insert settings as docs/spec/flow.md#epoch states them,
-- on the tables as the migrations make them (fsync_after_insert = 1 and fsync_part_directory = 1 on the record
-- tables). One setting per line. "name = value" is a user setting of the writer's user (ALTER USER ... SETTINGS);
-- "table.name = value" is a setting of that table of the scratch database (ALTER TABLE ... MODIFY SETTING).
async_insert = 0
max_partitions_per_insert_block = 100
