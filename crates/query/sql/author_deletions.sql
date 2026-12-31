-- Where the events that the author {P} asked to delete are found since. {REQUESTS}: the ids of the
-- requests in lower-case hex, in their order; {TIMES}: their created_at. The place of a tag is {N} for each request before its
-- own, and the first {N} `e` and `a` tags of a request count. The tags are read here and never sent: a stranger can write one
-- that is longer than the text of a statement may be. One row for each tag that names a stored event of the author. Of a
-- relay the event is found when it is there now and somebody looked after the request: the copy was noticed then, or a
-- reading that began then covers its second and its kind. One that left known copies without an answer is no look.
WITH
  targets AS (
    SELECT (indexOf({REQUESTS}, lower(hex(id))) - 1) * {N} + t.1 - 1 AS n, t.2 AS name, t.3 AS value, created_at AS asked
    FROM (
      SELECT created_at, id,
             arraySlice(arrayFilter(t -> t[1] IN ('e', 'a') AND length(t) >= 2, argMax(tags, ver)), 1, {N}) AS named
      FROM bigbrotr.events
      WHERE kind = 5 AND pubkey = {P} AND created_at IN ({TIMES}) AND has({REQUESTS}, lower(hex(id)))
      GROUP BY created_at, id)
    ARRAY JOIN arrayMap((t, i) -> (i, t[1], t[2]), named, arrayEnumerate(named)) AS t),
  ids AS (SELECT n, asked, unhex(value) AS id FROM targets WHERE name = 'e' AND match(value, '^[0-9a-f]{64}$')),
  -- kind:pubkey:d, where d can hold a colon
  addresses AS (
    SELECT n, asked, toUInt16OrZero(splitByChar(':', value)[1]) AS kind, substring(value, position(value, ':') + 66) AS d
    FROM targets
    WHERE name = 'a' AND startsWith(substring(value, position(value, ':')), concat(':', lower(hex({P})), ':'))),
  -- no request has an effect on another one (NIP-09)
  wanted AS (
    SELECT i.n AS n, i.asked AS asked, e.created_at AS created_at, e.id AS id, e.kind AS kind
    FROM ids AS i INNER JOIN (
      SELECT DISTINCT created_at, id, kind FROM bigbrotr.events
      WHERE pubkey = {P} AND id IN (SELECT id FROM ids)
        AND (kind, created_at) IN (SELECT kind, created_at FROM bigbrotr.id_index
                                   WHERE id8 IN (SELECT toFixedString(substring(id, 1, 8), 8) FROM ids))) AS e
      ON e.id = i.id
    UNION ALL
    SELECT n, asked, version.1 AS created_at, bitNot(version.2) AS id, kind
    FROM (
      SELECT a.n AS n, a.asked AS asked, a.kind AS kind, max((e.created_at, bitNot(e.id))) AS version
      FROM addresses AS a INNER JOIN (
        SELECT created_at, id, kind,
               if(kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', tags)[2], '') AS d
        FROM bigbrotr.events
        WHERE pubkey = {P} AND kind IN (SELECT kind FROM addresses)
          AND (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999)
          AND created_at <= assumeNotNull((SELECT max(asked) FROM addresses))) AS e
        ON e.kind = a.kind AND e.d = a.d
      WHERE e.created_at <= a.asked
      GROUP BY n, asked, kind)),
  copies AS (
    SELECT created_at, id, relay_url_id, last.1 % 2 = 0 AS is_there, last.2 AS noticed, needs_login
    FROM (
      SELECT created_at, id, relay_url_id, max((change_number, toUnixTimestamp64Milli(noticed_at))) AS last,
             min(with_login) AS needs_login
      FROM bigbrotr.copy_changes
      WHERE (created_at, id) IN (SELECT created_at, id FROM wanted)
        AND relay_url_id IN (SELECT id FROM bigbrotr.relay_urls WHERE network != 'import')
      GROUP BY created_at, id, relay_url_id)),
  looks AS (
    SELECT relay_url_id, with_login, kinds, read_back_to, created_to, incomplete_created_at,
           toUnixTimestamp64Milli(started_at) AS began
    FROM bigbrotr.readings FINAL
    WHERE looks_at = 'past' AND relay_url_id IN (SELECT relay_url_id FROM copies) AND copies_unanswered = 0
      AND started_at >= fromUnixTimestamp64Milli(assumeNotNull((SELECT toInt64(min(asked)) * 1000 FROM wanted)))
      AND read_back_to <= assumeNotNull((SELECT max(created_at) FROM wanted))
      AND created_to > assumeNotNull((SELECT min(created_at) FROM wanted))),
  -- the last look at each copy that is there
  looked AS (
    SELECT n.n AS n, c.relay_url_id AS url, max(l.began) AS at
    FROM wanted AS n
    INNER JOIN copies AS c ON c.created_at = n.created_at AND c.id = n.id
    INNER JOIN looks AS l ON l.relay_url_id = c.relay_url_id
    WHERE c.is_there AND l.read_back_to <= n.created_at AND n.created_at < l.created_to
      AND (l.with_login OR NOT c.needs_login) AND NOT has(l.incomplete_created_at, n.created_at)
      AND arrayExists(k -> n.kind BETWEEN k.1 AND k.2, l.kinds)
    GROUP BY n, url),
  -- one row for each relay, whatever its URLs
  relays AS (
    SELECT n.n AS n, dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(c.relay_url_id), c.relay_url_id) AS relay,
           max(c.is_there) AS is_there,
           max(c.is_there AND greatest(c.noticed, k.at) >= toInt64(n.asked) * 1000) AS is_seen
    FROM wanted AS n
    INNER JOIN copies AS c ON c.created_at = n.created_at AND c.id = n.id
    LEFT JOIN looked AS k ON k.n = n.n AND k.url = c.relay_url_id
    GROUP BY n, relay)
SELECT toUInt32(e.n) AS at, lower(hex(any(e.id))) AS event, any(e.kind) AS kind,
       countIf(r.relay > 0 AND r.is_seen) AS found,
       countIf(r.relay > 0 AND NOT r.is_there) AS no_longer_found,
       countIf(r.relay > 0 AND r.is_there AND NOT r.is_seen) AS not_checked
FROM wanted AS e
LEFT JOIN relays AS r ON r.n = e.n
WHERE e.kind NOT IN (5, 62)
GROUP BY at ORDER BY at
