-- The checks that started up to a cut (docs/spec/data.md#census-tables). The hash of the row ends the key, which is not
-- unique without it; `checks` keeps a row twice when its writer sent it twice, so the reads take one row per key.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (
{{urls}}
  )) AS urls,
  (SELECT (groupArray(id), groupArray(name)) FROM (SELECT id, any(name) AS name FROM hosts GROUP BY id)) AS names,
  -- What a relay wrote can name a secret path, its own or that of another host. So with one in the registry a public
  -- folder has no such text of its host, and none with a run of characters as long as the shortest secret (R11,
  -- docs/spec/census.md#url-rules).
  (SELECT groupUniqArray(host) FROM relays WHERE {public:UInt8} = 1 AND secret_path = 1) AS secret_hosts,
  text -> if(notEmpty(secret_hosts)
               AND (has(secret_hosts, c.host) OR match(ifNull(text, ''), '[0-9A-Za-z_-]{20}')), NULL, text) AS shown
SELECT
  toInt8(c.type) AS k1, c.host AS k2, c.relay AS k3, toUnixTimestamp64Milli(c.at) AS k4, sipHash64(tuple(c.*)) AS k5,
  400 + length(c.reason_text) AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  toString(c.type) AS type,
  transform(c.host, names.1, names.2, '') AS host,
  if(c.relay = 0, NULL, transform(c.relay, urls.1, urls.2, '')) AS url,
  if(c.relay = 0, NULL,
     transform(dictGetOrDefault('canon', 'canonical', toUInt64(c.relay), c.relay), urls.1, urls.2, '')) AS relay,
  c.at AS checked_at,
  nullIf(c.port, 0) AS port,
  nullIf(c.round, 0) AS round,
  c.monitor AS monitor,
  c.method AS method,
  toString(c.status) AS status,
  nullIf(toString(c.reason), '') AS reason,
  shown(nullIf(toString(c.reason_text), '')) AS reason_text,
  c.http_status AS http_status,
  c.ms AS ms,
  c.dns_ms AS dns_ms,
  c.tcp_ms AS tcp_ms,
  c.tls_ms AS tls_ms,
  c.upgrade_ms AS upgrade_ms,
  toString(c.family) AS family,
  replaceRegexpOne(toString(c.ip), '^::ffff:([0-9.]+)$', '\\1') AS ip,
  nullIf(toString(c.tcp_v4), '') AS tcp_v4,
  nullIf(toString(c.tcp_v6), '') AS tcp_v6,
  nullIf(toString(c.cdn), '') AS cdn,
  c.host_sockets AS host_sockets,
  shown(CAST(c.retry_after, 'Nullable(String)')) AS retry_after,
  shown(CAST(c.cf_mitigated, 'Nullable(String)')) AS cf_mitigated,
  shown(CAST(c.via, 'Nullable(String)')) AS via,
  CAST(c.auth_challenge = 1 AS Bool) AS auth_challenge,
  c.events AS events,
  c.last_at AS last_at,
  lower(hex(c.doc)) AS doc,
  lower(hex(c.doc_norm)) AS doc_norm,
  shown(CAST(c.server, 'Nullable(String)')) AS server,
  arrayMap(x -> toString(x), c.a) AS a,
  arrayMap(x -> toString(x), c.aaaa) AS aaaa,
  c.cname AS cname,
  c.ns AS ns,
  c.ptr AS ptr,
  lower(hex(c.cert)) AS cert,
  nullIf(toString(c.verify), '') AS verify,
  CAST(c.tls_version, 'Nullable(String)') AS tls_version,
  CAST(c.ip_edition, 'Nullable(String)') AS ip_edition,
  lower(hex(c.probe_event)) AS probe_event,
  nullIf(toString(c.probe_slot), '') AS probe_slot,
  c.probe_age_s AS probe_age_s,
  arrayMap(x -> toString(x), c.conformance) AS conformance,
  nullIf(c.rule_version, 0) AS rule_version
FROM checks AS c
WHERE toUInt16(toDate(c.at, 'UTC')) BETWEEN {first_ins:UInt16} AND {as_of:UInt16}
  AND ({relay:UInt32} = 0
       OR c.relay IN (SELECT id FROM relays
                      WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32})
       OR c.relay = 0 AND c.host IN (SELECT host FROM relays
                                     WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32}))
