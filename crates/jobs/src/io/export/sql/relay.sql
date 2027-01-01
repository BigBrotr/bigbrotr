-- The canonical relay of a registry URL, and whether its path is a secret.
WITH (SELECT any(id) FROM relay_urls WHERE url = {url:String}) AS address
SELECT id, argMax(url, discovered_at) AS url, max(secret_path) = 1 AS secret
FROM relay_urls
WHERE address != 0 AND id = dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(address), address)
GROUP BY id
