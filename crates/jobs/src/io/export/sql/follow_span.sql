-- The history of every follow, with a row for each list: the columns of `bb.follow_spans` (docs/spec/data.md#views).
-- `list_span` holds the insert days up to the cut and no later one while this runs (`graph::Lists`).
SELECT
  s.target AS k1, s.author AS k2, s.valid_from AS k3, s.list AS k4,
  235 AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  if(s.target = toFixedString('', 32), NULL, lower(hex(s.target))) AS followed,
  lower(hex(s.author)) AS follower,
  s.valid_from AS valid_from,
  nullIf(s.valid_to, 18446744073709551615) AS valid_to,
  lower(hex(s.list)) AS list_id,
  toDate(s.insert_day) AS insert_day,
  toBool(s.tags_known) AS tags_known,
  toDate({as_of:UInt16}) AS as_of
FROM list_span AS s FINAL
WHERE s.kind = 3
