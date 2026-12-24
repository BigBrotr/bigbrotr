SELECT relay, count(DISTINCT id) AS events
FROM bb.sighting GROUP BY relay ORDER BY events DESC, relay LIMIT 20;
