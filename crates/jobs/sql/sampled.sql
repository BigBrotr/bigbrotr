-- One event in {sample}, by the last byte of its id, of the last full month and of the 30 days up to {day}, each with the relays that have
-- it, by the rules of counts_changed.sql. What is counted of sets of relays is counted on these.
INSERT INTO sampled (number, event, month, day, pubkey8, relays)
WITH map AS (SELECT relay_url_id, argMax(relay_id, version) AS relay_id FROM relay_of_url WHERE version <= {map:UInt32} GROUP BY relay_url_id)
SELECT {number:UInt32}, rowNumberInAllBlocks(), toYYYYMM(toDateTime(created_at, 'UTC')), intDiv(created_at, 86400), max(signer) AS pubkey8,
       groupArrayIf(relay, held) AS relays
FROM (
  SELECT created_at, id, if(m.relay_id = 0, c.relay_url_id, m.relay_id) AS relay, max(c.signer) AS signer,
         if(countIf(import_id = 0) > 0, maxIf(c.held, import_id = 0), max(c.held)) AS held
  FROM (
    SELECT created_at, id, relay_url_id, import_id, max(change_number) % 2 = 0 AS held, max(pubkey8) AS signer
    FROM copy_changes
    WHERE created_at BETWEEN least(toUInt16(toStartOfMonth(toDate({day:UInt16}) + 1) - INTERVAL 1 MONTH), {day:UInt16} - 29) * 86400 AND {day:UInt16} * 86400 + 86399
      AND insert_day <= {day:UInt16} AND reinterpretAsUInt8(substring(id, 32, 1)) % {sample:UInt8} = 0
      AND relay_url_id NOT IN (SELECT id FROM relay_urls WHERE network = 'import')
    GROUP BY created_at, id, relay_url_id, import_id) AS c
  LEFT JOIN map AS m ON m.relay_url_id = c.relay_url_id
  GROUP BY created_at, id, relay)
GROUP BY created_at, id HAVING notEmpty(relays)
