-- The URLs of a page that the URL rules take, each with its canonical form (docs/spec/statistics.md#url-rules).
INSERT INTO relay_urls_part
SELECT url, canonical FROM input('url String, canonical String')
