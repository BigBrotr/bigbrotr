-- The rows of one file, in the order of the key, as one row group. With its default limits the engine ends a row group
-- at the end of a block, and blocks follow the parts of the table, which merges change; inside one row group it joins
-- the blocks before it encodes. So both limits are above every file, and the same rows give the same bytes.
-- `max_block_size` changes no byte: FINAL merges a block of rows whatever their bytes, and with the default of 65,409
-- rows a file of contact lists is in memory five times.
SELECT {{columns}}
FROM (
{{rows}}
)
WHERE {{only}} AND {{range}}
ORDER BY {{key}} {{once}}
SETTINGS output_format_parquet_row_group_size = 1000000000,
         output_format_parquet_row_group_size_bytes = 1099511627776,
         output_format_json_escape_forward_slashes = 0,
         max_block_size = 256
