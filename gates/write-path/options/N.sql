-- Option N of the study "Write path at p95 1 s" (#526): A with no fsync on the record tables. Never a candidate (an
-- acknowledgement must mean that the part is on disk): it measures the part of the chain time that is not sync,
-- the most that any change of the sync calls can win.
async_insert = 0
events.fsync_after_insert = 0
events.fsync_part_directory = 0
sightings.fsync_after_insert = 0
sightings.fsync_part_directory = 0
sessions.fsync_after_insert = 0
sessions.fsync_part_directory = 0
relays.fsync_after_insert = 0
relays.fsync_part_directory = 0
