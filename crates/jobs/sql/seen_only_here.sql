-- The events of the month {m} seen on one canonical relay only, per relay and per whether the author declared it as a
-- write relay at created_at (docs/spec/statistics.md#seen-only-here). A relay serves an event of a restricted kind only
-- to a party, so these are left out, and an event with no body has no author to ask. An author with no list at that
-- time, or one that is stored with no tags, declared nothing that is known.
INSERT INTO seen_only_here_next
SELECT copies.relay[1] AS r, {m:UInt32},
       multiIf(list_known = 0, 'unknown', has(write_relays, r), 'yes', 'no') AS declared, count(), {d:UInt16}
FROM month_events
WHERE length(copies.relay) = 1 AND NOT restricted AND pubkey != toFixedString('', 32)
GROUP BY r, declared
