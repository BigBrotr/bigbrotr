-- The first bytes of the authors with a version of {kind} up to the insert day {d}: the chunks of write_relay_span and
-- of follow_span (docs/spec/statistics.md#write-relay-span, #follow-span).
SELECT DISTINCT reinterpretAsUInt8(substring(pubkey, 1, 1)) AS c FROM events
WHERE kind = {kind:UInt16} AND ins <= {d:UInt16}
ORDER BY c
