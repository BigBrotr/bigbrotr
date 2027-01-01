-- The checks that started up to a cut (docs/spec/data.md#census-tables). The hash of the row ends the key, which is not
-- unique without it; `checks` keeps a row twice when its writer sent it twice, so the reads take one row per key.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (
{{urls}}
  )) AS urls,
  (SELECT (groupArray(id), groupArray(name)) FROM (SELECT id, any(name) AS name FROM hosts GROUP BY id)) AS names,
{{texts}}
SELECT
  toInt8(c.type) AS k1, c.host AS k2, c.relay_url_id AS k3, toUnixTimestamp64Milli(c.at) AS k4, sipHash64(tuple(c.*)) AS k5,
  400 + length(c.reason_text) AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  toString(c.type) AS type,
  transform(c.host, names.1, names.2, '') AS host,
  if(c.relay_url_id = 0, NULL, transform(c.relay_url_id, urls.1, urls.2, '')) AS url,
  if(c.relay_url_id = 0, NULL,
     transform(dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(c.relay_url_id), c.relay_url_id), urls.1, urls.2, '')) AS relay,
  c.at AS checked_at,
  nullIf(c.port, 0) AS port,
  nullIf(c.round, 0) AS round,
  c.monitor AS monitor,
  c.written_by AS written_by,
  toString(c.status) AS status,
  nullIf(toString(c.reason), '') AS reason,
  shown(nullIf(toString(c.reason_text), ''), c.host) AS reason_text,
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
  shown(CAST(c.retry_after, 'Nullable(String)'), c.host) AS retry_after,
  shown(CAST(c.cf_mitigated, 'Nullable(String)'), c.host) AS cf_mitigated,
  shown(CAST(c.via, 'Nullable(String)'), c.host) AS via,
  CAST(c.auth_challenge = 1 AS Bool) AS auth_challenge,
  c.events AS events,
  c.last_at AS last_at,
  lower(hex(c.doc)) AS doc,
  lower(hex(c.doc_norm)) AS doc_norm,
  shown(CAST(c.server, 'Nullable(String)'), c.host) AS server,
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
  c.probe_age_s AS probe_age_s,
  arrayMap(x -> toString(x), c.conformance) AS conformance,
  nullIf(c.rule_version, 0) AS rule_version
FROM checks AS c
WHERE toUInt16(toDate(c.at, 'UTC')) BETWEEN {first_insert_day:UInt16} AND {as_of:UInt16}
  AND ({relay:UInt32} = 0
       OR c.relay_url_id IN (SELECT id FROM relay_urls
                      WHERE dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(id), id) = {relay:UInt32})
       OR c.relay_url_id = 0 AND c.host IN (SELECT host FROM relay_urls
                                     WHERE dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(id), id) = {relay:UInt32}))
