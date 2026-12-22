-- The first bytes of the authors with a kind 10002 version up to the insert day {d}: the chunks of write_relay_span
-- (docs/spec/statistics.md#write-relay-span).
SELECT DISTINCT reinterpretAsUInt8(substring(pubkey, 1, 1)) AS c FROM events
WHERE kind = 10002 AND ins <= {d:UInt16}
ORDER BY c
