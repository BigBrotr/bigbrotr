-- Each pubkey of which this count changed a day, with all its days before and now, for the results that follow a pubkey; with {whole}
-- every pubkey, as if nothing was counted before. One of {parts} equal parts of them.
INSERT INTO pubkeys_changed (number, pubkey8, was, now)
SELECT {number:UInt32}, pubkey8, groupArrayIf((month, day, kind, before), before > 0 AND NOT {whole:Bool}) AS was, groupArrayIf((month, day, kind, after), after > 0) AS now
FROM (
  SELECT pubkey8, month, day, kind, sumIf(events, number != {number:UInt32}) AS before, sum(events) AS after
  FROM pubkey_day
  WHERE (number = {number:UInt32} OR number IN (SELECT number FROM counted_now))
    AND sipHash64(pubkey8) % {parts:UInt64} = {part:UInt64}
    AND ({whole:Bool} OR pubkey8 IN (SELECT pubkey8 FROM pubkey_day WHERE number = {number:UInt32} GROUP BY month, pubkey8, day, kind HAVING sum(events) != 0))
  GROUP BY pubkey8, month, day, kind)
GROUP BY pubkey8
