-- The next URLs of relay_urls_part after {after} (hex), for the URL rules (docs/spec/statistics.md#relay-urls): at most
-- 20,000, and at most 4 MiB of them (start values), so the process holds one page, whatever a step reads.
SELECT url FROM (
  SELECT url, sum(length(url)) OVER (ORDER BY url ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS bytes
  FROM (
    SELECT DISTINCT url FROM relay_urls_part WHERE canonical = '' AND url > unhex({after:String})
    ORDER BY url LIMIT 20000))
WHERE bytes <= 4194304
ORDER BY url
