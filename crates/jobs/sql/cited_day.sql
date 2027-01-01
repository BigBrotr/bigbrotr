-- The events that most pubkeys cited on a day, for each day from {a} to {b}: the first 1,000 of any citation, and of each kind of it.
-- What was said of these days before is taken away. A citing event names one event: a reply its parent, by the marker or else the
-- last e tag (NIP-10), a reaction the last one (NIP-25), a repost and a zap the first one; and up to 100 quotes. A zap is of the
-- pubkey that paid, as the request in the receipt says. A day of which the rule of what is kept took citations stays as it was: the
-- events that are left say less.
INSERT INTO cited_day (number, month, day, event_id, pubkeys, replies, reactions, reposts, quotes, zaps)
WITH
  d -> arrayExists(t -> (d + 1) * 86400 > t.1 AND (d + 1) * 86400 <= t.2
                        AND arrayExists(k -> arrayExists(c -> c BETWEEN k.1 AND k.2, [1, 6, 7, 16, 1111, 9735]), t.3),
                   CAST({taken:String}, 'Array(Tuple(UInt64, UInt64, Array(Tuple(UInt16, UInt16))))')) AS is_cut,
  names AS (
    SELECT created_at, kind,
           if(kind = 9735, unhex(JSONExtractString(arrayFirst(t -> t[1] = 'description', tags)[2], 'pubkey')), substring(pubkey, 1, 32)) AS who,
           arrayFilter(t -> t[1] IN ('e', 'q') AND match(t[2], '^[0-9a-f]{64}$'), tags) AS known,
           arrayFilter(t -> t[1] = 'e', known) AS e,
           multiIf(kind IN (1, 1111), arrayConcat(arrayFilter(t -> t[4] = 'reply', e), arrayFilter(t -> t[4] = 'root', e),
                                                  arrayReverse(arrayFilter(t -> t[4] != 'mention', e))),
                   kind = 7, arrayReverse(e), e) AS of_one,
           arrayFilter(t -> t[1] = 'q' AND kind IN (1, 1111), known) AS quotes
    FROM events FINAL
    WHERE kind IN (1, 6, 7, 16, 1111, 9735) AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND insert_day <= {day:UInt16}
      AND toUInt32(_partition_id) NOT IN {closed:Array(UInt32)} AND NOT is_cut(toUInt64(intDiv(least(created_at, 4294967295), 86400)))),
  by_event AS (
    SELECT intDiv(least(created_at, 4294967295), 86400) AS day, toFixedString(unhex(x.2), 32) AS event_id,
           any(multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(created_at, 'UTC')))) AS month,
           [uniqExact(who), uniqExactIf(who, x.1 = 1), uniqExactIf(who, x.1 = 2), uniqExactIf(who, x.1 = 3), uniqExactIf(who, x.1 = 4),
            uniqExactIf(who, x.1 = 5)] AS n
    FROM names
    ARRAY JOIN arrayConcat(arrayMap(t -> (multiIf(kind = 7, 2, kind IN (6, 16), 3, kind = 9735, 5, 1), t[2]), arraySlice(of_one, 1, 1)),
                           arrayMap(t -> (4, t[2]), arraySlice(quotes, 1, 100))) AS x
    WHERE length(who) = 32
    GROUP BY day, event_id)
SELECT {number:UInt32}, month, day, event_id, sum(n[1]) AS pubkeys, sum(n[2]) AS replies, sum(n[3]) AS reactions, sum(n[4]) AS reposts,
       sum(n[5]) AS quotes, sum(n[6]) AS zaps
FROM (
  SELECT month, day, event_id, any(arrayMap(x -> toInt64(x), n)) AS n
  FROM (SELECT * FROM by_event ARRAY JOIN arrayEnumerate(n) AS by WHERE n[by] > 0 ORDER BY n[by] DESC, n[1] DESC, event_id LIMIT 1000 BY day, by)
  GROUP BY month, day, event_id
  UNION ALL
  SELECT month, day, event_id, [-pubkeys, -replies, -reactions, -reposts, -quotes, -zaps] FROM cited_day
  WHERE day BETWEEN intDiv(least({a:UInt64}, 4294967295), 86400) AND intDiv(least({b:UInt64}, 4294967295), 86400)
    AND month NOT IN {closed:Array(UInt32)} AND number IN {stand:Array(UInt32)} AND NOT is_cut(toUInt64(day)))
GROUP BY month, day, event_id
HAVING pubkeys != 0 OR replies != 0 OR reactions != 0 OR reposts != 0 OR quotes != 0 OR zaps != 0
