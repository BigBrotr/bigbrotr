SELECT kind, level, count(*) AS events, count(content) AS with_content
FROM bb.events GROUP BY ALL ORDER BY events DESC, kind, level;
