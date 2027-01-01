-- The months in which two results say another number of one thing: how many copies there were, how many there are, and how
-- many pairs of relays had an event.
SELECT month
FROM (
  SELECT month, sumIf(relays * events, by = 'ever') AS ever, sumIf(relays * events, by = 'now') AS now,
         sumIf(intDiv(relays * (relays - 1), 2) * events, by = 'ever') AS pairs
  FROM copies_per_event WHERE number IN (SELECT number FROM counted_now) GROUP BY month
  UNION ALL
  SELECT month, sum(events), sum(held), NULL FROM relay_day WHERE number IN (SELECT number FROM counted_now) GROUP BY month
  UNION ALL
  SELECT month, sum(events), sum(held), NULL FROM relay_kind_month WHERE number IN (SELECT number FROM counted_now) GROUP BY month
  UNION ALL
  SELECT month, sum(events), NULL, intDiv(sum(others * events), 2) FROM relay_others_month
  WHERE number IN (SELECT number FROM counted_now) GROUP BY month
  UNION ALL
  SELECT month, NULL, NULL, sum(events) FROM events_in_common WHERE number IN (SELECT number FROM counted_now) GROUP BY month)
GROUP BY month
HAVING uniqExact(ever) > 1 OR uniqExact(now) > 1 OR uniqExact(pairs) > 1
    OR max(ever) > 0 AND count(ever) < 4 OR max(pairs) > 0 AND count(pairs) < 3 -- a result that says nothing of the month
ORDER BY month
