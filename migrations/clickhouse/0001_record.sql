-- online
-- The tables of ClickHouse and what writes a row by itself (docs/spec/data.md#fold): the record and its locators, the relay
-- map, the census record, and the materialized views. The tables that maintain can count again
-- are in statistics.sql, and all that keeps no row (views, users, rights, limits) is in views.sql: migrate runs both after
-- this file.
-- Until the tag 1.0.0 a schema change edits this file in place: no second file, and no ALTER
-- TABLE, DROP or RENAME. migrate refuses a database that other statements of this file made; a comment is no statement, so
-- it changes nothing (docs/spec/data.md#migrations).
-- A table name has no database: migrate runs each statement in the database of its engine URL (bigbrotr in an
-- installation, t_<unix>_<random> in a test).
-- Each statement is safe to run again: ClickHouse has no transaction, so a migrate that stopped half way runs the
-- whole file again on its next start.

-- The record: events, copy_changes, readings, relay_urls, config_log, and the locators ids and lists
-- (docs/spec/data.md).

CREATE TABLE IF NOT EXISTS events (
  kind        UInt16               CODEC(ZSTD(3)),
  pubkey      FixedString(32)      CODEC(ZSTD(3)),
  created_at  UInt64               CODEC(Delta, ZSTD(3)),
  id          FixedString(32)      CODEC(NONE),      -- sha256: does not compress
  sig         FixedString(64)      CODEC(ZSTD(1)),   -- zeros at meta
  tags        Array(Array(String)) CODEC(ZSTD(6)),   -- at meta only d (addressable kinds) and expiration
  content     String               CODEC(ZSTD(6)),   -- '' at lean and meta
  content_len UInt32               CODEC(ZSTD(3)),   -- bytes of content as received, at every level
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) CODEC(ZSTD(1)),
  insert_day  UInt16               CODEC(ZSTD(3)),   -- insert day of the first body row of this id
  lowered     UInt8 DEFAULT 0      CODEC(ZSTD(1)),   -- 1: a marked event, kept at this level for good
  ver         UInt32 MATERIALIZED if(lowered = 1, 16777216 + 65536 * (255 - toUInt8(level)), 65536 * toUInt8(level))
                                  + (65535 - insert_day) CODEC(ZSTD(1)),
  pk4         FixedString(4) MATERIALIZED substring(pubkey, 1, 4) CODEC(ZSTD(3)),  -- in the key, so that a row of a list is a key
  -- the lists that the event stands in, as (name, value); the only place that says it. An addressable event is in the
  -- list of its first d, also when it has none
  lists       Array(Tuple(name FixedString(1), value String)) ALIAS arrayDistinct(arrayConcat(
                [('.', substring(pubkey, 1, 8)), (':', toString(kind))],
                if(kind BETWEEN 30000 AND 39999, [('d', arrayFirst(t -> t[1] = 'd', tags)[2])], []),
                arrayMap(t -> (t[1], t[2]), arrayFilter(t -> length(t) >= 2 AND match(t[1], '^[A-Za-z]$'), tags)))),
  search_text String MATERIALIZED '' CODEC(ZSTD(3)), -- content of the kinds of the search, '' of the others: maintain
                                                     -- sets the expression, and a comment with the kinds (docs/spec/config.md#search)
  INDEX insert_day_mm insert_day TYPE minmax GRANULARITY 1,
  INDEX created_at_mm created_at TYPE minmax GRANULARITY 1,  -- a read of new events by key skips the older parts
  -- the tokens of analyzer v1 (docs/spec/api.md#search), the text of analyzer::v1::SQL
  INDEX search_text search_text TYPE text(tokenizer = 'splitByNonAlpha', preprocessor =
    replaceRegexpAll(replaceRegexpAll(concat(' ', replaceAll(lowerUTF8(normalizeUTF8NFKC(toValidUTF8(search_text))), 'ς', 'σ')), '([\\p{Han}\\p{Hiragana}\\p{Katakana}\\x{A9}\\x{AE}\\x{203C}\\x{2049}\\x{2122}\\x{2139}\\x{2194}-\\x{2199}\\x{21A9}-\\x{21AA}\\x{231A}-\\x{231B}\\x{2328}\\x{2388}\\x{23CF}\\x{23E9}-\\x{23F3}\\x{23F8}-\\x{23FA}\\x{24C2}\\x{25AA}-\\x{25AB}\\x{25B6}\\x{25C0}\\x{25FB}-\\x{25FE}\\x{2600}-\\x{2605}\\x{2607}-\\x{2612}\\x{2614}-\\x{2685}\\x{2690}-\\x{2705}\\x{2708}-\\x{2712}\\x{2714}\\x{2716}\\x{271D}\\x{2721}\\x{2728}\\x{2733}-\\x{2734}\\x{2744}\\x{2747}\\x{274C}\\x{274E}\\x{2753}-\\x{2755}\\x{2757}\\x{2763}-\\x{2767}\\x{2795}-\\x{2797}\\x{27A1}\\x{27B0}\\x{27BF}\\x{2934}-\\x{2935}\\x{2B05}-\\x{2B07}\\x{2B1B}-\\x{2B1C}\\x{2B50}\\x{2B55}\\x{3030}\\x{303D}\\x{3297}\\x{3299}\\x{1F000}-\\x{1F0FF}\\x{1F10D}-\\x{1F10F}\\x{1F12F}\\x{1F16C}-\\x{1F171}\\x{1F17E}-\\x{1F17F}\\x{1F18E}\\x{1F191}-\\x{1F19A}\\x{1F1AD}-\\x{1F1E5}\\x{1F201}-\\x{1F20F}\\x{1F21A}\\x{1F22F}\\x{1F232}-\\x{1F23A}\\x{1F23C}-\\x{1F23F}\\x{1F249}-\\x{1F3FA}\\x{1F400}-\\x{1F53D}\\x{1F546}-\\x{1F64F}\\x{1F680}-\\x{1F6FF}\\x{1F774}-\\x{1F77F}\\x{1F7D5}-\\x{1F7FF}\\x{1F80C}-\\x{1F80F}\\x{1F848}-\\x{1F84F}\\x{1F85A}-\\x{1F85F}\\x{1F888}-\\x{1F88F}\\x{1F8AE}-\\x{1F8FF}\\x{1F90C}-\\x{1F93A}\\x{1F93C}-\\x{1F945}\\x{1F947}-\\x{1FAFF}\\x{1FC00}-\\x{1FFFD}\\x{FE00}-\\x{FE0F}\\x{E0100}-\\x{E01EF}])', ' \\1 '), '[^\\p{L}\\p{M}\\p{N}\\x{A9}\\x{AE}\\x{203C}\\x{2049}\\x{2122}\\x{2139}\\x{2194}-\\x{2199}\\x{21A9}-\\x{21AA}\\x{231A}-\\x{231B}\\x{2328}\\x{2388}\\x{23CF}\\x{23E9}-\\x{23F3}\\x{23F8}-\\x{23FA}\\x{24C2}\\x{25AA}-\\x{25AB}\\x{25B6}\\x{25C0}\\x{25FB}-\\x{25FE}\\x{2600}-\\x{2605}\\x{2607}-\\x{2612}\\x{2614}-\\x{2685}\\x{2690}-\\x{2705}\\x{2708}-\\x{2712}\\x{2714}\\x{2716}\\x{271D}\\x{2721}\\x{2728}\\x{2733}-\\x{2734}\\x{2744}\\x{2747}\\x{274C}\\x{274E}\\x{2753}-\\x{2755}\\x{2757}\\x{2763}-\\x{2767}\\x{2795}-\\x{2797}\\x{27A1}\\x{27B0}\\x{27BF}\\x{2934}-\\x{2935}\\x{2B05}-\\x{2B07}\\x{2B1B}-\\x{2B1C}\\x{2B50}\\x{2B55}\\x{3030}\\x{303D}\\x{3297}\\x{3299}\\x{1F000}-\\x{1F0FF}\\x{1F10D}-\\x{1F10F}\\x{1F12F}\\x{1F16C}-\\x{1F171}\\x{1F17E}-\\x{1F17F}\\x{1F18E}\\x{1F191}-\\x{1F19A}\\x{1F1AD}-\\x{1F1E5}\\x{1F201}-\\x{1F20F}\\x{1F21A}\\x{1F22F}\\x{1F232}-\\x{1F23A}\\x{1F23C}-\\x{1F23F}\\x{1F249}-\\x{1F3FA}\\x{1F400}-\\x{1F53D}\\x{1F546}-\\x{1F64F}\\x{1F680}-\\x{1F6FF}\\x{1F774}-\\x{1F77F}\\x{1F7D5}-\\x{1F7FF}\\x{1F80C}-\\x{1F80F}\\x{1F848}-\\x{1F84F}\\x{1F85A}-\\x{1F85F}\\x{1F888}-\\x{1F88F}\\x{1F8AE}-\\x{1F8FF}\\x{1F90C}-\\x{1F93A}\\x{1F93C}-\\x{1F945}\\x{1F947}-\\x{1FAFF}\\x{1FC00}-\\x{1FFFD}]+\\p{M}*', ' '))
) ENGINE = ReplacingMergeTree(ver)
-- Profiles, contact lists, relay lists and what was asked to be taken back have a partition of their own, all their
-- times together: an old month goes whole and takes none of them.
PARTITION BY multiIf(kind IN (0, 3, 5, 62, 10002), 2, created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (kind, pk4, pubkey, created_at, id)   -- the whole pubkey too: who makes a pubkey with the same start slows nobody
SETTINGS index_granularity = 256, min_compress_block_size = 16384,  -- a read by key opens a granule for each event
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         min_age_to_force_merge_seconds = 2592000, min_age_to_force_merge_on_partition_only = 1,
         enable_max_bytes_limit_for_min_age_to_force_merge = 1,  -- the forced merge keeps the 150 GiB limit
         min_free_disk_bytes_to_perform_insert = 0,  -- maintain sets it from disk_free_min, in steps
         exclude_materialize_skip_indexes_on_merge = 'search_text',  -- until maintain turns search on (docs/spec/config.md#search)
         text_index_max_memory_usage_before_flush = 268435456,  -- 256 MiB
         storage_policy = 'record';

-- The copies: one event on one relay. One row for each time that it changed whether the relay gives the event. A copy that
-- was found once and stays has one row. Written when it is noticed, never changed.
CREATE TABLE IF NOT EXISTS copy_changes (
  created_at UInt64          CODEC(Delta, ZSTD(3)),
  id         FixedString(32) CODEC(ZSTD(3)),        -- the rows of one id are adjacent: it compresses
  relay_url_id  UInt32       CODEC(Delta, ZSTD(3)), -- relay_urls.id: the URL that was read
  change_number UInt16       CODEC(ZSTD(1)),        -- 0 found, 1 not found, 2 found again, and so on: written twice, it is one
  method     Enum8('live' = 1, 'req' = 2, 'neg' = 3, 'import' = 4) CODEC(ZSTD(1)), -- neg: the relay lists the id (NIP-77) and did not give the event
  with_auth  Bool            CODEC(ZSTD(1)),        -- noticed after auth (NIP-42)
  import_id  UInt16          CODEC(ZSTD(1)),        -- 0: this installation; N: imports.id
  -- Of a key that is written twice the first row stands, whole: with a minimum for each column a merge would put the day of
  -- one row beside the time of the other, and change what the record says of a past day.
  first      SimpleAggregateFunction(min, Tuple(
               insert_day UInt16,
               noticed_at DateTime64(3),
               pubkey8    FixedString(8))) CODEC(ZSTD(3)),  -- the first 8 bytes of the pubkey; zeros: only the id was known
  kind       SimpleAggregateFunction(any, UInt16) CODEC(ZSTD(1)),
  insert_day UInt16         ALIAS first.insert_day,
  noticed_at DateTime64(3)  ALIAS first.noticed_at,
  pubkey8    FixedString(8) ALIAS first.pubkey8,
  state      Enum8('found' = 0, 'not_found' = 1, 'found_again' = 2)
    ALIAS CAST(toInt8(multiIf(change_number = 0, 0, change_number % 2 = 1, 1, 2)), 'Enum8(\'found\' = 0, \'not_found\' = 1, \'found_again\' = 2)'),
  INDEX insert_day_mm first.insert_day TYPE minmax GRANULARITY 1,
  INDEX relay_url_set relay_url_id TYPE set(0) GRANULARITY 1,  -- a read of one URL skips the granules without it
  CONSTRAINT import_has_a_run CHECK (method = 'import') = (import_id != 0)
) ENGINE = AggregatingMergeTree
-- the partition of its event
PARTITION BY multiIf(kind IN (0, 3, 5, 62, 10002), 2, created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (created_at, id, relay_url_id, change_number, method, with_auth, import_id)
PRIMARY KEY (created_at, id)
SETTINGS index_granularity = 2048,           -- collect asks for the relays of single ids
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         min_age_to_force_merge_seconds = 2592000, min_age_to_force_merge_on_partition_only = 1,
         enable_max_bytes_limit_for_min_age_to_force_merge = 1,
         min_free_disk_bytes_to_perform_insert = 0,  -- maintain sets it from disk_free_min, in steps
         storage_policy = 'record';

-- Each reading of a relay: what was asked, how far down it was read, and why it ended. What copy_changes does not say
-- of a time, this table says whether anybody looked. A reading that goes on is written again as it gets further: the
-- row that ended last stands.
CREATE TABLE IF NOT EXISTS readings (
  relay_url_id UInt32 CODEC(Delta, ZSTD(1)),            -- relay_urls.id: the URL that was read
  started_at DateTime64(3) CODEC(Delta, ZSTD(1)),
  looks_at   Enum8('live' = 1, 'past' = 2) CODEC(ZSTD(1)), -- what comes from started_at to ended_at, or a created_at that is asked
  with_auth Bool CODEC(ZSTD(1)),
  kinds      Array(Tuple(UInt16, UInt16)) CODEC(ZSTD(1)), -- the kinds that were asked, as runs [first, last]
  -- past: the created_at that was asked, [created_from, created_to), and down to where all was read; 0 in a live one
  created_from UInt64 CODEC(ZSTD(1)),
  created_to   UInt64 CODEC(ZSTD(1)),
  read_back_to UInt64 CODEC(ZSTD(1)),
  incomplete_created_at Array(UInt64) CODEC(ZSTD(1)),   -- seconds with more events than the relay shows: of these it says nothing
  ended_at   DateTime64(3) CODEC(ZSTD(1)),
  outcome    Enum8('complete' = 1, 'interrupted' = 2, 'refused' = 3, 'open' = 4) CODEC(ZSTD(1)), -- open: no end was seen; it goes on, or the program was killed
  reason     LowCardinality(String) CODEC(ZSTD(1)),     -- why it ended before all was read; '' when it did not
  events_received UInt64 CODEC(ZSTD(1)),                -- the events of the answers
  copies_compared UInt64 CODEC(ZSTD(1)),                -- the copies known before of which it says whether they are still found
  events_rejected Map(LowCardinality(String), UInt32) CODEC(ZSTD(1)), -- those that are not stored, by reason
  listed     Nullable(UInt32) CODEC(ZSTD(1)),           -- the ids that the relay listed by NIP-77; NULL: it gave no list
  ids_not_given   UInt32 CODEC(ZSTD(1)),                -- listed, asked for, and not given
  events_given_by_id UInt32 CODEC(ZSTD(1)),             -- not in the answers, and given when asked by id
  copies_unanswered UInt32 CODEC(ZSTD(1)),              -- known before, not in the answers, and no answer when asked by id
  bytes_received  UInt64 CODEC(ZSTD(1)),
  insert_day UInt16 CODEC(ZSTD(1)),
  INDEX insert_day_mm insert_day TYPE minmax GRANULARITY 1,
  CONSTRAINT complete_is_whole CHECK looks_at = 'live' OR (outcome = 'complete') = (read_back_to <= created_from),
  CONSTRAINT short_has_a_reason CHECK (outcome IN ('complete', 'open')) = (reason = '')
) ENGINE = ReplacingMergeTree(ended_at)
PARTITION BY toYYYYMM(started_at, 'UTC')
ORDER BY (relay_url_id, started_at, looks_at)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The tray: each row of the record passes it first, with the order and the engine of its table, in a partition for each day
-- that the row was written. The engine says the day, never the writer: so a day is over when its last insert is. A
-- backup takes what was written on a day from here, and a removal looks here for what was on its way.
CREATE TABLE IF NOT EXISTS tray_events (
  kind        UInt16               CODEC(ZSTD(3)),
  pubkey      FixedString(32)      CODEC(ZSTD(3)),
  created_at  UInt64               CODEC(Delta, ZSTD(3)),
  id          FixedString(32)      CODEC(NONE),
  sig         FixedString(64)      CODEC(ZSTD(1)),
  tags        Array(Array(String)) CODEC(ZSTD(6)),
  content     String               CODEC(ZSTD(6)),
  content_len UInt32               CODEC(ZSTD(3)),
  insert_day  UInt16               CODEC(ZSTD(3)),
  import_id   UInt16               CODEC(ZSTD(1)),   -- who wrote the row, 0 for collect. In the key: two who bring one event leave two rows
  written     UInt16 DEFAULT toUInt16(toDate(now('UTC'))) CODEC(ZSTD(1)),
  ver         UInt16 MATERIALIZED 65535 - insert_day CODEC(ZSTD(1)),
  pk4         FixedString(4) MATERIALIZED substring(pubkey, 1, 4) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree(ver)
PARTITION BY written
ORDER BY (kind, pk4, pubkey, created_at, id, import_id)
SETTINGS index_granularity = 256, min_compress_block_size = 16384,
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS tray_copy_changes (
  created_at UInt64          CODEC(Delta, ZSTD(3)),
  id         FixedString(32) CODEC(ZSTD(3)),
  relay_url_id  UInt32       CODEC(Delta, ZSTD(3)),
  change_number UInt16       CODEC(ZSTD(1)),
  method     Enum8('live' = 1, 'req' = 2, 'neg' = 3, 'import' = 4) CODEC(ZSTD(1)),
  with_auth  Bool            CODEC(ZSTD(1)),
  import_id  UInt16          CODEC(ZSTD(1)),
  first      SimpleAggregateFunction(min, Tuple(
               insert_day UInt16,
               noticed_at DateTime64(3),
               pubkey8    FixedString(8))) CODEC(ZSTD(3)),
  kind       SimpleAggregateFunction(any, UInt16) CODEC(ZSTD(1)),
  written    SimpleAggregateFunction(any, UInt16) DEFAULT toUInt16(toDate(now('UTC'))) CODEC(ZSTD(1)),
  insert_day UInt16         ALIAS first.insert_day,
  noticed_at DateTime64(3)  ALIAS first.noticed_at,
  pubkey8    FixedString(8) ALIAS first.pubkey8,
  CONSTRAINT import_has_a_run CHECK (method = 'import') = (import_id != 0)
) ENGINE = AggregatingMergeTree
PARTITION BY written
ORDER BY (created_at, id, relay_url_id, change_number, method, with_auth, import_id)
PRIMARY KEY (created_at, id)
SETTINGS index_granularity = 2048,
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS tray_readings (
  relay_url_id UInt32 CODEC(Delta, ZSTD(1)),
  started_at DateTime64(3) CODEC(Delta, ZSTD(1)),
  looks_at   Enum8('live' = 1, 'past' = 2) CODEC(ZSTD(1)),
  with_auth Bool CODEC(ZSTD(1)),
  kinds      Array(Tuple(UInt16, UInt16)) CODEC(ZSTD(1)),
  created_from UInt64 CODEC(ZSTD(1)),
  created_to   UInt64 CODEC(ZSTD(1)),
  read_back_to UInt64 CODEC(ZSTD(1)),
  incomplete_created_at Array(UInt64) CODEC(ZSTD(1)),
  ended_at   DateTime64(3) CODEC(ZSTD(1)),
  outcome    Enum8('complete' = 1, 'interrupted' = 2, 'refused' = 3, 'open' = 4) CODEC(ZSTD(1)),
  reason     LowCardinality(String) CODEC(ZSTD(1)),
  events_received UInt64 CODEC(ZSTD(1)),
  copies_compared UInt64 CODEC(ZSTD(1)),
  events_rejected Map(LowCardinality(String), UInt32) CODEC(ZSTD(1)),
  listed     Nullable(UInt32) CODEC(ZSTD(1)),
  ids_not_given   UInt32 CODEC(ZSTD(1)),
  events_given_by_id UInt32 CODEC(ZSTD(1)),
  copies_unanswered UInt32 CODEC(ZSTD(1)),
  bytes_received  UInt64 CODEC(ZSTD(1)),
  insert_day UInt16 CODEC(ZSTD(1)),
  written    UInt16 DEFAULT toUInt16(toDate(now('UTC'))) CODEC(ZSTD(1)),
  CONSTRAINT complete_is_whole CHECK looks_at = 'live' OR (outcome = 'complete') = (read_back_to <= created_from),
  CONSTRAINT short_has_a_reason CHECK (outcome IN ('complete', 'open')) = (reason = '')
) ENGINE = ReplacingMergeTree(ended_at)
PARTITION BY written
ORDER BY (relay_url_id, started_at, looks_at)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- Where the record lost what it had: a reading that ended in [ended_from, ended_to) says nothing of these times and kinds.
-- The plan of reading, what was read of a month and the state of a copy all obey it, so history reads there again.
CREATE TABLE IF NOT EXISTS not_read (
  created_from UInt64 CODEC(ZSTD(1)),      -- created_at, [created_from, created_to)
  created_to   UInt64 CODEC(ZSTD(1)),
  kinds        Array(Tuple(UInt16, UInt16)) CODEC(ZSTD(1)), -- as runs [first, last]
  ended_from   DateTime64(3) CODEC(ZSTD(1)),
  ended_to     DateTime64(3) CODEC(ZSTD(1)),
  why          LowCardinality(String) CODEC(ZSTD(1)), -- rule | part lost | copy damaged
  at           DateTime64(3) CODEC(ZSTD(1))
) ENGINE = ReplacingMergeTree(at)
ORDER BY (created_from, created_to, kinds, ended_from, ended_to, why)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- While an import is undone: the events whose copies were all of it, by their key. Written before the first copy goes, as
-- nobody can tell these events from others after it, and emptied when the import is out.
CREATE TABLE IF NOT EXISTS undone_events (
  import_id  UInt16           CODEC(ZSTD(1)),
  kind       UInt16           CODEC(ZSTD(3)),
  pubkey     FixedString(32)  CODEC(ZSTD(3)),
  created_at UInt64           CODEC(Delta, ZSTD(3)),
  id         FixedString(32)  CODEC(ZSTD(3)),
  pk4        FixedString(4) MATERIALIZED substring(pubkey, 1, 4) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
ORDER BY (import_id, kind, pk4, pubkey, created_at, id)   -- as events, so a delete by this list reads only their granules
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row for each URL, also when two of them are one relay (relay_of_url)
CREATE TABLE IF NOT EXISTS relay_urls (
  id           UInt32 CODEC(LZ4),
  url          String CODEC(LZ4),          -- canonical URL with its path
  network      Enum8('clearnet' = 1, 'tor' = 2, 'i2p' = 3, 'loki' = 4, 'import' = 5) CODEC(LZ4),
  host         UInt32 CODEC(LZ4),          -- 0 for import pseudo relays
  norm_version UInt8 CODEC(LZ4),           -- version of the URL rules
  secret_path  UInt8 CODEC(LZ4),           -- 1: the URL holds a secret path; never published
  discovered_at     DateTime64(3) CODEC(LZ4), -- copies of the registry discovery columns
  discovered_source LowCardinality(String) CODEC(LZ4)
) ENGINE = ReplacingMergeTree ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row per collect start, and one when the bottom of history moves
CREATE TABLE IF NOT EXISTS config_log (
  at          DateTime64(3) CODEC(LZ4),
  config_hash FixedString(32) CODEC(LZ4),  -- sha256 of the normalized [collect] table
  levels      String CODEC(ZSTD(3)),       -- the effective level per kind rule, as JSON
  since       UInt64 DEFAULT 0 CODEC(LZ4), -- the oldest created_at that history asks for; 0: all, 2^64 - 1: none
  networks    Array(LowCardinality(String)) DEFAULT [] CODEC(LZ4)  -- the networks of [collect], in the order of the file
) ENGINE = MergeTree ORDER BY at
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS ids (
  id8        FixedString(8) CODEC(ZSTD(3)),
  created_at UInt64         CODEC(ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3)),
) ENGINE = ReplacingMergeTree
ORDER BY (id8, created_at, kind, pk4)
SETTINGS index_granularity = 256, min_compress_block_size = 4096,  -- a block for each granule, not for 32
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The events by what a reader asks for, each list newest first: '.' a pubkey (value: its first 8 bytes), ':' a kind (its
-- number as text), a letter a tag (its value). A list leads to events and proves nothing: the event itself is asked.
CREATE TABLE IF NOT EXISTS lists (
  name       FixedString(1) CODEC(ZSTD(3)),
  value      String         CODEC(ZSTD(3)),
  created_at UInt64         CODEC(ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3)),
  id4        FixedString(4) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
ORDER BY (name, value, created_at, kind, pk4, id4)
SETTINGS index_granularity = 2048, min_compress_block_size = 16384,
         primary_key_ratio_of_unique_prefix_values_to_skip_suffix_columns = 1,   -- else the index has no created_at
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- Each insert into events writes its rows of the lists, also one that is sent again: they merge. The body comes first, so
-- a stop can leave it alone: whoever completes it writes them again, before its row of ids. An error here is one of
-- the insert. ATTACH, REPLACE and RESTORE write none.
CREATE MATERIALIZED VIEW IF NOT EXISTS lists_of_events TO lists SQL SECURITY NONE AS
SELECT l.name AS name, l.value AS value, created_at, kind, pk4, substring(id, 1, 4) AS id4
FROM events ARRAY JOIN lists AS l;

-- The locator by_arrival, the relay map relay_of_url with its dictionary relay_of_url_now, the prune log, the import runs,
-- and the checkpoint of the derived tables (docs/spec/data.md, docs/spec/statistics.md#checkpoint).

-- Body rows in acknowledged order: written in the step of events, so synced like a record table. A partition is a week
-- of epoch numbers, which are milliseconds: maintain drops those that the window of the walk left behind.
CREATE TABLE IF NOT EXISTS by_arrival (
  epoch      UInt64         COMMENT 'Number of the batch that acknowledges the row.' CODEC(Delta, ZSTD(3)),
  id8        FixedString(8) COMMENT 'First 8 bytes of the event id.' CODEC(ZSTD(3)),
  kind       UInt16         COMMENT 'Event kind.' CODEC(ZSTD(3)),
  created_at UInt64         COMMENT 'created_at of the event.' CODEC(ZSTD(3)),
  pk4        FixedString(4) COMMENT 'First 4 bytes of the author.' CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
PARTITION BY intDiv(epoch, 604800000)
ORDER BY (epoch, id8, kind, created_at, pk4)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         storage_policy = 'derived';

-- Which relay each URL belongs to. One row per change: from version `version` on the URL `relay_url_id` belongs to the relay
-- `relay_id`, whose number is that of its main URL
CREATE TABLE IF NOT EXISTS relay_of_url (
  relay_url_id UInt32 CODEC(LZ4),
  relay_id  UInt32 CODEC(LZ4),              -- = relay_url_id when the URL is no alias
  version   UInt32 CODEC(LZ4),              -- map version; +1 at each reload that changes a row
  at        DateTime64(3) CODEC(LZ4),
  reason    LowCardinality(String) CODEC(LZ4) -- e.g. 'alias-test', 'alias-retest', 'import:12', 'operator'
) ENGINE = MergeTree ORDER BY (relay_url_id, version)   -- every version stays
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row per prune or keep action; a new version of the row after each step
CREATE TABLE IF NOT EXISTS prune_log (
  id         UInt64 CODEC(LZ4),            -- one above every id here, taken under the job lock prune
  at         DateTime64(3) CODEC(LZ4),     -- start of the action
  what       Enum8('months' = 1, 'kind' = 2, 'author' = 3, 'id' = 4, 'keep' = 5, 'import' = 6, 'level' = 7) CODEC(LZ4),
  arg        String CODEC(ZSTD(3)),        -- months, kind list, pubkey, id list, import id or target level, as JSON
  tables     Array(LowCardinality(String)) CODEC(LZ4),
  state      Enum8('running' = 1, 'done' = 2) CODEC(LZ4),
  step       UInt8 CODEC(LZ4),             -- the last step finished: 0 to 3
  rows       UInt64 CODEC(LZ4),            -- rows removed, counted as each step ends
  updated    DateTime64(3) CODEC(LZ4)      -- the version: the time this row was written
) ENGINE = ReplacingMergeTree(updated) ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The keys of the events that one prune action removes or lowers, written before any change: the key of events, so that a
-- statement on it reads only their granules. An import names an event by its copies: its rows have no kind and no pubkey
CREATE TABLE IF NOT EXISTS prune_keys (
  run        UInt64,                       -- prune_log.id
  part       UInt32           CODEC(ZSTD(3)),        -- the partition of the event in events
  kind       UInt16           CODEC(ZSTD(3)),
  pubkey     FixedString(32)  CODEC(ZSTD(3)),
  created_at UInt64           CODEC(Delta, ZSTD(3)),
  id         FixedString(32)  CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree PARTITION BY part ORDER BY (run, created_at, id)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- One row per import run
CREATE TABLE IF NOT EXISTS imports (
  id        UInt16 COMMENT 'The import_id of its copies: the PostgreSQL sequence import_id, never reused.' CODEC(LZ4),
  job       UInt64 COMMENT 'The PostgreSQL job id (job name import:<id>).' CODEC(LZ4),
  source    String COMMENT 'The name of the import, such as jsonl:v0l-2026-03.' CODEC(LZ4),
  relay_url_id UInt32 COMMENT 'relay_urls.id of its own relay, import:<name>.' CODEC(LZ4),
  started   DateTime64(3) COMMENT 'Start of the run.' CODEC(LZ4),
  ended     DateTime64(3) COMMENT 'End of the run; the version of the row.' CODEC(LZ4),
  events    UInt64 COMMENT 'Events written.' CODEC(LZ4),
  copies    UInt64 COMMENT 'Rows of copy_changes written.' CODEC(LZ4),
  rejected  UInt64 COMMENT 'Rows that failed admission, written to rejects/.' CODEC(LZ4),
  meta_kinds Array(Nullable(UInt16)) DEFAULT [NULL]
    COMMENT 'Kinds of which the run stored an event at the level meta, written before the first one; NULL in it: not known.' CODEC(LZ4)
) ENGINE = ReplacingMergeTree(ended) ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- A copy of the checkpoint of each derived table, for SQL readers; PostgreSQL derived is the authority
CREATE TABLE IF NOT EXISTS derived_state (
  tbl      LowCardinality(String),
  done_insert_day UInt16,
  epoch    UInt32,
  map_version UInt32,                      -- relay map version the table was built with
  oldest_map_version Nullable(UInt32),       -- oldest map version of the rows that a rebuild kept for removed months; NULL: none
  kept_months Array(UInt32),               -- months (YYYYMM) a monthly job keeps because their source was removed
  moved_months Array(UInt32),              -- months (YYYYMM) of a monthly table that still count by an older map than map_version
  state    Enum8('ok' = 1, 'rebuilding' = 2, 'failed' = 3),
  updated  DateTime64(3)
) ENGINE = ReplacingMergeTree(updated) ORDER BY tbl
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The census record: hosts, the relay_state_log copy, rounds, checks, and the derived relay_latest
-- (docs/spec/data.md#relays, #census-tables, #census-derived).

CREATE TABLE IF NOT EXISTS hosts (
  id      UInt32 CODEC(LZ4),
  name    String CODEC(LZ4),               -- lower case, IDN in punycode
  network Enum8('clearnet' = 1, 'tor' = 2, 'i2p' = 3, 'loki' = 4) CODEC(LZ4)
) ENGINE = ReplacingMergeTree ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- Copy of the PostgreSQL relay_state_log: one row per change of state, health or round outcome
CREATE TABLE IF NOT EXISTS relay_state_log (
  relay_url_id UInt32 CODEC(LZ4),
  at         DateTime64(3) CODEC(LZ4),
  from_state Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'excluded' = 4) CODEC(LZ4),
  to_state   Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'excluded' = 4) CODEC(LZ4),
  health     Enum8('' = 0, 'up' = 1, 'down' = 2, 'unknown' = 3) CODEC(LZ4), -- after the change
  round_outcome Enum8('' = 0, 'answered' = 1, 'limited' = 2, 'failed' = 3,
                      'refused' = 4, 'unknown' = 5) CODEC(LZ4), -- '' when no round wrote the row
  alias_of   UInt32 CODEC(LZ4),            -- 0 unless to_state = 'alias'
  reason     LowCardinality(String) CODEC(LZ4), -- closed list with round 0: docs/spec/data.md#relays
  round      UInt32 CODEC(LZ4)             -- 0 when not from a census round
) ENGINE = MergeTree ORDER BY (relay_url_id, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS rounds (
  round    UInt32 CODEC(LZ4),
  monitor  UInt16 CODEC(LZ4),                   -- vantage id of this census: 1 (one census per database)
  started  DateTime64(3) CODEC(LZ4),
  finished DateTime64(3) CODEC(LZ4),
  canary   Enum8('ok' = 1, 'fail' = 2) CODEC(LZ4),
  status   Enum8('ok' = 1, 'unknown' = 2) CODEC(LZ4), -- unknown: the canary failed; nothing is relay evidence
  subjects UInt32 CODEC(LZ4),
  families Enum8('' = 0, 'v4' = 4, 'v6' = 6, 'v4v6' = 10) CODEC(LZ4), -- address families whose canary passed
  vantage  LowCardinality(String) CODEC(LZ4),   -- 2-character geohash of the vantage; '' = unknown or turned off
  vantage_asn Nullable(UInt32) CODEC(LZ4),      -- AS number of the egress address (asn_database); never the address
  clock_offset_s Nullable(Int64) CODEC(LZ4)     -- how far the clock of this host was ahead at the end; NULL = unknown
) ENGINE = MergeTree ORDER BY round
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row per check per subject per round; v0.3 writes open, read and live, the other types are v0.5
CREATE TABLE IF NOT EXISTS checks (
  type   Enum8('open' = 1, 'read' = 2, 'write' = 3, 'nip11' = 4, 'http' = 5,
               'dns' = 6, 'ssl' = 7, 'net' = 8, 'geo' = 9, 'stored' = 10, 'retained' = 11,
               'live' = 12) CODEC(LZ4),          -- live: written by collect only
  host   UInt32 CODEC(LZ4),                      -- always set
  relay_url_id UInt32 CODEC(LZ4),                -- 0 for host and address checks (dns, ssl, net, geo)
  at     DateTime64(3) CODEC(LZ4),               -- start of the check
  port   UInt16 CODEC(LZ4),                      -- ssl: the port of the handshake; 0 otherwise
  round  UInt32 CODEC(LZ4),                      -- 0 for a row of collect
  monitor UInt16 CODEC(LZ4),                     -- vantage id of this census
  written_by UInt8 CODEC(LZ4),                   -- census from 1 (census-v1 = 1), collect from 128 (collect-v1 = 128)
  status Enum8('ok' = 1, 'fail' = 2, 'skip' = 3, 'unknown' = 4) CODEC(LZ4),
  reason Enum8('' = 0, 'timeout' = 1, 'dns' = 2, 'port-closed' = 3, 'unreachable' = 4, 'tls' = 5,
               'http' = 6, 'protocol' = 7, 'auth-required' = 8, 'payment-required' = 9, 'pow' = 10,
               'restricted' = 11, 'blocked' = 12, 'rate-limited' = 13, 'invalid' = 14,
               'duplicate' = 15, 'error' = 16, 'disabled' = 17, 'not-applicable' = 18,
               'no-database' = 19, 'dependency' = 20, 'monitor' = 21, 'missing' = 22,
               'replaced' = 23, 'after-auth' = 24, 'blocked-address' = 25, 'mute' = 26,
               'unsupported' = 27, 'no-name' = 28) CODEC(LZ4), -- the closed list of census.md#check-result
  reason_text LowCardinality(String) CODEC(LZ4), -- raw text, URL and IP replaced, at most 200 chars
  http_status Nullable(UInt16) CODEC(LZ4),
  ms          Nullable(UInt32) CODEC(LZ4),       -- the time of the check; open: TCP connect start to upgrade (no DNS)
  dns_ms      Nullable(UInt32) CODEC(LZ4),       -- open: the phases; NULL when not reached or not used
  tcp_ms      Nullable(UInt32) CODEC(LZ4),
  tls_ms      Nullable(UInt32) CODEC(LZ4),
  upgrade_ms  Nullable(UInt32) CODEC(LZ4),
  family      Nullable(Enum8('v4' = 4, 'v6' = 6)) CODEC(LZ4),
  ip          Nullable(IPv6) CODEC(LZ4),         -- address used (v4 mapped)
  tcp_v4      Enum8('' = 0, 'ok' = 1, 'not-tried' = 2, 'timeout' = 3, 'port-closed' = 4,
                    'unreachable' = 5, 'monitor' = 6) CODEC(LZ4), -- open of the census: TCP outcome per family;
  tcp_v6      Enum8('' = 0, 'ok' = 1, 'not-tried' = 2, 'timeout' = 3, 'port-closed' = 4,
                    'unreachable' = 5, 'monitor' = 6) CODEC(LZ4), -- '' = no address of that family
  cdn         LowCardinality(String) CODEC(LZ4), -- open: provider when the address is in the CDN ranges; '' otherwise
  host_sockets UInt16 CODEC(LZ4),                -- open: sockets of this installation open to the host at the start
  retry_after LowCardinality(Nullable(String)) CODEC(LZ4), -- open, answer other than 101: kept headers, at most 64 chars
  cf_mitigated LowCardinality(Nullable(String)) CODEC(LZ4),
  via         LowCardinality(Nullable(String)) CODEC(LZ4),
  auth_challenge UInt8 CODEC(LZ4),               -- read: 1 when an AUTH challenge arrived; write: 1 when
                                                 -- the result is the answer after AUTH
  events      Nullable(UInt32) CODEC(LZ4),       -- read: events before EOSE; live: EVENT messages in the bucket
  last_at     Nullable(DateTime64(3)) CODEC(LZ4), -- live: last message or pong of the bucket (at = the first)
  doc         Nullable(FixedString(32)) CODEC(LZ4), -- nip11: sha256 of the raw body -> docs
  doc_norm    Nullable(FixedString(32)) CODEC(LZ4), -- nip11: hash without volatile fields (change detection)
  server      LowCardinality(Nullable(String)) CODEC(LZ4), -- http, and open with an answer other than 101
  a           Array(IPv4) CODEC(LZ4),            -- dns, sorted
  aaaa        Array(IPv6) CODEC(LZ4),
  cname       Nullable(String) CODEC(LZ4),
  ns          Array(String) CODEC(LZ4),
  ptr         Nullable(String) CODEC(LZ4),
  cert        Nullable(FixedString(32)) CODEC(LZ4), -- ssl: fingerprint -> certs
  verify      Enum8('' = 0, 'ok' = 1, 'expired' = 2, 'not-yet-valid' = 3, 'hostname' = 4,
                    'untrusted' = 5, 'self-signed' = 6, 'incomplete-chain' = 7, 'revoked' = 8,
                    'error' = 9) CODEC(LZ4),
  tls_version LowCardinality(Nullable(String)) CODEC(LZ4),
  ip_edition  LowCardinality(Nullable(String)) CODEC(LZ4), -- net, geo: edition of the address database -> ip_info
  probe_event Nullable(FixedString(32)) CODEC(LZ4), -- write, stored, retained: id of the probe event
  probe_age_s Nullable(UInt32) CODEC(LZ4),       -- retained: age of the previous probe event
  conformance Array(LowCardinality(String)) DEFAULT [] CODEC(LZ4), -- nip11: codes of the conformance rules, sorted
  rule_version UInt8 DEFAULT 0 CODEC(LZ4)        -- nip11: the version of those rules; 0 on other rows
) ENGINE = MergeTree
PARTITION BY toYYYYMM(at)
ORDER BY (type, written_by, host, relay_url_id, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- What each connection to a relay saw, and how the relay stood after it. How it stood at any moment is in the newest row
-- before that, up to its `until`; after that nobody looked. A row that an epoch sends twice merges.
CREATE TABLE IF NOT EXISTS relay_checks (
  relay_url_id UInt32 CODEC(LZ4),
  at         DateTime64(3) CODEC(LZ4),          -- when the connection was opened, or when live last heard the relay
  opened_for Enum8('check' = 1, 'reading' = 2, 'live' = 3) CODEC(LZ4), -- live: also a row for each hour in which it was heard
  answer     Enum8('online' = 1, 'auth_required' = 2, 'refuses' = 3, 'error' = 4, 'later' = 5, 'silent' = 6) CODEC(LZ4), -- error: its host answered, and not as a relay
  detail     LowCardinality(String) CODEC(LZ4), -- the word of NIP-01, the HTTP status, or where the connection failed
  text       String CODEC(ZSTD(3)),             -- what the relay wrote, URLs and addresses replaced
  state      Enum8('online' = 1, 'auth_required' = 2, 'refuses' = 3, 'no_answer' = 4, 'not_checked' = 5, 'error' = 6) CODEC(LZ4),
  since      DateTime64(3) CODEC(LZ4),
  until      DateTime64(3) CODEC(LZ4),          -- from here on not_checked, when no later row says more
  dns_ms     Nullable(UInt32) CODEC(LZ4),       -- the steps of the connection; NULL: not reached, or none was needed
  tcp_ms     Nullable(UInt32) CODEC(LZ4),
  tls_ms     Nullable(UInt32) CODEC(LZ4),
  upgrade_ms Nullable(UInt32) CODEC(LZ4),
  answer_ms  Nullable(UInt32) CODEC(LZ4),       -- from the first question to the first answer
  ip         Nullable(IPv6) CODEC(LZ4)          -- the address reached (v4 mapped); NULL through a proxy, and for a host of own_hosts
) ENGINE = ReplacingMergeTree PARTITION BY toYYYYMM(at, 'UTC') ORDER BY (relay_url_id, at, opened_for)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- What stays for days at a relay, a row for each value that was another one than the last: its document, certificate,
-- addresses, network, country and server. What stands now, and when it was last seen, is in `relay_fact` of PostgreSQL.
CREATE TABLE IF NOT EXISTS relay_facts (
  relay_url_id UInt32 CODEC(LZ4),
  name  LowCardinality(String) CODEC(LZ4),
  at    DateTime64(3) CODEC(LZ4),               -- when it was first seen so
  value String CODEC(ZSTD(3))                   -- JSON; the keys of each name are in core/src/relay_fact.rs. Over 16 KiB its size alone: {"too_long": bytes}
) ENGINE = ReplacingMergeTree ORDER BY (relay_url_id, name, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- What the checks of one UTC day say of a relay: the newest one of each kind, and the runs of the day, each once. The
-- relay list and the document of a relay read their last 30 days here and no row of checks, which has a hundred for each
-- of these (docs/spec/data.md#check-day). A view writes it at each insert, and a repair computes it again; maintain drops the old months.
CREATE TABLE IF NOT EXISTS check_day (
  day   Date   CODEC(LZ4),
  relay_url_id UInt32 CODEC(LZ4),
  -- the newest open or read of the census that ran, of two at one time the read; http_status 0: none
  last  SimpleAggregateFunction(max, Tuple(at DateTime64(3), type Int8, status String, reason String,
          http_status UInt16)) CODEC(ZSTD(3)),
  -- the newest open of the census that is ok or fail; ip ::: it reached no address
  address    SimpleAggregateFunction(max, Tuple(at DateTime64(3), ip IPv6, cdn String)) CODEC(ZSTD(3)),
  challenged SimpleAggregateFunction(max, DateTime64(3)) CODEC(LZ4),        -- the newest read with an AUTH challenge, also of collect
  -- the newest nip11 that ran; doc of zeros: it gave no document
  nip11 SimpleAggregateFunction(max, Tuple(at DateTime64(3), status String, doc FixedString(32))) CODEC(ZSTD(3)),
  write SimpleAggregateFunction(max, Tuple(at DateTime64(3), status String, reason String)) CODEC(ZSTD(3)), -- the newest that is ok or fail
  -- the stored and retained checks that say whether the relay gave the event of the write probe
  read_backs SimpleAggregateFunction(groupUniqArrayArray,
               Array(Tuple(at DateTime64(3), type String, event FixedString(32), found Bool))) CODEC(ZSTD(3)),
  -- the open and read checks of the census that ran; waits: the answer had a retry-after
  runs  SimpleAggregateFunction(groupUniqArrayArray,
          Array(Tuple(at DateTime64(3), type String, status String, reason String, http_status Nullable(UInt16),
                      waits Bool, challenged Bool, ms Nullable(UInt32)))) CODEC(ZSTD(3))
) ENGINE = AggregatingMergeTree PARTITION BY toYYYYMM(day) ORDER BY (day, relay_url_id)
SETTINGS index_granularity = 256, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE MATERIALIZED VIEW IF NOT EXISTS check_day_of_checks TO check_day SQL SECURITY NONE AS
SELECT toDate(at, 'UTC') AS day, relay_url_id,
       maxIf((at, toInt8(type), toString(status), toString(reason), ifNull(http_status, 0)), census) AS last,
       maxIf((at, ifNull(ip, toIPv6('::')), toString(cdn)), type = 'open' AND ended) AS address,
       maxIf(at, type = 'read' AND auth_challenge = 1) AS challenged,
       maxIf((at, toString(status), ifNull(doc, toFixedString('', 32))), type = 'nip11' AND written_by < 128 AND status != 'skip') AS nip11,
       maxIf((at, toString(status), toString(reason)), type = 'write' AND ended) AS write,
       groupUniqArrayIf((at, toString(type), assumeNotNull(probe_event), status = 'ok'),
                        type IN ('stored', 'retained') AND written_by < 128 AND probe_event IS NOT NULL
                          AND (status = 'ok' OR reason = 'missing')) AS read_backs,
       groupUniqArrayIf((at, toString(type), toString(status), toString(reason), http_status, retry_after IS NOT NULL,
                         auth_challenge = 1, ms), census) AS runs
FROM (SELECT *, written_by < 128 AND type IN ('open', 'read') AND status != 'skip' AS census,
             written_by < 128 AND status IN ('ok', 'fail') AS ended
      FROM checks WHERE relay_url_id != 0 AND type IN ('open', 'read', 'write', 'nip11', 'stored', 'retained')
                    AND (written_by < 128 OR auth_challenge = 1))
GROUP BY day, relay_url_id;

-- NIP-11 documents, once per content: checks.doc and relay_health_day.doc name a row. The row with the highest
-- rule_version wins, so the facts of newer rules replace those of older ones
CREATE TABLE IF NOT EXISTS docs (
  sha256       FixedString(32)  COMMENT 'SHA-256 of the raw body.' CODEC(LZ4),
  body         String           COMMENT 'The document as the relay sent it.' CODEC(ZSTD(9)),
  first_at     DateTime64(3)    COMMENT 'When the census first read this content.' CODEC(LZ4),
  facts        String DEFAULT '' COMMENT 'The fields that the census extracted, as a JSON object.' CODEC(ZSTD(3)),
  rule_version UInt8 DEFAULT 0  COMMENT 'Version of the conformance rules that made facts.' CODEC(LZ4)
) ENGINE = ReplacingMergeTree(rule_version) ORDER BY sha256
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- Leaf certificates, once per fingerprint: checks.cert and relay_latest.cert name a row
CREATE TABLE IF NOT EXISTS certs (
  fingerprint FixedString(32)        COMMENT 'SHA-256 of the certificate (DER).' CODEC(LZ4),
  der         String                 COMMENT 'The certificate, DER.' CODEC(ZSTD(9)),
  subject_cn  String                 COMMENT 'Common name of the subject; empty when it has none.' CODEC(LZ4),
  san         Array(String)          COMMENT 'Subject alternative names.' CODEC(LZ4),
  issuer_org  LowCardinality(String) COMMENT 'Organization of the issuer; empty when it has none.' CODEC(LZ4),
  issuer_cn   String                 COMMENT 'Common name of the issuer; empty when it has none.' CODEC(LZ4),
  not_before  DateTime               COMMENT 'Start of the validity.' CODEC(LZ4),
  not_after   DateTime               COMMENT 'End of the validity.' CODEC(LZ4),
  key_type    LowCardinality(String) COMMENT 'Type of the public key.' CODEC(LZ4)
) ENGINE = ReplacingMergeTree ORDER BY fingerprint
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- What one edition of the address database says of an address: checks.ip and checks.ip_edition name a row
CREATE TABLE IF NOT EXISTS ip_info (
  ip          IPv6                   COMMENT 'The address; an IPv4 address is mapped.' CODEC(LZ4),
  edition     LowCardinality(String) COMMENT 'Edition of the address database.' CODEC(LZ4),
  asn         Nullable(UInt32)       COMMENT 'Autonomous system number.' CODEC(LZ4),
  as_org      LowCardinality(String) COMMENT 'Organization of the autonomous system.' CODEC(LZ4),
  prefix      String                 COMMENT 'The announced prefix that holds the address.' CODEC(LZ4),
  country     FixedString(2)         COMMENT 'ISO 3166-1 alpha-2 country code.' CODEC(LZ4),
  lat         Nullable(Float32)      COMMENT 'Latitude of the location, degrees.' CODEC(LZ4),
  lon         Nullable(Float32)      COMMENT 'Longitude of the location, degrees.' CODEC(LZ4),
  accuracy_km Nullable(UInt16)       COMMENT 'Accuracy radius of the location, km.' CODEC(LZ4),
  cdn         LowCardinality(String) COMMENT 'Provider when the address is in config/cdn-ranges.txt; empty otherwise.' CODEC(LZ4)
) ENGINE = ReplacingMergeTree ORDER BY (ip, edition)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row per run of an alias test (docs/spec/census.md#alias-row); the registry keeps only the latest verdict
-- (docs/spec/data.md#alias-tests-key). A row that went again is there twice until a merge: read with FINAL or DISTINCT
CREATE TABLE IF NOT EXISTS alias_tests (
  relay_url_id   UInt32                 COMMENT 'The tested URL: relay_urls.id, or 0 for a candidate.' CODEC(LZ4),
  url            String                 COMMENT 'The tested address.' CODEC(LZ4),
  reference      UInt32                 COMMENT 'The URL that it is compared with: relay_urls.id.' CODEC(LZ4),
  at             DateTime64(3)          COMMENT 'Time of the test.' CODEC(LZ4),
  method         LowCardinality(String) COMMENT 'Method of the test: live-v1.' CODEC(LZ4),
  step           Enum8('none' = 0, 'random-path' = 1, 'document' = 2, 'content' = 3, 'one-document' = 4) COMMENT 'The step that gave the verdict; none: a result with no connection.' CODEC(LZ4),
  catch_all      Nullable(UInt8)        COMMENT '1: the endpoint answers on a path that cannot exist; NULL: no step 1, or no result of it.' CODEC(LZ4),
  doc_norm_relay Nullable(FixedString(32)) COMMENT 'doc_norm of the NIP-11 document of the tested address.' CODEC(LZ4),
  doc_norm_ref   Nullable(FixedString(32)) COMMENT 'doc_norm of the NIP-11 document of the reference.' CODEC(LZ4),
  n_relay        UInt16                 COMMENT 'Events that the tested address returned.' CODEC(LZ4),
  n_ref          UInt16                 COMMENT 'Events that the reference returned.' CODEC(LZ4),
  overlap        Float32                COMMENT 'Jaccard overlap of the two sets of ids.' CODEC(LZ4),
  access_relay   LowCardinality(String) COMMENT 'Access answer of the tested address: empty, auth, or the CLOSED prefix.' CODEC(LZ4),
  access_ref     LowCardinality(String) COMMENT 'Access answer of the reference: empty, auth, or the CLOSED prefix.' CODEC(LZ4),
  verdict        Enum8('alias' = 1, 'separate' = 2, 'inconclusive' = 3) COMMENT 'The verdict of this run.' CODEC(LZ4)
) ENGINE = ReplacingMergeTree
ORDER BY (reference, at, sipHash64(tuple(relay_url_id, url, method, step, catch_all, doc_norm_relay, doc_norm_ref, n_relay, n_ref,
                                         overlap, access_relay, access_ref, verdict)))
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- Latest check per relay (or host) and type, with the health word of the relay
CREATE TABLE IF NOT EXISTS relay_latest (
  host   UInt32,
  relay_url_id UInt32,
  type   Enum8('open' = 1, 'read' = 2, 'write' = 3, 'nip11' = 4, 'http' = 5,
               'dns' = 6, 'ssl' = 7, 'net' = 8, 'geo' = 9, 'stored' = 10, 'retained' = 11),
  port   UInt16,                             -- as checks.port: the ssl port; 0 otherwise
  at     DateTime64(3),
  status Enum8('ok' = 1, 'fail' = 2, 'skip' = 3, 'unknown' = 4),
  reason LowCardinality(String),
  ms     Nullable(UInt32),
  doc    Nullable(FixedString(32)),
  cert   Nullable(FixedString(32)),          -- ssl: fingerprint -> certs
  health Enum8('' = 0, 'up' = 1, 'down' = 2, 'unknown' = 3)
) ENGINE = ReplacingMergeTree(at)
ORDER BY (relay_url_id, host, type, port)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- Health of a relay per ended UTC day; written by maintain from checks and rounds
CREATE TABLE IF NOT EXISTS relay_health_day (
  relay_url_id UInt32          COMMENT 'The URL, as checks.relay_url_id.',
  day         Date             COMMENT 'The UTC day.',
  rounds      UInt16           COMMENT 'Rounds of the day that judged the relay: the sum of the five outcomes.',
  answered    UInt16           COMMENT 'Answered rounds of both writers.',
  limited     UInt16           COMMENT 'Rounds in which new connections failed while a socket delivered.',
  failed      UInt16           COMMENT 'Failed rounds.',
  refused     UInt16           COMMENT 'Refused rounds.',
  unknown     UInt16           COMMENT 'Rounds with status ok whose check of the relay is unknown.',
  open_ok     UInt16           COMMENT 'Open checks of the census with status ok.',
  read_ok     UInt16           COMMENT 'Read checks of the census with status ok.',
  write_ok    UInt16           COMMENT 'Write checks of the census with status ok.',
  open_p50_ms Nullable(UInt32) COMMENT 'Median time of the ok open checks, ms; NULL with none.',
  read_p50_ms Nullable(UInt32) COMMENT 'Median time of the ok read checks, ms; NULL with none.',
  state       Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'excluded' = 4) COMMENT 'State at the end of the day.',
  health      Enum8('' = 0, 'up' = 1, 'down' = 2, 'unknown' = 3) COMMENT 'Health at the end of the day.',
  doc         Nullable(FixedString(32)) COMMENT 'NIP-11 document at the end of the day: SHA-256 of the raw body, a row of docs.',
  doc_norm    Nullable(FixedString(32)) COMMENT 'Hash of the same document without its volatile fields.'
) ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(day)
ORDER BY (relay_url_id, day)
SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The rows of config/kinds.tsv, one per kind, ranges written out. migrate keeps them equal to the file of its build
-- (docs/spec/data.md#kind-registry), so a lost part comes back at the next start: no synced insert.
CREATE TABLE IF NOT EXISTS kinds (
  kind   UInt16                        COMMENT 'Event kind.',
  name   String                        COMMENT 'Name of the kind in its NIP, in lower case.',
  nip    LowCardinality(String)        COMMENT 'The NIP that defines the kind, such as 01 or B0; empty: none.',
  family LowCardinality(String)        COMMENT 'Group of the kind: profile, note, reaction, message, list, payment, relay, moderation, media, market, group, machine or other.',
  marks  Array(LowCardinality(String)) COMMENT 'encrypted: the storage group of that name; one_time_key: a fresh key signs each event, so it makes no author.'
) ENGINE = MergeTree ORDER BY kind
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- One row per computation of the ranking, kept for ever: never truncated, never built again, so a table of the record,
-- as rank is: a backup holds both. run comes from the PostgreSQL sequence rank_run
CREATE TABLE IF NOT EXISTS rank_runs (
  run          UInt32 COMMENT 'Number of the run; a larger one is newer.' CODEC(ZSTD(3)),
  as_of        UInt16 COMMENT 'The cut of the graph: an insert day.' CODEC(ZSTD(3)),
  started      DateTime64(3) COMMENT 'Start of the computation.' CODEC(ZSTD(3)),
  ended        DateTime64(3) COMMENT 'Its end; the latest replaces the others.' CODEC(ZSTD(3)),
  seeds        Array(FixedString(32)) COMMENT 'The seed keys, in byte order, none twice.' CODEC(ZSTD(3)),
  seeds_hash   FixedString(32) COMMENT 'SHA-256 of the seeds one after the other.' CODEC(ZSTD(3)),
  algorithm    UInt16 COMMENT '1: docs/spec/statistics.md#rank.' CODEC(ZSTD(3)),
  nodes        UInt32 COMMENT 'Keys of an edge and the seeds.' CODEC(ZSTD(3)),
  listed       UInt32 COMMENT 'Nodes whose follow list at the cut has known tags.' CODEC(ZSTD(3)),
  dangling     UInt32 COMMENT 'Nodes that follow nobody.' CODEC(ZSTD(3)),
  edges        UInt64 COMMENT 'Follows at the cut, without those of an author who was removed.' CODEC(ZSTD(3)),
  aged_lists   UInt32 COMMENT 'Listed nodes whose list is older than 365 days at the cut.' CODEC(ZSTD(3)),
  passes       UInt16 COMMENT 'Passes of the computation.' CODEC(ZSTD(3)),
  l1           Float64 COMMENT 'Change of the scores in the last pass.' CODEC(ZSTD(3)),
  converged    UInt8 COMMENT '0: the run stopped at its limit of passes and has no row in rank.' CODEC(ZSTD(3)),
  floor        UInt32 COMMENT 'Keys with a score above 1 / nodes.' CODEC(ZSTD(3)),
  max_score    Float64 COMMENT 'The largest score.' CODEC(ZSTD(3)),
  service_key  FixedString(32) COMMENT 'NIP-85 service key of the run; 32 zero bytes: publication is off.' CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree(ended) ORDER BY run
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The keys of the two newest converged runs, one partition each. No backup holds them, as a run makes them again; they are
-- synced, because the row in rank_runs says that they are whole. The keys above 1 / nodes come first: they are the ranking
-- that people read and that NIP-85 publishes, a hundredth of the graph, so a page of them reads no other key. Behind them
-- a key is found by its bytes in two ranges, and a node by the index, as the nodes follow the keys
CREATE TABLE IF NOT EXISTS rank (
  run            UInt32 COMMENT 'The run (rank_runs).' CODEC(ZSTD(3)),
  below          UInt8 COMMENT '1: the score is not above 1 / nodes; the others are the floor keys of rank_runs.' CODEC(ZSTD(3)),
  pubkey         FixedString(32) COMMENT 'The key.' CODEC(ZSTD(3)),
  node           UInt32 COMMENT 'Place of the key in byte order, from 0.' CODEC(ZSTD(3)),
  score          Float64 COMMENT 'Score of the key; the scores of a run sum to 1.' CODEC(ZSTD(3)),
  rank           UInt8 COMMENT 'The scaled rank, 0 to 100.' CODEC(ZSTD(3)),
  position       UInt32 COMMENT '1: the largest score; equal scores by key.' CODEC(ZSTD(3)),
  followers      UInt32 COMMENT 'Followers in the graph of the run.' CODEC(ZSTD(3)),
  first_ca       UInt64 COMMENT 'The columns of author_counts at the cut; 18446744073709551615: no event.' CODEC(ZSTD(3)),
  posts          UInt64 COMMENT 'Notes that are no reply.' CODEC(ZSTD(3)),
  replies        UInt64 COMMENT 'Replies.' CODEC(ZSTD(3)),
  reactions_recd UInt64 COMMENT 'Reactions of other authors.' CODEC(ZSTD(3)),
  reports_recd   UInt64 COMMENT 'Reports by other authors.' CODEC(ZSTD(3)),
  reports_sent   UInt64 COMMENT 'Reports of the key.' CODEC(ZSTD(3)),
  INDEX node node TYPE minmax GRANULARITY 1
) ENGINE = MergeTree PARTITION BY run ORDER BY (below, pubkey)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The graph of the two newest converged runs: serve walks the one of the newest from any key
CREATE TABLE IF NOT EXISTS rank_edges (
  run    UInt32 COMMENT 'The run (rank_runs).' CODEC(ZSTD(3)),
  source UInt32 COMMENT 'The follower: its node in rank.' CODEC(Delta, ZSTD(3)),
  target UInt32 COMMENT 'The followed key: its node in rank.' CODEC(Delta, ZSTD(3))
) ENGINE = MergeTree PARTITION BY run ORDER BY (source, target)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The counts: what the statistics show. A night looks at the events whose relays changed on one day, takes away what each
-- of them was in a result, and adds what it is now; so every result is a sum of signed rows, and a later night never
-- changes an earlier row. A count (a night, or a month again from nothing) writes its rows under a number of its own, and
-- only then a row here, which says for every result at once which numbers count. Rows under any other number are of a
-- count that stopped: nobody reads them. So a reader takes the rows WHERE number IN (SELECT number FROM counted_now), and
-- always their sum: a single row can be below 0. The counts are of the record, because what a rule took from it nobody can count
-- again, and divided by month, as the events are.
CREATE TABLE IF NOT EXISTS counted (
  number      UInt32 COMMENT 'Number of the count: the second of its start, or one above the last.' CODEC(ZSTD(3)),
  day         UInt16 COMMENT 'The last insert day that the results hold.' CODEC(ZSTD(3)),
  map         UInt32 COMMENT 'Version of relay_of_url by which the URLs are one relay.' CODEC(ZSTD(3)),
  removal     UInt64 COMMENT 'prune_log.id of the last removal that the results know; 0: none.' CODEC(ZSTD(3)),
  month       Nullable(UInt32) COMMENT 'The month that was counted from nothing, as a partition value; NULL: a night.' CODEC(ZSTD(3)),
  wrong       UInt64 COMMENT 'Of such a month: how many rows of the results it had to mend; 0: the nights were right.' CODEC(ZSTD(3)),
  numbers     Array(Tuple(number UInt32, day UInt16)) COMMENT 'The numbers that count from here on, each with its day: a sum up to an earlier day is the state of that day.' CODEC(ZSTD(3)),
  until       DateTime('UTC') DEFAULT toDateTime((toUInt64(day) + 1) * 86400) COMMENT 'The numbers are true up to this time: the end of the day, or, before the first day is closed, the start of the count.' CODEC(ZSTD(3)),
  sample      UInt8 DEFAULT 1 COMMENT 'group_month, copies_apart, events_on_lists and relays_for_most are of one event in so many; 1: of all.' CODEC(ZSTD(3)),
  ended       DateTime64(3) COMMENT 'End of the count.' CODEC(ZSTD(3))
) ENGINE = MergeTree ORDER BY number
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The copies that a removal took, as they were, until a night has taken them out of the counts
CREATE TABLE IF NOT EXISTS removed_copies (
  removal       UInt64 COMMENT 'prune_log.id.' CODEC(ZSTD(3)),
  created_at    UInt64 COMMENT 'The columns of copy_changes.' CODEC(Delta, ZSTD(3)),
  id            FixedString(32) CODEC(ZSTD(3)),
  relay_url_id  UInt32 CODEC(ZSTD(3)),
  change_number UInt16 CODEC(ZSTD(3)),
  method        Enum8('live' = 1, 'req' = 2, 'neg' = 3, 'import' = 4) CODEC(ZSTD(3)),
  with_auth     Bool CODEC(ZSTD(3)),
  import_id     UInt16 CODEC(ZSTD(3)),
  insert_day    SimpleAggregateFunction(min, UInt16) CODEC(ZSTD(3)),
  noticed_at    SimpleAggregateFunction(min, DateTime64(3)) CODEC(ZSTD(3)),
  kind          SimpleAggregateFunction(any, UInt16) CODEC(ZSTD(3))
) ENGINE = AggregatingMergeTree
-- as copy_changes
PARTITION BY multiIf(kind IN (0, 3, 5, 62, 10002), 2, created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (created_at, id, relay_url_id, change_number, method, with_auth, import_id, removal) PRIMARY KEY (created_at, id)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS copies_per_event (
  month  UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  kind   UInt16 COMMENT 'Event kind.' CODEC(ZSTD(3)),
  by     Enum8('ever' = 1, 'now' = 2) COMMENT 'ever: the relays that ever had the event; now: those that still have it. Each event stands in both: never a sum over the two.' CODEC(ZSTD(3)),
  relays UInt32 COMMENT 'On so many relays.' CODEC(ZSTD(3)),
  number UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events Int64 COMMENT 'Events; below 0 what the count took away.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(events) PARTITION BY month ORDER BY (month, kind, by, relays, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS relay_day (
  relay_id  UInt32 COMMENT 'The relay: the number of its main URL.' CODEC(ZSTD(3)),
  versioned Bool COMMENT 'Of a kind of which only the newest version counts.' CODEC(ZSTD(3)),
  month     UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  day       UInt16 COMMENT 'Day of created_at, from 1970-01-01; every later time is the day 49710.' CODEC(ZSTD(3)),
  number    UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events    Int64 COMMENT 'Events that the relay ever had; below 0 what the count took away.' CODEC(ZSTD(3)),
  held      Int64 COMMENT 'Those that it still has.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((events, held)) PARTITION BY month ORDER BY (relay_id, versioned, month, day, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS relay_kind_month (
  relay_id UInt32 COMMENT 'The relay: the number of its main URL.' CODEC(ZSTD(3)),
  month    UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  kind     UInt16 COMMENT 'Event kind.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events   Int64 COMMENT 'Events that the relay ever had; below 0 what the count took away.' CODEC(ZSTD(3)),
  held     Int64 COMMENT 'Those that it still has.' CODEC(ZSTD(3)),
  open     Int64 COMMENT 'Those that it ever gave without a login.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((events, held, open)) PARTITION BY month ORDER BY (relay_id, month, kind, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS events_in_common (
  month    UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  relay_id UInt32 COMMENT 'The relay of the two with the lower number.' CODEC(ZSTD(3)),
  other    UInt32 COMMENT 'The other one.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events   Int64 COMMENT 'Events that both ever had; below 0 what the count took away.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(events) PARTITION BY month ORDER BY (month, relay_id, other, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS relay_others_month (
  relay_id UInt32 COMMENT 'The relay: the number of its main URL.' CODEC(ZSTD(3)),
  month    UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  others   UInt32 COMMENT 'So many other relays ever had the event, whether or not they still have it; 0: no other relay ever had it.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events   Int64 COMMENT 'Events of the relay on so many others; below 0 what the count took away.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(events) PARTITION BY month ORDER BY (relay_id, month, others, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS delay_day (
  month   UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  day     UInt16 COMMENT 'Day of created_at, from 1970-01-01; every later time is the day 49710.' CODEC(ZSTD(3)),
  kind    UInt16 COMMENT 'Event kind.' CODEC(ZSTD(3)),
  nth     UInt8 COMMENT 'To the first relay, the second or the fifth: never a sum over them.' CODEC(ZSTD(3)),
  at_most UInt32 COMMENT 'The time in milliseconds is at most this, and more than the step before; 0: before the time in the event; 4294967295: more than a day.' CODEC(ZSTD(3)),
  number  UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events  Int64 COMMENT 'Events that came live; below 0 what the count took away.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(events) PARTITION BY month ORDER BY (month, day, kind, nth, at_most, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS first_relay_day (
  month    UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  day      UInt16 COMMENT 'Day of created_at, from 1970-01-01; every later time is the day 49710.' CODEC(ZSTD(3)),
  relay_id UInt32 COMMENT 'The relay that gave them first, as in relay_day.' CODEC(ZSTD(3)),
  at_most  UInt32 COMMENT 'The time in milliseconds is at most this, and more than the step before; 0: before the time in the event; 4294967295: more than a day.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events   Int64 COMMENT 'Events that came live; below 0 what the count took away.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(events) PARTITION BY month ORDER BY (month, day, relay_id, at_most, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The results that are made from the events themselves
CREATE TABLE IF NOT EXISTS kind_hour (
  month  UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  kind   UInt16 COMMENT 'Event kind.' CODEC(ZSTD(3)),
  day    UInt16 COMMENT 'Day of created_at, from 1970-01-01; every later time is the day 49710.' CODEC(ZSTD(3)),
  hour   UInt8 COMMENT 'Hour of created_at, UTC.' CODEC(ZSTD(3)),
  number UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events Int64 COMMENT 'Events; below 0 what the count took away.' CODEC(ZSTD(3)),
  bytes  Int64 COMMENT 'Bytes of their text.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((events, bytes)) PARTITION BY month ORDER BY (month, kind, day, hour, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS facet_month (
  month  UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  facet  Enum8('length' = 1, 'note' = 2, 'report' = 3) COMMENT 'length: of the text; note: what an event of kind 1 is; report: what one of kind 1984 says.' CODEC(ZSTD(3)),
  kind   UInt16 COMMENT 'Event kind.' CODEC(ZSTD(3)),
  value  String COMMENT 'length: the number of bits of the bytes of the text, 0 for none; note: note, reply or quote; report: its word.' CODEC(ZSTD(3)),
  number UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events Int64 COMMENT 'Events; below 0 what the count took away.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(events) PARTITION BY month ORDER BY (month, facet, kind, value, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS tag_month (
  month  UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  tag    String COMMENT 'Name of the tag, its first 64 characters.' CODEC(ZSTD(3)),
  kind   UInt16 COMMENT 'Event kind.' CODEC(ZSTD(3)),
  number UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events Int64 COMMENT 'Events with such a tag; below 0 what the count took away.' CODEC(ZSTD(3)),
  tags   Int64 COMMENT 'Such tags in them.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((events, tags)) PARTITION BY month ORDER BY (month, tag, kind, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS pubkey_day (
  month   UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  pubkey8 FixedString(8) COMMENT 'The first 8 bytes of the pubkey.' CODEC(ZSTD(3)),
  day     UInt16 COMMENT 'Day of created_at, from 1970-01-01; every later time is the day 49710.' CODEC(ZSTD(3)),
  kind    UInt16 COMMENT 'Event kind.' CODEC(ZSTD(3)),
  number  UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events  Int64 COMMENT 'Events that it signed; below 0 what the count took away.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(events) PARTITION BY month ORDER BY (month, pubkey8, day, kind, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS zap_day (
  month    UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  day      UInt16 COMMENT 'Day of created_at, from 1970-01-01; every later time is the day 49710.' CODEC(ZSTD(3)),
  service  FixedString(32) COMMENT 'The pubkey that signed the receipts.' CODEC(ZSTD(3)),
  target   Enum8('event' = 1, 'address' = 2, 'pubkey' = 3) COMMENT 'What was zapped: pubkey: no event of it.' CODEC(ZSTD(3)),
  at_most  UInt32 COMMENT 'The amount in sats is at most this, and more than the step before: 21, 100, 1,000, 10,000, 100,000, 1,000,000; 4294967295: more; 0: the invoice states none. The largest ones are seldom true.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  receipts Int64 COMMENT 'Receipts; below 0 what the count took away.' CODEC(ZSTD(3)),
  msat     Int128 COMMENT 'Their amounts together, in millisats. A receipt may state 21,000,000 BTC, and five such are more than Int64 holds.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((receipts, msat)) PARTITION BY month ORDER BY (month, day, service, target, at_most, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS zap_pubkey_month (
  month    UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  pubkey8  FixedString(8) COMMENT 'The first 8 bytes of the pubkey.' CODEC(ZSTD(3)),
  side     Enum8('received' = 1, 'paid' = 2) COMMENT 'What the pubkey did.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  receipts Int64 COMMENT 'Receipts that name it; below 0 what the count took away.' CODEC(ZSTD(3)),
  msat     Int128 COMMENT 'Their amounts together, in millisats. A receipt may state 21,000,000 BTC, and five such are more than Int64 holds.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((receipts, msat)) PARTITION BY month ORDER BY (month, pubkey8, side, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The results that are made from pubkey_day: no pubkey of one_time_kinds is in them
CREATE TABLE IF NOT EXISTS pubkey_volume (
  month   UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  kind    Int32 COMMENT 'Event kind; -1: any, so never a sum over the kinds.' CODEC(ZSTD(3)),
  step    UInt16 COMMENT 'So many events n: floor(4 * log2(n)).' CODEC(ZSTD(3)),
  number  UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  pubkeys Int64 COMMENT 'Pubkeys that signed so many in the month; below 0 what the count took away.' CODEC(ZSTD(3)),
  events  Int64 COMMENT 'What these signed together.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((pubkeys, events)) PARTITION BY month ORDER BY (month, kind, step, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS pubkey_cohort (
  month        UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  first        UInt32 COMMENT 'Month of the first event of the pubkey.' CODEC(ZSTD(3)),
  month_before Bool COMMENT 'It signed an event in the month before, too.' CODEC(ZSTD(3)),
  number       UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  pubkeys      Int64 COMMENT 'Pubkeys that signed an event in the month; below 0 what the count took away.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(pubkeys) PARTITION BY month ORDER BY (month, first, month_before, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS pubkey_life (
  month   UInt32 COMMENT 'Month of the last event, as a partition value.' CODEC(ZSTD(3)),
  last    UInt16 COMMENT 'Day of the last event of the pubkey.' CODEC(ZSTD(3)),
  life    UInt8 COMMENT 'The number of bits of the days from its first event to that one.' CODEC(ZSTD(3)),
  signed  UInt8 COMMENT 'The number of bits of the events that it signed.' CODEC(ZSTD(3)),
  number  UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  pubkeys Int64 COMMENT 'Pubkeys; below 0 what the count took away.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(pubkeys) PARTITION BY month ORDER BY (month, last, life, signed, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The results of the 30 days up to the day of the count, all made new each time
CREATE TABLE IF NOT EXISTS pubkeys_30_days (
  month   UInt32 COMMENT 'Month of the day of the count, as a partition value: the state of a day is the sum in its month up to that day.' CODEC(ZSTD(3)),
  kind    Int32 COMMENT 'Event kind; -1: any, so never a sum over the kinds.' CODEC(ZSTD(3)),
  step    UInt16 COMMENT 'So many events n: floor(4 * log2(n)).' CODEC(ZSTD(3)),
  number  UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  pubkeys Int64 COMMENT 'Pubkeys that signed so many; below 0 what the count took away.' CODEC(ZSTD(3)),
  events  Int64 COMMENT 'What these signed together.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((pubkeys, events)) PARTITION BY month ORDER BY (month, kind, step, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS tag_30_days (
  month      UInt32 COMMENT 'Month of the day of the count, as a partition value: the state of a day is the sum in its month up to that day.' CODEC(ZSTD(3)),
  tag        String COMMENT 'Name of the tag, its first 64 characters.' CODEC(ZSTD(3)),
  number     UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events     Int64 COMMENT 'Events with such a tag, about; below 0 what the count took away.' CODEC(ZSTD(3)),
  pubkeys    Int64 COMMENT 'Pubkeys that signed them, about.' CODEC(ZSTD(3)),
  tag_values Int64 COMMENT 'Different values, about.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((events, pubkeys, tag_values)) PARTITION BY month ORDER BY (month, tag, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS tag_value_30_days (
  month   UInt32 COMMENT 'Month of the day of the count, as a partition value: the state of a day is the sum in its month up to that day.' CODEC(ZSTD(3)),
  tag     String COMMENT 'Name of the tag; empty: a host of files, of the tags imeta and url.' CODEC(ZSTD(3)),
  value   String COMMENT 'One of the 1,000 values of the tag with the most pubkeys.' CODEC(ZSTD(3)),
  number  UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events  Int64 COMMENT 'Events with it; below 0 what the count took away.' CODEC(ZSTD(3)),
  pubkeys Int64 COMMENT 'Pubkeys that signed them.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((events, pubkeys)) PARTITION BY month ORDER BY (month, tag, value, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS cited_day (
  month     UInt32 COMMENT 'Month of created_at, as a partition value.' CODEC(ZSTD(3)),
  day       UInt16 COMMENT 'Day of created_at, from 1970-01-01; every later time is the day 49710.' CODEC(ZSTD(3)),
  event_id  FixedString(32) COMMENT 'The event that was cited.' CODEC(ZSTD(3)),
  number    UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  pubkeys   Int64 COMMENT 'Pubkeys that cited it on that day, each once; below 0 what the count took away.' CODEC(ZSTD(3)),
  replies   Int64 COMMENT 'Pubkeys with a reply.' CODEC(ZSTD(3)),
  reactions Int64 COMMENT 'Pubkeys with a reaction.' CODEC(ZSTD(3)),
  reposts   Int64 COMMENT 'Pubkeys with a repost.' CODEC(ZSTD(3)),
  quotes    Int64 COMMENT 'Pubkeys with a quote.' CODEC(ZSTD(3)),
  zaps      Int64 COMMENT 'Pubkeys that paid a zap.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((pubkeys, replies, reactions, reposts, quotes, zaps)) PARTITION BY month ORDER BY (month, day, event_id, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- What is made from a sample, or from the state of the day: each count says it anew, and takes away what it said of that month before

CREATE TABLE IF NOT EXISTS relays_for_most (
  month    UInt32 COMMENT 'The last full month on the day of the count.' CODEC(ZSTD(3)),
  place    UInt16 COMMENT '0: the online relay with the most events of the month; then each time the one that adds the most.' CODEC(ZSTD(3)),
  relay_id UInt32 COMMENT 'The relay: the number of its main URL.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events   Int64 COMMENT 'Events of the sample that it adds to those of the places before; all places together have every event on an online relay.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(events) PARTITION BY month ORDER BY (month, place, relay_id, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS group_month (
  month    UInt32 COMMENT 'The last full month on the day of the count.' CODEC(ZSTD(3)),
  property LowCardinality(String) COMMENT 'company, as_number, country, software, operator; empty: every event of the sample.' CODEC(ZSTD(3)),
  value    String COMMENT 'The group: the name of the company, the software in lower case without its version, the pubkey in hex.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events   Int64 COMMENT 'Events of the sample on a relay of the group.' CODEC(ZSTD(3)),
  alone    Int64 COMMENT 'Those on no relay outside it. A relay of which the property is not known is outside.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((events, alone)) PARTITION BY month ORDER BY (month, property, value, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS copies_apart (
  month  UInt32 COMMENT 'The last full month on the day of the count.' CODEC(ZSTD(3)),
  copies UInt32 COMMENT 'Relays that have the event; relays that have nearly the same count as one.' CODEC(ZSTD(3)),
  number UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events Int64 COMMENT 'Events of the sample with so many.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(events) PARTITION BY month ORDER BY (month, copies, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS events_on_lists (
  month    UInt32 COMMENT 'Month of the counted day; the events are those of the 30 days up to it.' CODEC(ZSTD(3)),
  relay_id UInt32 COMMENT 'The relay; 0: any that the list names for writing.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  events   Int64 COMMENT 'Events of the sample whose pubkey names the relay for writing.' CODEC(ZSTD(3)),
  found    Int64 COMMENT 'Those found there.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((events, found)) PARTITION BY month ORDER BY (month, relay_id, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS relay_lists (
  month    UInt32 COMMENT 'Month of the counted day.' CODEC(ZSTD(3)),
  relay_id UInt32 COMMENT 'The relay that the lists name; 0: the row is of the lists with so many relays; 4294967295: relays that are not known here.' CODEC(ZSTD(3)),
  relays   UInt32 COMMENT 'Relays in the list; 0 in the row of a relay.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  pubkeys  Int64 COMMENT 'Pubkeys with such a newest list.' CODEC(ZSTD(3)),
  writes   Int64 COMMENT 'Those that name the relay for writing, or one or more for writing.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((pubkeys, writes)) PARTITION BY month ORDER BY (month, relay_id, relays, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS pubkey_followers (
  month   UInt32 COMMENT 'Month of the counted day.' CODEC(ZSTD(3)),
  step    UInt16 COMMENT 'So many followers n: floor(4 * log2(n)).' CODEC(ZSTD(3)),
  number  UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  pubkeys Int64 COMMENT 'Pubkeys with so many.' CODEC(ZSTD(3)),
  follows Int64 COMMENT 'Their followers together.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((pubkeys, follows)) PARTITION BY month ORDER BY (month, step, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS lost_30_days (
  month    UInt32 COMMENT 'Month of the counted day.' CODEC(ZSTD(3)),
  relay_id UInt32 COMMENT 'The relay: the number of its main URL.' CODEC(ZSTD(3)),
  kind     UInt16 COMMENT 'Event kind.' CODEC(ZSTD(3)),
  why      LowCardinality(String) COMMENT 'any: each copy that is not found any more, once. newer_version, deletion_requested, expired, older_than_the_relay: what else is known of it. found_again: a copy that came back.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  copies   Int64 COMMENT 'Copies for which this was noticed in the 30 days.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree(copies) PARTITION BY month ORDER BY (month, relay_id, kind, why, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS deletion_day (
  month    UInt32 COMMENT 'Month of created_at of the named event, as a partition value.' CODEC(ZSTD(3)),
  day      UInt16 COMMENT 'The insert day on which the relay had the request.' CODEC(ZSTD(3)),
  kind     UInt16 COMMENT 'Kind of the named event.' CODEC(ZSTD(3)),
  relay_id UInt32 COMMENT 'The relay: the number of its main URL.' CODEC(ZSTD(3)),
  number   UInt32 COMMENT 'counted.number.' CODEC(ZSTD(3)),
  copies   Int64 COMMENT 'Named events that it had on that day.' CODEC(ZSTD(3)),
  held     Int64 COMMENT 'Those that it still had 30 days later.' CODEC(ZSTD(3))
) ENGINE = SummingMergeTree((copies, held)) PARTITION BY month ORDER BY (month, day, kind, relay_id, number)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';
