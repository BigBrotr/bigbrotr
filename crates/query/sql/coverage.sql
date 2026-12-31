-- The stretches of created_at of the canonical relays {RELAYS} (Array(UInt32)), by method, kinds and outcome of their
-- readings of history, `{METHOD}`: those that readings got through, whatever the outcome of the rest of each, have the
-- word complete; those that a reading asked for and did not get to have its outcome. Stretches that overlap or touch are
-- one, so they are few however many the readings are: sorted, the start of one comes after the end that has its place,
-- and its own end follows in `ends`. refused: the readings that the relay refused.
WITH addresses AS (
  SELECT id, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) AS canonical
  FROM bigbrotr.relays GROUP BY id HAVING canonical IN {RELAYS})
SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canonical, toString(method) AS method, kinds,
       outcome,
       arrayFilter((x, before, i) -> i = 1 OR x > before, arraySort(groupArray(a)) AS s,
                   arraySlice(arrayPushFront(e, 0), 1, length(e)), arrayEnumerate(s)) AS starts,
       arrayFilter((x, next, i) -> i = length(e) OR next > x, arraySort(groupArray(b)) AS e,
                   arraySlice(arrayPushBack(s, 0), 2), arrayEnumerate(e)) AS ends,
       groupUniqArrayArray(seconds) AS unread, countIf(outcome = 'refused') AS refused
FROM (
  SELECT relay, method, kinds, 'complete' AS outcome, t_from AS a, t_to AS b, unread AS seconds
  FROM bigbrotr.read_pieces
  WHERE relay IN (SELECT id FROM addresses) AND {METHOD}
  UNION ALL
  SELECT relay, method, kinds, toString(outcome) AS outcome, t_from AS a, reached AS b, [] AS seconds
  FROM bigbrotr.readings FINAL
  WHERE relay IN (SELECT id FROM addresses) AND {METHOD} AND t_from < reached)
GROUP BY canonical, method, kinds, outcome
