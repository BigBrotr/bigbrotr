-- The last request of each author {p} to {q} of the month to vanish from a relay, the relay 0 for every one
-- (docs/spec/statistics.md#month-events).
INSERT INTO month_vanished_slice
SELECT author, relay, max(del_ca)
FROM vanish_relays
WHERE target IN (SELECT substring(pubkey, 1, 32) FROM month_bodies WHERE pubkey BETWEEN unhex({p:String}) AND unhex({q:String}))
GROUP BY author, relay
