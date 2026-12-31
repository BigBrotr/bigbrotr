-- The group of each relay with a rank row of the month {m} in each census dim of holder_month, as the census rows say it
-- now (docs/spec/statistics.md#holder-groups), into holder_groups, made new before: the address of the newest open check
-- that answered, its AS and its country, and what the newest NIP-11 document states, however old. A row of a round stored
-- `unknown` is no evidence. A relay that has no such row takes that of an alias. A CDN address is the group of its
-- provider, and a relay with no value is a group of its own, `relay:<id>`: a software name that begins so is no value.
INSERT INTO holder_groups
WITH
  census AS (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
           argMax((assumeNotNull(ip), toString(cdn)), (relay = r, at)) FILTER (WHERE type = 'open') AS address,
           countIf(type = 'open') > 0 AS has_address,
           argMax(assumeNotNull(doc), (relay = r, at)) FILTER (WHERE type = 'nip11') AS sha256
    FROM checks
    WHERE type IN ('open', 'nip11') AND method < 128 AND status = 'ok' AND if(type = 'open', ip IS NOT NULL, doc IS NOT NULL)
      AND round NOT IN (SELECT round FROM rounds WHERE status = 'unknown')
    GROUP BY r),
  stated AS (
    SELECT sha256, any(JSONExtractString(body, 'pubkey')) AS key,
           any(substringUTF8(JSONExtractString(facts, 'software'), 1, 64)) AS software
    FROM docs FINAL WHERE sha256 IN (SELECT sha256 FROM census) GROUP BY sha256)
SELECT dim.1, relay, toUInt32(dense_rank() OVER (PARTITION BY dim.1 ORDER BY group_name)),
       if(dim.2 = '', concat('relay:', toString(relay)), dim.2) AS group_name
FROM (
  SELECT ranked.relay AS relay,
         if(c.has_address AND c.address.2 != '', concat('cdn:', c.address.2), '') AS cdn,
         [('no_other_address', multiIf(cdn != '', cdn, NOT c.has_address, '', replaceRegexpOne(toString(c.address.1), '^::ffff:([0-9.]+)$', '\\1'))),
          ('no_other_asn', if(cdn != '', cdn, ifNull(toString(p.asn), ''))),
          ('no_other_country', if(cdn != '', cdn, p.country)),
          ('no_other_operator', if(match(s.key, '^[0-9a-f]{64}$'), s.key, '')),
          ('no_other_software', if(startsWith(s.software, 'relay:'), '', s.software))] AS dims
  FROM (SELECT toUInt32(key) AS relay FROM holder_month_next WHERE month = {m:Date} AND dim = 'rank') AS ranked
  LEFT JOIN census AS c ON c.r = ranked.relay
  LEFT JOIN address_place(until = fromUnixTimestamp64Milli({sent_ms:Int64})) AS p ON p.ip = c.address.1 AND c.has_address
  LEFT JOIN stated AS s ON s.sha256 = c.sha256)
ARRAY JOIN dims AS dim
SETTINGS join_use_nulls = 0
