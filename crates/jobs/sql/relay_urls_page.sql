-- The next URLs of relay_urls_part after {after} (hex), for the URL rules (docs/spec/statistics.md#relay-urls): at most
-- 20,000, and at most 512 KiB of them (start values), so the process holds one page, whatever a step reads: with the
-- canonical forms, three times as long at most, and the copies of the statement that writes them, about 20 times this.
SELECT url FROM (
  SELECT url, sum(length(url)) OVER (ORDER BY url ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS bytes
  FROM (
    SELECT DISTINCT url FROM relay_urls_part WHERE canonical = '' AND url > unhex({after:String})
    ORDER BY url LIMIT 20000))
WHERE bytes <= 524288
ORDER BY url
