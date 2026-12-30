-- online
-- The tables of ClickHouse and what writes a row by itself (docs/spec/data.md#fold): the record and its locators, the relay
-- map, the census record, the logs of what was shown, and the materialized views. The tables that maintain can count again
-- are in statistics.sql, and all that keeps no row (views, users, rights, limits) is in views.sql: migrate runs both after
-- this file.
-- Until the tag 1.0.0 a schema change edits this file in place, with the DDL of docs/spec/: no second file, and no ALTER
-- TABLE, DROP or RENAME. migrate refuses a database that other statements of this file made; a comment is no statement, so
-- it changes nothing (docs/spec/data.md#migrations).
-- A table name has no database: migrate runs each statement in the database of its engine URL (bigbrotr in an
-- installation, t_<unix>_<random> in a test).
-- Each statement is safe to run again: ClickHouse has no transaction, so a migrate that stopped half way runs the
-- whole file again on its next start.

-- The record: events, sightings, sessions, relays, config_log, and the locators id_index and tags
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
  ins         UInt16               CODEC(ZSTD(3)),   -- insert day of the first body row of this id
  lowered     UInt8 DEFAULT 0      CODEC(ZSTD(1)),   -- 1: a marked event, kept at this level for good
  ver         UInt32 MATERIALIZED if(lowered = 1, 16777216 + 65536 * (255 - toUInt8(level)), 65536 * toUInt8(level))
                                  + (65535 - ins) CODEC(ZSTD(1)),
  search_text String MATERIALIZED '' CODEC(ZSTD(3)), -- content of the kinds of the search, '' of the others: maintain
                                                     -- sets the expression, and a comment with the kinds (docs/spec/config.md#search)
  INDEX ins_mm ins TYPE minmax GRANULARITY 1,
  INDEX created_at_mm created_at TYPE minmax GRANULARITY 1,  -- a read of new events by key skips the older parts
  -- the tokens of analyzer v1 (docs/spec/api.md#search), the text of analyzer::v1::SQL
  INDEX search_text search_text TYPE text(tokenizer = 'splitByNonAlpha', preprocessor =
    replaceRegexpAll(replaceRegexpAll(concat(' ', replaceAll(lowerUTF8(normalizeUTF8NFKC(toValidUTF8(search_text))), 'ς', 'σ')), '([\\p{Han}\\p{Hiragana}\\p{Katakana}\\x{A9}\\x{AE}\\x{203C}\\x{2049}\\x{2122}\\x{2139}\\x{2194}-\\x{2199}\\x{21A9}-\\x{21AA}\\x{231A}-\\x{231B}\\x{2328}\\x{2388}\\x{23CF}\\x{23E9}-\\x{23F3}\\x{23F8}-\\x{23FA}\\x{24C2}\\x{25AA}-\\x{25AB}\\x{25B6}\\x{25C0}\\x{25FB}-\\x{25FE}\\x{2600}-\\x{2605}\\x{2607}-\\x{2612}\\x{2614}-\\x{2685}\\x{2690}-\\x{2705}\\x{2708}-\\x{2712}\\x{2714}\\x{2716}\\x{271D}\\x{2721}\\x{2728}\\x{2733}-\\x{2734}\\x{2744}\\x{2747}\\x{274C}\\x{274E}\\x{2753}-\\x{2755}\\x{2757}\\x{2763}-\\x{2767}\\x{2795}-\\x{2797}\\x{27A1}\\x{27B0}\\x{27BF}\\x{2934}-\\x{2935}\\x{2B05}-\\x{2B07}\\x{2B1B}-\\x{2B1C}\\x{2B50}\\x{2B55}\\x{3030}\\x{303D}\\x{3297}\\x{3299}\\x{1F000}-\\x{1F0FF}\\x{1F10D}-\\x{1F10F}\\x{1F12F}\\x{1F16C}-\\x{1F171}\\x{1F17E}-\\x{1F17F}\\x{1F18E}\\x{1F191}-\\x{1F19A}\\x{1F1AD}-\\x{1F1E5}\\x{1F201}-\\x{1F20F}\\x{1F21A}\\x{1F22F}\\x{1F232}-\\x{1F23A}\\x{1F23C}-\\x{1F23F}\\x{1F249}-\\x{1F3FA}\\x{1F400}-\\x{1F53D}\\x{1F546}-\\x{1F64F}\\x{1F680}-\\x{1F6FF}\\x{1F774}-\\x{1F77F}\\x{1F7D5}-\\x{1F7FF}\\x{1F80C}-\\x{1F80F}\\x{1F848}-\\x{1F84F}\\x{1F85A}-\\x{1F85F}\\x{1F888}-\\x{1F88F}\\x{1F8AE}-\\x{1F8FF}\\x{1F90C}-\\x{1F93A}\\x{1F93C}-\\x{1F945}\\x{1F947}-\\x{1FAFF}\\x{1FC00}-\\x{1FFFD}\\x{FE00}-\\x{FE0F}\\x{E0100}-\\x{E01EF}])', ' \\1 '), '[^\\p{L}\\p{M}\\p{N}\\x{A9}\\x{AE}\\x{203C}\\x{2049}\\x{2122}\\x{2139}\\x{2194}-\\x{2199}\\x{21A9}-\\x{21AA}\\x{231A}-\\x{231B}\\x{2328}\\x{2388}\\x{23CF}\\x{23E9}-\\x{23F3}\\x{23F8}-\\x{23FA}\\x{24C2}\\x{25AA}-\\x{25AB}\\x{25B6}\\x{25C0}\\x{25FB}-\\x{25FE}\\x{2600}-\\x{2605}\\x{2607}-\\x{2612}\\x{2614}-\\x{2685}\\x{2690}-\\x{2705}\\x{2708}-\\x{2712}\\x{2714}\\x{2716}\\x{271D}\\x{2721}\\x{2728}\\x{2733}-\\x{2734}\\x{2744}\\x{2747}\\x{274C}\\x{274E}\\x{2753}-\\x{2755}\\x{2757}\\x{2763}-\\x{2767}\\x{2795}-\\x{2797}\\x{27A1}\\x{27B0}\\x{27BF}\\x{2934}-\\x{2935}\\x{2B05}-\\x{2B07}\\x{2B1B}-\\x{2B1C}\\x{2B50}\\x{2B55}\\x{3030}\\x{303D}\\x{3297}\\x{3299}\\x{1F000}-\\x{1F0FF}\\x{1F10D}-\\x{1F10F}\\x{1F12F}\\x{1F16C}-\\x{1F171}\\x{1F17E}-\\x{1F17F}\\x{1F18E}\\x{1F191}-\\x{1F19A}\\x{1F1AD}-\\x{1F1E5}\\x{1F201}-\\x{1F20F}\\x{1F21A}\\x{1F22F}\\x{1F232}-\\x{1F23A}\\x{1F23C}-\\x{1F23F}\\x{1F249}-\\x{1F3FA}\\x{1F400}-\\x{1F53D}\\x{1F546}-\\x{1F64F}\\x{1F680}-\\x{1F6FF}\\x{1F774}-\\x{1F77F}\\x{1F7D5}-\\x{1F7FF}\\x{1F80C}-\\x{1F80F}\\x{1F848}-\\x{1F84F}\\x{1F85A}-\\x{1F85F}\\x{1F888}-\\x{1F88F}\\x{1F8AE}-\\x{1F8FF}\\x{1F90C}-\\x{1F93A}\\x{1F93C}-\\x{1F945}\\x{1F947}-\\x{1FAFF}\\x{1FC00}-\\x{1FFFD}]+\\p{M}*', ' '))
) ENGINE = ReplacingMergeTree(ver)
PARTITION BY multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (kind, pubkey, created_at, id)
SETTINGS index_granularity = 256, min_compress_block_size = 16384,  -- a read by key opens a granule for each event
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         min_age_to_force_merge_seconds = 2592000, min_age_to_force_merge_on_partition_only = 1,
         enable_max_bytes_limit_for_min_age_to_force_merge = 1,  -- the forced merge keeps the 150 GiB limit
         min_free_disk_bytes_to_perform_insert = 0,  -- maintain sets it from disk_free_min, in steps
         exclude_materialize_skip_indexes_on_merge = 'search_text',  -- until maintain turns search on (docs/spec/config.md#search)
         text_index_max_memory_usage_before_flush = 268435456,  -- 256 MiB
         storage_policy = 'record';

CREATE TABLE IF NOT EXISTS sightings (
  created_at UInt64          CODEC(Delta, ZSTD(3)),
  id         FixedString(32) CODEC(ZSTD(3)),        -- the rows of one id are adjacent: it compresses
  relay      UInt32          CODEC(Delta, ZSTD(3)), -- registry id of the address that produced the row
  method     Enum8('live' = 1, 'req' = 2, 'neg' = 3, 'import' = 4,
                   'live_auth' = 5, 'req_auth' = 6, 'neg_auth' = 7) CODEC(ZSTD(1)),
  src        UInt16          CODEC(ZSTD(1)),        -- 0: this installation; N: imports.id
  first_seen SimpleAggregateFunction(min, DateTime64(3)) CODEC(ZSTD(3)),
  ins        SimpleAggregateFunction(min, UInt16)        CODEC(ZSTD(1)),
  kind       SimpleAggregateFunction(any, UInt16)        CODEC(ZSTD(1)),
  INDEX ins_mm ins TYPE minmax GRANULARITY 1,
  INDEX relay_set relay TYPE set(0) GRANULARITY 1       -- a read of one relay skips the granules without it
) ENGINE = AggregatingMergeTree
PARTITION BY multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (created_at, id, relay, method, src)
PRIMARY KEY (created_at, id)
SETTINGS index_granularity = 2048,           -- collect asks for the relays of single ids
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         min_age_to_force_merge_seconds = 2592000, min_age_to_force_merge_on_partition_only = 1,
         enable_max_bytes_limit_for_min_age_to_force_merge = 1,
         min_free_disk_bytes_to_perform_insert = 0,  -- maintain sets it from disk_free_min, in steps
         storage_policy = 'record';

-- A session has a row at its open and one at its end, which replaces it: only when both have the same `started`, as the
-- month of it is in the key (docs/spec/data.md#sessions-key).
CREATE TABLE IF NOT EXISTS sessions (
  id      UInt64 CODEC(LZ4),                        -- PostgreSQL sequence session_id, never reused
  relay   UInt32 CODEC(LZ4),
  access  Enum8('anon' = 1, 'auth' = 2) CODEC(LZ4),
  method  Enum8('live' = 1, 'req' = 2, 'neg' = 3) CODEC(LZ4),
  filter  String CODEC(ZSTD(3)),                    -- the filter as JSON, with the kinds the config skips (or keeps)
  t_from  UInt64 CODEC(LZ4),                        -- created_at window, req and neg
  t_to    UInt64 CODEC(LZ4),
  started DateTime64(3) CODEC(LZ4),                 -- arrival window, live
  ended   DateTime64(3) CODEC(LZ4),
  ins     UInt16 DEFAULT toUInt16(toDate(ended, 'UTC')) CODEC(LZ4), -- insert day of the row: that of the epoch that wrote it
  found   UInt64 CODEC(LZ4),                        -- copies or ids found
  missing UInt64 CODEC(LZ4),                        -- ids announced and never served
  remote_ids UInt64 CODEC(LZ4),                     -- neg: size of the relay's set for the finished pieces; 0 for req and live
  bytes    UInt64 CODEC(LZ4),                       -- bytes received in the session
  messages UInt64 CODEC(LZ4),                       -- relay messages received
  pages    UInt32 CODEC(LZ4),                       -- REQ pages or NEG-MSG rounds
  rejected Map(LowCardinality(String), UInt32) CODEC(LZ4), -- copies not stored, by reason
  unserved Array(FixedString(32)) CODEC(ZSTD(3)),   -- up to 100 ids announced and never served (neg)
  tls     Enum8('none' = 0, 'verified' = 1) CODEC(LZ4), -- ws, or wss with a valid chain
  status  Enum8('open' = 0, 'ok' = 1, 'interrupted' = 2, 'saturated' = 3, 'refused_auth' = 4,
                'refused_size' = 5, 'refused_age' = 6, 'refused' = 7, 'violation' = 8,
                'no_credit' = 9, 'inconsistent' = 10) CODEC(LZ4),
  compared UInt64 DEFAULT 0 CODEC(LZ4),             -- ok audit: ids of the local set compared; 0 for every other session
  missing_known UInt64 DEFAULT 0 CODEC(LZ4),        -- req: known ids of the walked stretches that the walk did not return (v0.3)
  -- the window that the filter asked, both ends included; from 1 to 0 when it has no until: the req session of a live REQ
  asked_from UInt64 MATERIALIZED if(JSONHas(filter, 'until'), JSONExtractUInt(filter, 'since'), 1) CODEC(LZ4),
  asked_to   UInt64 MATERIALIZED JSONExtractUInt(filter, 'until') CODEC(LZ4),
  INDEX ended_mm ended TYPE minmax GRANULARITY 1,
  INDEX ins_mm ins TYPE minmax GRANULARITY 1
) ENGINE = ReplacingMergeTree(ended)
ORDER BY (toYYYYMM(started, 'UTC'), relay, method, id)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row per ok audit (a neg session over a month that history covered) that found a horizon. The key is the whole row, so
-- only equal ones merge, and a new column goes into the hash (docs/spec/data.md#retention-key): read with FINAL
CREATE TABLE IF NOT EXISTS retention (
  relay   UInt32         COMMENT 'The address audited, as sessions.relay.' CODEC(ZSTD(3)),
  at      DateTime64(3)  COMMENT 'Start of the session.' CODEC(ZSTD(3)),
  ended   DateTime64(3)  DEFAULT at COMMENT 'End of the session.' CODEC(ZSTD(3)),
  session UInt64         COMMENT 'sessions.id of the audit session.' CODEC(ZSTD(3)),
  access  Enum8('anon' = 1, 'auth' = 2) COMMENT 'Access of the session.' CODEC(LZ4),
  t_from  UInt64         COMMENT 'Start of the audited window.' CODEC(ZSTD(3)),
  t_min   UInt64         COMMENT 'The relay holds nothing with created_at in [t_from, t_min) but of the kinds skipped.' CODEC(ZSTD(3)),
  n       UInt64         COMMENT 'Ids of the local set in [t_from, t_min) that the session proves gone: since the last horizon.' CODEC(ZSTD(3)),
  skipped Array(Tuple(UInt16, UInt16)) COMMENT 'The runs of kinds of which the row says nothing: the session did not ask them, or has a row for them.' CODEC(ZSTD(3)),
  kind    Nullable(UInt16) MATERIALIZED if(arraySum(k -> toUInt32(k.2) - k.1 + 1, skipped) = 65535, toUInt16(if(skipped[1].1 = 1, 0, skipped[1].2 + 1)), NULL)
                         COMMENT 'The kind of a row of one kind alone; NULL: the row is of every kind but skipped.' CODEC(ZSTD(3)),
  ins     UInt16 DEFAULT toUInt16(toDate(at, 'UTC')) COMMENT 'Insert day.' CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
PRIMARY KEY (relay, at)
ORDER BY (relay, at, sipHash64(tuple(ended, session, access, t_from, t_min, n, skipped, kind, ins)))
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row per event that an ok session finds gone from inside the retained range of a relay, or back on it. The partitions
-- and the head of the key are those of sightings: the two are read together
CREATE TABLE IF NOT EXISTS transitions (
  created_at UInt64                        COMMENT 'created_at of the event.' CODEC(Delta, ZSTD(3)),
  id         FixedString(32)               COMMENT 'Event id.' CODEC(ZSTD(3)),
  relay      UInt32                        COMMENT 'The address audited, as sessions.relay.' CODEC(ZSTD(3)),
  at         DateTime64(3)                 COMMENT 'Start of the session that found the change.' CODEC(ZSTD(3)),
  ended      DateTime64(3) DEFAULT at      COMMENT 'End of that session.' CODEC(ZSTD(3)),
  state      Enum8('gone' = 1, 'back' = 2) COMMENT 'gone: the relay no longer served the event; back: it served it again.' CODEC(ZSTD(3)),
  session    UInt64                        COMMENT 'sessions.id of that session.' CODEC(ZSTD(3)),
  ins        UInt16 DEFAULT toUInt16(toDate(at, 'UTC')) COMMENT 'Insert day.' CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
PARTITION BY multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (created_at, id, relay, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         min_age_to_force_merge_seconds = 2592000, min_age_to_force_merge_on_partition_only = 1,
         enable_max_bytes_limit_for_min_age_to_force_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS relays (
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
  provenance  Enum8('all' = 1, 'off' = 2) CODEC(LZ4),
  levels      String CODEC(ZSTD(3)),       -- the effective level per kind rule, as JSON
  since       UInt64 DEFAULT 0 CODEC(LZ4), -- the oldest created_at that history asks for; 0: all, 2^64 - 1: none
  networks    Array(LowCardinality(String)) DEFAULT [] CODEC(LZ4)  -- the networks of [collect], in the order of the file
) ENGINE = MergeTree ORDER BY at
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The kinds that a live subscription names, once per list: sessions.filter names the row (collect.md#sessions)
CREATE TABLE IF NOT EXISTS kind_lists (
  name  String CODEC(LZ4),                 -- the first 16 hex of the sha256 of the kinds, in decimal, ascending, joined by commas
  kinds Array(UInt16) CODEC(ZSTD(3))       -- ascending
) ENGINE = ReplacingMergeTree ORDER BY name
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS id_index (
  id8        FixedString(8) CODEC(ZSTD(3)),
  created_at UInt64         CODEC(ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3)),
  restricted UInt8          MATERIALIZED kind IN ({restricted_kinds})   -- 1: hidden from a reader without a token
) ENGINE = ReplacingMergeTree
PARTITION BY restricted
ORDER BY (id8, created_at, kind, pk4)
SETTINGS index_granularity = 256, min_compress_block_size = 4096,  -- a block for each granule, not for 32
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS tags (                     -- single-letter tags only (NIP-01)
  name       FixedString(1) CODEC(ZSTD(3)),
  value      String         CODEC(ZSTD(3)),
  created_at UInt64         CODEC(ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3)),
  id4        FixedString(4) CODEC(ZSTD(3)),
  restricted UInt8          MATERIALIZED kind IN ({restricted_kinds})
) ENGINE = ReplacingMergeTree
PARTITION BY restricted
ORDER BY (name, value, created_at, kind, pk4, id4)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
         primary_key_ratio_of_unique_prefix_values_to_skip_suffix_columns = 1;   -- else the index has no created_at

-- The feed locators by_time and by_author, the arrival locator by_arrival, the relay map relay_canon with its
-- dictionary canon, samples, the prune log, the import runs, and the checkpoint of the derived tables
-- (docs/spec/data.md, docs/spec/statistics.md#checkpoint).

CREATE TABLE IF NOT EXISTS by_time (                  -- feed of a kind, newest first
  kind       UInt16         CODEC(ZSTD(3)),
  created_at UInt64         CODEC(Delta, ZSTD(3)),
  id8        FixedString(8) CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
ORDER BY (kind, created_at, id8, pk4)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS by_author (                -- everything of an author, newest first
  pk8        FixedString(8) CODEC(ZSTD(3)),
  created_at UInt64         CODEC(Delta, ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  id8        FixedString(8) CODEC(ZSTD(3)),
  restricted UInt8          MATERIALIZED kind IN ({restricted_kinds})
) ENGINE = ReplacingMergeTree
PARTITION BY restricted
ORDER BY (pk8, created_at, kind, id8)
SETTINGS index_granularity = 1024, min_compress_block_size = 16384,
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
         primary_key_ratio_of_unique_prefix_values_to_skip_suffix_columns = 1;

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

-- One row per change: from version `version` on, address `relay` counts as `canonical`
CREATE TABLE IF NOT EXISTS relay_canon (
  relay     UInt32 CODEC(LZ4),
  canonical UInt32 CODEC(LZ4),              -- = relay when the address is not an alias
  version   UInt32 CODEC(LZ4),              -- map version; +1 at each reload that changes a row
  at        DateTime64(3) CODEC(LZ4),
  reason    LowCardinality(String) CODEC(LZ4) -- e.g. 'alias-test', 'alias-retest', 'import:12', 'operator'
) ENGINE = MergeTree ORDER BY (relay, version)   -- every version stays
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS samples (
  relay      UInt32          CODEC(ZSTD(3)),   -- the address asked, as sessions.relay
  session    UInt64          CODEC(ZSTD(3)),   -- sessions.id of the session that sampled the id
  id         FixedString(32) CODEC(ZSTD(3)),
  created_at UInt64          CODEC(ZSTD(3)),   -- of the event, for joins on the sightings key head
  kind       UInt16          CODEC(ZSTD(3)),
  claim      Enum8('known' = 1, 'announced' = 2, 'elsewhere' = 3, 'deleted_target' = 4) CODEC(LZ4),
  outcome    Enum8('served' = 1, 'not_served' = 2, 'not_checkable' = 3) CODEC(LZ4),
  asked_at   DateTime64(3)   CODEC(ZSTD(3)),   -- the last request for the id
  ins        UInt16          CODEC(ZSTD(3))    -- insert day of the epoch that wrote the row
) ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(asked_at)
ORDER BY (relay, session, id)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row per prune or keep action; a new version of the row after each step
CREATE TABLE IF NOT EXISTS prune_log (
  id         UInt64 CODEC(LZ4),            -- one above every id here, taken under the job lock prune
  at         DateTime64(3) CODEC(LZ4),     -- start of the action
  what       Enum8('months' = 1, 'provenance' = 2, 'kind' = 3, 'author' = 4, 'id' = 5,
                   'keep' = 6, 'import' = 7, 'level' = 8) CODEC(LZ4),
  arg        String CODEC(ZSTD(3)),        -- months, kind list, pubkey, id list, import id or target level, as JSON
  tables     Array(LowCardinality(String)) CODEC(LZ4),
  state      Enum8('running' = 1, 'done' = 2) CODEC(LZ4),
  step       UInt8 CODEC(LZ4),             -- the last step finished: 0 to 3
  rows       UInt64 CODEC(LZ4),            -- rows removed, counted as each step ends
  updated    DateTime64(3) CODEC(LZ4)      -- the version: the time this row was written
) ENGINE = ReplacingMergeTree(updated) ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The keys of the events that one prune action removes or lowers, written before any change: the key of events, so that a
-- statement on it reads only their granules. An import names an event by its sightings: its rows have no kind and no pubkey
CREATE TABLE IF NOT EXISTS prune_keys (
  run        UInt64,                       -- prune_log.id
  kind       UInt16           CODEC(ZSTD(3)),
  pubkey     FixedString(32)  CODEC(ZSTD(3)),
  created_at UInt64           CODEC(Delta, ZSTD(3)),
  id         FixedString(32)  CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree ORDER BY (run, created_at, id)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- One row per event that prune --import kept with no sighting, where the insert day and the month say it has one
CREATE TABLE IF NOT EXISTS prune_kept (
  ins        UInt16           CODEC(ZSTD(3)),        -- the insert day of its body
  created_at UInt64           CODEC(Delta, ZSTD(3)),
  id         FixedString(32)  CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
PARTITION BY multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (ins, created_at, id)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS prune_stats (
  month UInt32                 CODEC(ZSTD(3)), -- the removed month as a partition value: YYYYMM, 0, 1
  tbl   LowCardinality(String) CODEC(ZSTD(3)), -- the statistics table
  at    UInt64                 CODEC(ZSTD(3)), -- the copy that the row is of: its time in ms; the newest whole one counts
  row   String                 CODEC(ZSTD(3)), -- a row of the table, as the text of a tuple; empty: the copy is whole
  done  UInt16                 CODEC(ZSTD(3)), -- the insert day of the row; of the last row, the last one that the copy counts
  canon UInt32                 CODEC(ZSTD(3)), -- in the last row: the oldest relay map version of the rows
  rows  UInt64                 CODEC(ZSTD(3))  -- in the last row: how many rows the copy has
) ENGINE = MergeTree
PARTITION BY month
PRIMARY KEY (tbl, at) ORDER BY (tbl, at, row)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row per import run
CREATE TABLE IF NOT EXISTS imports (
  id        UInt16 COMMENT 'The src value of its sightings: the PostgreSQL sequence import_id, never reused.' CODEC(LZ4),
  job       UInt64 COMMENT 'The PostgreSQL job id (job name import:<id>).' CODEC(LZ4),
  source    String COMMENT 'What was imported, such as jsonl:v0l-2026-03 or export:<name>.' CODEC(LZ4),
  format    Enum8('jsonl' = 1, 'export' = 2) COMMENT 'Format of the source.' CODEC(LZ4),
  relay     UInt32 COMMENT 'Pseudo relay of the source; 0 when every row names a real address.' CODEC(LZ4),
  alias_map String COMMENT 'Name of the alias decisions the import brought, such as export:<name>:canon-14; empty: none.' CODEC(LZ4),
  started   DateTime64(3) COMMENT 'Start of the run.' CODEC(LZ4),
  ended     DateTime64(3) COMMENT 'End of the run; the version of the row.' CODEC(LZ4),
  events    UInt64 COMMENT 'Events written.' CODEC(LZ4),
  sightings UInt64 COMMENT 'Sightings written.' CODEC(LZ4),
  not_verifiable UInt64 COMMENT 'lean and meta rows imported as the source states them: no id or signature check.' CODEC(LZ4),
  rejected  UInt64 COMMENT 'Rows that failed admission, written to rejects/.' CODEC(LZ4),
  meta_kinds Array(Nullable(UInt16)) DEFAULT [NULL]
    COMMENT 'Kinds of which the run stored an event at the level meta, written before the first one; NULL in it: not known.' CODEC(LZ4)
) ENGINE = ReplacingMergeTree(ended) ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- A copy of the checkpoint of each derived table, for SQL readers; PostgreSQL derived is the authority
CREATE TABLE IF NOT EXISTS derived_state (
  tbl      LowCardinality(String),
  done_ins UInt16,
  epoch    UInt32,
  canon    UInt32,                         -- relay map version the table was built with
  canon_removed Nullable(UInt32),          -- oldest map version of the rows that a rebuild kept for removed months; NULL: none
  kept_months Array(UInt32),               -- months (YYYYMM) a monthly job keeps because their source was removed
  moved_months Array(UInt32),              -- months (YYYYMM) of a monthly table that still count by an older map than canon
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
  relay      UInt32 CODEC(LZ4),
  at         DateTime64(3) CODEC(LZ4),
  from_state Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4) CODEC(LZ4),
  to_state   Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4) CODEC(LZ4),
  health     Enum8('' = 0, 'up' = 1, 'down' = 2, 'unknown' = 3) CODEC(LZ4), -- after the change
  round_outcome Enum8('' = 0, 'answered' = 1, 'limited' = 2, 'failed' = 3,
                      'refused' = 4, 'unknown' = 5) CODEC(LZ4), -- '' when no round wrote the row
  alias_of   UInt32 CODEC(LZ4),            -- 0 unless to_state = 'alias'
  reason     LowCardinality(String) CODEC(LZ4), -- closed list with round 0: docs/spec/data.md#relays
  round      UInt32 CODEC(LZ4)             -- 0 when not from a census round
) ENGINE = MergeTree ORDER BY (relay, at)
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
  relay  UInt32 CODEC(LZ4),                      -- 0 for host and address checks (dns, ssl, net, geo)
  at     DateTime64(3) CODEC(LZ4),               -- start of the check
  port   UInt16 CODEC(LZ4),                      -- ssl: the port of the handshake; 0 otherwise
  round  UInt32 CODEC(LZ4),                      -- 0 for a row of collect
  monitor UInt16 CODEC(LZ4),                     -- vantage id of this census
  method UInt8 CODEC(LZ4),                       -- census from 1 (census-v1 = 1), collect from 128 (collect-v1 = 128)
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
ORDER BY (type, method, host, relay, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The first and the last time that collect read each address, by its sessions and by the connections that it tried, and
-- its newest session on each of its two sockets, which says whether collect reads it now. The row that a restore writes
-- for a lost month is no read. The two views write it at each insert, with the rights of no user, so no writer has INSERT
-- on it; a repair computes it again with their SELECT (docs/spec/data.md#collect-span), so no insert is synced.
CREATE TABLE IF NOT EXISTS collect_span (
  relay    UInt32                                       CODEC(LZ4), -- the address asked, as sessions.relay
  first_at SimpleAggregateFunction(min, DateTime64(3))  CODEC(LZ4),
  last_at  SimpleAggregateFunction(max, DateTime64(3))  CODEC(LZ4),
  live     SimpleAggregateFunction(max, Tuple(id UInt64, closed UInt8)) CODEC(LZ4), -- the newest live session; id 0: none
  history  SimpleAggregateFunction(max, Tuple(id UInt64, closed UInt8)) CODEC(LZ4)  -- the newest req or neg session
) ENGINE = AggregatingMergeTree ORDER BY relay
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE MATERIALIZED VIEW IF NOT EXISTS collect_span_of_sessions TO collect_span SQL SECURITY NONE AS
SELECT relay, min(started) AS first_at, max(greatest(started, ended)) AS last_at,
       maxIf((id, status != 'open'), method = 'live') AS live, maxIf((id, status != 'open'), method != 'live') AS history
FROM sessions WHERE NOT JSONExtractBool(filter, 'lost') GROUP BY relay;

CREATE MATERIALIZED VIEW IF NOT EXISTS collect_span_of_checks TO collect_span SQL SECURITY NONE AS
SELECT relay, min(at) AS first_at, max(at) AS last_at, (0, 0) AS live, (0, 0) AS history FROM checks
WHERE type IN ('open', 'read') AND method = 128 AND relay != 0 GROUP BY relay;

-- The windows that the history sessions covered, by the insert day of their rows: a count takes the days that
-- coverage_span has not closed yet from here, so it reads no session. Written and computed again as collect_span.
CREATE TABLE IF NOT EXISTS session_span (
  day    UInt16                                         CODEC(LZ4),
  relay  UInt32                                         CODEC(LZ4), -- the address asked, as sessions.relay
  access Enum8('anon' = 1, 'auth' = 2)                  CODEC(LZ4),
  method Enum8('live' = 1, 'req' = 2, 'neg' = 3)        CODEC(LZ4),
  -- one of each session, as its row has them; skipped: the runs of the kinds that it did not ask for; found: 1 when it
  -- found an event, and no number, as a visitor counts with this table
  spans  SimpleAggregateFunction(groupUniqArrayArray,
           Array(Tuple(t_from UInt64, t_to UInt64, skipped Array(Tuple(UInt16, UInt16)), found UInt8))) CODEC(ZSTD(3))
) ENGINE = AggregatingMergeTree ORDER BY (day, relay, access, method)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE MATERIALIZED VIEW IF NOT EXISTS session_span_of_sessions TO session_span SQL SECURITY NONE AS
WITH if(JSONHas(filter, 'kept'),
        arrayFilter(k -> k.1 <= k.2, arrayZip(arrayPushFront(arrayMap(k -> k.2 + 1,
                                                JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept), 0),
                                              arrayPushBack(arrayMap(k -> k.1 - 1, kept), 65535))),
        JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped
SELECT ins AS day, relay, access, method,
       groupUniqArray((t_from, t_to, skipped, found > 0)) AS spans
FROM sessions WHERE method IN ('req', 'neg') AND status != 'open' AND (t_from < t_to OR found > 0)
  AND NOT JSONExtractBool(filter, 'present')
GROUP BY day, relay, access, method;

-- What the checks of one UTC day say of a relay: the newest one of each kind, and the runs of the day, each once. The
-- relay list and the document of a relay read their last 30 days here and no row of checks, which has a hundred for each
-- of these (docs/spec/data.md#check-day). Written and computed again as collect_span; maintain drops the old months.
CREATE TABLE IF NOT EXISTS check_day (
  day   Date   CODEC(LZ4),
  relay UInt32 CODEC(LZ4),                                                  -- the address, as checks.relay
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
) ENGINE = AggregatingMergeTree PARTITION BY toYYYYMM(day) ORDER BY (day, relay)
SETTINGS index_granularity = 256, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE MATERIALIZED VIEW IF NOT EXISTS check_day_of_checks TO check_day SQL SECURITY NONE AS
SELECT toDate(at, 'UTC') AS day, relay,
       maxIf((at, toInt8(type), toString(status), toString(reason), ifNull(http_status, 0)), census) AS last,
       maxIf((at, ifNull(ip, toIPv6('::')), toString(cdn)), type = 'open' AND ended) AS address,
       maxIf(at, type = 'read' AND auth_challenge = 1) AS challenged,
       maxIf((at, toString(status), ifNull(doc, toFixedString('', 32))), type = 'nip11' AND method < 128 AND status != 'skip') AS nip11,
       maxIf((at, toString(status), toString(reason)), type = 'write' AND ended) AS write,
       groupUniqArrayIf((at, toString(type), assumeNotNull(probe_event), status = 'ok'),
                        type IN ('stored', 'retained') AND method < 128 AND probe_event IS NOT NULL
                          AND (status = 'ok' OR reason = 'missing')) AS read_backs,
       groupUniqArrayIf((at, toString(type), toString(status), toString(reason), http_status, retry_after IS NOT NULL,
                         auth_challenge = 1, ms), census) AS runs
FROM (SELECT *, method < 128 AND type IN ('open', 'read') AND status != 'skip' AS census,
             method < 128 AND status IN ('ok', 'fail') AS ended
      FROM checks WHERE relay != 0 AND type IN ('open', 'read', 'write', 'nip11', 'stored', 'retained')
                    AND (method < 128 OR auth_challenge = 1))
GROUP BY day, relay;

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
  relay          UInt32                 COMMENT 'The tested address: relay id, or 0 for a candidate.' CODEC(LZ4),
  url            String                 COMMENT 'The tested address.' CODEC(LZ4),
  reference      UInt32                 COMMENT 'The relay it is compared with.' CODEC(LZ4),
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
ORDER BY (reference, at, sipHash64(tuple(relay, url, method, step, catch_all, doc_norm_relay, doc_norm_ref, n_relay, n_ref,
                                         overlap, access_relay, access_ref, verdict)))
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- Latest check per relay (or host) and type, with the health word of the relay
CREATE TABLE IF NOT EXISTS relay_latest (
  host   UInt32,
  relay  UInt32,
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
ORDER BY (relay, host, type, port)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- Health of a relay per ended UTC day; written by maintain from checks and rounds
CREATE TABLE IF NOT EXISTS relay_health_day (
  relay       UInt32           COMMENT 'The address, as checks.relay.',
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
  state       Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4) COMMENT 'State at the end of the day.',
  health      Enum8('' = 0, 'up' = 1, 'down' = 2, 'unknown' = 3) COMMENT 'Health at the end of the day.',
  doc         Nullable(FixedString(32)) COMMENT 'NIP-11 document at the end of the day: SHA-256 of the raw body, a row of docs.',
  doc_norm    Nullable(FixedString(32)) COMMENT 'Hash of the same document without its volatile fields.'
) ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(day)
ORDER BY (relay, day)
SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The rows of config/kinds.tsv, one per kind, ranges written out. migrate keeps them equal to the file of its build
-- (docs/spec/data.md#kind-registry), so a lost part comes back at the next start: no synced insert.
CREATE TABLE IF NOT EXISTS kinds (
  kind   UInt16                        COMMENT 'Event kind.',
  name   String                        COMMENT 'Name of the kind in its NIP, in lower case.',
  nip    LowCardinality(String)        COMMENT 'The NIP that defines the kind, such as 01 or B0; empty: none.',
  family LowCardinality(String)        COMMENT 'Group of the kind: profile, note, reaction, message, list, payment, relay, moderation, media, market, group, machine or other.',
  marks  Array(LowCardinality(String)) COMMENT 'encrypted: the storage group of that name; restricted: relays serve the kind only to a party of the event; one_time_key: a fresh key signs each event, so it makes no author.'
) ENGINE = MergeTree ORDER BY kind
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- What was shown, not a statistic: written once per closed insert day, touched by no rebuild, prune or keep
-- (docs/spec/data.md#small-record)
CREATE TABLE IF NOT EXISTS headline_log (
  insert_day Date                   COMMENT 'The cut: the closed insert day whose job had ended.' CODEC(LZ4),
  name       LowCardinality(String) COMMENT 'The headline, from the fixed list of docs/spec/statistics.md#headline-log.' CODEC(LZ4),
  start      Date                   COMMENT 'First day of the period of the value; 1970-01-01: all time.' CODEC(LZ4),
  value      Float64                COMMENT 'The value as shown.' CODEC(LZ4),
  relays_covered   UInt32           COMMENT 'Relays with full coverage of the period at the cut, whatever the kind; 0 when the value has no coverage.' CODEC(LZ4),
  relays_collected UInt32           COMMENT 'Relays collected in the period at the cut; 0 when the value has no coverage.' CODEC(LZ4),
  low_coverage     UInt8            COMMENT '1: the value was shown with the mark of low coverage.' CODEC(LZ4),
  at         DateTime64(3)          COMMENT 'When the row was written; the latest replaces the others.' CODEC(LZ4)
) ENGINE = ReplacingMergeTree(at) ORDER BY (name, start, insert_day)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- What the requests to delete and to vanish asked for after one closed insert day: no later count can give it again
-- (docs/spec/data.md#small-record)
CREATE TABLE IF NOT EXISTS deletion_log (
  insert_day    Date   COMMENT 'The closed insert day whose job had ended.' CODEC(LZ4),
  ids_stored      UInt64 COMMENT 'Distinct event ids that their author asked to delete and the record holds.' CODEC(LZ4),
  ids_not_stored  UInt64 COMMENT 'Distinct event ids of a request that the record does not hold, or of a kind that relays serve only to a party.' CODEC(LZ4),
  coordinates     UInt64 COMMENT 'Distinct coordinates that their author asked to delete.' CODEC(LZ4),
  vanish_requests UInt64 COMMENT 'Authors who asked to vanish.' CODEC(LZ4),
  marked_by_id         UInt64 COMMENT 'Current events that such a request names by id.' CODEC(LZ4),
  marked_by_coordinate UInt64 COMMENT 'Current events that such a request names by coordinate, at or before it.' CODEC(LZ4),
  marked_by_vanish     UInt64 COMMENT 'Current events of an author who asked every relay to forget them, at or before the request.' CODEC(LZ4),
  at            DateTime64(3) COMMENT 'When the row was written; the latest replaces the others.' CODEC(LZ4)
) ENGINE = ReplacingMergeTree(at) ORDER BY insert_day
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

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
