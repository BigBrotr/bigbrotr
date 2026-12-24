-- The events of the month {m}, each counted once per dim by the set of canonical relays that were seen holding it
-- (docs/spec/statistics.md#holder-month): cover, by the holder with the best place; no_other_host and no_other_network,
-- by the one host or network of every holder. The restricted kinds are left out, as in seen_only_here. g: the relays of
-- the rank rows of the run, the place of each, its host, and the number and the name of its network.
INSERT INTO holder_month_next
WITH (
  SELECT (groupArray(ranked.relay), groupArray(ranked.position), groupArray(r.host),
          groupArray(toUInt8(r.network)), groupArray(toString(r.network)))
  FROM (
    SELECT toUInt32(key) AS relay, position FROM holder_month_next WHERE month = {m:Date} AND dim = 'rank'
  ) AS ranked
  INNER JOIN (SELECT id, host, network FROM relays FINAL) AS r ON r.id = ranked.relay
) AS g
SELECT {m:Date}, cell.1 AS dim, cell.2 AS key, cell.3 AS position,
       count(), countIf(kind = 1), countIf(length(holders) = 1), {d:UInt16}
FROM (
  SELECT kind, copies.relay AS holders,
         arraySort(arrayMap(r -> (transform(r, g.1, g.2, toUInt32(4294967295)), r), holders))[1] AS best,
         arrayDistinct(arrayMap(r -> transform(r, g.1, g.3, toUInt32(0)), holders)) AS hosts,
         arrayDistinct(arrayMap(r -> transform(r, g.1, g.4, toUInt8(0)), holders)) AS networks,
         [('cover', toString(best.2), best.1),
          ('no_other_host', if(length(hosts) = 1, toString(hosts[1]), ''), 0),
          ('no_other_network', if(length(networks) = 1, transform(networks[1], g.4, g.5, ''), ''), 0)] AS cells
  FROM month_events
  WHERE NOT restricted)
ARRAY JOIN cells AS cell
WHERE cell.2 != ''
GROUP BY dim, key, position
