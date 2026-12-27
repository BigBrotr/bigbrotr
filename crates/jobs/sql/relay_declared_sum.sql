-- The rows that relay_declared has, but none with {d0} = 0, and what relay_declared_part adds to them
-- (docs/spec/statistics.md#relay-declared).
INSERT INTO relay_declared_next
SELECT relay, sum(events) AS n, sum(declared), sum(authors_seen), sum(declared_authors)
FROM (
  SELECT relay, toInt64(events) AS events, toInt64(declared) AS declared, toInt64(authors_seen) AS authors_seen,
         toInt64(declared_authors) AS declared_authors
  FROM relay_declared WHERE {d0:UInt16} > 0
  UNION ALL
  SELECT relay, events, declared, authors_seen, declared_authors FROM relay_declared_part)
GROUP BY relay
HAVING n > 0
