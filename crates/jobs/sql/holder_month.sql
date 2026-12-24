-- The events of the month {m}, each counted once per dim by the set of canonical relays that were seen holding it
-- (docs/spec/statistics.md#holder-month): cover, by the holder with the best place; no_other_host and no_other_network,
-- by the one host or network of every holder; the five census dims, by the one group of every holder. The restricted kinds
-- are left out, as in seen_only_here. g: the relays of the rank rows of the run, the place of each, its host, and the
-- number and the name of its network. c: per census dim the relays, the number of the group of each and its name.
INSERT INTO holder_month_next
WITH (
  SELECT (groupArray(ranked.relay), groupArray(ranked.position), groupArray(r.host),
          groupArray(toUInt8(r.network)), groupArray(toString(r.network)))
  FROM (
    SELECT toUInt32(key) AS relay, position FROM holder_month_next WHERE month = {m:Date} AND dim = 'rank'
  ) AS ranked
  INNER JOIN (SELECT id, host, network FROM relays FINAL) AS r ON r.id = ranked.relay
) AS g,
(
  SELECT (groupArrayIf(relay, dim = 'no_other_address'), groupArrayIf(grp, dim = 'no_other_address'),
          groupArrayIf(name, dim = 'no_other_address'),
          groupArrayIf(relay, dim = 'no_other_asn'), groupArrayIf(grp, dim = 'no_other_asn'),
          groupArrayIf(name, dim = 'no_other_asn'),
          groupArrayIf(relay, dim = 'no_other_country'), groupArrayIf(grp, dim = 'no_other_country'),
          groupArrayIf(name, dim = 'no_other_country'),
          groupArrayIf(relay, dim = 'no_other_operator'), groupArrayIf(grp, dim = 'no_other_operator'),
          groupArrayIf(name, dim = 'no_other_operator'),
          groupArrayIf(relay, dim = 'no_other_software'), groupArrayIf(grp, dim = 'no_other_software'),
          groupArrayIf(name, dim = 'no_other_software'))
  FROM holder_groups
) AS c
SELECT {m:Date}, cell.1 AS dim, cell.2 AS key, cell.3 AS position,
       count(), countIf(kind = 1), countIf(length(holders) = 1), {d:UInt16}
FROM (
  SELECT kind, copies.relay AS holders,
         arraySort(arrayMap(r -> (transform(r, g.1, g.2, toUInt32(4294967295)), r), holders))[1] AS best,
         arrayDistinct(arrayMap(r -> transform(r, g.1, g.3, toUInt32(0)), holders)) AS hosts,
         arrayDistinct(arrayMap(r -> transform(r, g.1, g.4, toUInt8(0)), holders)) AS networks,
         arrayDistinct(arrayMap(r -> transform(r, c.1, c.2, toUInt32(0)), holders)) AS address_groups,
         arrayDistinct(arrayMap(r -> transform(r, c.4, c.5, toUInt32(0)), holders)) AS asn_groups,
         arrayDistinct(arrayMap(r -> transform(r, c.7, c.8, toUInt32(0)), holders)) AS country_groups,
         arrayDistinct(arrayMap(r -> transform(r, c.10, c.11, toUInt32(0)), holders)) AS operator_groups,
         arrayDistinct(arrayMap(r -> transform(r, c.13, c.14, toUInt32(0)), holders)) AS software_groups,
         [('cover', toString(best.2), best.1),
          ('no_other_host', if(length(hosts) = 1, toString(hosts[1]), ''), 0),
          ('no_other_network', if(length(networks) = 1, transform(networks[1], g.4, g.5, ''), ''), 0),
          ('no_other_address', if(length(address_groups) = 1, transform(address_groups[1], c.2, c.3, ''), ''), 0),
          ('no_other_asn', if(length(asn_groups) = 1, transform(asn_groups[1], c.5, c.6, ''), ''), 0),
          ('no_other_country', if(length(country_groups) = 1, transform(country_groups[1], c.8, c.9, ''), ''), 0),
          ('no_other_operator', if(length(operator_groups) = 1, transform(operator_groups[1], c.11, c.12, ''), ''), 0),
          ('no_other_software', if(length(software_groups) = 1, transform(software_groups[1], c.14, c.15, ''), ''), 0)] AS cells
  FROM month_events
  WHERE NOT restricted)
ARRAY JOIN cells AS cell
WHERE cell.2 != ''
GROUP BY dim, key, position
