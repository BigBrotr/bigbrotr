-- The relays of the day {d1}, which is {d2} too, by each value of each census fact (docs/spec/statistics.md#relay-census-day):
-- from relay_health_day of the day, and from the newest census row of each type that ran in the 7 days up to its end, by
-- the rules of the fields of the relay document (docs/spec/api.md#res-relay). A check that did not run, one with the
-- status `unknown` and a row of a round stored `unknown` are no evidence. An alias counts under its canonical relay, whose
-- own rows come before those of an alias.
INSERT INTO relay_census_day_next (day, scope, dim, value, relays, counted, addresses, addresses_cdn)
WITH
  toDate({d1:UInt16}) AS D,
  toDateTime64(86400 * (toUInt32({d2:UInt16}) + 1), 3, 'UTC') AS t1, t1 - INTERVAL 7 DAY AS t0,
  unknown AS (SELECT round FROM rounds WHERE status = 'unknown' AND started < t1 AND finished > t0),
  known AS (
    SELECT id, host, network, discovered_source AS source, url LIKE 'wss://%' AS tls, port(url, 443) AS port
    FROM relays FINAL
    WHERE network != 'import' AND discovered_at < t1 AND dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = id),
  days AS (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, sum(answered) AS answered,
           anyIf((toString(state), toString(health)), relay = r) AS stands,
           argMaxIf(assumeNotNull(doc), relay = r, doc IS NOT NULL) AS sha256
    FROM relay_health_day FINAL WHERE day = D GROUP BY r),
  found AS (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
           -- an open tells of IPv6 when it tried it, or found another address and none of IPv6
           countIf(type = 'open' AND (tcp_v6 NOT IN ('', 'not-tried', 'monitor') OR tcp_v6 = '' AND tcp_v4 != '') AS tells) AS v6s,
           argMaxIf(tcp_v6 = 'ok', (relay = r, at), tells) AS v6,
           countIf(type = 'open' AND status = 'ok' AND ip IS NOT NULL) AS reached,
           argMaxIf((assumeNotNull(ip), toString(cdn)), (relay = r, at), type = 'open' AND status = 'ok' AND ip IS NOT NULL) AS address,
           countIf(type = 'nip11') AS nip11s, argMaxIf(status = 'ok', (relay = r, at), type = 'nip11') AS nip11,
           countIf(type = 'read') AS reads,
           argMaxIf((toString(status), toString(reason)), (relay = r, at), type = 'read') AS read,
           maxIf(auth_challenge, type = 'read') AS challenged,
           countIf(type = 'write') AS writes,
           argMaxIf((toString(status), toString(reason)), (relay = r, at), type = 'write') AS write,
           -- the read-backs of the probe events, the newest first: (own, at, the event, whether it was found)
           arrayReverseSort(groupArrayIf((relay = r, at, assumeNotNull(probe_event), status = 'ok') AS back, type = 'stored'
             AND (probe_event IS NOT NULL AND (status = 'ok' OR reason = 'missing') AS found_or_not))) AS stored,
           arrayReverseSort(groupArrayIf(back, type = 'retained' AND found_or_not)) AS retained
    FROM checks
    WHERE type IN ('open', 'read', 'write', 'stored', 'retained', 'nip11') AND method < 128 AND relay != 0
      AND status IN ('ok', 'fail') AND at >= t0 AND at < t1 AND round NOT IN unknown
    GROUP BY r),
  tls AS (
    SELECT host, port, argMax((toString(verify), cert), at) AS seen FROM checks
    WHERE type = 'ssl' AND method < 128 AND relay = 0 AND status IN ('ok', 'fail') AND at >= t0 AND at < t1
      AND round NOT IN unknown
    GROUP BY host, port),
  -- the AS and the country, each of the edition that the newest row of its check names, of any age: an address is looked
  -- up when it is new and when the edition of the database changes, not in every round
  places AS (
    SELECT c.ip AS ip, anyIf(i.asn, c.type = 'net') AS asn, anyIf(toStringCutToZero(i.country), c.type = 'geo') AS country
    FROM (
      SELECT assumeNotNull(ip) AS ip, type, argMax(ifNull(toString(ip_edition), ''), at) AS edition FROM checks
      WHERE type IN ('net', 'geo') AND method < 128 AND status = 'ok' AND ip IS NOT NULL AND at < t1
      GROUP BY ip, type) AS c
    INNER JOIN (SELECT ip, toString(edition) AS edition, asn, country FROM ip_info FINAL) AS i
            ON i.ip = c.ip AND i.edition = c.edition
    GROUP BY c.ip),
  stated AS (
    SELECT sha256, JSONExtractString(body, 'pubkey') AS key, JSONExtractString(facts, 'software') AS software,
           JSONExtractString(facts, 'version') AS version, JSONExtract(facts, 'declared_nips', 'Array(UInt16)') AS nips,
           JSONLength(facts, 'retention') > 0 AS retains,
           arrayFilter(x -> x != '', [if(JSONExtractBool(facts, 'limitation', 'auth_required'), 'auth', ''),
                                      if(JSONExtractBool(facts, 'limitation', 'payment_required'), 'payment', ''),
                                      if(JSONExtractBool(facts, 'limitation', 'restricted_writes'), 'restricted_writes', ''),
                                      if(JSONExtractUInt(facts, 'limitation', 'min_pow_difficulty') > 0, 'pow', '')]) AS requires
    FROM docs FINAL WHERE sha256 IN (SELECT sha256 FROM days)),
  -- per relay the facts that count it: (the dim, the NIP when the dim has a denominator per value, its values)
  facts AS (
    SELECT d.answered > 0 AS answers, f.reached > 0 AS has_address, f.address.1 AS address, f.address.2 AS provider,
           multiIf(f.read.1 = 'ok', 'ok', f.read.2 != '', f.read.2, f.read.1) AS read_says,
           multiIf(f.write.1 = 'ok', if(f.write.2 = 'after-auth', 'ok after-auth', 'ok'), f.write.2 != '', f.write.2, f.write.1) AS write_says,
           -- the newest event that was read a second time: the event of the last probe has its second read a day later
           arrayFirst(x -> arrayExists(y -> y.3 = x.3, f.stored), f.retained) AS later,
           arrayFirst(x -> x.3 = later.3, f.stored).4 AS at_once,
           arrayFilter(x -> x.1 != '', [
             ('all', '', ['']),
             (if(d.stands.1 != '', 'state', ''), '', [d.stands.1]),
             (if(d.stands.1 = 'active' AND d.stands.2 != '', 'health', ''), '', [d.stands.2]),
             ('network', '', [toString(k.network)]),
             ('source', '', [toString(k.source)]),
             (if(has_address, 'country', ''), '', [if(provider != '', 'cdn', p.country)]),
             (if(has_address, 'asn', ''), '', [ifNull(toString(p.asn), '')]),
             (if(has_address, 'cdn', ''), '', [provider]),
             (if(f.v6s > 0, 'ipv6', ''), '', [if(f.v6, 'yes', 'no')]),
             (if(s.known, 'software', ''), '', [s.software]),
             (if(s.known, 'version', ''), '', [if(s.software != '' AND s.version != '', concat(s.software, ' ', s.version), '')]),
             (if(s.known, 'nip_declared', ''), '', arrayMap(n -> toString(n), arrayDistinct(s.nips))),
             (if(f.nip11s > 0, 'nip_tested', ''), '11', if(f.nip11, ['11'], [])),
             (if(f.reads > 0, 'nip_tested', ''), '42', if(f.challenged = 1 OR write_says = 'ok after-auth', ['42'], [])),
             (if(s.known, 'requires', ''), '', s.requires),
             (if(s.known, 'retention_declared', ''), '', [if(s.retains, 'yes', 'no')]),
             (if(f.reads > 0, 'read', ''), '', [read_says]),
             (if(f.writes > 0, 'write', ''), '', [write_says,
               multiIf(empty(f.stored), '',
                       later.2 < t0, if(f.stored[1].4, 'stored', 'not readable yet'),
                       later.4, if(at_once, 'stored, kept 24 h', 'stored, readable late'),
                       if(at_once, 'stored, gone after 24 h', 'accepted, not readable after 24 h'))]),
             (if(k.tls AND t.known, 'tls_verify', ''), '', [t.seen.1]),
             (if(k.tls AND t.known, 'tls_issuer', ''), '', [c.issuer]),
             (if(match(s.key, '^[0-9a-f]{64}$'), 'operator', ''), '', [s.key])]) AS dims
    FROM known AS k
    LEFT JOIN days AS d ON d.r = k.id
    LEFT JOIN found AS f ON f.r = k.id
    LEFT JOIN (SELECT *, 1 AS known FROM tls) AS t ON t.host = k.host AND t.port = k.port
    LEFT JOIN (SELECT fingerprint, if(issuer_org = '', issuer_cn, toString(issuer_org)) AS issuer FROM certs FINAL) AS c
           ON c.fingerprint = t.seen.2
    LEFT JOIN places AS p ON p.ip = f.address.1
    LEFT JOIN (SELECT *, 1 AS known FROM stated) AS s ON s.sha256 = d.sha256),
  -- the relays with each value, and in the row `whole` those that the dim counted. `all` has its row also with no relay
  counts AS (
    SELECT sc, fact.1 AS dim, fact.2 AS nip, v.1 AS whole, v.2 AS value, countIf(sc = 'known' OR answers AS inside) AS n,
           groupUniqArrayIf(address, inside AND has_address AND provider = '') AS plain,
           groupUniqArrayIf(address, inside AND has_address AND provider != '') AS edges,
           maxIf(n, whole) OVER of_dim AS counted, countIf(NOT whole) OVER of_dim AS keys
    FROM facts
    ARRAY JOIN ['known', 'answered'] AS sc
    ARRAY JOIN dims AS fact
    ARRAY JOIN arrayConcat([(true, '')], arrayMap(x -> (false, x),
                 arrayDistinct(arrayFilter(x -> x != '' OR fact.1 = 'all', arrayMap(x -> substringUTF8(x, 1, 64), fact.3))))) AS v
    WHERE inside OR fact.1 = 'all'
    GROUP BY sc, dim, nip, whole, value
    WINDOW of_dim AS (PARTITION BY sc, dim, nip))
SELECT D, sc, cell.1, cell.2, sum(cell.3), any(cell.4), uniqExactArray(plain), uniqExactArray(edges)
FROM (
  SELECT sc, plain, edges,
         arrayJoin(if(dim = 'operator', [('operator', if(n > 1, value, ''), n, counted),
                                         ('operator_relays', toString(least(n, 20)), toUInt64(1), keys)],
                      [(dim, value, n, counted)])) AS cell
  FROM counts WHERE NOT whole)
GROUP BY sc, cell.1, cell.2
