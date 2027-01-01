-- The relays that still have each event of a page of `refetch_page`, as far as the record knows, the one where it was
-- noticed last first; `ids` is
-- the hex of the ids, 64 characters each, and `at` their `created_at`.
SELECT id, arrayMap(r -> r.2, arrayReverseSort(groupArray((seen, relay_url_id)))) AS relays
FROM (
  SELECT created_at, id, relay_url_id, max(noticed_at) AS seen
  FROM copy_changes
  WHERE (created_at, id) IN (
    SELECT k.1, toFixedString(unhex(k.2), 32)
    FROM (SELECT arrayJoin(arrayMap((t, i) -> (t, substring({ids:String}, 64 * i - 63, 64)),
                                    {at:Array(UInt64)}, arrayEnumerate({at:Array(UInt64)}))) AS k))
  GROUP BY created_at, id, relay_url_id HAVING argMax(change_number, (import_id = 0, change_number)) % 2 = 0)
GROUP BY created_at, id
