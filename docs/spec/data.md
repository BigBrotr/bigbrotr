<a id="data"></a>
# Data model and storage

Every table and view of BigBrotr: DDL, keys, codecs, partitions, compaction, exact counts, sizes and typical queries. The statistics tables and the job that fills them are in [statistics.md](statistics.md). The short version of what freezes and the size budget is in [../ARCHITECTURE.md](../ARCHITECTURE.md).

Where a number comes from:

- **corpus**: the Python predecessor archive, 167,425,709 events and 3,864,316,584 URL sightings (2026-03-15 to 2026-06-15), loaded into ClickHouse 26.8.59.11 in this DDL.
- **bucket 00**: a random 1/16 of the corpus (10,466,541 events, 241,554,259 URL sightings).
- **development disk**: a QEMU virtual disk on a stripe of two SATA SSDs, 28 vCPU, 72 GB RAM. It is not a production disk. Every time and rate marked `(measured)` comes from this machine.

<a id="engines"></a>
## Engines and families

| Engine | Its only job | What it holds | What it never does |
|---|---|---|---|
| ClickHouse 26.8 | Store of record and read engine | The record, the locators, the statistics, the census | Coordinate: no cursors, no locks, no transactions across tables |
| PostgreSQL 18 | Coordination | Relay and host registry, cursors, epochs, ids that wait for a body, jobs, checkpoints, outbox | Hold events or answer analysis questions |

