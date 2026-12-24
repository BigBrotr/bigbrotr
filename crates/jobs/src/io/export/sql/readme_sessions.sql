SELECT url, status, count(*) AS sessions, min(started) AS first, max(ended) AS last
FROM bb.session GROUP BY ALL ORDER BY url, status;
