  -- the ids of the relay of the filter, once for a copy that entered in the window and once for one before
  seen AS (
    SELECT id, insert_day >= {first_insert_day:UInt16} AS late FROM copy_changes
    WHERE relay_url_id IN (SELECT id FROM relay_urls
                    WHERE dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(id), id) = {relay:UInt32})
      AND created_at BETWEEN {from:UInt64} AND {to:UInt64} AND insert_day <= {as_of:UInt16}),
  own AS (
    SELECT e.kind AS k1, e.pubkey AS k2, e.created_at AS k3, e.id AS k4, e.*
    FROM events AS e FINAL
    -- before FINAL merges their tags; right for columns of the sorting key alone
    PREWHERE (empty({kinds:Array(UInt16)}) OR e.kind IN {kinds:Array(UInt16)})
      AND e.created_at BETWEEN {from:UInt64} AND {to:UInt64}
    WHERE {{entered}}
      AND {{range}})
