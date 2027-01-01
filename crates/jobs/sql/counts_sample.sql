-- How many events the last full month and the 30 days up to {day} have: as many as sampled.sql would take of them all.
SELECT count() FROM events
WHERE created_at BETWEEN least(toUInt16(toStartOfMonth(toDate({day:UInt16}) + 1) - INTERVAL 1 MONTH), {day:UInt16} - 29) * 86400 AND {day:UInt16} * 86400 + 86399
  AND insert_day <= {day:UInt16}
