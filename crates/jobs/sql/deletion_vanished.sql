-- When each relay gave a request to vanish that counts there, for the authors of the month
-- (docs/spec/statistics.md#deletion-compliance): of the requests of one author with one scope the last one, on the relays of
-- its scope, up to the insert day {d}. By author, not beside each event: an author can have many of both. {p} to {q}: the
-- hash of the author and the scope, so that one author with many scopes is cut too. A scope that names any address of a
-- relay names the relay, and one can be as long as an event: a hash stands for it.
INSERT INTO deletion_vanished_slice
WITH
  requests AS (
    SELECT author, scope, SHA256(concat(author, scope)) AS way, last FROM deletion
    WHERE tk = 'v' AND scope != 'none' AND way BETWEEN unhex({p:String}) AND unhex({q:String})
    -- a condition on a scope after the read holds fewer of them at once
    SETTINGS optimize_move_to_prewhere = 0),
  asked AS (
    SELECT author, way, scope = '' AS is_every, max(last) AS request FROM requests
    WHERE author IN (SELECT pubkey FROM month_bodies WHERE pubkey IN (SELECT author FROM requests))
    GROUP BY author, way, is_every),
  given AS (
    SELECT q.author AS author, q.way AS way, q.is_every AS is_every, s.created_at AS until_ca, s.r AS r, s.at AS at
    FROM (SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, min(first_seen) AS at
          FROM sightings
          WHERE kind = 62 AND (created_at, id) IN (SELECT request.1, request.2 FROM asked) AND src = 0 AND ins <= {d:UInt16}
          GROUP BY created_at, id, r) AS s
    INNER JOIN asked AS q ON q.request.1 = s.created_at AND q.request.2 = s.id)
SELECT author, r, until_ca, at FROM given
WHERE is_every OR (way, r) IN (
  -- of the relays that a scope names those that gave it, for many scopes can name every relay
  SELECT s.way, dictGetOrDefault('canon', 'canonical', toUInt64(r.id), r.id) AS relay
  FROM (SELECT way, arrayJoin(splitByChar(' ', scope)) AS url FROM requests WHERE scope != '') AS s
  INNER JOIN relays AS r ON r.url = s.url
  WHERE (s.way, relay) IN (SELECT way, r FROM given))
