-- The vanish requests (kind 62) of day_new, for the URL rules: the relay tags of each one, and whether one of them is
-- ALL_RELAYS (docs/spec/statistics.md#deletion). The rows with readded = 1 too, as in deletion.sql.
SELECT hex(pubkey) AS author,
       arrayFilter(u -> u != 'ALL_RELAYS', arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'relay', tags) AS relay)) AS urls,
       arrayExists(t -> t[2] = 'ALL_RELAYS', relay) AS every, created_at, hex(id) AS request
FROM day_new
WHERE kind = 62
