-- Of the events of the last full month (sampled.sql): how many are on a relay of each group, and how many on no relay outside it. The
-- groups are of what stands at each relay (relay_facts): company, country and AS number of its address, behind a CDN the CDN alone, and
-- the software and the operator that it states. The property '' has all events. What was said of that month before is taken away.
INSERT INTO group_month (number, month, property, value, events, alone)
WITH
  toYYYYMM(toStartOfMonth(toDate({day:UInt16}) + 1) - 1) AS full,
  software -> substringUTF8(lower(splitByChar(' ', if(position(software, '://') = 0, software,
    replaceRegexpOne(splitByChar('/', trim(TRAILING '/' FROM software))[-1], '(\\.git)+$', '')))[1]), 1, 64) AS name_of,
  facts AS (
    SELECT relay_url_id AS relay_id, argMaxIf(value, at, name = 'network') AS network, argMaxIf(value, at, name = 'country') AS place,
           argMaxIf(value, at, name = 'document') AS document, JSONExtractString(network, 'cdn') AS cdn
    FROM relay_facts WHERE at < toDateTime({until:UInt64}) GROUP BY relay_url_id),
  groups AS (
    SELECT relay_id, arrayJoin(arrayFilter(g -> g.2 NOT IN ('', '0'), [
             ('company', if(cdn = '', JSONExtractString(network, 'company'), cdn)),
             ('as_number', if(cdn = '', toString(JSONExtractUInt(network, 'asn')), '')),
             ('country', if(cdn = '', JSONExtractString(place, 'country'), '')),
             ('software', name_of(trim(JSONExtractString(document, 'doc', 'software')))),
             ('operator', extract(lower(trim(JSONExtractString(document, 'doc', 'pubkey'))), '^[0-9a-f]{64}$'))])) AS g
    FROM facts)
SELECT {number:UInt32}, full, property, value, sum(e) AS events, sum(a) AS alone
FROM (
  SELECT g.1 AS property, g.2 AS value, toInt64(count()) AS e, toInt64(countIf(in_group = on_relays)) AS a
  FROM (
    SELECT event, g, count() AS in_group, any(on_relays) AS on_relays
    FROM (SELECT event, length(relays) AS on_relays, arrayJoin(relays) AS relay_id FROM sampled WHERE number = {number:UInt32} AND month = full) AS s
    INNER JOIN groups AS r ON r.relay_id = s.relay_id
    GROUP BY event, g)
  GROUP BY g
  UNION ALL
  SELECT '', '', toInt64(count()), toInt64(count()) FROM sampled WHERE number = {number:UInt32} AND month = full
  UNION ALL
  SELECT property, value, -events, -alone FROM group_month WHERE month = full AND number IN {stand:Array(UInt32)})
GROUP BY property, value HAVING events != 0 OR alone != 0
