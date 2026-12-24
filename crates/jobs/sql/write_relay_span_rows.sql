-- The rows of write_relay_span after the URL rules (docs/spec/statistics.md#write-relay-span).
INSERT INTO write_relay_span_next
SELECT unhex(author), url, marker, t_from, unhex(list), t_to, known
FROM input('author String, url String, marker String, t_from UInt64, t_to UInt64, list String, known UInt8')
