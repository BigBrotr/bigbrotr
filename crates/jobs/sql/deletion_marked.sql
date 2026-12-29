-- The current events of the authors {p} to {q} that a request marks, by the rules of bb.event
-- (docs/spec/data.md#current-state): by its id, by its coordinate, by a request to vanish everywhere. From the
-- requests: only the winners that one can mark are read. No event of the kinds {restricted} counts. An address can be
-- as long as an event, so a hash stands for it.
WITH
  ids AS (
    SELECT DISTINCT toUInt16(hit.kind) AS kind, author AS pubkey, target FROM deletion
    WHERE tk = 'e' AND author BETWEEN unhex({p:String}) AND unhex({q:String})
      AND (hit.kind IN (0, 3) OR hit.kind BETWEEN 10000 AND 19999 OR hit.kind BETWEEN 30000 AND 39999)),
  coordinates AS (
    SELECT toUInt16OrZero(splitByChar(':', target)[1]) AS kind, author AS pubkey,
           sipHash128(substring(target, length(splitByChar(':', target)[1]) + 67)) AS address, max(del_ca) AS until
    FROM deletion
    WHERE tk = 'a' AND author BETWEEN unhex({p:String}) AND unhex({q:String})
      AND startsWith(target, concat(toString(kind), ':', lower(hex(author)), ':'))
      AND NOT has({restricted:Array(UInt16)}, kind)
    GROUP BY kind, author, address),
  vanished AS (
    SELECT author AS pubkey, max(del_ca) AS until FROM deletion
    WHERE tk = 'v' AND scope = '' AND author BETWEEN unhex({p:String}) AND unhex({q:String})
    GROUP BY author)
SELECT
  assumeNotNull((
    SELECT countIf((kind, pubkey, substring(bitNot(won.2), 1, 32)) IN (SELECT kind, pubkey, target FROM ids))
    FROM (SELECT kind, pubkey, max(w) AS won FROM current
          WHERE (kind, pubkey) IN (SELECT kind, pubkey FROM ids) GROUP BY kind, pubkey, sipHash128(d)))),
  assumeNotNull((
    SELECT countIf(c.until >= v.won.1)
    FROM (SELECT kind, pubkey, sipHash128(d) AS address, max(w) AS won FROM current
          WHERE (kind, pubkey) IN (SELECT kind, pubkey FROM coordinates)
            AND (kind, pubkey, sipHash128(d)) IN (SELECT kind, pubkey, address FROM coordinates)
          GROUP BY kind, pubkey, address) AS v
    INNER JOIN coordinates AS c ON c.kind = v.kind AND c.pubkey = v.pubkey AND c.address = v.address)),
  assumeNotNull((
    SELECT countIf(a.until >= v.won.1)
    FROM (SELECT kind, pubkey, max(w) AS won FROM current
          WHERE pubkey IN (SELECT pubkey FROM vanished) AND NOT has({restricted:Array(UInt16)}, kind)
          GROUP BY kind, pubkey, sipHash128(d)) AS v
    INNER JOIN vanished AS a ON a.pubkey = v.pubkey))
-- a condition on an address after the read holds fewer of them at once
SETTINGS optimize_move_to_prewhere = 0
