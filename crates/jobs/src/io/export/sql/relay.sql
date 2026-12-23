-- The canonical relay of a registry URL.
WITH (SELECT any(id) FROM relays WHERE url = {url:String}) AS address
SELECT id, argMax(url, discovered_at) AS url
FROM relays
WHERE address != 0 AND id = dictGetOrDefault('canon', 'canonical', toUInt64(address), address)
GROUP BY id
