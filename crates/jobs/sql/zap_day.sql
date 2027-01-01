-- The receipts of zaps: who signed them, what was zapped, and how much. Any service can sign any receipt: nobody can prove one. The
-- amount is the one in the invoice, in the units of BOLT 11; 0: the invoice states none.
INSERT INTO zap_day (number, month, day, service, target, at_most, receipts, msat)
SELECT {number:UInt32}, month, day, service, target,
       arrayFirst(sats -> msat_of_one <= sats * 1000 OR sats = 4294967295, [0, 21, 100, 1000, 10000, 100000, 1000000, 4294967295]) AS at_most,
       count() AS receipts, sum(toInt128(msat_of_one)) AS msat
FROM (
  WITH name -> arrayFirst(t -> t[1] = name, tags)[2] AS tag,
       extractGroups(lower(tag('bolt11')), '^lnbc([1-9][0-9]{0,17})([munp]?)1') AS amount,
       toUInt128OrZero(amount[1]) * transform(amount[2], ['', 'm', 'u', 'n', 'p'], [1000000000000, 1000000000, 1000000, 1000, 1], 0) AS tenths
  SELECT multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(created_at, 'UTC'))) AS month,
         intDiv(least(created_at, 4294967295), 86400) AS day, pubkey AS service,
         multiIf(tag('e') != '', 'event', tag('a') != '', 'address', 'pubkey') AS target,
         if(tenths <= 21000000000000000000, toUInt64(intDiv(tenths, 10)), 0) AS msat_of_one
  FROM events FINAL
  WHERE kind = 9735 AND insert_day BETWEEN {from:UInt16} AND {day:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
    AND toUInt32(_partition_id) NOT IN {closed:Array(UInt32)} AND month NOT IN {again:Array(UInt32)}
    AND NOT arrayExists(t -> created_at >= t.1 AND created_at < t.2 AND arrayExists(k -> kind BETWEEN k.1 AND k.2, t.3),
                      CAST({taken:String}, 'Array(Tuple(UInt64, UInt64, Array(Tuple(UInt16, UInt16))))')))
GROUP BY month, day, service, target, at_most
