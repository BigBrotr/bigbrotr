-- The rows of moved_part and those of events, for the choice between the repair and a rebuild
-- (docs/spec/statistics.md#moved): what each of them reads, so an event counts once for each row.
SELECT assumeNotNull((SELECT count() FROM moved_part)) AS moved, assumeNotNull((SELECT count() FROM events)) AS every
