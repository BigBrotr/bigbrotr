-- The current follows (docs/spec/data.md#export): the open spans of `list_span`, which holds the insert days up to the
-- cut and no later one while this runs (`graph::Lists`).
SELECT
  s.target AS k1, s.author AS k2,
  144 AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  lower(hex(s.target)) AS followed,
  lower(hex(s.author)) AS follower
FROM list_span AS s FINAL
WHERE s.kind = 3 AND s.target != toFixedString('', 32) AND s.valid_to = 18446744073709551615
