-- Of the pubkeys whose first event is of a month, how many signed one in each month from then on; and of these, whether they had
-- signed one in the month before it.
INSERT INTO pubkey_cohort (number, month, first, month_before, pubkeys)
WITH arraySort(m -> (m = 1, m), arrayDistinct(side.2.month)) AS months, m -> intDiv(m, 100) * 12 + m % 100 AS as_number
SELECT number, x.1 AS month, months[1] AS first, as_number(x.1) = as_number(x.2) + 1 AS month_before, sum(side.1) AS pubkeys
FROM pubkeys_changed ARRAY JOIN [(-1, was), (1, now)] AS side ARRAY JOIN arrayZip(months, arrayPopBack(arrayPushFront(months, 0))) AS x
WHERE number = {number:UInt32}
GROUP BY number, month, first, month_before
