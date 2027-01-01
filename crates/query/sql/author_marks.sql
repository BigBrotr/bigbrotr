-- How many events of the author {P}, up to the insert day {T}, carry each mark now (docs/spec/api.md#res-author), by the
-- rules of docs/spec/data.md#current-state. The events that a one-time key signs are out for a key with other kinds
-- ({W} = 0), as in its counts.
-- {HERE}: the condition of the partitions that have an event of the author; {REQUESTS}: of the one with every request.
-- Every read is by a key of the author. Its own kind 5 events give the targets and the times that `deletion` has of them
-- (crates/jobs/sql/deletion.sql): the key of that table begins with the target, so a read of it for an author with some
-- thousand requests is a read of the whole table.
WITH
  kinds AS (SELECT kind FROM bigbrotr.author_kind WHERE pubkey = {P} AND (kind NOT IN bigbrotr.one_time_kinds OR {W})),
  ev AS (
    SELECT e.created_at AS created_at, e.id AS id, any(e.kind) AS kind,
           any(if(e.kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', e.tags)[2], '')) AS d,
           any(arrayFirst(t -> t[1] = 'expiration', e.tags)[2]) AS expiration
    FROM bigbrotr.events AS e
    WHERE e.kind IN (SELECT kind FROM kinds) AND e.pubkey = {P} AND e.insert_day <= {T}{HERE}
    GROUP BY created_at, id),
  -- an empty coordinate names nothing: '' is the address of every event that has none
  requests AS (
    SELECT t[1] AS what, if(what = 'e', unhex(t[2]), t[2]) AS target, max(created_at) AS at
    FROM (SELECT created_at, arrayJoin(tags) AS t FROM bigbrotr.events
          WHERE kind IN (SELECT kind FROM kinds WHERE kind = 5) AND pubkey = {P} AND insert_day <= {T} AND {REQUESTS})
    WHERE length(t) >= 2 AND (t[1] = 'a' AND t[2] != '' OR t[1] = 'e' AND match(t[2], '^[0-9a-f]{64}$'))
    GROUP BY what, target),
  assumeNotNull((SELECT max(del_ca) FROM bigbrotr.deletion
                 WHERE tk = 'v' AND target = {P} AND author = {P} AND scope = '')) AS vanished,
  winners AS (
    SELECT kind, d, max(w) AS winner FROM bigbrotr.current
    WHERE pubkey = {P} AND kind IN (SELECT kind FROM kinds) GROUP BY kind, d)
SELECT
  -- no request deletes another one; a request by coordinate holds for the versions up to its own time
  countIf(e.kind != 5 AND substring(e.id, 1, 32) IN (SELECT target FROM requests WHERE what = 'e')
          OR r.at > 0 AND r.at >= e.created_at) AS deletion_requested,
  countIf(vanished > 0 AND vanished >= e.created_at) AS vanish_requested,
  -- as bb.events: a number of more than 19 digits is never in the past, and 0 is no expiration
  countIf(match(e.expiration, '^0*[1-9][0-9]{0,18}$')
          AND toUInt64OrZero(e.expiration) <= {NOW}) AS expired,
  countIf(is_version AND w.winner > (e.created_at, bitNot(e.id))) AS replaced
FROM (
  SELECT *, kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999 AS is_version,
         if(is_version, concat(toString(kind), ':', lower(hex({P})), ':', d), '') AS address
  FROM ev) AS e
LEFT JOIN (SELECT target, at FROM requests WHERE what = 'a') AS r ON r.target = e.address
LEFT JOIN winners AS w ON w.kind = e.kind AND w.d = e.d
