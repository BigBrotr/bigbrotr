-- The files of a table: its rows in the order of its key, cut each time the bytes before compression pass one more
-- multiple of `file_bytes`. The cuts follow from the rows alone, so the same rows give the same files.
SELECT {{first}} AS first, {{last}} AS last,
       count() AS rows, sum(weight) AS bytes, min(created_at) AS created_from, max(created_at) AS created_to,
       arraySort(groupUniqArray(src)) AS srcs
FROM (
  SELECT {{key}}, created_at, src, weight,
         sum(weight) OVER (ORDER BY {{key}} ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS run
  FROM (
{{rows}}
  )
  WHERE {{only}}
)
GROUP BY intDiv(run - weight, {file_bytes:UInt64}) AS file
ORDER BY file
