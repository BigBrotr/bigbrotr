-- The rows of a table that is a sum over events, by the loaded relay map (docs/spec/statistics.md#moved): those that it
-- has, less those of <table>_was and with those of <table>_now, and none that comes to nothing. The job writes the table
-- and its columns here, by the schema: one text for nine tables. The three have one key, so the engine reads them side by
-- side in its order, and its memory does not follow the table (measured, 26.8.73, 24 M rows: 163 MiB, 3.4 s).
INSERT INTO {{table}}_next ({{keys}}, {{numbers}})
SELECT {{keys}}, {{casts}}
FROM (
  SELECT {{keys}}, {{sums}}
  FROM merge(currentDatabase(), '^{{table}}(_was|_now)?$') FINAL
  GROUP BY {{keys}}
  HAVING {{any}})
SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 8000000, max_threads = 2
