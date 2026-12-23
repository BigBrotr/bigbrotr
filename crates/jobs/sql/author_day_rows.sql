-- The rows of author_day, one per author and day: the chunks of author_cohort come from them
-- (docs/spec/statistics.md#author-cohort).
SELECT count() AS n FROM author_day
