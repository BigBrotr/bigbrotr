-- How many pubkeys are followed by so many, by the newest follow list (kind 3) of each pubkey, in the steps of pubkey_volume. What was
-- said of the month of {day} before is taken away.
INSERT INTO pubkey_followers (number, month, step, pubkeys, follows)
SELECT {number:UInt32}, toYYYYMM(toDate({day:UInt16})), step, sum(p) AS pubkeys, sum(n) AS follows
FROM (
  SELECT toUInt16(floor(4 * log2(n))) AS step, toInt64(1) AS p, toInt64(uniqExact(author)) AS n
  FROM list_span FINAL
  WHERE kind = 3 AND valid_to = 18446744073709551615 AND target != toFixedString('', 32)
  GROUP BY target
  UNION ALL
  SELECT step, -pubkeys, -follows FROM pubkey_followers
  WHERE month = toYYYYMM(toDate({day:UInt16})) AND number IN {stand:Array(UInt32)})
GROUP BY step HAVING pubkeys != 0 OR follows != 0
