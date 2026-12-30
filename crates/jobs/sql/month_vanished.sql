-- The last request of each author {p} to {q} of the month to vanish from a relay, the relay 0 for every one
-- (docs/spec/statistics.md#month-events). A scope that names any address of a relay names the relay.
INSERT INTO month_vanished_slice
SELECT author, relay, max(del_ca)
FROM (
  SELECT s.author AS author, s.del_ca AS del_ca,
         if(s.every, 0, dictGetOrDefault('canon', 'canonical', toUInt64(r.id), r.id)) AS relay, s.every OR r.id != 0 AS is_known
  -- a scope can be as long as an event, so nothing holds it: not a relay that it names, and not a group
  FROM (SELECT author, del_ca, scope = '' AS every, arrayJoin(splitByChar(' ', scope)) AS url FROM deletion
        WHERE tk = 'v' AND scope != 'none' AND target IN (
          SELECT substring(pubkey, 1, 32) FROM month_bodies WHERE pubkey BETWEEN unhex({p:String}) AND unhex({q:String}))
        SETTINGS optimize_move_to_prewhere = 0) AS s
  LEFT JOIN (SELECT DISTINCT id, url FROM relays) AS r ON r.url = s.url)
WHERE is_known
GROUP BY author, relay
SETTINGS join_use_nulls = 0
