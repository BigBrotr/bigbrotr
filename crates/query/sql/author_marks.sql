-- How many events of the author {P}, up to the insert day {T}, carry each mark now (docs/spec/api.md#res-author), by the
-- rules of docs/spec/data.md#current-state. The gift wraps of a key with other kinds are out ({W} = 0), as in its counts.
-- Every read is by a key of the author: its events, its versions in `current`, and in `deletion` the targets that its
-- own kind 5 events name, since the key of that table begins with the target.
WITH
  kinds AS (SELECT kind FROM bigbrotr.author_kind WHERE pubkey = {P} AND (kind != 1059 OR {W})),
  ev AS (
    SELECT e.created_at AS created_at, e.id AS id, any(e.kind) AS kind,
           any(if(e.kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', e.tags)[2], '')) AS d,
           any(arrayFirst(t -> t[1] = 'expiration', e.tags)[2]) AS expiration
    FROM bigbrotr.events AS e
    WHERE e.kind IN (SELECT kind FROM kinds) AND e.pubkey = {P} AND e.ins <= {T}
    GROUP BY created_at, id),
  requests AS (
    SELECT toString(tk) AS what, target, max(del_ca) AS at FROM bigbrotr.deletion
    WHERE author = {P} AND scope = '' AND (tk, target) IN (
      SELECT CAST(t[1], 'Enum8(\'e\' = 1, \'a\' = 2, \'v\' = 3)'), if(t[1] = 'e', unhex(t[2]), t[2])
      FROM (SELECT arrayJoin(tags) AS t FROM bigbrotr.events WHERE kind = 5 AND pubkey = {P})
      WHERE t[1] = 'a' OR t[1] = 'e' AND match(t[2], '^[0-9a-f]{64}$'))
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
  -- as bb.event: a number of more than 19 digits is never in the past, and 0 is no expiration
  countIf(match(e.expiration, '^0*[1-9][0-9]{0,18}$')
          AND toUInt64OrZero(e.expiration) <= toUnixTimestamp(now())) AS expired,
  countIf(is_version AND w.winner > (e.created_at, bitNot(e.id))) AS replaced
FROM (
  SELECT *, kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999 AS is_version,
         if(is_version, concat(toString(kind), ':', lower(hex({P})), ':', d), '') AS address
  FROM ev) AS e
LEFT JOIN (SELECT target, at FROM requests WHERE what = 'a') AS r ON r.target = e.address
LEFT JOIN winners AS w ON w.kind = e.kind AND w.d = e.d
