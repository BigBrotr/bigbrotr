-- The events whose first body row has an insert day of {d1} to {d2}, one slice {a} to {b} of created_at
-- (docs/spec/statistics.md#day-job). {every}: as in day_pairs. What is new is found in events, never in sightings
-- (docs/spec/statistics.md#no-sighting); level and tags are those of the row that FINAL keeps. The arrival is from
-- day_events, or the end of the insert day of an event with no sighting.
INSERT INTO day_new_slice
SELECT e.kind, e.pubkey, e.created_at, e.id, e.content_len, e.lvl,
       if(e.kind IN (0, 3, 5, 62) OR e.kind BETWEEN 10000 AND 19999 OR e.kind BETWEEN 30000 AND 39999, e.tg, []) AS tags,
       e.exp, e.fi,
       if(de.x = 0, toDateTime64(toDate(e.fi) + 1, 3, 'UTC'), de.fs) AS arrival,
       has({removed_ev:Array(UInt32)},
           multiIf(e.created_at < 1577836800, 0, e.created_at >= 2208988800, 1,
                   toYYYYMM(toDateTime(least(e.created_at, 4294967295))))) AS readded,
       [] AS facets
FROM (
  SELECT kind, pubkey, created_at, id, any(content_len) AS content_len,
         argMax(events.level, events.ver) AS lvl,
         argMax(events.tags, events.ver) AS tg,
         toUInt64OrZero(arrayFirst(t -> t[1] = 'expiration', tg)[2]) AS exp,
         min(ins) AS fi
  FROM events
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins <= {d2:UInt16}
    AND ({every:Bool} OR (kind, pubkey, created_at, id) IN (
      SELECT kind, pubkey, created_at, id FROM events
      WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16}
        AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})))
  GROUP BY kind, pubkey, created_at, id
  HAVING fi BETWEEN {d1:UInt16} AND {d2:UInt16}
) AS e
LEFT JOIN (
  SELECT created_at, id, x, fs FROM day_events
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
) AS de ON de.created_at = e.created_at AND de.id = e.id AND de.x = e.fi
