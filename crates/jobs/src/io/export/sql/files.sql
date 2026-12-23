-- One step of the files of a table: its next rows in the order of the key, cut each time the bytes before compression
-- pass one more multiple of `file_bytes`; `before` is the bytes of the files so far. The cuts follow from the rows
-- alone, so the same rows give the same files. A step bounds the rows that the window holds in memory.
SELECT {{first}} AS first, {{last}} AS last,
       count() AS rows, sum(weight) AS bytes, min(created_at) AS created_from, max(created_at) AS created_to,
       arraySort(groupUniqArray(src)) AS srcs
FROM (
  SELECT {{key}}, created_at, src, weight,
         {before:UInt64} + sum(weight) OVER (ORDER BY {{key}} ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS run
  FROM (
    SELECT {{key}}, created_at, src, weight
    FROM (
{{rows}}
    )
    WHERE {{only}} AND {{after}}
    ORDER BY {{key}} {{once}}
    LIMIT {step:UInt64}
  )
)
GROUP BY intDiv(run - weight, {file_bytes:UInt64}) AS file
ORDER BY file
-- The block is small for the reason of `file.sql`: 65,409 contact lists, the default, take gigabytes.
SETTINGS max_block_size = 256
