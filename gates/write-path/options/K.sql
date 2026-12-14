-- Option K of the study "Write path at p95 1 s" (#526): A, with every new part of the two large record tables in the
-- compact format (one data file for all columns), so an INSERT syncs fewer files. Parts above 1 GiB stay wide.
async_insert = 0
events.min_bytes_for_wide_part = 1073741824
sightings.min_bytes_for_wide_part = 1073741824
