-- online
-- The v0.3 objects outside the census: the feed locators by_time and by_author, the relay map relay_canon and its
-- dictionary canon, samples, prune_log, prune_keys, derived_state, and the additive column sessions.missing_known.
-- The DDL is the one of docs/spec/data.md and docs/spec/statistics.md#checkpoint. A table name has no database: migrate
-- runs each statement in the database of its engine URL, and puts that name in place of every bigbrotr. of a
-- statement, so the source query of the dictionary reads the table of its own database.
-- Each statement is safe to run again: a migrate that stopped half way runs the whole file again on its next start.

CREATE TABLE IF NOT EXISTS by_time (                  -- feed of a kind, newest first
  kind       UInt16         CODEC(ZSTD(3)),
  created_at UInt64         CODEC(Delta, ZSTD(3)),
  id8        FixedString(8) CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
ORDER BY (kind, created_at, id8, pk4)
SETTINGS index_granularity = 1024, storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS by_author (                -- everything of an author, newest first
  pk8        FixedString(8) CODEC(ZSTD(3)),
  created_at UInt64         CODEC(Delta, ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  id8        FixedString(8) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
ORDER BY (pk8, created_at, kind, id8)
SETTINGS index_granularity = 1024, storage_policy = 'derived';

-- One row per change: from version `version` on, address `relay` counts as `canonical`
CREATE TABLE IF NOT EXISTS relay_canon (
  relay     UInt32 CODEC(LZ4),
  canonical UInt32 CODEC(LZ4),              -- = relay when the address is not an alias
  version   UInt32 CODEC(LZ4),              -- map version; +1 at each reload that changes a row
  at        DateTime64(3) CODEC(LZ4),
  reason    LowCardinality(String) CODEC(LZ4) -- e.g. 'alias-test', 'alias-retest', 'import:12', 'operator'
) ENGINE = MergeTree ORDER BY (relay, version)   -- every version stays
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

-- The loaded map: an address without a row is its own canonical relay. The source user canon_loader is defined in
-- deploy/clickhouse/users.d, never here. OR REPLACE, as for a view: a dictionary holds no row of the record, and a
-- run again leaves exactly the definition of this file, never an older one.
CREATE OR REPLACE DICTIONARY canon (relay UInt64, canonical UInt32)   -- a simple dictionary key is UInt64
PRIMARY KEY relay
SOURCE(CLICKHOUSE(USER 'canon_loader'
                  QUERY 'SELECT toUInt64(relay), argMax(canonical, version) FROM bigbrotr.relay_canon GROUP BY relay'))
LAYOUT(HASHED()) LIFETIME(0);               -- never reloads by itself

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
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

-- One row per prune or keep action; a new version of the row after each step
CREATE TABLE IF NOT EXISTS prune_log (
  id         UInt64 CODEC(LZ4),            -- the PostgreSQL sequence prune_id, never reused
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
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

-- The keys of the events that one prune action removes, written before any delete
CREATE TABLE IF NOT EXISTS prune_keys (
  run        UInt64,                       -- prune_log.id
  created_at UInt64           CODEC(Delta, ZSTD(3)),
  id         FixedString(32)  CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree ORDER BY (run, created_at, id)
SETTINGS storage_policy = 'derived';

-- A copy of the checkpoint of each derived table, for SQL readers; PostgreSQL derived is the authority
CREATE TABLE IF NOT EXISTS derived_state (
  tbl      LowCardinality(String),
  done_ins UInt16,
  epoch    UInt32,
  canon    UInt32,                         -- relay map version the table was built with
  canon_removed UInt32,                    -- oldest map version of the rows kept for removed months; 0: none
  kept_months Array(UInt32),               -- months (YYYYMM) a monthly job keeps because their source was removed
  state    Enum8('ok' = 1, 'rebuilding' = 2, 'failed' = 3),
  updated  DateTime64(3)
) ENGINE = ReplacingMergeTree(updated) ORDER BY tbl
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

-- req: known ids of the walked stretches that the walk did not return. A column with a default rewrites no part.
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS missing_known UInt64 DEFAULT 0 CODEC(LZ4);
