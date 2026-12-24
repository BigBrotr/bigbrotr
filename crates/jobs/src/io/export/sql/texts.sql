  -- What a relay wrote can name a secret path, its own or that of another host. So with one in the registry a public
  -- folder has no such text of its host, and none with a run of characters as long as the shortest secret (R11,
  -- docs/spec/census.md#url-rules).
  (SELECT groupUniqArray(host) FROM relays WHERE {public:UInt8} = 1 AND secret_path = 1) AS secret_hosts,
  (text, of_host) -> if(notEmpty(secret_hosts)
                          AND (has(secret_hosts, of_host) OR match(ifNull(text, ''), '[0-9A-Za-z_-]{20}')), NULL, text)
    AS shown
