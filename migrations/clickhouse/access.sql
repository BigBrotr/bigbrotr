-- Who reads and writes what in ClickHouse, and how much of the machine (docs/spec/data.md#access-file): the CPU workloads,
-- the settings profiles, and the SQL users with their grants.
-- They are in no table and in no data folder: `apply` writes this file into the configuration of ClickHouse, which
-- runs it at each start, before it answers anybody. So a start always ends with exactly these rights, whatever a power
-- loss did to the disk, and a right that this file takes away is gone at the next start.
-- `apply` fills in what is in {}: {ch_collect} and the like are the SHA-256 of the passwords in secrets/, the numbers
-- those of the machine (docs/spec/flow.md#reader-limits).
-- A test database runs the same statements with its own name for bigbrotr and with users and profiles of its own
-- (docs/spec/code.md#users-of-a-pair).

-- The CPU share of every read: reads take at most half the cores, and the anonymous ones at most half of those. While
-- both wait for a slot, the operator takes two turns and the anonymous reads one. Never a lower priority for them: a
-- priority is strict, and one long scan of the operator would end each anonymous read by its time.
-- The writers have no workload: a query with none is not scheduled, so a writer never waits for a CPU slot.
CREATE RESOURCE cpu (MASTER THREAD, WORKER THREAD);
CREATE WORKLOAD all;
CREATE WORKLOAD reads IN all SETTINGS priority = 1, max_concurrent_threads = {reads_threads};
CREATE WORKLOAD reads_operator IN reads SETTINGS priority = 0;
CREATE WORKLOAD reads_public IN reads SETTINGS weight = 0.5, max_concurrent_threads = {quarter_threads};

-- The jobs of maintain and of an operator: at most a quarter of the cores, after the reads.
CREATE WORKLOAD jobs IN all SETTINGS priority = 2, max_concurrent_threads = {quarter_threads};

-- The limits of one statement of a job: its SELECT and INSERT ... SELECT name this profile, and no user has it
-- (docs/spec/flow.md#jobs-limits). Above its memory the statement fails alone, so the writer keeps its own.
CREATE SETTINGS PROFILE bb_jobs SETTINGS
    max_memory_usage = {job_bytes},
    max_bytes_before_external_group_by = {job_spill},
    max_bytes_before_external_sort = {job_spill},
    max_partitions_per_insert_block = 0,  -- strangers choose the months of a day
    workload = 'jobs';

-- The writer users. A grant names the database or one system table, never system.* or *.*.

-- With statistics each read opens files of every part (docs/spec/api.md#part-statistics).
CREATE USER collect IDENTIFIED WITH sha256_hash BY '{ch_collect}' SETTINGS use_statistics = 0;

-- SELECT and INSERT on the tables of this database only: no DROP, no ALTER, never *.*. No insert into the relay state,
-- whose one writer is census (docs/spec/code.md#roles), into the tables that a view alone writes, and into those that
-- maintain or migrate fills.
GRANT SELECT, INSERT ON bigbrotr.* TO collect;
REVOKE
    INSERT ON bigbrotr.relay_state_log, INSERT ON bigbrotr.check_day, INSERT ON bigbrotr.kinds
  FROM collect;

-- What the governor and doctor read in the collect service (docs/spec/flow.md#governor, docs/spec/cli.md#doctor): the
-- volume of the disks, and with the uptime of the kernel whether a role sees the disk that ClickHouse writes; the counts of
-- the server; the parts, active and set aside, of the tables that the user may read. None holds a row of a database.
GRANT SELECT ON system.disks, SELECT ON system.storage_policies, SELECT ON system.asynchronous_metrics,
    SELECT ON system.metrics, SELECT ON system.events, SELECT ON system.parts, SELECT ON system.detached_parts,
    SELECT ON system.macros, SELECT(name, type) ON system.user_directories
  TO collect;

-- Whether an insert with a chain query id still runs (docs/spec/data.md#writer-stopped). The column query_id only: user,
-- query and KILL QUERY stay refused, and no other user gets it, because a chain id ends in the token of chain_token.
GRANT SELECT(query_id) ON system.processes TO collect;

-- The error counts: an insert that ClickHouse refuses for free disk (code 243) is in no other count. The other columns can
-- hold the text or the id of a query of another user, so they stay refused, and no other user gets the grant
-- (docs/spec/security.md, "A reader cannot hold a query id of the writer").
GRANT SELECT(name, value, remote) ON system.errors TO collect;

-- Whether the relay map is loaded, and the error of its load (docs/spec/data.md#map-load). system.dictionaries shows a
-- dictionary only to a user with a right on it, and the smallest one gives no value of the map and no reload.
GRANT SELECT(database, name, status, last_exception) ON system.dictionaries TO collect;
GRANT SHOW DICTIONARIES ON bigbrotr.relay_of_url_now TO collect;

-- census reads the database and inserts only into its own tables and the copies; never into events,
-- copy_changes or readings.
CREATE USER census IDENTIFIED WITH sha256_hash BY '{ch_census}' SETTINGS use_statistics = 0;
GRANT SELECT ON bigbrotr.*,
    INSERT ON bigbrotr.rounds, INSERT ON bigbrotr.checks, INSERT ON bigbrotr.relay_latest, INSERT ON bigbrotr.relay_urls,
    INSERT ON bigbrotr.hosts, INSERT ON bigbrotr.relay_state_log, INSERT ON bigbrotr.docs, INSERT ON bigbrotr.certs,
    INSERT ON bigbrotr.ip_info, INSERT ON bigbrotr.alias_tests
  TO census;

-- As for collect: the disk that ClickHouse writes, for its one sync (docs/spec/flow.md#one-sync), and the build of these
-- rights.
GRANT SELECT ON system.disks, SELECT ON system.storage_policies, SELECT ON system.asynchronous_metrics,
    SELECT ON system.macros, SELECT(name, type) ON system.user_directories
  TO census;

-- The operator's reader. readonly = 2 lets a query set every setting that has no constraint: each setting that would pass
-- a limit is CONST (docs/spec/api.md#sql-limits).
CREATE SETTINGS PROFILE bb_reader SETTINGS
    readonly = 2,                              -- SELECT; SET only inside these constraints
    max_execution_time = 600 MIN 1 MAX 3600,   -- a session may raise it, up to one hour; 0 (no limit) is refused
    max_memory_usage = {query_bytes} CONST,
    max_memory_usage_for_user = {user_bytes} CONST,
    max_threads = {query_threads} MIN 1 MAX {query_threads},
    max_concurrent_queries_for_user = {queries} CONST,
    use_concurrency_control = 1 CONST,         -- 0 takes the query out of the CPU workload
    max_result_bytes = {result_bytes} CONST,
    use_statistics = 0,                        -- as collect
    -- The DISTINCT of a list works on a whole block for each `created_at`: a page of 52 rows takes 2 s of CPU in blocks of
    -- 65,409 rows and 0.1 s in these. 1,024 rows, as bb_public has, make a long read with FINAL a third slower (24 M events).
    max_block_size = 8192,
    workload = 'reads_operator' CONST;

-- A query of reader that reaches a limit fails with an error, never with a short answer that looks complete
-- (docs/spec/api.md#overflow). readonly = 2 lets reader set every limit that has no constraint (max_result_rows,
-- max_rows_to_read, ...), so each of the 11 overflow modes of ClickHouse 26.8 is 'throw' with CONST: a SETTINGS
-- clause, a SET or an HTTP parameter with 'break' (or 'any') is refused, and 'throw' itself is accepted.
CREATE SETTINGS PROFILE bb_reader_modes SETTINGS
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

CREATE USER reader IDENTIFIED WITH sha256_hash BY '{ch_reader}' SETTINGS PROFILE 'bb_reader', PROFILE 'bb_reader_modes';

-- The raw tables, the views, the relay map that every view applies (docs/spec/data.md#canonical), and the build of these
-- rights. Never *.*.
GRANT SELECT ON bigbrotr.*, SELECT ON bb.*, dictGet ON bigbrotr.relay_of_url_now, SELECT ON system.macros,
    SELECT(name, type) ON system.user_directories
  TO reader;

-- The anonymous reader: serve reads as it for every request with no token, and sends no setting. The whole budget is
-- here, so the engine refuses a read over it whatever serve estimated. readonly = 1 refuses every setting of a query,
-- also one with no CONST.
CREATE SETTINGS PROFILE bb_public SETTINGS
    readonly = 1,                              -- SELECT only; no query may change a setting
    max_rows_to_read = 20000000 CONST,         -- the anonymous budget (start values)
    max_execution_time = 5 CONST,
    max_memory_usage = {public_query_bytes} CONST,
    max_memory_usage_for_user = {public_bytes} CONST,
    max_threads = 2 CONST,
    max_concurrent_queries_for_user = {public_queries},
    max_result_bytes = 100000000 CONST,
    read_overflow_mode = 'throw' CONST,        -- the 11 modes of bb_reader_modes
    read_overflow_mode_leaf = 'throw' CONST,
    timeout_overflow_mode = 'throw' CONST,
    timeout_overflow_mode_leaf = 'throw' CONST,
    result_overflow_mode = 'throw' CONST,
    sort_overflow_mode = 'throw' CONST,
    group_by_overflow_mode = 'throw' CONST,
    distinct_overflow_mode = 'throw' CONST,
    set_overflow_mode = 'throw' CONST,
    join_overflow_mode = 'throw' CONST,
    transfer_overflow_mode = 'throw' CONST,
    use_skip_indexes = 1 CONST,                -- a search that skips the text index gives wrong rows
    use_skip_indexes_if_final = 1 CONST,
    use_skip_indexes_if_final_exact_mode = 1 CONST,   -- 0 finds a marked event by the content it no longer keeps
    use_query_condition_cache = 0 CONST,       -- else the rows of a search are not counted from the index alone
    http_wait_end_of_query = 1 CONST,          -- else a client that does not read holds a CPU slot of the others
    cancel_http_readonly_queries_on_client_close = 1 CONST,   -- a query ends with its client
    read_in_order_use_buffering = 0 CONST,     -- as `bb.feed`: a page of the newest rows stops near its last row
    use_statistics = 0 CONST,                  -- as collect
    max_block_size = 1024 CONST,
    max_bytes_before_remerge_sort = 16000000 CONST,   -- blocks of 1,024 rows: else a sort holds each match of a word
    memory_usage_overcommit_max_wait_microseconds = 0 CONST,   -- a wait for memory keeps a CPU slot: refuse at once
    workload = 'reads_public' CONST;
CREATE USER reader_public IDENTIFIED WITH sha256_hash BY '{ch_reader_public}' SETTINGS PROFILE 'bb_public';

-- What an answer to an anonymous request reads, by name: the tables and views of the statements of the core, and what
-- stands behind such a view (docs/spec/security.md#public-mode). A view with parameters goes into a statement as its
-- text, so only what stands behind it is here. Every other table is closed. The test schema::public::the_grants_are_what_an_answer_reads compares the list with the statements.
GRANT SELECT ON bigbrotr.events, SELECT ON bigbrotr.copy_changes, SELECT ON bigbrotr.readings,
    SELECT ON bigbrotr.read_pieces, SELECT ON bigbrotr.lost, SELECT ON bigbrotr.not_read, SELECT ON bb.readings, SELECT ON bigbrotr.relay_urls, SELECT ON bigbrotr.config_log,
    SELECT ON bigbrotr.ids, SELECT ON bigbrotr.lists,
    SELECT ON bigbrotr.by_arrival, SELECT ON bigbrotr.relay_of_url, SELECT ON bigbrotr.prune_log,
    SELECT ON bigbrotr.imports, SELECT ON bigbrotr.derived_state, SELECT ON bigbrotr.relay_state_log,
    SELECT ON bigbrotr.rounds, SELECT ON bigbrotr.checks, SELECT ON bigbrotr.relay_checks, SELECT ON bigbrotr.relay_facts, SELECT ON bigbrotr.docs, SELECT ON bigbrotr.certs,
    SELECT ON bigbrotr.ip_info, SELECT ON bigbrotr.relay_health_day,
    SELECT ON bigbrotr.author_kind, SELECT ON bigbrotr.current, SELECT ON bigbrotr.deletion,
    SELECT ON bigbrotr.list_span, SELECT ON bigbrotr.write_relay_span, SELECT ON bigbrotr.kinds,
    SELECT ON bigbrotr.author_counts, SELECT ON bigbrotr.rank_runs, SELECT ON bigbrotr.rank,
    SELECT ON bigbrotr.check_day, SELECT ON bigbrotr.hosts,
    SELECT ON bigbrotr.counted, SELECT ON bigbrotr.copies_per_event, SELECT ON bigbrotr.relay_day,
    SELECT ON bigbrotr.relay_kind_month, SELECT ON bigbrotr.relay_others_month, SELECT ON bigbrotr.events_in_common,
    SELECT ON bigbrotr.kind_hour, SELECT ON bigbrotr.facet_month, SELECT ON bigbrotr.tag_month,
    SELECT ON bigbrotr.pubkey_volume, SELECT ON bigbrotr.pubkey_cohort,
    SELECT ON bigbrotr.pubkey_life, SELECT ON bigbrotr.pubkeys_30_days, SELECT ON bigbrotr.tag_30_days,
    SELECT ON bigbrotr.tag_value_30_days, SELECT ON bigbrotr.delay_day, SELECT ON bigbrotr.first_relay_day,
    SELECT ON bigbrotr.zap_day, SELECT ON bigbrotr.zap_pubkey_month, SELECT ON bigbrotr.cited_day, SELECT ON bb.help
  TO reader_public;
GRANT dictGet ON bigbrotr.relay_of_url_now TO reader_public;
