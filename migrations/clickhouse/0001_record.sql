-- online
-- The whole ClickHouse schema (docs/spec/data.md#fold): the record tables and the locators, the relay map, the
-- census record, the statistics tables, the SQL users with their grants, the limits of the two readers, and the
-- views of bb.
-- Until the tag 0.1.0 a schema change edits this file in place, with the DDL of docs/spec/ and SCHEMA.md: no second
-- file, and no ALTER TABLE, DROP or RENAME. migrate refuses a database that an earlier content of this file made, and
-- it is built again.
-- A table name has no database: migrate runs each statement in the database of its engine URL (bigbrotr in an
-- installation, t_<unix>_<random> in a test) and puts that name in place of every bigbrotr. of a statement, so the
-- source query of the dictionary reads the table of its own database. The views go to bb, which in a test database D
-- is D itself with the prefix bb_ (D.bb_event), so that the drop of D removes them and their grants.
-- {password:String} is the password of the engine URL; the user step of migrate then sets the one of each secret
-- file ch_<user>. {reads_threads:UInt64} is half the cores of the ClickHouse host, {quarter_threads:UInt64} half of
-- that: migrate writes both into the text, because the engine takes no query parameter in a SETTINGS clause.
-- Each statement is safe to run again: ClickHouse has no transaction, so a migrate that stopped half way runs the
-- whole file again on its next start. The users, the settings profiles, the resource and the workloads belong to the
-- whole server, and every test database runs this file on the shared engines: each of their statements gives its
-- object the definition of this file on a server that has another one, and takes nothing from another database
-- (docs/spec/data.md#global-objects, docs/spec/code.md#isolation).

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
         min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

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
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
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
SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS by_author (                -- everything of an author, newest first
  pk8        FixedString(8) CODEC(ZSTD(3)),
  created_at UInt64         CODEC(Delta, ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  id8        FixedString(8) CODEC(ZSTD(3)),
  restricted UInt8          MATERIALIZED kind IN ({restricted_kinds})
) ENGINE = ReplacingMergeTree
PARTITION BY restricted
ORDER BY (pk8, created_at, kind, id8)
SETTINGS index_granularity = 1024, min_compress_block_size = 16384, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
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

-- The loaded map: an address without a row is its own canonical relay. The source user canon_loader is defined in
-- deploy/clickhouse/users.d, never here. OR REPLACE, as for a view: a dictionary holds no row of the record, and a
-- run again leaves exactly the definition of this file, never an older one.
-- version: that of the loaded map, the same in each row, so that a job knows by which map its statements count.
CREATE OR REPLACE DICTIONARY canon (relay UInt64, canonical UInt32, version UInt32)   -- a simple dictionary key is UInt64
PRIMARY KEY relay
SOURCE(CLICKHOUSE(USER 'canon_loader'
                  QUERY 'SELECT toUInt64(relay), argMax(canonical, version), (SELECT max(version) FROM bigbrotr.relay_canon)
                         FROM bigbrotr.relay_canon GROUP BY relay'))
-- LIFETIME(0): the dictionary never reloads by itself.
LAYOUT(HASHED()) LIFETIME(0);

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
-- on it; a repair computes it again with their SELECT (docs/spec/data.md#collect-span). No fsync, as the locators.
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

-- Not a view of bb: the relays of the current kind 10002 of each author
CREATE OR REPLACE VIEW relay_list AS
SELECT pubkey, url, if(l.marker = 'other', '', toString(l.marker)) AS marker FROM bigbrotr.write_relay_span AS l FINAL
WHERE t_to = 18446744073709551615 AND url != '';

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

-- Not a view of bb: the kinds whose events make no author (docs/spec/statistics.md#author-kind)
CREATE OR REPLACE VIEW one_time_kinds AS SELECT kind FROM bigbrotr.kinds WHERE has(marks, 'one_time_key');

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
  vanished   Array(UInt32) COMMENT 'The canonical relays that its author vanished from at or after it; 0: every relay.',
  expires    UInt64 COMMENT 'When it expires, Unix seconds; 0: never.',
  list_known UInt8 COMMENT '1: the relay list of the author at created_at is held with its tags.',
  write_relays Array(UInt32) COMMENT 'The canonical relays that this list names to write.',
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

-- Not a view of bb: the rows of absence_pairs that are expected on their relay. The relay served the event, or the
-- author declares it and keeps to the list: at least 80% of the pairs of the month with their other declared write
-- relays reached those relays, and there is one.
CREATE OR REPLACE VIEW expected_pairs AS
WITH lists AS (
  SELECT author, relay, sum(n) OVER of_author - n AS others, sum(got) OVER of_author - got AS there
  FROM (SELECT author, relay, count() AS n, countIf(reached) AS got FROM bigbrotr.absence_pairs
        WHERE declared GROUP BY author, relay)
  WINDOW of_author AS (PARTITION BY author))
SELECT relay, author, kind, created_at, class, audited
FROM bigbrotr.absence_pairs
WHERE class != 'out'
  AND (served OR declared AND (author, relay) IN (SELECT author, relay FROM lists WHERE others > 0 AND there * 5 >= others * 4));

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

-- The writer users. A grant names the database of the engine URL or one system table, never system.* or *.*.

-- The writer user of collect (docs/spec/code.md#isolation). Users are global and every test database migrates
-- at once, so the user is created only when missing, and one setting of it is set here. Its password is the one of the
-- engine URL that migrate connects with, a development value until init writes the secret files (v0.3).
CREATE USER IF NOT EXISTS collect IDENTIFIED WITH sha256_password BY {password:String};

-- Else each read opens files of every part (docs/spec/api.md#part-statistics). MODIFY keeps the setting of the text index,
-- which maintain sets on this user (docs/spec/config.md#search).
ALTER USER collect MODIFY SETTINGS use_statistics = 0;

-- SELECT and INSERT on the tables of this database only: no DROP, no ALTER, never *.*.
GRANT SELECT, INSERT ON * TO collect;

-- census is the one executor of relay state: collect keeps its database-wide grant, checks
-- included, but never inserts a relay_state_log row (docs/spec/code.md#roles).
REVOKE INSERT ON relay_state_log FROM collect;

-- Their views alone write these three.
REVOKE INSERT ON collect_span FROM collect;
REVOKE INSERT ON session_span FROM collect;
REVOKE INSERT ON check_day FROM collect;

-- collect inserts into no table of the questions either: maintain fills them, and migrate fills kinds.
REVOKE INSERT ON kinds FROM collect;
REVOKE INSERT ON headline_log FROM collect;
REVOKE INSERT ON deletion_log FROM collect;
REVOKE INSERT ON seen_day FROM collect;
REVOKE INSERT ON facet_month FROM collect;
REVOKE INSERT ON facet_day FROM collect;
REVOKE INSERT ON cited_day FROM collect;
REVOKE INSERT ON author_volume_month FROM collect;
REVOKE INSERT ON author_month_work FROM collect;
REVOKE INSERT ON author_cohort FROM collect;
REVOKE INSERT ON author_dist FROM collect;
REVOKE INSERT ON holder_month FROM collect;
REVOKE INSERT ON holder_groups FROM collect;
REVOKE INSERT ON relay_list_stats FROM collect;
REVOKE INSERT ON relay_first FROM collect;
REVOKE INSERT ON restricted_served FROM collect;
REVOKE INSERT ON relay_census_day FROM collect;
REVOKE INSERT ON relay_reach FROM collect;

-- The disks: their volume, which doctor and the governor read (crates/store/src/disk.rs, docs/spec/flow.md#disk), and
-- with the uptime of the kernel in system.asynchronous_metrics whether a role sees the disk that ClickHouse writes
-- (docs/spec/flow.md#one-sync). The three tables hold no row of any database.

GRANT SELECT ON system.disks TO collect;
GRANT SELECT ON system.storage_policies TO collect;
GRANT SELECT ON system.asynchronous_metrics TO collect;

-- The signals of each governor tick (docs/spec/flow.md#governor): system.parts (P and the "auto" disk thresholds),
-- system.metrics (M) and system.events (the delayed and rejected inserts). system.parts shows only the parts of
-- tables the user may read, and the other two hold server counters, no row of any database.

GRANT SELECT ON system.parts TO collect;
GRANT SELECT ON system.metrics TO collect;
GRANT SELECT ON system.events TO collect;

-- Whether an insert with a chain query id still runs, which doctor reads in the collect service
-- (docs/spec/data.md#writer-stopped, docs/spec/cli.md#doctor). The column query_id only: user, query and KILL QUERY
-- stay refused (ACCESS_DENIED), and no other user gets it, because a chain id ends in the token of chain_token.

GRANT SELECT(query_id) ON system.processes TO collect;

-- The parts that the engine set aside: doctor in the collect service counts the broken parts of the record tables
-- (docs/spec/cli.md#doctor, docs/spec/data.md#write-chain). system.detached_parts shows only the parts of tables the
-- user may read, and holds no query and no error text.

GRANT SELECT ON system.detached_parts TO collect;

-- What the server started with, which maintain compares with the files of the installation (docs/spec/config.md#reload):
-- one macro of the release. system.macros holds no other value of it, and no row of any database.

GRANT SELECT ON system.macros TO collect;

-- The error counts of the governor tick: an insert that ClickHouse refuses for free disk (code 243,
-- NOT_ENOUGH_SPACE) leaves RejectedInserts as it was, and only system.errors counts it by its code
-- (docs/spec/flow.md#governor, #1936). The columns name, value and remote only: last_error_message,
-- last_error_format_string, last_error_trace and query_id can hold the text or the id of a query of another user, so
-- they stay refused (ACCESS_DENIED), and no other user gets the grant (docs/spec/security.md, "A reader cannot hold a
-- query id of the writer").

GRANT SELECT(name, value, remote) ON system.errors TO collect;

-- The writer user of census (docs/spec/code.md#roles). Users are global and every test database migrates at once,
-- so the user is created only when missing, and one setting of it is set here; the user step of migrate sets its password from
-- the secret file ch_census (docs/spec/deploy.md#secrets).
CREATE USER IF NOT EXISTS census IDENTIFIED WITH sha256_password BY {password:String};

ALTER USER census MODIFY SETTINGS use_statistics = 0;  -- as collect

-- census reads the database and inserts only into its own tables and the copies; never into events, sightings,
-- sessions, transitions or samples. Each grant names a table of this database only, never *.*.
GRANT SELECT ON * TO census;

GRANT INSERT ON rounds TO census;
GRANT INSERT ON checks TO census;
GRANT INSERT ON relay_latest TO census;
GRANT INSERT ON relays TO census;
GRANT INSERT ON hosts TO census;
GRANT INSERT ON relay_state_log TO census;
GRANT INSERT ON docs TO census;
GRANT INSERT ON certs TO census;
GRANT INSERT ON ip_info TO census;
GRANT INSERT ON alias_tests TO census;

-- As for collect: the disk that ClickHouse writes, for its one sync (docs/spec/flow.md#one-sync).

GRANT SELECT ON system.disks TO census;
GRANT SELECT ON system.storage_policies TO census;
GRANT SELECT ON system.asynchronous_metrics TO census;

-- The read-only SQL surface: the database bb, the CPU workloads, the users reader and reader_public with their
-- settings profiles, and the views (docs/spec/api.md#sql-limits, docs/spec/data.md#views, docs/spec/data.md#presence).

CREATE DATABASE IF NOT EXISTS bb;

-- The CPU share of every read: reads take at most half the cores, and the anonymous ones at most half of those. While
-- both wait for a slot, the operator takes two turns and the anonymous reads one. Never a lower priority for them: a
-- priority is strict, and one long scan of the operator would end each anonymous read by its time.
-- The writers have no workload: a query with none is not scheduled, so a writer never waits for a CPU slot.
-- Replaced, so a server with other values takes these: the engine has no ALTER WORKLOAD, and a replaced workload keeps
-- its children. migrate skips each one that the server holds like this: a replace and the reads in flight wait for each
-- other (docs/spec/data.md#global-objects).
CREATE OR REPLACE RESOURCE cpu (MASTER THREAD, WORKER THREAD);
CREATE OR REPLACE WORKLOAD all;
CREATE OR REPLACE WORKLOAD reads IN all SETTINGS priority = 1, max_concurrent_threads = {reads_threads:UInt64};
CREATE OR REPLACE WORKLOAD reads_operator IN reads SETTINGS priority = 0;
CREATE OR REPLACE WORKLOAD reads_public IN reads SETTINGS weight = 0.5, max_concurrent_threads = {quarter_threads:UInt64};

-- The jobs of maintain and of an operator: at most a quarter of the cores, after the reads.
CREATE OR REPLACE WORKLOAD jobs IN all SETTINGS priority = 2, max_concurrent_threads = {quarter_threads:UInt64};

-- The limits of one statement of a job: its SELECT and INSERT ... SELECT name this profile, and no user has it
-- (docs/spec/flow.md#jobs-limits). Above its memory the statement fails alone, so the writer keeps its own.
CREATE SETTINGS PROFILE IF NOT EXISTS bb_jobs;
ALTER SETTINGS PROFILE bb_jobs SETTINGS
    max_memory_usage = 5333333333,                     -- start values, for a share of 16 GB
    max_bytes_before_external_group_by = 2666666666,
    max_bytes_before_external_sort = 2666666666,
    workload = 'jobs';

-- readonly = 2 lets a query set every setting that has no constraint: each setting that would pass a limit is CONST
-- (docs/spec/api.md#sql-limits). A profile is created empty when it is missing and then set whole, so a server with
-- an older one takes these values and keeps the id that reader names; CREATE ... OR REPLACE would give it a new id,
-- and reader would have no profile.

CREATE SETTINGS PROFILE IF NOT EXISTS bb_reader;
ALTER SETTINGS PROFILE bb_reader SETTINGS
    readonly = 2,                              -- SELECT; SET only inside these constraints
    max_execution_time = 600 MIN 1 MAX 3600,   -- a session may raise it, up to one hour; 0 (no limit) is refused
    max_memory_usage = 4000000000 CONST,
    max_threads = 4 MIN 1 MAX 4,
    max_concurrent_queries_for_user = 16 CONST,  -- the operator's slots (start value)
    use_concurrency_control = 1 CONST,         -- 0 takes the query out of the CPU workload
    max_result_bytes = 1000000000 CONST,
    use_statistics = 0,                        -- else each statement reads files of every part of a table with a new part
    workload = 'reads_operator' CONST;

-- A query of reader that reaches a limit fails with an error, never with a short answer that looks complete
-- (docs/spec/api.md#overflow). readonly = 2 lets reader set every limit that has no constraint (max_result_rows,
-- max_rows_to_read, ...), so each of the 11 overflow modes of ClickHouse 26.8 is 'throw' with CONST: a SETTINGS
-- clause, a SET or an HTTP parameter with 'break' (or 'any') is refused, and 'throw' itself is accepted.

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

-- The CREATE names the password only, and leaves a reader that is already there as it is, with any password and any
-- number of them. The first ALTER sets the one password and nothing else, so the profile list is never short while
-- another test reads. The second ALTER is the one statement that sets the profile list, whole.
CREATE USER IF NOT EXISTS reader IDENTIFIED WITH sha256_password BY {password:String};
ALTER USER reader IDENTIFIED WITH sha256_password BY {password:String};
ALTER USER reader SETTINGS PROFILE 'bb_reader', PROFILE 'bb_reader_modes';

-- The raw tables, the views, and the relay map that every view applies (docs/spec/data.md#canonical). Never *.*.
GRANT SELECT ON bigbrotr.* TO reader;
GRANT SELECT ON bb.* TO reader;
GRANT dictGet ON bigbrotr.canon TO reader;

-- The anonymous reader: serve reads as it for every request with no token, and sends no setting. The whole budget is
-- here, so the engine refuses a read over it whatever serve estimated. readonly = 1 refuses every setting of a query,
-- also one with no CONST.
CREATE SETTINGS PROFILE IF NOT EXISTS bb_public;
ALTER SETTINGS PROFILE bb_public SETTINGS
    readonly = 1,                              -- SELECT only; no query may change a setting
    max_rows_to_read = 20000000 CONST,         -- the anonymous budget (start values)
    max_execution_time = 5 CONST,
    max_memory_usage = 1000000000 CONST,
    max_threads = 2 CONST,
    max_concurrent_queries_for_user = 8,       -- the anonymous slots (start value)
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
    use_statistics = 0 CONST,                  -- as bb_reader
    max_block_size = 1024 CONST,
    max_bytes_before_remerge_sort = 16000000 CONST,   -- blocks of 1,024 rows: else a sort holds each match of a word
    memory_usage_overcommit_max_wait_microseconds = 0 CONST,   -- a wait for memory keeps a CPU slot: refuse at once
    workload = 'reads_public' CONST;
CREATE USER IF NOT EXISTS reader_public IDENTIFIED WITH sha256_password BY {password:String};
ALTER USER reader_public SETTINGS PROFILE 'bb_public';

-- What an answer to an anonymous request reads, by name: the tables and views of the statements of the core, and what
-- stands behind such a view (docs/spec/security.md#public-mode). A view with parameters goes into a statement as its
-- text, so only what stands behind it is here. Every other table is closed: those that a job makes beside a table
-- (`<table>_next`, `<table>_slice`, `<table>_part`) too, where no policy holds, because a policy goes by the name of its
-- table. The test schema::public::the_grants_are_what_an_answer_reads compares the list with the statements.
GRANT SELECT ON bigbrotr.events, SELECT ON bigbrotr.sightings, SELECT ON bigbrotr.sessions,
    SELECT ON bigbrotr.retention, SELECT ON bigbrotr.transitions, SELECT ON bigbrotr.relays,
    SELECT ON bigbrotr.collect_span, SELECT ON bigbrotr.config_log, SELECT ON bigbrotr.id_index,
    SELECT ON bigbrotr.tags, SELECT ON bigbrotr.by_time, SELECT ON bigbrotr.by_author, SELECT ON bigbrotr.by_arrival,
    SELECT ON bigbrotr.relay_canon, SELECT ON bigbrotr.prune_log, SELECT ON bigbrotr.imports,
    SELECT ON bigbrotr.derived_state, SELECT ON bigbrotr.relay_state_log, SELECT ON bigbrotr.rounds,
    SELECT ON bigbrotr.checks, SELECT ON bigbrotr.docs, SELECT ON bigbrotr.certs, SELECT ON bigbrotr.ip_info,
    SELECT ON bigbrotr.relay_latest, SELECT ON bigbrotr.relay_health_day, SELECT ON bigbrotr.kind_day,
    SELECT ON bigbrotr.relay_day, SELECT ON bigbrotr.relay_kind_month, SELECT ON bigbrotr.relay_span,
    SELECT ON bigbrotr.relay_lag, SELECT ON bigbrotr.replication, SELECT ON bigbrotr.author_kind, SELECT ON bigbrotr.coverage_span,
    SELECT ON bigbrotr.coverage_month, SELECT ON bigbrotr.active_authors, SELECT ON bigbrotr.current,
    SELECT ON bigbrotr.deletion, SELECT ON bigbrotr.list_span, SELECT ON bigbrotr.write_relay_span,
    SELECT ON bigbrotr.author_relay, SELECT ON bigbrotr.relay_declared, SELECT ON bigbrotr.overlap,
    SELECT ON bigbrotr.seen_only_here, SELECT ON bigbrotr.replication_month, SELECT ON bigbrotr.delay_first,
    SELECT ON bigbrotr.kinds, SELECT ON bigbrotr.headline_log, SELECT ON bigbrotr.deletion_log, SELECT ON bigbrotr.seen_day,
    SELECT ON bigbrotr.cited_day, SELECT ON bigbrotr.author_volume_month, SELECT ON bigbrotr.author_cohort,
    SELECT ON bigbrotr.author_dist, SELECT ON bigbrotr.relay_reach, SELECT ON bigbrotr.arrival_spread,
    SELECT ON bigbrotr.id_checks, SELECT ON bigbrotr.deletion_compliance, SELECT ON bigbrotr.no_holder_left,
    SELECT ON bigbrotr.selective_absence, SELECT ON bigbrotr.selective_absence_author,
    SELECT ON bigbrotr.author_counts, SELECT ON bigbrotr.rank_runs, SELECT ON bigbrotr.rank,
    SELECT ON bigbrotr.relay_list, SELECT ON bigbrotr.one_time_kinds, SELECT ON bb.event,
    SELECT ON bigbrotr.nip11_facts, SELECT ON bb.session, SELECT ON bigbrotr.stored_facts,
    SELECT ON bigbrotr.session_span, SELECT ON bigbrotr.relay_list_stats, SELECT ON bigbrotr.relay_removal_month,
    SELECT ON bigbrotr.relay_first, SELECT ON bigbrotr.restricted_served, SELECT ON bigbrotr.check_day,
    SELECT ON bigbrotr.zap_month, SELECT ON bigbrotr.zap_signer_month, SELECT ON bigbrotr.relay_census_day,
    SELECT ON bigbrotr.holder_month, SELECT ON bigbrotr.hosts
  TO reader_public;
GRANT dictGet ON bigbrotr.canon TO reader_public;

-- The events of the restricted kinds are not for a reader without a token (docs/spec/security.md#public-mode). The engine
-- adds the condition to each read of this user, also through a view, so no route can forget it. A user with no policy
-- reads every row. {restricted_kinds} is the list of the binary, the one of docs/spec/collect.md#restricted. A granted
-- table with a kind beside an id or an author belongs here: the test schema::public::policy_on_each_table reads the columns.
CREATE ROW POLICY OR REPLACE restricted ON
    bigbrotr.events, bigbrotr.sightings, bigbrotr.by_time, bigbrotr.by_arrival, bigbrotr.current, bigbrotr.list_span,
    bigbrotr.selective_absence_author
  USING kind NOT IN ({restricted_kinds}) TO reader_public;
-- The tables whose key starts with an id or a person: the hidden rows are a partition, so that the rows of a read do not
-- tell that the id is there, or how many this person has (docs/spec/api.md#restricted-cost).
CREATE ROW POLICY OR REPLACE restricted ON
    bigbrotr.id_index, bigbrotr.tags, bigbrotr.by_author, bigbrotr.author_relay, bigbrotr.author_kind
  USING restricted = 0 TO reader_public;

-- Scan views. Each merges with FINAL per partition, so its memory is bounded by the largest month
-- (docs/spec/data.md#exact-counts). A filter on a hex column reads every row the view covers: give a kind and a
-- created_at range, or use a lookup view.

CREATE OR REPLACE VIEW bb.event (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed: any value up to 2^64 - 1.',
  tags        Array(Array(String))                         COMMENT 'The tags; at level meta only the first d of an addressable kind and the first expiration.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level: full keeps everything, lean drops content, meta also drops sig and the tags but d and expiration.',
  received_bytes UInt32                                     COMMENT 'Bytes of content as received, at every level.',
  insert_day  Date                                         COMMENT 'The UTC day the first body row of this id at its level entered.',
  deletion_requested Nullable(Bool)                        COMMENT 'The author asked to delete it (NIP-09), by a request that entered up to as_of of deletion in bb.derived_state; NULL before the first such day.',
  expired     Bool                                         COMMENT 'Its expiration tag (NIP-40) is in the past now.',
  vanish_requested Nullable(Bool)                          COMMENT 'The author asked every relay to vanish (NIP-62, ALL_RELAYS) at or after created_at; NULL as in deletion_requested.'
) AS
WITH (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS received_bytes,
       toDate(e.ins) AS insert_day,
       -- The marks (docs/spec/data.md#current-state). Each is a subquery of its own, never a join of the view: a query
       -- that does not name a mark reads nothing for it. The join kind puts deletion, not the events, in memory.
       toBool(if(asked, e.kind != 5 AND (
            (substring(e.id, 1, 32), e.pubkey) IN (SELECT target, author FROM bigbrotr.deletion WHERE tk = 'e')
            OR ifNull((SELECT max(d.del_ca) FROM bigbrotr.deletion AS d
                       WHERE d.tk = 'a' AND d.target != '' AND d.target = e.coordinate AND d.author = e.pubkey)
                      >= e.created_at, false)), NULL)) AS deletion_requested,
       -- a number of more than 19 digits is never in the past, and 0 is no expiration
       toBool(match(arrayFirst(t -> t[1] = 'expiration', e.tags)[2] AS expiration, '^0*[1-9][0-9]{0,18}$')
              AND toUInt64OrZero(expiration) <= toUnixTimestamp(now())) AS expired,
       toBool(if(asked, ifNull((SELECT max(d.del_ca) FROM bigbrotr.deletion AS d
                                WHERE d.tk = 'v' AND d.scope = '' AND d.author = e.pubkey)
                               >= e.created_at, false), NULL)) AS vanish_requested
FROM (SELECT *, if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
                concat(toString(kind), ':', lower(hex(pubkey)), ':',
                       if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')), '') AS coordinate
      FROM bigbrotr.events FINAL) AS e
SETTINGS do_not_merge_across_partitions_select_final = 1, correlated_subqueries_default_join_kind = 'left'
COMMENT 'One row per event id. Slow: give a kind and a created_at range; one id is bb.event_by_id. content is NULL unless level = full. Exact: rows merged with FINAL, per month.';

CREATE OR REPLACE VIEW bb.sighting (
  id         String        COMMENT 'Event id, lower-case hex.',
  created_at UInt64        COMMENT 'created_at of the event.',
  kind       UInt16        COMMENT 'Kind of the event.',
  relay      String        COMMENT 'The canonical relay: the address, or the relay it is an alias of (relay map).',
  method     String        COMMENT 'How the copy came: live, req, neg (announced by NIP-77, not served) or import.',
  access     String        COMMENT 'anon, or auth when the relay asked for NIP-42 AUTH.',
  import_id  Nullable(UInt16) COMMENT 'The import run that brought the row; NULL for a sighting of this installation.',
  first_seen DateTime64(3) COMMENT 'First arrival over the addresses of the relay, UTC milliseconds; live: local receive time.',
  insert_day Date          COMMENT 'The UTC day the first row of the sighting entered.'
) AS
-- grouped by numbers, and the address joined after it: a group with a text takes twice the CPU and spills sooner
SELECT lower(hex(g.id)) AS id, g.created_at AS created_at, g.kind AS kind, r.url AS relay,
       replaceOne(toString(g.method), '_auth', '') AS method,
       if(endsWith(toString(g.method), '_auth'), 'auth', 'anon') AS access,
       nullIf(g.src, 0) AS import_id, CAST(g.first_seen AS DateTime64(3)) AS first_seen,
       toDate(g.ins) AS insert_day
FROM (SELECT s.created_at AS created_at, s.id AS id,
             dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(s.relay), s.relay) AS canonical,
             s.method AS method, s.src AS src, CAST(any(s.kind) AS UInt16) AS kind,
             min(s.first_seen) AS first_seen, min(s.ins) AS ins
      FROM bigbrotr.sightings AS s
      GROUP BY s.created_at, s.id, canonical, s.method, s.src) AS g
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = g.canonical
COMMENT 'One row per event, canonical relay, method, access and import run. Slow: give a kind and a created_at range; one id is bb.sightings_of. Exact: grouped by the key.';

-- What the latest NIP-11 document of each address states, for bb.relay and bb.retention_horizon: an address whose latest
-- check got no document has no row. Not a view of bb.
CREATE OR REPLACE VIEW nip11_facts AS
SELECT l.relay AS relay, d.facts AS facts
FROM (SELECT relay, argMax(tuple(doc), at).1 AS doc   -- a tuple: argMax itself skips a NULL
      FROM bigbrotr.relay_latest WHERE type = 'nip11' GROUP BY relay) AS l
INNER JOIN (SELECT sha256, argMax(facts, rule_version) AS facts FROM bigbrotr.docs GROUP BY sha256) AS d
        ON d.sha256 = l.doc;

-- Where the address databases of the user put each address, by the checks up to {until}: the AS and the country, each of
-- the edition that the newest row of its own check names, because the two come from two databases. A row counts at any
-- age: an address is looked up when it is new and when an edition is new, not in each round. Not a view of bb.
CREATE OR REPLACE VIEW address_place AS
SELECT c.address AS ip, anyIf(i.asn, c.type = 'net') AS asn, anyIf(toStringCutToZero(i.country), c.type = 'geo') AS country
FROM (SELECT assumeNotNull(ip) AS address, type, argMax(ifNull(toString(ip_edition), ''), at) AS edition
      FROM bigbrotr.checks
      WHERE type IN ('net', 'geo') AND method < 128 AND status = 'ok' AND ip IS NOT NULL AND at < {until:DateTime64(3)}
      GROUP BY address, type) AS c
INNER JOIN (SELECT ip, toString(edition) AS edition, asn, country FROM bigbrotr.ip_info FINAL) AS i
        ON i.ip = c.address AND i.edition = c.edition
GROUP BY c.address;

CREATE OR REPLACE VIEW bb.relay (
  relay_id          UInt32                   COMMENT 'Registry number of the address.',
  url               String                   COMMENT 'The address: canonical URL with its path.',
  relay             String                   COMMENT 'The relay that the address counts as in every other view (relay map): url itself unless an alias.',
  network           Enum8('clearnet' = 1, 'tor' = 2, 'i2p' = 3, 'loki' = 4, 'import' = 5) COMMENT 'Network of the address; import for the pseudo relay of an import.',
  state             Nullable(Enum8('active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4)) COMMENT 'State from the latest relay_state_log row; NULL when the address has none.',
  state_reason      Nullable(String)         COMMENT 'Reason of the latest row that changed the state, such as down-7d or refused-30d for a dormant relay; NULL when no row did.',
  health            Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3)) COMMENT 'Health from the latest relay_state_log row; NULL when the address has none.',
  round_outcome     Nullable(Enum8('answered' = 1, 'limited' = 2, 'failed' = 3, 'refused' = 4, 'unknown' = 5)) COMMENT 'Outcome of the latest census round that changed it; NULL when no round wrote a row.',
  alias_of          Nullable(String)         COMMENT 'The canonical relay of the target when state = alias, else NULL.',
  discovered_at     DateTime64(3)            COMMENT 'When the address entered the registry, UTC milliseconds.',
  discovered_source String                   COMMENT 'Where the address was found first.',
  software          Nullable(String)         COMMENT 'The software that the latest NIP-11 document of the address states; NULL with no document, or when it states none.',
  version           Nullable(String)         COMMENT 'The version that the same document states.'
) AS
SELECT r.id AS relay_id, r.url AS url, c.url AS relay, r.network AS network,
       CAST(nullIf(toString(l.state), '')
            AS Nullable(Enum8('active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4))) AS state,
       nullIf(toString(l.state_reason), '') AS state_reason,
       CAST(nullIf(toString(l.health), '')
            AS Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3))) AS health,
       CAST(nullIf(toString(l.round_outcome), '')
            AS Nullable(Enum8('answered' = 1, 'limited' = 2, 'failed' = 3, 'refused' = 4, 'unknown' = 5)))
         AS round_outcome,
       if(l.state = 'alias', a.url, NULL) AS alias_of, r.discovered_at AS discovered_at,
       toString(r.discovered_source) AS discovered_source,
       JSONExtract(f.facts, 'software', 'Nullable(String)') AS software,
       JSONExtract(f.facts, 'version', 'Nullable(String)') AS version
FROM bigbrotr.relays AS r FINAL
LEFT JOIN (SELECT relay, argMax(to_state, at) AS state, argMaxIf(reason, at, from_state != to_state) AS state_reason,
                  argMax(health, at) AS health, argMax(round_outcome, at) AS round_outcome,
                  argMax(alias_of, at) AS alias_of
           FROM bigbrotr.relay_state_log GROUP BY relay) AS l ON l.relay = r.id
LEFT JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS c
       ON c.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.id), r.id)
LEFT JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS a
       ON a.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(l.alias_of), l.alias_of)
LEFT JOIN bigbrotr.nip11_facts AS f ON f.relay = r.id
SETTINGS join_use_nulls = 0
COMMENT 'One row per relay address, with its latest state. url is the address; relay applies the relay map.';

CREATE OR REPLACE VIEW bb.session (
  id            UInt64                          COMMENT 'Session id, never reused.',
  url           String                          COMMENT 'The address that was asked (no relay map: the address is the fact).',
  relay_id      UInt32                          COMMENT 'Registry number of the address.',
  access        Enum8('anon' = 1, 'auth' = 2)   COMMENT 'anon, or auth after NIP-42 AUTH.',
  method        Enum8('live' = 1, 'req' = 2, 'neg' = 3) COMMENT 'live (arrival window), req (REQ walk) or neg (NIP-77).',
  filter        String                          COMMENT 'The filter as JSON: since and until (the asked window), skipped or kept kinds, saturated seconds; listed: the list of kinds asked, a name of bb.kind_list.',
  t_from        UInt64                          COMMENT 'req, neg: start of the created_at window covered, included.',
  t_to          UInt64                          COMMENT 'req, neg: end of the created_at window covered, excluded; t_from = t_to covers nothing.',
  started       DateTime64(3)                   COMMENT 'When the session started; live: start of the arrival window covered.',
  ended         Nullable(DateTime64(3))         COMMENT 'When the session ended; NULL while it is open.',
  found         UInt64                          COMMENT 'Copies or ids found.',
  missing       UInt64                          COMMENT 'neg: ids unserved by the relay (docs/spec/collect.md#nip77).',
  remote_ids    Nullable(UInt64)                COMMENT 'neg: size of the set of the relay for the finished pieces; NULL for req and live.',
  bytes         UInt64                          COMMENT 'Bytes received in the session.',
  messages      UInt64                          COMMENT 'Relay messages received.',
  pages         UInt32                          COMMENT 'REQ pages or NEG-MSG rounds.',
  rejected      Map(String, UInt32)             COMMENT 'Copies not stored, by reason.',
  unserved      Array(String)                   COMMENT 'neg: the first 100 unserved ids, lower-case hex.',
  tls           Enum8('none' = 0, 'verified' = 1) COMMENT 'ws, or wss with a valid chain.',
  status        Enum8('open' = 0, 'ok' = 1, 'interrupted' = 2, 'saturated' = 3, 'refused_auth' = 4,
                      'refused_size' = 5, 'refused_age' = 6, 'refused' = 7, 'violation' = 8,
                      'no_credit' = 9, 'inconsistent' = 10) COMMENT 'How the session ended (docs/spec/data.md#sessions).',
  compared      Nullable(UInt64)                COMMENT 'Audit: ids of the local set that it compared with the relay; NULL for every other session.',
  missing_known UInt64                          COMMENT 'req: known ids of the walked stretches that the walk did not return.'
) AS
SELECT s.id AS id, r.url AS url, s.relay AS relay_id, s.access AS access, s.method AS method, s.filter AS filter,
       s.t_from AS t_from, s.t_to AS t_to, s.started AS started,
       if(s.status = 'open', NULL, s.ended) AS ended, s.found AS found, s.missing AS missing,
       if(s.method = 'neg', s.remote_ids, NULL) AS remote_ids, s.bytes AS bytes, s.messages AS messages,
       s.pages AS pages,
       CAST(s.rejected, 'Map(String, UInt32)') AS rejected, arrayMap(x -> lower(hex(x)), s.unserved) AS unserved,
       s.tls AS tls, s.status AS status, nullIf(s.compared, 0) AS compared, s.missing_known AS missing_known
FROM bigbrotr.sessions AS s FINAL
LEFT JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = s.relay
SETTINGS do_not_merge_across_partitions_select_final = 1, join_use_nulls = 0
COMMENT 'One row per session, the proof of coverage: what was asked of which address, over which window, and how it ended. Slow: give a relay_id. Exact: rows merged with FINAL.';

CREATE OR REPLACE VIEW bb.kind_list (
  kind_list String        COMMENT 'The name of the list: the listed of bb.session.filter.',
  kinds     Array(UInt16) COMMENT 'The kinds, ascending.'
) AS
SELECT k.name AS kind_list, k.kinds AS kinds
FROM bigbrotr.kind_lists AS k FINAL
COMMENT 'One row per list of kinds that a live subscription named. A live session with a list says nothing of a kind outside it.';

CREATE OR REPLACE VIEW bb.spot_check (
  id         String        COMMENT 'The event id asked, lower-case hex.',
  created_at UInt64        COMMENT 'created_at of the event.',
  kind       UInt16        COMMENT 'Kind of the event.',
  relay      String        COMMENT 'The canonical relay of the address asked (relay map).',
  session    UInt64        COMMENT 'The session whose spot check asked the id (bb.session).',
  claim      Enum8('known' = 1, 'announced' = 2, 'elsewhere' = 3, 'deleted_target' = 4) COMMENT 'Why the id was asked.',
  outcome    Enum8('served' = 1, 'not_served' = 2, 'not_checkable' = 3) COMMENT 'What the relay did with the request.',
  asked_at   DateTime64(3) COMMENT 'The last request for the id, UTC milliseconds.',
  insert_day Date          COMMENT 'The UTC insert day of the epoch that wrote the row.'
) AS
SELECT lower(hex(s.id)) AS id, s.created_at AS created_at, s.kind AS kind, r.url AS relay, s.session AS session,
       s.claim AS claim, s.outcome AS outcome, s.asked_at AS asked_at, toDate(s.ins) AS insert_day
FROM bigbrotr.samples AS s FINAL
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(s.relay), s.relay)
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'One row per id that a spot check asked a relay again, with the claim and the outcome. Exact: rows merged with FINAL, per month.';

CREATE OR REPLACE VIEW bb.relay_check_latest (
  relay      String        COMMENT 'The canonical relay (relay map).',
  type       Enum8('open' = 1, 'read' = 2, 'write' = 3, 'nip11' = 4, 'http' = 5, 'dns' = 6, 'ssl' = 7, 'net' = 8,
                  'geo' = 9, 'stored' = 10, 'retained' = 11) COMMENT 'The check; dns, ssl, net and geo are checks of the host of the relay.',
  checked_at DateTime64(3) COMMENT 'Start of the latest check of this type, UTC milliseconds.',
  status     Enum8('ok' = 1, 'fail' = 2, 'skip' = 3, 'unknown' = 4) COMMENT 'Result of the check.',
  reason     Nullable(String) COMMENT 'Why it failed or was skipped, from a closed list; NULL when ok.',
  ms         Nullable(UInt32) COMMENT 'Time of the check in milliseconds; NULL when not measured.',
  health     Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3)) COMMENT 'Health of the relay after its latest check; NULL when only its host was checked.'
) AS
-- the latest row as one tuple: argMax of a Nullable column alone would skip a NULL ms
SELECT r.url AS relay, l.type AS type, max(l.at) AS checked_at,
       argMax(tuple(l.status, toString(l.reason), l.ms), l.at) AS latest,
       latest.1 AS status, nullIf(latest.2, '') AS reason, latest.3 AS ms,
       CAST(nullIf(toString(any(h.health)), '')
            AS Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3))) AS health
FROM (SELECT relay, type, at, status, reason, ms FROM bigbrotr.relay_latest FINAL WHERE relay != 0
      UNION ALL
      SELECT x.id AS relay, l.type, l.at, l.status, l.reason, l.ms
      FROM bigbrotr.relay_latest AS l FINAL
      -- an ssl row is of the wss relays of its port; the one of port 0 of the relays with no public certificate. The
      -- port is the digits before the path or the end: the last group of an IPv6 host has a bracket after it
      INNER JOIN (SELECT id, any(host) AS host, argMax(url, discovered_at) AS address,
                         if(any(network) = 'clearnet' AND startsWith(address, 'wss://'),
                            toUInt16OrDefault(extract(address, '^wss://[^/]*:([0-9]+)(?:/|$)'), toUInt16(443)),
                            toUInt16(0)) AS tls_port
                  FROM bigbrotr.relays GROUP BY id) AS x ON x.host = l.host
      WHERE l.relay = 0 AND (l.type != 'ssl' OR l.port = x.tls_port)) AS l
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(l.relay), l.relay)
LEFT JOIN (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c,
                  argMax(health, at) AS health
           FROM bigbrotr.relay_latest FINAL WHERE relay != 0 GROUP BY c) AS h
       ON h.c = r.id
GROUP BY r.url, l.type
SETTINGS join_use_nulls = 0
COMMENT 'The latest check of each type per canonical relay, the checks of its host included. The rows of one relay and day: bigbrotr.checks, with DISTINCT, as an equal row can be there twice.';

CREATE OR REPLACE VIEW bb.relay_health_day (
  relay       String           COMMENT 'The canonical relay (relay map).',
  day         Date             COMMENT 'The UTC day.',
  rounds      UInt16           COMMENT 'Rounds of the day that judged the relay: the sum of the five outcomes.',
  answered    UInt16           COMMENT 'Rounds that the relay answered: it was online on the day when above 0.',
  limited     UInt16           COMMENT 'Rounds in which new connections failed while an open socket delivered.',
  failed      UInt16           COMMENT 'Rounds that failed.',
  refused     UInt16           COMMENT 'Rounds that the relay refused.',
  unknown     UInt16           COMMENT 'Rounds that say nothing of the relay: the check could not run.',
  open_ok     UInt16           COMMENT 'Open checks that passed.',
  read_ok     UInt16           COMMENT 'Read checks that passed.',
  write_ok    UInt16           COMMENT 'Write checks that passed.',
  open_p50_ms Nullable(UInt32) COMMENT 'Median time of the open checks that passed, milliseconds; NULL with none.',
  read_p50_ms Nullable(UInt32) COMMENT 'Median time of the read checks that passed, milliseconds; NULL with none.',
  state       Nullable(Enum8('active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4)) COMMENT 'State at the end of the day; NULL when it had none.',
  health      Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3)) COMMENT 'Health at the end of the day; NULL when it had none.',
  doc         Nullable(String) COMMENT 'The NIP-11 document at the end of the day: SHA-256 of its raw body, lower-case hex (bigbrotr.docs); NULL with none.',
  doc_norm    Nullable(String) COMMENT 'Hash of the same document without the fields that change at each read, lower-case hex; NULL with none.'
) AS
SELECT r.url AS relay, h.day AS day, h.rounds AS rounds, h.answered AS answered, h.limited AS limited,
       h.failed AS failed, h.refused AS refused, h.unknown AS unknown, h.open_ok AS open_ok, h.read_ok AS read_ok,
       h.write_ok AS write_ok, h.open_p50_ms AS open_p50_ms, h.read_p50_ms AS read_p50_ms,
       CAST(nullIf(toString(h.state), '')
            AS Nullable(Enum8('active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4))) AS state,
       CAST(nullIf(toString(h.health), '')
            AS Nullable(Enum8('up' = 1, 'down' = 2, 'unknown' = 3))) AS health,
       lower(hex(h.doc)) AS doc, lower(hex(h.doc_norm)) AS doc_norm
-- a relay and its aliases can each have a row of one day, and medians do not add: the row of the canonical address
-- stands for the day, else the one of the alias with the most rounds
FROM (SELECT *, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canonical
      FROM bigbrotr.relay_health_day FINAL
      WHERE {relay:String} = '' OR relay IN (
        SELECT id FROM bigbrotr.relays WHERE dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) IN (
          SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays
          WHERE url = {relay:String}))
      ORDER BY relay != canonical, rounds DESC, relay
      LIMIT 1 BY canonical, day) AS h
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = h.canonical
COMMENT 'One row per ended UTC day of one relay, by its address, or of each canonical relay with an empty text: its rounds by outcome, the checks that passed, its median times, and its state, health and NIP-11 document at the end of the day.';

CREATE OR REPLACE VIEW bb.derived_state (
  table_name    String           COMMENT 'The derived table.',
  as_of         Nullable(Date)   COMMENT 'The last insert day that the table holds, UTC; NULL before the first.',
  epoch         UInt32           COMMENT 'Build epoch; a rebuild starts a new one.',
  canon         UInt32           COMMENT 'Relay map version the table was built with.',
  canon_removed Nullable(UInt32) COMMENT 'Oldest relay map version of the rows that a rebuild kept for removed months; NULL when it kept none.',
  kept_months   Array(Date)      COMMENT 'Months kept because their source was removed, each as its first day; 1970-01-01: every month before 2020; 2040-01-01: every month from 2040.',
  moved_months  Array(Date)      COMMENT 'Months that still count by an older relay map than canon, in the form of kept_months.',
  state         Enum8('ok' = 1, 'rebuilding' = 2, 'failed' = 3) COMMENT 'ok, rebuilding or failed.',
  updated       DateTime64(3)    COMMENT 'When the row was written, UTC milliseconds.'
) AS
WITH m -> multiIf(m = 0, toDate('1970-01-01'), m = 1, toDate('2040-01-01'), toDateOrZero(toString(m * 100 + 1))) AS first
SELECT toString(tbl) AS table_name, toDate(nullIf(done_ins, 0)) AS as_of, epoch, canon, canon_removed,
       arrayMap(first, d.kept_months) AS kept_months, arrayMap(first, d.moved_months) AS moved_months, state, updated
FROM bigbrotr.derived_state AS d FINAL
COMMENT 'Freshness of each derived table and the relay map version it was built with.';

-- No view may need a setting: a session with readonly = 1, that of reader_public, ignores the SETTINGS of a view. The
-- column of a LEFT JOIN that is NULL without a match is Nullable by itself.
--
-- The statistics views: one per statistics table (docs/spec/statistics.md#reads), with the names and types of
-- the documents. A table with ins in its key is summed over it up to as_of, the checkpoint of its job: the rows of a
-- step are in the table before the checkpoint names their day. A monthly table is summed over its slices and has the
-- day of the run in its rows. as_of is NULL before the first checkpoint. A relay is the one that the table counted:
-- maintain counts the pairs of the changed addresses again by a new relay map, and two sums of the old map never add
-- up to one of the new.
-- A month of a table is the number YYYYMM. toDateOrZero(toString(month * 100 + 1)) never fails, and the engine takes a
-- filter on it to the partition of a monthly table, which it does not do for a multiIf; it takes neither to the key.
-- The monthly tables hold 0 for every month before 2020, which that expression gives as 1970-01-01, and no time from
-- 2040 on: it has no end.

-- The relays that collect read, per month of created_at, for the denominators of the counts by month
-- (docs/spec/statistics.md#coverage): Store::denominators gives those of one month at any cut, this view those of each
-- month at the cut of coverage_month. relay = 0 stands for a month with no such relay. Not a view of bb: a reader takes
-- the denominators from the views that carry them.
CREATE OR REPLACE VIEW month_relays (
  month    Date                                 COMMENT 'Month of created_at, one that a relay has events of and that history asks for.',
  relay    UInt32                               COMMENT 'A canonical relay that collect read from the start of the month to the cut; 0: none.',
  weight   UInt64                               COMMENT 'Its events of the 3 months before.',
  covering Array(Array(Tuple(UInt16, UInt16)))  COMMENT 'The skipped kinds, as runs, of each access and method that covered the month; [] when none did or the relay could not hold events of it.',
  skipped  Array(Tuple(UInt16, UInt16))         COMMENT 'The kinds that history does not ask for at the cut, as runs.'
) AS
WITH
  (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'coverage_month') AS t,
  toDateTime64(toDate(t) + 1, 3, 'UTC') AS cut,
  (SELECT if(count() = 0, 18446744073709551615, argMax(since, at)) FROM bigbrotr.config_log WHERE at < cut) AS since,
  -- the note of the newest history session: each one writes those of the configuration it runs under
  (SELECT if(JSONHas(note, 'kept'),
             arrayFilter(r -> r.1 <= r.2, arrayZip(arrayPushFront(arrayMap(r -> r.2 + 1, kept), 0),
                                                   arrayPushBack(arrayMap(r -> r.1 - 1, kept), 65535))),
             JSONExtract(note, 'skipped', 'Array(Tuple(Int64, Int64))'))
   FROM (SELECT any(filter) AS note, JSONExtract(note, 'kept', 'Array(Tuple(Int64, Int64))') AS kept
         FROM (SELECT filter FROM bigbrotr.sessions
               WHERE method IN ('req', 'neg') AND started < cut AND NOT JSONExtractBool(filter, 'present')
               ORDER BY started DESC, id DESC LIMIT 1))) AS skipped,
  -- the canonical relays that collect read up to the cut, each with the last time
  (SELECT groupArray((r, last)) FROM (
     SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(address), address) AS r, max(at) AS last
     FROM (SELECT relay AS address, max(started) AS at FROM bigbrotr.sessions
           WHERE started < cut AND NOT JSONExtractBool(filter, 'lost') GROUP BY relay
           UNION ALL
           SELECT relay, max(at) FROM bigbrotr.checks
           WHERE type IN ('open', 'read') AND method = 128 AND relay != 0 AND at < cut GROUP BY relay)
     GROUP BY r)) AS collected,
  -- the months that have an event on a relay, with the part of each that history asks for up to the cut
  months AS (SELECT month, toUInt64(toUInt16(month)) * 86400 AS m_from,
                    toUInt64(toUInt16(addMonths(month, 1))) * 86400 AS m_to,
                    greatest(m_from, since) AS w_from, least(m_to, toUInt64(toUnixTimestamp(cut))) AS w_to
             FROM (SELECT DISTINCT toDateOrZero(toString(r.month * 100 + 1)) AS month FROM bigbrotr.replication AS r)
             WHERE t > 0 AND w_from < w_to)
SELECT c.month AS month, c.relay AS relay, h.before[c.month] AS weight,
       -- the relay had an event of the month or an older one, and the horizons that the audits found take at most 10% of
       -- the month; a kind whose own horizons take more is one that no session covered
       if(notEmpty(h.before) AND h.first <= c.month
            AND arrayReduce('intervalLengthSum',
                            arrayMap(x -> greatest(x.1, c.w_from),
                                     arrayFilter(x -> x.1 < c.w_to AND x.2 > c.w_from, g.gone) AS of_month),
                            arrayMap(x -> least(x.2, c.w_to), of_month)) <= 0.1 * (c.w_to - c.w_from),
          arrayMap(k -> arrayConcat(k, d.kinds), arrayFilter((k, s) -> s >= 0.9 * (c.w_to - c.w_from), v.kinds, v.covered)), []) AS covering,
       skipped
FROM (SELECT month, m_from, m_to, w_from, w_to, x.1 AS relay FROM months
      LEFT ARRAY JOIN arrayFilter(x -> x.2 >= toDateTime64(month, 3, 'UTC'), collected) AS x) AS c
LEFT JOIN (SELECT relay, min(month) AS first,
                  sumMap(map(addMonths(month, 1), n, addMonths(month, 2), n, addMonths(month, 3), n)) AS before
           FROM (SELECT relay, toDateOrZero(toString(r.month * 100 + 1)) AS month, sum(r.n) AS n
                 FROM bigbrotr.relay_kind_month AS r FINAL WHERE ins <= t GROUP BY relay, month HAVING n > 0)
           GROUP BY relay) AS h ON h.relay = c.relay
LEFT JOIN (SELECT relay, toDateOrZero(toString(m.month * 100 + 1)) AS month, groupArray(kinds_skipped) AS kinds,
                  groupArray(covered_s) AS covered
           FROM bigbrotr.coverage_month AS m FINAL GROUP BY relay, month) AS v
       ON v.relay = c.relay AND v.month = c.month
LEFT JOIN (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.relay), r.relay) AS relay,
                  groupArray((t_from, t_min)) AS gone
           FROM bigbrotr.retention AS r WHERE ended < cut AND t_from < t_min AND r.kind IS NULL GROUP BY relay) AS g ON g.relay = c.relay
-- of each relay and month the kinds whose own horizons take more: no month carries the rows, one for each kind and audit
LEFT JOIN (SELECT relay, month, arraySort(groupArray((of, of))) AS kinds
           FROM (SELECT h.relay AS relay, h.of AS of, m.month AS month
                 FROM (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.relay), r.relay) AS relay,
                              assumeNotNull(r.kind) AS of, r.t_from AS a, max(r.t_min) AS b
                       FROM bigbrotr.retention AS r WHERE ended < cut AND t_from < t_min AND r.kind IS NOT NULL
                       GROUP BY relay, of, a) AS h
                 CROSS JOIN months AS m
                 WHERE h.a < m.w_to AND h.b > m.w_from
                 GROUP BY relay, of, month, m.w_from, m.w_to
                 HAVING intervalLengthSum(greatest(h.a, m.w_from), least(h.b, m.w_to)) > 0.1 * (m.w_to - m.w_from))
           GROUP BY relay, month) AS d ON d.relay = c.relay AND d.month = c.month
SETTINGS join_use_nulls = 0;

-- The coverage of each month of created_at from 2020, whatever the kind: a relay covered it when one access and method
-- covered every kind that history asks for, so it skipped no other run (docs/spec/statistics.md#coverage)
CREATE OR REPLACE VIEW month_coverage (
  month     Date              COMMENT 'Month of created_at.',
  collected Nullable(UInt64)  COMMENT 'Relays that collect read since the start of the month.',
  covered   Nullable(UInt64)  COMMENT 'Those of them that covered it.',
  share     Nullable(Float64) COMMENT 'The share of the covered relays, each weighted by its events of the 3 months before.',
  low       Nullable(UInt8)   COMMENT '1: the share of the relays or the weighted share is below 0.8.'
) AS
SELECT month, toNullable(countIf(relay != 0)) AS collected,
       toNullable(countIf(arrayExists(c -> arrayAll(k -> arrayExists(s -> s.1 <= k.1 AND k.2 <= s.2, skipped), c), covering) AS is_covered))
         AS covered,
       sumIf(weight, is_covered) / nullIf(sum(weight), 0) AS share,
       toNullable(ifNull(covered / nullIf(collected, 0) < 0.8, true) OR ifNull(share < 0.8, false)) AS low
FROM bigbrotr.month_relays WHERE month >= '2020-01-01' GROUP BY month;

CREATE OR REPLACE VIEW bb.kind_day (
  day           Date             COMMENT 'Day of created_at, UTC.',
  kind          UInt16           COMMENT 'Event kind.',
  name          Nullable(String) COMMENT 'Name of the kind in its NIP; NULL for a kind that the registry does not name.',
  nip           Nullable(String) COMMENT 'The NIP that defines the kind, such as 01 or B0; NULL: none.',
  family        String           COMMENT 'Group of the kind: profile, note, reaction, message, list, payment, relay, moderation, media, market, group, machine, or other, also for a kind with no name.',
  events        UInt64           COMMENT 'Distinct events seen.',
  received_bytes UInt64           COMMENT 'Bytes of their content as received.',
  as_of         Nullable(Date)   COMMENT 'The last insert day in the count, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'kind_day') AS done
SELECT t.day AS day, t.kind AS kind, nullIf(k.name, '') AS name, nullIf(toString(k.nip), '') AS nip,
       if(k.name = '', 'other', toString(k.family)) AS family, t.events AS events, t.bytes AS received_bytes,
       toDate(nullIf(done, 0)) AS as_of
FROM (SELECT day, kind, sum(n) AS events, sum(d.bytes) AS bytes FROM bigbrotr.kind_day AS d FINAL WHERE ins <= done
      GROUP BY day, kind HAVING events > 0) AS t
LEFT JOIN bigbrotr.kinds AS k ON k.kind = t.kind
SETTINGS join_use_nulls = 0
COMMENT 'Distinct events seen per UTC day of created_at and kind, with the name, the NIP and the family of the kind.';

CREATE OR REPLACE VIEW bb.relay_day (
  relay  String         COMMENT 'The canonical relay (relay map).',
  day    Date           COMMENT 'Day of created_at, UTC.',
  events UInt64         COMMENT 'Distinct events seen on the relay.',
  as_of  Nullable(Date) COMMENT 'The last insert day in the count, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_day') AS done
SELECT r.url AS relay, t.day AS day, t.events AS events, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT relay, day, sum(n) AS events FROM bigbrotr.relay_day FINAL
      WHERE ins <= done AND ({relay:String} = '' OR relay IN (
        SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays WHERE url = {relay:String}))
      GROUP BY relay, day HAVING events > 0) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'Distinct events seen on one relay per UTC day of created_at, by the address of the relay; with an empty text, on each canonical relay. An event on two relays counts for both.';

CREATE OR REPLACE VIEW bb.relay_kind_month (
  relay  String         COMMENT 'The canonical relay (relay map).',
  month  Date           COMMENT 'Month of created_at, UTC, as its first day.',
  kind   UInt16         COMMENT 'Event kind.',
  events UInt64         COMMENT 'Distinct events seen on the relay.',
  as_of  Nullable(Date) COMMENT 'The last insert day in the count, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_kind_month') AS done
SELECT r.url AS relay, t.month AS month, t.kind AS kind, t.events AS events, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT relay, toDateOrZero(toString(m.month * 100 + 1)) AS month, kind, sum(n) AS events
      FROM bigbrotr.relay_kind_month AS m FINAL
      WHERE ins <= done AND ({relay:String} = '' OR relay IN (
        SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays WHERE url = {relay:String}))
      GROUP BY relay, month, kind HAVING events > 0) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'Distinct events seen on one relay per month of created_at and kind, by the address of the relay; with an empty text, on each canonical relay.';

CREATE OR REPLACE VIEW bb.relay_span (
  relay            String                  COMMENT 'The canonical relay (relay map).',
  first_created_at UInt64                  COMMENT 'Smallest created_at seen on the relay, Unix seconds, as signed.',
  last_created_at  UInt64                  COMMENT 'Largest created_at seen on the relay, Unix seconds, as signed.',
  first_seen       Nullable(DateTime64(3)) COMMENT 'First arrival of an event from the relay at this installation, UTC milliseconds; NULL when only imports brought its events.',
  last_seen        Nullable(DateTime64(3)) COMMENT 'Latest first arrival of an event from the relay at this installation; NULL as for first_seen.',
  as_of            Nullable(Date)          COMMENT 'The last insert day in the row, UTC.'
) AS
SELECT r.url AS relay, toUInt64(t.first_ca) AS first_created_at, toUInt64(t.last_ca) AS last_created_at,
       CAST(t.first_seen AS Nullable(DateTime64(3))) AS first_seen,
       CAST(t.last_seen AS Nullable(DateTime64(3))) AS last_seen,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_span') AS as_of
FROM (SELECT * FROM bigbrotr.relay_span FINAL) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'The first and the last created_at and arrival of the events seen on each canonical relay. A removed month leaves it at the next rebuild.';

CREATE OR REPLACE VIEW bb.replication (
  month            Date              COMMENT 'Month of created_at, UTC, as its first day.',
  kind             UInt16            COMMENT 'Event kind.',
  relays           UInt32            COMMENT 'Canonical relays that were seen holding the event at any time.',
  events           UInt64            COMMENT 'Events seen on exactly that many relays.',
  relays_collected Nullable(UInt64)  COMMENT 'Denominator: relays that collect read since the start of the month; NULL for a month that history does not ask for.',
  relays_covered   Nullable(UInt64)  COMMENT 'Those of them whose sessions covered the month for the kind.',
  weighted_share   Nullable(Float64) COMMENT 'The share of the covered relays, each weighted by its events of the 3 months before; NULL when they had none.',
  low_coverage     Nullable(Bool)    COMMENT 'The share of the relays or the weighted share is below 0.8: do not compare this month with another.',
  as_of            Nullable(Date)    COMMENT 'The last insert day in the count, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'replication') AS done
SELECT t.month AS month, t.kind AS kind, t.relays AS relays, t.events AS events, d.collected AS relays_collected,
       d.covered AS relays_covered, d.share AS weighted_share, toBool(d.low) AS low_coverage,
       toDate(nullIf(done, 0)) AS as_of
FROM (SELECT toDateOrZero(toString(m.month * 100 + 1)) AS month, kind, k AS relays, sum(delta) AS events
      FROM bigbrotr.replication AS m FINAL WHERE ins <= done GROUP BY month, kind, relays HAVING events != 0) AS t
LEFT JOIN (
  SELECT q.month AS month, q.kind AS kind, toNullable(sum(s.relays)) AS collected,
         toNullable(sumIf(s.relays, arrayExists(c -> NOT arrayExists(r -> r.1 <= q.kind AND q.kind <= r.2, c), s.covering)
                                       AND q.kind NOT IN (SELECT kind FROM bigbrotr.kinds WHERE has(marks, 'restricted')) AS is_covered))
           AS covered,
         sumIf(s.weight, is_covered) / nullIf(sum(s.weight), 0) AS share,
         toNullable(ifNull(covered / nullIf(collected, 0) < 0.8, true) OR ifNull(share < 0.8, false)) AS low
  FROM (SELECT DISTINCT toDateOrZero(toString(m.month * 100 + 1)) AS month, kind FROM bigbrotr.replication AS m) AS q
  INNER JOIN (SELECT month, covering, countIf(relay != 0) AS relays, sum(weight) AS weight
              FROM bigbrotr.month_relays GROUP BY month, covering) AS s ON s.month = q.month
  GROUP BY q.month, q.kind) AS d ON d.month = t.month AND d.kind = t.kind
COMMENT 'The events of each month of created_at and kind by the number of canonical relays seen holding them at any time, with the coverage of the month for the kind.';

CREATE OR REPLACE VIEW bb.author_kind (
  pubkey           String         COMMENT 'The key, lower-case hex, one-time keys included.',
  kind             UInt16         COMMENT 'Event kind.',
  events           UInt64         COMMENT 'Distinct events seen.',
  first_created_at UInt64         COMMENT 'Smallest created_at, Unix seconds, as signed.',
  last_created_at  UInt64         COMMENT 'Largest created_at, Unix seconds, as signed.',
  first_insert_day Date           COMMENT 'The insert day on which the first of them entered.',
  as_of            Nullable(Date) COMMENT 'The last insert day in the count, UTC.'
) AS
SELECT lower(hex(t.pubkey)) AS pubkey, t.kind AS kind, toUInt64(t.n) AS events,
       toUInt64(t.first_ca) AS first_created_at, toUInt64(t.last_ca) AS last_created_at, toDate(t.first_ins) AS first_insert_day,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'author_kind') AS as_of
FROM bigbrotr.author_kind AS t FINAL
COMMENT 'The events of each key per kind. One key is faster in bb.events_of, which reads its events by the key. A key whose every event is of a kind that one-time keys sign (445, 1059) is a one-time key, no author. A removed month leaves it at the next rebuild.';

CREATE OR REPLACE VIEW bb.author_day (
  day           Date           COMMENT 'Day of created_at, UTC.',
  pubkey_prefix String         COMMENT 'The first 8 bytes of the key of an author with an event of the day, lower-case hex.',
  as_of         Nullable(Date) COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT day, lower(hex(pk8)) AS pubkey_prefix,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'author_day') AS as_of
FROM bigbrotr.author_day FINAL
COMMENT 'The authors of each UTC day of created_at, by the first 8 bytes of their key: count(DISTINCT pubkey_prefix) over any days is the number of authors. An event that a one-time key signs (kinds 445 and 1059) makes no author.';

CREATE OR REPLACE VIEW bb.active_authors (
  period  Enum8('day' = 1, 'week' = 2, 'month' = 3) COMMENT 'Length of the period.',
  start   Date           COMMENT 'First day of the period, UTC; a week starts on Monday.',
  authors UInt64         COMMENT 'Authors with an event whose created_at is in the period, exact. Not a sum of shorter periods.',
  as_of   Nullable(Date) COMMENT 'The last insert day in the count, UTC.'
) AS
SELECT period, start, n AS authors,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'active_authors') AS as_of
FROM (SELECT period, start, n FROM bigbrotr.active_authors FINAL)
COMMENT 'Authors with an event of each UTC day, week and month of created_at. An event that a one-time key signs (kinds 445 and 1059) makes no author.';

CREATE OR REPLACE VIEW bb.author_relay (
  pubkey_prefix    String         COMMENT 'The first 8 bytes of the key of the author, lower-case hex.',
  relay            String         COMMENT 'The canonical relay (relay map).',
  events           UInt64         COMMENT 'Distinct events of the author seen on the relay, none of the kinds of one-time keys (445, 1059).',
  first_insert_day Date           COMMENT 'The insert day on which the first of them was known on the relay.',
  as_of            Nullable(Date) COMMENT 'The last insert day in the count, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'author_relay') AS done
SELECT lower(hex(t.pk8)) AS pubkey_prefix, r.url AS relay, t.events AS events, toDate(t.first_ins) AS first_insert_day,
       toDate(nullIf(done, 0)) AS as_of
FROM (SELECT pk8, relay, sum(n) AS events, min(ins) AS first_ins FROM bigbrotr.author_relay FINAL WHERE ins <= done
      GROUP BY pk8, relay HAVING events > 0) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'The events of each author seen on each canonical relay, by the first 8 bytes of the key. A removed month leaves it at the next rebuild.';

CREATE OR REPLACE VIEW bb.relay_declared (
  relay            String            COMMENT 'The canonical relay (relay map).',
  events           UInt64            COMMENT 'Distinct events of authors seen on the relay, none of the kinds of one-time keys (445, 1059).',
  declared_events  UInt64            COMMENT 'Those of authors whose current kind 10002 lists the relay, with any marker.',
  declared_share   Nullable(Float64) COMMENT 'declared_events / events; NULL with no event.',
  authors          UInt64            COMMENT 'Authors with an event seen on the relay.',
  declared_authors UInt64            COMMENT 'Those whose current kind 10002 lists the relay.',
  as_of            Nullable(Date)    COMMENT 'The last insert day in the count, UTC.'
) AS
SELECT r.url AS relay, t.events AS events, t.declared AS declared_events,
       t.declared / nullIf(t.events, 0) AS declared_share, t.authors_seen AS authors,
       t.declared_authors AS declared_authors,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_declared') AS as_of
FROM bigbrotr.relay_declared AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'How many of the events and authors seen on each canonical relay come from authors who list it in their current kind 10002 (NIP-65).';

CREATE OR REPLACE VIEW bb.coverage_month (
  relay         String                       COMMENT 'The canonical relay (relay map).',
  month         Date                         COMMENT 'Month of created_at, UTC, as its first day.',
  access        String                       COMMENT 'anon, or auth when the relay asked for NIP-42 AUTH.',
  method        String                       COMMENT 'req (REQ walk) or neg (NIP-77).',
  covered_s     UInt32                       COMMENT 'Seconds of the month that the sessions covered, those of a month that was removed since too.',
  window_s      UInt32                       COMMENT 'Denominator of covered_s: seconds of the month that history asks for, up to the end of as_of; 0 for a month that it does not ask for.',
  kinds_skipped Array(Tuple(first UInt16, last UInt16)) COMMENT 'Kinds that a covering session did not ask for, as runs (first, last), both included.',
  statuses      Map(String, UInt32)          COMMENT 'Sessions that asked the month, by how they ended.',
  as_of         Nullable(Date)               COMMENT 'The insert day of the row: the last on which a session that asked the month ended.'
) AS
SELECT r.url AS relay, toDateOrZero(toString(t.month * 100 + 1)) AS month, toString(t.access) AS access,
       toString(t.method) AS method, t.covered_s AS covered_s, t.window_s AS window_s,
       CAST(t.kinds_skipped, 'Array(Tuple(first UInt16, last UInt16))') AS kinds_skipped,
       t.statuses AS statuses, toDate(t.as_of) AS as_of
FROM bigbrotr.coverage_month AS t FINAL
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'How much of each month of created_at the sessions covered on each canonical relay, per access and method. A month that no session asked has no row. The windows themselves: bb.coverage.';

CREATE OR REPLACE VIEW bb.overlap (
  month           Date              COMMENT 'Month of created_at, UTC, as its first day; 1970-01-01: every month before 2020.',
  relay_a         String            COMMENT 'A canonical relay (relay map); each pair has a row in both orders.',
  relay_b         String            COMMENT 'The other relay.',
  shared          UInt64            COMMENT 'Events of the month seen on both.',
  events_a        UInt64            COMMENT 'Events of the month seen on relay_a.',
  events_b        UInt64            COMMENT 'Events of the month seen on relay_b.',
  jaccard         Float64           COMMENT 'shared / (events_a + events_b - shared).',
  a_in_b          Float64           COMMENT 'shared / events_a: the share of relay_a that relay_b has too.',
  b_in_a          Float64           COMMENT 'shared / events_b: the share of relay_b that relay_a has too.',
  covered_share_a Nullable(Float64) COMMENT 'The share of the month that the sessions covered on relay_a, by its best access and method; NULL when no session asked the month, or history does not ask for it.',
  covered_share_b Nullable(Float64) COMMENT 'The same for relay_b.',
  as_of           Nullable(Date)    COMMENT 'The insert day of the run that counted the month, UTC.'
) AS
WITH
  pairs AS (
    SELECT toDateOrZero(toString(o.month * 100 + 1)) AS month, r1, r2, sum(n) AS events, max(o.as_of) AS as_of
    FROM bigbrotr.overlap AS o
    GROUP BY month, r1, r2),
  urls AS (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id),
  covered AS (SELECT toDateOrZero(toString(c.month * 100 + 1)) AS month, relay, toNullable(max(covered_s / window_s)) AS share
              FROM bigbrotr.coverage_month AS c FINAL WHERE window_s > 0 GROUP BY month, relay)
SELECT p.month AS month, ra.url AS relay_a, rb.url AS relay_b, p.events AS shared, a.events AS events_a,
       b.events AS events_b, shared / (events_a + events_b - shared) AS jaccard, shared / events_a AS a_in_b,
       shared / events_b AS b_in_a, ca.share AS covered_share_a, cb.share AS covered_share_b, toDate(p.as_of) AS as_of
FROM (SELECT * FROM pairs WHERE r1 != r2) AS p
-- the events of a relay are the row of the relay with itself, of the same run
INNER JOIN (SELECT month, r1, events FROM pairs WHERE r1 = r2) AS a ON a.month = p.month AND a.r1 = p.r1
INNER JOIN (SELECT month, r1, events FROM pairs WHERE r1 = r2) AS b ON b.month = p.month AND b.r1 = p.r2
INNER JOIN urls AS ra ON ra.id = p.r1
INNER JOIN urls AS rb ON rb.id = p.r2
LEFT JOIN covered AS ca ON ca.month = p.month AND ca.relay = p.r1
LEFT JOIN covered AS cb ON cb.month = p.month AND cb.relay = p.r2
COMMENT 'The events of each month of created_at that two canonical relays share, among the 1,000 relays with the most events of the month. Give a month: each can have a million rows. A pair that shares none has no row.';

CREATE OR REPLACE VIEW bb.seen_on_no_other (
  relay            String            COMMENT 'The canonical relay (relay map).',
  month            Date              COMMENT 'Month of created_at, UTC, as its first day; 1970-01-01: every month before 2020.',
  declared         Enum8('yes' = 1, 'no' = 2, 'unknown' = 3) COMMENT 'Whether the author declared the relay as a write relay at created_at (NIP-65); unknown: no list of that time is stored.',
  events           UInt64            COMMENT 'Events of the month seen on this relay and on no other collected relay; none of a restricted kind.',
  relays_collected Nullable(UInt64)  COMMENT 'Denominator: relays that collect read since the start of the month; NULL for a month that history does not ask for, and for the months before 2020.',
  relays_covered   Nullable(UInt64)  COMMENT 'Those of them whose sessions covered the month for every kind that history asks for.',
  weighted_share   Nullable(Float64) COMMENT 'The share of the covered relays, each weighted by its events of the 3 months before; NULL when they had none.',
  low_coverage     Nullable(Bool)    COMMENT 'The share of the relays or the weighted share is below 0.8: do not compare this month with another.',
  as_of            Nullable(Date)    COMMENT 'The insert day of the run that counted the month, UTC.'
) AS
SELECT r.url AS relay, t.month AS month, t.declared AS declared, t.events AS events, d.collected AS relays_collected,
       d.covered AS relays_covered, d.share AS weighted_share, toBool(d.low) AS low_coverage, toDate(t.as_of) AS as_of
FROM (SELECT relay, toDateOrZero(toString(s.month * 100 + 1)) AS month, declared, sum(n) AS events,
             max(s.as_of) AS as_of
      FROM bigbrotr.seen_only_here AS s
      GROUP BY relay, month, declared) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
LEFT JOIN bigbrotr.month_coverage AS d ON d.month = t.month
COMMENT 'The events of each month of created_at seen on one canonical relay only, by whether the author declares it, with the coverage of the month. It says what this installation saw: another relay can hold the event.';

CREATE OR REPLACE VIEW bb.replication_month (
  month            Date              COMMENT 'Month of created_at, UTC, as its first day; 1970-01-01: every month before 2020.',
  kind             UInt16            COMMENT 'Event kind.',
  count_by         Enum8('held_at_last_audit' = 1, 'content_groups' = 2) COMMENT 'What relays counts: the relays seen holding the event, less those with a removal of it in force (held_at_last_audit, from v0.5), or groups of relays that hold the same events (content_groups).',
  relays           UInt32            COMMENT 'Relays, or content groups, that hold the event.',
  events           UInt64            COMMENT 'Events on exactly that many.',
  relays_collected Nullable(UInt64)  COMMENT 'Denominator: relays that collect read since the start of the month; NULL for a month that history does not ask for, and for the months before 2020.',
  relays_covered   Nullable(UInt64)  COMMENT 'Those of them whose sessions covered the month for the kind.',
  weighted_share   Nullable(Float64) COMMENT 'The share of the covered relays, each weighted by its events of the 3 months before; NULL when they had none.',
  low_coverage     Nullable(Bool)    COMMENT 'The share of the relays or the weighted share is below 0.8: do not compare this month with another.',
  as_of            Nullable(Date)    COMMENT 'The insert day of the run that counted the month, UTC.'
) AS
WITH counts AS (
  SELECT toDateOrZero(toString(m.month * 100 + 1)) AS month, kind, count_by, k AS relays, sum(n) AS events,
         max(m.as_of) AS as_of
  FROM bigbrotr.replication_month AS m
  GROUP BY month, kind, count_by, relays)
SELECT t.month AS month, t.kind AS kind, t.count_by AS count_by, t.relays AS relays, t.events AS events,
       d.collected AS relays_collected, d.covered AS relays_covered, d.share AS weighted_share, toBool(d.low) AS low_coverage,
       toDate(t.as_of) AS as_of
FROM counts AS t
LEFT JOIN (
  SELECT q.month AS month, q.kind AS kind, toNullable(sum(s.relays)) AS collected,
         toNullable(sumIf(s.relays, arrayExists(c -> NOT arrayExists(r -> r.1 <= q.kind AND q.kind <= r.2, c), s.covering)
                                       AND q.kind NOT IN (SELECT kind FROM bigbrotr.kinds WHERE has(marks, 'restricted')) AS is_covered))
           AS covered,
         sumIf(s.weight, is_covered) / nullIf(sum(s.weight), 0) AS share,
         toNullable(ifNull(covered / nullIf(collected, 0) < 0.8, true) OR ifNull(share < 0.8, false)) AS low
  FROM (SELECT DISTINCT month, kind FROM counts WHERE month >= '2020-01-01') AS q
  INNER JOIN (SELECT month, covering, countIf(relay != 0) AS relays, sum(weight) AS weight
              FROM bigbrotr.month_relays GROUP BY month, covering) AS s ON s.month = q.month
  GROUP BY q.month, q.kind) AS d ON d.month = t.month AND d.kind = t.kind
COMMENT 'The events of each month of created_at and kind by the number of holders, counted in another way than bb.replication (count_by), with the coverage of the month for the kind.';

-- The current state (docs/spec/data.md#current-state): the winners, the requests, and what the current lists say.

CREATE OR REPLACE VIEW bb.current (
  kind       UInt16         COMMENT 'Event kind, replaceable or addressable.',
  pubkey     String         COMMENT 'Public key of the author, lower-case hex.',
  d          String         COMMENT 'The value of the first d tag; empty for a replaceable kind.',
  created_at UInt64         COMMENT 'created_at of the current version.',
  id         String         COMMENT 'Event id of the current version, lower-case hex.',
  versions   UInt64         COMMENT 'Versions seen that competed.',
  as_of      Nullable(Date) COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT c.kind AS kind, lower(hex(c.pubkey)) AS pubkey, c.d AS d, c.w.1 AS created_at, lower(hex(bitNot(c.w.2))) AS id,
       toUInt64(c.versions) AS versions,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'current') AS as_of
FROM bigbrotr.current AS c FINAL
COMMENT 'The current version of each replaceable and addressable event: the newest created_at, then the lowest id; a version dated over a day after its arrival does not compete. Give a kind: the table is sorted by it. A removed month leaves it at the next rebuild. The newest profile, contact list and relay list of each author stay.';

-- The rows of the current versions of one replaceable kind, for the three views below. Not a view of bb.
CREATE OR REPLACE VIEW current_rows AS
WITH (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked
SELECT lower(hex(e.pubkey)) AS pubkey, e.created_at AS created_at, lower(hex(e.id)) AS id,
       toBool(if(asked, (substring(e.id, 1, 32), e.pubkey) IN (SELECT target, author FROM bigbrotr.deletion WHERE tk = 'e')
                        OR ifNull((SELECT max(d.del_ca) FROM bigbrotr.deletion AS d
                                   WHERE d.tk = 'a' AND d.target = e.coordinate AND d.author = e.pubkey)
                                  >= e.created_at, false), NULL)) AS deletion_requested,
       if(e.level = 'full', e.content, NULL) AS content, e.tags AS tags
FROM (SELECT *, concat(toString(kind), ':', lower(hex(pubkey)), ':') AS coordinate
      FROM bigbrotr.events FINAL
      WHERE kind = {kind:UInt16} AND (pubkey, created_at, id) IN (
        SELECT pubkey, w.1, bitNot(w.2)
        FROM (SELECT pubkey, max(w) AS w FROM bigbrotr.current WHERE kind = {kind:UInt16} GROUP BY pubkey))) AS e
SETTINGS do_not_merge_across_partitions_select_final = 1, correlated_subqueries_default_join_kind = 'left';

CREATE OR REPLACE VIEW bb.current_profile (
  pubkey     String                 COMMENT 'Public key of the author, lower-case hex.',
  created_at UInt64                 COMMENT 'The time the author wrote, Unix seconds, as signed.',
  id         String                 COMMENT 'Event id, lower-case hex.',
  deletion_requested Nullable(Bool) COMMENT 'The author asked to delete it (NIP-09), as in bb.event. An older version never takes its place.',
  content    Nullable(String)       COMMENT 'The profile as JSON text; NULL unless stored at level full.',
  tags       Array(Array(String))   COMMENT 'The tags.'
) AS
SELECT * FROM bigbrotr.current_rows(kind = 0)
COMMENT 'The current kind 0 (profile) of each author. One author is faster in bb.events_of with kinds = [0].';

CREATE OR REPLACE VIEW bb.current_follows (
  pubkey     String                 COMMENT 'Public key of the author, lower-case hex.',
  created_at UInt64                 COMMENT 'The time the author wrote, Unix seconds, as signed.',
  id         String                 COMMENT 'Event id, lower-case hex.',
  deletion_requested Nullable(Bool) COMMENT 'The author asked to delete it (NIP-09), as in bb.event. An older version never takes its place.',
  content    Nullable(String)       COMMENT 'The content; NULL unless stored at level full.',
  tags       Array(Array(String))   COMMENT 'The tags: one p tag per followed key, as written.'
) AS
SELECT * FROM bigbrotr.current_rows(kind = 3)
COMMENT 'The current kind 3 (follow list) of each author. One author is faster in bb.events_of with kinds = [3]; the pairs are in bb.follows.';

CREATE OR REPLACE VIEW bb.current_relay_list (
  pubkey     String                 COMMENT 'Public key of the author, lower-case hex.',
  created_at UInt64                 COMMENT 'The time the author wrote, Unix seconds, as signed.',
  id         String                 COMMENT 'Event id, lower-case hex.',
  deletion_requested Nullable(Bool) COMMENT 'The author asked to delete it (NIP-09), as in bb.event. An older version never takes its place.',
  content    Nullable(String)       COMMENT 'The content; NULL unless stored at level full.',
  tags       Array(Array(String))   COMMENT 'The tags: one r tag per relay, as written.'
) AS
SELECT * FROM bigbrotr.current_rows(kind = 10002)
COMMENT 'The current kind 10002 (relay list, NIP-65) of each author. One author is faster in bb.events_of with kinds = [10002]; the relays are in bb.relay_list.';

CREATE OR REPLACE VIEW bb.deletion (
  asked      Enum8('event' = 1, 'coordinate' = 2, 'vanish' = 3) COMMENT 'What the author asked for: event and coordinate are the e and a tags of a kind 5 (NIP-09), vanish is a kind 62 (NIP-62).',
  target     String           COMMENT 'event: the event id; coordinate: kind:pubkey:d; vanish: the author.',
  pubkey     String           COMMENT 'The author of the request, lower-case hex. A request marks only events of this key.',
  scope      Nullable(String) COMMENT 'vanish: ALL_RELAYS, none when the request names no relay, or the relays that it names, separated by a space; else NULL.',
  created_at UInt64           COMMENT 'The newest created_at of such a request: a coordinate and a vanish mark the events up to it.',
  as_of      Nullable(Date)   COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT CAST(toInt8(t.tk) AS Enum8('event' = 1, 'coordinate' = 2, 'vanish' = 3)) AS asked,
       if(t.tk = 'a', t.target, lower(hex(t.target))) AS target, lower(hex(t.author)) AS pubkey,
       if(t.tk = 'v', if(t.scope = '', 'ALL_RELAYS', t.scope), NULL) AS scope, toUInt64(t.del_ca) AS created_at,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS as_of
FROM bigbrotr.deletion AS t FINAL
COMMENT 'What each author asked to delete, and who asked to vanish. A target is as the request names it: it need not be stored, nor be an event of the author. A removed month leaves it at the next rebuild.';

CREATE OR REPLACE VIEW bb.follows (
  followed String         COMMENT 'The followed key, lower-case hex.',
  follower String         COMMENT 'The author of the current kind 3 that names it, lower-case hex.',
  as_of    Nullable(Date) COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT lower(hex(target)) AS followed, lower(hex(author)) AS follower,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'list_span') AS as_of
FROM bigbrotr.list_span FINAL
WHERE kind = 3 AND t_to = 18446744073709551615 AND target != toFixedString('', 32)
COMMENT 'The current follows: one row per valid key in the newest kind 3 of each author, no self-follow.';

CREATE OR REPLACE VIEW bb.relay_list (
  pubkey String           COMMENT 'The author of the current kind 10002, lower-case hex.',
  url    String           COMMENT 'The listed relay, in the canonical form of the URL rules.',
  relay  String           COMMENT 'The canonical relay of the URL (relay map); the URL itself when the registry does not have it.',
  marker Nullable(String) COMMENT 'read or write; NULL for a relay with no marker, which is for both.',
  as_of  Nullable(Date)   COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT lower(hex(l.pubkey)) AS pubkey, l.url AS url, if(r.relay = '', l.url, r.relay) AS relay,
       nullIf(toString(l.marker), '') AS marker,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'write_relay_span') AS as_of
FROM bigbrotr.relay_list AS l
LEFT JOIN (SELECT a.url AS url, any(c.url) AS relay
           FROM bigbrotr.relays AS a
           INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS c
                   ON c.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(a.id), a.id)
           GROUP BY a.url) AS r ON r.url = l.url
SETTINGS join_use_nulls = 0
COMMENT 'The relays of the current kind 10002 of each author (NIP-65).';

CREATE OR REPLACE VIEW bb.write_relay_span (
  pubkey     String           COMMENT 'The author of the list, lower-case hex.',
  url        Nullable(String) COMMENT 'A relay that the list declares for writes, in the canonical form of the URL rules; NULL on the one row that stands for the list itself.',
  relay      Nullable(String) COMMENT 'The canonical relay of the URL (relay map); the URL itself when the registry does not have it.',
  t_from     UInt64           COMMENT 'created_at of the list, Unix seconds: it holds from here.',
  t_to       Nullable(UInt64) COMMENT 'created_at of the next list of the author, excluded; NULL: none is stored.',
  list_id    String           COMMENT 'Event id of the kind 10002, lower-case hex.',
  insert_day Date             COMMENT 'The UTC day that list entered.',
  tags_known Bool             COMMENT 'false: the list is stored at level meta, so its relays are not known.',
  as_of      Nullable(Date)   COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT lower(hex(w.pubkey)) AS pubkey, nullIf(w.url, '') AS url, nullIf(if(r.relay = '', w.url, r.relay), '') AS relay,
       w.t_from AS t_from, nullIf(w.t_to, 18446744073709551615) AS t_to, lower(hex(w.list)) AS list_id,
       toDate(w.ins) AS insert_day, toBool(w.tags_known) AS tags_known,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'write_relay_span')
         AS as_of
FROM (SELECT DISTINCT pubkey, url, t_from, t_to, list, ins, tags_known   -- a list can name a relay with write and with no marker
      FROM bigbrotr.write_relay_span FINAL WHERE marker IN ('', 'write')) AS w
LEFT JOIN (SELECT a.url AS url, any(c.url) AS relay
           FROM bigbrotr.relays AS a
           INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS c
                   ON c.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(a.id), a.id)
           GROUP BY a.url) AS r ON r.url = w.url
SETTINGS join_use_nulls = 0
COMMENT 'Which relays each author declared for writes (NIP-65), from when to when: one row per relay of each stored kind 10002, and one for the list.';

-- The views of the questions q-108 to q-145 (docs/spec/statistics.md#view-names, #summary-views). A bucket i is the
-- numbers of i bits, so its largest is that many ones, and its smallest the highest of them. The shift is unsigned: with a signed count
-- the engine gives a signed number.

CREATE OR REPLACE VIEW bb.seen_day (
  insert_day       Date           COMMENT 'The day on which this installation stored the events, UTC.',
  month            Date           COMMENT 'Month of created_at, UTC, as its first day; 1970-01-01: every month before 2020; 2040-01-01: every month from 2040.',
  events           UInt64         COMMENT 'Events first stored on the insert day.',
  received_bytes    UInt64         COMMENT 'Bytes of their content as received.',
  events_on_relays UInt64         COMMENT 'Pairs of an event and a canonical relay first known on the insert day.',
  as_of            Nullable(Date) COMMENT 'The last insert day in the table, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'seen_day') AS done
SELECT toDate(t.ins) AS insert_day, t.month AS month, t.events AS events, t.received_bytes AS received_bytes,
       t.events_on_relays AS events_on_relays, toDate(nullIf(done, 0)) AS as_of
FROM bigbrotr.seen_day AS t FINAL
WHERE t.ins <= done
COMMENT 'What each insert day brought, per month of created_at. The sums over all days are the totals of this installation: events, their content bytes and events on relays.';

CREATE OR REPLACE VIEW bb.facet_month (
  facet             String           COMMENT 'What value says of an event. Of every event: size, hour (of the week of created_at, UTC, 0 = Monday 00:00) and level. Of those stored at lean or full, but for the kinds {restricted_kinds} and 445: tag (a tag name), client, bridge, media_host, report_type and note. Of those at full: reaction and nsec.',
  month             Date             COMMENT 'Month of created_at, UTC, as its first day; 1970-01-01: every month before 2020; 2040-01-01: every month from 2040.',
  kind              UInt16           COMMENT 'Event kind.',
  value             Nullable(String) COMMENT 'The value of the facet, as the publisher states it; for size the number of its bucket; NULL: the values left out, which are not among the 1,000 with the most keys.',
  received_bytes_min Nullable(UInt64) COMMENT 'Facet size: the smallest number of content bytes of the bucket; else NULL.',
  received_bytes_max Nullable(UInt64) COMMENT 'Facet size: the largest number of content bytes of the bucket; else NULL.',
  events            Nullable(UInt64) COMMENT 'Distinct events seen of the kind with the value; NULL in the row of the values left out.',
  uses              UInt64           COMMENT 'The same number, also of the values left out, where one event counts once for each of its values.',
  as_of             Nullable(Date)   COMMENT 'The last insert day in the count, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'facet_month') AS done
SELECT t.facet AS facet, t.month AS month, t.kind AS kind, nullIf(t.value, '') AS value,
       if(t.facet = 'size', bitXor(t.high, bitShiftRight(t.high, 1)), NULL) AS received_bytes_min,
       if(t.facet = 'size', t.high, NULL) AS received_bytes_max,
       if(t.value = '', NULL, t.n) AS events, t.n AS uses, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT facet, month, kind, value, sum(events) AS n, least(toUInt8OrZero(value), 64) AS bits,
             -- 0 apart: a shift by 64 gives 0, but every bit in some rows once the engine has compiled the expression
             if(bits = 0, 0, bitShiftRight(18446744073709551615, toUInt8(64 - bits))) AS high
      FROM bigbrotr.facet_month FINAL WHERE ins <= done
      GROUP BY facet, month, kind, value) AS t
COMMENT 'The events of each month of created_at and kind by a property of the event itself. Compare a facet of tags with the events at the levels lean and full, and one of content with those at full: the rows of the facet level.';

CREATE OR REPLACE VIEW bb.facet_day (
  facet       String           COMMENT 'What value says of an event: hashtag (kind 1), client and bridge (every kind but {restricted_kinds} and 445), or note (kind 1: reply, quote or note).',
  day         Date             COMMENT 'Day of created_at, UTC.',
  value       Nullable(String) COMMENT 'The value of the facet, as the publisher states it; NULL: the values left out, which are not among the 1,000 with the most keys.',
  events      Nullable(UInt64) COMMENT 'Distinct events seen with the value; NULL in the row of the values left out.',
  uses        UInt64           COMMENT 'The same number, also of the values left out, where one event counts once for each of its values.',
  keys_min    Nullable(UInt64) COMMENT 'At least so many keys signed them: the most keys of one insert day; NULL in the row of the values left out.',
  keys_max    Nullable(UInt64) COMMENT 'At most so many: the sum over the insert days, where a key can count once in each.',
  insert_days UInt64           COMMENT 'Insert days that brought events of the row; with 1 the two numbers of keys are equal.',
  as_of       Nullable(Date)   COMMENT 'The last insert day in the count, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'facet_day') AS done
SELECT t.facet AS facet, t.day AS day, nullIf(t.value, '') AS value, if(t.value = '', NULL, t.n) AS events,
       t.n AS uses, if(t.value = '', NULL, t.most) AS keys_min, if(t.value = '', NULL, t.total) AS keys_max,
       t.insert_days AS insert_days, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT facet, day, value, sum(events) AS n, max(keys) AS most, sum(keys) AS total, count() AS insert_days
      FROM bigbrotr.facet_day FINAL WHERE ins <= done
      GROUP BY facet, day, value) AS t
COMMENT 'The hashtags, clients, bridges and kinds of note of each UTC day of created_at, with two bounds of the keys that used them. Order a list by keys_min.';

CREATE OR REPLACE VIEW bb.cited_day (
  insert_day Date           COMMENT 'The UTC day the references reached this record, whatever their created_at.',
  reference  Enum8('any' = 0, 'reply' = 1, 'quote' = 2, 'reaction' = 3, 'repost' = 4, 'zap' = 5) COMMENT 'The kind of reference that authors counts; any: all of them, each author once.',
  id         String         COMMENT 'The event that the references name, lower-case hex; it can be missing from this record.',
  authors    UInt64         COMMENT 'Different authors of these references, the author of the event left out. Authors are keys: one person can hold many.',
  ranked     Nullable(UInt64) COMMENT 'Of authors, those that the ranking of rank_run puts closer to its seeds than a key picked at random; NULL: there was no ranking.',
  replies    UInt64         COMMENT 'Different authors who replied to it (kinds 1 and 1111).',
  quotes     UInt64         COMMENT 'Different authors who quoted it (a q tag in kinds 1 and 1111).',
  reactions  UInt64         COMMENT 'Different authors who reacted to it (kind 7).',
  reposts    UInt64         COMMENT 'Different authors who reposted it (kinds 6 and 16).',
  zaps       UInt64         COMMENT 'Different keys that signed a zap receipt for it (kind 9735): the services, not the payers that a receipt names.',
  rank_run   Nullable(UInt32) COMMENT 'The newest run of the ranking when the day was counted; a rebuild counts with the newest run of that time.',
  as_of      Nullable(Date) COMMENT 'The last insert day in the table, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'cited_day') AS done
SELECT toDate(t.ins) AS insert_day, t.ref AS reference, lower(hex(t.target)) AS id, t.authors AS authors,
       if(t.run = 0, NULL, t.ranked) AS ranked, t.replies AS replies, t.quotes AS quotes, t.reactions AS reactions,
       t.reposts AS reposts, t.zaps AS zaps, nullIf(t.run, 0) AS rank_run, toDate(nullIf(done, 0)) AS as_of
FROM bigbrotr.cited_day AS t FINAL WHERE t.ins <= done
COMMENT 'The most cited events of each insert day: the 1,000 that the most different authors referred to, of each kind of reference and of all. A count of what the collected relays gave, no judgement. An event stored at meta names no other and is not counted. Read one reference at a time. A removed month leaves it at the next rebuild.';

CREATE OR REPLACE VIEW bb.author_volume_month (
  month       Date             COMMENT 'Month of created_at, UTC, as its first day, from 2020 to 2039.',
  scope       Enum8('all' = 1, 'family' = 2, 'nip' = 3, 'kind' = 4) COMMENT 'What makes the group: every kind, the kinds of a family or of a NIP, or one kind. An author counts once in each group: never add two groups.',
  kind        Nullable(UInt16) COMMENT 'Scope kind: the kind; else NULL.',
  nip         Nullable(String) COMMENT 'Scope nip: the NIP, NULL for the kinds that no NIP defines; else NULL.',
  family      Nullable(String) COMMENT 'Scope family: the family; else NULL.',
  events_min  Nullable(UInt64) COMMENT 'The row counts the authors with this number of events of the group or more; NULL: every author of the group.',
  events_max  Nullable(UInt64) COMMENT 'And with this number or fewer; NULL: every author of the group.',
  authors     UInt64           COMMENT 'Authors with an event of the group in the month; none of the kinds of one-time keys (445, 1059).',
  events      UInt64           COMMENT 'Their events of the group.',
  in_no_other UInt64           COMMENT 'Of the authors, those whose every event of the month is in the group.',
  top10       Nullable(UInt64) COMMENT 'In the row of every author: the events of the 10 authors with the most events of the group; else NULL.',
  top100      Nullable(UInt64) COMMENT 'The same of the 100 authors.',
  top1000     Nullable(UInt64) COMMENT 'The same of the 1,000 authors.',
  as_of       Nullable(Date)   COMMENT 'The insert day of the run that counted the month, UTC.'
) AS
SELECT t.month AS month, t.scope AS scope, if(t.scope = 'kind', t.kind, NULL) AS kind,
       if(t.scope = 'nip', nullIf(toString(t.label), ''), NULL) AS nip,
       if(t.scope = 'family', toString(t.label), NULL) AS family,
       if(t.b = 0, NULL, bitXor(t.high, bitShiftRight(t.high, 1))) AS events_min,
       if(t.b = 0, NULL, t.high) AS events_max,
       t.a AS authors, t.n AS events, t.only AS in_no_other,
       if(t.b = 0, arraySum(arraySlice(t.most, 1, 10)), NULL) AS top10,
       if(t.b = 0, arraySum(arraySlice(t.most, 1, 100)), NULL) AS top100,
       if(t.b = 0, arraySum(arraySlice(t.most, 1, 1000)), NULL) AS top1000, toDate(t.run) AS as_of
FROM (SELECT month, scope, kind, label, b, sum(authors) AS a, sum(events) AS n, sum(in_no_other) AS only,
             arrayReverseSort(groupArrayArray(top)) AS most, max(as_of) AS run,
             bitShiftRight(18446744073709551615, toUInt8(64 - b)) AS high
      FROM bigbrotr.author_volume_month
      GROUP BY month, scope, kind, label, b) AS t
COMMENT 'How many authors signed an event of a kind, a NIP or a family in each month of created_at, and how the events are spread over them. The share of the most active authors is top10 / events.';

CREATE OR REPLACE VIEW bb.author_cohort (
  class   Enum8('cohort' = 1, 'flow' = 2, 'days' = 3, 'first_month' = 4) COMMENT 'What key says of the authors of the month: their first active month, their change since the month before, their active days in it, or, for those whose first month it is, what followed.',
  month   Date           COMMENT 'Month of created_at, UTC, as its first day, from 2020.',
  key     String         COMMENT 'cohort: YYYY-MM. flow: new, stayed, returned or left. days: 1, 2-3, 4-7, 8-15 or 16+. first_month: one_day, one_month or more.',
  authors UInt64         COMMENT 'Authors, by the first 8 bytes of the key.',
  as_of   Nullable(Date) COMMENT 'The insert day of the run that counted the table, UTC.'
) AS
SELECT t.class AS class, t.month AS month, toString(t.key) AS key, sum(t.authors) AS authors, toDate(max(t.as_of)) AS as_of
FROM bigbrotr.author_cohort AS t
GROUP BY t.class, t.month, t.key
COMMENT 'What the authors of each ended month did before and after it. An author whose relays were not covered in a month reads as left: compare a month with bb.coverage_month.';

CREATE OR REPLACE VIEW bb.author_dist (
  metric       String           COMMENT 'What is measured. Of the authors: events; kinds; lifetime, seconds from the first to the last created_at; first_ins, the month in which this installation stored the first event; seen_on_relays, relays that an event was seen on; list_age, whole years since the current follow list. one_time_keys: the keys whose every event is of a kind that one-time keys sign (445, 1059), in none of these rows. Of the keys in bb.follows: followers; follows, 0 also for a key with no list in the record. mutual: the follows with (1) and without (0) the follow back. muted_by: of the keys in bb.mutes, the lists that name the key. reports_recd: of the keys in bb.author_counts, the reports of others that name the key.',
  value_min    Nullable(UInt64) COMMENT 'The row counts the authors whose metric has this value or more; NULL for first_ins and one_time_keys.',
  value_max    Nullable(UInt64) COMMENT 'And this value or less; NULL: no upper bound, and for first_ins and one_time_keys.',
  insert_month Nullable(Date)   COMMENT 'Metric first_ins: the month of the insert day, as its first day; else NULL.',
  authors      UInt64           COMMENT 'Authors; keys in the rows of one_time_keys, followers, follows, muted_by and reports_recd; follows in those of mutual.',
  as_of        Nullable(Date)   COMMENT 'The insert day of the run that counted the table, UTC.'
) AS
WITH ['events', 'lifetime', 'followers', 'follows', 'muted_by', 'reports_recd'] AS by_bits     -- b: the bits of the number
SELECT toString(t.metric) AS metric,
       multiIf(t.metric IN ('first_ins', 'one_time_keys'), NULL,
               has(by_bits, t.metric), bitXor(t.high, bitShiftRight(t.high, 1)), toUInt64(t.b)) AS value_min,
       multiIf(t.metric IN ('first_ins', 'one_time_keys'), NULL, has(by_bits, t.metric), t.high,
               (t.metric, t.b) IN (('kinds', 50), ('seen_on_relays', 100)), NULL, toUInt64(t.b)) AS value_max,
       if(t.metric = 'first_ins', toDateOrNull(toString(t.b * 100 + 1)), NULL) AS insert_month,
       t.n AS authors, toDate(t.run) AS as_of
FROM (SELECT metric, b, sum(authors) AS n, max(as_of) AS run,
             if(b = 0, 0, bitShiftRight(18446744073709551615, toUInt8(64 - least(b, 64)))) AS high   -- as in bb.facet_month
      FROM bigbrotr.author_dist
      GROUP BY metric, b) AS t
COMMENT 'How the authors of the record are spread over their events, kinds, lifetime, first insert month and relays, and the keys of the current lists over their follows, mutes and reports. The authors in all are the sum of one of the first four, the keys of the follow graph that of followers, and the follows that of mutual. A metric with no row: the record has nothing to count, as when the kind (3 follows, 10000 mutes, 1984 reports) is not stored, or for all but list_age stored at meta. A removed month leaves it at the next run.';

CREATE OR REPLACE VIEW bb.holder_month (
  month            Date              COMMENT 'Month of created_at, UTC, as its first day, from 2020 to 2039.',
  dim              String            COMMENT 'What the row counts. rank: the events of a relay. cover: the events whose holder with the best position is the relay. no_other_host, no_other_network, no_other_address, no_other_asn, no_other_country, no_other_operator, no_other_software: the events seen on relays of one such group only.',
  key              String            COMMENT 'rank, cover: the canonical relay (relay map). no_other_*: the name of the group; cdn:<provider> for an address of a CDN; the relay itself when it has no value of the dim.',
  position         Nullable(UInt32)  COMMENT 'rank, cover: place of the relay by its events of the month, 1: the most; else NULL.',
  events           UInt64            COMMENT 'Distinct events seen; none of a restricted kind, but in the rank rows.',
  notes            Nullable(UInt64)  COMMENT 'Of them, the events of kind 1; NULL in the rank rows.',
  on_one_relay     Nullable(UInt64)  COMMENT 'Of them, the events seen on exactly one relay; NULL in the rank rows.',
  relays_collected Nullable(UInt64)  COMMENT 'Denominator: relays that collect read since the start of the month; NULL for a month that history does not ask for.',
  relays_covered   Nullable(UInt64)  COMMENT 'Those of them whose sessions covered the month for every kind that history asks for.',
  weighted_share   Nullable(Float64) COMMENT 'The share of the covered relays, each weighted by its events of the 3 months before; NULL when they had none.',
  low_coverage     Nullable(Bool)    COMMENT 'The share of the relays or the weighted share is below 0.8: do not compare this month with another.',
  as_of            Nullable(Date)    COMMENT 'The insert day of the run that counted the month, UTC.'
) AS
SELECT t.month AS month, toString(t.dim) AS dim, coalesce(r.url, h.name, t.key) AS key, nullIf(t.position, 0) AS position,
       t.events AS events, if(t.dim = 'rank', NULL, t.notes) AS notes,
       if(t.dim = 'rank', NULL, t.on_one_relay) AS on_one_relay, d.collected AS relays_collected,
       d.covered AS relays_covered, d.share AS weighted_share, toBool(d.low) AS low_coverage, toDate(t.run) AS as_of
FROM (SELECT month, dim, key, position, sum(events) AS events, sum(notes) AS notes,
             sum(on_one_relay) AS on_one_relay, max(as_of) AS run,
             multiIf(dim IN ('rank', 'cover'), key, startsWith(key, 'relay:'), substring(key, 7), '') AS relay,
             if(dim = 'no_other_host', key, '') AS host
      FROM bigbrotr.holder_month
      GROUP BY month, dim, key, position) AS t
LEFT JOIN (SELECT toString(id) AS id, toNullable(argMax(url, discovered_at)) AS url FROM bigbrotr.relays GROUP BY id) AS r
       ON r.id = t.relay
LEFT JOIN (SELECT toString(id) AS id, toNullable(any(name)) AS name FROM bigbrotr.hosts GROUP BY id) AS h ON h.id = t.host
LEFT JOIN bigbrotr.month_coverage AS d ON d.month = t.month
COMMENT 'Who holds the events of each month of created_at, by relay and by group of relays, with the coverage of the month. It says what this installation saw: another relay can hold the event.';

CREATE OR REPLACE VIEW bb.relay_cover (
  month        Date           COMMENT 'Month of created_at, UTC, as its first day, from 2020 to 2039.',
  position     UInt32         COMMENT 'Place of the relay by its events of the month, 1: the most. A relay that adds no event has no row.',
  relay        String         COMMENT 'The canonical relay (relay map).',
  relay_events UInt64         COMMENT 'Distinct events of the month seen on the relay.',
  events       UInt64         COMMENT 'Those that it adds: seen on it and on no relay before it; none of a restricted kind.',
  notes        UInt64         COMMENT 'Of them, the events of kind 1.',
  events_cum   UInt64         COMMENT 'What it adds together with every relay before it.',
  share_cum    Float64        COMMENT 'events_cum over the events of the month on any relay: 1 in the last row.',
  as_of        Nullable(Date) COMMENT 'The insert day of the run that counted the month, UTC.'
) AS
SELECT c.month AS month, c.position AS position, r.url AS relay, k.events AS relay_events, c.n AS events,
       c.notes AS notes, c.cum AS events_cum, c.cum / c.total AS share_cum, toDate(c.run) AS as_of
FROM (SELECT month, key, position, sum(events) AS n, sum(notes) AS notes, max(as_of) AS run,
             sum(n) OVER (PARTITION BY month ORDER BY position) AS cum, sum(n) OVER (PARTITION BY month) AS total
      FROM bigbrotr.holder_month WHERE dim = 'cover' GROUP BY month, key, position) AS c
INNER JOIN (SELECT month, key, sum(events) AS events FROM bigbrotr.holder_month WHERE dim = 'rank'
            GROUP BY month, key) AS k ON k.month = c.month AND k.key = c.key
INNER JOIN (SELECT toString(id) AS id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = c.key
COMMENT 'How many events of a month a reader of the largest relays sees, relay by relay in the order of their events: the smallest position with share_cum >= 0.5 is how many relays show half. The order is by size, not the smallest set of relays.';

CREATE OR REPLACE VIEW bb.relay_list_stats (
  class         Enum8('relay' = 1, 'size' = 2, 'age' = 3, 'known' = 4, 'active' = 5) COMMENT 'What key says of the current relay lists (kind 10002).',
  key           String           COMMENT 'relay: the canonical relay (relay map). size: relays that a list names; 20: 20 or more. age: the age of the list in whole years. known: not_known, else the state or the health of the listed relay. active: listed or not_listed.',
  authors       UInt64           COMMENT 'Authors with such a list; for not_listed, those with none.',
  declarations  Nullable(UInt64) COMMENT 'Classes relay and known: pairs of an author and a listed relay; else NULL.',
  write_authors Nullable(UInt64) COMMENT 'Class relay: authors that list it for writing (no marker, or write); else NULL.',
  read_authors  Nullable(UInt64) COMMENT 'Class relay: authors that list it for reading (no marker, or read); else NULL.',
  as_of         Nullable(Date)   COMMENT 'The insert day of the run that counted the table, UTC.'
) AS
SELECT t.class AS class, coalesce(r.url, t.key) AS key, t.authors AS authors,
       if(t.class IN ('relay', 'known'), t.declarations, NULL) AS declarations,
       if(t.class = 'relay', t.write_authors, NULL) AS write_authors,
       if(t.class = 'relay', t.read_authors, NULL) AS read_authors, toDate(t.run) AS as_of
FROM (SELECT class, key, sum(authors) AS authors, sum(declarations) AS declarations,
             sum(write_authors) AS write_authors, sum(read_authors) AS read_authors, max(as_of) AS run,
             if(class = 'relay', key, '') AS relay
      FROM bigbrotr.relay_list_stats GROUP BY class, key) AS t
LEFT JOIN (SELECT toString(id) AS id, toNullable(argMax(url, discovered_at)) AS url FROM bigbrotr.relays GROUP BY id) AS r
       ON r.id = t.relay
COMMENT 'What the current relay lists of all authors say (NIP-65): the relays that they name, how long and how old they are, and how many name a relay that is not known or does not answer.';

CREATE OR REPLACE VIEW bb.headline_log (
  insert_day       Date             COMMENT 'The cut: the closed insert day whose numbers were shown, UTC.',
  name             String           COMMENT 'The headline.',
  start            Nullable(Date)   COMMENT 'First day of the period of the value, UTC; NULL: all time.',
  value            Float64          COMMENT 'The value as shown.',
  relays_covered   Nullable(UInt64) COMMENT 'Relays whose sessions covered the period at the cut; NULL when the value has no coverage.',
  relays_collected Nullable(UInt64) COMMENT 'Denominator: relays that collect read in the period; NULL when the value has no coverage.',
  low_coverage     Nullable(Bool)   COMMENT 'The value was shown with the mark of low coverage; NULL when it has no coverage.',
  written_at       DateTime64(3)    COMMENT 'When the row was written, UTC milliseconds.'
) AS
SELECT t.insert_day AS insert_day, toString(t.name) AS name, nullIf(t.start, toDate('1970-01-01')) AS start,
       t.value AS value, if(t.relays_collected = 0, NULL, t.relays_covered) AS relays_covered,
       nullIf(t.relays_collected, 0) AS relays_collected,
       if(t.relays_collected = 0, NULL, toBool(t.low_coverage)) AS low_coverage, t.at AS written_at
FROM bigbrotr.headline_log AS t FINAL
COMMENT 'The headline numbers as this installation showed them after each closed insert day. Two rows of one name and start are the revision of a past period; a later count never changes a row.';

CREATE OR REPLACE VIEW bb.deletion_log (
  insert_day           Date          COMMENT 'The closed insert day after which the requests were counted, UTC.',
  ids_stored           UInt64        COMMENT 'Distinct event ids that their author asked to delete and the record held.',
  ids_not_stored       UInt64        COMMENT 'Distinct event ids of a request that the record did not hold, or of a kind that relays serve only to a party.',
  coordinates          UInt64        COMMENT 'Distinct coordinates that their author asked to delete.',
  vanish_requests      UInt64        COMMENT 'Authors who asked to vanish.',
  marked_by_id         UInt64        COMMENT 'Current events that such a request named by id.',
  marked_by_coordinate UInt64        COMMENT 'Current events that such a request named by coordinate, at or before it.',
  marked_by_vanish     UInt64        COMMENT 'Current events of an author who asked every relay to forget them, at or before the request.',
  written_at           DateTime64(3) COMMENT 'When the row was written, UTC milliseconds.'
) AS
SELECT insert_day, ids_stored, ids_not_stored, coordinates, vanish_requests, marked_by_id, marked_by_coordinate,
       marked_by_vanish, at AS written_at
FROM bigbrotr.deletion_log FINAL
COMMENT 'What the requests to delete (NIP-09) and to vanish (NIP-62) asked for after each closed insert day, over all months: one row per day. A target of another author counts in no column.';

CREATE OR REPLACE VIEW bb.replication_summary (
  month            Date              COMMENT 'Month of created_at, UTC, as its first day.',
  kind             UInt16            COMMENT 'Event kind.',
  events           UInt64            COMMENT 'Events of the month and kind seen on a relay.',
  relays_mean      Float64           COMMENT 'Mean of the canonical relays that were seen holding an event at any time.',
  relays_p50       UInt32            COMMENT 'Their median (nearest rank).',
  relays_p90       UInt32            COMMENT 'Their 90th percentile (nearest rank).',
  one_relay        UInt64            COMMENT 'Events seen on one relay only.',
  one_relay_share  Float64           COMMENT 'one_relay / events.',
  relays_collected Nullable(UInt64)  COMMENT 'Denominator: relays that collect read since the start of the month; NULL for a month that history does not ask for.',
  relays_covered   Nullable(UInt64)  COMMENT 'Those of them whose sessions covered the month for the kind.',
  weighted_share   Nullable(Float64) COMMENT 'The share of the covered relays, each weighted by its events of the 3 months before; NULL when they had none.',
  low_coverage     Nullable(Bool)    COMMENT 'The share of the relays or the weighted share is below 0.8: do not compare this month with another.',
  as_of            Nullable(Date)    COMMENT 'The last insert day in the count, UTC.'
) AS
SELECT t.month AS month, t.kind AS kind, any(t.total) AS events, sum(t.relays * t.events) / any(t.total) AS relays_mean,
       -- the smallest number of relays that the first half, or nine tenths, of the events do not exceed
       minIf(t.relays, t.cum >= t.total - intDiv(t.total, 2)) AS relays_p50,
       minIf(t.relays, t.cum >= t.total - intDiv(t.total, 10)) AS relays_p90,
       sumIf(t.events, t.relays = 1) AS one_relay, one_relay / any(t.total) AS one_relay_share,
       any(t.relays_collected) AS relays_collected, any(t.relays_covered) AS relays_covered,
       any(t.weighted_share) AS weighted_share, any(t.low_coverage) AS low_coverage, any(t.as_of) AS as_of
FROM (SELECT *, sum(events) OVER (PARTITION BY month, kind ORDER BY relays) AS cum,
             sum(events) OVER (PARTITION BY month, kind) AS total FROM bb.replication) AS t
GROUP BY t.month, t.kind
COMMENT 'The events of each month of created_at and kind on relays in one row: how many relays an event was seen on, and how many events on one relay only. The whole histogram: bb.replication.';

-- v0.8: what relays give and keep.

CREATE OR REPLACE VIEW bb.relay_first (
  relay         String         COMMENT 'The relay that the table counted, as its canonical URL (relay map).',
  month         Date           COMMENT 'Month of created_at, UTC, as its first day; 1970-01-01: before 2020; 2040-01-01: from 2040.',
  declared      Enum8('yes' = 1, 'no' = 2, 'unknown' = 3) COMMENT 'Whether the author declares the relay as a write relay at created_at (NIP-65); unknown: no list held then.',
  arrived_first UInt64         COMMENT 'Events whose first live arrival at this host came from the relay.',
  arrived_live  UInt64         COMMENT 'Events that the relay delivered live on the day they were first seen: the denominator.',
  as_of         Nullable(Date) COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_first') AS done
SELECT r.url AS relay, t.month AS month, t.declared AS declared, t.arrived_first AS arrived_first,
       t.arrived_live AS arrived_live, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT relay, month, declared, sum(arrived_first) AS arrived_first, sum(arrived_live) AS arrived_live
      FROM bigbrotr.relay_first FINAL WHERE ins <= done
      GROUP BY relay, month, declared) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'Live events per relay and month, and those of which the first live arrival at this host came from the relay. An event that a one-time key signs (kinds 445 and 1059) is not counted. Not the fastest relay: the time holds the network distance from this host, and only relays with a live socket enter.';

CREATE OR REPLACE VIEW bb.restricted_served (
  relay  String         COMMENT 'The relay that the table counted, as its canonical URL (relay map).',
  month  Date           COMMENT 'Month of created_at, UTC, as its first day; 1970-01-01: before 2020; 2040-01-01: from 2040.',
  kind   UInt16         COMMENT 'A restricted kind: a relay that follows NIP-17 and NIP-42 serves it only to a party of the event.',
  events UInt64         COMMENT 'Events of the kind that the relay gave this installation, never a party, with no AUTH.',
  as_of  Nullable(Date) COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'restricted_served') AS done
SELECT r.url AS relay, t.month AS month, t.kind AS kind, t.events AS events, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT relay, month, kind, sum(events) AS events
      FROM bigbrotr.restricted_served FINAL WHERE ins <= done
      GROUP BY relay, month, kind) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'Events of the restricted kinds that a relay served with no AUTH. It says nothing of a relay that this installation does not read live or with REQ.';

CREATE OR REPLACE VIEW bb.gone_month (
  month        Date   COMMENT 'Month of the audit day, UTC, as its first day.',
  window_month Date   COMMENT 'Month of created_at of the events, UTC, as its first day.',
  retention    UInt64 COMMENT 'Copies gone below the horizon of a relay.',
  superseded   UInt64 COMMENT 'Copies gone with a newer version stored.',
  deleted      UInt64 COMMENT 'Copies gone after a request of the author to delete or to vanish.',
  expired      UInt64 COMMENT 'Copies gone after their expiration.',
  unexplained  UInt64 COMMENT 'Copies gone with no cause in the record.',
  back         UInt64 COMMENT 'Copies that a relay gave again.',
  audited      UInt64 COMMENT 'Ids of one audit pass of each relay, summed over the relays.',
  unexplained_audited UInt64          COMMENT 'unexplained, of the relays with audited above 0.',
  unexplained_share Nullable(Float64) COMMENT 'unexplained_audited / audited, the one share of this view; NULL when no relay was audited.',
  relays       UInt32 COMMENT 'Relays with audited above 0 in this window month: never sum it over rows.',
  as_of        Nullable(Date)         COMMENT 'The last audit day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_removal_month') AS done
SELECT toDateOrZero(toString(t.m * 100 + 1)) AS month, toDateOrZero(toString(t.w * 100 + 1)) AS window_month,
       sum(t.retention) AS retention, sum(t.superseded) AS superseded, sum(t.deleted) AS deleted,
       sum(t.expired) AS expired, sum(t.unexplained) AS unexplained, sum(t.back) AS back, sum(t.pass) AS audited,
       sumIf(t.unexplained, t.pass > 0) AS unexplained_audited,
       if(audited = 0, NULL, unexplained_audited / audited) AS unexplained_share, toUInt32(countIf(t.pass > 0)) AS relays,
       toDate(nullIf(done, 0)) AS as_of
FROM (SELECT relay, month AS m, w_month AS w, sum(retention) AS retention, sum(superseded) AS superseded,
             sum(deleted) AS deleted, sum(expired) AS expired, sum(unexplained) AS unexplained, sum(back) AS back,
             max(audited) AS pass   -- as in bb.relay_removal_month
      FROM bigbrotr.relay_removal_month FINAL WHERE ins <= done GROUP BY relay, m, w) AS t
GROUP BY t.m, t.w
COMMENT 'Copies that the relays stopped returning, over all relays, per audit month and month of the event, by removal cause. Only unexplained has no reason in the protocol.';

CREATE OR REPLACE VIEW bb.relay_census_day (
  day           Date             COMMENT 'The ended UTC day.',
  scope         Enum8('known' = 1, 'answered' = 2) COMMENT 'known: every relay of the registry at the end of the day; answered: those that answered a round of the day. Never add the two.',
  dim           String           COMMENT 'The fact, such as network, software or nip_tested; all: the relays of the scope.',
  value         Nullable(String) COMMENT 'The value of the fact; NULL in the row of the dim all, and for the keys that one relay states in the dim operator.',
  relays        UInt32           COMMENT 'Relays of the scope with this value.',
  counted       UInt32           COMMENT 'Relays of the scope that the dim counted: the denominator of the row.',
  addresses     UInt32           COMMENT 'Distinct addresses of these relays outside the CDN ranges: never sum it over rows.',
  addresses_cdn UInt32           COMMENT 'Distinct addresses of these relays inside the CDN ranges: never sum it over rows.',
  as_of         Nullable(Date)   COMMENT 'The last day in the table, UTC; NULL until its job has ended one.'
) AS
SELECT day, scope, dim, nullIf(value, '') AS value, relays, counted, addresses, addresses_cdn,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_census_day') AS as_of
FROM bigbrotr.relay_census_day FINAL
COMMENT 'The relays as a population, per ended UTC day: how many have each value of each fact. A relay can have several values of a fact, or none: the rows of a fact do not add up to counted.';

CREATE OR REPLACE VIEW bb.transition (
  id          String        COMMENT 'Event id, lower-case hex.',
  created_at  UInt64        COMMENT 'created_at of the event, Unix seconds.',
  relay       String        COMMENT 'The canonical relay (relay map).',
  change      Enum8('gone' = 1, 'back' = 2) COMMENT 'gone: the relay no longer served the event; back: it served it again.',
  observed_at DateTime64(3) COMMENT 'Start of the session that found the change, UTC milliseconds.',
  ended       DateTime64(3) COMMENT 'End of that session, UTC milliseconds: the relay can have dropped the event as late as that.',
  session     UInt64        COMMENT 'That session (bb.session).'
) AS
SELECT lower(hex(t.id)) AS id, t.created_at AS created_at, r.url AS relay, t.state AS change, t.at AS observed_at,
       t.ended AS ended, t.session AS session
FROM bigbrotr.transitions AS t FINAL
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(t.relay), t.relay)
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'One row per event that a session found gone from inside the retained range of a relay, or back on it. The cause of a gone row is in bb.presence and, counted, in bb.relay_removal_month.';

CREATE OR REPLACE VIEW bb.retention (
  relay       String        COMMENT 'The canonical relay (relay map).',
  access      String        COMMENT 'anon, or auth for a session after NIP-42 AUTH.',
  observed_at DateTime64(3) COMMENT 'Start of the audit session that found the horizon, UTC milliseconds.',
  ended       DateTime64(3) COMMENT 'End of that session, UTC milliseconds.',
  session     UInt64        COMMENT 'That session (bb.session).',
  t_from      UInt64        COMMENT 'Start of the audited window of created_at, Unix seconds.',
  t_min       UInt64        COMMENT 'The horizon: the relay held no event with created_at in [t_from, t_min), of the kinds outside kinds_skipped.',
  gone_events UInt64        COMMENT 'Known events of the relay in [t_from, t_min): gone since the horizon before.',
  kind        Nullable(UInt16) COMMENT 'The kind that the relay drops sooner than the rest; NULL: the horizon of every kind outside kinds_skipped.',
  kinds_skipped Array(Tuple(first UInt16, last UInt16)) COMMENT 'Kinds of which the row says nothing, as runs (first, last), both included: the audit did not ask for them, or they have a horizon of their own.'
) AS
SELECT r.url AS relay, toString(h.access) AS access, h.at AS observed_at, h.ended AS ended, h.session AS session,
       h.t_from AS t_from, h.t_min AS t_min, h.n AS gone_events, h.kind AS kind,
       CAST(h.skipped, 'Array(Tuple(first UInt16, last UInt16))') AS kinds_skipped
FROM bigbrotr.retention AS h FINAL
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(h.relay), h.relay)
COMMENT 'One row per horizon that an audit session found on a relay: it held nothing older in the audited window of the kinds that the row speaks of (kinds_skipped). An audit has one row for the whole relay, and one for each kind that the relay drops sooner. The newest per relay: bb.retention_horizon.';

CREATE OR REPLACE VIEW bb.relay_removal_month (
  relay             String            COMMENT 'The relay that the table counted, as its canonical URL (relay map).',
  month             Date              COMMENT 'Month of the audits, UTC, as its first day.',
  retention         UInt64            COMMENT 'Copies gone below the horizon of the relay.',
  superseded        UInt64            COMMENT 'Copies gone with a newer version stored.',
  deleted           UInt64            COMMENT 'Copies gone after a request of the author to delete or to vanish.',
  expired           UInt64            COMMENT 'Copies gone after their expiration.',
  unexplained       UInt64            COMMENT 'Copies gone with no cause in the record.',
  back              UInt64            COMMENT 'Copies that the relay gave again.',
  audited           UInt64            COMMENT 'Ids of one audit pass: per month of created_at the largest day of the month, summed. 0: not audited.',
  unexplained_share Nullable(Float64) COMMENT 'unexplained / audited, the one share; NULL when the relay was not audited.',
  as_of             Nullable(Date)    COMMENT 'The last audit day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_removal_month') AS done
SELECT r.url AS relay, t.month AS month, t.retention AS retention, t.superseded AS superseded, t.deleted AS deleted,
       t.expired AS expired, t.unexplained AS unexplained, t.back AS back, t.audited AS audited,
       if(t.audited = 0, NULL, t.unexplained / t.audited) AS unexplained_share, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT relay, toDateOrZero(toString(m * 100 + 1)) AS month, sum(retention) AS retention,
             sum(superseded) AS superseded, sum(deleted) AS deleted, sum(expired) AS expired,
             sum(unexplained) AS unexplained, sum(back) AS back, sum(pass) AS audited
      FROM (SELECT relay, month AS m, w_month, sum(retention) AS retention, sum(superseded) AS superseded,
                   sum(deleted) AS deleted, sum(expired) AS expired, sum(unexplained) AS unexplained,
                   sum(back) AS back, max(audited) AS pass   -- an audit visits one window many times in a month
            FROM bigbrotr.relay_removal_month FINAL WHERE ins <= done GROUP BY relay, m, w_month)
      GROUP BY relay, m) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'Copies that each relay stopped returning per month of the audits, by removal cause. Only unexplained has no reason in the protocol: show it with audited. Over all relays: bb.gone_month.';

CREATE OR REPLACE VIEW bb.delay_first (
  month  Date             COMMENT 'Month of created_at, UTC, as its first day.',
  kind   UInt16           COMMENT 'Event kind; a gift wrap (1059) has no row: its created_at is no time of publication.',
  from_s Nullable(UInt64) COMMENT 'Start of the delay bucket, included, seconds; NULL: the event arrived before its created_at.',
  to_s   UInt64           COMMENT 'End of the bucket, excluded, seconds.',
  late   Enum8('no' = 0, 'unclassified' = 1, 'sync' = 2, 'backdated' = 3) COMMENT 'Class of an arrival an hour late or more: sync in a burst of old events, backdated when another address was asked before and had no such event, else unclassified.',
  events UInt64           COMMENT 'Events whose first live arrival has this delay after created_at.',
  as_of  Nullable(Date)   COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'delay_first') AS done
SELECT toDateOrZero(toString(m * 100 + 1)) AS month, kind, if(b < 0, NULL, intDiv(end, 2)) AS from_s,
       if(b < 0, 0, end) AS to_s, late, events, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT month AS m, kind, b, late, sum(n) AS events, bitShiftLeft(toUInt64(1), toUInt8(greatest(b, 0))) AS end
      FROM bigbrotr.delay_first FINAL WHERE ins <= done GROUP BY m, kind, b, late HAVING events > 0)
COMMENT 'First live arrival of an event at this installation less its created_at, in log2 buckets of seconds, by kind and by class of the late ones. Median and 95th percentile: bb.delay_summary.';

CREATE OR REPLACE VIEW bb.relay_lag (
  relay   String         COMMENT 'The relay that the table counted, as its canonical URL (relay map).',
  month   Date           COMMENT 'Month of created_at, UTC, as its first day.',
  from_ms UInt64         COMMENT 'Start of the lag bucket, included, milliseconds.',
  to_ms   UInt64         COMMENT 'End of the bucket, excluded, milliseconds.',
  events  UInt64         COMMENT 'Live copies on the relay with this lag, whose author declares it as a write relay at created_at.',
  as_of   Nullable(Date) COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_lag') AS done
SELECT r.url AS relay, toDateOrZero(toString(t.m * 100 + 1)) AS month, intDiv(t.end, 2) AS from_ms, t.end AS to_ms,
       t.events AS events, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT relay, month AS m, b, sum(n) AS events, bitShiftLeft(toUInt64(1), toUInt8(b)) AS end
      FROM bigbrotr.relay_lag FINAL WHERE ins <= done GROUP BY relay, m, b HAVING events > 0) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'The arrival delay of copies on a relay, measured from this host: first live arrival on the relay less the first live arrival anywhere, in log2 buckets of milliseconds. It holds the network distance from this host. Its summary: bb.relay_lag_summary.';

CREATE OR REPLACE VIEW bb.delay_summary (
  month       Date             COMMENT 'Month of created_at, UTC, as its first day.',
  kind        UInt16           COMMENT 'Event kind; 1059 is left out: NIP-59 sets its created_at in the past.',
  events      UInt64           COMMENT 'Distinct events seen of the month and kind.',
  events_live UInt64           COMMENT 'Of them, those with a live arrival: the denominator of the two buckets.',
  p50_from_s  Nullable(UInt64) COMMENT 'Start of the bucket that holds the median delay (nearest rank), included, seconds; NULL for an arrival before created_at, and with no live arrival.',
  p50_to_s    Nullable(UInt64) COMMENT 'End of that bucket, excluded; 0 for an arrival before created_at, NULL with no live arrival.',
  p95_from_s  Nullable(UInt64) COMMENT 'Start of the bucket that holds the 95th percentile, as p50_from_s.',
  p95_to_s    Nullable(UInt64) COMMENT 'End of that bucket, as p50_to_s.',
  as_of       Nullable(Date)   COMMENT 'The last insert day in both counts, UTC.'
) AS
WITH (SELECT if(uniqExact(tbl) = 2, min(done), 0)   -- the days that both tables hold
      FROM (SELECT tbl, max(done_ins) AS done FROM bigbrotr.derived_state FINAL
            WHERE tbl IN ('kind_day', 'delay_first') GROUP BY tbl)) AS done
SELECT k.month AS month, k.kind AS kind, k.events AS events, d.live AS events_live,
       d.p50.1 AS p50_from_s, if(d.live = 0, NULL, d.p50.2) AS p50_to_s,
       d.p95.1 AS p95_from_s, if(d.live = 0, NULL, d.p95.2) AS p95_to_s,
       toDate(nullIf(done, 0)) AS as_of
FROM (SELECT toStartOfMonth(day) AS month, kind, sum(n) AS events
      FROM bigbrotr.kind_day FINAL WHERE ins <= done AND kind != 1059
      GROUP BY month, kind HAVING events > 0) AS k
LEFT JOIN (
  SELECT toDateOrZero(toString(month * 100 + 1)) AS month, kind, sum(n) AS live,
         arraySort(x -> x.1, groupArray((b, n))) AS h, arrayCumSum(x -> x.2, h) AS c,
         arrayMap(p -> h[arrayFirstIndex(x -> x * 100 >= live * p, c)].1, [50, 95]) AS q,
         -- the bounds of a bucket: -1 is before created_at, 0 the same second, i from 2^(i-1) to 2^i
         arrayMap(b -> if(b < 0, (NULL, toUInt64(0)),
                          (toNullable(intDiv(bitShiftLeft(toUInt64(1), toUInt8(b)), 2)),
                           bitShiftLeft(toUInt64(1), toUInt8(b)))), q) AS bounds,
         bounds[1] AS p50, bounds[2] AS p95
  FROM bigbrotr.delay_first FINAL WHERE ins <= done
  GROUP BY month, kind HAVING live > 0) AS d ON d.month = k.month AND d.kind = k.kind
SETTINGS join_use_nulls = 0
COMMENT 'How long after created_at the events of a month and kind first arrived live at this host: the buckets of the median and of the 95th percentile. The histogram is in bb.delay_first.';

CREATE OR REPLACE VIEW bb.relay_lag_summary (
  relay       String         COMMENT 'The relay that the table counted, as its canonical URL (relay map).',
  month       Date           COMMENT 'Month of created_at, UTC, as its first day.',
  events      UInt64         COMMENT 'Live copies on the relay whose author declares it as a write relay at created_at: the denominator of the two buckets.',
  p50_from_ms UInt64         COMMENT 'Start of the bucket that holds the median lag (nearest rank), included, milliseconds.',
  p50_to_ms   UInt64         COMMENT 'End of that bucket, excluded.',
  p95_from_ms UInt64         COMMENT 'Start of the bucket that holds the 95th percentile, included, milliseconds.',
  p95_to_ms   UInt64         COMMENT 'End of that bucket, excluded.',
  as_of       Nullable(Date) COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_lag') AS done
SELECT r.url AS relay, t.month AS month, t.events AS events, intDiv(t.ends[1], 2) AS p50_from_ms, t.ends[1] AS p50_to_ms,
       intDiv(t.ends[2], 2) AS p95_from_ms, t.ends[2] AS p95_to_ms, toDate(nullIf(done, 0)) AS as_of
FROM (SELECT relay, toDateOrZero(toString(month * 100 + 1)) AS month, sum(n) AS events,
             arraySort(x -> x.1, groupArray((b, n))) AS h, arrayCumSum(x -> x.2, h) AS c,
             arrayMap(p -> bitShiftLeft(toUInt64(1), toUInt8(h[arrayFirstIndex(x -> x * 100 >= events * p, c)].1)), [50, 95]) AS ends
      FROM bigbrotr.relay_lag FINAL WHERE ins <= done
      GROUP BY relay, month HAVING events > 0) AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
COMMENT 'The arrival delay of copies on a relay, measured from this host: first live arrival on the relay less the first live arrival anywhere, as the buckets of the median and of the 95th percentile. It holds the network distance from this host.';

CREATE OR REPLACE VIEW bb.retention_horizon (
  relay       String           COMMENT 'The canonical relay (relay map).',
  access      String           COMMENT 'anon, or auth for a session after NIP-42 AUTH.',
  kind        Nullable(UInt16) COMMENT 'The kind that the relay drops sooner than the rest; NULL: the horizon of every other kind.',
  observed_at DateTime64(3)    COMMENT 'Start of the audit session that found the horizon, UTC milliseconds.',
  session     UInt64           COMMENT 'That session (bb.session).',
  t_from      UInt64           COMMENT 'Start of the audited window of created_at, Unix seconds.',
  t_min       UInt64           COMMENT 'The horizon: the relay held no event with created_at in [t_from, t_min), of the kinds outside kinds_skipped.',
  horizon_s   Int64            COMMENT 'observed_at less t_min in whole seconds: how far back the relay reached.',
  kinds_skipped Array(Tuple(first UInt16, last UInt16)) COMMENT 'Kinds of which the row says nothing, as runs (first, last), both included: the audit did not ask for them, or they have a horizon of their own.',
  declared    Nullable(String) COMMENT 'The retention entries of the latest NIP-11 document of the relay, as JSON: a policy that it states; NULL when it states none.'
) AS
SELECT r.url AS relay, toString(h.access) AS access, h.of AS kind, h.x.1 AS observed_at, h.x.4 AS session, h.x.2 AS t_from,
       h.x.3 AS t_min, toInt64(toUnixTimestamp(observed_at)) - toInt64(t_min) AS horizon_s,
       CAST(h.x.5, 'Array(Tuple(first UInt16, last UInt16))') AS kinds_skipped,
       nullIf(JSONExtractRaw(f.facts, 'retention'), '') AS declared
FROM (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS relay, access,
             t.kind AS of,
             -- the newest horizon of the latest audit day
             argMax((at, t_from, t_min, session, skipped), (toDate(at, 'UTC'), t_min, at)) AS x
      -- not one of a few events at the start of a window, which says nothing of how far back the relay reaches
      FROM bigbrotr.retention AS t WHERE t_min - t_from > 3 * 86400 GROUP BY relay, access, of) AS h
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = h.relay
LEFT JOIN bigbrotr.nip11_facts AS f ON f.relay = h.relay
SETTINGS join_use_nulls = 0
COMMENT 'The newest horizon of the latest audit day of each relay and access, and of each kind that the relay drops sooner than the rest, beside the retention that the relay declares. A relay whose audits found no horizon more than 3 days above the start of its window has no row.';

CREATE OR REPLACE VIEW bb.arrival_spread (
  month   Date           COMMENT 'Month of created_at, UTC, as its first day.',
  kind    UInt16         COMMENT 'Event kind.',
  k_band  UInt8          COMMENT 'Band of the relays with a live arrival, by its lower bound: 2, 3 (3-4), 5 (5-9), 10 (10-19), 20 (20-49), 50 (50 and more). The spread grows with it: never add two bands.',
  from_ms UInt64         COMMENT 'Start of the bucket of the spread, included, milliseconds.',
  to_ms   UInt64         COMMENT 'End of the bucket, excluded.',
  events  UInt64         COMMENT 'Events of the bucket.',
  as_of   Nullable(Date) COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'arrival_spread') AS done
SELECT toDateOrZero(toString(t.month * 100 + 1)) AS month, t.kind AS kind, t.kb AS k_band,
       intDiv(to_ms, 2) AS from_ms, bitShiftLeft(toUInt64(1), t.b) AS to_ms,   -- b = 0: from 0 to 1
       sum(t.n) AS events, toDate(nullIf(done, 0)) AS as_of
FROM bigbrotr.arrival_spread AS t FINAL
WHERE t.ins <= done
GROUP BY t.month, t.kind, t.kb, t.b
COMMENT 'Events with a live arrival on 2 relays or more, by the time between the first and the last of these arrivals within 7 days, as this host saw them by its clock, also while that clock was wrong. The time does not say how an event came to a relay: clients send to several relays, and some relays copy events from others.';

-- An answer is of one address, so the answers of two addresses add: the relay is that of the loaded map.
CREATE OR REPLACE VIEW bb.id_checks (
  relay                        String            COMMENT 'The canonical relay (relay map).',
  month                        Date              COMMENT 'Month in which the ids were asked, UTC, as its first day.',
  announced_served             UInt64            COMMENT 'Ids that the relay listed in its NIP-77 set and gave.',
  announced_not_served         UInt64            COMMENT 'Ids that it listed and did not give.',
  announced_not_checkable      UInt64            COMMENT 'Ids that it listed, with no answer that says either.',
  announced_not_served_share   Nullable(Float64) COMMENT 'announced_not_served over announced_served + announced_not_served, 0 to 1; NULL when both are 0.',
  claimed_absent_served        UInt64            COMMENT 'Ids that its set or its answers left out, and that it gave when asked by id.',
  claimed_absent_not_served    UInt64            COMMENT 'Ids left out that it did not give: the expected outcome.',
  claimed_absent_not_checkable UInt64            COMMENT 'Ids left out, with no answer that says either.',
  claimed_absent_served_share  Nullable(Float64) COMMENT 'claimed_absent_served over claimed_absent_served + claimed_absent_not_served, 0 to 1; NULL when both are 0.',
  as_of                        Nullable(Date)    COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'id_checks') AS done
SELECT r.url AS relay, toDateOrZero(toString(t.month * 100 + 1)) AS month,
       sumIf(t.served, t.claim = 'announced') AS announced_served,
       sumIf(t.not_served, t.claim = 'announced') AS announced_not_served,
       sumIf(t.not_checkable, t.claim = 'announced') AS announced_not_checkable,
       announced_not_served / nullIf(announced_served + announced_not_served, 0) AS announced_not_served_share,
       sumIf(t.served, t.claim != 'announced') AS claimed_absent_served,
       sumIf(t.not_served, t.claim != 'announced') AS claimed_absent_not_served,
       sumIf(t.not_checkable, t.claim != 'announced') AS claimed_absent_not_checkable,
       claimed_absent_served / nullIf(claimed_absent_served + claimed_absent_not_served, 0) AS claimed_absent_served_share,
       toDate(nullIf(done, 0)) AS as_of
FROM bigbrotr.id_checks AS t FINAL
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(t.relay), t.relay)
WHERE t.ins <= done AND t.claim != 'deleted_target'
GROUP BY r.url, t.month
COMMENT 'What a relay did with the ids that spot checks asked it, per month: two rates that never add, because the two claims select different ids. The ids of a deletion request are in bb.deletion_compliance.';

-- The monthly tables: each view reads the newest run of a month.

CREATE OR REPLACE VIEW bb.deletion_compliance (
  month           Date           COMMENT 'Month of created_at of the target, UTC, as its first day; 1970-01-01: every month before 2020.',
  relay           String         COMMENT 'The canonical relay, by the relay map of the run.',
  kind            UInt16         COMMENT 'Kind of the target.',
  told            UInt64         COMMENT 'Targets that the relay held when the deletion request reached it: the denominator of the four below, which add up to it.',
  still_served    UInt64         COMMENT 'Targets that it served to a spot check after the request.',
  still_announced UInt64         COMMENT 'Targets that an audit after the request found in its NIP-77 set.',
  removed         UInt64         COMMENT 'Targets that it no longer has.',
  unknown         UInt64         COMMENT 'The rest of told: no check and no audit after the request says what the relay did.',
  as_of           Nullable(Date) COMMENT 'The insert day of the run that counted the month, UTC.'
) AS
SELECT toDateOrZero(toString(t.month * 100 + 1)) AS month,
       r.url AS relay, t.kind AS kind, sum(t.told) AS told, sum(t.still_served) AS still_served,
       sum(t.still_announced) AS still_announced, sum(t.removed) AS removed,
       toUInt64(told - still_served - still_announced - removed) AS unknown, toDate(any(t.as_of)) AS as_of
FROM bigbrotr.deletion_compliance AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
WHERE (t.month, t.as_of) IN (SELECT month, max(as_of) FROM bigbrotr.deletion_compliance GROUP BY month)
GROUP BY t.month, r.url, t.kind
COMMENT 'What each relay did with the targets of the deletion requests that it received. A relay that never had the request is not here, and neither is a target of a restricted kind. A request stored at meta names no target.';

CREATE OR REPLACE VIEW bb.no_holder_left (
  month       Date           COMMENT 'Month of created_at, UTC, as its first day; 1970-01-01: every month before 2020.',
  kind        UInt16         COMMENT 'Event kind.',
  events      UInt64         COMMENT 'Events that at least one relay was seen holding: the denominator of the three below.',
  none_left   UInt64         COMMENT 'Events that no holder still has, each holder audited, with no known cause for the loss.',
  caused      UInt64         COMMENT 'Events that a holder lost for a cause: its retention, a newer version, a deletion request or the expiration.',
  not_audited UInt64         COMMENT 'Events with a holder that no audit covered: unknown.',
  as_of       Nullable(Date) COMMENT 'The insert day of the run that counted the month, UTC.'
) AS
SELECT toDateOrZero(toString(t.month * 100 + 1)) AS month,
       t.kind AS kind, sum(t.events) AS events, sum(t.none_left) AS none_left, sum(t.caused) AS caused,
       sum(t.not_audited) AS not_audited, toDate(any(t.as_of)) AS as_of
FROM bigbrotr.no_holder_left AS t
WHERE (t.month, t.as_of) IN (SELECT month, max(as_of) FROM bigbrotr.no_holder_left GROUP BY month)
GROUP BY t.month, t.kind
COMMENT 'Events that no audited holder still has, per month and kind. A relay that this installation does not read may still have them.';

CREATE OR REPLACE VIEW bb.selective_absence (
  month            Date              COMMENT 'Month of created_at, UTC, as its first day; 1970-01-01: every month before 2020.',
  relay            String            COMMENT 'The canonical relay, by the relay map of the run.',
  kind             UInt16            COMMENT 'Event kind.',
  expected         UInt64            COMMENT 'Events that the relay was expected to hold: the denominator of missing_share.',
  refused_or_never UInt64            COMMENT 'Expected events that it never served.',
  removed          Nullable(UInt64)  COMMENT 'Expected events that it served before and an audit found gone, with no known cause; NULL when none of them was audited.',
  audited          UInt64            COMMENT 'Expected events inside an audit of the relay: the denominator of removed.',
  missing_share    Nullable(Float64) COMMENT 'refused_or_never + removed over expected, 0 to 1; NULL when expected is 0, and when none was refused and none audited.',
  as_of            Nullable(Date)    COMMENT 'The insert day of the run that counted the month, UTC.'
) AS
SELECT toDateOrZero(toString(t.month * 100 + 1)) AS month,
       r.url AS relay, t.kind AS kind, sum(t.expected) AS expected, sum(t.refused_or_never) AS refused_or_never,
       if(audited = 0 AND expected > 0, NULL, sum(t.removed)) AS removed, sum(t.audited) AS audited,
       if(isNull(removed) AND refused_or_never = 0, NULL, (refused_or_never + ifNull(removed, 0)) / nullIf(expected, 0)) AS missing_share,
       toDate(any(t.as_of)) AS as_of
FROM bigbrotr.selective_absence AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
WHERE (t.month, t.as_of) IN (SELECT month, max(as_of) FROM bigbrotr.selective_absence GROUP BY month)
GROUP BY t.month, r.url, t.kind
COMMENT 'Events that a relay was expected to hold and does not, per month and kind. It does not say why: the client may not have sent them, the relay may admit writes per author, or a removal can have a cause that no event records.';

CREATE OR REPLACE VIEW bb.selective_absence_author (
  month            Date              COMMENT 'Month of created_at, UTC, as its first day; 1970-01-01: every month before 2020.',
  relay            String            COMMENT 'The canonical relay, by the relay map of the run.',
  author           String            COMMENT 'Public key of the author, lower-case hex.',
  kind             UInt16            COMMENT 'Event kind.',
  expected         UInt64            COMMENT 'Events of the author that the relay was expected to hold: 20 or more.',
  days             UInt16            COMMENT 'Distinct created_at days of the expected events: 5 or more.',
  refused_or_never UInt64            COMMENT 'Expected events that it never served.',
  removed          Nullable(UInt64)  COMMENT 'Expected events that it served before and an audit found gone, with no known cause; NULL when none of them was audited.',
  audited          UInt64            COMMENT 'Expected events inside an audit of the relay: the denominator of removed.',
  missing_share    Nullable(Float64) COMMENT 'refused_or_never + removed over expected, 0 to 1; NULL when expected is 0, and when none was refused and none audited.',
  as_of            Nullable(Date)    COMMENT 'The insert day of the run that counted the month, UTC.'
) AS
-- one row per key, never summed: the days of two slices do not add
SELECT toDateOrZero(toString(t.month * 100 + 1)) AS month,
       r.url AS relay, lower(hex(t.author)) AS author, t.kind AS kind, t.expected AS expected, t.days AS days,
       t.refused_or_never AS refused_or_never, if(t.audited = 0, NULL, t.removed) AS removed, t.audited AS audited,
       if(t.audited = 0 AND t.refused_or_never = 0, NULL, (t.refused_or_never + t.removed) / nullIf(t.expected, 0)) AS missing_share,
       toDate(t.as_of) AS as_of
FROM bigbrotr.selective_absence_author AS t
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = t.relay
WHERE (t.month, t.as_of) IN (SELECT month, max(as_of) FROM bigbrotr.selective_absence_author GROUP BY month)
  -- the table holds the cells of an author whom prune --author removed until it is built again
  AND concat('"', lower(hex(t.author)), '"') NOT IN (SELECT arg FROM bigbrotr.prune_log WHERE what = 'author')
COMMENT 'The same per author, for the authors with 20 expected events or more on 5 days or more, without those that prune --author removed. A cell stands out when its share is high while the one of bb.selective_absence for the relay and kind is low.';

-- v0.10: the graph.

CREATE OR REPLACE VIEW bb.follow_span (
  followed   Nullable(String) COMMENT 'The followed key, lower-case hex; NULL: the row of a list itself, one per list, also of an empty one.',
  follower   String           COMMENT 'The author of the lists, lower-case hex.',
  t_from     UInt64           COMMENT 'created_at of the first list of the span, Unix seconds.',
  t_to       Nullable(UInt64) COMMENT 'created_at of the first list after it that does not name the key; NULL: the newest list names it.',
  list_id    String           COMMENT 'Id of the first list of the span, a kind 3 event, lower-case hex.',
  insert_day Date             COMMENT 'The UTC day that list entered.',
  tags_known Bool             COMMENT 'false: the list is stored at meta, so its follows are not known.',
  as_of      Nullable(Date)   COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT nullIf(lower(hex(t.target)), repeat('0', 64)) AS followed, lower(hex(t.author)) AS follower,
       t.t_from AS t_from, nullIf(t.t_to, 18446744073709551615) AS t_to, lower(hex(t.list)) AS list_id,
       toDate(t.ins) AS insert_day, toBool(t.tags_known) AS tags_known,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'list_span') AS as_of
FROM bigbrotr.list_span AS t FINAL
WHERE t.kind = 3
COMMENT 'Which author followed which key, from when to when: one row per unbroken run of lists that name the key. Only the lists that this installation holds: the follows before a list that it missed or removed hold longer here. A row with t_to = t_from never held.';

CREATE OR REPLACE VIEW bb.mutes (
  muted String         COMMENT 'The muted key, lower-case hex.',
  muter String         COMMENT 'The author of the mute list, lower-case hex.',
  as_of Nullable(Date) COMMENT 'The last insert day in the table, UTC.'
) AS
SELECT lower(hex(t.target)) AS muted, lower(hex(t.author)) AS muter,
       (SELECT toDate(nullIf(max(done_ins), 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'list_span') AS as_of
FROM bigbrotr.list_span AS t FINAL
WHERE t.kind = 10000 AND t.t_to = 18446744073709551615 AND t.target != toFixedString('', 32)
COMMENT 'The keys that the current public mute list of an author names (kind 10000). The encrypted part of a list is never read.';

CREATE OR REPLACE VIEW bb.author_counts (
  pubkey           String           COMMENT 'The key, lower-case hex.',
  notes            UInt64           COMMENT 'Kind 1 events of the key, the replies too.',
  replies          UInt64           COMMENT 'Of them, the replies: an e tag whose marker is not mention.',
  reactions_recd   UInt64           COMMENT 'Kind 7 events of other authors whose last p tag is the key.',
  reports_recd     UInt64           COMMENT 'Kind 1984 events of other authors that name the key.',
  reports_sent     UInt64           COMMENT 'Kind 1984 events of the key.',
  first_created_at Nullable(UInt64) COMMENT 'Smallest created_at of the events of the key, those of kind 445 and of the restricted kinds left out; NULL when none is stored.',
  as_of            Nullable(Date)   COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'author_counts') AS done
SELECT lower(hex(t.pubkey)) AS pubkey, sum(t.posts + t.replies) AS notes, sum(t.replies) AS replies,
       sum(t.reactions_recd) AS reactions_recd, sum(t.reports_recd) AS reports_recd,
       sum(t.reports_sent) AS reports_sent, nullIf(min(t.first_ca), 18446744073709551615) AS first_created_at,
       toDate(nullIf(done, 0)) AS as_of
FROM bigbrotr.author_counts AS t FINAL
WHERE t.ins <= done
GROUP BY t.pubkey
COMMENT 'What the record counts for each key: its notes and replies, the reactions and reports of others, its reports. A kind stored at meta counts only in first_created_at.';

CREATE OR REPLACE VIEW bb.rank_runs (
  run         UInt32           COMMENT 'Number of the run; a larger one is newer.',
  as_of       Nullable(Date)   COMMENT 'The cut of the graph: the last insert day in it, UTC.',
  started     DateTime64(3)    COMMENT 'Start of the computation, UTC milliseconds.',
  ended       DateTime64(3)    COMMENT 'End of the computation, UTC milliseconds.',
  seeds       Array(String)    COMMENT 'The keys that the ranking starts from, lower-case hex, in order.',
  seeds_hash  String           COMMENT 'SHA-256 of the seeds one after the other as bytes, lower-case hex.',
  algorithm   UInt16           COMMENT 'Version of the computation.',
  nodes       UInt32           COMMENT 'Keys in the graph: each key of a follow, and the seeds.',
  listed      UInt32           COMMENT 'Keys with a follow list whose follows are known.',
  dangling    UInt32           COMMENT 'Keys that follow nobody.',
  edges       UInt64           COMMENT 'Follows in the graph.',
  aged_lists  UInt32           COMMENT 'Follow lists older than 365 days at the cut.',
  passes      UInt16           COMMENT 'Passes of the computation.',
  l1          Float64          COMMENT 'Change of the scores in the last pass.',
  converged   Bool             COMMENT 'false: the run stopped at its limit of passes and ranked no key.',
  floor       UInt32           COMMENT 'Keys with a score above 1 / nodes.',
  max_score   Float64          COMMENT 'The largest score.',
  service_key Nullable(String) COMMENT 'NIP-85 service key that publishes the run, lower-case hex; NULL: publication was off.'
) AS
SELECT t.run AS run, toDate(t.as_of) AS as_of, t.started AS started, t.ended AS ended,
       arrayMap(s -> lower(hex(s)), t.seeds) AS seeds, lower(hex(t.seeds_hash)) AS seeds_hash,
       t.algorithm AS algorithm, t.nodes AS nodes, t.listed AS listed, t.dangling AS dangling, t.edges AS edges,
       t.aged_lists AS aged_lists, t.passes AS passes, t.l1 AS l1, toBool(t.converged) AS converged,
       t.floor AS floor, t.max_score AS max_score, nullIf(lower(hex(t.service_key)), repeat('0', 64)) AS service_key
FROM bigbrotr.rank_runs AS t FINAL
COMMENT 'Every computation of the ranking, with its seeds, its cut and its graph, also those that did not converge. A rank is an opinion of its seeds: cite both with it.';

CREATE OR REPLACE VIEW bb.rank (
  pubkey           String           COMMENT 'The key, lower-case hex.',
  position         UInt32           COMMENT 'Place of the key by its score, from 1; equal scores by key.',
  rank             UInt8            COMMENT 'The scaled rank: 100 the closest key to the seeds, 0 no closer than a key picked at random.',
  score            Float64          COMMENT 'Score of the key; the scores of a run sum to 1.',
  followers        UInt32           COMMENT 'Followers of the key in the graph of the run.',
  notes            UInt64           COMMENT 'The next six are those of bb.author_counts at the cut: kind 1 events of the key, the replies too.',
  replies          UInt64           COMMENT 'Of them, the replies.',
  reactions_recd   UInt64           COMMENT 'Kind 7 events of other authors whose last p tag is the key.',
  reports_recd     UInt64           COMMENT 'Kind 1984 events of other authors that name the key.',
  reports_sent     UInt64           COMMENT 'Kind 1984 events of the key.',
  first_created_at Nullable(UInt64) COMMENT 'Smallest created_at of the events of the key, those of the restricted kinds and of the kinds that one-time keys sign left out; NULL when no other is stored.',
  run              UInt32           COMMENT 'The run, and with the columns after it what bb.rank_runs says of it.',
  as_of            Nullable(Date)   COMMENT 'The cut of the graph and of the counts: the last insert day in them, UTC.',
  started          DateTime64(3)    COMMENT 'Start of the computation, UTC milliseconds.',
  ended            DateTime64(3)    COMMENT 'End of the computation, UTC milliseconds.',
  seeds            Array(String)    COMMENT 'The keys whose opinion the rank is, lower-case hex, in order.',
  seeds_hash       String           COMMENT 'SHA-256 of the seeds one after the other as bytes, lower-case hex.',
  algorithm        UInt16           COMMENT 'Version of the computation.',
  nodes            UInt32           COMMENT 'Keys in the graph.',
  listed           UInt32           COMMENT 'Keys with a follow list whose follows are known.',
  dangling         UInt32           COMMENT 'Keys that follow nobody.',
  edges            UInt64           COMMENT 'Follows in the graph.',
  aged_lists       UInt32           COMMENT 'Follow lists older than 365 days at the cut.',
  passes           UInt16           COMMENT 'Passes of the computation.',
  l1               Float64          COMMENT 'Change of the scores in the last pass.',
  converged        Bool             COMMENT 'true: a run that did not converge ranks no key.',
  floor            UInt32           COMMENT 'Keys with a score above 1 / nodes.',
  max_score        Float64          COMMENT 'The largest score.',
  service_key      Nullable(String) COMMENT 'NIP-85 service key that publishes the run, lower-case hex; NULL: publication was off.'
) AS
SELECT lower(hex(k.pubkey)) AS pubkey, k.position AS position, k.rank AS rank, k.score AS score,
       k.followers AS followers, k.posts + k.replies AS notes, k.replies AS replies,
       k.reactions_recd AS reactions_recd, k.reports_recd AS reports_recd, k.reports_sent AS reports_sent,
       nullIf(k.first_ca, 18446744073709551615) AS first_created_at,
       r.run AS run, r.as_of AS as_of, r.started AS started, r.ended AS ended, r.seeds AS seeds,
       r.seeds_hash AS seeds_hash, r.algorithm AS algorithm, r.nodes AS nodes, r.listed AS listed,
       r.dangling AS dangling, r.edges AS edges, r.aged_lists AS aged_lists, r.passes AS passes, r.l1 AS l1,
       r.converged AS converged, r.floor AS floor, r.max_score AS max_score, r.service_key AS service_key
FROM bigbrotr.rank AS k
INNER JOIN bb.rank_runs AS r ON r.run = k.run
-- the number alone, so that the read opens the one partition of the run; of a run whose keys are here
WHERE k.run = (SELECT max(run) FROM bigbrotr.rank
               WHERE run IN (SELECT run FROM bigbrotr.rank_runs FINAL WHERE converged = 1))
COMMENT 'The keys of the newest run of the ranking that converged, from the point of view of its seeds. Every run: bb.rank_runs.';

-- v0.10: the zap receipts.

CREATE OR REPLACE VIEW bb.zap_month (
  month                 Date             COMMENT 'Month of created_at of the receipts, UTC, as its first day.',
  target_type           Enum8('p' = 1, 'e' = 2, 'P' = 3) COMMENT 'What target is: p the receiver, e the zapped event, P the stated sender, which an anonymous zap does not have. A receipt has a row under each that it names: never add two types.',
  target                String           COMMENT 'The key or the event id, lower-case hex.',
  receipts              UInt64           COMMENT 'Receipts that count: a valid amount, a request that matches, an invoice not seen before, and none of the classes below.',
  msat                  UInt64           COMMENT 'The sum of the amounts that they state, millisatoshi.',
  p50_msat              Nullable(UInt64) COMMENT 'Median of these amounts (nearest rank); NULL when no receipt counts.',
  invalid               UInt64           COMMENT 'Receipts with no valid amount or with a request that does not match.',
  repeated              UInt64           COMMENT 'Receipts of an invoice that counted before.',
  implausible           UInt64           COMMENT 'Receipts above 1,000,000 sats.',
  self_count            UInt64           COMMENT 'Receipts whose stated sender is the receiver.',
  self_msat             UInt64           COMMENT 'The sum of their amounts, in no other sum.',
  receiver_signed_count UInt64           COMMENT 'Receipts that the receiver signed.',
  receiver_signed_msat  UInt64           COMMENT 'The sum of their amounts, in no other sum.',
  as_of                 Nullable(Date)   COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'zap_month') AS done
SELECT toDateOrZero(toString(t.month * 100 + 1)) AS month,
       t.target_type AS target_type, lower(hex(t.target)) AS target, sum(t.receipts) AS receipts, sum(t.msat) AS msat,
       if(sum(length(t.amounts)) = 0, NULL, quantileExactLowArray(0.5)(t.amounts)) AS p50_msat,
       sum(t.invalid) AS invalid, sum(t.repeated) AS repeated, sum(t.implausible) AS implausible,
       sum(t.self_n) AS self_count, sum(t.self_msat) AS self_msat, sum(t.recv_n) AS receiver_signed_count,
       sum(t.recv_msat) AS receiver_signed_msat, toDate(nullIf(done, 0)) AS as_of
FROM bigbrotr.zap_month AS t FINAL
WHERE t.ins <= done
GROUP BY t.month, t.target_type, t.target
COMMENT 'Receipt amounts (unverified): what kind 9735 zap receipts state, per month and receiver, zapped event or stated sender. A receipt is a claim of its publisher. One that is stored without its tags names nobody, so a month of such ones alone has no row here: their number is in bb.zap_signer_month.';

CREATE OR REPLACE VIEW bb.zap_signer_month (
  month                 Date           COMMENT 'Month of created_at of the receipts, UTC, as its first day.',
  signer                String         COMMENT 'The key that signed the receipts, lower-case hex.',
  receipts              UInt64         COMMENT 'Receipts of the signer that count, as in bb.zap_month.',
  invalid               UInt64         COMMENT 'Receipts with no valid amount or with a request that does not match, also those that name no key.',
  repeated              UInt64         COMMENT 'Receipts of an invoice that counted before.',
  implausible           UInt64         COMMENT 'Receipts above 1,000,000 sats.',
  self_count            UInt64         COMMENT 'Receipts whose stated sender is the receiver.',
  receiver_signed_count UInt64         COMMENT 'Receipts that the receiver signed: signer is the receiver.',
  unknown               UInt64         COMMENT 'Receipts stored with no tags (level meta): what they state is not known.',
  as_of                 Nullable(Date) COMMENT 'The last insert day in the counts, UTC.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'zap_signer_month') AS done
SELECT toDateOrZero(toString(t.month * 100 + 1)) AS month, lower(hex(t.signer)) AS signer,
       sum(t.receipts) AS receipts, sum(t.invalid) AS invalid, sum(t.repeated) AS repeated, sum(t.implausible) AS implausible,
       sum(t.self_n) AS self_count, sum(t.recv_n) AS receiver_signed_count, sum(t.unknown) AS unknown,
       toDate(nullIf(done, 0)) AS as_of
FROM bigbrotr.zap_signer_month AS t FINAL
WHERE t.ins <= done
GROUP BY t.month, t.signer
COMMENT 'The zap receipts by the key that signed them, each one in one row and in one count: a few servers sign most of them, so read the share of the largest signers beside every sum of bb.zap_month.';

-- Lookup views: parametric, each hits a key. The id, author and value parameters are hex.

-- Not a view of bb: the row of one event by its id, with its coordinate, for bb.event_by_id and for the core, which has
-- the marks of an event by reads of its own: the engine plans the reads of the marks in the view for them also when a
-- statement asks for no mark.
CREATE OR REPLACE VIEW event_found AS
WITH
  -- the id_index rows of the 8-byte prefix: prefixes collide, so up to 8 events (a 64-bit multi-collision of 9 ids)
  (SELECT groupArray((kind, created_at, pk4)) FROM (
     SELECT DISTINCT kind, created_at, pk4 FROM bigbrotr.id_index WHERE id8 = substring(unhex({id:String}), 1, 8)
     LIMIT 8)) AS l
SELECT e.*, if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
                concat(toString(kind), ':', lower(hex(pubkey)), ':',
                       if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')), '') AS coordinate
FROM bigbrotr.events AS e FINAL
-- the events key range of each row, as in bb.feed: kind and created_at from the tuple in has(l, ...), the pubkey
-- prefix from startsWith, one term per row
WHERE (startsWith(e.pubkey, l[1].3) OR startsWith(e.pubkey, l[2].3) OR startsWith(e.pubkey, l[3].3) OR startsWith(e.pubkey, l[4].3)
       OR startsWith(e.pubkey, l[5].3) OR startsWith(e.pubkey, l[6].3) OR startsWith(e.pubkey, l[7].3) OR startsWith(e.pubkey, l[8].3))
  AND has(l, (e.kind, e.created_at, substring(e.pubkey, 1, 4)))
  AND e.id = unhex({id:String})
SETTINGS do_not_merge_across_partitions_select_final = 1;

CREATE OR REPLACE VIEW bb.event_by_id (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed.',
  tags        Array(Array(String))                         COMMENT 'The tags; at level meta only the first d of an addressable kind and the first expiration.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level.',
  received_bytes UInt32                                     COMMENT 'Bytes of content as received, at every level.',
  insert_day  Date                                         COMMENT 'The UTC day the first body row of this id at its level entered.',
  deletion_requested Nullable(Bool)                        COMMENT 'The author asked to delete it (NIP-09), by a request in the record now; NULL when none is found before the first closed day of deletion in bb.derived_state.',
  expired     Bool                                         COMMENT 'Its expiration tag (NIP-40) is in the past now.',
  vanish_requested Nullable(Bool)                          COMMENT 'The author asked every relay to vanish (NIP-62, ALL_RELAYS) at or after created_at; NULL as in deletion_requested.'
) AS
WITH
  (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked,
  page AS (SELECT * FROM bigbrotr.event_found(id = {id:String})),
  -- the requests in the record now that name a row of the page: a kind 5 of its author through tags, a kind 62 by the key
  live AS (
    SELECT t[1] AS tk, if(tk = 'e', unhex(t[2]), t[2]) AS target, substring(pubkey, 1, 32) AS author, '' AS scope,
           created_at AS del_ca
    FROM bigbrotr.events ARRAY JOIN tags AS t
    WHERE kind = 5 AND pubkey IN (SELECT pubkey FROM page) AND t[1] IN ('e', 'a')
      AND t[2] IN (SELECT arrayJoin([lower(hex(id)), coordinate]) FROM page) AND t[2] != ''
      AND created_at IN (
        SELECT created_at FROM bigbrotr.tags
        WHERE name IN ('e', 'a') AND kind = 5 AND pk4 IN (SELECT substring(pubkey, 1, 4) FROM page)
          AND value IN (SELECT arrayJoin([lower(hex(id)), coordinate]) FROM page))
    UNION ALL
    SELECT 'v', substring(pubkey, 1, 32), substring(pubkey, 1, 32), '', created_at FROM bigbrotr.events
    WHERE kind = 62 AND pubkey IN (SELECT pubkey FROM page)
      AND arrayExists(t -> t[1] = 'relay' AND t[2] = 'ALL_RELAYS', tags)),
  -- these and the ones that the job has read: its id, its coordinate or its author, as in bb.event
  requests AS (
    SELECT p.id AS id, d.tk AS tk
    FROM (SELECT id, pubkey, created_at,
                 arrayJoin([(if(kind = 5, '', 'e'), substring(id, 1, 32)), ('a', coordinate), ('v', substring(pubkey, 1, 32))]) AS key
          FROM page) AS p
    INNER JOIN (SELECT toString(tk) AS tk, target, substring(author, 1, 32) AS author, scope, del_ca
                FROM bigbrotr.deletion
                WHERE target != '' AND target IN (
                  SELECT arrayJoin([substring(id, 1, 32), coordinate, substring(pubkey, 1, 32)]) FROM page)
                UNION ALL SELECT * FROM live) AS d
            ON d.tk = p.key.1 AND d.target = p.key.2 AND d.author = substring(p.pubkey, 1, 32)
    WHERE d.tk = 'e' OR d.del_ca >= p.created_at AND d.scope = '')
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS received_bytes,
       toDate(e.ins) AS insert_day,
       toBool(if(e.id IN (SELECT id FROM requests WHERE tk != 'v'), true, if(asked, false, NULL))) AS deletion_requested,
       toBool(match(arrayFirst(t -> t[1] = 'expiration', e.tags)[2] AS expiration, '^0*[1-9][0-9]{0,18}$')
              AND toUInt64OrZero(expiration) <= toUnixTimestamp(now())) AS expired,
       toBool(if(e.id IN (SELECT id FROM requests WHERE tk = 'v'), true, if(asked, false, NULL))) AS vanish_requested
FROM page AS e
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The event {id}, as bb.event: through id_index, then the events key. No row: not stored, or its insert day is not indexed yet.';

CREATE OR REPLACE VIEW bb.sightings_of (
  id         String           COMMENT 'Event id, lower-case hex.',
  relay      String           COMMENT 'The canonical relay (relay map).',
  method     String           COMMENT 'live, req, neg (announced, not served) or import.',
  access     String           COMMENT 'anon or auth.',
  import_id  Nullable(UInt16) COMMENT 'The import run that brought the row; NULL for a sighting of this installation.',
  first_seen DateTime64(3)    COMMENT 'First arrival over the addresses of the relay, UTC milliseconds.',
  delay_ms   Nullable(Int64)  COMMENT 'first_seen - created_at in milliseconds, for a live sighting of this installation only; else NULL.'
) AS
WITH loc AS (SELECT created_at FROM bigbrotr.id_index
             WHERE id8 = substring(unhex({id:String}), 1, 8))   -- every id8 match: prefixes collide
SELECT lower({id:String}) AS id, r.url AS relay,
       replaceOne(toString(s.method), '_auth', '') AS method,
       if(endsWith(toString(s.method), '_auth'), 'auth', 'anon') AS access,
       nullIf(s.src, 0) AS import_id, CAST(min(s.first_seen) AS DateTime64(3)) AS first_seen,
       -- a created_at from year 10000 on has no delay that fits: NULL
       if(method = 'live' AND s.src = 0 AND any(s.created_at) < 253402300800,
          toUnixTimestamp64Milli(min(s.first_seen)) - toInt64(any(s.created_at)) * 1000, NULL) AS delay_ms
FROM bigbrotr.sightings AS s
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(s.relay), s.relay)
WHERE s.created_at IN (SELECT created_at FROM loc) AND s.id = unhex({id:String})
GROUP BY r.url, method, access, s.src
COMMENT 'Which relays had event {id}, by method, access and import run, first seen when. No row when provenance was off: config_log tells not recorded from no relay.';

CREATE OR REPLACE VIEW bb.events_of (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed.',
  tags        Array(Array(String))                         COMMENT 'The tags; at level meta only the first d of an addressable kind and the first expiration.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level.',
  received_bytes UInt32                                     COMMENT 'Bytes of content as received, at every level.',
  insert_day  Date                                         COMMENT 'The UTC day the first body row of this id at its level entered.',
  deletion_requested Nullable(Bool)                        COMMENT 'The author asked to delete it (NIP-09), by a request that entered up to as_of of deletion in bb.derived_state; NULL before the first such day.',
  expired     Bool                                         COMMENT 'Its expiration tag (NIP-40) is in the past now.',
  vanish_requested Nullable(Bool)                          COMMENT 'The author asked every relay to vanish (NIP-62, ALL_RELAYS) at or after created_at; NULL as in deletion_requested.'
) AS
WITH
  (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked,
  page AS (
    SELECT e.*, if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
                    concat(toString(kind), ':', lower(hex(pubkey)), ':',
                           if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')), '') AS coordinate
    FROM bigbrotr.events AS e FINAL
    WHERE e.pubkey = unhex({author:String})
      AND (has({kinds:Array(UInt16)}, e.kind)                     -- the events key, per kind
           OR (empty({kinds:Array(UInt16)})                       -- every kind: through by_author
               AND (e.kind, e.created_at) IN (SELECT kind, created_at FROM bigbrotr.by_author
                                              WHERE pk8 = substring(unhex({author:String}), 1, 8))))),
  -- the requests that name a row of the page: its id, its coordinate or its author, as in bb.event
  requests AS (
    SELECT p.id AS id, d.tk AS tk
    FROM (SELECT id, pubkey, created_at,
                 arrayJoin([(if(kind = 5, '', 'e'), substring(id, 1, 32)), ('a', coordinate), ('v', substring(pubkey, 1, 32))]) AS key
          FROM page) AS p
    INNER JOIN (SELECT tk, target, author, scope, del_ca FROM bigbrotr.deletion
                WHERE target != '' AND target IN (
                  SELECT arrayJoin([substring(id, 1, 32), coordinate, substring(pubkey, 1, 32)]) FROM page)) AS d
            ON toString(d.tk) = p.key.1 AND d.target = p.key.2 AND d.author = p.pubkey
    WHERE d.tk = 'e' OR d.del_ca >= p.created_at AND d.scope = '')
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS received_bytes,
       toDate(e.ins) AS insert_day,
       toBool(if(asked, e.id IN (SELECT id FROM requests WHERE tk != 'v'), NULL)) AS deletion_requested,
       toBool(match(arrayFirst(t -> t[1] = 'expiration', e.tags)[2] AS expiration, '^0*[1-9][0-9]{0,18}$')
              AND toUInt64OrZero(expiration) <= toUnixTimestamp(now())) AS expired,
       toBool(if(asked, e.id IN (SELECT id FROM requests WHERE tk = 'v'), NULL)) AS vanish_requested
FROM page AS e
ORDER BY created_at DESC, id
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The events of {author} of the kinds {kinds}, newest first, as bb.event; kinds = [] gives every kind, through by_author.';

CREATE OR REPLACE VIEW bb.feed (
  id          String                                       COMMENT 'Event id, lower-case hex.',
  pubkey      String                                       COMMENT 'Public key of the author, lower-case hex.',
  kind        UInt16                                       COMMENT 'Event kind.',
  created_at  UInt64                                       COMMENT 'The time the author wrote, Unix seconds, as signed.',
  tags        Array(Array(String))                         COMMENT 'The tags; at level meta only the first d of an addressable kind and the first expiration.',
  content     Nullable(String)                             COMMENT 'The content; NULL unless level = full.',
  sig         Nullable(String)                             COMMENT 'Signature, lower-case hex; NULL at level meta.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'Storage level.',
  received_bytes UInt32                                     COMMENT 'Bytes of content as received, at every level.',
  insert_day  Date                                         COMMENT 'The UTC day the first body row of this id at its level entered.',
  deletion_requested Nullable(Bool)                        COMMENT 'The author asked to delete it (NIP-09), by a request that entered up to as_of of deletion in bb.derived_state; NULL before the first such day.',
  expired     Bool                                         COMMENT 'Its expiration tag (NIP-40) is in the past now.',
  vanish_requested Nullable(Bool)                          COMMENT 'The author asked every relay to vanish (NIP-62, ALL_RELAYS) at or after created_at; NULL as in deletion_requested.'
) AS
WITH
  -- The newest 100 locator rows of the kind. Unmerged parts hold a row any number of times (a replayed epoch, a level
  -- raise and a rebuilt day each write it again), and it counts once: the read goes in key order from the end of each
  -- part, the copies of a row meet in the merge of the parts, and the read stops at row 100. So it reads the copies of
  -- those 100 rows and about 2 granules of each part, never the kind. The first two settings do that: with no LIMIT at
  -- the read (DISTINCT stops it), the engine buffers each part before the merge (2.1 M rows read of 3 M) and reads
  -- blocks of 65,409 rows (162,000 of 1.2 M). The other three are the defaults of the engine: a caller that sets one
  -- to 0 would turn the read in key order off and read every by_time row of the kind. A setting of this SELECT wins
  -- over the caller's; on the inner SELECT the three have no effect (measured).
  (SELECT groupArray((created_at, id8, pk4)) FROM (
     SELECT DISTINCT created_at, id8, pk4 FROM bigbrotr.by_time WHERE kind = {kind:UInt16}
     ORDER BY created_at DESC, id8 DESC, pk4 DESC LIMIT 100)
   SETTINGS read_in_order_use_buffering = 0, max_block_size = 1024,   -- a block is one granule of by_time
            optimize_read_in_order = 1, query_plan_read_in_order = 1, query_plan_enable_optimizations = 1) AS n,
  (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked,
  page AS (
    SELECT e.*, if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
                    concat(toString(kind), ':', lower(hex(pubkey)), ':',
                           if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')), '') AS coordinate
    FROM bigbrotr.events AS e FINAL
    -- One key range of events per locator row: the kind, the pubkey prefix pk4, and created_at, which the engine takes
    -- from the tuple in has(n, ...). It finds no key range through substring(pubkey, 1, 4) or an array of prefixes, only
    -- through a constant prefix in startsWith: so one term per row, and the rows read do not grow with the kind. A row of
    -- n that does not exist is a tuple of zeros: its range holds no row of n.
    WHERE e.kind = {kind:UInt16}
      AND (startsWith(e.pubkey, n[1].3) OR startsWith(e.pubkey, n[2].3) OR startsWith(e.pubkey, n[3].3)
           OR startsWith(e.pubkey, n[4].3) OR startsWith(e.pubkey, n[5].3) OR startsWith(e.pubkey, n[6].3)
           OR startsWith(e.pubkey, n[7].3) OR startsWith(e.pubkey, n[8].3) OR startsWith(e.pubkey, n[9].3)
           OR startsWith(e.pubkey, n[10].3) OR startsWith(e.pubkey, n[11].3) OR startsWith(e.pubkey, n[12].3)
           OR startsWith(e.pubkey, n[13].3) OR startsWith(e.pubkey, n[14].3) OR startsWith(e.pubkey, n[15].3)
           OR startsWith(e.pubkey, n[16].3) OR startsWith(e.pubkey, n[17].3) OR startsWith(e.pubkey, n[18].3)
           OR startsWith(e.pubkey, n[19].3) OR startsWith(e.pubkey, n[20].3) OR startsWith(e.pubkey, n[21].3)
           OR startsWith(e.pubkey, n[22].3) OR startsWith(e.pubkey, n[23].3) OR startsWith(e.pubkey, n[24].3)
           OR startsWith(e.pubkey, n[25].3) OR startsWith(e.pubkey, n[26].3) OR startsWith(e.pubkey, n[27].3)
           OR startsWith(e.pubkey, n[28].3) OR startsWith(e.pubkey, n[29].3) OR startsWith(e.pubkey, n[30].3)
           OR startsWith(e.pubkey, n[31].3) OR startsWith(e.pubkey, n[32].3) OR startsWith(e.pubkey, n[33].3)
           OR startsWith(e.pubkey, n[34].3) OR startsWith(e.pubkey, n[35].3) OR startsWith(e.pubkey, n[36].3)
           OR startsWith(e.pubkey, n[37].3) OR startsWith(e.pubkey, n[38].3) OR startsWith(e.pubkey, n[39].3)
           OR startsWith(e.pubkey, n[40].3) OR startsWith(e.pubkey, n[41].3) OR startsWith(e.pubkey, n[42].3)
           OR startsWith(e.pubkey, n[43].3) OR startsWith(e.pubkey, n[44].3) OR startsWith(e.pubkey, n[45].3)
           OR startsWith(e.pubkey, n[46].3) OR startsWith(e.pubkey, n[47].3) OR startsWith(e.pubkey, n[48].3)
           OR startsWith(e.pubkey, n[49].3) OR startsWith(e.pubkey, n[50].3) OR startsWith(e.pubkey, n[51].3)
           OR startsWith(e.pubkey, n[52].3) OR startsWith(e.pubkey, n[53].3) OR startsWith(e.pubkey, n[54].3)
           OR startsWith(e.pubkey, n[55].3) OR startsWith(e.pubkey, n[56].3) OR startsWith(e.pubkey, n[57].3)
           OR startsWith(e.pubkey, n[58].3) OR startsWith(e.pubkey, n[59].3) OR startsWith(e.pubkey, n[60].3)
           OR startsWith(e.pubkey, n[61].3) OR startsWith(e.pubkey, n[62].3) OR startsWith(e.pubkey, n[63].3)
           OR startsWith(e.pubkey, n[64].3) OR startsWith(e.pubkey, n[65].3) OR startsWith(e.pubkey, n[66].3)
           OR startsWith(e.pubkey, n[67].3) OR startsWith(e.pubkey, n[68].3) OR startsWith(e.pubkey, n[69].3)
           OR startsWith(e.pubkey, n[70].3) OR startsWith(e.pubkey, n[71].3) OR startsWith(e.pubkey, n[72].3)
           OR startsWith(e.pubkey, n[73].3) OR startsWith(e.pubkey, n[74].3) OR startsWith(e.pubkey, n[75].3)
           OR startsWith(e.pubkey, n[76].3) OR startsWith(e.pubkey, n[77].3) OR startsWith(e.pubkey, n[78].3)
           OR startsWith(e.pubkey, n[79].3) OR startsWith(e.pubkey, n[80].3) OR startsWith(e.pubkey, n[81].3)
           OR startsWith(e.pubkey, n[82].3) OR startsWith(e.pubkey, n[83].3) OR startsWith(e.pubkey, n[84].3)
           OR startsWith(e.pubkey, n[85].3) OR startsWith(e.pubkey, n[86].3) OR startsWith(e.pubkey, n[87].3)
           OR startsWith(e.pubkey, n[88].3) OR startsWith(e.pubkey, n[89].3) OR startsWith(e.pubkey, n[90].3)
           OR startsWith(e.pubkey, n[91].3) OR startsWith(e.pubkey, n[92].3) OR startsWith(e.pubkey, n[93].3)
           OR startsWith(e.pubkey, n[94].3) OR startsWith(e.pubkey, n[95].3) OR startsWith(e.pubkey, n[96].3)
           OR startsWith(e.pubkey, n[97].3) OR startsWith(e.pubkey, n[98].3) OR startsWith(e.pubkey, n[99].3)
           OR startsWith(e.pubkey, n[100].3))
      -- prefixes collide: the row decides
      AND has(n, (e.created_at, substring(e.id, 1, 8), substring(e.pubkey, 1, 4)))),
  -- the requests that name a row of the page: its id, its coordinate or its author, as in bb.event
  requests AS (
    SELECT p.id AS id, d.tk AS tk
    FROM (SELECT id, pubkey, created_at,
                 arrayJoin([(if(kind = 5, '', 'e'), substring(id, 1, 32)), ('a', coordinate), ('v', substring(pubkey, 1, 32))]) AS key
          FROM page) AS p
    INNER JOIN (SELECT tk, target, author, scope, del_ca FROM bigbrotr.deletion
                WHERE target != '' AND target IN (
                  SELECT arrayJoin([substring(id, 1, 32), coordinate, substring(pubkey, 1, 32)]) FROM page)) AS d
            ON toString(d.tk) = p.key.1 AND d.target = p.key.2 AND d.author = p.pubkey
    WHERE d.tk = 'e' OR d.del_ca >= p.created_at AND d.scope = '')
SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at,
       e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content,
       if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, e.level AS level, e.content_len AS received_bytes,
       toDate(e.ins) AS insert_day,
       toBool(if(asked, e.id IN (SELECT id FROM requests WHERE tk != 'v'), NULL)) AS deletion_requested,
       toBool(match(arrayFirst(t -> t[1] = 'expiration', e.tags)[2] AS expiration, '^0*[1-9][0-9]{0,18}$')
              AND toUInt64OrZero(expiration) <= toUnixTimestamp(now())) AS expired,
       toBool(if(asked, e.id IN (SELECT id FROM requests WHERE tk = 'v'), NULL)) AS vanish_requested
FROM page AS e
ORDER BY created_at DESC, id
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The newest 100 events of kind {kind}, newest first, as bb.event: the newest 100 rows of by_time, each read on its own events key range. Older events of a kind: bb.event with the kind and a created_at range.';

CREATE OR REPLACE VIEW bb.tagged (
  id         String COMMENT 'Event id, lower-case hex.',
  kind       UInt16 COMMENT 'Event kind.',
  pubkey     String COMMENT 'Public key of the author, lower-case hex.',
  created_at UInt64 COMMENT 'The time the author wrote, Unix seconds, as signed.'
) AS
WITH
  -- the pubkey prefixes of the tag rows, 101 at most: more than 100 authors have no key range each
  (SELECT groupArray(pk4) FROM (
     SELECT DISTINCT pk4 FROM bigbrotr.tags WHERE name = {name:String} AND value = {value:String} LIMIT 101)) AS a
SELECT lower(hex(e.id)) AS id, e.kind AS kind, lower(hex(e.pubkey)) AS pubkey, e.created_at AS created_at
FROM bigbrotr.events AS e FINAL
-- The events key range of each author, as in bb.feed: kind and created_at from the tuple, the pubkey prefix from
-- startsWith. A tag of more than 100 authors reads every event of the kinds and months of its rows.
WHERE (length(a) > 100
       OR startsWith(e.pubkey, a[1]) OR startsWith(e.pubkey, a[2]) OR startsWith(e.pubkey, a[3]) OR startsWith(e.pubkey, a[4])
       OR startsWith(e.pubkey, a[5]) OR startsWith(e.pubkey, a[6]) OR startsWith(e.pubkey, a[7]) OR startsWith(e.pubkey, a[8])
       OR startsWith(e.pubkey, a[9]) OR startsWith(e.pubkey, a[10]) OR startsWith(e.pubkey, a[11]) OR startsWith(e.pubkey, a[12])
       OR startsWith(e.pubkey, a[13]) OR startsWith(e.pubkey, a[14]) OR startsWith(e.pubkey, a[15]) OR startsWith(e.pubkey, a[16])
       OR startsWith(e.pubkey, a[17]) OR startsWith(e.pubkey, a[18]) OR startsWith(e.pubkey, a[19]) OR startsWith(e.pubkey, a[20])
       OR startsWith(e.pubkey, a[21]) OR startsWith(e.pubkey, a[22]) OR startsWith(e.pubkey, a[23]) OR startsWith(e.pubkey, a[24])
       OR startsWith(e.pubkey, a[25]) OR startsWith(e.pubkey, a[26]) OR startsWith(e.pubkey, a[27]) OR startsWith(e.pubkey, a[28])
       OR startsWith(e.pubkey, a[29]) OR startsWith(e.pubkey, a[30]) OR startsWith(e.pubkey, a[31]) OR startsWith(e.pubkey, a[32])
       OR startsWith(e.pubkey, a[33]) OR startsWith(e.pubkey, a[34]) OR startsWith(e.pubkey, a[35]) OR startsWith(e.pubkey, a[36])
       OR startsWith(e.pubkey, a[37]) OR startsWith(e.pubkey, a[38]) OR startsWith(e.pubkey, a[39]) OR startsWith(e.pubkey, a[40])
       OR startsWith(e.pubkey, a[41]) OR startsWith(e.pubkey, a[42]) OR startsWith(e.pubkey, a[43]) OR startsWith(e.pubkey, a[44])
       OR startsWith(e.pubkey, a[45]) OR startsWith(e.pubkey, a[46]) OR startsWith(e.pubkey, a[47]) OR startsWith(e.pubkey, a[48])
       OR startsWith(e.pubkey, a[49]) OR startsWith(e.pubkey, a[50]) OR startsWith(e.pubkey, a[51]) OR startsWith(e.pubkey, a[52])
       OR startsWith(e.pubkey, a[53]) OR startsWith(e.pubkey, a[54]) OR startsWith(e.pubkey, a[55]) OR startsWith(e.pubkey, a[56])
       OR startsWith(e.pubkey, a[57]) OR startsWith(e.pubkey, a[58]) OR startsWith(e.pubkey, a[59]) OR startsWith(e.pubkey, a[60])
       OR startsWith(e.pubkey, a[61]) OR startsWith(e.pubkey, a[62]) OR startsWith(e.pubkey, a[63]) OR startsWith(e.pubkey, a[64])
       OR startsWith(e.pubkey, a[65]) OR startsWith(e.pubkey, a[66]) OR startsWith(e.pubkey, a[67]) OR startsWith(e.pubkey, a[68])
       OR startsWith(e.pubkey, a[69]) OR startsWith(e.pubkey, a[70]) OR startsWith(e.pubkey, a[71]) OR startsWith(e.pubkey, a[72])
       OR startsWith(e.pubkey, a[73]) OR startsWith(e.pubkey, a[74]) OR startsWith(e.pubkey, a[75]) OR startsWith(e.pubkey, a[76])
       OR startsWith(e.pubkey, a[77]) OR startsWith(e.pubkey, a[78]) OR startsWith(e.pubkey, a[79]) OR startsWith(e.pubkey, a[80])
       OR startsWith(e.pubkey, a[81]) OR startsWith(e.pubkey, a[82]) OR startsWith(e.pubkey, a[83]) OR startsWith(e.pubkey, a[84])
       OR startsWith(e.pubkey, a[85]) OR startsWith(e.pubkey, a[86]) OR startsWith(e.pubkey, a[87]) OR startsWith(e.pubkey, a[88])
       OR startsWith(e.pubkey, a[89]) OR startsWith(e.pubkey, a[90]) OR startsWith(e.pubkey, a[91]) OR startsWith(e.pubkey, a[92])
       OR startsWith(e.pubkey, a[93]) OR startsWith(e.pubkey, a[94]) OR startsWith(e.pubkey, a[95]) OR startsWith(e.pubkey, a[96])
       OR startsWith(e.pubkey, a[97]) OR startsWith(e.pubkey, a[98]) OR startsWith(e.pubkey, a[99]) OR startsWith(e.pubkey, a[100]))
  AND (e.kind, e.created_at, substring(e.pubkey, 1, 4), substring(e.id, 1, 4)) IN
      (SELECT kind, created_at, pk4, id4 FROM bigbrotr.tags WHERE name = {name:String} AND value = {value:String})
  -- a prefix only narrows: the tags of the event decide
  AND arrayExists(t -> t[1] = {name:String} AND t[2] = {value:String}, e.tags)
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'The events with the single-letter tag {name} = {value}, through the tags locator. A tag of more than 100 authors is slow: it reads the kinds and months of its events. An event at level meta keeps only d, and only of an addressable kind.';

-- bb.coverage and bb.presence read what every address that the relay map counts as the relay asked, and the removed
-- windows from prune_log (docs/spec/data.md#presence): the arg of months, provenance and keep is the JSON array of the
-- removed months, as mon(created_at) values. A row by kind, author or id removes some events of a window, not the
-- window, so only bb.presence reads it; a level row removes no sighting and no event, so neither does.

CREATE OR REPLACE VIEW bb.coverage (
  t_from   UInt64         COMMENT 'Start of a covered created_at window, included, Unix seconds.',
  t_to     UInt64         COMMENT 'End of the window, excluded.',
  sessions UInt64         COMMENT 'Closed sessions whose written windows make up the window.',
  as_of    Nullable(Date) COMMENT 'The last UTC day that the windows of the relay were computed for: they hold the sessions of the insert days up to it.'
) AS
WITH
  target AS (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays
             WHERE url = {relay:String}),
  addresses AS (SELECT id FROM bigbrotr.relays
                WHERE dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) IN target),
  -- the row of the relay, and those of the addresses that a new relay map joined to it, until the table counts by it
  covered AS (SELECT spans, holes, as_of FROM bigbrotr.coverage_span FINAL
              WHERE relay IN addresses AND toString(method) = {method:String} AND toString(access) = {access:String}),
  (SELECT max(as_of) FROM covered) AS last_day,
  -- the sessions that the spans are made of: the written window and the saturated seconds of each
  (SELECT groupArray((t_from, t_to,
                      arrayDistinct(JSONExtract(filter, 'saturated', 'Array(Tuple(second UInt64, kinds Array(UInt16)))').second)))
   FROM bigbrotr.sessions FINAL
   WHERE relay IN addresses AND toString(method) = {method:String} AND toString(access) = {access:String}
     AND method IN ('req', 'neg') AND status != 'open' AND t_from < t_to AND JSONHas(filter, 'until')
     AND NOT JSONExtractBool(filter, 'present') AND ins <= last_day) AS own,
  -- the removed months as created_at windows, sorted: [0, 2020-01-01) for 0, [2040-01-01, 2^64) for 1. The step cuts
  -- them out of the spans too, on the insert day of the removal.
  (SELECT groupUniqArray(multiIf(m = 0, (toUInt64(0), toUInt64(1577836800)),
                                 m = 1, (toUInt64(2208988800), toUInt64(18446744073709551615)),
                                 (toUInt64(toUnixTimestamp(toDateTime(toDate(concat(toString(m), '01'), 'UTC'), 'UTC'))),
                                  toUInt64(toUnixTimestamp(toDateTime(addMonths(toDate(concat(toString(m), '01'), 'UTC'), 1), 'UTC'))))))
   FROM (SELECT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) AS m FROM bigbrotr.prune_log FINAL
         WHERE what IN ('months', 'provenance', 'keep'))) AS months,
  -- a hole is a second that some session saturated: it stays covered when another session covered it whole
  (SELECT arraySort(arrayConcat(months, arrayMap(x -> (x, x + 1), arrayFilter(
             x -> NOT arrayExists(m -> x >= m.1 AND x < m.2, months)
                  AND NOT arrayExists(o -> x >= o.1 AND x < o.2 AND NOT has(o.3, x), own),
             groupUniqArrayArray(holes))))) FROM covered) AS cuts,
  pieces AS (
    SELECT arrayJoin(arrayFilter(p -> p.1 < p.2,
             arrayMap((f, t) -> (greatest(f, s.1), least(t, s.2)),
                      arrayConcat([s.1], arrayMap(c -> c.2, cut)),
                      arrayConcat(arrayMap(c -> c.1, cut), [s.2])))) AS p,
           p.1 AS t_from, p.2 AS t_to
    FROM (SELECT arrayJoin(spans) AS s, arrayFilter(c -> c.2 > s.1 AND c.1 < s.2, cuts) AS cut FROM covered)),
  -- the pieces in order; a piece that starts after every earlier end starts a new window
  ordered AS (SELECT t_from, t_to,
                     max(t_to) OVER (ORDER BY t_from, t_to ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS reach
              FROM pieces),
  grouped AS (SELECT t_from, t_to,
                     sum(if(t_from > reach OR reach = 0, 1, 0)) OVER (ORDER BY t_from, t_to ROWS UNBOUNDED PRECEDING) AS g
              FROM ordered)
SELECT w.t_from AS t_from, w.t_to AS t_to,
       -- those that covered at least one second of the window
       toUInt64(arrayCount(o -> least(o.2, w.t_to) > greatest(o.1, w.t_from)
                                AND least(o.2, w.t_to) - greatest(o.1, w.t_from)
                                    > arrayCount(x -> x >= greatest(o.1, w.t_from) AND x < least(o.2, w.t_to), o.3),
                           own)) AS sessions,
       toDate(last_day) AS as_of
FROM (SELECT min(t_from) AS t_from, max(t_to) AS t_to FROM grouped GROUP BY g) AS w
ORDER BY t_from
COMMENT 'The created_at windows that the closed {method} sessions with access {access} covered on the relay {relay} and its aliases: the union of their written windows, less their saturated seconds and the removed months. A window not listed is not covered, or a session of the day that is not closed yet covered it.';

CREATE OR REPLACE VIEW bb.relay_reach (
  relay           String           COMMENT 'The canonical relay (relay map).',
  network         Enum8('clearnet' = 1, 'tor' = 2, 'i2p' = 3, 'loki' = 4, 'import' = 5) COMMENT 'Its network: compare times only inside one, a Tor circuit adds seconds.',
  reachable_s     UInt64           COMMENT 'Seconds of the window in which the relay was reachable from this installation.',
  unreachable_s   UInt64           COMMENT 'Seconds in which it was not.',
  unknown_s       UInt64           COMMENT 'Seconds that nothing judged: no census round, or one that says nothing of the relay. In no share.',
  refused_s       UInt64           COMMENT 'Seconds in which the relay refused this installation. In no share.',
  reachable_share Nullable(Float64) COMMENT 'reachable_s / (reachable_s + unreachable_s); NULL under 5 checks, or with no judged second: not measured.',
  checks          UInt64           COMMENT 'Census open checks of the window that said ok or fail.',
  open_p50_ms     Nullable(UInt32) COMMENT 'Median time of the open checks that passed (nearest rank), milliseconds; NULL with none.',
  open_values     UInt64           COMMENT 'The times that this median is of.',
  read_p50_ms     Nullable(UInt32) COMMENT 'Median time of the read checks that passed (nearest rank), milliseconds; NULL with none.',
  read_values     UInt64           COMMENT 'The times that this median is of.',
  as_of           Nullable(Date)   COMMENT 'The last day of the window, UTC: the last day that the table holds.'
) AS
WITH (SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_reach') AS done,
     toDate(greatest(toInt32(done) - {days:UInt16} + 1, 0)) AS first,
     -- the relay map is asked once for each address: a call for each row is most of the cost of this read
     addresses AS (SELECT id, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) AS canonical
                   FROM (SELECT DISTINCT id FROM bigbrotr.relays))
SELECT r.url AS relay, r.network AS network, sum(t.reachable_s) AS reachable_s, sum(t.unreachable_s) AS unreachable_s,
       sum(t.unknown_s) AS unknown_s, sum(t.refused_s) AS refused_s,
       if(checks < 5 OR reachable_s + unreachable_s = 0, NULL, reachable_s / (reachable_s + unreachable_s)) AS reachable_share,
       sum(t.checks) AS checks,
       if(open_values = 0, NULL, quantileExactLowArray(0.5)(t.open_ms)) AS open_p50_ms, sum(length(t.open_ms)) AS open_values,
       if(read_values = 0, NULL, quantileExactLowArray(0.5)(t.read_ms)) AS read_p50_ms, sum(length(t.read_ms)) AS read_values,
       toDate(nullIf(done, 0)) AS as_of
-- a relay and its aliases can each have a row of one day, of the same seconds: the row of the canonical address stands
-- for the day, else the one of the alias with the most checks
FROM (SELECT * FROM bigbrotr.relay_reach FINAL
      WHERE day BETWEEN first AND toDate(done) AND (relay, day) NOT IN (
        SELECT relay, day
        FROM (SELECT w.relay AS relay, w.day AS day,
                     row_number() OVER (PARTITION BY a.canonical, w.day
                                        ORDER BY w.relay != a.canonical, w.checks DESC, w.relay) AS place
              FROM (SELECT relay, day, checks FROM bigbrotr.relay_reach FINAL
                    WHERE day BETWEEN first AND toDate(done)
                      AND relay IN (SELECT arrayJoin([id, canonical]) FROM addresses WHERE id != canonical)) AS w
              INNER JOIN addresses AS a ON a.id = w.relay)
        WHERE place > 1)) AS t
INNER JOIN (SELECT a.id AS id, c.url AS url, c.network AS network
            FROM addresses AS a
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url, argMax(network, discovered_at) AS network
                        FROM bigbrotr.relays GROUP BY id) AS c ON c.id = a.canonical) AS r ON r.id = t.relay
GROUP BY r.url, r.network
COMMENT 'How long each relay was reachable, and how fast it answered, in the last days that the census ended: two measures from this installation, never one score.';

-- Not views of bb: the lists of a kind at a cut (docs/spec/statistics.md#rank), in one place for every reader: the graph
-- of the follows ({kind} = 3) and the public mutes (10000). {cut} is an insert day: only the versions that had entered by
-- its end, and are not dated after it, compete.

-- The list of each author at the cut. known = 0: the version is stored at meta, or no version of the author competes
CREATE OR REPLACE VIEW lists_at AS
SELECT author, win.1 AS list, win.2 AS t_from, win.3 AS t_to, win.4 AS known
FROM (SELECT author, argMaxIf((list, t_from, t_to, tags_known), (t_from, bitNot(list)),
                              t_from < (toUInt64({cut:UInt16}) + 1) * 86400 AND ins <= {cut:UInt16}) AS win
      FROM bigbrotr.list_span FINAL
      WHERE kind = {kind:UInt16} AND target = toFixedString('', 32)
      GROUP BY author);

-- The keys that these lists name. Only an author with a version that came after the cut or is dated after it has another
-- list at the cut than now: these authors are few, so the join holds few keys and the read of the others is one pass
CREATE OR REPLACE VIEW named_at AS
SELECT f.target AS target, f.author AS author
FROM (SELECT target, author, t_from, t_to, list FROM bigbrotr.list_span FINAL
      WHERE kind = {kind:UInt16} AND target != toFixedString('', 32)) AS f
LEFT JOIN (
  SELECT author, list, t_from, t_to, known, 1 AS hit
  FROM bigbrotr.lists_at(kind = {kind:UInt16}, cut = {cut:UInt16})
  WHERE author IN (SELECT author FROM bigbrotr.list_span
                   WHERE kind = {kind:UInt16} AND target = toFixedString('', 32)
                     AND (t_from >= (toUInt64({cut:UInt16}) + 1) * 86400 OR ins > {cut:UInt16}))
) AS w ON w.author = f.author
-- the span that the list is in; a version that lost at its created_at has rows of its own
WHERE if(w.hit = 0, f.t_to = 18446744073709551615,
         w.known = 1 AND if(w.t_to > w.t_from, f.t_from <= w.t_from AND w.t_from < f.t_to, f.list = w.list));

-- Not a view of bb: the one classification of the removal causes (docs/spec/statistics.md#removal-causes). Per event of
-- a range of the key of `events`: whether it is a version that is not the current one, whether its author asked to delete
-- it, the canonical relays that its author vanished from at or after it (0: every relay), and when it expires (0: never).
-- unplaced: `current` has neither this version nor a newer one, so it is superseded when it arrived more than a day before
-- its created_at, which its sightings say. d: the d tag of an addressable event.
-- {gone} = 1: only the events with a `gone` row of the insert days {d1} to {d2}. {source}: the bodies, `events` or the copy
-- of a month that is read in the order of its slices, month_bodies, as a pattern of `merge`. The flags
-- `hit` say that a joined row is there, so the result is the same with join_use_nulls on and off. event_presence says
-- the same rule for one event.
CREATE OR REPLACE VIEW event_causes AS
WITH
  moved AS (
    SELECT created_at, id FROM bigbrotr.transitions
    WHERE state = 'gone' AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}),
  ev AS (
    SELECT e.created_at AS created_at, e.id AS id, any(e.kind) AS kind, any(e.pubkey) AS pubkey, any(e.content_len) AS content_len,
           min(e.ins) AS ins, (e.created_at, bitNot(e.id)) AS version,
           argMax(if(e.kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', e.tags)[2], ''), e.ver) AS d,
           argMax(toUInt64OrZero(arrayFirst(t -> t[1] = 'expiration', e.tags)[2]), e.ver) AS expires,
           kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999 AS repl,
           concat(toString(kind), ':', lower(hex(pubkey)), ':', d) AS coord
    FROM merge(currentDatabase(), {source:String}) AS e
    WHERE e.created_at BETWEEN {a:UInt64} AND {b:UInt64} AND e.id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND ({gone:UInt8} = 0 OR (e.created_at, e.id) IN (SELECT created_at, id FROM moved))
    GROUP BY e.created_at, e.id),
  newest AS (   -- the winner of each coordinate
    SELECT kind, pubkey, d, max(w) AS w, 1 AS hit FROM bigbrotr.current
    WHERE (kind, pubkey) IN (SELECT kind, pubkey FROM ev) GROUP BY kind, pubkey, d),
  by_id AS (    -- substring: toString drops the zero bytes at the end
    SELECT target, author, 1 AS hit FROM bigbrotr.deletion
    WHERE tk = 'e' AND target IN (SELECT substring(id, 1, 32) FROM ev) GROUP BY target, author),
  by_coord AS (
    SELECT target, author, max(del_ca) AS until_ca, 1 AS hit FROM bigbrotr.deletion
    WHERE tk = 'a' AND target IN (SELECT coord FROM ev WHERE repl) GROUP BY target, author),
  scopes AS (
    SELECT author, scope, del_ca FROM bigbrotr.deletion
    WHERE tk = 'v' AND scope != 'none' AND target IN (SELECT substring(pubkey, 1, 32) FROM ev)),
  vanish AS (   -- a scope that names any address of a relay names the relay
    SELECT author, groupArray((relay, until_ca)) AS rows
    FROM (SELECT author, relay, max(del_ca) AS until_ca
          FROM (SELECT author, toUInt32(0) AS relay, del_ca FROM scopes WHERE scope = ''
                UNION ALL
                SELECT s.author, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.id), r.id), s.del_ca
                -- a scope can be as long as an event, so nothing holds it: not a relay that it names, and not a group
                FROM (SELECT author, del_ca, arrayJoin(splitByChar(' ', scope)) AS url FROM scopes WHERE scope != '') AS s
                INNER JOIN (SELECT DISTINCT id, url FROM bigbrotr.relays) AS r ON r.url = s.url)
          GROUP BY author, relay)
    GROUP BY author)
SELECT ev.created_at AS created_at, ev.id AS id, ev.kind AS kind, ev.pubkey AS pubkey, ev.content_len AS content_len,
       ev.expires AS expires, ev.d AS d,
       ev.repl AND NOT ifNull(newest.hit = 1 AND newest.w >= ev.version, 0) AS unplaced,
       -- `current` also lacks a version that no day pass has read yet, so one that never wins is found by its arrival,
       -- which is the end of its insert day at the latest
       ev.repl AND ifNull(newest.hit = 1 AND newest.w > ev.version, 0)
         OR unplaced AND ev.created_at > (toUInt64(ev.ins) + 2) * 86400 AS superseded,
       -- a request to vanish: a relay need not keep it (NIP-62); a kind 5 has no effect on a kind 5
       ev.kind = 62 OR ev.kind != 5 AND by_id.hit = 1
         OR ev.repl AND by_coord.hit = 1 AND by_coord.until_ca >= ev.created_at AS deleted,
       arrayMap(v -> v.1, arrayFilter(v -> v.2 >= ev.created_at, vanish.rows)) AS vanished
FROM ev
LEFT JOIN newest ON newest.kind = ev.kind AND newest.pubkey = ev.pubkey AND newest.d = ev.d
LEFT JOIN by_id ON by_id.target = substring(ev.id, 1, 32) AND by_id.author = ev.pubkey
LEFT JOIN by_coord ON by_coord.target = ev.coord AND by_coord.author = ev.pubkey
LEFT JOIN vanish ON vanish.author = ev.pubkey;

-- Not a view of bb: what the jobs of the removals share. The `gone` rows of a range of the key of `transitions` and of the
-- insert days {d1} to {d2}, each on the canonical relay with its removal cause, the first that holds in event_causes:
-- `retention` is no cause of such a row. An event of a restricted kind has none.
CREATE OR REPLACE VIEW gone_causes AS
WITH ahead AS (    -- the versions dated more than a day after their arrival, which never win (docs/spec/data.md#current-state)
  SELECT created_at, id FROM bigbrotr.sightings
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND (created_at, id) IN (
      SELECT created_at, id FROM bigbrotr.transitions
      WHERE state = 'gone' AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        AND ins BETWEEN {d1:UInt16} AND {d2:UInt16})
    AND (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999)
    AND created_at > toUInt64(toUnixTimestamp(first_seen)) + 86400
    AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import'))
SELECT g.created_at AS created_at, g.id AS id, g.relay AS relay, g.at AS at, g.ins AS ins, g.session AS session, ev.kind AS kind,
       multiIf(ev.superseded OR ev.unplaced AND (g.created_at, g.id) IN (SELECT created_at, id FROM ahead), 'superseded',
               ev.deleted OR hasAny(ev.vanished, [0, g.relay]), 'deleted',
               ev.expires > 0 AND ev.expires <= toUnixTimestamp(g.ended), 'expired',
               'unexplained') AS cause
FROM (SELECT t.created_at AS created_at, t.id AS id, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(t.relay), t.relay) AS relay,
             t.at AS at, t.ended AS ended, t.ins AS ins, t.session AS session
      FROM bigbrotr.transitions AS t FINAL
      WHERE t.state = 'gone' AND t.created_at BETWEEN {a:UInt64} AND {b:UInt64}
        AND t.id BETWEEN unhex({i:String}) AND unhex({j:String})
        AND t.ins BETWEEN {d1:UInt16} AND {d2:UInt16}) AS g
INNER JOIN bigbrotr.event_causes(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String},
                                 d1 = {d1:UInt16}, d2 = {d2:UInt16}, gone = 1, source = '^events$') AS ev
        ON ev.created_at = g.created_at AND ev.id = g.id
WHERE ev.kind NOT IN (SELECT kind FROM bigbrotr.kinds WHERE has(marks, 'restricted'));

-- Not a view of bb: what the month tables of v0.8 share. The ok history sessions of the insert days up to {d} with a
-- written window [t_from, t_to) that holds a part of [a, b], on the canonical relay, but those of the present state of
-- people, which are in no coverage (docs/spec/statistics.md#coverage). `skipped`: the runs of kinds that
-- the session did not ask, so it says nothing of them. `audit`: it compared the ids of the relay with a local set.
-- `auth`: it was authenticated; an anonymous one says nothing of what only such sessions got (docs/spec/data.md#silence).
-- `asked_at`: its relay was asked at that time or later, and by `ended` (docs/spec/data.md#two-times).
CREATE OR REPLACE VIEW ok_windows AS
WITH JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept
SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS relay,
       method = 'neg' AND compared > 0 AS audit, access = 'auth' AS auth, t_from, t_to,
       if(JSONHas(filter, 'lists_ms'), fromUnixTimestamp64Milli(JSONExtractInt(filter, 'lists_ms'), 'UTC'), started)
         AS asked_at, ended,
       -- with a list of kept kinds, the skipped ones are the kinds between its runs
       if(JSONHas(filter, 'kept'),
          arrayFilter(r -> r.1 <= r.2, arrayZip(arrayPushFront(arrayMap(r -> r.2 + 1, kept), 0),
                                                arrayPushBack(arrayMap(r -> r.1 - 1, kept), 65535))),
          JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped
FROM bigbrotr.sessions FINAL
WHERE method IN ('req', 'neg') AND status = 'ok' AND t_from < t_to AND t_from <= {b:UInt64} AND t_to > {a:UInt64}
  AND ins <= {d:UInt16} AND NOT JSONExtractBool(filter, 'present');

-- Not views of bb: the horizons of the insert days up to {d} that meet [a, b], cut to it, as the month tables read them. A
-- row of `retention` names the kinds of which it says nothing, and a relay that drops many kinds has as many such lists: a
-- pair that carried them would cost lists times horizons. So the lists of a relay cut the kinds into ranges that each list
-- holds whole or not at all, and a horizon has a row for each range that it speaks of. `k_from`: the first kind of a range.
-- {every} = 0: without each horizon that a later one of its relay, access, list and start covers, as only the newest one
-- above an event tells whether it is still gone.
CREATE OR REPLACE VIEW horizon_ranges AS
SELECT r, k_from, at, ended, auth, t_from, t_min
FROM (
  SELECT r, at, ended, auth, t_from, t_min, skipped,
         arrayJoin(groupUniqArrayArray(arrayConcat([toUInt16(0)], skipped.1, arrayMap(x -> toUInt16(x + 1), arrayFilter(x -> x < 65535, skipped.2))))
                     OVER (PARTITION BY r)) AS k_from
  FROM (
    SELECT r, at, ended, auth, t_from, t_min, skipped,
           max(t_min) OVER (PARTITION BY r, auth, skipped, t_from ORDER BY at DESC, t_min DESC
                            ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS later
    FROM (
      SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS r, at, ended, access = 'auth' AS auth, skipped,
             greatest(h.t_from, {a:UInt64}) AS t_from, if(h.t_min > {b:UInt64}, 18446744073709551615, h.t_min) AS t_min
      FROM bigbrotr.retention AS h
      WHERE h.t_from < h.t_min AND h.t_from <= {b:UInt64} AND h.t_min > {a:UInt64} AND ins <= {d:UInt16}))
  WHERE {every:UInt8} = 1 OR t_min > later)
WHERE NOT arrayExists(x -> x.1 <= k_from AND k_from <= x.2, skipped);

-- The ranges of kinds of each relay with a horizon: that of a kind is the last one that does not start after it.
CREATE OR REPLACE VIEW horizon_kinds AS
SELECT DISTINCT r, arrayJoin(arrayConcat([toUInt16(0)], skipped.1, arrayMap(x -> toUInt16(x + 1), arrayFilter(x -> x < 65535, skipped.2)))) AS k_from
FROM (SELECT DISTINCT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS r, skipped FROM bigbrotr.retention
      WHERE t_from < t_min AND t_from <= {b:UInt64} AND t_min > {a:UInt64} AND ins <= {d:UInt16});

-- The newest horizon above each second, per relay and range of kinds, as steps: one holds from `t_from` up to the next one.
-- `last_auth`: of the authenticated audits alone, as an anonymous one says nothing of what only such sessions got. The
-- time zero: none.
CREATE OR REPLACE VIEW horizon_steps AS
SELECT r, k_from, t AS t_from, maxIf(at, lo <= t AND t < hi) AS last, maxIf(at, lo <= t AND t < hi AND auth) AS last_auth
FROM (SELECT r, k_from, at, auth, t_from AS lo, t_min AS hi,
             arrayJoin(groupUniqArrayArray([t_from, t_min]) OVER (PARTITION BY r, k_from)) AS t
      FROM bigbrotr.horizon_ranges(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}, every = 0))
GROUP BY r, k_from, t;

-- Not a view of bb: the presence rule (docs/spec/data.md#presence) for one event, for one canonical relay or, with
-- relay = '', for every relay that collect read up to {at} (a session started, or a connection row of collect in checks)
-- and every other one with a sighting of the event up to then, as an import brings it. A neg session proves no absence of its unserved ids: the relay said that it holds them.
-- The engine plans a scalar again wherever a nested part uses it, and an argument of a view is a literal, so the event is
-- found once (event_facts) and its facts come as one argument: whether the record knows it, whether its body was removed,
-- created_at, the kind, the author (hex; the first 4 bytes of a removed one), the d tag as its hash and its first 128
-- bytes (hex: the tag can be as long as an event, and a statement cannot; one signer can have millions of tags of one
-- kind, and the first bytes find the row by the key), the expiration and the insert day.
CREATE OR REPLACE VIEW event_presence AS
WITH
  {at:DateTime64(3)} AS t,
  unhex({id:String}) AS eid,
  {event:Tuple(UInt8, UInt8, UInt64, UInt16, String, String, UInt64, UInt16)} AS event,
  event.1 AS known, event.2 AS gone, event.3 AS ca, event.4 AS k, event.5 AS author, event.7 AS expires,
  toYYYYMM(toDateTime(least(ca, 4294967295), 'UTC')) AS month,
  -- the actions that removed the event or its sightings: how many, the last start day of one that still runs (0: none
  -- runs), and the newest, where one that found nothing, so names no table, comes after every other. An id row names the
  -- event, so it holds also when no table knows the id any more. A kind row with no month and an author row end at their
  -- start: a body that is here and newer came after them.
  (SELECT (count(), toUInt16(toDate(maxIf(at, state = 'running'), 'UTC')),
           argMax((id, toString(what), toUnixTimestamp64Milli(at)), (notEmpty(tables), id)))
   FROM bigbrotr.prune_log FINAL
   WHERE if(what = 'id', position(arg, concat('"', lower(hex(eid)), '"')) > 0,
            known = 1 AND multiIf(
              what IN ('months', 'provenance', 'keep'),
                has(JSONExtract(arg, 'Array(UInt32)'), multiIf(ca < 1577836800, 0, ca >= 2208988800, 1, month)),
              what = 'kind',
                has(JSONExtract(arg, 'kinds', 'Array(UInt16)'), k)
                  AND if(JSONHas(arg, 'before'), month < JSONExtractUInt(arg, 'before'),
                         gone = 1 OR ca <= toUnixTimestamp(at)),
              what = 'author', startsWith(arg, concat('"', author)) AND (gone = 1 OR ca <= toUnixTimestamp(at)),
              0))) AS removal,
  removal.1 AS removed,
  -- every address of the relay {relay}
  (SELECT groupArray(id) FROM bigbrotr.relays
   WHERE {relay:String} != '' AND dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) IN (
     SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays WHERE url = {relay:String})) AS addr,
  -- sightings up to the instant. An action that is done has deleted all that it removes, so a sighting that is still
  -- here was written after it; beside one that runs only those written after its day count.
  sight AS (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c,
                   countIf(method NOT IN ('neg', 'neg_auth')) AS served,
                   countIf(method IN ('neg', 'neg_auth')) AS announced,
                   countIf(NOT endsWith(toString(method), '_auth')) AS open,
                   -- a row behind AUTH only when no reader without a key got the event
                   argMin(tuple(replaceOne(toString(method), '_auth', ''),
                                if(endsWith(toString(method), '_auth'), 'auth', 'anon') AS by, nullIf(src, 0),
                                toUnixTimestamp64Milli(first_seen)),
                          tuple(method IN ('neg', 'neg_auth'), by = 'auth', first_seen)) AS first,
                   max(first_seen) AS last
            FROM (SELECT relay, method, src, min(first_seen) AS first_seen, min(ins) AS ins
                  FROM bigbrotr.sightings WHERE created_at = ca AND id = eid AND known = 1
                  GROUP BY relay, method, src)
            WHERE first_seen <= t AND ins > removal.2
            GROUP BY c),
  -- no session proves the absence of a restricted kind (docs/spec/collect.md#restricted). With no row in kinds, which
  -- no migrate leaves, every kind counts as one: never an absence that is not proven.
  (SELECT count() = 0 OR countIf(kind = k AND has(marks, 'restricted')) > 0 FROM bigbrotr.kinds) AS restricted,
  -- the newest gone row and back, and the horizons above created_at of each relay, of the sessions that ended up to the
  -- instant. A back ends each removal of a session that began before its own one ended (docs/spec/data.md#two-times)
  removals AS (SELECT c, arraySort(m -> (if(m.2 = 'gone', m.1, m.5), m.2, m.3),
                                   groupArrayIf(tuple(at, what, session, access, ended), what != 'below')) AS moves,
                      maxIf(ended, what = 'back') AS back_at,
                      argMaxIf(tuple(at, session, ended), tuple(at, session), what = 'gone') AS gone_row,
                      arraySort(x -> (x.1, x.2), groupArrayIf(tuple(at, session, access, t_from, t_min, of, ended), what = 'below')) AS horizons
               FROM (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c,
                            toString(state) AS what, at, ended, session,
                            -- of a transition the method of its session: a walk got the event, a set of ids announced it
                            if((relay, session) IN (
                                 SELECT relay, id FROM bigbrotr.sessions
                                 WHERE method = 'req' AND (relay, id) IN (
                                   SELECT relay, session FROM bigbrotr.transitions
                                   WHERE created_at = ca AND id = eid AND known = 1 AND state = 'back')), 'req', 'neg') AS access,
                            toUInt64(0) AS t_from, toUInt64(0) AS t_min,
                            CAST(NULL, 'Nullable(UInt16)') AS of
                     FROM bigbrotr.transitions FINAL
                     WHERE created_at = ca AND id = eid AND known = 1 AND NOT restricted AND ended <= t
                     UNION ALL
                     SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay), 'below', at, ended, session,
                            toString(access), t_from, t_min, kind
                     FROM bigbrotr.retention
                     WHERE known = 1 AND NOT restricted AND t_from <= ca AND ca < t_min AND ended <= t
                       -- of a kind of its own, or not asked: the horizon says nothing of the event
                       AND NOT arrayExists(r -> r.1 <= k AND k <= r.2, skipped))
               GROUP BY c),
  -- The cause of a gone row: the rule of event_causes for this one event, by the keys of its facts, because that view
  -- would cost as much as the rest of this one. An event whose body was removed has no cause.
  gone = 0 AND (k IN (0, 3) OR k BETWEEN 10000 AND 19999 OR k BETWEEN 30000 AND 39999) AS repl,
  tuple(ca, bitNot(toFixedString(substring(eid, 1, 32), 32))) AS version,
  -- the d tag, whole when it is shorter than 128 bytes: a read by it uses the key, one by the hash does not
  unhex(substring(event.6, 33)) AS d_start,
  concat(toString(k), ':', event.5, ':') AS of_author,
  (SELECT max(w) FROM bigbrotr.current
   WHERE repl AND kind = k AND pubkey = unhex(event.5)
     AND startsWith(d, d_start) AND (d = d_start OR length(d_start) = 128)
     AND hex(sipHash128(d)) = substring(event.6, 1, 32)) AS winner,
  -- how many requests to delete it, and to vanish at or after it: from every relay, and from those of a scope
  (SELECT (countIf(tk = 'e' OR tk = 'a' AND del_ca >= ca), countIf(tk = 'v' AND scope = '' AND del_ca >= ca),
           countIf(tk = 'v' AND scope NOT IN ('', 'none') AND del_ca >= ca))
   FROM bigbrotr.deletion
   WHERE gone = 0 AND author = unhex(event.5)
     AND (tk = 'e' AND k != 5 AND target = eid
          OR tk = 'a' AND repl AND startsWith(target, concat(of_author, d_start))
             AND (target = concat(of_author, d_start) OR length(d_start) = 128)
             AND hex(sipHash128(substring(target, length(of_author) + 1))) = substring(event.6, 1, 32)
          OR tk = 'v' AND target = unhex(event.5))) AS requests,
  repl AND (winner > version
            OR winner != version
               AND (ca > (toUInt64(event.8) + 2) * 86400
                    OR (SELECT count() FROM bigbrotr.sightings
                        WHERE repl AND created_at = ca AND id = eid AND ca > toUInt64(toUnixTimestamp(first_seen)) + 86400
                          AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')) > 0)) AS replaced,
  -- a relay serves the newest version alone, so its silence says nothing of a version that the record knows to be
  -- replaced (docs/spec/data.md#silence): also by one that came after the last day of `current`
  replaced OR (SELECT count() FROM bigbrotr.events
               WHERE repl AND kind = k AND pubkey = unhex(event.5) AND created_at >= ca
                 AND ins > (SELECT max(if(state = 'ok', done_ins, 0)) FROM bigbrotr.derived_state FINAL WHERE tbl = 'current')
                 AND tuple(created_at, bitNot(id)) > version AND created_at <= (toUInt64(ins) + 2) * 86400
                 AND (k < 30000 OR hex(sipHash128(arrayFirst(t -> t[1] = 'd', tags)[2])) = substring(event.6, 1, 32))) > 0
    AS stale,
  k = 62 AND gone = 0 OR requests.1 > 0 AS deleted,
  -- the canonical relays that the author vanished from (0: every relay)
  if(requests.2 > 0, [toUInt32(0)],
     (SELECT groupUniqArray(dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id)) FROM bigbrotr.relays
      WHERE requests.3 > 0 AND url IN (
        SELECT url FROM (SELECT arrayJoin(splitByChar(' ', scope)) AS url FROM bigbrotr.deletion
                         WHERE tk = 'v' AND target = unhex(event.5) AND author = unhex(event.5) AND del_ca >= ca)
        WHERE url IN (SELECT url FROM bigbrotr.relays)))) AS vanished,
  -- the closed history sessions up to the instant that covered created_at or asked for it, each with what it says of it
  -- `asked_at`: the relay was asked at that time or later, so what it did not have by then it can have got since
  sess AS (SELECT c, id, method, access, t_from, t_to, status, ended,
                  if(JSONHas(filter, 'lists_ms'), fromUnixTimestamp64Milli(JSONExtractInt(filter, 'lists_ms'), 'UTC'), started) AS asked_at,
                  -- the kind is skipped: inside a run [first, last] of skipped, or inside no run of kept
                  if(JSONHas(filter, 'kept'),
                     NOT arrayExists(r -> r.1 <= k AND k <= r.2,
                                     JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))')),
                     arrayExists(r -> r.1 <= k AND k <= r.2,
                                 JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))'))) AS skipped,
                  has(JSONExtract(filter, 'saturated', 'Array(Tuple(second UInt64, kinds Array(UInt16)))').second, ca)
                    AS saturated,
                  -- the range below `since` asks for its kinds alone (docs/spec/collect.md#present-state)
                  asked_from <= ca AND ca <= asked_to AND NOT (skipped AND JSONExtractBool(filter, 'present')) AS asked,
                  -- the relay announced the id and did not serve it: in unserved, or one of the ids past its 100.
                  -- has(unserved, eid) would drop the zero bytes at the end of an id
                  method = 'neg' AND (arrayExists(u -> u = eid, unserved) OR missing > length(unserved)) AS unserved_e,
                  t_from <= ca AND ca < t_to AND NOT skipped AND NOT saturated AND NOT unserved_e AS proves
           -- the last row of each: a closed session has one end, so no FINAL has to look at the others first
           FROM (SELECT relay, method, id, access, filter, t_from, t_to, asked_from, asked_to, started, ended, missing, unserved,
                        status, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c
                 FROM bigbrotr.sessions
                 WHERE known = 1 AND ({relay:String} = '' OR relay IN addr) AND method IN ('req', 'neg') AND status != 'open'
                   AND (t_from <= ca AND ca < t_to OR asked_from <= ca AND ca <= asked_to)
                 ORDER BY ended DESC LIMIT 1 BY relay, method, id)
           WHERE ended <= t),
  facts AS (SELECT c,
                   countIf(proves) AS proving,
                   maxIf(asked_at, proves) AS absent_at,
                   argMaxIf(tuple(id, toString(method), toString(access), t_from, t_to, toString(status),
                                  toUnixTimestamp64Milli(ended)), tuple(asked_at, ended), proves) AS proving_session,
                   groupArrayIf(id, method = 'neg' AND NOT proves) AS silent,
                   countIf(asked AND (status = 'inconsistent' OR skipped OR saturated OR unserved_e)) AS unprovable,
                   argMaxIf(tuple(id, toString(method), toString(access), t_from, t_to, toString(status),
                                  toUnixTimestamp64Milli(ended)), ended,
                            asked AND (status = 'inconsistent' OR skipped OR saturated OR unserved_e))
                     AS unprovable_session,
                   countIf(asked AND status IN ('refused_auth', 'refused_size', 'refused_age')) AS refusals,
                   argMaxIf(tuple(id, toString(method), toString(access), t_from, t_to, toString(status),
                                  toUnixTimestamp64Milli(ended)), ended,
                            asked AND status IN ('refused_auth', 'refused_size', 'refused_age')) AS refused_session
            FROM sess GROUP BY c),
  'Tuple(sighting Tuple(method String, access String, import_id Nullable(UInt16), first_seen_ms Int64))'
    AS sighting_json,
  'Tuple(session Tuple(id UInt64, method String, access String, t_from UInt64, t_to UInt64, status String, ended_ms Int64))'
    AS session_json,
  'Tuple(change String, at_ms Int64, ended_ms Int64, session UInt64, cause String)' AS gone_json,
  'Tuple(at_ms Int64, ended_ms Int64, session UInt64, access String, t_from UInt64, t_min UInt64, kind Nullable(UInt16), cause String)' AS retention_json,
  -- the relay has given or announced the event up to the instant, by a row that no prune removes
  g.served + g.announced > 0 AS seen,
  -- the cause of a gone row whose session ended at this instant
  w -> multiIf(replaced, 'superseded', deleted OR hasAny(vanished, [0, u.id]), 'deleted',
               expires > 0 AND expires <= toUnixTimestamp(w), 'expired', 'unexplained') AS cause_of,
  -- the newest horizon whose own audit proves something of the event: it asked the kind, and did not name the event with
  -- no body; and an anonymous one says nothing of an event that only authenticated sessions got
  arrayLast(h -> NOT has(f.silent, h.2) AND (h.3 = 'auth' OR g.open > 0 OR NOT seen), n.horizons) AS horizon,
  -- the removal in force: no back comes after it and no sighting is at or after it (docs/spec/data.md#presence). A
  -- horizon comes before a gone row: it is the first cause. With no sighting left a gone row proves nothing.
  multiIf(horizon.1 > g.last AND n.back_at <= horizon.1 AND (seen OR removed = 0) AND NOT stale, 'below',
          n.gone_row.1 > g.last AND n.back_at <= n.gone_row.1 AND seen, 'gone', '') AS removed_by
SELECT lower({id:String}) AS id, u.url AS relay,
       multiIf(removed_by != '', 'absent', g.served > 0, 'served', g.announced > 0, 'announced',
               removed > 0 OR restricted, 'unknown', f.proving > 0 AND NOT stale, 'absent', 'unknown') AS presence,
       multiIf(presence != 'unknown', NULL, removed > 0, 'removed', restricted, 'restricted_kind',
               f.unprovable > 0 OR f.proving > 0, 'not_provable', f.refusals > 0, 'refused', 'not_asked') AS reason,
       multiIf(removed_by = 'below', horizon.1, removed_by = 'gone', n.gone_row.1, presence = 'absent', f.absent_at, NULL)
         AS absent_as_of,
       multiIf(removed_by = 'below', 'retention', removed_by = 'gone', cause_of(n.gone_row.3), NULL) AS cause,
       multiIf(presence IN ('served', 'announced'),
                 toJSONString(CAST(tuple(g.first), sighting_json)),
               removed_by != '',
                 concat(if(removed_by = 'gone',
                           concat('{"transition":',
                                  toJSONString(CAST(tuple('gone', toUnixTimestamp64Milli(n.gone_row.1),
                                                          toUnixTimestamp64Milli(n.gone_row.3), n.gone_row.2,
                                                          assumeNotNull(cause)), gone_json))),
                           concat('{"retention":',
                                  toJSONString(CAST(tuple(toUnixTimestamp64Milli(horizon.1), toUnixTimestamp64Milli(horizon.7), horizon.2, horizon.3,
                                                          horizon.4, horizon.5, horizon.6, 'retention'), retention_json)))),
                        ',"served_before":',
                        if(seen, toJSONString(CAST(tuple(g.first.1, g.first.4),
                                                   'Tuple(method String, first_seen_ms Int64)')), 'null'), '}'),
               presence = 'absent', toJSONString(CAST(tuple(f.proving_session), session_json)),
               reason = 'removed',
                 toJSONString(CAST(tuple(removal.3), 'Tuple(prune Tuple(id UInt64, what String, at_ms Int64))')),
               reason = 'not_provable',
                 toJSONString(CAST(tuple(if(f.unprovable > 0, f.unprovable_session, f.proving_session)), session_json)),
               reason = 'refused', toJSONString(CAST(tuple(f.refused_session), session_json)),
               '{}') AS proof,
       -- every gone and back up to the instant, each gone with its cause; the last one is the one that holds
       arrayMap(m -> tuple(m.2, toUnixTimestamp64Milli(m.1), toUnixTimestamp64Milli(m.5), m.3,
                           if(m.2 = 'gone', cause_of(m.5), m.4)), n.moves) AS moves
FROM (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays WHERE id IN (
        SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) FROM (
          SELECT relay FROM bigbrotr.collect_span WHERE {relay:String} = '' AND first_at <= t
          UNION ALL
          -- a relay that only an import knows gave the event too; the pseudo relay of an import is no relay
          SELECT c AS relay FROM sight
          WHERE {relay:String} = '' AND c NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
          UNION ALL
          SELECT arrayJoin(addr) AS relay))
      GROUP BY id) AS u
LEFT JOIN sight AS g ON g.c = u.id
LEFT JOIN facts AS f ON f.c = u.id
LEFT JOIN removals AS n ON n.c = u.id
WHERE known = 1 OR removed > 0
SETTINGS join_use_nulls = 0;

-- Not a view of bb: the facts of each stored event, as event_presence takes them. The rows of one id count as one: the
-- body of the last version, the first insert day.
CREATE OR REPLACE VIEW stored_facts AS
WITH argMax(if(kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', tags)[2], ''), ver) AS d_tag
SELECT kind, pubkey, created_at, id,
       tuple(toUInt8(1), toUInt8(0), created_at, kind, lower(hex(pubkey)),
             concat(hex(sipHash128(d_tag)), hex(substring(d_tag, 1, 128))),
             argMax(toUInt64OrZero(arrayFirst(t -> t[1] = 'expiration', tags)[2]), ver), min(ins)) AS facts
FROM bigbrotr.events GROUP BY kind, pubkey, created_at, id;

-- Not a view of bb: the facts of the event {id}, one row: with gone = 1 those of its locator row, when the body was
-- removed. A locator row of a stored event with another id is not that row.
CREATE OR REPLACE VIEW event_facts AS
WITH
  unhex({id:String}) AS eid,
  -- the locator rows of the first 8 bytes of the id, and the stored events on them, each by its events key range, as in
  -- event_found. A text that is no whole id names no event.
  (SELECT groupArray((kind, created_at, pk4)) FROM (
     SELECT DISTINCT kind, created_at, pk4 FROM bigbrotr.id_index
     WHERE length(eid) = 32 AND id8 = substring(eid, 1, 8) ORDER BY created_at LIMIT 8)) AS l,
  (SELECT groupArray(((kind, created_at, toFixedString(substring(pubkey, 1, 4), 4)), id, facts)) FROM bigbrotr.stored_facts
   WHERE (startsWith(pubkey, l[1].3) OR startsWith(pubkey, l[2].3) OR startsWith(pubkey, l[3].3) OR startsWith(pubkey, l[4].3)
          OR startsWith(pubkey, l[5].3) OR startsWith(pubkey, l[6].3) OR startsWith(pubkey, l[7].3) OR startsWith(pubkey, l[8].3))
     AND has(l, (kind, created_at, substring(pubkey, 1, 4))) AND substring(id, 1, 8) = substring(eid, 1, 8)) AS stored,
  arrayFilter(x -> x.2 = eid, stored) AS body,
  arrayFilter(x -> NOT has(stored.1, x), l) AS lost
SELECT if(notEmpty(body), body[1].3,
          (notEmpty(lost), 1, lost[1].2, lost[1].1, lower(hex(lost[1].3)), '', 0, 0)) AS facts;

CREATE OR REPLACE VIEW bb.presence (
  id           String                  COMMENT 'Event id, lower-case hex.',
  relay        String                  COMMENT 'The canonical relay (relay map).',
  presence     String                  COMMENT 'served, announced (only NIP-77 announcements), absent, or unknown at the instant at.',
  reason       Nullable(String)        COMMENT 'For unknown: not_asked, refused, not_provable, restricted_kind or removed; else NULL.',
  absent_as_of Nullable(DateTime64(3)) COMMENT 'For absent: the start of the session that proves it, or that found the removal; else NULL.',
  cause        Nullable(String)        COMMENT 'For absent by a removal: retention, superseded, deleted, expired or unexplained, by the record of now; else NULL.',
  proof        String                  COMMENT 'The evidence as JSON: the first sighting, the proving or refused session, the gone or retention row with the sighting before it, or the prune_log row; {} when there is none.'
) AS
SELECT * EXCEPT (moves) FROM bigbrotr.event_presence(relay = {relay:String}, id = {id:String}, at = {at:DateTime64(3)},
                                      event = (SELECT facts FROM bigbrotr.event_facts(id = {id:String})))
COMMENT 'Did the relay {relay} have the event {id} at the instant {at}: served, announced, absent (with the start of the proving session) or unknown (with its reason), and the proof. relay = '''' gives every relay of bb.presence_of.';

CREATE OR REPLACE VIEW bb.presence_of (
  id           String                  COMMENT 'Event id, lower-case hex.',
  relay        String                  COMMENT 'The canonical relay (relay map).',
  presence     String                  COMMENT 'served, announced, absent or unknown at the instant at.',
  reason       Nullable(String)        COMMENT 'For unknown: not_asked, refused, not_provable, restricted_kind or removed; else NULL.',
  absent_as_of Nullable(DateTime64(3)) COMMENT 'For absent: the start of the session that proves it, or that found the removal; else NULL.',
  cause        Nullable(String)        COMMENT 'For absent by a removal: its cause, as in bb.presence; else NULL.',
  proof        String                  COMMENT 'The evidence as JSON, as in bb.presence.'
) AS
SELECT * EXCEPT (moves) FROM bigbrotr.event_presence(relay = '', id = {id:String}, at = {at:DateTime64(3)},
                                      event = (SELECT facts FROM bigbrotr.event_facts(id = {id:String})))
COMMENT 'The presence of the event {id} at the instant {at} on every relay that collect read up to then or that has a sighting of it, also an imported one, one row per canonical relay: the summary of an event counts these rows.';

-- The list of the views: one row per view of bb, this one included. `bigbrotr schema docs` renders it into SCHEMA.md
-- with the comments of the views (docs/spec/api.md#sql-views). An example runs as it is, on an empty record too.
CREATE OR REPLACE VIEW bb.help (
  view       String           COMMENT 'The view.',
  family     Enum8('lookup' = 1, 'statistics' = 2, 'scan' = 3) COMMENT 'lookup: takes parameters and reads a key; statistics: what a job computed up to as_of; scan: groups over the record.',
  parameters Nullable(String) COMMENT 'The parameters of a lookup view with their types; NULL for a view that takes none.',
  answers    String           COMMENT 'The question that the view answers.',
  cost       String           COMMENT 'What a read costs; slow: with the columns to filter by.',
  example    String           COMMENT 'A query that runs.'
) AS
SELECT view, family, parameters, answers, cost, example FROM values(
  'view String, family Enum8(''lookup'' = 1, ''statistics'' = 2, ''scan'' = 3), parameters Nullable(String), answers String, cost String, example String',
  ('bb.event_by_id', 'lookup', 'id String',
   'Which event has this id?',
   'ms: one key range of the events',
   'SELECT pubkey, kind, created_at, level, content FROM bb.event_by_id(id = ''9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b'')'),
  ('bb.sightings_of', 'lookup', 'id String',
   'Which relays had this event, how did each copy come, and when was it first seen?',
   'ms: the sightings of one event',
   'SELECT relay, method, import_id, first_seen FROM bb.sightings_of(id = ''9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b'') ORDER BY first_seen'),
  ('bb.presence', 'lookup', 'relay String, id String, at DateTime64(3)',
   'Did this relay have this event at this instant, and what proves it?',
   'ms: the sightings of one event and the sessions of one relay',
   'SELECT presence, reason, absent_as_of FROM bb.presence(relay = ''wss://relay.damus.io'', id = ''9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b'', at = ''2026-12-01 00:00:00.000'')'),
  ('bb.presence_of', 'lookup', 'id String, at DateTime64(3)',
   'On which relays was this event at this instant?',
   'ms: the sightings of one event; its sessions grow with the relays',
   'SELECT presence, reason, count() AS relays FROM bb.presence_of(id = ''9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b'', at = ''2026-12-01 00:00:00.000'') GROUP BY presence, reason ORDER BY relays DESC'),
  ('bb.events_of', 'lookup', 'author String, kinds Array(UInt16)',
   'Which events of these kinds did this author sign? An empty list gives every kind.',
   'ms: the key ranges of one author',
   'SELECT kind, count() AS events FROM bb.events_of(author = ''74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742'', kinds = []) GROUP BY kind ORDER BY events DESC'),
  ('bb.feed', 'lookup', 'kind UInt16',
   'What are the newest 100 events of this kind?',
   'ms: one key range for each of the 100 events',
   'SELECT id, pubkey, created_at, content FROM bb.feed(kind = 1) LIMIT 10'),
  ('bb.tagged', 'lookup', 'name String, value String',
   'Which events have this single-letter tag with this value?',
   'ms up to 100 authors; with more it reads the kinds and months of the events',
   'SELECT kind, count() AS events FROM bb.tagged(name = ''t'', value = ''bitcoin'') GROUP BY kind ORDER BY events DESC'),
  ('bb.coverage', 'lookup', 'relay String, method String, access String',
   'Which created_at windows of this relay did the sessions cover?',
   'ms: the covered windows and the sessions of one relay',
   'SELECT t_from, t_to, sessions FROM bb.coverage(relay = ''wss://relay.damus.io'', method = ''req'', access = ''anon'') ORDER BY t_from'),
  ('bb.relay_reach', 'lookup', 'days UInt16',
   'Which share of the last days was each relay reachable from here, and how fast did it answer?',
   'about 2 s with 20,000 relays and 30 days: one row per address and day',
   'SELECT relay, reachable_share, open_p50_ms FROM bb.relay_reach(days = 30) WHERE network = ''clearnet'' ORDER BY reachable_share DESC NULLS LAST, relay LIMIT 20'),
  ('bb.kind_day', 'statistics', NULL,
   'How many events have a created_at on this day, per kind, NIP or family?',
   'ms: one row per day and kind',
   'SELECT day, sum(events) AS events FROM bb.kind_day WHERE day >= today() - 30 GROUP BY day ORDER BY day'),
  ('bb.relay_day', 'lookup', 'relay String',
   'How many events of this day did this relay have?',
   'ms: the days of one relay; under 1 s with an empty text, which reads the days of every relay',
   'SELECT day, events FROM bb.relay_day(relay = ''wss://relay.damus.io'') WHERE day >= today() - 30 ORDER BY day'),
  ('bb.relay_kind_month', 'lookup', 'relay String',
   'Which kinds did this relay have, per month?',
   'ms: the months and kinds of one relay; under 1 s with an empty text, which reads those of every relay',
   'SELECT kind, events FROM bb.relay_kind_month(relay = ''wss://relay.damus.io'') WHERE month = ''2026-11-01'' ORDER BY events DESC LIMIT 20'),
  ('bb.relay_span', 'statistics', NULL,
   'How far back does a relay reach, and when did we last see something new on it?',
   'ms: one row per relay',
   'SELECT relay, first_created_at, last_seen FROM bb.relay_span ORDER BY last_seen DESC NULLS LAST LIMIT 20'),
  ('bb.replication', 'statistics', NULL,
   'On how many relays were the events of a month seen at any time?',
   'under 1 s: one row per month, kind and number of relays, with the relays that covered the month',
   'SELECT relays, events, relays_covered, low_coverage FROM bb.replication WHERE month = ''2026-11-01'' AND kind = 1 ORDER BY relays'),
  ('bb.replication_month', 'statistics', NULL,
   'How many relays held the events of a month at the last audit, and how many groups of relays with the same events?',
   'under 1 s: one row per month, kind and number of relays, with the relays that covered the month',
   'SELECT relays, events FROM bb.replication_month WHERE month = ''2026-11-01'' AND kind = 1 AND count_by = ''content_groups'' ORDER BY relays'),
  ('bb.coverage_month', 'statistics', NULL,
   'How much of the history of a relay did the sessions read, per month?',
   'ms: one row per relay, month, access and method',
   'SELECT month, method, covered_s / nullIf(window_s, 0) AS covered, statuses FROM bb.coverage_month WHERE relay = ''wss://relay.damus.io'' ORDER BY month DESC LIMIT 12'),
  ('bb.seen_on_no_other', 'statistics', NULL,
   'Which events were seen on one collected relay only, and does their author declare it?',
   'under 1 s: up to three rows per relay and month, with the relays that covered the month',
   'SELECT relay, declared, events FROM bb.seen_on_no_other WHERE month = ''2026-11-01'' ORDER BY events DESC LIMIT 20'),
  ('bb.overlap', 'statistics', NULL,
   'Which relays hold the same events?',
   'under 1 s with a month: one row per pair of relays',
   'SELECT relay_b, shared, jaccard, a_in_b FROM bb.overlap WHERE month = ''2026-11-01'' AND relay_a = ''wss://relay.damus.io'' ORDER BY jaccard DESC LIMIT 20'),
  ('bb.active_authors', 'statistics', NULL,
   'How many authors were active on each day, week and month?',
   'ms: one row per period',
   'SELECT start, authors FROM bb.active_authors WHERE period = ''month'' ORDER BY start DESC LIMIT 12'),
  ('bb.author_day', 'statistics', NULL,
   'How many authors were active in any range of days?',
   'seconds: one row per author and day; give a range of days',
   'SELECT count(DISTINCT pubkey_prefix) AS authors FROM bb.author_day WHERE day >= today() - 90'),
  ('bb.author_kind', 'statistics', NULL,
   'How many events of each kind does each key have, and since when?',
   'seconds: one row per key and kind',
   'SELECT kind, count() AS authors, sum(events) AS events FROM bb.author_kind GROUP BY kind ORDER BY events DESC LIMIT 20'),
  ('bb.author_relay', 'statistics', NULL,
   'On which relays are the events of an author?',
   'seconds: one row per author and relay',
   'SELECT relay, events FROM bb.author_relay WHERE pubkey_prefix = ''74b5e5ee60b911b3'' ORDER BY events DESC'),
  ('bb.relay_declared', 'statistics', NULL,
   'How many of the events on a relay come from authors who list it?',
   'ms: one row per relay',
   'SELECT relay, events, declared_share FROM bb.relay_declared ORDER BY events DESC LIMIT 20'),
  ('bb.current', 'statistics', NULL,
   'Which version of each replaceable event is the current one?',
   'seconds: one row per coordinate; give a kind',
   'SELECT count() AS authors, avg(versions) AS versions FROM bb.current WHERE kind = 0'),
  ('bb.deletion', 'statistics', NULL,
   'What did authors ask to delete, and who asked to vanish?',
   'seconds: one row per target and author',
   'SELECT asked, count() AS requests FROM bb.deletion GROUP BY asked ORDER BY asked'),
  ('bb.follows', 'statistics', NULL,
   'Who follows whom now?',
   'seconds: one row per follow',
   'SELECT followed, count() AS followers FROM bb.follows GROUP BY followed ORDER BY followers DESC LIMIT 20'),
  ('bb.relay_list', 'statistics', NULL,
   'Which relays does each author list now (NIP-65)?',
   'under 1 s: one row per author and listed relay',
   'SELECT relay, count(DISTINCT pubkey) AS authors FROM bb.relay_list GROUP BY relay ORDER BY authors DESC LIMIT 20'),
  ('bb.write_relay_span', 'statistics', NULL,
   'Which relays did an author declare for writes at an instant in the past?',
   'under 1 s: one row per version of a list and relay',
   'SELECT relay, count(DISTINCT pubkey) AS authors FROM bb.write_relay_span WHERE t_from <= 1796083200 AND ifNull(t_to > 1796083200, true) AND url IS NOT NULL GROUP BY relay ORDER BY authors DESC LIMIT 20'),
  ('bb.seen_day', 'statistics', NULL,
   'How many events, bytes and events on relays does this installation hold, and what did each day of collection bring?',
   'ms: a few rows per insert day',
   'SELECT sum(events) AS events, sum(received_bytes) AS received_bytes, sum(events_on_relays) AS events_on_relays FROM bb.seen_day'),
  ('bb.facet_month', 'statistics', NULL,
   'How large are the events, at which hour of the week are they dated, and which tag names, clients and media hosts do they state?',
   'ms with a facet and a month: one row per facet, month, kind and value',
   'SELECT value, sum(events) AS events FROM bb.facet_month WHERE facet = ''client'' AND month = ''2026-11-01'' AND value IS NOT NULL GROUP BY value ORDER BY events DESC LIMIT 20'),
  ('bb.facet_day', 'statistics', NULL,
   'Which hashtags and clients did the most keys use on a day?',
   'ms with a facet and a day: one row per facet, day and value',
   'SELECT value, events, keys_min, keys_max FROM bb.facet_day WHERE facet = ''hashtag'' AND day = today() - 1 AND value IS NOT NULL ORDER BY keys_min DESC, value LIMIT 20'),
  ('bb.cited_day', 'statistics', NULL,
   'Which events did the most different authors reply to, quote, react to, repost or zap on a day?',
   'ms with a day and a reference: at most 1,000 rows',
   'SELECT id, authors, ranked, replies, quotes, reactions, reposts, zaps FROM bb.cited_day WHERE insert_day = today() - 1 AND reference = ''any'' ORDER BY authors DESC, id LIMIT 20'),
  ('bb.author_volume_month', 'statistics', NULL,
   'How many authors signed an event of a kind, a NIP or a family in a month, and how many events did the most active ones sign?',
   'ms: some thousand rows per month',
   'SELECT family, authors, events, top10 / events AS top10_share FROM bb.author_volume_month WHERE month = ''2026-11-01'' AND scope = ''family'' AND events_min IS NULL ORDER BY authors DESC'),
  ('bb.author_cohort', 'statistics', NULL,
   'How many authors were new, stayed, returned or left in a month?',
   'ms: some thousand rows',
   'SELECT month, key, authors FROM bb.author_cohort WHERE class = ''flow'' ORDER BY month DESC, key LIMIT 48'),
  ('bb.author_dist', 'statistics', NULL,
   'How many authors are there in all, and how many events, kinds, relays, followers and follows does each have?',
   'ms: some hundred rows',
   'SELECT value_min, value_max, authors FROM bb.author_dist WHERE metric = ''events'' ORDER BY value_min'),
  ('bb.holder_month', 'statistics', NULL,
   'Which relays, hosts and networks hold the events of a month, and which events are on one of them only?',
   'under 1 s: some thousand rows per month, with the relays that covered the month',
   'SELECT key, events, notes, on_one_relay FROM bb.holder_month WHERE month = ''2026-11-01'' AND dim = ''no_other_network'' ORDER BY events DESC'),
  ('bb.relay_cover', 'statistics', NULL,
   'How many of the largest relays show half of the events of a month?',
   'ms: one row per month and relay',
   'SELECT month, min(position) AS relays FROM bb.relay_cover WHERE share_cum >= 0.5 GROUP BY month ORDER BY month DESC LIMIT 12'),
  ('bb.relay_list_stats', 'statistics', NULL,
   'Which relays do the authors declare, and how long and how old are their lists?',
   'ms: one row per declared relay, and some more',
   'SELECT key AS relay, authors, write_authors, read_authors FROM bb.relay_list_stats WHERE class = ''relay'' ORDER BY authors DESC LIMIT 20'),
  ('bb.headline_log', 'statistics', NULL,
   'Which headline numbers did this installation show, on which day?',
   'ms: some rows per insert day',
   'SELECT insert_day, start, value FROM bb.headline_log WHERE name = ''events_month'' ORDER BY start DESC, insert_day DESC LIMIT 20'),
  ('bb.deletion_log', 'statistics', NULL,
   'How many events did their authors ask to delete, and how did that grow?',
   'ms: one row per insert day',
   'SELECT insert_day, ids_stored, ids_not_stored, coordinates, vanish_requests FROM bb.deletion_log ORDER BY insert_day DESC LIMIT 30'),
  ('bb.replication_summary', 'statistics', NULL,
   'On how many relays was a typical event of a month seen, and how many events on one relay only?',
   'under 1 s: one row per month and kind, with the relays that covered the month',
   'SELECT month, events, relays_mean, relays_p50, relays_p90, one_relay_share FROM bb.replication_summary WHERE kind = 1 ORDER BY month DESC LIMIT 12'),
  ('bb.current_profile', 'scan', NULL,
   'What is the current profile of each author?',
   'seconds: it reads the events of kind 0; one author is in bb.events_of',
   'SELECT count() AS profiles, countIf(deletion_requested) AS asked_to_delete FROM bb.current_profile'),
  ('bb.current_follows', 'scan', NULL,
   'What is the current follow list of each author, as signed?',
   'seconds: it reads the events of kind 3; the pairs are in bb.follows',
   'SELECT pubkey, length(tags) AS tags FROM bb.current_follows ORDER BY tags DESC LIMIT 20'),
  ('bb.current_relay_list', 'scan', NULL,
   'What is the current relay list of each author, as signed?',
   'seconds: it reads the events of kind 10002; the relays are in bb.relay_list',
   'SELECT count() AS lists, countIf(deletion_requested) AS asked_to_delete FROM bb.current_relay_list'),
  ('bb.relay_first', 'statistics', NULL,
   'From which relays do events first arrive live at this host, and does their author declare that relay?',
   'ms: up to three rows per relay and month',
   'SELECT relay, sum(arrived_first) / sum(arrived_live) AS first_share, sum(arrived_live) AS live FROM bb.relay_first WHERE month = ''2026-11-01'' GROUP BY relay ORDER BY live DESC LIMIT 20'),
  ('bb.restricted_served', 'statistics', NULL,
   'Which relays give events of the restricted kinds with no AUTH?',
   'ms: one row per relay, month and restricted kind',
   'SELECT relay, kind, sum(events) AS events FROM bb.restricted_served GROUP BY relay, kind ORDER BY events DESC LIMIT 20'),
  ('bb.gone_month', 'statistics', NULL,
   'What did the audited relays stop returning, by cause, and how old were the events?',
   'about 1 s with a year of audits: it sums every row of relay_removal_month',
   'SELECT window_month, unexplained_audited, audited, unexplained_share FROM bb.gone_month WHERE month = ''2026-11-01'' ORDER BY window_month'),
  ('bb.relay_census_day', 'statistics', NULL,
   'How many relays have each network, software, country, tested NIP or requirement, per day?',
   'ms: about 3,000 rows per day; give a day and a dim',
   'SELECT value, relays, counted FROM bb.relay_census_day WHERE day = today() - 1 AND scope = ''answered'' AND dim = ''software'' ORDER BY relays DESC LIMIT 20'),
  ('bb.transition', 'statistics', NULL,
   'Which copies did a relay stop serving, or serve again?',
   's: one row per change; give a relay or a created_at range',
   'SELECT change, count() FROM bb.transition GROUP BY change ORDER BY change LIMIT 20'),
  ('bb.retention', 'statistics', NULL,
   'What did each audit find as the oldest event of a relay?',
   'ms: one row per horizon that an audit session found',
   'SELECT relay, observed_at, t_min, gone_events FROM bb.retention ORDER BY observed_at DESC, relay LIMIT 20'),
  ('bb.relay_removal_month', 'statistics', NULL,
   'Which copies did each relay stop serving, per month and removal cause?',
   'ms: one row per relay, audit day and month of created_at',
   'SELECT relay, month, unexplained, audited, unexplained_share FROM bb.relay_removal_month ORDER BY unexplained_share DESC NULLS LAST, relay, month LIMIT 20'),
  ('bb.delay_first', 'statistics', NULL,
   'How long after created_at do events arrive live, by kind?',
   'ms: one row per month, kind, bucket, class and insert day',
   'SELECT from_s, to_s, sum(events) AS events FROM bb.delay_first WHERE kind = 1 GROUP BY from_s, to_s ORDER BY to_s LIMIT 40'),
  ('bb.relay_lag', 'statistics', NULL,
   'How long after its first arrival anywhere does a copy arrive on a relay?',
   'ms: one row per relay, month, bucket and insert day',
   'SELECT relay, from_ms, to_ms, events FROM bb.relay_lag ORDER BY relay, month, from_ms LIMIT 40'),
  ('bb.delay_summary', 'statistics', NULL,
   'How long after created_at do the events of a kind first arrive live?',
   'ms: one row per month and kind',
   'SELECT month, events, events_live, p50_from_s, p50_to_s, p95_to_s FROM bb.delay_summary WHERE kind = 1 ORDER BY month DESC LIMIT 12'),
  ('bb.relay_lag_summary', 'statistics', NULL,
   'How late do copies of events come to a relay that their author declares?',
   'ms: one row per relay and month',
   'SELECT relay, events, p50_from_ms, p50_to_ms, p95_to_ms FROM bb.relay_lag_summary WHERE month = ''2026-11-01'' ORDER BY events DESC LIMIT 20'),
  ('bb.retention_horizon', 'scan', NULL,
   'How far back does a relay still hold events, and which retention does it declare?',
   'ms: one row per horizon that an audit session found',
   'SELECT relay, kind, horizon_s / 86400 AS days, declared FROM bb.retention_horizon WHERE access = ''anon'' ORDER BY horizon_s LIMIT 20'),
  ('bb.arrival_spread', 'statistics', NULL,
   'How far apart did the live arrivals of one event on several relays come?',
   'ms: a few rows per month, kind and band',
   'SELECT k_band, from_ms, to_ms, sum(events) AS events FROM bb.arrival_spread WHERE month = ''2026-11-01'' AND kind = 1 GROUP BY k_band, from_ms, to_ms ORDER BY k_band, from_ms'),
  ('bb.id_checks', 'statistics', NULL,
   'Does a relay give the ids that it lists, and those that it leaves out?',
   'ms: a few rows per relay and month',
   'SELECT relay, announced_not_served_share, announced_served + announced_not_served AS answers FROM bb.id_checks WHERE month = ''2026-11-01'' AND answers >= 20 ORDER BY announced_not_served_share DESC'),
  ('bb.deletion_compliance', 'statistics', NULL,
   'What did the relays that received a deletion request do with its targets?',
   'ms: one row per month, relay and kind',
   'SELECT relay, kind, told, still_served, still_announced, removed, unknown FROM bb.deletion_compliance WHERE month = ''2026-11-01'' ORDER BY told DESC'),
  ('bb.no_holder_left', 'statistics', NULL,
   'How many events does no audited holder still have?',
   'ms: one row per month and kind',
   'SELECT month, events, none_left, caused, not_audited FROM bb.no_holder_left WHERE kind = 1 ORDER BY month'),
  ('bb.selective_absence', 'statistics', NULL,
   'Which share of the events that a relay was expected to hold is missing on it?',
   'ms: one row per month, relay and kind',
   'SELECT relay, kind, expected, missing_share FROM bb.selective_absence WHERE month = ''2026-11-01'' ORDER BY expected DESC'),
  ('bb.selective_absence_author', 'statistics', NULL,
   'Which authors miss most of their events on a relay?',
   'ms: the authors with 20 expected events or more on a relay in a month',
   'SELECT relay, author, kind, expected, days, missing_share FROM bb.selective_absence_author WHERE month = ''2026-11-01'' AND missing_share >= 0.9 ORDER BY relay, author, kind'),
  ('bb.follow_span', 'statistics', NULL,
   'Who followed a key, and from when to when?',
   'seconds on a large record: a filter on a key reads every row; bigbrotr.list_span is sorted by kind and target',
   'SELECT count() AS followers FROM bb.follow_span WHERE followed = ''74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742'' AND t_to IS NULL'),
  ('bb.mutes', 'statistics', NULL,
   'Who mutes a key in public?',
   'ms: the public mutes of the current lists',
   'SELECT count() AS muted_by FROM bb.mutes WHERE muted = ''74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742'''),
  ('bb.author_counts', 'statistics', NULL,
   'How many notes and replies did a key sign, and how many reactions and reports did it get?',
   'seconds on a large record: a filter on a key reads every row; bigbrotr.author_counts is sorted by pubkey',
   'SELECT notes, replies, reactions_recd, reports_recd, reports_sent, first_created_at, as_of FROM bb.author_counts WHERE pubkey = ''74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742'''),
  ('bb.rank', 'statistics', NULL,
   'Which keys are closest to the seeds of this installation?',
   'under 1 s: one row per key of the newest converged run',
   'SELECT pubkey, position, rank, score, followers, run, as_of FROM bb.rank WHERE position <= 20 ORDER BY position'),
  ('bb.rank_runs', 'statistics', NULL,
   'From which seeds and which graph was each ranking computed, and did it converge?',
   'ms: one row per run',
   'SELECT run, as_of, length(seeds) AS seeds, nodes, edges, passes, converged FROM bb.rank_runs ORDER BY run DESC LIMIT 10'),
  ('bb.zap_month', 'statistics', NULL,
   'Which amounts do the zap receipts of a key or an event state? No amount is verified.',
   'under 1 s: one row per month, type and target',
   'SELECT target, receipts, msat, p50_msat FROM bb.zap_month WHERE month = ''2026-11-01'' AND target_type = ''p'' ORDER BY receipts DESC, target LIMIT 50'),
  ('bb.zap_signer_month', 'statistics', NULL,
   'Which servers signed the zap receipts of a month?',
   'ms: one row per month and signer',
   'SELECT signer, receipts FROM bb.zap_signer_month WHERE month = ''2026-11-01'' ORDER BY receipts DESC LIMIT 10'),
  ('bb.relay', 'scan', NULL,
   'Which relays does the registry hold, and in which state is each?',
   'ms: one row per relay address',
   'SELECT state, count() AS relays FROM bb.relay GROUP BY state ORDER BY relays DESC'),
  ('bb.relay_check_latest', 'scan', NULL,
   'What did the latest check of each type say of a relay?',
   'ms: a few rows per relay',
   'SELECT type, status, reason, checked_at FROM bb.relay_check_latest WHERE relay = ''wss://relay.damus.io'' ORDER BY type'),
  ('bb.relay_health_day', 'lookup', 'relay String',
   'How often did this relay answer on each day, how fast, and with which NIP-11 document?',
   'ms: the ended days of one relay; seconds with an empty text, which reads those of every relay',
   'SELECT day, health, answered, rounds, open_p50_ms FROM bb.relay_health_day(relay = ''wss://relay.damus.io'') WHERE day >= today() - 30 ORDER BY day'),
  ('bb.spot_check', 'scan', NULL,
   'Which ids did the spot checks ask again, and what did each relay do?',
   'ms: the spot checks of the months that a filter on asked_at leaves',
   'SELECT claim, outcome, count() AS ids FROM bb.spot_check WHERE asked_at >= now() - INTERVAL 7 DAY GROUP BY claim, outcome ORDER BY claim, outcome'),
  ('bb.event', 'scan', NULL,
   'Anything else over events.',
   'slow: always with a kind and a created_at range',
   'SELECT kind, count() AS events FROM bb.event WHERE kind IN (0, 1, 3) AND created_at >= toUnixTimestamp(now() - INTERVAL 1 DAY) GROUP BY kind ORDER BY events DESC'),
  ('bb.sighting', 'scan', NULL,
   'Anything else over sightings.',
   'slow: always with a kind and a created_at range',
   'SELECT relay, uniqExact(id) AS events FROM bb.sighting WHERE kind = 1 AND created_at >= toUnixTimestamp(now() - INTERVAL 1 DAY) GROUP BY relay ORDER BY events DESC LIMIT 20'),
  ('bb.session', 'scan', NULL,
   'What did collect ask of a relay, over which window, and how did it end?',
   'slow: always with a relay_id',
   'SELECT method, status, count() AS sessions FROM bb.session WHERE relay_id = 1 GROUP BY method, status ORDER BY sessions DESC'),
  ('bb.kind_list', 'scan', NULL,
   'Which kinds did a live session ask for?',
   'ms: one row per list',
   'SELECT kind_list, length(kinds) AS kinds_n, has(kinds, 1) AS notes FROM bb.kind_list ORDER BY kind_list'),
  ('bb.derived_state', 'scan', NULL,
   'Up to which insert day is each derived table built?',
   'ms: one row per derived table',
   'SELECT table_name, as_of, state FROM bb.derived_state ORDER BY table_name'),
  ('bb.help', 'scan', NULL,
   'Which view answers my question?',
   'ms: this list',
   'SELECT view, parameters, answers, cost FROM bb.help'))
COMMENT 'The first query of a reader: one row per view of this database, with the question that it answers, what a read costs, and a query that runs.';
