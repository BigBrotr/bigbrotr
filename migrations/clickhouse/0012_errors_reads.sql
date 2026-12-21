-- online
-- The error counts that the governor of collect reads at its tick: an insert that ClickHouse refuses for free disk
-- (code 243, NOT_ENOUGH_SPACE) leaves RejectedInserts as it was, and only system.errors counts it by its code
-- (docs/spec/flow.md#governor, #1936). The columns name, value and remote only: last_error_message,
-- last_error_format_string, last_error_trace and query_id can hold the text or the id of a query of another user, so
-- they stay refused (ACCESS_DENIED), and no other user gets the grant (docs/spec/security.md, "A reader cannot hold a
-- query id of the writer"). Safe to run again.

GRANT SELECT(name, value, remote) ON system.errors TO collect;
