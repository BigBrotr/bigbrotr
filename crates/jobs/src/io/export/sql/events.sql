-- The rows of `events` that a filter selects up to a cut, with the marks at that cut (docs/spec/data.md#current-state,
-- docs/spec/data.md#export). The marks read the requests of kind 5 and 62 that entered up to the cut, of the authors
-- and the kinds of one file: a file of one kind holds a short range of authors.
WITH
  toUInt64(toUInt32({as_of:UInt16}) + 1) * 86400 - 1 AS last_second,
  vanish AS (
    SELECT pubkey, max(created_at) AS asked FROM events
    WHERE kind = 62 AND ins <= {as_of:UInt16}
      AND arrayExists(t -> t[1] = 'relay' AND t[2] = 'ALL_RELAYS', tags)
    GROUP BY pubkey)
SELECT
  e.kind AS k1, e.pubkey AS k2, e.created_at AS k3, e.id AS k4,
  -- the bytes of the row in the file before compression, from its length, so the cut into files reads no content
  320 + if(e.level = 'full', e.content_len, 0) + arraySum(t -> 16 + arraySum(x -> 8 + length(x), t), e.tags) AS weight,
  toUInt16(0) AS src,
  lower(hex(e.id)) AS id,
  lower(hex(e.pubkey)) AS pubkey,
  e.kind AS kind,
  e.created_at AS created_at,
  e.tags AS tags,
  if(e.level = 'full', e.content, NULL) AS content,
  lower(hex(e.sig)) AS sig,
  toString(e.level) AS level,
  e.content_len AS content_bytes,
  toDate(e.ins) AS insert_day,
  CAST(e.kind != 5 AND (e.pubkey, e.id) IN (
    SELECT pubkey, toFixedString(unhex(if(match(t[2], '^[0-9a-fA-F]{64}$'), t[2], repeat('0', 64))), 32)
    FROM events ARRAY JOIN tags AS t
    WHERE kind = 5 AND ins <= {as_of:UInt16} AND t[1] = 'e'
      AND pubkey BETWEEN unhex({author_from:String}) AND unhex({author_to:String})
    UNION ALL
    SELECT v.pubkey, v.id
    FROM (SELECT pubkey, id, created_at,
                 concat(toString(kind), ':', lower(hex(pubkey)), ':',
                        if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')) AS coordinate
          FROM events
          WHERE (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999)
            AND kind BETWEEN {kind_from:UInt16} AND {kind_to:UInt16}
            AND pubkey BETWEEN unhex({author_from:String}) AND unhex({author_to:String})
            AND created_at BETWEEN {from:UInt64} AND {to:UInt64}) AS v
    INNER JOIN (SELECT pubkey, t[2] AS coordinate, max(created_at) AS asked
                FROM events ARRAY JOIN tags AS t
                WHERE kind = 5 AND ins <= {as_of:UInt16} AND t[1] = 'a'
                  AND pubkey BETWEEN unhex({author_from:String}) AND unhex({author_to:String})
                GROUP BY pubkey, coordinate) AS r
            ON r.pubkey = v.pubkey AND r.coordinate = v.coordinate
    WHERE v.created_at <= r.asked) AS Bool) AS deletion_requested,
  -- a value above 2^64 - 1 is saturated: more than 19 digits are never at or before a cut
  CAST(match(arrayFirst(t -> t[1] = 'expiration', e.tags)[2], '^0*[0-9]{1,19}$')
    AND toUInt64OrZero(arrayFirst(t -> t[1] = 'expiration', e.tags)[2]) <= last_second AS Bool) AS expired,
  CAST((e.pubkey, e.id) IN (
    SELECT v.pubkey, v.id
    FROM events AS v INNER JOIN vanish AS r ON r.pubkey = v.pubkey
    WHERE v.created_at <= r.asked
      AND v.kind BETWEEN {kind_from:UInt16} AND {kind_to:UInt16}
      AND v.pubkey IN (SELECT pubkey FROM vanish)
      AND v.pubkey BETWEEN unhex({author_from:String}) AND unhex({author_to:String})
      AND v.created_at BETWEEN {from:UInt64} AND {to:UInt64}) AS Bool) AS vanish_requested
FROM events AS e FINAL
WHERE (empty({kinds:Array(UInt16)}) OR e.kind IN {kinds:Array(UInt16)})
  AND e.created_at BETWEEN {from:UInt64} AND {to:UInt64}
  AND {{entered}}
