-- Option B of the study "Write path at p95 1 s" (#526): A, with no limit on the partitions of one INSERT block, the
-- setting that lets the events of all hot months go in one INSERT. The writer still sends one INSERT per month
-- partition (crates/store/src/writer.rs); a user setting cannot group them.
async_insert = 0
max_partitions_per_insert_block = 0
