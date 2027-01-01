SELECT url, looks_at, outcome, count(*) AS readings, min(started_at) AS first, max(ended_at) AS last
FROM bb.readings GROUP BY ALL ORDER BY url, looks_at, outcome;
