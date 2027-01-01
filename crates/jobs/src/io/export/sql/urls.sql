  -- The URL of each relay id. In a public folder a secret path is `/…`, once any row of the relay calls it secret.
  SELECT id, if({public:UInt8} = 1 AND secret = 1, concat(extract(known, '^[a-z]+://[^/]+'), '/…'), known) AS url
  FROM (SELECT id, argMax(url, discovered_at) AS known, max(secret_path) AS secret FROM relay_urls GROUP BY id)
