-- What the record holds of the event ids that an author asked to delete (docs/spec/statistics.md#deletion-log), for the
-- targets {p} to {q}: each request that was never looked up, or every one ({every}); after a removal ({again}) also those
-- whose event was found. {at}: the number of this look, whose answer replaces the older ones. The events are those of the
-- insert days up to {d}. An event of the kinds {restricted} counts as one that is not stored.
INSERT INTO deletion_slice (tk, target, author, scope, del_ca, hit)
WITH
  -- a part of the table that is not merged yet can have the row of an older look: looked up again, it gives the same answer
  asked AS (
    SELECT target, author, max(del_ca) AS until, toFixedString(substring(target, 1, 8), 8) AS id8 FROM deletion
    WHERE tk = 'e' AND target BETWEEN unhex({p:String}) AND unhex({q:String})
      AND (hit.at = 0 OR {every:Bool} OR {again:Bool} AND hit.found > 0)
    GROUP BY target, author),
  named AS (
    SELECT a.target AS target, a.author AS author, i.kind AS kind, i.created_at AS created_at,
           i.pk4 = toFixedString(substring(a.author, 1, 4), 4) AS is_own
    FROM asked AS a
    INNER JOIN (SELECT DISTINCT id8, kind, created_at, pk4 FROM id_index
                WHERE id8 IN (SELECT id8 FROM asked) AND restricted = 0) AS i ON i.id8 = a.id8)
SELECT 'e', target, author, '', max(until) AS last_ask,
       ({at:UInt64},
        multiIf(countIf(day <= {d:UInt16}) > 0, 2, countIf(day != 65535) > 0, 0, countIf(is_named) > 0, 1, 0), max(k))
FROM (
  SELECT target, author, until, false AS is_named, toUInt16(65535) AS day, toInt32(-1) AS k FROM asked
  UNION ALL
  SELECT target, author, 0, true, 65535, -1 FROM named
  UNION ALL
  SELECT substring(id, 1, 32), pubkey, 0, false, ins, kind FROM events
  WHERE (kind, pubkey, created_at, id) IN (
    SELECT kind, author, created_at, toFixedString(target, 32) FROM named WHERE is_own)
  UNION ALL
  -- a prune leaves current as it is, and the mark of a winner stands: deletion_marked.sql looks which version won
  SELECT substring(bitNot(w.2), 1, 32), pubkey, 0, false, 65535, kind FROM current
  WHERE {removed:Bool} AND NOT has({restricted:Array(UInt16)}, kind)
    AND (substring(bitNot(w.2), 1, 32), pubkey) IN (SELECT target, author FROM asked))
GROUP BY target, author
-- no spill: it takes three times the memory of this aggregation, and a part that does not fit is cut
SETTINGS max_bytes_before_external_group_by = 0, max_bytes_ratio_before_external_group_by = 0
