-- The readings of a folder by their outcome, and the first and the last second of `created_at` that one of the past got
-- through.
WITH ifNull(reached < t_to, false) AS covers
SELECT countIf(outcome = 'complete'), countIf(outcome = 'interrupted'), countIf(outcome = 'refused'),
       minOrNullIf(reached, covers), maxOrNullIf(t_to - 1, covers)
FROM (
{{rows}}
)
