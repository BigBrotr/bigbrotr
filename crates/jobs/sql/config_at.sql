-- What the last start or reload of collect before the end of the insert day {cut} asked for
-- (docs/spec/statistics.md#coverage).
SELECT since, levels FROM config_log
WHERE at < toDateTime64(toDate({cut:UInt16}) + 1, 3, 'UTC')
ORDER BY at DESC LIMIT 1
