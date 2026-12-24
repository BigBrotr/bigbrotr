-- The sessions of a folder by their end, and the first and the last second that an ok one covers: of `created_at`, or
-- for a live session of the arrival.
WITH if(method = 'live',
        (toUInt64(toUnixTimestamp(started)), toUInt64(intDiv(toUnixTimestamp64Milli(ended) + 999, 1000))),
        (t_from, t_to)) AS covered,
     status = 'ok' AS ok,
     ok AND covered.1 < covered.2 AS covers
SELECT countIf(ok), countIf(NOT ok), minOrNullIf(covered.1, covers), maxOrNullIf(toUInt64(covered.2 - 1), covers)
FROM (
{{rows}}
)
