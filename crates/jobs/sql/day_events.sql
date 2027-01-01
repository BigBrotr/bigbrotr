-- When the events first came that a relay gave on the insert days {d1} to {d2}: one row for each event and day x of them
-- on which a relay had it for the first time, with the earliest time up to that day, one slice {a} to {b} of created_at
-- (docs/spec/statistics.md#day-job) with the ids {i} to {j}. A copy that comes later moves no time of an earlier day. The
-- pseudo relay of an import gave nothing. {every}: every event up to {d2}, as a rebuild reads them.
INSERT INTO day_events_slice
SELECT created_at, id, x, arrayMin(arrayFilter((time, day) -> day <= x, times, days)) AS fs
FROM (
  SELECT created_at, id, groupArray(f.noticed_at) AS times, groupArray(f.insert_day) AS days
  FROM (
    SELECT created_at, id, min(first) AS f
    FROM copy_changes
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND change_number = 0 AND insert_day <= {d2:UInt16}
      -- 8 bytes of an id, as in day_known.sql: an event more has no row on the days. The hours let the engine open only
      -- the granules that the days touch
      AND ({every:Bool} OR (
        intDiv(created_at, 3600) IN (
          SELECT intDiv(created_at, 3600) FROM copy_changes
          WHERE change_number = 0 AND insert_day BETWEEN {d1:UInt16} AND {d2:UInt16}
            AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
        AND reinterpretAsUInt64(id) IN (
          SELECT reinterpretAsUInt64(id) FROM copy_changes
          WHERE change_number = 0 AND insert_day BETWEEN {d1:UInt16} AND {d2:UInt16}
            AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))))
      AND relay_url_id NOT IN (SELECT id FROM relay_urls WHERE network = 'import')
    GROUP BY created_at, id, relay_url_id, change_number, method, with_auth, import_id)
  GROUP BY created_at, id)
ARRAY JOIN arrayDistinct(arrayFilter(day -> day BETWEEN {d1:UInt16} AND {d2:UInt16}, days)) AS x
-- a read in order holds a block of each part of the table, and a fill can meet very many: so the blocks are small
SETTINGS optimize_aggregation_in_order = 1, max_block_size = 1024, aggregation_in_order_max_block_bytes = 100000
