-- The pubkeys that the receipts of zaps name: who received, and who paid, as the request in the receipt says (NIP-57). Nobody can
-- prove a receipt. A payer who did not want to be known has signed with a key of one zap, and is left out.
INSERT INTO zap_pubkey_month (number, month, pubkey8, side, receipts, msat)
WITH
  name -> arrayFirst(t -> t[1] = name, tags)[2] AS tag,
  extractGroups(lower(tag('bolt11')), '^lnbc([1-9][0-9]{0,17})([munp]?)1') AS amount,
  toUInt128OrZero(amount[1]) * transform(amount[2], ['', 'm', 'u', 'n', 'p'], [1000000000000, 1000000000, 1000000, 1000, 1], 0) AS tenths,
  JSONExtract(tag('description'), 'Tuple(kind UInt32, pubkey String, tags Array(Array(String)))') AS request
SELECT {number:UInt32} AS number, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(created_at, 'UTC'))) AS month,
       substring(unhex(p.2), 1, 8) AS pubkey8, p.1 AS side, count() AS receipts,
       sum(if(tenths <= 21000000000000000000, toInt128(intDiv(tenths, 10)), 0)) AS msat
FROM events FINAL
ARRAY JOIN arrayFilter(p -> match(p.2, '^[0-9a-f]{64}$'),
  [('received', tag('p')), ('paid', if(request.kind = 9734 AND NOT arrayExists(t -> t[1] = 'anon', request.tags), request.pubkey, ''))]) AS p
WHERE kind = 9735 AND insert_day BETWEEN {from:UInt16} AND {day:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
  AND toUInt32(_partition_id) NOT IN {closed:Array(UInt32)} AND month NOT IN {again:Array(UInt32)}
GROUP BY month, pubkey8, side
