-- The readings of a folder by their outcome, and the first and the last second of `created_at` that one of the past got
-- through.
WITH ifNull(read_back_to < created_to, false) AS covers
SELECT countIf(outcome = 'complete'), countIf(outcome = 'interrupted'), countIf(outcome = 'refused'), countIf(outcome = 'open'),
       minOrNullIf(read_back_to, covers), maxOrNullIf(created_to - 1, covers)
FROM (
{{rows}}
)
