-- Option A of the study "Write path at p95 1 s" (#526): the insert settings as docs/spec/flow.md#epoch states them.
-- One "name = value" per line: the ClickHouse user settings of the writer's user (ALTER USER ... SETTINGS). The
-- fsync settings are table settings of the migrations (fsync_after_insert = 1, fsync_part_directory = 1), never a
-- user setting, so they are the same in every option.
async_insert = 0
max_partitions_per_insert_block = 100
