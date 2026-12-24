-- The events that the sightings of a month name, by whether this installation has a sighting of its own of them, with the
-- own and the imported sightings. In the order of the key, so no group waits for another one.
SELECT own > 0 AS here, count(), sum(own), sum(imported)
FROM (
  SELECT countIf(src = 0) AS own, countIf(src != 0) AS imported
  FROM (
{{rows}}
  )
  GROUP BY k1, k2
)
GROUP BY here
SETTINGS optimize_aggregation_in_order = 1
