-- The tables of ClickHouse that maintain counts from the record and can count again, and the working tables of its jobs
-- (docs/spec/data.md#statistics-file). migrate makes a table whose statement is another one new, and maintain counts it and
-- the tables made from it again; every other table keeps its rows. So a change edits this file in place, before the tag
-- 1.0.0 and after it.
-- What no count gives again has no place here: a log of what was shown, a run of the ranking, a state of the past.
-- A table name has no database, as in 0001_record.sql.

-- maintain is the only writer of these tables. A step fills <table>_next, made
-- AS the table, and puts its rows in place with one statement, so a table that a day step attaches to has no partition
-- key (docs/spec/statistics.md#in-place). Each names one codec for all its columns in a setting
-- (docs/spec/data.md#codec-rule).

-- The working tables of the day pass, made new at the start of each pass (docs/spec/statistics.md#day-job): no synced insert,
-- because a crash runs the pass again, and no merge of a few parts (docs/spec/statistics.md#working-merges). The granules
-- of those that a slice reads by its key are small: it reads the ones at its two ends whole, in each part.

-- The body rows of the insert days of the pass, copied once, so that no slice reads events; and of the events that these
-- days touch the body rows of the days before them, with the key, the author, insert_day and part alone
CREATE TABLE IF NOT EXISTS day_bodies (
  kind        UInt16                                       COMMENT 'Event kind.',
  pubkey      FixedString(32)                              COMMENT 'The author.',
  created_at  UInt64                                       COMMENT 'created_at of the event.',
  id          FixedString(32)                              COMMENT 'Event id.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'The level of the row.',
  tags        Array(Array(String))                         COMMENT 'The tags, only for kinds 5 and 62; else [].',
  d           String                                       COMMENT 'Value of the first d tag, only for kinds 30000-39999; else empty.',
  facets      Array(Tuple(String, String))                 COMMENT 'The (facet, value) pairs of the row; [] at meta, for the kinds of one-time keys, and when no table asks for them.',
  ver         UInt32                                       COMMENT 'Which row of a key counts: the one with the highest number, as in events.',
  insert_day  UInt16                                       COMMENT 'Insert day of the row.',
  part        UInt32                                       COMMENT 'The partition of events that has the row.'
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- The events that can break an invariant of the insert days of the pass (docs/spec/data.md#write-chain): most days, none
CREATE TABLE IF NOT EXISTS day_faults (
  created_at UInt64          COMMENT 'created_at of the event.',
  id         FixedString(32) COMMENT 'Event id.',
  has_body   UInt8           COMMENT '1: a body that no change of the days goes with; 0: a change with no body.',
  insert_day UInt16          COMMENT 'The first insert day of that row in the pass.'
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- When an event was first noticed anywhere, up to each insert day of the pass on which a relay had it for the first time
CREATE TABLE IF NOT EXISTS day_events (
  created_at UInt64          COMMENT 'created_at of the event.',
  id         FixedString(32) COMMENT 'Event id.',
  x          UInt16          COMMENT 'The insert day.',
  fs         DateTime64(3)   COMMENT 'The first time that it was noticed on any relay, of the changes up to that day.'
) ENGINE = MergeTree ORDER BY (created_at, id, x) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- The events whose first body row has an insert day of the pass
CREATE TABLE IF NOT EXISTS day_new (
  kind        UInt16                                       COMMENT 'Event kind.',
  pubkey      FixedString(32)                              COMMENT 'The author.',
  created_at  UInt64                                       COMMENT 'created_at of the event.',
  id          FixedString(32)                              COMMENT 'Event id.',
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) COMMENT 'The level of the row that counts, as events keeps it.',
  tags        Array(Array(String))                         COMMENT 'The tags, only for kinds 5 and 62; else [].',
  d           String                                       COMMENT 'Value of the first d tag, only for kinds 30000-39999; else empty.',
  fi          UInt16                                       COMMENT 'The first insert day of the event.',
  arrival     DateTime64(3)                                COMMENT 'When it was first noticed on a relay, up to that day; for an event that no relay gave, the end of the day.',
  readded     UInt8                                        COMMENT '1: the partition of the event was removed from events as a whole before.',
  facets      Array(Tuple(String, String))                 COMMENT 'The (facet, value) pairs of the event; [] at meta, for the kinds of one-time keys, and in the rebuild of a table that reads none.'
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
  min_parts_to_merge_at_once = 50;

-- The working tables of a count (0001_record.sql, counted). Each row has the number of its count, so what a statement of
-- a stopped one still writes reaches no other.

-- The events that the count looks at, one row for each reason
CREATE TABLE IF NOT EXISTS touched (
  number     UInt32         COMMENT 'counted.number.',
  created_at UInt64         COMMENT 'created_at of the event.',
  id8        FixedString(8) COMMENT 'The first 8 bytes of its id: an event looked at for nothing changes nothing.'
) ENGINE = MergeTree PARTITION BY number ORDER BY created_at SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- One slice of them, one row for each event, with its relays before and now; every result reads it
CREATE TABLE IF NOT EXISTS changed (
  number UInt32 COMMENT 'counted.number.',
  event  UInt32 COMMENT 'The event: its number in the slice.',
  month  UInt32 COMMENT 'Month of created_at, as a partition value.',
  day    UInt16 COMMENT 'Day of created_at, from 1970-01-01; every later time is the day 49710.',
  kind   UInt16 COMMENT 'Event kind.',
  was    Array(Tuple(relay_id UInt32, held UInt8, open UInt8)) COMMENT 'Its relays before the count: whether each still had it, and whether it ever gave it without auth.',
  now    Array(Tuple(relay_id UInt32, held UInt8, open UInt8)) COMMENT 'Its relays now.',
  moves  Array(Tuple(sign Int8, relay_id UInt32, held UInt8, open UInt8)) COMMENT 'What differs: -1 a relay as it was, 1 as it is now.',
  live   Array(Tuple(sign Int8, nth UInt8, relay_id UInt32, at_most UInt32)) COMMENT 'Of an event that came live first, the first relay that gave it live, the second and the fifth, and after how long, in the steps of delay_day: -1 as it was, 1 as it is now; nothing when both are the same.'
) ENGINE = MergeTree PARTITION BY number ORDER BY tuple() SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The pubkeys of which the count changed a day, one row for each; the results that follow a pubkey read it
CREATE TABLE IF NOT EXISTS pubkeys_changed (
  number  UInt32         COMMENT 'counted.number.',
  pubkey8 FixedString(8) COMMENT 'The first 8 bytes of the pubkey.',
  was     Array(Tuple(month UInt32, day UInt16, kind UInt16, events Int64)) COMMENT 'What it signed, as it was before the count: a row of pubkey_day each.',
  now     Array(Tuple(month UInt32, day UInt16, kind UInt16, events Int64)) COMMENT 'What it signed, as it is now.'
) ENGINE = MergeTree PARTITION BY number ORDER BY tuple() SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- One event in some, since the start of the last full month, with the relays that have it
CREATE TABLE IF NOT EXISTS sampled (
  number  UInt32         COMMENT 'counted.number.',
  event   UInt32         COMMENT 'The event: its number in the sample.',
  month   UInt32         COMMENT 'Month of created_at.',
  day     UInt16         COMMENT 'Day of created_at, from 1970-01-01.',
  pubkey8 FixedString(8) COMMENT 'The first 8 bytes of the pubkey; zeros: only the id is known.',
  relays  Array(UInt32)  COMMENT 'The relays that have it.'
) ENGINE = MergeTree PARTITION BY number ORDER BY tuple() SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- The tables of the day job, one step each. A key with ins: a run again writes the same row.

-- n is a sum: a day is put in place once, under the mark of the table (docs/spec/statistics.md#sum-once)
CREATE TABLE IF NOT EXISTS author_kind (
  pubkey    FixedString(32) COMMENT 'The key, one-time keys included.',
  kind      UInt16 COMMENT 'Event kind.',
  n         SimpleAggregateFunction(sum, UInt64) COMMENT 'Events.',
  first_ca  SimpleAggregateFunction(min, UInt64) COMMENT 'Smallest created_at.',
  last_ca   SimpleAggregateFunction(max, UInt64) COMMENT 'Largest created_at.',
  first_insert_day SimpleAggregateFunction(min, UInt16) COMMENT 'Insert day on which this installation first stored such an event.'
) ENGINE = AggregatingMergeTree ORDER BY (pubkey, kind)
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

-- The versions of the lists that a step reads, made new for each step: no synced insert, as for day_bodies
CREATE TABLE IF NOT EXISTS list_versions (
  kind       UInt16          COMMENT 'Kind of the list: 3, 10000 or 10002.',
  author     FixedString(32) COMMENT 'The author.',
  now        UInt8           COMMENT '1: the state with every version. 0: the state before the insert days of the step.',
  created_at UInt64          COMMENT 'created_at of the version.',
  id         FixedString(32) COMMENT 'Id of the version.',
  insert_day UInt16          COMMENT 'Insert day of the version.',
  tags_known UInt8           COMMENT '0: the version is stored at meta, so what it names is not known.',
  n          UInt32          COMMENT 'Place among the versions of the author that hold; from 2147483650, two apart: one that holds for no time.',
  valid_to   UInt64          COMMENT 'created_at of the next competing version of the author; 2^64 - 1: none.'
) ENGINE = MergeTree ORDER BY (kind, author, now, n) SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- Which key an author named in a list, from when to when: one row per unbroken span of versions that name the key, and one
-- per version with the zero key. The key order reads the lists that name a key
CREATE TABLE IF NOT EXISTS list_span (
  kind       UInt16          COMMENT 'Kind of the list: 3 follows, 10000 mutes.',
  target     FixedString(32) COMMENT 'A named key; 32 zero bytes: the row of a version itself.',
  author     FixedString(32) COMMENT 'The author of the list.',
  valid_from UInt64          COMMENT 'created_at of the first version of the span.',
  list       FixedString(32) COMMENT 'Id of that version.',
  valid_to   UInt64          COMMENT 'created_at of the first version after the span; 2^64 - 1: none, so the span is open. valid_from: the version held for no time.',
  insert_day UInt16          COMMENT 'Insert day of the first version of the span.',
  tags_known UInt8           COMMENT '0: the version is stored at meta, so the keys that it names are not known.',
  written    UInt16          COMMENT 'The last insert day of the step that wrote the row: of two rows of one span the newer one counts.',
  is_void    UInt8           COMMENT '1: no such span any more, because a late version moved its start.'
) ENGINE = ReplacingMergeTree(written, is_void) ORDER BY (kind, target, author, valid_from, list)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

CREATE TABLE IF NOT EXISTS write_relay_span (
  pubkey     FixedString(32)        COMMENT 'The author of the kind 10002 version.',
  url        String                 COMMENT 'A relay of the version, canonical by the URL rules; empty on the row of the version itself.',
  marker     LowCardinality(String) COMMENT 'read, write, empty for both and on the row of the version, or other: a text that NIP-65 does not know, no declaration for writing.',
  valid_from UInt64                 COMMENT 'created_at of the version.',
  list       FixedString(32)        COMMENT 'Id of the version.',
  valid_to   UInt64                 COMMENT 'created_at of the next competing version of the author; 2^64 - 1: none.',
  tags_known UInt8                  COMMENT '0: the version is stored at meta, so its relays are not known.',
  insert_day UInt16                 COMMENT 'Insert day of the version.'
) ENGINE = ReplacingMergeTree ORDER BY (pubkey, url, marker, valid_from, list)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

-- What the author document and the NIP-85 assertions count per key: one row per key and insert day
CREATE TABLE IF NOT EXISTS author_counts (
  pubkey         FixedString(32) COMMENT 'The key.',
  insert_day     UInt16 COMMENT 'Insert day.',
  first_ca       UInt64 COMMENT 'Smallest created_at of the new events of the key, those of one_time_kinds left out; 18446744073709551615: none.',
  posts          UInt64 COMMENT 'New kind 1 events of the key that are no reply.',
  replies        UInt64 COMMENT 'New kind 1 events of the key that are a reply.',
  reactions_recd UInt64 COMMENT 'New kind 7 events of other authors whose last p tag is the key.',
  reports_recd   UInt64 COMMENT 'New kind 1984 events of other authors that name the key.',
  reports_sent   UInt64 COMMENT 'New kind 1984 events of the key.'
) ENGINE = ReplacingMergeTree ORDER BY (pubkey, insert_day)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';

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
