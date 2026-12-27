-- The rows of write_relay_span after the URL rules (docs/spec/statistics.md#write-relay-span): one per relay of a version.
INSERT INTO write_relay_span_slice
SELECT unhex(author), relay.1, relay.2, t_from, unhex(list), t_to, known
FROM input('author String, t_from UInt64, t_to UInt64, list String, known UInt8, relays Array(Tuple(String, String))')
ARRAY JOIN relays AS relay
