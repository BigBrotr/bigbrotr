-- The rows of one file, in the order of the key; the same rows give the same bytes, whatever the parts of the table are.
-- A row group ends at a number of rows: at a number of bytes the engine counts the memory that it allocated, which
-- differs between two reads of the same rows. And a row group ends at the end of a block, and the blocks of a read
-- follow the parts: so one stream sorts the whole file in memory, which gives blocks of `max_block_size` rows. A sort
-- that spills to disk gives other blocks: the bytes of a file (`files.sql`) keep it in memory.
SELECT {{columns}}
FROM (
{{rows}}
)
WHERE {{only}} AND {{range}}
ORDER BY {{key}}
SETTINGS max_threads = 1, max_block_size = 1024, optimize_read_in_order = 0, max_bytes_before_external_sort = 0,
         max_bytes_ratio_before_external_sort = 0, output_format_parquet_row_group_size = {{group}},
         output_format_parquet_row_group_size_bytes = 1099511627776,
         output_format_json_escape_forward_slashes = 0