There is no third engine. No RocksDB, no DuckLake, no Parquet store. Parquet and JSONL are export formats only ([#export](#export)).

Why no id store in front: an event by id through `id_index` takes p95 20.5 ms cold and 8.7 ms warm (measured, bucket 00). A RocksDB id set costs 36.6 to 39.8 B per key (measured, 167.4 M ids) and a lookup by id in Parquet takes 57 to 339 ms (measured). A global id filter in front of the writer needed 17 to 20 GiB of RAM at 2.48 G keys in Pensieve, and there 17,139 accepted events were lost (measured, from the Pensieve logs). The trigger to add an id store stays written: event by id p95 above 200 ms cold on a production disk.

The tables form three families:

- **Record.** What no other source can give back: arrival times, provenance, coverage, measurements. Storage policy `record`, `fsync_after_insert = 1`. A lost record row is lost for ever.
- **Derived.** Locators and statistics. Rebuilt from the record by SQL. Storage policy `derived`, no fsync.
- **Coordination.** In PostgreSQL. After a restore, `bigbrotr reconcile` recomputes it from the record ([deploy.md#restore](deploy.md#restore)).

ClickHouse has no foreign keys. In their place: the order of the write chain ([#write-chain](#write-chain)) and the invariant checks of `bigbrotr doctor` ([cli.md#doctor](cli.md#doctor)).

Release: v0.1

Decides: C-DATA-1, R-01

<a id="conventions"></a>
## Conventions

| Item | Rule |
|---|---|
| Databases | `bigbrotr` holds the tables. `bb` holds the public views ([#views](#views)). |
| Names | PostgreSQL tables are singular (`relay`, `host`). Their ClickHouse copies are plural (`relays`, `hosts`). One name per column on every surface: the CLI, the API and the views use the same column names as the tables. |
| Ids | Event id, pubkey and signature are binary (`FixedString(32)`, `FixedString(32)`, `FixedString(64)`), never hex. Views show lower-case hex. |
| Prefixes | `id8`, `id4`: first 8 or 4 bytes of the event id. `pk8`, `pk4`: first 8 or 4 bytes of the pubkey. A prefix only locates a row; the full id in `events` decides every answer. |
| `created_at` | `UInt64`. A relay can send any value up to 2^64 − 1, and it must enter without error. |
| `ins` | The insert day: days since 1970-01-01, UTC, `UInt16` (enough until 2149). It is the only time axis that moves forward. |
| `mon(created_at)` | The month as `YYYYMM`, with two overflow values: `0` before 2020-01-01 (1577836800), `1` from 2040-01-01 (2208988800). Written in DDL as `multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(least(created_at, 4294967295))))`. |
| `cls(kind)` | `1` for class 1 kinds (encrypted or opaque content), else `0`. Written in DDL as `kind IN (4, 334, 445, 1000, 1059, 30078, 31234)`. See [#class-1](#class-1). |
| `day(created_at)` | `toDate(toDateTime(least(created_at, 4294967295)))`. |
| Times of arrival | `DateTime64(3)`, UTC, milliseconds. |
| Codecs | Every column of a large table names its codec. The server default (LZ4) is used only on small tables. |
| Storage policies | `record` (fsync, the redundant pool in production) and `derived` (no fsync). On a one-disk install both policies point to the same disk. |

Release: v0.1

Decides: —

<a id="tables"></a>
## The tables at a glance

| Table | Engine | Family | One row is | Rows per event | Bytes per event | Release |
|---|---|---|---|---|---|---|
| `events` | ClickHouse | record | a signed event at the level of its kind | 1 | 447.1 (measured, corpus) | v0.1 |
| `sightings` | ClickHouse | record | relay R served or announced event E; first time | 9.69 (measured, corpus, aliases merged) | 52.1 (measured) | v0.1 |
| `sessions` | ClickHouse | record | one request to one relay: method, access, window, outcome | ≪ 1 | 15 in total with the next two (estimate) | v0.1 |
| `transitions` | ClickHouse | record | relay R stopped (`gone`) or resumed (`back`) serving E | ≪ 1 | in the 15 above | v0.4 |
| `relays`, `hosts` | ClickHouse | record | copy of a registry row | — | — | v0.1, v0.3 |
| `relay_state_log` | ClickHouse, PostgreSQL | record | one change of state or health of a relay | — | — | v0.3 |
| `config_log`, `prune_log`, `imports` | ClickHouse | record | a collect start or reload; a prune; an import | — | — | v0.1, v0.4, v0.3 |
| `rounds`, `checks`, `docs`, `certs`, `ip_info`, `alias_tests` | ClickHouse | record | census facts ([#census-tables](#census-tables)) | — | — | v0.4 |
| `id_index` | ClickHouse | derived | id prefix → key of `events` | 1 | 16.3 (measured) | v0.1 |
| `tags` | ClickHouse | derived | one single-letter tag → key of `events` | 2.86 (measured) | 37 (measured) | v0.1 |
| `by_time`, `by_author` | ClickHouse | derived | feed locators | 1 each | 11.2, 11.3 (measured) | v0.3 |
| `relay_latest`, `relay_health_day` | ClickHouse | derived | latest check per relay and type; health per relay and day | — | — | v0.4 |
| statistics tables | ClickHouse | derived | see [statistics.md](statistics.md) | — | 31 (v0.3 set with locators), 32 (v0.4 set) (measured) | v0.3, v0.4 |
| `derived_state` | ClickHouse | derived | a copy of the checkpoint of one derived table, for SQL readers ([statistics.md#checkpoint](statistics.md#checkpoint)) | — | — | v0.3 |
| `host`, `endpoint`, `relay`, `candidate` | PostgreSQL | coordination | a host name; a scheme and port of a host; a relay URL with its state; a URL waiting for validation | — | — | `host` and `relay` v0.1; `endpoint` and `candidate` v0.3 |
| `cursor`, `batch` | PostgreSQL | coordination | where one stream got to; one acknowledged epoch | — | — | v0.1 |
| `wanted` | PostgreSQL | coordination | a NIP-77 id whose body is missing | transient | — | v0.2 |
| `job`, `derived`, `marked_day`, `level_raise` | PostgreSQL | coordination | a job; a checkpoint of a derived table; an insert day to rebuild; a derived table to rebuild after a level raise ([statistics.md#level-raise](statistics.md#level-raise)) | — | — | v0.1, v0.3, v0.2, v0.3 |
| `outbox`, `outbox_send`, `probe_key` | PostgreSQL | coordination | a signed event to publish; its delivery to one relay; the write-probe key | — | — | v0.4 |
| `governor`, `relay_status` | PostgreSQL | coordination | the flow state of collect; the socket and flow state of one relay | 1 row; 1 per relay | — | v0.2 |

Release: v0.1

Decides: —

<a id="events"></a>
## events: the signed events

One row is one Nostr event. Its id was recomputed and its signature verified at intake ([collect.md#verification](collect.md#verification)). The row is kept at the storage level of its kind ([#levels](#levels)). After a merge, one row per id stays: the richest level, and at equal level the earliest insert.

```sql
CREATE TABLE bigbrotr.events (
  kind        UInt16               CODEC(ZSTD(3)),
  pubkey      FixedString(32)      CODEC(ZSTD(3)),
  created_at  UInt64               CODEC(Delta, ZSTD(3)),
  id          FixedString(32)      CODEC(NONE),      -- sha256: does not compress
  sig         FixedString(64)      CODEC(ZSTD(1)),   -- zeros at meta
  tags        Array(Array(String)) CODEC(ZSTD(6)),   -- [] at meta
  content     String               CODEC(ZSTD(6)),   -- '' at lean and meta
  content_len UInt32               CODEC(ZSTD(3)),   -- bytes of content as received, at every level
  level       Enum8('meta' = 1, 'lean' = 2, 'full' = 3) CODEC(ZSTD(1)),
  ins         UInt16               CODEC(ZSTD(3)),   -- insert day of the first body row of this id
  ver         UInt32 MATERIALIZED 65536 * toUInt8(level) + (65535 - ins) CODEC(ZSTD(1)),
  INDEX ins_mm ins TYPE minmax GRANULARITY 1
) ENGINE = ReplacingMergeTree(ver)
PARTITION BY (kind IN (4, 334, 445, 1000, 1059, 30078, 31234),
              multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                      toYYYYMM(toDateTime(least(created_at, 4294967295)))))
ORDER BY (kind, pubkey, created_at, id)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1,
         min_free_disk_ratio_to_perform_insert = 0.15, storage_policy = 'record';
```

| Column | Why this way |
|---|---|
| `kind` | First in the key: a scan by kind and month is contiguous (the main research read). |
| `pubkey` | Binary, 32 bytes. Inside a kind, the rows of one author are adjacent: profile, follows and timeline per kind read one range. |
| `created_at` | 64 bits, so any signed value enters. `Delta` because it grows inside an author. |
| `id` | The full id is the event key. There is no sequence number. |
| `sig` | Kept at `full` and `lean`. Zeros at `meta`: `ZSTD(1)` makes them almost free and costs nothing on real signatures. |
| `tags` | The exact NIP-01 form, so the id can be computed again from the fields. |
| `content` | The heaviest column. |
| `content_len` | Byte statistics per kind stay exact at every level. |
| `level` | The storage level of the row. Surfaces show it under the same name. |
| `ins` | Rebuilds, statistics and exports select by `ins`, never by `created_at`. |
| `ver` | Computed, never written. It decides which row survives a merge. |

**The version rule.** `ver = 65536 × level + (65535 − ins)`, with `meta = 1`, `lean = 2`, `full = 3`. The richest level always wins. At equal level the earliest insert wins. Example: `ins` 20796 is 2026-12-09. A `full` row inserted on day 20830 replaces a `lean` row of day 20796 (241,313 > 175,811). Of two `full` rows of days 20796 and 20830, the earlier stays (241,347 > 241,313). Measured on bucket 00: after a second insert of all events with a later `ins` and `OPTIMIZE FINAL`, all 10,466,541 rows kept the first `ins`.

**`ins` of a raised level.** A body row for an id that is already stored carries the `ins` of the stored id, not today. The writer has it: the dedupe map entry, or the fallback read that finds the stored id (on the `sightings` key, or on `id_index` and `events` when provenance is off), gives the first `ins` ([collect.md#dedupe-map](collect.md#dedupe-map)). So `events.ins` is always the insert day of the first body of the id, after any merge. Why: the statistics job decides "new event" by `events.ins` ([statistics.md#new](statistics.md#new)); a raised level with a new `ins` would count the event a second time after a merge.

**Key.** `(kind, pubkey, created_at, id)`. Measured on bucket 00: 472.5 B per event, 7.0% smaller than the time order `(created_at, id)` at 507.8 B. Reads by id go through `id_index` ([#locators](#locators)); feeds by time and by author through `by_time` and `by_author`.

**Granularity.** 1,024 rows per granule: a lookup reads fewer useless bytes than with 8,192.

**Replaceable and addressable events.** Every version is kept. The current version is chosen at read time ([#current-state](#current-state)).

Release: v0.1 (table); the key, partition, types, codecs and the version rule freeze at v0.2.

Decides: C-DATA-2, C-DATA-3, R-16

<a id="levels"></a>
## Storage levels on disk

The installer sets a level per kind in `bigbrotr.toml` ([config.md#levels](config.md#levels)). The level is a filter at write time. The id and the signature are always checked on the whole event before the level removes anything.

| Level | `content` | `tags` | `sig` | Rows in `tags`, `sightings` | Bytes per event in `events` |
|---|---|---|---|---|---|
| `full` | kept | kept | kept | yes, yes | 447.1 (measured, corpus) |
| `lean` | `''` | kept | kept | yes, yes | about 169 (estimate: 447.1 measured minus the 278.4 of `content`) |
| `meta` | `''` | `[]` | zeros | no, yes | about 42 (estimate: id 31.9 + pubkey 7.1 + created_at 2.2 + small columns 0.7) |
| `skip` | not written | — | — | no, no | 0; the session counts the event (`skipped` in `sessions.rejected`) |

Ephemeral kinds (20000 to 29999) are always `skip`.

Why `lean` keeps the signature: if the content comes back later from another source, the id and the signature can be checked without trust. The signature is not stored a second time anywhere: the dedupe map in RAM keeps only its fingerprint, the first 8 bytes of SHA-256 over the 64 signature bytes, so a later copy with another signature gets a full check ([collect.md#dedupe-map](collect.md#dedupe-map), [collect.md#verification](collect.md#verification)).

What a level change does to stored rows:

- A raised level takes effect at the next copy or audit of the event: the richer row replaces the poorer one by the version rule, with the stored `ins`. Nothing is deleted. A raise from `meta` marks the derived tables that read tags from new events for a rebuild, in `level_raise` ([statistics.md#level-raise](statistics.md#level-raise)).
- A lowered level changes only new rows. Old rows stay until `bigbrotr prune` removes them ([#prune](#prune)).

Release: v0.1

Decides: R-10, R-12, R-44 (signature at `meta`)

<a id="class-1"></a>
## Class 1 kinds

Class 1 is the kinds whose content is encrypted or opaque and that hold at least 0.5% of the content bytes. Measured on the corpus (90.3 GB of raw content):

| Kind | What | Share of content bytes | Events |
|---|---|---|---|
| 1059 | NIP-59 gift wrap (encrypted) | 36.86% | 8,602,921 |
| 30078 | NIP-78 application data (opaque) | 8.11% | 1,471,090 |
| 4 | NIP-04 direct message (encrypted) | 5.47% | 6,140,218 |
| 1000 | binary arrays (opaque) | 3.93% | 2,751,980 |
| 334 | chunked base64 data (opaque) | 3.84% | 63,858 |
| 31234 | NIP-37 draft wrap (encrypted) | 0.61% | 1,128,992 |
| 445 | MLS group message (encrypted) | 0.51% | 417,097 |
| **Class 1 total** | | **59.33%** | 20,576,156 (12.3%) |

Text kinds with large content stay class 0 (kind 1: 15.02%; DVM results 6300 and 6314: 5.83% and 1.41%).

The class is the first element of the `events` partition. So whole class 1 partitions can move to a slower volume with `MOVE PARTITION ... TO VOLUME`, without a rewrite, and a scan of class 0 kinds never reads class 1 bytes. The move job itself is a later row (trigger: a user with a second disk class asks).

Release: v0.2 (the list freezes with the partition expression)

Decides: study A (class 1 list)

<a id="sightings"></a>
## sightings: who had what, and since when

One row means: relay R returned bytes whose recomputed id is E (`live`, `req`), or announced E in a NIP-77 set (`neg`), or an import says so (`import`). `first_seen` is the first time, in milliseconds. A sighting is written only after its body is in `events`.

```sql
CREATE TABLE bigbrotr.sightings (
  created_at UInt64          CODEC(Delta, ZSTD(3)),
  id         FixedString(32) CODEC(ZSTD(3)),        -- the rows of one id are adjacent: it compresses
  relay      UInt32          CODEC(Delta, ZSTD(3)), -- registry id; never an alias
  method     Enum8('live' = 1, 'req' = 2, 'neg' = 3, 'import' = 4,
                   'live_auth' = 5, 'req_auth' = 6, 'neg_auth' = 7) CODEC(ZSTD(1)),
  first_seen SimpleAggregateFunction(min, DateTime64(3)) CODEC(ZSTD(3)),
  ins        SimpleAggregateFunction(min, UInt16)        CODEC(ZSTD(1)),
  kind       SimpleAggregateFunction(any, UInt16)        CODEC(ZSTD(1)),
  INDEX ins_mm ins TYPE minmax GRANULARITY 1
) ENGINE = AggregatingMergeTree
PARTITION BY multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (created_at, id, relay, method)
PRIMARY KEY (created_at, id)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1,
         min_free_disk_ratio_to_perform_insert = 0.15, storage_policy = 'record';
```

| Column | Why this way |
|---|---|
| `created_at`, `id` | First in the key. A month or a NIP-77 window is one contiguous range; "which relays had E" reads one granule. |
| `relay` | Registry number, 4 bytes, never reused, even after a restore. An alias address never appears here: its sightings go to the relay it copies ([census.md#relay-identity](census.md#relay-identity)). |
| `method` | The evidence class, in the key, so the first time of each class stays. `live`: arrived on a live subscription. `req`: served on request. `neg`: only announced in a NIP-77 set; it means "announced", not "served" ([collect.md#nip77](collect.md#nip77)). `import`: from an imported archive or dump ([#import](#import)). The three `*_auth` values are the same classes seen after NIP-42 AUTH; they are reserved now and used only when AUTH to relays is on ([collect.md#auth](collect.md#auth)). |
| `first_seen` | The merge keeps the minimum. Milliseconds keep the order between relays; seconds would turn half of the comparisons into ties. |
| `ins` | The merge keeps the minimum: the insert day of the first row of this key. |
| `kind` | Copied from the event, so counts per kind and relay need no join. |

**One time per sighting.** A sighting keeps one time: the first time on that relay, with its method. There is no "last seen" column. A last time would change at every pass and rewrite the table. "Is it still there?" is answered by `sessions` (which relay and window was checked, with what result) and `transitions` (`gone`, `back`) ([#presence](#presence)).

**Repeats.** A copy from the same relay on a later day is the same key. It is not a new sighting: the merge keeps the earliest `first_seen` and `ins`, and the statistics job does not count it ([statistics.md#new](statistics.md#new)). Measured on bucket 00: three full copies of all sightings, then `OPTIMIZE FINAL` per partition: 241,554,259 rows, the original count; 100,000 of 100,000 sample keys kept the earliest `first_seen` and `ins`.

**No other provenance form.** One row per sighting is the record. There is no bitmap, no array of relays per event, no copy ordered by relay, no projection by relay. Measured on bucket 00, bytes per sighting: arrays per event 2.89, set union 1.91, bitmaps 0.53 plus an ordinal map, a copy ordered by relay 30.6, a projection by relay +35.4. The row table loses nothing and keeps the earliest time per class. The relay questions are answered by the per-relay statistics tables ([statistics.md](statistics.md)). Bitmaps stay a reserved row; the trigger: a question that needs set operations on many relays at once.

**No author column.** `pk8` in `sightings` costs 0.475 B per row (measured, month 2026-03), but the author is not in the key, so "relays of an author" would still scan a month. The table `author_relay` answers it by key ([statistics.md#author-relay](statistics.md#author-relay)).

**Provenance `off`.** No sighting row is written and no relay link is kept ([config.md#provenance](config.md#provenance)). Provenance can be turned off and on again; `config_log` records each period. A period without provenance reads "not recorded", never "zero relays" ([#views](#views)). Without sightings, a NIP-77 session compares the relay's set against the global id set from `events` for the window (no per-relay local set), and the dedupe map loads its windows from `events` and `id_index` ([collect.md#dedupe-map](collect.md#dedupe-map)).

Bytes per row (measured): 3.00 B per URL sighting on the whole corpus; 5.38 B per sighting after the alias merge (fewer rows per event, so the id repeats less). The `id` column costs 3.4 B of the 5.38. The corpus `first_seen` is a crawl time in whole seconds; live times in milliseconds will cost about 1.25 B more per row (estimate).

Release: v0.1; the key, partition, types, codecs and the values of `method` freeze at v0.2.

Decides: C-DATA-6, C-DATA-7, C-DATA-8, C-DATA-9, R-04, R-05, R-11, R-15, R-17, R-22

<a id="sessions"></a>
## sessions: the proof of coverage

"We do not have it" and "we did not ask" are two answers. `sessions` is the only proof of coverage: what was asked of which relay, with which filter, over which window, and how it ended. One row is written at open with `ended = 0` (1970-01-01); the final row has the close time in `ended`, so it replaces the open row in the merge.

```sql
CREATE TABLE bigbrotr.sessions (
  id      UInt64,                                   -- PostgreSQL sequence session_id, never reused
  relay   UInt32,
  access  Enum8('anon' = 1, 'auth' = 2),
  method  Enum8('live' = 1, 'req' = 2, 'neg' = 3),
  filter  String CODEC(ZSTD(3)),                    -- the filter as JSON, with the kinds the config skips
  t_from  UInt64,                                   -- created_at window, req and neg
  t_to    UInt64,
  started DateTime64(3),                            -- arrival window, live
  ended   DateTime64(3),
  found   UInt64,                                   -- copies or ids found
  missing UInt64,                                   -- ids announced and never served
  bytes    UInt64,                                  -- bytes received in the session
  messages UInt64,                                  -- relay messages received
  pages    UInt32,                                  -- REQ pages or NEG-MSG rounds
  rejected Map(LowCardinality(String), UInt32),     -- copies not stored, by reason: reject reasons, skipped, out_of_filter
  unserved Array(FixedString(32)) CODEC(ZSTD(3)),   -- up to 100 ids announced and never served (neg)
  tls     Enum8('none' = 0, 'verified' = 1),        -- ws, or wss with a valid chain
  status  Enum8('open' = 0, 'ok' = 1, 'interrupted' = 2, 'saturated' = 3, 'refused_auth' = 4,
                'refused_size' = 5, 'refused_age' = 6, 'rate_limited' = 7, 'violation' = 8,
                'budget' = 9)
) ENGINE = ReplacingMergeTree(ended)
ORDER BY (relay, method, id)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';
```

| `status` | What happened | Does it cover the window? |
|---|---|---|
| `open` | In progress (the row written at open) | not yet |
| `ok` | `req`: the last page was empty. `neg`: `missing = 0`. `live`: closed cleanly | all of it |
| `interrupted` | Socket dropped, crash, generic `CLOSED`, announced ids never served | up to the point reached |
| `saturated` | More events in one second than the page limit, even split by kind | all except that second |
| `refused_auth` | `CLOSED` with `auth-required` or `restricted` | no |
| `refused_size` | NIP-77 refused for too many results even at the smallest window | no |
| `refused_age` | NIP-77 refused for the age of the window | no |
| `rate_limited` | `CLOSED` with `rate-limited` | up to the point reached |
| `violation` | Events outside the filter above 1% of a page, more than 1% bad ids or signatures, or the NIP-77 sample of 20 announced ids not served | no |
| `budget` | Stopped by the governor | up to the point reached |

"Up to the point reached": the walk goes from newest to oldest, so at close the final row writes `t_from` = the oldest `created_at` covered by a complete page. A `neg` session is all or nothing: if it stops before the end or ends with `missing > 0`, the final row sets `t_from = t_to` and covers nothing ([collect.md#sessions](collect.md#sessions)). A final row with status `refused_auth`, `refused_size`, `refused_age` or `violation` also sets `t_from = t_to`, so the written window is always exactly what the session covers. The keys of `rejected` are the closed list of reject reasons of [collect.md#verification](collect.md#verification), plus `skipped` (a kind at level `skip`) and `out_of_filter`. A certificate error is a connection failure, so no session exists over an invalid certificate ([collect.md#dial-guard](collect.md#dial-guard)); the certificate facts are in the census `ssl` check ([census.md#checks](census.md#checks)). After an unclean stop, `collect` closes the open sessions as `interrupted` at the watermark W ([flow.md#epoch](flow.md#epoch)).

Release: v0.1; the meaning of the columns and status values freezes at v0.2.

Decides: R-17, R-22, R-44 (no `tls = unverified`)

<a id="transitions"></a>
## transitions: gone and back

One row: at time `at`, during session `session`, relay `relay` stopped serving event E (`gone`) or serves it again (`back`). Written by the history audit. The NIP-77 local set of a relay leaves out its `gone` ids, so the next audit sees a return.

```sql
CREATE TABLE bigbrotr.transitions (
  created_at UInt64                        CODEC(Delta, ZSTD(3)),
  id         FixedString(32)               CODEC(ZSTD(3)),
  relay      UInt32                        CODEC(ZSTD(3)),
  at         DateTime64(3)                 CODEC(ZSTD(3)),
  state      Enum8('gone' = 1, 'back' = 2) CODEC(ZSTD(3)),
  session    UInt64                        CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
PARTITION BY multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (created_at, id, relay, at)       -- same head as sightings: read together
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';
```

The oldest event observed on a relay does not prove when the relay started to serve it, and a `gone` does not prove when it stopped. Both are bounds.

Release: v0.4 (table created at v0.1, written from the audit at v0.4)

Decides: —

<a id="presence"></a>
## The presence rule

For a pair (E, R) and an instant T there are four answers, never two:

| Answer | Rule |
|---|---|
| `served` | A sighting of E on R with method `live`, `req` or `import` and `first_seen ≤ T`, and the latest transition of (E, R) at or before T is not `gone`. |
| `announced` | Only `neg` sightings with `first_seen ≤ T`, and no `gone` after them. |
| `absent` | The latest transition at or before T is `gone`; or a closed session on R (any status but `open`: its written window `[t_from, t_to)` is exactly what it covers, [collect.md#sessions](collect.md#sessions)), method `req` or `neg`, a written window that covers `created_at(E)` outside a `saturated` second, `ended ≤ T`, the kind of E not skipped in its filter, and no sighting of E on R before `ended`. |
| `unknown` | Anything else. Unknown is not zero. |

Absence holds for one access class only. An anonymous session never proves absence of an encrypted kind (class 1 kinds 4, 1059, 445, 31234), because relays serve them only to the authenticated recipient.

Release: v0.3 (`absent` from transitions at v0.4)

Decides: —

<a id="relays"></a>
## relays and hosts: identity copies

The identity lives in PostgreSQL ([#postgresql](#postgresql)). ClickHouse keeps copies for joins. The writer inserts the copy of a new relay or host, synchronously, before the first row that cites it. An id is never reused, not even after a restore: `reconcile` moves the sequences above the highest id in ClickHouse.

```sql
CREATE TABLE bigbrotr.relays (
  id           UInt32,
  url          String,                     -- canonical URL with its path
  network      Enum8('clearnet' = 1, 'tor' = 2, 'i2p' = 3, 'loki' = 4, 'import' = 5),
  host         UInt32,                     -- 0 for import pseudo relays
  norm_version UInt8,                      -- version of the URL rules
  secret_path  UInt8,                      -- 1: the URL holds a secret path; never published
  discovered_at     DateTime64(3),         -- copies of the registry discovery columns
  discovered_source LowCardinality(String)
) ENGINE = ReplacingMergeTree ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

CREATE TABLE bigbrotr.hosts (
  id      UInt32,
  name    String,                          -- lower case, IDN in punycode
  network Enum8('clearnet' = 1, 'tor' = 2, 'i2p' = 3, 'loki' = 4)
) ENGINE = ReplacingMergeTree ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

-- Copy of the PostgreSQL relay_state_log: one row per change of state or health
CREATE TABLE bigbrotr.relay_state_log (
  relay      UInt32,
  at         DateTime64(3),
  from_state Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4),
  to_state   Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4),
  health     Enum8('' = 0, 'up' = 1, 'flaky' = 2, 'down' = 3, 'unknown' = 4),  -- after the change
  alias_of   UInt32,                       -- 0 unless to_state = 'alias'
  reason     LowCardinality(String),       -- e.g. 'validated', 'alias-test', 'down-7d', 'relay-block'
  round      UInt32                        -- 0 when not from a census round
) ENGINE = MergeTree ORDER BY (relay, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';
```

A relay is a canonical URL with its path, so two addresses on one host can be two relays. An alias is a `relay` row with `state = 'alias'`: an address proved to be a copy of another relay on the same scheme, host and port. It keeps its registry row, but it is never connected, never measured and never has sightings. A candidate is not a relay: it lives in the PostgreSQL table `candidate` and has no relay id ([#postgresql](#postgresql)). The URL rules, the alias test and the life cycle are in [census.md](census.md). `relay_state_log` keeps every change with its date, so an analysis can split at the moment an address became an alias or a relay again. The census writes the PostgreSQL row in the transaction of the change and the ClickHouse copy after it; `reconcile` copies missing rows. A `relay` row lost in PostgreSQL is rebuilt from `relays` (identity and discovery columns) and the latest `relay_state_log` row (state, health, `alias_of`, `state_at`). Why the discovery columns are in the copy: they are census facts that no job can compute again, and only ClickHouse is the record.

Release: `relays` v0.1; `hosts` v0.3; `relay_state_log` v0.3 (states), v0.4 (health). The URL rules freeze at v0.3 ([census.md#url-rules](census.md#url-rules)).

Decides: R-30

<a id="small-record"></a>
## Small record tables

```sql
-- One row per collect start or configuration reload
CREATE TABLE bigbrotr.config_log (
  at          DateTime64(3),
  config_hash FixedString(32),             -- sha256 of the normalized [collect] table
  provenance  Enum8('all' = 1, 'off' = 2),
  levels      String CODEC(ZSTD(3))        -- the effective level per kind rule, as JSON
) ENGINE = MergeTree ORDER BY at
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

-- One row per prune action
CREATE TABLE bigbrotr.prune_log (
  at         DateTime64(3),
  what       Enum8('months' = 1, 'provenance' = 2, 'kind' = 3, 'author' = 4, 'id' = 5),
  arg        String,                       -- months, kind list, pubkey or id list, as JSON
  tables     Array(LowCardinality(String)),
  rows       UInt64
) ENGINE = MergeTree ORDER BY at
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

-- One row per import run
CREATE TABLE bigbrotr.imports (
  id        UInt64,                        -- the PostgreSQL job id of the import run (job name import:<id>)
  source    String,                        -- e.g. 'python-6.6.9', 'jsonl:v0l-2026-03'
  format    Enum8('python' = 1, 'jsonl' = 2, 'export' = 3),
  relay     UInt32,                        -- pseudo relay of the source; 0 if sightings use real relays
  alias_map String,                        -- version of the alias map used, '' if none
  started   DateTime64(3),
  ended     DateTime64(3),
  events    UInt64,
  sightings UInt64
) ENGINE = ReplacingMergeTree(ended) ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';
```

`config_log` lets every surface tell "this kind was `skip`" or "provenance was off" from "nothing was there". `prune_log` lets `doctor` and the views tell pruned months from missing data.

Release: `config_log` v0.1; `imports` v0.3; `prune_log` v0.4

Decides: R-15

<a id="census-tables"></a>
## Census record tables

The census measures each fact at its own level: DNS and TLS once per host, network and location once per address, open, read, write, NIP-11 and HTTP once per relay. One row per check per subject per round, with a status and a reason from a closed list. Documents, certificates and address data are stored once by content. The census logic is in [census.md](census.md); what is published is in [nip66.md](nip66.md).

```sql
CREATE TABLE bigbrotr.rounds (
  round    UInt32,
  monitor  UInt16,                              -- vantage id of this census: 1 (one census per database)
  started  DateTime64(3),
  finished DateTime64(3),
  canary   Enum8('ok' = 1, 'fail' = 2),
  status   Enum8('ok' = 1, 'unknown' = 2),      -- unknown: the canary failed; nothing is relay evidence
  subjects UInt32
) ENGINE = MergeTree ORDER BY round
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

CREATE TABLE bigbrotr.checks (
  type   Enum8('open' = 1, 'read' = 2, 'write' = 3, 'nip11' = 4, 'http' = 5,
               'dns' = 6, 'ssl' = 7, 'net' = 8, 'geo' = 9, 'stored' = 10, 'retained' = 11),
  host   UInt32,                                 -- always set
  relay  UInt32,                                 -- 0 for host and address checks (dns, ssl, net, geo)
  at     DateTime64(3),                          -- start of the check
  port   UInt16,                                 -- ssl: the port of the handshake; 0 otherwise
  round  UInt32,
  monitor UInt16,                                -- vantage id of this census
  method UInt8,                                  -- version of the check definition
  status Enum8('ok' = 1, 'fail' = 2, 'skip' = 3, 'unknown' = 4),
  reason Enum8('' = 0, 'timeout' = 1, 'dns' = 2, 'refused' = 3, 'unreachable' = 4, 'tls' = 5,
               'http' = 6, 'protocol' = 7, 'auth-required' = 8, 'payment-required' = 9, 'pow' = 10,
               'restricted' = 11, 'blocked' = 12, 'rate-limited' = 13, 'invalid' = 14,
               'duplicate' = 15, 'error' = 16, 'disabled' = 17, 'not-applicable' = 18,
               'no-database' = 19, 'dependency' = 20, 'monitor' = 21, 'missing' = 22,
               'replaced' = 23, 'after-auth' = 24, 'blocked-address' = 25, 'mute' = 26),
  reason_text LowCardinality(String),            -- raw text, URL and IP replaced, at most 200 chars
  http_status Nullable(UInt16),
  ms          Nullable(UInt32),                  -- open: handshake; read: REQ to first EVENT or EOSE;
                                                 -- write: EVENT to OK; nip11: GET; dns; ssl: handshake
  family      Nullable(Enum8('v4' = 4, 'v6' = 6)),
  ip          Nullable(IPv6),                    -- address used (v4 mapped)
  events      Nullable(UInt8),                   -- read: events before EOSE (0 = empty relay, still ok)
  doc         Nullable(FixedString(32)),         -- nip11: sha256 of the raw body -> docs
  doc_norm    Nullable(FixedString(32)),         -- nip11: hash without volatile fields (change detection)
  server      LowCardinality(Nullable(String)),  -- http: Server header, at most 64 chars
  a           Array(IPv4),                       -- dns, sorted
  aaaa        Array(IPv6),
  cname       Nullable(String),
  ns          Array(String),
  ptr         Nullable(String),
  cert        Nullable(FixedString(32)),         -- ssl: fingerprint -> certs
  verify      Enum8('' = 0, 'ok' = 1, 'expired' = 2, 'not-yet-valid' = 3, 'hostname' = 4,
                    'untrusted' = 5, 'self-signed' = 6, 'incomplete-chain' = 7, 'revoked' = 8,
                    'error' = 9),
  tls_version LowCardinality(Nullable(String)),
  ip_edition  LowCardinality(Nullable(String)),  -- net, geo: edition of the address database -> ip_info
  probe_event Nullable(FixedString(32)),         -- write, stored, retained: id of the probe event
  probe_slot  Enum8('' = 0, 'h' = 1, 'd' = 2),
  probe_age_s Nullable(UInt32)                   -- retained: age of the previous probe event
) ENGINE = MergeTree
PARTITION BY toYYYYMM(at)
ORDER BY (type, host, relay, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

CREATE TABLE bigbrotr.docs (                     -- NIP-11 documents, global by content
  sha256   FixedString(32),
  body     String CODEC(ZSTD(9)),
  first_at DateTime64(3)
) ENGINE = ReplacingMergeTree ORDER BY sha256
SETTINGS storage_policy = 'record';

CREATE TABLE bigbrotr.certs (
  fingerprint FixedString(32),
  der         String CODEC(ZSTD(9)),
  subject_cn  String,
  san         Array(String),
  issuer_org  LowCardinality(String),
  issuer_cn   String,
  not_before  DateTime,
  not_after   DateTime,
  key_type    LowCardinality(String)
) ENGINE = ReplacingMergeTree ORDER BY fingerprint
SETTINGS storage_policy = 'record';

CREATE TABLE bigbrotr.ip_info (
  ip          IPv6,
  edition     LowCardinality(String),
  asn         Nullable(UInt32),
  as_org      LowCardinality(String),
  prefix      String,
  country     FixedString(2),
  lat         Nullable(Float32),
  lon         Nullable(Float32),
  accuracy_km Nullable(UInt16)
) ENGINE = ReplacingMergeTree ORDER BY (ip, edition)
SETTINGS storage_policy = 'record';

CREATE TABLE bigbrotr.alias_tests (
  relay       UInt32,                            -- the tested address: relay id, or 0 for a candidate
  url         String,                            -- the tested address
  reference   UInt32,                            -- the relay it is compared with
  at          DateTime64(3),
  method      LowCardinality(String),            -- 'live-v1', 'corpus-v1'
  step        Enum8('random-path' = 1, 'document' = 2, 'content' = 3, 'negentropy' = 4, 'corpus' = 5),
  catch_all   Nullable(UInt8),                   -- step 1: the host answers on a path that cannot exist
  doc_relay   Nullable(FixedString(32)),         -- raw NIP-11 sha256 of each side
  doc_ref     Nullable(FixedString(32)),
  n_relay     UInt16,                            -- events returned by each side
  n_ref       UInt16,
  overlap     Float32,                           -- Jaccard overlap of the id sets
  access_relay LowCardinality(String),           -- access answer of each side: '', 'auth', or the CLOSED prefix
  access_ref   LowCardinality(String),
  verdict     Enum8('alias' = 1, 'separate' = 2, 'inconclusive' = 3)
) ENGINE = MergeTree ORDER BY (reference, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';
```

Rules that the columns carry:

- `fail` and `skip` always have a `reason`. `unknown` means the round failed the canary or the monitor itself was at fault (for example no IPv6 route); such rows never count as relay evidence.
- A NULL value with `status = ok` means "ran, no such value" only where that is possible: an AAAA answer that is empty is `[]`; a failed AAAA query has `status = fail`.
- There is no boolean such as `ssl_valid`. TLS has one handshake with chain verification; `verify` is its result, and the certificate is read from the same handshake. Why: in the corpus `ssl_valid` flips on 17,153 of 18,206 relays (measured), an error of measurement.
- DNS answers are sorted and kept in typed arrays; the TTL is not stored. Why: 331,184 DNS documents in the corpus become 6,972 without the TTL (measured).
- NIP-11 change detection uses `doc_norm`, which drops `created_at_lower_limit` and `created_at_upper_limit`: 3,784 distinct documents in the corpus become 2,230 (measured).
- The write probe writes three rows per round: `retained` (the previous probe event is still there, with `probe_age_s`), `write` (the relay's answer), `stored` (read back on a second connection). `ok` carries the reason `after-auth` when the write succeeded only after NIP-42 AUTH with the probe key ([census.md#write-probe](census.md#write-probe)).
- The key starts with `type`, the order of [census.md#check-result](census.md#check-result): the derived tables and publication read one check type over all relays of a round. The history of one relay reads one range per type.
- An alias test row is written for each run; the registry keeps only the latest verdict (`alias_method`, `alias_at`) ([#postgresql](#postgresql)). Tests of candidates have `relay = 0` and the `url`.

Size: per round, 5 rows per relay (open, read, write, nip11, http) plus 2 per host (dns, ssl); `net` and `geo` rows point to `ip_info`. With the probe on, 2 more rows per probed relay. Not measured in this DDL.

Release: v0.4

Decides: C-DATA-12, R-32, R-33, R-36

<a id="locators"></a>
## Locators: id_index, tags, by_time, by_author

The locators do not hold events. They hold the coordinates to find an event in `events`: `kind`, a pubkey prefix and `created_at` give a narrow range of the `events` key, and the full id decides. They live on the `derived` policy without fsync and are rebuilt by `INSERT ... SELECT` from `events`.

```sql
CREATE TABLE bigbrotr.id_index (
  id8        FixedString(8) CODEC(ZSTD(3)),
  created_at UInt64         CODEC(ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
ORDER BY (id8, created_at, kind, pk4)
SETTINGS index_granularity = 256, storage_policy = 'derived';

CREATE TABLE bigbrotr.tags (                     -- single-letter tags only (NIP-01)
  name       FixedString(1) CODEC(ZSTD(3)),
  value      String         CODEC(ZSTD(3)),
  created_at UInt64         CODEC(ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3)),
  id4        FixedString(4) CODEC(ZSTD(3)),
  ins        UInt16         CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
ORDER BY (name, value, created_at, kind, pk4, id4)
SETTINGS storage_policy = 'derived';

CREATE TABLE bigbrotr.by_time (                  -- feed of a kind, newest first
  kind       UInt16         CODEC(ZSTD(3)),
  created_at UInt64         CODEC(Delta, ZSTD(3)),
  id8        FixedString(8) CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
ORDER BY (kind, created_at, id8, pk4)
SETTINGS index_granularity = 1024, storage_policy = 'derived';

CREATE TABLE bigbrotr.by_author (                -- everything of an author, newest first
  pk8        FixedString(8) CODEC(ZSTD(3)),
  created_at UInt64         CODEC(Delta, ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  id8        FixedString(8) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
ORDER BY (pk8, created_at, kind, id8)
SETTINGS index_granularity = 1024, storage_policy = 'derived';
```

| Locator | Bytes (measured, corpus) | Rebuild from `events` (measured, corpus) | Read (measured, corpus) | Without it |
|---|---|---|---|---|
| `id_index` | 2.72 GB, 16.3 B/event | 10.4 s | event by id, p95 20.5 ms cold, 8.7 ms warm (bucket 00) | — |
| `tags` | 6.26 GB, 479 M rows, 37 B/event | 80.7 s | latest 100 of one value: 2–3 ms warm, 14–49 ms cold | — |
| `by_time` | 1.87 GB, 11.2 B/event | 4.7 s + 24.4 s OPTIMIZE | latest 100 of kind 1, 7 or 9735: 2–3 ms | 21–116 ms, a scan of the kind (4 threads) |
| `by_author` | 1.89 GB, 11.3 B/event | 5.8 s + 25.3 s OPTIMIZE | latest 100 of an author with bodies: 4–7 ms | 52–88 ms direct; 27–37 ms through `author_kind` |

Rules:

- **Written in the chain.** All four are written in the parallel step of the write chain, for every body row of the epoch, a richer row of a stored id (a level raise) included, with a 2 s deadline, and skipped when the table has more than 300 parts in a partition ([flow.md#epoch](flow.md#epoch)). A skipped insert marks its insert day in `marked_day`; `maintain` rebuilds that day from `events` with `ins = d`. While a mark is open, an id not found in `id_index` answers "index incomplete", never "not found". Why in the chain and not in the daily job: a feed must show the last minutes, and the direct feed read is the one that slows the writer under load (R-27).
- **Levels.** `tags` has no rows for `meta` events (their tags are `[]`). The other three cover every level.
- **`tags` holds single-letter tags only.** Multi-letter tags (`expiration`, `client`, `bolt11`) are read from the body. The third element of a tag (NIP-10 marker, relay hint) stays in the body: a thread is a multi-hop read anyway.
- **Prefix collisions.** A prefix only narrows the range. `pk4` collides (about 11,600 pairs at 10 M authors, estimate), so the full pubkey and id in `events` decide.

Release: `id_index`, `tags` v0.1; `by_time`, `by_author` v0.3. Locators are not frozen: a change is a drop and a rebuild.

Decides: C-DATA-4, C-DATA-5, C-DATA-11, C-SYS-11, R-27

<a id="census-derived"></a>
## Census derived tables

```sql
-- Latest check per relay (or host) and type, with the health word of the relay
CREATE TABLE bigbrotr.relay_latest (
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
  health Enum8('' = 0, 'up' = 1, 'flaky' = 2, 'down' = 3, 'unknown' = 4)
) ENGINE = ReplacingMergeTree(at)
ORDER BY (relay, host, type, port)
SETTINGS storage_policy = 'derived';

-- Health of a relay per day
CREATE TABLE bigbrotr.relay_health_day (
  relay        UInt32,
  day          Date,
  rounds       UInt16,
  open_ok      UInt16,
  read_ok      UInt16,
  write_ok     UInt16,
  open_ms_p50  Nullable(UInt32),
  read_ms_p50  Nullable(UInt32),
  state        Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4),  -- at the end of the day
  health       Enum8('' = 0, 'up' = 1, 'flaky' = 2, 'down' = 3, 'unknown' = 4),  -- at the end of the day
  doc          Nullable(FixedString(32)),                                       -- NIP-11 at the end of the day: raw sha256 -> docs
  doc_norm     Nullable(FixedString(32))                                        -- the same document without volatile fields
) ENGINE = ReplacingMergeTree
ORDER BY (relay, day)
SETTINGS storage_policy = 'derived';
```

The census writes `relay_latest` after each round. A reader that needs the other values of a check (addresses, DNS answers, `verify`, `ip_edition`, probe columns), such as the NIP-66 builder, reads the `checks` row with the same `(type, host, relay, at)` (and `port`). `maintain` writes `relay_health_day` for each UTC day of `at` that has ended, from `checks`; rounds with `status = unknown` are left out; the last day written is the `done_ins` of its `derived` row (a day number, as `ins`). Both are rebuilt from `checks`.

Release: v0.4

Decides: —

<a id="postgresql"></a>
## PostgreSQL: registry, cursors, epochs, jobs

Everything that must change together, in one transaction, and that weighs megabytes.

```sql
CREATE TABLE host (                      -- one row per host name; v0.1, so relay.host references it from the first migration
  id      integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  name    text NOT NULL UNIQUE,          -- lower case, IDN in punycode
  network text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki'))
);

CREATE TABLE endpoint (                  -- one row per (host, scheme, port): the scope of the alias test
  host         integer REFERENCES host(id),
  scheme       text NOT NULL CHECK (scheme IN ('ws', 'wss')),
  port         integer NOT NULL,
  catch_all    boolean,                  -- alias test step 1; NULL = not tested
  catch_all_at timestamptz,              -- re-tested after 30 days
  PRIMARY KEY (host, scheme, port)
);

CREATE TABLE relay (
  id                integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,  -- never reused
  url               text NOT NULL UNIQUE,      -- canonical URL with its path
  norm_version      smallint NOT NULL,
  host              integer REFERENCES host(id),   -- NULL for import pseudo relays
  network           text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki', 'import')),
  state             text NOT NULL CHECK (state IN ('active', 'dormant', 'alias', 'blocked')),
  health            text NOT NULL DEFAULT 'unknown' CHECK (health IN ('up', 'flaky', 'down', 'unknown')),
  state_at          timestamptz NOT NULL,
  alias_of          integer REFERENCES relay(id),  -- set only when state = 'alias'
  alias_method      text CHECK (alias_method IN ('live-v1', 'corpus-v1')),
  alias_at          timestamptz,
  recheck_at        timestamptz,               -- next alias test or dormant check
  secret_path       boolean NOT NULL DEFAULT false,  -- never published
  discovered_at     timestamptz NOT NULL,
  discovered_source text NOT NULL,             -- seed | event | nip66 | directory:<name> | operator | import:<source>
  discovered_from   bytea,                     -- id of the first source event; NULL for seed, operator, directory
  last_mentioned_at timestamptz
);

CREATE TABLE candidate (                 -- URLs waiting for validation; no relay id yet
  url               text PRIMARY KEY,          -- canonical URL
  network           text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki')),
  discovered_at     timestamptz NOT NULL,
  discovered_source text NOT NULL,
  discovered_from   bytea,
  last_mentioned_at timestamptz NOT NULL,
  attempts          smallint NOT NULL DEFAULT 0,
  next_attempt_at   timestamptz,
  last_reason       text,
  status            text NOT NULL CHECK (status IN ('waiting', 'expired'))
);

CREATE TABLE relay_state_log (           -- every change of state or health
  relay      integer REFERENCES relay(id),
  at         timestamptz NOT NULL,
  from_state text,
  to_state   text NOT NULL,
  health     text,
  alias_of   integer,
  reason     text NOT NULL,
  round      integer,
  PRIMARY KEY (relay, at)
);

CREATE TABLE cursor (
  relay  integer REFERENCES relay(id),
  stream text,                           -- live | history:<band> | audit
  pos    bigint,                         -- created_at reached (history) or receive time (live)
  pinned bigint,                         -- oldest receive time not yet acknowledged of a cold partition
  PRIMARY KEY (relay, stream)
);

CREATE TABLE batch (                     -- one row per acknowledged epoch: the history of W
  epoch    bigint PRIMARY KEY,
  writer   text NOT NULL,                -- collect | import:<id>
  w        timestamptz NOT NULL,         -- all rows of this writer up to w are written
  ins      integer NOT NULL,             -- insert day of the rows of this epoch
  rows     bigint NOT NULL,
  chain_ms integer NOT NULL
);

CREATE TABLE wanted (                    -- NIP-77 ids announced without a body
  id       bytea,
  relay    integer REFERENCES relay(id),
  at       timestamptz NOT NULL,
  attempts smallint NOT NULL DEFAULT 0,
  PRIMARY KEY (id, relay)
);

CREATE TABLE job (                      -- maintenance jobs and positions, e.g. 'discover:event', 'rebuild:relay_day', 'import:<id>'
  id         bigserial PRIMARY KEY,
  name       text NOT NULL,
  args       jsonb,
  state      text NOT NULL CHECK (state IN ('queued', 'running', 'done', 'failed')),
  started    timestamptz,
  ended      timestamptz,
  checkpoint jsonb
);

CREATE TABLE derived (                   -- one row per derived table: the checkpoint
  tbl      text PRIMARY KEY,
  done_ins integer NOT NULL,             -- last insert day done
  epoch    integer NOT NULL DEFAULT 1,   -- rebuild number, part of the insert tokens
  state    text NOT NULL CHECK (state IN ('ok', 'rebuilding', 'failed')),
  updated  timestamptz NOT NULL
);

CREATE TABLE marked_day (                -- an insert day whose locator rows were skipped
  tbl   text,
  ins   integer,
  since timestamptz NOT NULL,
  PRIMARY KEY (tbl, ins)
);

CREATE TABLE level_raise (               -- a derived table to rebuild after a level raise of a kind from meta
  tbl        text,                       -- 'current' or 'deletion' (statistics.md#level-raise)
  kind       integer,
  raised     timestamptz NOT NULL,       -- the config_log time of the raise
  state      text NOT NULL CHECK (state IN ('waiting', 'rebuilding', 'done')),
  late       bigint NOT NULL DEFAULT 0,  -- richer rows of the kind written after the last rebuild
  rebuilt_at timestamptz,
  PRIMARY KEY (tbl, kind)
);

CREATE TABLE outbox (                    -- signed NIP-66 events, exact bytes
  id      bytea PRIMARY KEY,             -- event id
  event   bytea NOT NULL,                -- the exact signed JSON; a retry sends the same bytes
  created timestamptz NOT NULL,
  expires timestamptz NOT NULL           -- created + max-age (28,800 s): then dropped if undelivered
);

CREATE TABLE outbox_send (               -- one row per (event, publish relay)
  event       bytea REFERENCES outbox(id) ON DELETE CASCADE,
  relay_url   text NOT NULL,
  sent_at     timestamptz,
  answer      text,                      -- last OK or CLOSED answer, or 'timeout'
  attempts    smallint NOT NULL DEFAULT 0,
  next_try_at timestamptz,               -- retries at 1, 5 and 30 min
  PRIMARY KEY (event, relay_url)
);

CREATE TABLE probe_key (                 -- public part only; the secret is in the key file
  pubkey  bytea PRIMARY KEY,
  created timestamptz NOT NULL,
  retired timestamptz
);

CREATE TABLE governor (                  -- one row, upserted every 10 s by collect
  id         smallint PRIMARY KEY CHECK (id = 1),
  at         timestamptz NOT NULL,
  credit     bigint NOT NULL,            -- history credit, bytes
  cap        bigint NOT NULL,
  epoch_ms   integer NOT NULL,
  live       text NOT NULL CHECK (live IN ('reading', 'paused')),
  bulk       text NOT NULL CHECK (bulk IN ('may_start', 'pause', 'stop')),
  p          real, m real, l real,       -- the governor signals of flow.md
  delayed    bigint NOT NULL,            -- engine DelayedInserts, last value
  rejected   bigint NOT NULL,            -- engine RejectedInserts, last value
  disk_free  bigint NOT NULL,
  wanted     bigint NOT NULL,
  reason     text NOT NULL,              -- reason of the last change
  stages     jsonb NOT NULL              -- the stage summary of status --stages
);

CREATE TABLE relay_status (              -- one row per relay, upserted at the 10 s tick when values change
  relay          integer PRIMARY KEY REFERENCES relay(id),
  at             timestamptz NOT NULL,
  socket         text NOT NULL,          -- socket state of collect.md
  class          text CHECK (class IN ('nip77', 'paged', 'live')),  -- history class from the probe; NULL = not probed
  probed_at      timestamptz,
  page           integer,                -- page size: min(500, NIP-11 max_limit)
  auth_required  boolean,                -- the relay refused an anonymous read
  attempts       integer NOT NULL,
  next_attempt   timestamptz,
  last_error     text,
  live_rate      real,                   -- events/s
  bucket         real,                   -- live token bucket level
  read_pause_ms  bigint,
  credit_bytes   bigint,                 -- history credit in flight
  served_today   bigint,                 -- bytes served today (history and audit)
  cold_bytes     bigint,
  pinned         bigint,                 -- oldest receive time not acknowledged of a cold partition
  wanted         integer,
  invalid        jsonb,                  -- counts by reject reason today
  silence_closes integer,
  sole_source    real                    -- share of new events that only this relay gave, last 24 h
);

CREATE SEQUENCE session_id;              -- taken in blocks of 1,000 per process
```

Rules:

- A candidate has no relay id; it gets one when validation moves it into `relay` ([census.md#validation](census.md#validation)). `relay block URL` on an unknown URL creates a `relay` row with `state = 'blocked'`, so discovery skips it. The discovery columns are census facts that no later job can rebuild (new relays per day, where a relay was found).
- **One collect per database.** `collect` takes the advisory lock `pg_try_advisory_lock(0x6262636f6c6c6563)` on a session it keeps open, and exits if the lock is taken ([collect.md#role](collect.md#role)). The lock is not a table; it ends with the session.
- **One census per database.** `census` holds `pg_try_advisory_lock(0x626263656e737573)` ("bbcensus") on a session it keeps open; `collect` tests the same lock to know whether the census runs ([census.md#life-cycle](census.md#life-cycle)).
- **Job lock.** A running job (an import, a rebuild, the day job of one table) holds `pg_try_advisory_lock(hashtext(name))` on a session it keeps open; a second runner of the same name exits. A job row in state `running` whose lock nobody holds belongs to a dead process: the next runner takes it over from its `checkpoint`.
- `governor` and `relay_status` let `status` work when ClickHouse is down and show the last state when collect is stopped ([flow.md#status](flow.md#status)). They are state, not history: metrics keep the history.
- `wanted`: at most 1 M rows per relay; after 3 attempts the id leaves and counts in the session's `missing` ([collect.md#nip77](collect.md#nip77)).
- `derived.done_ins` and `derived.epoch` are copied to the ClickHouse table `derived_state` after each job, so SQL readers see how fresh a table is ([statistics.md#checkpoint](statistics.md#checkpoint)).

The end-of-epoch transaction, as PostgreSQL logs it:

```sql
BEGIN;
INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms)
  VALUES (918204, 'collect', '2026-12-09 10:14:22.000+00', 20796, 41877, 352);
UPDATE cursor SET pos = 1796812800 WHERE relay = 412 AND stream = 'history:0';
UPDATE cursor SET pos = 1796805310, pinned = NULL WHERE relay = 977 AND stream = 'live';
DELETE FROM wanted WHERE (id, relay) IN (('\x9c1e…', 412), ('\x9c1e…', 1033));
COMMIT;
```

If the commit fails, the epoch is not acknowledged: the cursors stay behind and the next round fetches the same window again. The rows already in ClickHouse are not duplicated, because each row has a content key.

Release: v0.1 (`host` with its identity columns `id`, `name`, `network`; `relay`, `cursor`, `batch`, `job`, `session_id`); v0.2 (`wanted`, `governor`, `relay_status`, `marked_day`); v0.3 (`endpoint`, `candidate`, `relay_state_log`, `derived`, `level_raise`); v0.4 (`outbox`, `outbox_send`, `probe_key`, the alias columns of `relay`)

`host` holds only its identity columns, and its key (`id`) and `name` never change after the v0.2 freeze. What the checks find about a host goes into `endpoint` (v0.3) and the census tables (v0.4), never into new columns of `host`.

Decides: C-DATA-10

<a id="write-chain"></a>
## The write chain and the invariants

Every 2 s the writer closes an epoch and writes it in a fixed order: `relays` and `hosts` copies that do not exist yet; `events`; then `sightings`, `transitions` and the locators (`id_index`, `tags`, `by_time`, `by_author`) in parallel; then `sessions`; then one PostgreSQL transaction. The timing, the permits and the cold partitions are in [flow.md#epoch](flow.md#epoch). The data invariants:

| Invariant | Who keeps it | Who checks it |
|---|---|---|
| No sighting before its body | `events` is the first step; NIP-77 ids without a body wait in `wanted` | `doctor`: sightings without event = 0 |
| Every event has at least one sighting when provenance is `all` | Body and first sighting are in the same epoch | `doctor` counts events without a sighting outside `off` periods and pruned months. A crash between the two steps can leave a few; the statistics job reads `events` by `ins`, so counts stay exact ([statistics.md#no-sighting](statistics.md#no-sighting)) |
| No session beyond the data | `sessions` after `sightings` | `doctor`: sessions beyond data = 0 |
| Progress is never newer than the data | cursors and W move only in the last transaction | `doctor`: cursors beyond acknowledged = 0 |
| A relay or host has its copy before its first row | the copy is inserted synchronously before the first insert that cites it | `doctor`; `reconcile` copies missing rows both ways |
| A relay or session id is never reused | PostgreSQL sequences; after a restore `reconcile` moves them above the maximum in ClickHouse | restore test with the two stores at different times |
| `events.ins` is the first insert day of the id | the writer copies the stored `ins` on a level raise | statistics validation against the record |

Release: v0.1

Decides: —

<a id="partitions"></a>
## Partitions

| Table | Partition | Count |
|---|---|---|
| `events` | `(cls(kind), mon(created_at))` | at most 2 × 242 for 2020 to 2039 plus overflow (measured: 136 on the corpus) |
| `sightings`, `transitions` | `mon(created_at)` | at most 242 |
| `checks` | `toYYYYMM(at)` | one per month of census |
| all others | none | — |

The two overflow partitions take absurd dates: `0` holds everything before 2020-01-01, `1` everything from 2040-01-01, up to `created_at = 2^64 − 1`. A valid event with an absurd date is accepted ([collect.md#verification](collect.md#verification)). Future-dated events do not win as replaceable versions ([#current-state](#current-state)).

The month is the unit of compaction, of `prune` by date and of a move to another volume. It is not a unit of correctness: rows for any month can arrive at any time ([#compaction](#compaction)).

A block of random events touches many partitions: up to 135 for one 1 M-row block of the corpus (measured). Bulk inserts set `max_partitions_per_insert_block = 0`. The limits on cold parts per epoch are in [flow.md#path](flow.md#path).

Release: v0.1; frozen at v0.2

Decides: C-DATA-13

<a id="codecs"></a>
## Codecs and bytes per column

Bytes per row after `OPTIMIZE FINAL`, compressed, with marks and primary key (measured):

| `events` column | Codec | B/event, corpus | Note |
|---|---|---|---|
| `content` | ZSTD(6) | 278.4 | 539 B raw per event (90.3 GB raw) |
| `tags` | ZSTD(6) | 66.0 | 306 B raw per event as JSON |
| `sig` | ZSTD(1) | 63.7 (measured with NONE) | random bytes: no codec gains; zeros at `meta` |
| `id` | NONE | 31.9 | |
| `pubkey` | ZSTD(3) | 7.1 | |
| `created_at` | Delta, ZSTD(3) | 2.2 | |
| `content_len`, `kind`, `level`, `ins`, `ver` | ZSTD(1 to 3) | 0.72 (bucket 00) | |
| **total** | | **447.1** | 74.86 GB for 167.4 M events; 76.27 GB before `OPTIMIZE`. The column figures (from `system.parts_columns`) add up to about 450 B, 0.6% above the table bytes; both are as measured |

| `sightings` column | Codec | B/row, bucket 00, per URL | Alternatives measured (B/row) |
|---|---|---|---|
| `id` | ZSTD(3) | 1.440 | ZSTD(1) 1.454, ZSTD(19) 1.447, LZ4 1.663, NONE 32.0 |
| `first_seen` | ZSTD(3) | 1.263 | Delta+ZSTD 1.733; seconds 0.896 (live data needs milliseconds) |
| `relay` | Delta, ZSTD(3) | 0.479 | ZSTD(3) 0.482, T64+ZSTD 0.550, T64 1.734 |
| `created_at` | Delta, ZSTD(3) | 0.101 | DoubleDelta 0.110, T64 0.176 |
| `kind` | ZSTD(1) | 0.057 | T64+ZSTD 0.134 |
| `ins`, `method` | ZSTD(1) | 0.002 | |
| marks, primary key | — | 0.003 | |
| **total** | | **3.375** | 3.00 on the whole corpus per URL; **5.38 after the alias merge** |

On the merged corpus month 2026-03 (157 M rows): `id` 2.79, `first_seen` 1.23, `relay` 0.62 B/row (measured). The ZSTD level does not matter for `id`: the id repeats once per relay in adjacent rows and ZSTD finds it at any level.

Relay ids at import are given in descending order of sightings, so the busy relays have small ids.

Release: v0.1; frozen at v0.2 for `events` and `sightings`

Decides: —

<a id="compaction"></a>
## Duplicates and compaction

Collection is at least once ([flow.md#epoch](flow.md#epoch)). A crash, a retry or a second walk writes rows with the same key. ClickHouse merges them, but not in useful time:

- After two full replays of bucket 00, background merges went from 447 to 10 parts per partition in 2 minutes and then stopped. After 15 minutes, 74% of the duplicate sightings and 99.8% of the duplicate events were still there (measured).
- With duplicates, exact reads stay correct and a plain `count()` is wrong: 724,662,777 instead of 241,554,259 (measured).
- With duplicates, a lookup is slower: relays of one event p50 45.1 ms with 447 parts against 2.0 ms merged (measured).

**Rule.** `maintain` compacts. Once a day, at the hour set for heavy jobs, it runs `OPTIMIZE TABLE ... PARTITION ... FINAL` on each partition of `events`, `sightings` and `transitions` that meets one of these (start values):

- the rows outside its largest part are at least 1% of the partition;
- it has more than one part and its newest part is older than 7 days.

Order: oldest month first; one partition at a time per table; only when free disk is above the threshold plus the size of the partition (an `OPTIMIZE` needs about the size of the partition free). The current month is compacted only after it ends: until then background merges and exact reads cover it. A partition that gets new rows later is compacted again by the same rule.

Measured cost (development disk): 79 partitions of bucket 00 sightings with 3 copies, 47.8 s in total (slowest 3.96 s for 22 M rows); 135 partitions of bucket 00 events with 2 copies, 68.8 s; the whole corpus `events`, 333.8 s for 74.86 GB (224 MB/s); the whole corpus URL sightings, 81 s for 11.59 GB. `FINAL` on a fully merged partition costs nothing: `sum(relay)` 10 ms with and without `FINAL` on 22 M rows (measured).

Derived tables are compacted by the statistics job after a rebuild ([statistics.md#rebuild](statistics.md#rebuild)).

Release: v0.3

Decides: R-03, R-09

<a id="exact-counts"></a>
## Exact counts

Every public count is exact and goes through a `bb.*` view ([#views](#views)) or a statistics table ([statistics.md](statistics.md)).

| Rule | Why |
|---|---|
| No code uses a plain `count()`, `sum()` or `uniq()` on `events`, `sightings`, `transitions` or `sessions`. A machine check in the gate rejects it outside `bb.*` and the job SQL files ([code.md#ci](code.md#ci)). | Unmerged rows are counted again: 3× after two replays (measured). |
| Exact forms: `FINAL`, `GROUP BY` the full key, or `uniqExact` of the key. | All three gave 241,554,259 on 724,662,777 rows (measured). |
| An exact count over a whole record table runs per partition and sums the results, never as one query. | One `uniqExact` over 241 M keys used 28.8 GB of memory (measured); `FINAL` over the whole table 17.3 GB. Per month: 1.06 to 1.22 s for 20 M rows (measured, 3 copies). |
| Statistics are exact as of an insert day: each value says `as_of = d`. A later insert day can only add to it. | Late rows are normal (history sync); a month is never "closed". |
| A period with provenance `off`, a pruned month and a kind at `skip` read as "not recorded", never as zero. | Unknown is not zero. |

Release: v0.1 (rules); v0.3 (the gate check)

Decides: C-DATA-14, R-03, R-09

<a id="views"></a>
## Public views: bb.*

The `bb` database is the public SQL contract: correct by default, exact, ids in hex. The raw tables stay readable for those who know the merge rules. The `reader` user has `SELECT` on both ([api.md#sql](api.md#sql)). Views of the scan type read everything they cover; views of the lookup type are parametric and hit a key. Every view and column has a `COMMENT`; `bigbrotr schema docs` renders them into the reference. The same views exist in DuckDB form in each export (`views.sql`), and both forms are tested on the same rows ([code.md#tests](code.md#tests)).

| View | Type | Columns | Rules |
|---|---|---|---|
| `bb.event` | scan | `id, pubkey, kind, created_at, tags, content, level, content_len, ins` | one row per id (`FINAL`); `content` NULL unless `level = 'full'`; `tags` is `[]` at `meta` |
| `bb.sighting` | scan | `id, created_at, kind, relay_url, method, first_seen, ins` | one row per (id, relay, method), `min(first_seen)` |
| `bb.session` | scan | `id, relay_url, method, access, t_from, t_to, started, ended, found, missing, bytes, messages, pages, rejected, unserved, tls, status, skipped_kinds` | final row of each session (`FINAL`); `skipped_kinds` is read from the JSON of `filter` |
| `bb.relay` | scan | `relay_id, url, network, state, health, alias_of_url, discovered_at, discovered_source` | `relays` with the latest `relay_state_log` row per relay (state `''` when the relay has no log row, such as an import pseudo relay) |
| `bb.coverage(relay_url, method, access)` | lookup | `t_from, t_to, sessions` | union of the covering intervals of the closed sessions (statuses and rules of [#sessions](#sessions)); the answer to "which windows did we ask, with what result" |
| `bb.relay_check_latest` | scan | `relay_url, type, at, status, reason, ms, health` | from `relay_latest`; host checks joined to each relay of the host |
| `bb.event_by_id(id)` | lookup | as `bb.event` | through `id_index`, then the `events` key |
| `bb.sightings_of(id)` | lookup | `id, relay_url, method, first_seen, delay_ms` (`delay_ms` for live sightings only, else NULL) | through `id_index`, then the `sightings` key; 0 rows when provenance was off: the caller tells "not recorded" from "no relay" with `config_log` |
| `bb.events_of(author, kinds)` | lookup | as `bb.event` | `events` key per kind; `kinds = []` goes through `by_author` |
| `bb.feed(kind)` | lookup | as `bb.event` | through `by_time`, newest first |
| `bb.tagged(name, value)` | lookup | `id, kind, pubkey, created_at` | through `tags` |
| `bb.presence(relay_url, id, at)` | lookup | `id, relay_url, state` | the presence rule ([#presence](#presence)); `state` is `served`, `announced`, `absent` or `unknown` |
| `bb.current_profile`, `bb.current_follows`, `bb.current_relay_list` | scan | `pubkey, created_at, id, deleted, …` | winner per author ([#current-state](#current-state)), from `current` |
| `bb.<statistics table>` | scan | the table's columns, summed over `ins`, plus `as_of` | one view per statistics table ([statistics.md#reads](statistics.md#reads)) |
| `bb.derived_state` | scan | `tbl, done_ins, epoch, state, updated` | freshness of each derived table |

Two of the definitions:

```sql
CREATE VIEW bb.event AS
SELECT lower(hex(id)) AS id, lower(hex(pubkey)) AS pubkey, kind, created_at, tags,
       if(level = 'full', content, NULL) AS content, level, content_len, ins
FROM bigbrotr.events FINAL
COMMENT 'One row per event id. content is NULL unless level = full. Exact: rows merged with FINAL.';

CREATE VIEW bb.sightings_of AS
WITH loc AS (SELECT created_at FROM bigbrotr.id_index
             WHERE id8 = substring(unhex({id:String}), 1, 8))   -- every id8 match: prefixes collide
SELECT {id:String} AS id, r.url AS relay_url, toString(s.method) AS method,
       min(s.first_seen) AS first_seen,
       if(method = 'live', toUnixTimestamp64Milli(min(s.first_seen)) - any(s.created_at) * 1000, NULL) AS delay_ms
FROM bigbrotr.sightings AS s INNER JOIN bigbrotr.relays AS r ON r.id = s.relay
WHERE s.created_at IN (SELECT created_at FROM loc) AND s.id = unhex({id:String})
GROUP BY relay_url, method
COMMENT 'Which relays had event {id}, by method, first seen when. Reads about ten rows.';
```

Release: v0.3 (`bb.current_*`, `bb.relay_check_latest`, `bb.presence` with transitions, the statistics views of the v0.4 set: v0.4). The views are not frozen; from v0.5 a change keeps every existing column.

Decides: —

<a id="current-state"></a>
## Current state: replaceable and addressable events

Every version is kept and marked. The views show the current version.

| Rule | Text |
|---|---|
| Coordinate | Replaceable kinds 0, 3 and 10000 to 19999: (kind, pubkey). Addressable kinds 30000 to 39999: (kind, pubkey, d), with `d` the first `d` tag value, `''` if none. |
| Winner | The highest `created_at`; at equal `created_at`, the lowest id (NIP-01). In SQL: `max((created_at, bitNot(id)))`. |
| Future rule | A version whose `created_at` is more than 86,400 s after its arrival does not compete. Arrival = `min(first_seen)` over its sightings, or the end of its insert day when it has none. Why: otherwise a date in the future wins for ever. |
| Empty winner | An empty or malformed winner still wins. A list replaces the previous list as a whole. |
| Never fall back | A deleted or expired winner is shown as deleted or expired; the read never falls back to an older version. A lookup by id obeys the same marks. |
| `e` deletion (kind 5) | Marks the event with that id if the deletion's author equals the event's author. No time cut. |
| `a` deletion (kind 5) | Marks every version of the coordinate with `created_at` at or before the deletion's `created_at`, same author. |
| Deletion of a deletion | No effect. |
| Vanish (kind 62) | Marks every event of that author with `created_at` at or before the request. |
| Expiration (NIP-40) | Marks the event when its `expiration` tag is in the past at read time. A huge value never wraps: it is read as `UInt64`, saturated. |
| Order | Winner first, then deletion and expiration marks. Marks are computed at read time; nothing is deleted. |
| Levels | Replaceable coordinates work at every level. Addressable coordinates need `d`, so they need `lean` or `full`. |

Two paths:

- **Direct**, from v0.1: one coordinate reads its versions from the `events` key (kind, pubkey), newest first, and applies the future rule with one `sightings` key read per version. Latest kind 0 of one pubkey: 1–4 ms warm, 36 ms cold (measured, corpus). An `e` or `a` deletion is found through `tags` (`#e` or `#a` with kind 5).
- **The `current` table**, from v0.4: all winners at once, with the deletion marks ([statistics.md#current](statistics.md#current)). 20,993,745 winners on the corpus; marks on all winners in 8.5 s (measured).

The corpus has no future-dated event, so the future rule was not exercised on real data (0 versions skipped). A test vector covers it ([code.md#tests](code.md#tests)).

Release: v0.1 direct; v0.4 `current`

Decides: C-DATA-15, R-16

<a id="prune"></a>
## Freeing space: prune and keep

The configuration file never deletes. `bigbrotr prune` deletes; its grammar is in [cli.md#prune](cli.md#prune) and `keep` in [config.md#keep](config.md#keep). What each form does to the tables:

| Form | Mechanism | Space returns |
|---|---|---|
| By date (whole months) | `ALTER TABLE ... DROP PARTITION` on `events` (both classes), `sightings`, `transitions` | at once |
| Provenance of a period (whole months) | `DROP PARTITION` on `sightings` and `transitions` only | at once |
| By kind, by author, by id | lightweight `DELETE FROM ... WHERE` on `events`, then on `sightings` and `transitions` by `(created_at, id)` | rows are hidden at once; space returns at the next merge or compaction |

Every action writes a `prune_log` row. After a prune, `maintain` rebuilds the statistics tables that read the pruned rows ([statistics.md#rebuild](statistics.md#rebuild)) and the locators of the pruned months. `keep = "6 months"` runs the first form for every month that ended more than 6 months ago; it is off by default (`keep` takes only months or years, [config.md#time-window](config.md#time-window)).

Release: v0.4

Decides: R-14

<a id="import"></a>
## Import

Three sources, one rule: the provenance never lies.

| Source | `events` | `sightings` |
|---|---|---|
| Python corpus (`bigbrotr import corpus`) | all rows, `level` from the configuration | `(event, URL, seen_at)` becomes `(event, relay, first_seen = seen_at, method = 'import')`. An alias URL is replaced by the relay it copies, and duplicates keep the earliest time. An event with an empty `seen_on` gets one sighting on the pseudo relay of the source. |
| JSONL dump | full events only | one sighting per event on the pseudo relay `import:<source>` (network `import`), `method = 'import'` |
| BigBrotr export | all rows, with their levels | the exported sightings, `method` kept, relays matched by URL |

The pseudo relay of a source has network `import`. It is never connected. Provenance views, coverage counts and the relay statistics ([statistics.md#day-job](statistics.md#day-job)) leave out network `import`; a test proves that an import row is never counted as a local observation.

The alias map of the corpus import comes from the corpus itself (`alias_map = 'corpus-v1'`); its rule is in [census.md#corpus-import](census.md#corpus-import). Measured: 5,232 alias URLs merge into 297 relays; sightings per event fall from 23.08 to 9.69; 3.86 G URL sightings become 1.62 G. Every alias of the corpus is tested again live in the first 30 days of v0.4 ([census.md#alias-retest](census.md#alias-retest)). The URL-level rows stay in the read-only archive, so the import can be done again with a better map.

Bulk import runs with `fsync_after_insert = 0` and `fsync_part_directory = 0`, one final sync, then a count check against the source. Why: with fsync on, one stream reached about 30,000 events per second (one 1 M-row block makes about 270 synced parts); with fsync off, the corpus loaded in 32.0 min with four streams (measured). The import writes its batches to `batch` with `writer = 'import:<id>'`, so the statistics job knows when an insert day is closed ([statistics.md#day-job](statistics.md#day-job)).

Release: v0.3 (Python corpus); v0.4 (JSONL dump, BigBrotr export)

Decides: C-DATA-8, R-18, R-31, R-44 (release of the JSONL import)

<a id="export"></a>
## Export format

`bigbrotr export` writes Parquet or JSONL on demand ([cli.md#export](cli.md#export)). There is no continuous export. Backup is a separate command with native engine backups ([deploy.md#backup](deploy.md#backup)).

```
<target>/
  MANIFEST.json  SHA256SUMS  SCHEMA.md  views.sql     # views.sql: the bb.* views in DuckDB form
  relays/part-0000.parquet
  sessions/part-0000.parquet                         # transitions, checks, docs the same way
  events/month=2026-09/part-0000.parquet …
  sightings/month=2026-09/part-0000.parquet …
```

```json
{
  "format": "bigbrotr.export/1",
  "created": "2026-12-01T04:12:55Z",
  "software": { "version": "0.4.0", "commit": "3f9c2ab" },
  "schema_version": 8,
  "cut": { "ins_max": 20788 },
  "filter": { "since": 1788220800, "until": 1790812800, "ins_after": null, "kinds": null },
  "collect": [ { "from": "2026-06-02T08:14:10Z", "config_hash": "e67d23e7…", "provenance": "all",
                 "levels": { "default": "full", "4": "meta", "20000-29999": "skip" } } ],
  "tables": { "events": { "rows": 301224017, "files": 312 },
              "sightings": { "rows": 2918432260, "files": 190 } },
  "files": [ { "path": "events/month=2026-09/part-0000.parquet", "bytes": 912338110,
               "rows": 1048576, "blake3": "9f2c…", "sha256": "c01e…" } ]
}
```

Rules:

- The manifest is written last: if it is there, the export is complete.
- Columns are as in the `bb.*` views: ids in hex, `level`, `content` NULL unless `full`.
- JSONL holds only `full` rows, because only they verify as Nostr events. `lean` and `meta` rows go only to Parquet. The command prints how many rows it left out and why.
- `--after <manifest>` exports the rows with `ins` above the cut of that manifest: a delta that also holds old events that arrived later.
- `collect` lists the configuration periods from `config_log`, so a missing kind at `skip` is not read as absent.
- Two exports of the same filter and cut have equal hashes. Export then import gives the same rows (exit test).

Release: v0.4

Decides: C-DATA-17, R-02

<a id="migrations"></a>
## Migrations

| Rule | Text |
|---|---|
| Files | `migrations/clickhouse/NNNN_<name>.sql` and `migrations/postgres/NNNN_<name>.sql`, numbered, forward only. |
| Ledger | Each engine has a table `schema_migrations (version, name, sha256, applied)`. |
| Who applies | `bigbrotr migrate`, once, before the roles start ([deploy.md#upgrade](deploy.md#upgrade)). A role refuses a schema newer than the one it knows and a ledger whose hashes differ from its own files. |
| Record tables after v0.2 | Additive only: a new column with a default, a new value at the end of an `Enum8`, a new table. Never a change of key, partition, type, codec or the meaning of a value. |
| Derived tables | A change is a new definition, then a rebuild with a new epoch ([statistics.md#rebuild](statistics.md#rebuild)). |
| Views | `CREATE OR REPLACE` in the migration that changes them. |
| Heavy migration | One that rewrites a record table asks for `--confirm=<migration name>` and prints the estimate first. |

Release: v0.1

Decides: —

<a id="freeze"></a>
## What freezes

The data of v0.1 and v0.2 is disposable; the data to keep starts at v0.3. Before the freeze a change is free; after it, a key change of `sightings` at 10 G events rewrites about 97 G rows (estimate).

| What | Frozen from | Why it is costly to reverse |
|---|---|---|
| Keys, partitions, types and codecs of `events` and `sightings` | v0.2 | A rewrite in place. Measured rates on bucket 00, scaled linearly: `events` 328,600 rows/s, so 10 G events take 8.5 h plus 14.3 h of `OPTIMIZE`; `sightings` 3.32 M rows/s, so 97 G rows take 8.1 h plus the merge (estimate) |
| The class 1 list | v0.2 | It is in the partition expression of `events` |
| `level` values and the version rule | v0.2 | They decide which row survives every merge |
| `method` values and their meaning | v0.2 | In the key of `sightings`; a new value at the end is free, a changed meaning is not |
| `ins` meaning (first insert day, UTC) | v0.2 | Every statistic, export delta and rebuild selects by it |
| Time units: `created_at` UInt64 seconds, `first_seen` milliseconds | v0.2 | In the key and in every delay statistic |
| Meaning of sessions and of the presence rule | v0.2 | Every coverage count depends on it |
| Relay identity: canonical URL with path, URL rules v1, ids never reused | v0.3 | Relay ids are in the key of every sighting |
| The set of engines | v0.1 | Everything rests on it |

Free after the freeze: every derived table (rebuilt), the codecs of small tables, the census tables until v0.4, the `bb.*` views until v0.5.

Release: v0.2

Decides: —

<a id="sizes"></a>
## Sizes

Measured on the corpus in this DDL, after `OPTIMIZE FINAL`, on the development disk (measured; the statistics rows are sums of measured table sizes):

| Table | Rows | Bytes | Per event |
|---|---|---|---|
| `events` | 167,425,709 | 74.86 GB | 447.1 B |
| `sightings` (aliases merged) | 1,621,771,175 | 8.72 GB | 52.1 B (5.38 B/row × 9.69) |
| URL sightings (before the merge, for comparison) | 3,864,316,584 | 11.59 GB | 69.3 B (3.00 B/row × 23.08) |
| `id_index` | 167,425,709 | 2.72 GB | 16.3 B |
| `tags` | 479,001,153 | 6.26 GB | 37 B |
| `by_time`, `by_author` | 167.4 M each | 1.87 GB, 1.89 GB | 11.2 B, 11.3 B |
| statistics v0.3 set without locators | | 1.47 GB | 8.8 B |
| statistics v0.4 set | | 5.35 GB | 32.0 B |
| **Record (`events` + `sightings`)** | | **83.6 GB** | **499.2 B** |

The same corpus is 111 GB as Parquet with URL strings (663 B per event). The 9.69 sightings per event count relays after the alias merge; 23.08 counted URLs. The corpus content is short (539 B raw per event); newer data may have more, which changes the `events` bytes, not the `sightings` bytes.

Release: v0.1

Decides: —

<a id="projection"></a>
## Projection to 10 G events

Arithmetic from the measured bytes per event; every result is an estimate. Two cases: **base** = corpus bodies (447.1 B) and corpus relays per event (9.69); **heavy** = larger bodies (1,150 B, the earlier estimate from samples of late 2026) and 23.08 relays per event. Live `first_seen` in milliseconds adds 1.25 B per sighting (estimate) in both cases. `sessions`, `transitions`, `relays` and the census are 15 B per event (estimate).

| Part | Base, per event | Base at 10 G | Heavy, per event | Heavy at 10 G |
|---|---|---|---|---|
| `events` | 447.1 | 4.47 TB | 1,150 | 11.50 TB |
| `sightings` | 9.69 × (5.38 + 1.25) = 64.2 | 0.64 TB | 23.08 × 6.63 = 153.0 | 1.53 TB |
| other record | 15 | 0.15 TB | 15 | 0.15 TB |
| locators | 16.3 + 37 + 11.2 + 11.3 = 75.8 | 0.76 TB | 75.8 | 0.76 TB |
| statistics | 8.8 + 32.0 = 40.8 | 0.41 TB | 40.8 | 0.41 TB |
| **total** | **643** | **6.43 TB** | **1,435** | **14.35 TB** |
| record only | 526 | 5.26 TB | 1,318 | 13.18 TB |

The statistics row scales linearly with events, which is high for the tables keyed by day or relay. At 10 M events per day the base case grows by 6.4 GB per day. The free space needed for compaction is the largest partition: a month of 300 M events is about 134 GB of `events` and 19 GB of `sightings` in the base case (estimate).

Release: v0.1

Decides: —

<a id="queries"></a>
## Typical queries

Warm unless marked cold. "Load" = with the writer at 300,000 sightings and 20,000 events per second.

| Question | Path | Time (measured) | Data |
|---|---|---|---|
| Event by id | `id_index`, then the `events` key | p50 17.2, p95 20.5 ms cold; p50 5.9, p95 8.7 ms warm | bucket 00 |
| Event by id, under load | same | 1 client p50 5.5 ms; 128 clients p99 183.5 ms; the writer keeps its rate | corpus |
| Relays of one event | `sightings` key | p50 2.0, p95 2.7 ms merged; p50 45.1 ms with 447 unmerged parts | bucket 00 |
| Relays of one event, under load | same | 1 client p50 2.9 ms; 32 clients p99 33.6 ms; 128 clients p99 493.5 ms | corpus |
| Latest 100 of a kind | `by_time` | 2–3 ms (direct on `events`: 21–116 ms) | corpus, 4 threads |
| Latest 100 of an author, with bodies | `by_author` | 4–7 ms (direct: 52–88 ms) | corpus, 4 threads |
| Latest 100 with one tag value | `tags` | 2–3 ms warm, 14–49 ms cold | corpus |
| Latest kind 0 of one pubkey | `events` key | 1–4 ms; 36 ms cold | corpus |
| Latest kind 0 of 10,000 pubkeys | `events` key or `current` | 22–36 ms | corpus |
| NIP-77 window load, one day | `sightings` range | 0.06–0.07 s warm, 0.33 s cold (7.3 M rows) | densest month |
| 50,000 (created_at, id) pairs | `sightings` key, external table | 0.12 s warm, 0.23 s cold | densest month |
| All events of a relay in a month | `sightings` scan of the month | 0.81 s for a large relay (140.7 M rows read) | densest month |
| Relay page (90 days, kinds, last 20 events) | `relay_day`, `relay_kind_month` | p50 6.1 ms (224 ms with the day first in the key) | corpus |
| Exact count of a month | `count() FINAL` | 1.06 s for 20 M rows with 3 copies | bucket 00 |

Release: v0.3

Decides: —

<a id="not-verified"></a>
## Not verified

- Production disks, a production-size store and live data. Every time above is on the development disk; every figure at 10 G events is a linear estimate.
- Live `first_seen` in milliseconds: its bytes per row (the corpus has crawl times in whole seconds).
- The bytes of `sessions`, `transitions` and the census tables.
- `sig` with `ZSTD(1)` (measured with `NONE`); the bytes of a table of only `lean` or `meta` rows.
- Reads of `by_time` and `by_author` under write load.
- A full-density month (about 10 G sightings) on the engines. Open: the full-density test (R-25).
- Reads at 10 × the density and at 10 × the months of the corpus (synthetic copies with rewritten ids). Open: measured with the full-density test (v0.3).

Release: —

Decides: —
