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
-- of the month (docs/spec/data.md#conventions).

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

-- What of the tables of core::questions counts (crates/jobs/src/count.rs). A statement writes its number into each of its
-- rows, and a row counts once a row of this table names that number: this insert, of one block, is the one moment in which
-- a number changes for a reader. A statement that failed or was killed is never named. A person writes the third row, and no
-- piece of a count does, so nothing writes over a request.
CREATE TABLE IF NOT EXISTS counted (
  table    LowCardinality(String)            COMMENT 'The table.',
  state    Enum8('stands' = 1, 'coming' = 2, 'asked' = 3) COMMENT 'stands: what every reader sees. coming: all counted again, of which a part is done; it has no fills when none is on its way. asked: the newest request of a person to count all again.',
  at       DateTime64(3)                     COMMENT 'When this was written; the newest row holds.',
  day      Date                              COMMENT 'The last closed day of which the table has all; of a coming one that of its months.',
  month    Nullable(UInt32)                  COMMENT 'Of a coming one: its last month of created_at that is done, as a partition value.',
  map      UInt32                            COMMENT 'The version of the relay map by which two addresses are one relay.',
  rule     UInt64                            COMMENT 'The first 8 bytes of the fingerprint of what counts: the statement, and the views that it reads.',
  fills    Array(UInt64)                     COMMENT 'The numbers of the statements whose rows count.',
  rows     UInt64                            COMMENT 'How many rows they wrote. With fewer in the table a part was lost, and all is counted again.',
  asked    UInt64                            COMMENT 'The number of the request, and of the one that the numbers answer; 0: nobody asked yet.',
  drops    Array(UInt32)                     COMMENT 'Of a request: the removed months, as partition values, whose numbers a person took away for good.'
) ENGINE = ReplacingMergeTree(at) ORDER BY (table, state)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, default_compression_codec = 'ZSTD(3)',
         storage_policy = 'derived';
-- The tables that it names follow this file: store::counted writes them from the columns of each question.

-- The tables of v0.8 (docs/spec/statistics.md#v08): what relays give and keep. The first one has ins in the key, so a
-- step again writes the same row; the four month tables have the partition of their month, which a run replaces whole.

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

-- The counts per key (docs/spec/statistics.md#v010). The follows and the mutes are in list_span.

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
