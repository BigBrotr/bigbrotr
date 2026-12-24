-- The events of the month {m} per number of holders and kind, counted in two ways
-- (docs/spec/statistics.md#replication-month). content_groups: the distinct content groups among the relays seen
-- holding the event; {relays} and {groups} are the relays that are not the lowest one of their group in overlap of {m},
-- each with that lowest one, and every other relay stands for itself. held_at_last_audit: these relays less those with
-- a removal of the event in force at the end of {d}; an event that every one of them removed counts at k = 0.
INSERT INTO replication_month_next
SELECT {m:UInt32}, kind, c.1 AS count_by, toUInt64(c.2) AS k, count(), {d:UInt16}
FROM month_events
ARRAY JOIN [('content_groups',
             arrayUniq(arrayMap(r -> transform(r, {relays:Array(UInt32)}, {groups:Array(UInt32)}, r), copies.relay))),
            ('held_at_last_audit', toUInt64(countEqual(copies.removed, '')))] AS c
GROUP BY kind, count_by, k
