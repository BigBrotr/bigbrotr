-- As absence_by_kind, per author too, for the cells with 20 expected events or more on 5 days or more. It reads the month
-- whole: the days of two slices do not add.
INSERT INTO selective_absence_author_next
SELECT {m:UInt32}, relay, author, kind, count() AS expected,
       uniqExact(toDate(toDateTime(least(created_at, 4294967295)))) AS days,
       countIf(class = 'refused_or_never'), countIf(class = 'removed'), countIf(audited), {d:UInt16}
FROM expected_pairs
GROUP BY relay, author, kind
HAVING expected >= 20 AND days >= 5
