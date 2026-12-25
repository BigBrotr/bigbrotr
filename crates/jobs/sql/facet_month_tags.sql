-- The facets of the tags and of the content in facet_month (docs/spec/statistics.md#day-tags), from day_tags. Free text
-- is kept only among the {most_values} values with the most keys, per insert day and month; of two values with as many
-- keys the one with more uses comes first, then the lower one. The uses of the others are in the row of the value ''.
-- The lists of the facets note, reaction and nsec are closed, and they have no bound.
INSERT INTO facet_month_next
WITH monthly AS (
  SELECT facet, value, pk8, kind, fi, n,
         multiIf(day < '2020-01-01', toDate('1970-01-01'), day >= '2040-01-01', toDate('2040-01-01'), toStartOfMonth(day)) AS month
  FROM day_tags),
kept AS (
  SELECT fi, month, facet, value FROM (
    SELECT fi, month, facet, value, row_number() OVER (PARTITION BY fi, month, facet ORDER BY keys DESC, uses DESC, value) AS place
    FROM (SELECT fi, month, facet, value, uniqExact(pk8) AS keys, sum(n) AS uses FROM monthly
          WHERE facet IN ('tag', 'client', 'bridge', 'media_host', 'report_type')
          GROUP BY fi, month, facet, value))
  WHERE place <= {most_values:UInt64})
SELECT facet, month, kind,
       if(facet IN ('note', 'reaction', 'nsec') OR (fi, month, facet, value) IN (SELECT fi, month, facet, value FROM kept),
          value, '') AS v,
       fi, sum(n)
FROM monthly
WHERE facet IN ('tag', 'client', 'bridge', 'media_host', 'report_type', 'note', 'reaction', 'nsec')
GROUP BY facet, month, kind, v, fi
