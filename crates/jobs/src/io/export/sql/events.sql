-- The rows of `events` that a filter selects up to a cut, with the marks at that cut (docs/spec/data.md#current-state,
-- docs/spec/data.md#export). `own` is the rows of one file. The marks read the requests of kind 5 and 62 of the whole
-- record that entered up to the cut, and keep those that name a row of `own`, so their memory follows from the file.
-- `seen` is the ids of the relay of the filter, once for a sighting that entered in the window and once for one before.
WITH
  toUInt64(toUInt32({as_of:UInt16}) + 1) * 86400 - 1 AS last_second,
  seen AS (
    SELECT id, ins >= {first_ins:UInt16} AS late FROM sightings
    WHERE relay IN (SELECT id FROM relays
                    WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32})
      AND created_at BETWEEN {from:UInt64} AND {to:UInt64} AND ins <= {as_of:UInt16}),
  own AS (
    SELECT e.kind AS k1, e.pubkey AS k2, e.created_at AS k3, e.id AS k4, e.*
    FROM events AS e FINAL
    -- before FINAL merges their tags; right for columns of the sorting key alone
    PREWHERE (empty({kinds:Array(UInt16)}) OR e.kind IN {kinds:Array(UInt16)})
      AND e.created_at BETWEEN {from:UInt64} AND {to:UInt64}
    WHERE {{entered}}
      AND {{range}}),
  versions AS (
    SELECT pubkey, id, created_at,
           concat(toString(kind), ':', lower(hex(pubkey)), ':',
                  if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')) AS coordinate
    FROM own
    WHERE kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999),
  named AS (
    SELECT pubkey, created_at AS asked, t[1] AS tag, t[2] AS target
    FROM events ARRAY JOIN tags AS t
    WHERE kind = 5 AND ins <= {as_of:UInt16}
      AND pubkey BETWEEN unhex({author_from:String}) AND unhex({author_to:String}))
SELECT
  k1, k2, k3, k4,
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
  e.content_len AS received_bytes,
  toDate(e.ins) AS insert_day,
  CAST(e.kind != 5 AND (e.pubkey, e.id) IN (
    SELECT pubkey, toFixedString(unhex(if(match(target, '^[0-9a-fA-F]{64}$'), target, repeat('0', 64))), 32) AS id
    FROM named
    WHERE tag = 'e' AND (pubkey, id) IN (SELECT pubkey, id FROM own)
    UNION ALL
    SELECT v.pubkey, v.id
    FROM versions AS v
    INNER JOIN (SELECT pubkey, target, max(asked) AS asked
                FROM named
                WHERE tag = 'a' AND (pubkey, target) IN (SELECT pubkey, coordinate FROM versions)
                GROUP BY pubkey, target) AS r
            ON r.pubkey = v.pubkey AND r.target = v.coordinate
    WHERE v.created_at <= r.asked) AS Bool) AS deletion_requested,
  -- 0 is no expiration; a value above 2^64 - 1 is saturated: more than 19 digits are never at or before a cut
  CAST(match(arrayFirst(t -> t[1] = 'expiration', e.tags)[2], '^0*[1-9][0-9]{0,18}$')
    AND toUInt64OrZero(arrayFirst(t -> t[1] = 'expiration', e.tags)[2]) <= last_second AS Bool) AS expired,
  CAST((e.pubkey, e.id) IN (
    SELECT v.pubkey, v.id
    FROM own AS v
    INNER JOIN (SELECT pubkey, max(created_at) AS asked FROM events
                WHERE kind = 62 AND ins <= {as_of:UInt16}
                  AND pubkey BETWEEN unhex({author_from:String}) AND unhex({author_to:String})
                  AND pubkey IN (SELECT pubkey FROM own)
                  AND arrayExists(t -> t[1] = 'relay' AND t[2] = 'ALL_RELAYS', tags)
                GROUP BY pubkey) AS r
            ON r.pubkey = v.pubkey
    WHERE v.created_at <= r.asked) AS Bool) AS vanish_requested
FROM own AS e
