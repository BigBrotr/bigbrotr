-- The one read of the record for every result: each touched event of a slice with its relays before (the copies of the insert
-- days below {from}, by the relay map of the last count) and now (up to {day}, by the map of this one). Each result takes
-- its old part away and adds the new one, so it never reads the record itself.
INSERT INTO changed (number, event, month, day, kind, was, now, moves)
WITH
  -- The relays of an event, from its rows (relay, import, URL, change number, open): one for each relay, whatever its URLs.
  -- Nearly always each row is a relay of its own. Else: a relay has the event while one of its URLs has it, and the word
  -- of an import counts only on a relay where this installation noticed nothing itself. The same change can have two rows.
  rows -> arraySplit((row, before) -> row.1 != before, rows, arrayPopBack(arrayPushFront(rows.1, 0))) AS by_relay,
  rows -> if(length(rows) = arrayUniq(rows.1),
    arrayMap(row -> (row.1, row.4 % 2 = 0, row.5), rows),
    arrayMap(r -> (r[1].1,
                   arrayExists(i -> r[i].4 % 2 = 0 AND (r[i].2, r[i].3) != (r[i + 1].2, r[i + 1].3) AND (r[i].2 = 0 OR r[1].2 > 0), arrayEnumerate(r)),
                   arrayMax(r.5)),
             by_relay(arraySort(rows)))) AS relays,
  relays -> arrayMap(r -> toUInt64(r.1) * 4 + r.2 * 2 + r.3, relays) AS as_numbers,
  (numbers, sign) -> arrayMap(n -> (sign, intDiv(n, 4), intDiv(n, 2) % 2, n % 2), numbers) AS as_moves,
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
       arrayConcat(as_moves(arrayExcept(as_numbers(was), as_numbers(now)), -1), as_moves(arrayExcept(as_numbers(now), as_numbers(was)), 1)) AS moves
FROM (
  SELECT created_at, id, kind, import_id, relay_url_id, change_number, insert_day, is_there,
         method IN ('live', 'req') AND NOT with_auth AS open,
         transform(relay_url_id, map.1, map.2, relay_url_id) AS relay_before, transform(relay_url_id, map.1, map.3, relay_url_id) AS relay_now
  FROM (
    SELECT created_at, id, kind, import_id, relay_url_id, change_number, insert_day, method, with_auth, true AS is_there
    FROM copy_changes FINAL
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND (created_at, substring(id, 1, 8)) IN (slice) AND insert_day <= {day:UInt16}
    UNION ALL
    SELECT created_at, id, kind, import_id, relay_url_id, change_number, insert_day, method, with_auth, false
    FROM removed_copies FINAL
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND (created_at, substring(id, 1, 8)) IN (slice) AND insert_day < {from:UInt16}
      AND removal > {removal_before:UInt64} AND removal <= {removal:UInt64})
  -- the events of a file of an import are on no relay that anybody knows
  WHERE relay_url_id NOT IN (SELECT id FROM relay_urls WHERE network = 'import'))
GROUP BY created_at, id
