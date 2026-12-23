-- The events and the keys per facet value and day of created_at (docs/spec/statistics.md#facet-day), from day_tags. keys is
-- a distinct count inside one insert day, so the row of the value '', the uses of what the bound of free text leaves out
-- (as in facet_month_tags, per insert day and day of created_at), has none.
INSERT INTO facet_day_next
WITH counted AS (
  SELECT fi, day, facet, value, sum(n) AS events, uniqExact(pk8) AS keys,
         row_number() OVER (PARTITION BY fi, day, facet ORDER BY keys DESC, value) AS place
  FROM day_tags
  WHERE facet IN ('hashtag', 'client', 'bridge', 'note')
  GROUP BY fi, day, facet, value)
SELECT facet, day, if(kept, value, '') AS v, fi, sum(events), sumIf(keys, kept)
FROM (SELECT fi, day, facet, value, events, keys,
             facet = 'note' OR (keys >= {least_keys:UInt64} AND place <= {most_values:UInt64}) AS kept
      FROM counted)
GROUP BY facet, day, v, fi
