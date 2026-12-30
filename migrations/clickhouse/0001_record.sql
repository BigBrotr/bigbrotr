-- online
-- The tables of ClickHouse and what writes a row by itself (docs/spec/data.md#fold): the record and its locators, the relay
-- map, the census record, the statistics tables, and the materialized views. All that keeps no row (views, users, rights,
-- limits) is in views.sql, which migrate runs after this file.
-- Until the tag 1.0.0 a schema change edits this file in place: no second file, and no ALTER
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

-- The statistics tables (docs/spec/statistics.md#v03). maintain is their only writer. A step fills <table>_next, made
-- AS the table, and puts its rows in place with one statement, so a table that a day step attaches to has no partition
-- key (docs/spec/statistics.md#in-place). Each names one codec for all its columns in a setting
-- (docs/spec/data.md#codec-rule).

-- The working tables of the day pass, made new at the start of each pass (docs/spec/statistics.md#day-job): no synced insert,
-- because a crash runs the pass again, and no merge of a few parts (docs/spec/statistics.md#working-merges). The granules
-- of those that a slice reads by its key are small: it reads the ones at its two ends whole, in each part.

-- The body rows of the insert days of the pass, copied once, so that no slice reads events; and of the events that these
-- days touch the body rows of the days before them, with the key, the author and ins alone
CREATE TABLE IF NOT EXISTS day_bodies (
  kind        UInt16                                       COMMENT 'Event kind.',
  pubkey      FixedString(32)                              COMMENT 'The author.',
  created_at  UInt64                                       COMMENT 'created_at of the event.',
  id          FixedString(32)                              COMMENT 'Event id.',
  content_len UInt32                                       COMMENT 'Bytes of content as received.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'The level of the row.',
  tags        Array(Array(String))                         COMMENT 'The tags, only for kinds 5 and 62; else [].',
  d           String                                       COMMENT 'Value of the first d tag, only for kinds 30000-39999; else empty.',
  facets      Array(Tuple(String, String))                 COMMENT 'The (facet, value) pairs of the row; [] at meta, for the kinds of one-time keys, and when no table asks for them.',
  receipt     Array(Tuple(
                class   Enum8('counts' = 1, 'invalid' = 2, 'implausible' = 3, 'self' = 4, 'receiver_signed' = 5),
                msat    UInt64,
                invoice FixedString(16),
                targets Array(Tuple(target_type Enum8('p' = 1, 'e' = 2, 'P' = 3), target FixedString(32)))
              ))                                           COMMENT 'What a zap receipt (kind 9735) states, one element (docs/spec/statistics.md#zap-month); [] for every other event, at meta, and when no table asks for it.',
  ver         UInt32                                       COMMENT 'Which row of a key counts: the one with the highest number, as in events.',
  ins         UInt16                                       COMMENT 'Insert day of the row.'
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- The events that can break an invariant of the insert days of the pass (docs/spec/data.md#write-chain): most days, none
CREATE TABLE IF NOT EXISTS day_faults (
  created_at UInt64          COMMENT 'created_at of the event.',
  id         FixedString(32) COMMENT 'Event id.',
  has_body   UInt8           COMMENT '1: a body with no sighting on the days; 0: a sighting with no body.',
  ins        UInt16          COMMENT 'The first insert day of that row in the pass.'
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

CREATE TABLE IF NOT EXISTS day_pairs (
  created_at UInt64                  COMMENT 'created_at of the event.',
  id         FixedString(32)         COMMENT 'Event id.',
  relay      UInt32                  COMMENT 'Canonical relay.',
  kind       UInt16                  COMMENT 'Event kind.',
  pubkey     FixedString(32)         COMMENT 'The author, from the bodies; 32 zero bytes: no body row.',
  mi         UInt16                  COMMENT 'First insert day of the pair, over all its addresses, methods and sources.',
  fs         DateTime64(3)           COMMENT 'first_seen of the pair on insert day mi, any method, any source.',
  fo         Nullable(DateTime64(3)) COMMENT 'first_seen on the first insert day with a local row (src 0), any method; NULL: none.',
  fl         Nullable(DateTime64(3)) COMMENT 'first_seen on insert day ll, of the local live arrivals; NULL: none.',
  fl_address UInt32                  COMMENT 'The address of that arrival; 0: none.',
  ll         UInt16                  COMMENT 'First insert day with a local live arrival (src 0, method live or live_auth); 0: none.',
  la         UInt16                  COMMENT 'First insert day with a local row served with no AUTH (src 0, method live or req); 0: none.',
  readded    UInt8                   COMMENT '1: the created_at month of the pair was removed from sightings as a whole.'
) ENGINE = MergeTree ORDER BY (created_at, id, relay) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- One row per event of day_pairs and insert day x on which a pair of the event is new
CREATE TABLE IF NOT EXISTS day_events (
  created_at UInt64                  COMMENT 'created_at of the event.',
  id         FixedString(32)         COMMENT 'Event id.',
  kind       UInt16                  COMMENT 'Event kind.',
  x          UInt16                  COMMENT 'The insert day of the change.',
  k_before   UInt32                  COMMENT 'Relays with mi < x.',
  k_after    UInt32                  COMMENT 'Relays with mi <= x.',
  fs         DateTime64(3)           COMMENT 'First sighting anywhere among the pairs with mi <= x.',
  fl         Nullable(DateTime64(3)) COMMENT 'First local live arrival among the pairs with ll <= x; NULL: none.',
  fl_relay   UInt32                  COMMENT 'The relay of that first local live arrival; 0: none.',
  pubkey     FixedString(32)         COMMENT 'The author, as in day_pairs.',
  lr         Array(UInt32)           COMMENT 'The relays with a local live arrival of the event on insert day x (ll = x), in the order of arrival.',
  fa         Nullable(DateTime64(3)) COMMENT 'First local live arrival on the first insert day with one, up to x; NULL: none.',
  fa_address UInt32                  COMMENT 'The address of that arrival; 0: none.'
) ENGINE = MergeTree ORDER BY (created_at, id, x) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- The events whose first body row has an insert day of the pass
CREATE TABLE IF NOT EXISTS day_new (
  kind        UInt16                                       COMMENT 'Event kind.',
  pubkey      FixedString(32)                              COMMENT 'The author.',
  created_at  UInt64                                       COMMENT 'created_at of the event.',
  id          FixedString(32)                              COMMENT 'Event id.',
  content_len UInt32                                       COMMENT 'Bytes of content as received.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'The level of the row that counts, as events keeps it.',
  tags        Array(Array(String))                         COMMENT 'The tags, only for kinds 5 and 62; else [].',
  d           String                                       COMMENT 'Value of the first d tag, only for kinds 30000-39999; else empty.',
  fi          UInt16                                       COMMENT 'The first insert day of the event.',
  arrival     DateTime64(3)                                COMMENT 'First sighting among the pairs with mi <= fi, when one of them is new on day fi; else the end of that day.',
  readded     UInt8                                        COMMENT '1: the created_at month of the event was removed from events as a whole.',
  facets      Array(Tuple(String, String))                 COMMENT 'The (facet, value) pairs of the event; [] at meta, for the kinds of one-time keys, and in the rebuild of a table that reads none.',
  receipt     Array(Tuple(
                class   Enum8('counts' = 1, 'invalid' = 2, 'implausible' = 3, 'self' = 4, 'receiver_signed' = 5),
                msat    UInt64,
                invoice FixedString(16),
                targets Array(Tuple(target_type Enum8('p' = 1, 'e' = 2, 'P' = 3), target FixedString(32)))
              ))                                           COMMENT 'What a zap receipt states, as in day_bodies.'
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- The new events of each key with each facet value, per day of created_at and kind: no event id
CREATE TABLE IF NOT EXISTS day_tags (
  facet LowCardinality(String) COMMENT 'What value says of an event, such as tag, hashtag or client.',
  value String                 COMMENT 'The value of the facet, as the publisher states it.',
  pk8   FixedString(8)         COMMENT 'First 8 bytes of the author.',
  day   Date                   COMMENT 'Day of created_at, UTC.',
  kind  UInt16                 COMMENT 'Event kind.',
  fi    UInt16                 COMMENT 'The first insert day of the events.',
  n     UInt32                 COMMENT 'New events of the key with this value.'
) ENGINE = MergeTree ORDER BY (facet, value, pk8, day, kind, fi) SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived', min_parts_to_merge_at_once = 50;

-- The tables of the day job, one step each. A key with ins: a run again writes the same row.

CREATE TABLE IF NOT EXISTS kind_day (
  day     Date   COMMENT 'Day of created_at, UTC.',
  kind    UInt16 COMMENT 'Event kind.',
  ins     UInt16 COMMENT 'Insert day.',
  n       UInt64 COMMENT 'New events.',
  bytes   UInt64 COMMENT 'Sum of content_len of the new events.',
  readded UInt64 COMMENT 'Events of a removed month that arrived again; never in n or bytes.'
) ENGINE = ReplacingMergeTree ORDER BY (day, kind, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS relay_day (
  relay   UInt32 COMMENT 'Canonical relay.',
  day     Date   COMMENT 'Day of created_at, UTC.',
  ins     UInt16 COMMENT 'Insert day.',
  n       UInt64 COMMENT 'New (event, relay) pairs.',
  readded UInt64 COMMENT 'Pairs of a removed month that arrived again; never in n.'
) ENGINE = ReplacingMergeTree ORDER BY (relay, day, ins)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         default_compression_codec = 'ZSTD(3)', storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS relay_kind_month (
  relay UInt32 COMMENT 'Canonical relay.',
  month UInt32 COMMENT 'Month of created_at, YYYYMM.',
  kind  UInt16 COMMENT 'Event kind.',
  ins   UInt16 COMMENT 'Insert day.',
  n     UInt64 COMMENT 'New (event, relay) pairs.'
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, kind, ins)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         default_compression_codec = 'ZSTD(3)', storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS relay_span (
  relay      UInt32 COMMENT 'Canonical relay.',
  first_ca   SimpleAggregateFunction(min, UInt64) COMMENT 'Smallest created_at seen on the relay.',
  last_ca    SimpleAggregateFunction(max, UInt64) COMMENT 'Largest created_at seen on the relay.',
  first_seen SimpleAggregateFunction(min, Nullable(DateTime64(3))) COMMENT 'First local sighting on this relay; NULL: only imported rows.',
  last_seen  SimpleAggregateFunction(max, Nullable(DateTime64(3))) COMMENT 'Latest first local sighting on this relay; NULL: only imported rows.'
) ENGINE = AggregatingMergeTree ORDER BY relay
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS replication (
  month UInt32 COMMENT 'Month of created_at, YYYYMM.',
  kind  UInt16 COMMENT 'Event kind.',
  k     UInt32 COMMENT 'Relays seen holding the event at any time.',
  ins   UInt16 COMMENT 'Insert day of the change.',
  delta Int64  COMMENT 'Signed change of the events on exactly k relays: the sum over ins is the histogram.'
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, k, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- n is a sum: a day is put in place once, under the mark of the table (docs/spec/statistics.md#sum-once)
CREATE TABLE IF NOT EXISTS author_kind (
  pubkey    FixedString(32) COMMENT 'The key, one-time keys included.',
  kind      UInt16 COMMENT 'Event kind.',
  n         SimpleAggregateFunction(sum, UInt64) COMMENT 'Events.',
  first_ca  SimpleAggregateFunction(min, UInt64) COMMENT 'Smallest created_at.',
  last_ca   SimpleAggregateFunction(max, UInt64) COMMENT 'Largest created_at.',
  first_ins SimpleAggregateFunction(min, UInt16) COMMENT 'Insert day on which this installation first stored such an event.',
  restricted UInt8 MATERIALIZED kind IN ({restricted_kinds}) COMMENT '1: a restricted kind, which a reader without a token does not get.'
) ENGINE = AggregatingMergeTree PARTITION BY restricted ORDER BY (pubkey, kind)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The merged covering windows of one relay, access and method (docs/spec/statistics.md#coverage)
CREATE TABLE IF NOT EXISTS coverage_span (
  relay  UInt32 COMMENT 'Canonical relay.',
  access Enum8('anon' = 1, 'auth' = 2) COMMENT 'Access of the sessions.',
  method Enum8('req' = 2, 'neg' = 3) COMMENT 'Method of the sessions; live covers no created_at window.',
  spans  Array(Tuple(t_from UInt64, t_to UInt64, skipped Array(Tuple(UInt16, UInt16)))) COMMENT 'Covered windows, sorted, disjoint. skipped: the skipped kinds as runs (first, last), both included.',
  holes  Array(UInt64) COMMENT 'Saturated seconds inside the spans.',
  failed Array(Tuple(t_from UInt64, t_to UInt64, status LowCardinality(String))) COMMENT 'Asked windows that did not cover, by final status.',
  as_of  UInt16 COMMENT 'Insert day of the row; the latest replaces the others.'
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (relay, access, method)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS coverage_month (
  relay     UInt32 COMMENT 'Canonical relay.',
  month     UInt32 COMMENT 'Month of created_at, YYYYMM.',
  access    Enum8('anon' = 1, 'auth' = 2) COMMENT 'Access of the sessions.',
  method    Enum8('req' = 2, 'neg' = 3) COMMENT 'Method of the sessions.',
  windows   Array(Tuple(t_from UInt64, t_to UInt64)) COMMENT 'Covered windows inside the month, sorted, disjoint, removed windows kept.',
  covered_s UInt32 COMMENT 'Their seconds.',
  window_s  UInt32 COMMENT 'Seconds of the month inside the configured time window and before the end of day as_of.',
  kinds_skipped Array(Tuple(UInt16, UInt16)) COMMENT 'Kinds skipped by any session that covered part of the month, as runs (first, last), both included.',
  statuses  Map(LowCardinality(String), UInt32) COMMENT 'Sessions that asked the month, by final status.',
  as_of     UInt16 COMMENT 'Insert day of the row; the latest replaces the others.'
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (relay, month, access, method)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The exact set of active authors per day: no event of one_time_kinds makes an author active
CREATE TABLE IF NOT EXISTS author_day (
  day Date           COMMENT 'Day of created_at, UTC.',
  pk8 FixedString(8) COMMENT 'First 8 bytes of the author.'
) ENGINE = ReplacingMergeTree ORDER BY (day, pk8)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS active_authors (
  period Enum8('day' = 1, 'week' = 2, 'month' = 3) COMMENT 'Length of the period.',
  start  Date   COMMENT 'First day of the period, UTC; a week starts on Monday.',
  n      UInt64 COMMENT 'Authors active in the period, exact.',
  as_of  UInt16 COMMENT 'Insert day of the count; the latest replaces the others.'
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (period, start)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The winning version of each replaceable and addressable event (docs/spec/data.md#current-state). versions is a sum:
-- a day is put in place once, as for author_kind
CREATE TABLE IF NOT EXISTS current (
  kind     UInt16          COMMENT 'Event kind.',
  pubkey   FixedString(32) COMMENT 'The author.',
  d        String          COMMENT 'Value of the first d tag; empty for a replaceable kind.',
  w        SimpleAggregateFunction(max, Tuple(UInt64, FixedString(32))) COMMENT 'The winner: (created_at, bitNot(id)), so at equal created_at the lowest id wins.',
  versions SimpleAggregateFunction(sum, UInt64) COMMENT 'Versions that competed.'
) ENGINE = AggregatingMergeTree ORDER BY (kind, pubkey, d)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS deletion (
  tk     Enum8('e' = 1, 'a' = 2, 'v' = 3) COMMENT 'What the target is: e an event id, a a coordinate, v the author (vanish, kind 62).',
  target String          COMMENT 'e: the 32 id bytes; a: kind:pubkey:d; v: the 32 pubkey bytes.',
  author FixedString(32) COMMENT 'The author of the request.',
  scope  String          COMMENT 'v: empty for ALL_RELAYS, none with no relay tag, else the canonical relay tags, sorted, separated by a space.',
  del_ca SimpleAggregateFunction(max, UInt64) COMMENT 'Largest created_at of such a request.',
  last   SimpleAggregateFunction(max, Tuple(UInt64, FixedString(32))) COMMENT 'v: created_at and id of the last such request; else zeros.',
  hit    SimpleAggregateFunction(max, Tuple(at UInt64, found UInt8, kind Int32)) DEFAULT (0, 0, -1) COMMENT 'e: what the record had of the target when the job last looked it up, at (Unix milliseconds, 0: never). found: 2 an event of the author, 1 one of another author, 0 none. kind: of that event of the author, or -1.',
  INDEX hit_mm hit.at TYPE minmax GRANULARITY 1
) ENGINE = AggregatingMergeTree ORDER BY (tk, target, author, scope)
SETTINGS index_granularity = 1024, min_compress_block_size = 16384,  -- the marks of a page ask for single targets
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The lists of an author over time (docs/spec/statistics.md#lists). A day writes the rows of the authors with a new version.

-- The versions of the lists that a step reads, made new for each step: no synced insert, as for day_pairs
CREATE TABLE IF NOT EXISTS list_versions (
  kind       UInt16          COMMENT 'Kind of the list: 3, 10000 or 10002.',
  author     FixedString(32) COMMENT 'The author.',
  now        UInt8           COMMENT '1: the state with every version. 0: the state before the insert days of the step.',
  created_at UInt64          COMMENT 'created_at of the version.',
  id         FixedString(32) COMMENT 'Id of the version.',
  ins        UInt16          COMMENT 'Insert day of the version.',
  tags_known UInt8           COMMENT '0: the version is stored at meta, so what it names is not known.',
  n          UInt32          COMMENT 'Place among the versions of the author that hold; from 2147483650, two apart: one that holds for no time.',
  t_to       UInt64          COMMENT 'created_at of the next competing version of the author; 2^64 - 1: none.'
) ENGINE = MergeTree ORDER BY (kind, author, now, n) SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- Which key an author named in a list, from when to when: one row per unbroken span of versions that name the key, and one
-- per version with the zero key. The key order reads the lists that name a key
CREATE TABLE IF NOT EXISTS list_span (
  kind       UInt16          COMMENT 'Kind of the list: 3 follows, 10000 mutes.',
  target     FixedString(32) COMMENT 'A named key; 32 zero bytes: the row of a version itself.',
  author     FixedString(32) COMMENT 'The author of the list.',
  t_from     UInt64          COMMENT 'created_at of the first version of the span.',
  list       FixedString(32) COMMENT 'Id of that version.',
  t_to       UInt64          COMMENT 'created_at of the first version after the span; 2^64 - 1: none, so the span is open. t_from: the version held for no time.',
  ins        UInt16          COMMENT 'Insert day of the first version of the span.',
  tags_known UInt8           COMMENT '0: the version is stored at meta, so the keys that it names are not known.',
  written    UInt16          COMMENT 'The last insert day of the step that wrote the row: of two rows of one span the newer one counts.',
  gone       UInt8           COMMENT '1: no such span any more, because a late version moved its start.'
) ENGINE = ReplacingMergeTree(written, gone) ORDER BY (kind, target, author, t_from, list)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS write_relay_span (
  pubkey     FixedString(32)        COMMENT 'The author of the kind 10002 version.',
  url        String                 COMMENT 'A relay of the version, canonical by the URL rules; empty on the row of the version itself.',
  marker     LowCardinality(String) COMMENT 'read, write, empty for both and on the row of the version, or other: a text that NIP-65 does not know, no declaration for writing.',
  t_from     UInt64                 COMMENT 'created_at of the version.',
  list       FixedString(32)        COMMENT 'Id of the version.',
  t_to       UInt64                 COMMENT 'created_at of the next competing version of the author; 2^64 - 1: none.',
  tags_known UInt8                  COMMENT '0: the version is stored at meta, so its relays are not known.',
  ins        UInt16                 COMMENT 'Insert day of the version.'
) ENGINE = ReplacingMergeTree ORDER BY (pubkey, url, marker, t_from, list)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS author_relay (
  pk8   FixedString(8) COMMENT 'First 8 bytes of the author.',
  relay UInt32         COMMENT 'Canonical relay.',
  ins   UInt16         COMMENT 'Insert day.',
  restricted UInt8     COMMENT '1: the pairs of the restricted kinds, which a reader without a token does not get.',
  n     UInt64         COMMENT 'New (event, relay) pairs of this author, no event of one_time_kinds.'
) ENGINE = ReplacingMergeTree PARTITION BY restricted ORDER BY (pk8, relay, ins, restricted)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS relay_declared (
  relay            UInt32 COMMENT 'Canonical relay.',
  events           UInt64 COMMENT '(event, relay) pairs of authors on this relay, from author_relay.',
  declared         UInt64 COMMENT 'Of them, the pairs of authors whose current kind 10002 lists the relay.',
  authors_seen     UInt64 COMMENT 'Authors with an event seen on this relay.',
  declared_authors UInt64 COMMENT 'Of them, the authors whose current kind 10002 lists the relay.'
) ENGINE = MergeTree ORDER BY relay
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The monthly tables: the partition is the created_at month, so a run replaces one month whole.

CREATE TABLE IF NOT EXISTS overlap (
  r1    UInt32 COMMENT 'Canonical relay; each pair is stored in both directions.',
  month UInt32 COMMENT 'Month of created_at, YYYYMM.',
  r2    UInt32 COMMENT 'The other relay; r1 itself on the row that holds the events of r1.',
  n     UInt64 COMMENT 'Events seen on both; r1 = r2: events of the relay.',
  as_of UInt16 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree PARTITION BY month ORDER BY (r1, month, r2)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS seen_only_here (
  relay    UInt32 COMMENT 'Canonical relay.',
  month    UInt32 COMMENT 'Month of created_at, YYYYMM.',
  declared Enum8('yes' = 1, 'no' = 2, 'unknown' = 3) COMMENT 'Whether the author declares the relay as a write relay at created_at.',
  n        UInt64 COMMENT 'Events of the month seen on this relay and on no other collected relay.',
  as_of    UInt16 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree PARTITION BY month ORDER BY (relay, month, declared)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS replication_month (
  month    UInt32 COMMENT 'Month of created_at, YYYYMM.',
  kind     UInt16 COMMENT 'Event kind.',
  count_by Enum8('held_at_last_audit' = 1, 'content_groups' = 2) COMMENT 'What k counts: relays that held the event at the last audit, or distinct content groups.',
  k        UInt32 COMMENT 'Relays or content groups that hold the event.',
  n        UInt64 COMMENT 'Events on exactly k of them.',
  as_of    UInt16 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, kind, count_by, k)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The arrival delay, the lag between relays, and what the relays removed: one step of the day job each. A key with ins,
-- so a run again writes the same row.

-- First live arrivals by the delay after created_at, once per event (docs/spec/statistics.md#delay-first)
CREATE TABLE IF NOT EXISTS delay_first (
  month UInt32 COMMENT 'Month of created_at, YYYYMM.',
  kind  UInt16 COMMENT 'Event kind.',
  b     Int8   COMMENT 'Bucket of the delay: -1 before created_at; 0 the same second; i: 2^(i-1) <= delay < 2^i s.',
  late  Enum8('no' = 0, 'unclassified' = 1, 'sync' = 2, 'backdated' = 3) COMMENT 'Class of a late arrival.',
  ins   UInt16 COMMENT 'Insert day.',
  n     UInt64 COMMENT 'Events of the bucket.'
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, b, late, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- How long after its first live arrival anywhere an event arrived live on a relay (docs/spec/statistics.md#relay-lag)
CREATE TABLE IF NOT EXISTS relay_lag (
  relay UInt32 COMMENT 'The canonical relay.',
  month UInt32 COMMENT 'Month of created_at, YYYYMM.',
  b     Int8   COMMENT 'Bucket of the lag: 0 under 1 ms; i: 2^(i-1) <= lag < 2^i ms.',
  ins   UInt16 COMMENT 'Insert day.',
  n     UInt64 COMMENT 'Events of the bucket.'
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, b, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- Ids gone from a relay and back on it, by removal cause (docs/spec/statistics.md#relay-removal-month)
CREATE TABLE IF NOT EXISTS relay_removal_month (
  relay       UInt32 COMMENT 'The canonical relay.',
  month       UInt32 COMMENT 'Month in which the audit began, YYYYMM.',
  w_month     UInt32 COMMENT 'Month of the created_at window that the rows fall in, YYYYMM.',
  ins         UInt16 COMMENT 'The day of the audit.',
  retention   UInt64 COMMENT 'Ids gone by the retention of the relay.',
  superseded  UInt64 COMMENT 'Ids gone because a newer version of the event replaced them.',
  deleted     UInt64 COMMENT 'Ids gone after a deletion request.',
  expired     UInt64 COMMENT 'Ids gone after their expiration.',
  unexplained UInt64 COMMENT 'Ids gone with none of these causes.',
  back        UInt64 COMMENT 'Ids that came back.',
  audited     UInt64 COMMENT 'Ids that one audit pass of this day compared in this window.'
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, w_month, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The tables of the questions q-108 to q-145 (docs/spec/statistics.md#question-map). Every month is a Date, the first day
-- of the month (docs/spec/data.md#conventions). collect and census insert into none of them (the REVOKE and the GRANT
-- lines below).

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

CREATE TABLE IF NOT EXISTS seen_day (
  ins    UInt16           COMMENT 'Insert day.',
  month  Date             COMMENT 'Month of created_at; 1970-01-01: before 2020; 2040-01-01: from 2040.',
  events UInt64           COMMENT 'Events first stored on the insert day.',
  received_bytes UInt64    COMMENT 'Their content bytes: the sum of content_len.',
  events_on_relays UInt64 COMMENT '(event, relay) pairs first known on the insert day.'
) ENGINE = ReplacingMergeTree ORDER BY (ins, month)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS facet_month (
  facet  LowCardinality(String) COMMENT 'What is counted, such as size, hour or level.',
  month  Date                   COMMENT 'Month of created_at; 1970-01-01: before 2020; 2040-01-01: from 2040.',
  kind   UInt16                 COMMENT 'Event kind.',
  value  String                 COMMENT 'The value of the facet; empty: the uses of the values that the bound of the facet left out.',
  ins    UInt16                 COMMENT 'Insert day.',
  events UInt64                 COMMENT 'New events of the kind with this value.'
) ENGINE = ReplacingMergeTree ORDER BY (facet, month, kind, value, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS facet_day (
  facet  LowCardinality(String) COMMENT 'What is counted: hashtag, client, bridge or note.',
  day    Date                   COMMENT 'Day of created_at, UTC.',
  value  String                 COMMENT 'The value of the facet; empty: the uses of the values that the bound of the facet left out.',
  ins    UInt16                 COMMENT 'Insert day.',
  events UInt64                 COMMENT 'New events with this value.',
  keys   UInt64                 COMMENT 'Keys that signed them; 0 for the empty value. Never a sum: a key can be on two insert days.'
) ENGINE = ReplacingMergeTree ORDER BY (facet, day, value, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The events that the most authors referred to on an insert day (docs/spec/statistics.md#cited-day): the 1,000 with the
-- most of them, of each kind of reference and of all
CREATE TABLE IF NOT EXISTS cited_day (
  ins       UInt16          COMMENT 'Insert day of the references.',
  ref       Enum8('any' = 0, 'reply' = 1, 'quote' = 2, 'reaction' = 3, 'repost' = 4, 'zap' = 5) COMMENT 'The kind of reference that gives the event its place; any: all of them.',
  target    FixedString(32) COMMENT 'The id that the references name; the event can be unknown here.',
  authors   UInt64          COMMENT 'Different authors of the references of any kind or of the kind ref, the author of the event left out.',
  ranked    UInt64          COMMENT 'Of authors, those above 1 / nodes in the ranking of run.',
  replies   UInt64          COMMENT 'Different authors who replied to it.',
  quotes    UInt64          COMMENT 'Different authors who quoted it.',
  reactions UInt64          COMMENT 'Different authors who reacted to it.',
  reposts   UInt64          COMMENT 'Different authors who reposted it.',
  zaps      UInt64          COMMENT 'Different keys that signed a zap receipt for it: services, not payers.',
  run       UInt32          COMMENT 'The newest run of the ranking when the row was written (rank_runs); 0: there was none.'
) ENGINE = ReplacingMergeTree ORDER BY (ins, ref, target)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- No event of one_time_kinds counts for an author
CREATE TABLE IF NOT EXISTS author_volume_month (
  month   Date                   COMMENT 'Month of created_at, from 2020 to 2039.',
  scope   Enum8('all' = 1, 'family' = 2, 'nip' = 3, 'kind' = 4) COMMENT 'What makes the group: every kind, a family or a NIP of the table kinds, or one kind.',
  kind    UInt16                 COMMENT 'Scope kind: the kind; else 0.',
  label   LowCardinality(String) COMMENT 'Scope family or nip: its name; else empty.',
  b       UInt8                  COMMENT '0: every author of the group; i: the authors with 2^(i-1) or more events of the group and fewer than 2^i.',
  authors UInt64                 COMMENT 'Authors with an event of the group in the month.',
  events  UInt64                 COMMENT 'Their events of the group.',
  in_no_other UInt64             COMMENT 'Of the authors, those whose every event of the month is in the group.',
  top     Array(UInt64)          COMMENT 'b = 0: the events of the 1,000 authors with the most events of the group, largest first; else [].',
  as_of   UInt16                 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, scope, kind, label, b)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The working table of the step of author_volume_month, made new for each month: no synced insert, as for day_pairs
CREATE TABLE IF NOT EXISTS author_month_work (
  pubkey FixedString(32) COMMENT 'The author.',
  kind   UInt16          COMMENT 'Event kind, none of one_time_kinds.',
  n      UInt64          COMMENT 'Events of the author and kind in the month.'
) ENGINE = MergeTree ORDER BY (pubkey, kind)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS author_cohort (
  class   Enum8('cohort' = 1, 'flow' = 2, 'days' = 3, 'first_month' = 4) COMMENT 'What key says: the first active month, the change since the month before, the active days in the month, or what followed the first month.',
  month   Date                   COMMENT 'Month of created_at, from 2020; the first active month for the class first_month.',
  key     LowCardinality(String) COMMENT 'cohort: YYYY-MM. flow: new, stayed, returned or left. days: 1, 2-3, 4-7, 8-15 or 16+. first_month: one_day, one_month or more.',
  authors UInt64                 COMMENT 'Authors, by the first 8 bytes of the key.',
  as_of   UInt16                 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree ORDER BY (class, month, key)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS author_dist (
  metric  LowCardinality(String) COMMENT 'What b measures, such as events, seen_on_relays or followers.',
  b       UInt32                 COMMENT 'The value of the metric, or its bucket.',
  authors UInt64                 COMMENT 'Keys with this value: authors, but the keys of the row one_time_keys, and edges in the rows of mutual.',
  as_of   UInt16                 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree ORDER BY (metric, b)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- Who holds the events of a month; no restricted kind but in the rank rows
CREATE TABLE IF NOT EXISTS holder_month (
  month    Date                   COMMENT 'Month of created_at, from 2020 to 2039.',
  dim      LowCardinality(String) COMMENT 'rank, cover, no_other_host, no_other_network, or a dim of holder_groups.',
  key      String                 COMMENT 'rank, cover: the relay id; no_other_host: the host id; no_other_network: the network; else holder_groups.name.',
  position UInt32                 COMMENT 'rank, cover: place of the relay by its events of the month, 1: the most; else 0.',
  events   UInt64                 COMMENT 'rank: the events of the relay. cover: the events whose best-placed holder is this relay. no_other: the events whose every holder is in this group.',
  notes    UInt64                 COMMENT 'Of them, the events of kind 1; 0 in the rank rows.',
  on_one_relay UInt64             COMMENT 'Of them, the events on exactly one relay; 0 in the rank rows.',
  as_of    UInt16                 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, dim, key)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The groups of a run of holder_month by what the census says of each relay, made new for each run: no synced insert, as for
-- day_pairs
CREATE TABLE IF NOT EXISTS holder_groups (
  dim   LowCardinality(String) COMMENT 'no_other_address, no_other_asn, no_other_country, no_other_operator or no_other_software.',
  relay UInt32                 COMMENT 'The canonical relay.',
  grp   UInt32                 COMMENT 'Number of the group in the dim, from 1.',
  name  String                 COMMENT 'The group: the key of its holder_month rows.'
) ENGINE = MergeTree ORDER BY (dim, relay)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS relay_list_stats (
  class   Enum8('relay' = 1, 'size' = 2, 'age' = 3, 'known' = 4, 'active' = 5) COMMENT 'What key says about the current kind 10002 lists.',
  key     String               COMMENT 'relay: the relay id. size: URLs of the list; 20: 20 or more. age: its age in whole years. known: not_known, else state or health of the relay. active: listed or not_listed.',
  authors UInt64               COMMENT 'Authors with such a current list; for not_listed, those with none.',
  declarations  UInt64         COMMENT 'Classes relay and known: (author, URL) rows of relay_list; else 0.',
  write_authors UInt64         COMMENT 'Class relay: authors that declare it for writing (no marker, or write); else 0.',
  read_authors  UInt64         COMMENT 'Class relay: authors that declare it for reading (no marker, or read); else 0.',
  as_of   UInt16               COMMENT 'Insert day of the run.'
) ENGINE = MergeTree ORDER BY (class, key)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS relay_first (
  relay    UInt32          COMMENT 'The canonical relay.',
  month    Date            COMMENT 'Month of created_at; 1970-01-01: before 2020; 2040-01-01: from 2040.',
  declared Enum8('yes' = 1, 'no' = 2, 'unknown' = 3) COMMENT 'Whether the author declares the relay as a write relay at created_at.',
  ins      UInt16          COMMENT 'Insert day.',
  arrived_first UInt64     COMMENT 'Events whose first local live arrival came from this relay.',
  arrived_live  UInt64     COMMENT 'Events that the relay delivered live on the insert day of their first pair: the denominator.'
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, declared, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS restricted_served (
  relay  UInt32 COMMENT 'The canonical relay.',
  month  Date   COMMENT 'Month of created_at; 1970-01-01: before 2020; 2040-01-01: from 2040.',
  kind   UInt16 COMMENT 'A restricted kind: relays serve it only to a party of the event.',
  ins    UInt16 COMMENT 'Insert day.',
  events UInt64 COMMENT 'Events of the kind that the relay gave this installation with no AUTH.'
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, kind, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS relay_census_day (
  day    Date                                COMMENT 'The ended UTC day.',
  scope  Enum8('known' = 1, 'answered' = 2)  COMMENT 'known: every relay of the registry at the end of the day; answered: those with an answered round on the day.',
  dim    LowCardinality(String)              COMMENT 'The fact, such as network, software or nip_tested; all: the relays of the scope.',
  value  String                              COMMENT 'The value of the fact; empty: every relay of the dim all, and the stated keys of one relay of the dim operator.',
  relays UInt32                              COMMENT 'Relays of the scope with this value.',
  counted UInt32                             COMMENT 'Relays of the scope that the dim counted: the denominator of the row.',
  addresses     UInt32                       COMMENT 'Distinct addresses of the relays of the row outside the CDN ranges.',
  addresses_cdn UInt32                       COMMENT 'Distinct addresses of the relays of the row inside them.'
) ENGINE = ReplacingMergeTree ORDER BY (day, scope, dim, value)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The seconds of each address per ended UTC day by what the census and collect knew of it, and its latency values. The
-- address keeps its rows, as in relay_state_log: the read maps it. A read is of the last days of every relay, so the day
-- is first in the key (docs/spec/statistics.md#relay-reach)
CREATE TABLE IF NOT EXISTS relay_reach (
  relay         UInt32  COMMENT 'The address, as relay_state_log.relay.' CODEC(Delta, ZSTD(1)),
  day           Date    COMMENT 'The ended UTC day.' CODEC(Delta, ZSTD(1)),
  reachable_s   UInt32  COMMENT 'Seconds with health up, inside a census round.' CODEC(ZSTD(1)),
  unreachable_s UInt32  COMMENT 'Seconds with health down, inside a census round.' CODEC(ZSTD(1)),
  unknown_s     UInt32  COMMENT 'The rest: no health yet or an unknown one, a round that says nothing, or no census round.' CODEC(ZSTD(1)),
  refused_s     UInt32  COMMENT 'Seconds after a refused round, whatever the health.' CODEC(ZSTD(1)),
  checks        UInt32  COMMENT 'Census open checks of the day with status ok or fail.' CODEC(ZSTD(1)),
  open_ms Array(UInt32) COMMENT 'Times of the answered census open checks of the day, milliseconds.' CODEC(ZSTD(3)),
  read_ms Array(UInt32) COMMENT 'Times from REQ to the first EVENT or EOSE of the answered census read checks.' CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree ORDER BY (day, relay)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The tables of v0.8 (docs/spec/statistics.md#v08): what relays give and keep. The first two have ins in the key, so a
-- step again writes the same row; the four month tables have the partition of their month, which a run replaces whole.

-- Events by the time between their first and last local live arrival on distinct relays within 7 days, once per event
CREATE TABLE IF NOT EXISTS arrival_spread (
  month UInt32 COMMENT 'Month of created_at, YYYYMM.',
  kind  UInt16 COMMENT 'Event kind.',
  kb    UInt8  COMMENT 'Band of the relays with a live arrival within the 7 days, by its lower bound: 2, 3 (3-4), 5 (5-9), 10 (10-19), 20 (20-49), 50 (50 and more).',
  b     Int8   COMMENT 'Bucket of the spread: 0 under 1 ms; i: 2^(i-1) <= spread < 2^i ms.',
  ins   UInt16 COMMENT 'Insert day of the step: 8 days after the first live arrival.',
  n     UInt64 COMMENT 'Events of the bucket.'
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, kb, b, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- What a relay did when a spot check asked it for an id by id
CREATE TABLE IF NOT EXISTS id_checks (
  relay UInt32 COMMENT 'The canonical relay.',
  month UInt32 COMMENT 'Month of asked_at, YYYYMM.',
  claim Enum8('known' = 1, 'announced' = 2, 'elsewhere' = 3, 'deleted_target' = 4) COMMENT 'Why the id was asked.',
  ins   UInt16 COMMENT 'Insert day.',
  served        UInt64 COMMENT 'Ids that the relay gave.',
  not_served    UInt64 COMMENT 'Ids that it did not give.',
  not_checkable UInt64 COMMENT 'Ids with no answer that says either.'
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, claim, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The targets of a deletion request that a relay held when the request reached it, by what it did after
CREATE TABLE IF NOT EXISTS deletion_compliance (
  month UInt32 COMMENT 'Month of created_at of the target, YYYYMM.',
  relay UInt32 COMMENT 'The canonical relay.',
  kind  UInt16 COMMENT 'Kind of the target.',
  told  UInt64 COMMENT 'Targets that the relay held when the request reached it.',
  still_served    UInt64 COMMENT 'Of them, those that it served to a later spot check.',
  still_announced UInt64 COMMENT 'Of them, those that a later audit found in its NIP-77 set.',
  removed         UInt64 COMMENT 'Of them, those that it no longer has; the rest of told is unknown.',
  as_of UInt16 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, relay, kind)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- Events whose copy is gone from every relay that was seen holding them. No restricted kind
CREATE TABLE IF NOT EXISTS no_holder_left (
  month UInt32 COMMENT 'Month of created_at, YYYYMM.',
  kind  UInt16 COMMENT 'Event kind.',
  events      UInt64 COMMENT 'Events with at least one holder.',
  not_audited UInt64 COMMENT 'Of them, those with a holder that no ok audit covered after its first sighting: unknown.',
  caused      UInt64 COMMENT 'Of them, those with a holder whose copy is gone for a stated cause.',
  none_left   UInt64 COMMENT 'Of them, those gone from every holder, each audited, with the cause unexplained.',
  as_of UInt16 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, kind)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The events that a relay was expected to hold, and those missing on it
CREATE TABLE IF NOT EXISTS selective_absence (
  month UInt32 COMMENT 'Month of created_at, YYYYMM.',
  relay UInt32 COMMENT 'The canonical relay.',
  kind  UInt16 COMMENT 'Event kind.',
  expected UInt64 COMMENT 'Events that the relay was expected to hold.',
  refused_or_never UInt64 COMMENT 'Of them, those that it never served.',
  removed  UInt64 COMMENT 'Of them, those that it served before and an audit found gone, with the cause unexplained.',
  audited  UInt64 COMMENT 'Of them, those inside an ok audit of the relay: the denominator of removed.',
  as_of UInt16 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, relay, kind)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The same per author, for the cells with 20 expected events or more on 5 days or more. Written once per month, after
-- its last slice, because the days of two slices do not add
CREATE TABLE IF NOT EXISTS selective_absence_author (
  month UInt32 COMMENT 'Month of created_at, YYYYMM.',
  relay UInt32 COMMENT 'The canonical relay.',
  author FixedString(32) COMMENT 'The author.',
  kind  UInt16 COMMENT 'Event kind.',
  expected UInt64 COMMENT 'Events of the author that the relay was expected to hold.',
  days     UInt16 COMMENT 'Distinct created_at days of the expected events.',
  refused_or_never UInt64 COMMENT 'Of the expected events, those that it never served.',
  removed  UInt64 COMMENT 'Of the expected events, those that it served before and an audit found gone, with the cause unexplained.',
  audited  UInt64 COMMENT 'Of the expected events, those inside an ok audit of the relay: the denominator of removed.',
  as_of UInt16 COMMENT 'Insert day of the run.'
) ENGINE = MergeTree PARTITION BY month ORDER BY (month, relay, author, kind)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- The body rows of the month of a run, in the order of its slices: the key of events begins with the kind and the author
CREATE TABLE IF NOT EXISTS month_bodies (
  kind        UInt16               COMMENT 'Event kind.',
  pubkey      FixedString(32)      COMMENT 'The author.',
  created_at  UInt64               COMMENT 'created_at of the event.',
  id          FixedString(32)      COMMENT 'Event id.',
  content_len UInt32               COMMENT 'Bytes of content as received.',
  tags        Array(Array(String)) COMMENT 'The d and expiration tags.',
  ver         UInt32               COMMENT 'Which row of a key counts: the one with the highest number, as in events.',
  ins         UInt16               COMMENT 'Insert day of the row.'
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The events of one month, as the monthly tables read them (docs/spec/statistics.md#month-events), made new at each run: no
-- fsync, and no view reads it
CREATE TABLE IF NOT EXISTS month_events (
  created_at UInt64 COMMENT 'created_at of the event.',
  id         FixedString(32) COMMENT 'Event id.',
  kind       UInt16 COMMENT 'Event kind.',
  pubkey     FixedString(32) COMMENT 'The author; 32 zero bytes: no body row.',
  size       UInt32 COMMENT 'Bytes of the content.',
  d          String COMMENT 'The d tag of an addressable event.',
  restricted UInt8 COMMENT '1: a relay serves the kind only to a party.',
  superseded UInt8 COMMENT '1: a version that is not the current one.',
  deleted    UInt8 COMMENT '1: its author asked to delete it, or it is a request to vanish.',
  vanished   Array(UInt32) COMMENT 'Of the canonical relays in copies those that its author vanished from at or after it; 0: every relay.',
  expires    UInt64 COMMENT 'When it expires, Unix seconds; 0: never.',
  list_known UInt8 COMMENT '1: the relay list of the author at created_at is held with its tags.',
  write_relays Array(UInt32) COMMENT 'Of the canonical relays in copies those that this list names to write.',
  first      DateTime64(3, 'UTC') COMMENT 'Its first sighting anywhere.',
  copies     Array(Tuple(relay UInt32, given UInt8, served UInt8, audited UInt8, since DateTime64(3, 'UTC'),
                         own Array(DateTime64(3, 'UTC')), open UInt8,
                         removed Enum8('' = 0, 'retention' = 1, 'superseded' = 2, 'deleted' = 3, 'expired' = 4, 'unexplained' = 5)))
    COMMENT 'One per canonical relay seen holding it: given, a copy came from there, by any source; served, to this installation; audited, an ok audit of the relay asked for it after its first sighting there; since, that sighting; own, the first time of each method that gave it to this installation; open, an anonymous session got it there; removed, the cause of a removal in force, empty for none.'
) ENGINE = MergeTree ORDER BY (created_at, id)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The working table of the month step of the two above, made new at each run: no synced insert, and no view reads it
CREATE TABLE IF NOT EXISTS absence_pairs (
  relay UInt32 COMMENT 'The canonical relay.',
  author FixedString(32) COMMENT 'The author.',
  kind  UInt16 COMMENT 'Event kind.',
  created_at UInt64 COMMENT 'created_at of the event.',
  id    FixedString(32) COMMENT 'Event id.',
  class Enum8('present' = 1, 'refused_or_never' = 2, 'removed' = 3, 'out' = 4) COMMENT 'What the relay did with the event; out: fewer than three other relays served it, so the pair counts for the rate of the list alone.',
  audited  UInt8 COMMENT '1: inside an ok audit of the relay.',
  declared UInt8 COMMENT '1: the relay is a declared write relay of the author at created_at.',
  served   UInt8 COMMENT '1: the relay served the event to this installation, so it is expected there whatever the author declares.',
  reached  UInt8 COMMENT '1: a sighting of the event on the relay, by any method and source.'
) ENGINE = MergeTree ORDER BY (relay, author, kind)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The graph tables of v0.10 (docs/spec/statistics.md#v010): the counts per key and the ranking. The follows and the mutes
-- are in list_span.

-- What the author document and the NIP-85 assertions count per key: one row per key and insert day
CREATE TABLE IF NOT EXISTS author_counts (
  pubkey         FixedString(32) COMMENT 'The key.',
  ins            UInt16 COMMENT 'Insert day.',
  first_ca       UInt64 COMMENT 'Smallest created_at of the new events of the key, those of one_time_kinds and of the restricted kinds left out; 18446744073709551615: none.',
  posts          UInt64 COMMENT 'New kind 1 events of the key that are no reply.',
  replies        UInt64 COMMENT 'New kind 1 events of the key that are a reply.',
  reactions_recd UInt64 COMMENT 'New kind 7 events of other authors whose last p tag is the key.',
  reports_recd   UInt64 COMMENT 'New kind 1984 events of other authors that name the key.',
  reports_sent   UInt64 COMMENT 'New kind 1984 events of the key.'
) ENGINE = ReplacingMergeTree ORDER BY (pubkey, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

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

-- The working tables of a run of the ranking, which each run makes new (docs/spec/statistics.md#rank-steps).

CREATE TABLE IF NOT EXISTS rank_seeds (
  pubkey FixedString(32) COMMENT 'A seed.'
) ENGINE = MergeTree ORDER BY pubkey SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS rank_targets (
  place     UInt32          COMMENT 'Place of the key among the followed keys in byte order, from 0.',
  target    FixedString(32) COMMENT 'A key that a list of the graph follows.',
  followers UInt32          COMMENT 'Its followers in the graph.'
) ENGINE = MergeTree ORDER BY target SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS rank_follows (
  author FixedString(32) COMMENT 'The follower.',
  place  UInt32          COMMENT 'The followed key: its place in rank_targets.'
) ENGINE = MergeTree ORDER BY author SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS rank_nodes (
  node      UInt32          COMMENT 'Place of the key among the keys of the graph in byte order, from 0.',
  pubkey    FixedString(32) COMMENT 'A key of a follow, or a seed.',
  followers UInt32          COMMENT 'Its followers in the graph.',
  place     UInt32          COMMENT 'Its place in rank_targets; 0 with no follower.',
  follows   UInt32          COMMENT 'The keys that it follows in the graph.',
  listed    UInt8           COMMENT '1: it has a follow list at the cut whose follows are known.',
  list_at   UInt64          COMMENT 'created_at of that list; 0: none.'
) ENGINE = MergeTree ORDER BY pubkey SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS rank_scores (
  node     UInt32  COMMENT 'The node.',
  score    Float64 COMMENT 'Its score.',
  rank     UInt8   COMMENT 'The scaled rank, 0 to 100.',
  position UInt32  COMMENT '1: the largest score; equal scores by key.'
) ENGINE = MergeTree ORDER BY node SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The zap tables of v0.10 (docs/spec/statistics.md#zap-month): the amounts that kind 9735 receipts state. A receipt is
-- a claim of its publisher: nothing here is verified.

-- The receipt that counts of each invoice, so that an invoice counts once. No view reads it. The key begins with the
-- time in the invoice, so the invoices of a day lie together, and a day reads few of the rows
CREATE TABLE IF NOT EXISTS zap_invoice (
  invoice FixedString(16) COMMENT 'The 7 characters after the separator of the invoice, its time in bech32, then 9 bytes of the SHA-256 of the invoice, both in lower case.',
  first   SimpleAggregateFunction(min, Tuple(UInt16, UInt64, FixedString(8))) COMMENT 'Insert day, created_at and the first 8 bytes of the id of its first valid receipt, the lowest of the three.'
) ENGINE = AggregatingMergeTree ORDER BY invoice
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS zap_month (
  month       UInt32 COMMENT 'Month of created_at of the receipt, YYYYMM.',
  target_type Enum8('p' = 1, 'e' = 2, 'P' = 3) COMMENT 'What target is: the receiver, the zapped event or the stated sender.',
  target      FixedString(32) COMMENT 'The key or the event id.',
  ins         UInt16 COMMENT 'Insert day.',
  receipts    UInt64 COMMENT 'Receipts that count: valid, not repeated, and in no class below.',
  msat        UInt64 COMMENT 'The sum of their amounts.',
  amounts     Array(UInt64) COMMENT 'Their amounts, for the median.',
  invalid     UInt64 COMMENT 'Receipts with no valid amount or with a request that does not match.',
  repeated    UInt64 COMMENT 'Receipts of an invoice that counted before.',
  implausible UInt64 COMMENT 'Receipts above 1,000,000 sats.',
  self_n      UInt64 COMMENT 'Receipts whose stated sender is the receiver.',
  self_msat   UInt64 COMMENT 'The sum of their amounts.',
  recv_n      UInt64 COMMENT 'Receipts that the receiver signed.',
  recv_msat   UInt64 COMMENT 'The sum of their amounts.'
) ENGINE = ReplacingMergeTree ORDER BY (month, target_type, target, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- Each receipt in one row and in one of its counts, also a receipt that names nobody
CREATE TABLE IF NOT EXISTS zap_signer_month (
  month       UInt32 COMMENT 'Month of created_at of the receipt, YYYYMM.',
  signer      FixedString(32) COMMENT 'The key that signed the receipts.',
  ins         UInt16 COMMENT 'Insert day.',
  receipts    UInt64 COMMENT 'Receipts that count, as in zap_month.',
  invalid     UInt64 COMMENT 'Receipts with no valid amount or with a request that does not match.',
  repeated    UInt64 COMMENT 'Receipts of an invoice that counted before.',
  implausible UInt64 COMMENT 'Receipts above 1,000,000 sats.',
  self_n      UInt64 COMMENT 'Receipts whose stated sender is the receiver.',
  recv_n      UInt64 COMMENT 'Receipts that the receiver signed.',
  unknown     UInt64 COMMENT 'Receipts stored at meta: with no tags, what they state is not known.'
) ENGINE = ReplacingMergeTree ORDER BY (month, signer, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
