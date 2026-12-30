-- The write relays that the authors {p} to {q} of the month, {first} to {last}, declared, once for each version of a list
-- that held for some time of it (docs/spec/statistics.md#month-events): one row with the relay 0 for the version itself, and
-- one for each relay that it names, but none for a relay with no copy of an event of the month and no session that asked
-- for it: a list can name every relay. `known` = 0: the version is stored with no tags. Two addresses of one relay are two
-- equal rows.
INSERT INTO month_lists_slice
SELECT w.pubkey, w.t_from, w.t_to, w.tags_known, dictGetOrDefault('canon', 'canonical', toUInt64(r.id), r.id) AS named
FROM write_relay_span AS w FINAL LEFT JOIN relays AS r ON r.url = w.url
WHERE w.t_from < w.t_to AND w.marker IN ('', 'write') AND w.t_from <= {last:UInt64} AND w.t_to > {first:UInt64}
  AND w.pubkey BETWEEN unhex({p:String}) AND unhex({q:String}) AND w.pubkey IN (
    SELECT pubkey FROM month_bodies WHERE pubkey BETWEEN unhex({p:String}) AND unhex({q:String}))
  AND (w.url = '' OR r.id != 0 AND named IN (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) FROM sightings
    WHERE created_at BETWEEN {first:UInt64} AND {last:UInt64} AND ins <= {d:UInt16}
    UNION DISTINCT SELECT relay FROM ok_windows(a = {first:UInt64}, b = {last:UInt64}, d = {d:UInt16})))
SETTINGS join_use_nulls = 0
