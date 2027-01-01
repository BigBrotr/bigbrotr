SELECT relay, count(DISTINCT id) AS events
FROM bb.copy_changes WHERE state = 'found' AND method <> 'neg'
GROUP BY relay ORDER BY events DESC, relay LIMIT 20;
