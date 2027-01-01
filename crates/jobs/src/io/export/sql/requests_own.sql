  -- the rows of the table `request`, which `requests::Session` fills
  own AS (
    SELECT e.kind AS k1, e.pubkey AS k2, e.created_at AS k3, e.id AS k4, e.*
    FROM events AS e FINAL
    PREWHERE e.kind IN (5, 62)
    WHERE e.insert_day <= {as_of:UInt16} AND e.id IN (SELECT k4 FROM request WHERE {{range}})
      AND {{range}})
