-- The rows of the lists of {kind} in list_span: a run of the ranking goes in parts by them, and author_dist needs the more
-- space the more they are (docs/spec/statistics.md#rank, #author-dist).
SELECT count() FROM list_span WHERE kind = {kind:UInt16}
