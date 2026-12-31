SELECT relay, count(DISTINCT id) AS events
FROM bb.presence_change WHERE change = 'appeared' AND method <> 'neg'
GROUP BY relay ORDER BY events DESC, relay LIMIT 20;
