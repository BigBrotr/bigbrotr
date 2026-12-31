SELECT url, method, outcome, count(*) AS readings, min(started_at) AS first, max(ended_at) AS last
FROM bb.reading GROUP BY ALL ORDER BY url, method, outcome;
