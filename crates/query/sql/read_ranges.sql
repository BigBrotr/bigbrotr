-- The stretches of created_at that readings of the past of the relay {RELAY} got through, by the kinds that they asked.
-- Stretches that overlap or touch are one, so they are few however many the readings are: sorted, the start of one comes
-- after the end that has its place, and its own end follows in `ends`.
SELECT kinds,
       arrayFilter((x, before, i) -> i = 1 OR x > before, arraySort(groupArray(created_from)) AS s,
                   arraySlice(arrayPushFront(e, 0), 1, length(e)), arrayEnumerate(s)) AS starts,
       arrayFilter((x, next, i) -> i = length(e) OR next > x, arraySort(groupArray(created_to)) AS e,
                   arraySlice(arrayPushBack(s, 0), 2), arrayEnumerate(e)) AS ends,
       groupUniqArrayArray(incomplete_created_at) AS incomplete
FROM bigbrotr.read_pieces
WHERE relay_url_id IN (SELECT id FROM bigbrotr.relay_urls
                       WHERE dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(id), id) = {RELAY})
GROUP BY kinds
