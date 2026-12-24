-- The rows of the lists of {kind} in list_span, by which the keys of a run of the ranking go in parts, and those of
-- author_dist in chunks (docs/spec/statistics.md#rank, #author-dist).
SELECT count() FROM list_span WHERE kind = {kind:UInt16}
