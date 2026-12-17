-- online
-- A query of reader that reaches a limit fails with an error, never with a short answer that looks complete
-- (docs/spec/api.md#overflow). readonly = 2 lets reader set every limit that has no constraint (max_result_rows,
-- max_rows_to_read, ...), so each of the 11 overflow modes of ClickHouse 26.8 is 'throw' with CONST: a SETTINGS
-- clause, a SET or an HTTP parameter with 'break' (or 'any') is refused, and 'throw' itself is accepted.
-- The pins are a profile of their own, never settings of bb_reader: 0006_reader.sql sets the whole of bb_reader at
-- each run, and every test database runs it on the shared engine (docs/spec/code.md#isolation), so a pin added to
-- bb_reader goes away for a moment at each run. No INHERIT inside bb_reader: a run of 0006 removes it too.
-- This is the one file that sets the profile list of an existing reader; 0006 names bb_reader only in the CREATE of
-- a missing one, and its password statement keeps the list. The profile is created empty, then set whole, so a run
-- on an engine that has it gives the same values. Each statement is safe to run again.

CREATE SETTINGS PROFILE IF NOT EXISTS bb_reader_modes;
ALTER SETTINGS PROFILE bb_reader_modes SETTINGS
    read_overflow_mode = 'throw' CONST,
    read_overflow_mode_leaf = 'throw' CONST,
    timeout_overflow_mode = 'throw' CONST,
    timeout_overflow_mode_leaf = 'throw' CONST,
    result_overflow_mode = 'throw' CONST,
    sort_overflow_mode = 'throw' CONST,
    group_by_overflow_mode = 'throw' CONST,
    distinct_overflow_mode = 'throw' CONST,
    set_overflow_mode = 'throw' CONST,
    join_overflow_mode = 'throw' CONST,
    transfer_overflow_mode = 'throw' CONST;
ALTER USER reader SETTINGS PROFILE 'bb_reader', PROFILE 'bb_reader_modes';
