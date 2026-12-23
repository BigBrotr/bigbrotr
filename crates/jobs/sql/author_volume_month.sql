-- How many authors have events of each group in the month {m}, and how the events are spread over them
-- (docs/spec/statistics.md#author-volume-month, step 2), from author_month_work. A group is a kind, a NIP, a family or
-- all of them; an author counts once in each. The authors come one at a time in the order of the working table, and a
-- group holds only its counts and its 1,000 largest values. The working table has a part per range of step 1, and the
-- engine holds a block of each: with its own bounds, 50 MB, 40 parts are over the memory of a job.
INSERT INTO author_volume_month_next
WITH
registry AS (SELECT groupArray(kind) AS kinds, groupArray(toString(nip)) AS nips,
                    groupArray(toString(family)) AS families FROM kinds),
authors AS (
  SELECT groupArray((kind, n)) AS by_kind, sum(n) AS total,
         sumMap([transform(kind, (SELECT kinds FROM registry), (SELECT nips FROM registry), '')], [n]) AS by_nip,
         sumMap([transform(kind, (SELECT kinds FROM registry), (SELECT families FROM registry), 'other')], [n])
           AS by_family
  FROM author_month_work
  GROUP BY pubkey),
counted AS (          -- one row per author and group, with no second grouping of the authors
  SELECT x.1 AS scope, x.2 AS kind, x.3 AS label, x.4 AS n, total, toUInt8(floor(log2(n)) + 1) AS b
  FROM (
    SELECT total, arrayJoin(arrayConcat(
      arrayMap(k -> ('kind', k.1, '', k.2), by_kind),
      arrayMap((nip, v) -> ('nip', toUInt16(0), nip, v), by_nip.1, by_nip.2),
      arrayMap((family, v) -> ('family', toUInt16(0), family, v), by_family.1, by_family.2),
      [('all', toUInt16(0), '', total)])) AS x
    FROM authors))
SELECT toDateOrZero(toString({m:UInt32} * 100 + 1)), scope, kind, label, b, count(), sum(n), countIf(n = total),
       if(b = 0, arrayMap(x -> toUInt64(-x), groupArraySorted(1000)(-toInt64(n))), []), {d:UInt16}
FROM counted
GROUP BY GROUPING SETS ((scope, kind, label), (scope, kind, label, b))
SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 1000000, max_block_size = 8192
