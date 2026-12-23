-- The relays that served or announced each event of a page of `refetch_page`, the one that did it last first; `ids` is
-- the hex of the ids, 64 characters each, and `at` their `created_at`.
SELECT id, arrayMap(r -> r.2, arrayReverseSort(groupArray((seen, relay)))) AS relays
FROM (
  SELECT created_at, id, relay, max(first_seen) AS seen
  FROM sightings
  WHERE (created_at, id) IN (
    SELECT k.1, toFixedString(unhex(k.2), 32)
    FROM (SELECT arrayJoin(arrayMap((t, i) -> (t, substring({ids:String}, 64 * i - 63, 64)),
                                    {at:Array(UInt64)}, arrayEnumerate({at:Array(UInt64)}))) AS k))
  GROUP BY created_at, id, relay)
GROUP BY created_at, id
