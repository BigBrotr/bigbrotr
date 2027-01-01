-- The one read of the record for every result: each touched event of a slice with its relays before (the copies of the insert
-- days below {from}, by the relay map of the last count) and now (up to {day}, by the map of this one). Each result takes
-- its old part away and adds the new one, so it never reads the record itself.
INSERT INTO changed (number, event, month, day, kind, was, now, moves, live)
WITH
  -- The relays of an event, from its rows (relay, import, URL, change number, open): one for each relay, whatever its URLs.
  -- Nearly always each row is a relay of its own. Else: a relay has the event while one of its URLs has it, and the word
  -- of an import counts only on a relay where this installation noticed nothing itself. The same change can have two rows,
  -- noticed in two ways, or written twice and not merged yet: so the read needs no FINAL.
  rows -> arraySplit((row, before) -> row.1 != before, rows, arrayPopBack(arrayPushFront(rows.1, 0))) AS by_relay,
  rows -> if(length(rows) = arrayUniq(rows.1),
    arrayMap(row -> (row.1, row.4 % 2 = 0, row.5), rows),
    arrayMap(r -> (r[1].1,
                   arrayExists(i -> r[i].4 % 2 = 0 AND (r[i].2, r[i].3) != (r[i + 1].2, r[i + 1].3) AND (r[i].2 = 0 OR r[1].2 > 0), arrayEnumerate(r)),
                   arrayMax(r.5)),
             by_relay(arraySort(rows)))) AS relays,
  relays -> arrayMap(r -> toUInt64(r.1) * 4 + r.2 * 2 + r.3, relays) AS as_numbers,
  (numbers, sign) -> arrayMap(n -> (sign, intDiv(n, 4), intDiv(n, 2) % 2, n % 2), numbers) AS as_moves,
  -- The first relay that gave the event live, the second and the fifth, each with its delay in steps: from the rows (time, relay,
  -- live) of this installation, when the first of them all is a live one.
  (time, at) -> if(intDiv(time, 1000) < at, 0, arrayFirst(ms -> time - at * 1000 <= ms OR ms = 4294967295,
    [100, 200, 300, 500, 700, 1000, 1500, 2000, 3000, 5000, 7000, 10000, 15000, 20000, 30000, 60000, 120000, 300000, 600000, 1200000,
     1800000, 3600000, 7200000, 10800000, 21600000, 43200000, 86400000, 4294967295])) AS at_most,
  rows -> if(rows[1].3, arrayFilter((row, nth) -> row.3 AND nth = 1, rows, arrayEnumerateUniq(rows.2, rows.3)), []) AS live_firsts,
  (sign, firsts, at) -> arrayMap(nth -> (sign, nth, firsts[nth].2, at_most(firsts[nth].1, at)),
                                 arrayFilter(nth -> nth <= length(firsts), [1, 2, 5])) AS as_live,
  -- of a -1 and a 1 that say the same, none
  both -> arrayFilter(x -> NOT has(both, (-x.1, x.2, x.3, x.4)), both) AS differing,
  (SELECT (groupArray(relay_url_id), groupArray(before), groupArray(now))
   FROM (SELECT relay_url_id,
                if((argMaxIf(relay_id, version, version <= {map_before:UInt32}) AS b) = 0, relay_url_id, b) AS before,
                if((argMaxIf(relay_id, version, version <= {map:UInt32}) AS n) = 0, relay_url_id, n) AS now
         FROM relay_of_url GROUP BY relay_url_id)) AS map,
  slice AS (SELECT created_at, id8 FROM touched WHERE number = {number:UInt32} AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
                                                  AND reinterpretAsUInt64(id8) % {parts:UInt64} = {part:UInt64})
SELECT {number:UInt32} AS number, rowNumberInAllBlocks() AS event,
       multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(created_at, 'UTC'))) AS month,
       intDiv(least(created_at, 4294967295), 86400) AS day, any(kind) AS kind,
       relays(groupArrayIf((relay_before, import_id, relay_url_id, change_number, open), insert_day < {from:UInt16})) AS was,
       relays(groupArrayIf((relay_now, import_id, relay_url_id, change_number, open), is_there)) AS now,
       arrayConcat(as_moves(arrayExcept(as_numbers(was), as_numbers(now)), -1), as_moves(arrayExcept(as_numbers(now), as_numbers(was)), 1)) AS moves,
       differing(arrayConcat(
         as_live(-1, live_firsts(arraySort(groupArrayIf((time, relay_before, method = 'live'), import_id = 0 AND insert_day < {from:UInt16}))), created_at),
         as_live(1, live_firsts(arraySort(groupArrayIf((time, relay_now, method = 'live'), import_id = 0 AND is_there))), created_at))) AS live
FROM (
  SELECT created_at, id, kind, import_id, relay_url_id, change_number, insert_day, is_there, method,
         toUInt64(greatest(toUnixTimestamp64Milli(noticed_at), 0)) AS time,
         method IN ('live', 'req') AND NOT with_auth AS open,
         transform(relay_url_id, map.1, map.2, relay_url_id) AS relay_before, transform(relay_url_id, map.1, map.3, relay_url_id) AS relay_now
  FROM (
    SELECT created_at, id, kind, import_id, relay_url_id, change_number, insert_day, method, with_auth, noticed_at, true AS is_there
    FROM copy_changes
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND (created_at, toFixedString(substring(id, 1, 8), 8)) IN (slice) AND insert_day <= {day:UInt16}
    UNION ALL
    SELECT created_at, id, kind, import_id, relay_url_id, change_number, insert_day, method, with_auth, noticed_at, false
    FROM removed_copies
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND (created_at, toFixedString(substring(id, 1, 8), 8)) IN (slice) AND insert_day < {from:UInt16}
      AND removal > {removal_before:UInt64} AND removal <= {removal:UInt64})
  -- the events of a file of an import are on no relay that anybody knows
  WHERE relay_url_id NOT IN (SELECT id FROM relay_urls WHERE network = 'import'))
GROUP BY created_at, id
