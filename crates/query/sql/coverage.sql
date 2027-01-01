-- The stretches of created_at of the relays {RELAYS} (Array(UInt32)), by kinds and outcome of their readings of the
-- past: those that readings got through, whatever the outcome of the rest of each, have the
-- word complete; those that a reading asked for and did not get to have its outcome. Stretches that overlap or touch are
-- one, so they are few however many the readings are: sorted, the start of one comes after the end that has its place,
-- and its own end follows in `ends`. refused: the readings that the relay refused.
WITH urls AS (
  SELECT id FROM bigbrotr.relay_urls
  WHERE dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(id), id) IN {RELAYS})
SELECT dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(relay_url_id), relay_url_id) AS relay_id, kinds, outcome,
       arrayFilter((x, before, i) -> i = 1 OR x > before, arraySort(groupArray(a)) AS s,
                   arraySlice(arrayPushFront(e, 0), 1, length(e)), arrayEnumerate(s)) AS starts,
       arrayFilter((x, next, i) -> i = length(e) OR next > x, arraySort(groupArray(b)) AS e,
                   arraySlice(arrayPushBack(s, 0), 2), arrayEnumerate(e)) AS ends,
       groupUniqArrayArray(seconds) AS incomplete_created_at, countIf(outcome = 'refused') AS refused
FROM (
  SELECT relay_url_id, kinds, 'complete' AS outcome, created_from AS a, created_to AS b, incomplete_created_at AS seconds
  FROM bigbrotr.read_pieces
  WHERE relay_url_id IN (SELECT id FROM urls)
  UNION ALL
  SELECT relay_url_id, kinds, toString(outcome) AS outcome, created_from AS a, read_back_to AS b, [] AS seconds
  FROM bigbrotr.readings FINAL
  WHERE relay_url_id IN (SELECT id FROM urls) AND looks_at = 'past' AND created_from < read_back_to)
GROUP BY relay_id, kinds, outcome
