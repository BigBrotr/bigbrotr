<a id="data"></a>
# Data model and storage

Every table and view of BigBrotr: DDL, keys, codecs, partitions, compaction, exact counts, sizes and typical queries. The statistics tables and the job that fills them are in [statistics.md](statistics.md). The short version of what freezes and the size budget is in [../ARCHITECTURE.md](../ARCHITECTURE.md).

Where a number comes from:

- **test corpus**: the test corpus of [README.md#vocabulary](README.md#vocabulary), 167,425,709 events and 3,864,316,584 address sightings (2026-03-15 to 2026-06-15), loaded into ClickHouse 26.8.59.11 in this DDL.
- **bucket 00**: a random 1/16 of the test corpus (10,466,541 events, 241,554,259 address sightings).
- **development disk**: a QEMU virtual disk on a stripe of two SATA SSDs, 28 vCPU, 72 GB RAM. It is not a production disk. Every time and rate marked `(measured)` comes from this machine.
- **engine checks**: checks run on the same machine on the whole test corpus in ClickHouse 26.8.59.11, with the rows of a replay test still in `events` and `sightings`. The kind shares come from buckets 00 and 01.

<a id="engines"></a>
## Engines and families

| Engine | Its only job | What it holds | What it never does |
|---|---|---|---|
| ClickHouse 26.8 | Store of record and read engine | The record, the locators, the statistics, the census | Coordinate: no cursors, no locks, no transactions across tables |
| PostgreSQL 18 | Coordination | Relay and host registry, cursors, epochs, ids that wait for a body, jobs, checkpoints, own events | Hold events or answer analysis questions |

There is no third engine. No RocksDB, no DuckLake, no Parquet store. Parquet and JSONL are export formats only ([#export](#export)).

Why no id store in front: an event by id through `id_index` takes p95 20.5 ms cold and 8.7 ms warm (measured, bucket 00). A RocksDB id set costs 36.6 to 39.8 B per key (measured, 167.4 M ids) and a lookup by id in Parquet takes 57 to 339 ms (measured). A global id filter in front of the writer needed 17 to 20 GiB of RAM at 2.48 G keys in Pensieve (measured, from the Pensieve logs). The trigger to add an id store stays written: event by id p95 above 200 ms cold on a production disk.

The tables form three families:

- **Record.** What no other source can give back: arrival times, provenance, coverage, measurements, the relay map. Storage policy `record`. An acknowledged epoch of it is on the disk, or whole in the journal of live until it is ([flow.md#one-sync](flow.md#one-sync)). A lost record row is lost for ever.
- **Derived.** Locators and statistics. Rebuilt from the record by SQL. Storage policy `derived`. An epoch writes the locators with the record, and the same sync covers them ([#locators](#locators)). The statistics tables and `derived_state` have `fsync_after_insert = 1` and `fsync_part_directory = 1`: the first syncs the files of a part, the second syncs the rename of the part into place (without it a power loss can drop a part whose files were synced; engine source, `IMergeTreeDataPart::renameTo`). A step of the job fills a table with no sync and syncs its rows once, before it puts them in place ([statistics.md#settle](statistics.md#settle)); so a checkpoint is never newer than the rows it counts ([#unclean-stop](#unclean-stop)).
- **Coordination.** In PostgreSQL. After a restore, `bigbrotr reconcile` recomputes it from the record ([deploy.md#restore](deploy.md#restore)).

ClickHouse has no foreign keys. In their place: the order of the write chain ([#write-chain](#write-chain)) and the invariant checks of `bigbrotr doctor` ([cli.md#doctor](cli.md#doctor)).

Release: v0.1

<a id="conventions"></a>
## Conventions

| Item | Rule |
|---|---|
| Databases | `bigbrotr` holds the tables. `bb` holds the public views ([#views](#views)). |
| Names | PostgreSQL tables are singular (`relay`, `host`). Their ClickHouse copies are plural (`relays`, `hosts`). The tables have storage names (`ins`, `src`, `content_len`); the views have the names of the documents ([#views](#views), "Names and types"). |
| Ids | Event id, pubkey and signature are binary (`FixedString(32)`, `FixedString(32)`, `FixedString(64)`), never hex. Views show lower-case hex. |
| Prefixes | `id8`, `id4`: first 8 or 4 bytes of the event id. `pk8`, `pk4`: first 8 or 4 bytes of the pubkey. A prefix only locates a row; the full id in `events` decides every answer. |
| `created_at` | `UInt64`. A relay can send any value up to 2^64 − 1, and it must enter without error. |
| `ins` | The insert day: days since 1970-01-01, UTC, `UInt16` (enough until 2149). It is the only time axis that moves forward. |
| `mon(created_at)` | The month as `YYYYMM`, with two overflow values: `0` before 2020-01-01 (1577836800), `1` from 2040-01-01 (2208988800). Written in DDL as `multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(least(created_at, 4294967295))))`. |
| `mon_date(created_at)` | The month as a `Date`: the first day of the UTC month of `created_at`, with one value for each overflow value of `mon`: `1970-01-01` for every `created_at` before 2020-01-01 and `2040-01-01` for every one from 2040-01-01. Written in SQL as `multiIf(created_at < 1577836800, toDate('1970-01-01'), created_at >= 2208988800, toDate('2040-01-01'), toStartOfMonth(toDateTime(created_at, 'UTC')))`; for a `Date` d, the same rule on the day (`mon_date(d)`); for a number M of `mon`, `multiIf(M = 0, toDate('1970-01-01'), M = 1, toDate('2040-01-01'), toDateOrZero(toString(M * 100 + 1)))`, which never fails. The two overflow values span years and are no month. The tables that count per event and month (`seen_day`, `facet_month`, `relay_first`, `restricted_served`) hold this value, so every event is in a row and a filter on the month reaches their key ([statistics.md#view-names](statistics.md#view-names)); the tables that the monthly job builds per month as a `Date` (`author_volume_month`, `holder_month`) have no row for the two overflow values. A view of a table that holds a number with the two overflow values uses the expression for a number, so that it never fails. A view that computes it from a number does not: measured on ClickHouse 26.8.59.11 (6 month partitions, 0 and 1 among them, the filter `month = '2026-03-01'`), the `multiIf` form reads all 6 parts; `toDateOrZero(toString(M * 100 + 1))` alone reads 1 part and never fails, but gives `1970-01-01` for both overflow values; `toDate(toString(M * 100 + 1))` fails with code 38 on the values 0 and 1. |
| `src` | The source of a sighting: `0` = this installation, `N` = the import run `imports.id = N` ([#import](#import)). |
| Canonical relay | The relay that an address counts as: itself, or the relay it is an alias of. Applied at read time from the relay map ([#canonical](#canonical)); never written into a sighting. |
| `day(created_at)` | `toDate(toDateTime(least(created_at, 4294967295)))`. |
| Times of arrival | `DateTime64(3)`, UTC, milliseconds. |
| Codecs | Every column of a record table names its codec: a measured one, or `CODEC(LZ4)` (the default) with its reason ([#codec-rule](#codec-rule)). A statistics table names one codec for all its columns, `relay_reach` one per column; another derived table may use the default. |
| Storage policies | `record` (the redundant pool in production) and `derived` (rebuilt tables). The `CREATE TABLE` of each table that an epoch writes, of the record and of the locators, says that each insert is synced; `migrate` turns that off where one call covers the epoch ([flow.md#one-sync](flow.md#one-sync)). On a one-disk install both policies point to the same disk; the development `compose.yaml` defines them so ([code.md#isolation](code.md#isolation)). |

Release: v0.1

<a id="tables"></a>
## The tables at a glance

| Table | Engine | Family | One row is | Rows per event | Bytes per event | Release |
|---|---|---|---|---|---|---|
| `events` | ClickHouse | record | a signed event at the level of its kind | 1 | 447.1 at `full` (measured, test corpus); 450.9 at `full` on a full-density month (measured, merged, [#partitions](#partitions)); about 282 at the default levels (estimate, [#kind-groups](#kind-groups)) | v0.1 |
| `sightings` | ClickHouse | record | the address of relay R served or announced event E; first time, by method and source | 9.69 per canonical relay; 23.08 per address (measured, test corpus) | 52.1 (measured, one row per canonical relay); 69.3 (measured, one row per address); 120.7 per address with live millisecond times (measured, merged, full-density month: 5.23 B per row) | v0.1 |
| `sessions` | ClickHouse | record | one request to one relay: method, access, window, outcome | ≪ 1 | 15 in total with the census tables (estimate) | v0.1 |
| `samples` | ClickHouse | record | one id that a spot check asked a relay again, with why and what the relay did ([#samples](#samples)) | ≪ 1 | about 4 at 1,000 NIP-77 relays and 10 M events a day (estimate) | v0.3 |
| `transitions`, `retention` | ClickHouse | record | an event a relay no longer serves inside its retained range, or serves again; the retained range of a relay in one audit session | not measured | not measured | v0.4 (`retention`, empty until v0.5), v0.5 |
| `relays`, `hosts` | ClickHouse | record | copy of a registry row | — | — | v0.1, v0.3 |
| `relay_state_log` | ClickHouse, PostgreSQL | record | one change of state or health of a relay | — | — | v0.3 |
| `relay_canon` | ClickHouse | record | one version of the canonical relay of one address ([#canonical](#canonical)) | — | — | v0.3 |
| `config_log`, `prune_log`, `imports` | ClickHouse | record | a collect start or reload; a prune or `keep` action; an import run | — | — | v0.1, v0.3, v0.4 |
| `kind_lists` | ClickHouse | record | one list of kinds that live subscriptions name ([#small-record](#small-record)) | — | — | v0.3 |
| `prune_kept` | ClickHouse | record | an event that `prune --import` kept with no sighting ([#prune-kept](#prune-kept)) | ≪ 1 | — | v0.4 |
| `prune_stats` | ClickHouse | record | a statistics row of a month that was removed ([#prune-stats](#prune-stats)) | ≪ 1 | — | v0.4 |
| `headline_log` | ClickHouse | record | one headline value as this installation showed it after one closed insert day ([#small-record](#small-record)) | — | — | v0.4 |
| `deletion_log` | ClickHouse | record | what the requests to delete and to vanish asked for after one closed insert day ([#small-record](#small-record)) | — | — | v0.4 |
| `kinds` | ClickHouse | derived | one kind of the shipped kind registry: its name, defining NIP and family ([#kind-registry](#kind-registry)) | — | — | v0.4 |
| `rounds`, `checks` | ClickHouse | record | census facts, and the outcome of each new connection of collect ([#census-tables](#census-tables)) | — | — | v0.3 (`open`, `read`), v0.5 (other check types) |
| `docs`, `certs`, `ip_info`, `alias_tests` | ClickHouse | record | census facts ([#census-tables](#census-tables)) | — | — | v0.5 |
| `id_index` | ClickHouse | derived | id prefix → key of `events` | 1 | 16.3 (measured) | v0.1 |
| `tags` | ClickHouse | derived | one single-letter tag → key of `events` | 2.86 (measured) | 37 (measured) | v0.1 |
| `by_time`, `by_author` | ClickHouse | derived | feed locators | 1 each | 11.2, 11.3 (measured) | v0.3 |
| `by_arrival` | ClickHouse | derived, synced | a body row in acknowledged order, of a window of arrivals ([#arrival-window](#arrival-window)) | 1 in the window, 0 after it | 15.6 (measured) | v0.4 |
| `relay_latest` | ClickHouse | derived | latest check per relay and type | — | — | v0.3 |
| `relay_health_day` | ClickHouse | derived | health per relay and day | — | — | v0.5 |
| `collect_span` | ClickHouse | derived | the first and the last time that collect read one address, and its newest sessions ([#collect-span](#collect-span)) | — | — | v0.6 |
| `session_span` | ClickHouse | derived | the windows that the history sessions of one day covered ([#session-span](#session-span)) | — | 0.6 M rows, 9 MB for 2.4 M sessions of a year (synthetic, measured) | v0.6 |
| `check_day` | ClickHouse | derived | what the checks of one day say of a relay ([#check-day](#check-day)) | — | 155,000 rows, 81 MB for 5,000 relays and 30 days (synthetic, measured) | v0.10 |
| statistics tables | ClickHouse | derived | see [statistics.md](statistics.md) | — | 40.6 (first set), 0.1 (second set); 40.8 in total from the unrounded sizes (measured, sums of table sizes, on an earlier definition of the first set); the tables of v0.8 and v0.10 not measured | v0.4, v0.5, v0.8, v0.10 |
| `rank_runs` | ClickHouse | record | one computation of the ranking ([statistics.md#rank](statistics.md#rank)) | — | — | v0.10 |
| `rank`, `rank_edges` | ClickHouse | derived, synced | one key, and one follow, of one of the two newest converged runs: no backup holds them, and the next run makes them again ([statistics.md#rank](statistics.md#rank)) | — | — | v0.10 |
| `derived_state` | ClickHouse | derived | a copy of the checkpoint of one derived table, for SQL readers ([statistics.md#checkpoint](statistics.md#checkpoint)) | — | — | v0.3 |
| `alias_journal` | PostgreSQL | coordination | the rows of the alias tests that ClickHouse does not hold yet ([census.md#alias-journal](census.md#alias-journal)) | — | — | v0.5 |
| `host`, `endpoint`, `relay`, `candidate`, `candidate_day` | PostgreSQL | coordination | a host name; a scheme, port and parent path of a host; a relay URL with its state; a URL waiting for validation | — | — | `host` and `relay` v0.1; `endpoint` and `candidate` v0.3 |
| `cursor`, `batch` | PostgreSQL | coordination | the open gap of one relay; one acknowledged epoch | — | — | v0.1 |
| `refetch` | PostgreSQL | coordination | a stored id that a refetch asks again for a richer body ([collect.md#refetch](collect.md#refetch)) | transient | — | v0.5 |
| `live_journal` | PostgreSQL | coordination | the epochs of live, whole, until a sync of the disk covers them ([flow.md#one-sync](flow.md#one-sync)) | transient; 1 row for each MB of an epoch of the last seconds, at most 512 MB | — | v1.0 |
| `epoch_journal`, `chain_token` | PostgreSQL | coordination | the bodies with their sightings and, from v0.3, the samples of one epoch of collect that is not acknowledged ([flow.md#epoch](flow.md#epoch)); the token that ends every chain query id of collect ([#writer-stopped](#writer-stopped)) | transient; one row for each 5,000 entries of an open epoch, and 1 row | — | v0.2 |
| `job`, `derived`, `richer_rows` | PostgreSQL | coordination | a job; a checkpoint of a derived table; the stored events of a kind that got a richer row ([statistics.md#richer-rows](statistics.md#richer-rows)) | — | — | v0.1, v0.3, v0.3 |
| `collect_fence` | PostgreSQL | coordination | the token that a writer of collect compares when it takes its lock again ([collect.md#collect-fence](collect.md#collect-fence)) | 1 row | — | v0.3 |
| `collect_stop` | PostgreSQL | coordination | the clean-stop mark of collect that the day closure reads ([statistics.md#clean-stop](statistics.md#clean-stop)) | 1 row | — | v0.3 |
| `seen` | PostgreSQL | coordination | what collect has written since its first start: new events, sightings, the relays that gave one, the new events of two days ([api.md#res-status](api.md#res-status)) | 1 row | — | v0.3 |
| `invariant_day`, `repeats` | PostgreSQL | coordination | the invariant checks of one closed insert day ([#write-chain](#write-chain)); the harm counters of one record partition: rows known to repeat a stored key, the last prune since its last compaction, and the end of that one ([#compaction](#compaction)) | — | — | v0.3 |
| `migration_announce`, `part_snapshot`, `backup_proof` | PostgreSQL | coordination | a migration that waits for the schema lock; one active part of a record table, as maintain saw it at its last daily snapshot; the last proof of one backed-up table partition ([#postgresql](#postgresql)) | — | — | v0.3 |
| `own_events`, `own_event_send` | PostgreSQL | coordination | an event that this installation signed, pushed and served ([nip66.md#own-events](nip66.md#own-events)); its delivery to one listed relay | 1 per signing key and address | — | v0.5 |
| `path_pace` | PostgreSQL | coordination | what the last probe said of the network, and the pace of new connections that it carries, while it is broken or the pace is lower than the key ([collect.md#learned-pace](collect.md#learned-pace)) | 1 row at most | — | v0.6 |
| `governor`, `relay_status` | PostgreSQL | coordination | the flow state of collect; the socket, flow, connection and refusal state of one relay, with its day counters (the connection and refusal counters written from v0.3) | 1 row; 1 per relay | — | v0.2 |
| `statement_wait` | PostgreSQL | coordination | since when ClickHouse refuses the statements of one role ([deploy.md#places](deploy.md#places)) | 1 per role | — | v1.0 |
| `alert_state`, `status_hour` | PostgreSQL | coordination | the state of each alert rule and the last delivery to `notify_url` and `heartbeat_url` ([flow.md#alerts](flow.md#alerts)); what the installation received and used in one UTC hour ([flow.md#hours](flow.md#hours)) | 1 per rule; 1 per hour, 9,601 at most | — | v0.3 |

Release: v0.1

<a id="events"></a>
## events: the signed events

One row is one Nostr event. Its id was recomputed and its signature verified at intake ([collect.md#verification](collect.md#verification)). The row is kept at the storage level of its kind ([#levels](#levels)). After a merge, one row per id stays: the richest level, and at equal level the earliest insert; the lowered row of a marked event wins over both ([#marked-level](#marked-level)).

```sql
CREATE TABLE bigbrotr.events (
  kind        UInt16               CODEC(ZSTD(3)),
  pubkey      FixedString(32)      CODEC(ZSTD(3)),
  created_at  UInt64               CODEC(Delta, ZSTD(3)),
  id          FixedString(32)      CODEC(NONE),      -- sha256: does not compress
  sig         FixedString(64)      CODEC(ZSTD(1)),   -- zeros at meta
  tags        Array(Array(String)) CODEC(ZSTD(6)),   -- at meta only d and expiration (#levels)
  content     String               CODEC(ZSTD(6)),   -- '' at lean and meta
  content_len UInt32               CODEC(ZSTD(3)),   -- bytes of content as received, at every level
  level       Enum8('meta' = 10, 'lean' = 20, 'full' = 30) CODEC(ZSTD(1)),
  ins         UInt16               CODEC(ZSTD(3)),   -- insert day of the first body row of this id
  lowered     UInt8 DEFAULT 0      CODEC(ZSTD(1)),   -- 1: a marked event, kept at this level for good (#marked-level); v0.5
  ver         UInt32 MATERIALIZED if(lowered = 1, 16777216 + 65536 * (255 - toUInt8(level)), 65536 * toUInt8(level))
                                  + (65535 - ins) CODEC(ZSTD(1)),
  search_text String MATERIALIZED '' CODEC(ZSTD(3)), -- content of the kinds of the search, '' of the others: maintain
                                                     -- sets the expression, and a comment with the kinds (config.md#search)
  INDEX ins_mm ins TYPE minmax GRANULARITY 1,
  INDEX created_at_mm created_at TYPE minmax GRANULARITY 1,  -- a read of new events by key skips the older parts
  -- the tokens of analyzer v1 (api.md#search), the text of analyzer::v1::SQL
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
         exclude_materialize_skip_indexes_on_merge = 'search_text',  -- until maintain turns search on (config.md#search)
         text_index_max_memory_usage_before_flush = 268435456,  -- 256 MiB
         storage_policy = 'record';
```

The column `search_text` (v0.9) is the content of the kinds of the search, and empty for the others. It is `MATERIALIZED`: a writer names no value for it, and maintain sets its expression and its comment from `[search] kinds` ([config.md#search-kinds](config.md#search-kinds)); the schema file makes it empty. `SELECT *` leaves it out, and no view shows it. The index of the same name is that of text search ([api.md#search](api.md#search)), over the tokens of analyzer v1: its preprocessor is the text of the constant `analyzer::v1::SQL`. The long list of ranges is the property `Extended_Pictographic` of the Unicode 16.0 file `emoji-data.txt`, 78 ranges, for which RE2 has no name; the two last ranges of the first class are the variation selectors: a selector is a mark, and the spaces around it drop it as the marks after a separator. The backslashes are doubled because the expression is a ClickHouse string literal: `'\x{A9}'` would be read as a hex escape. Two settings that name the index keep its data out of the table: `exclude_materialize_skip_indexes_on_merge`, with which the schema file makes the table, and `exclude_materialize_skip_indexes_on_insert` of the user `collect`; maintain sets both while `[search] enabled` is off, and takes both away and builds the index when it is on ([config.md#search](config.md#search)). `text_index_max_memory_usage_before_flush` is 256 MiB for the memory of a merge ([api.md#search](api.md#search)). The column and the index take 82 B per stored event with the default kinds, and 267 B with every kind (measured, [config.md#search-cost](config.md#search-cost)). They and the settings are additive, and the settings, the expression and the comment change at run time, so none is a part of the layout that freezes ([#freeze](#freeze)).

| Column | Why this way |
|---|---|
| `kind` | First in the key: a scan by kind and month is contiguous (the main research read). |
| `pubkey` | Binary, 32 bytes. Inside a kind, the rows of one author are adjacent: profile, follows and timeline per kind read one range. |
| `created_at` | 64 bits, so any signed value enters. `Delta` because it grows inside an author. |
| `id` | The full id is the event key. There is no sequence number. |
| `sig` | Kept at `full` and `lean`. Zeros at `meta`: `ZSTD(1)` makes them almost free and costs nothing on real signatures. |
| `tags` | The exact NIP-01 form, so the id can be computed again from the fields. At `meta` two tags stay ([#levels](#levels)). |
| `content` | The heaviest column. |
| `content_len` | Byte statistics per kind stay exact at every level. |
| `level` | The storage level of the row. Surfaces show it under the same name. |
| `ins` | Rebuilds, statistics and exports select by `ins`, never by `created_at`. |
| `lowered` | 1 for a row that `prune --marked` wrote ([#marked-level](#marked-level)). No view shows it: the level and the marks say what a reader needs. |
| `ver` | Computed, never written. It decides which row survives a merge. |

**The version rule.** Of a row that is not lowered: `ver = 65536 × level + (65535 − ins)`, with `meta = 10`, `lean = 20`, `full = 30`. The richest level always wins. At equal level the earliest insert wins. The gaps of 10 leave room for a level between two levels (for example a `lean` without signature) without a change of the rule. Example: `ins` 20796 is 2026-12-09. A `full` row inserted on day 20830 replaces a `lean` row of day 20796 (2,010,785 > 1,355,459). Of two `full` rows of days 20796 and 20830, the earlier stays (2,010,819 > 2,010,785). Measured on bucket 00 (with the rule's earlier numbers 1, 2, 3; the order is the same): after a second insert of all events with a later `ins` and `OPTIMIZE FINAL`, all 10,466,541 rows kept the first `ins`. Of a lowered row: `ver = 16777216 + 65536 × (255 − level) + (65535 − ins)`, above every row that is not lowered; of two lowered rows the poorer wins. Measured (ClickHouse 26.8.59.11): with a `full` row, its lowered `lean` row and two later `full` rows, one of them with an earlier `ins`, the `lean` row stayed after `FINAL` and after `OPTIMIZE`; without the flag a `full` row stayed.

**`ver` cannot be updated.** `level` feeds `ver`, a key column of the engine, so `ALTER TABLE ... UPDATE level` is refused (code 420, measured, engine checks); an update of `content` alone leaves rows marked `full` with empty content, a false `level`. A row changes level only by a new row: a richer row wins by the rule above; a poorer row replaces a richer one by insert-then-delete ([#prune](#prune)), or as a lowered row ([#marked-level](#marked-level)).

**`ins` of a stored id.** A body row for an id that is already stored carries the `ins` of the stored id, not today. The writer has it from the fallback read on the `events` key `(kind, pubkey, created_at, id)`, which the body in hand fills completely and which returns the stored key with `min(ins)` ([collect.md#fallback-read](collect.md#fallback-read)). For a live copy that the map does not know, the chain reads the key before it writes the epoch ([flow.md#epoch](flow.md#epoch), step 1). Each row that has the insert day of the body takes the stored one: the `events` row and its `tags` rows ([#locators](#locators)). The fallback read does not use `id_index`: that locator is derived and may lag the record. An event can be stored without sightings (provenance `off`, a pruned provenance month, an import that runs): in such a month a copy that `sightings` does not know is asked of `events` too, so it is never written again with today's `ins` ([collect.md#loose-months](collect.md#loose-months)). So `events.ins` is always the insert day of the first body of the id, after any merge. Why: the statistics job decides "new event" by `events.ins` ([statistics.md#new](statistics.md#new)).

**How a stored row becomes richer.** Only a new body row of the same id at a higher level: `bigbrotr refetch` (from v0.5; it asks the relays that hold the id by `ids`, [cli.md#refetch](cli.md#refetch)) or an import of full events ([#import](#import)). A live or history copy of a stored id writes only its sighting: the dedupe map entry and the fallback read do not carry the level, and the NIP-77 local set already holds the id, so the audit never asks for it again ([collect.md#dedupe-map](collect.md#dedupe-map)). One copy is an exception: a live copy, or one of a recovery, that the map does not know, whose stored row the chain finds at a poorer level (the level of its kind was raised after it), writes its body, and that row wins. A lowered row never becomes richer.

**Key.** `(kind, pubkey, created_at, id)`. Measured on bucket 00: 472.5 B per event, 7.0% smaller than the time order `(created_at, id)` at 507.8 B. Reads by id go through `id_index` ([#locators](#locators)); feeds by time and by author through `by_time` and `by_author`.

**Granularity.** 256 rows per granule, in blocks of 16 KiB and more (`min_compress_block_size`, by default 64 KiB): a body by its key opens one granule of each part that can hold it, and a page of events far apart in time opens one for each event. Measured (ClickHouse 26.8.73, 2.6 M events in 79 months, means of 6 pages of 500 events from anywhere in the record; CPU and memory: medians):

| Rows of a granule, smallest block | Rows of a page | Compressed bytes | Bytes from the disk | CPU | Memory | CPU to insert all | Disk |
|---|---|---|---|---|---|---|---|
| 1,024, 64 KiB | 586,684 | 229 MB | 377 MB | 1.23 s | 197 MB | 32.6 s | 1,284 MB |
| 256, 64 KiB | 180,602 | 142 MB | 272 MB | 0.90 s | 166 MB | 47.8 s | 1,300 MB |
| **256, 16 KiB** | 176,036 | 72 MB | 185 MB | 0.85 s | 48 MB | 45.1 s | 1,305 MB |
| 128, 64 KiB | 100,868 | 124 MB | 245 MB | 0.77 s | 48 MB | 66.9 s | 1,308 MB |

With 128 an insert takes twice the CPU of 1,024 for little less to read. 256 has a price, measured on one month of 4.1 M events (1,024 rows with 64 KiB against 256 with 16 KiB, medians of the CPU):

| What | 1,024 | 256 | More |
|---|---|---|---|
| Disk | 800.6 MiB | 830.7 MiB | 3.8% |
| An insert of 20,000 events | 185 ms | 276 ms | 49% |
| An insert of 2 M events in one statement | 15.5 s | 27.4 s | 76% |
| The merge into one part (one run) | 14.6 s | 17.5 s | 20% |
| Reads of all: the bodies for the day job, an export | 1,035 and 1,818 ms | 1,186 and 2,007 ms | 15% and 10% |
| Reads of all: the keys, a month with `FINAL` | 190 and 31 ms | 235 and 48 ms | 24% and 55% |
| The newest page of one relay, 20 requests at once | 5.0 to 5.6 s | 5.9 to 6.6 s | 18% |

An insert costs 5 to 8 µs of CPU more for each event, and in the newest page of a relay the bodies are neighbours, so the finer granule saves nothing there. The key in memory takes about 40 bytes a granule: 25 MB at 167 M events, 0.16 GB at 1 billion and 1.6 GB at 10 billion (estimate); it is read at the first use of a part and stays. The largest kinds of the home are read from it, a row for each granule, so the budget of a visitor reaches about 5 billion events (estimate). A `bloom_filter` on `id` saves 4% of the rows with 6 parts a month and nothing with one, so there is none.

**The index of the times.** `created_at_mm` keeps the least and the greatest `created_at` of each granule. The key alone picks a granule for each author in each part, so a read of new events costs what is stored. The times leave the granules of the older parts out, but for those with an event that is dated in the future. Such a read is that of the live tail ([api.md#archive-relay](api.md#archive-relay)), that of the new events of a walk by arrival ([api.md#arrival](api.md#arrival)), and the chain's own read of the keys of the live copies. All rows of an id have one `created_at`, for it is in the key and in the id: a condition on it takes all of them or none, so the row that wins stays the same. It is no condition on `ins`, which counts days and can differ between two rows of an id before a merge. Measured (ClickHouse 26.8.73, 30 M rows in 10 parts, granules of 1,024 rows, 232 new events): 23 granules in place of 1,979, and 0.05 s in place of 5.8 s on a busy disk. It is in the file that `ins_mm` has already, so a part has no file more: `created_at_mm` takes 35 bytes for 1,000 rows (8.5 with granules of 1,024, measured); an insert of 232 rows took 264 ms with it and 267 ms without (medians of 40 in turn).

**Partition.** The month of `created_at` only ([#partitions](#partitions)). No kind list is part of any key or partition expression.

**Replaceable and addressable events.** Every version is kept. The current version is chosen at read time ([#current-state](#current-state)).

Release: v0.1 (table). The columns, types, key, `level` values and the version rule, and the partition granularity, codecs and fsync settings, are settled at the tag `0.1.0`; all frozen at v1.0 ([#freeze](#freeze)).

<a id="levels"></a>
## Storage levels on disk

The installer sets a level per kind in `bigbrotr.toml` ([config.md#levels](config.md#levels)). The level is a filter at write time. The id and the signature are always checked on the whole event before the level removes anything.

| Level | Value | `content` | `tags` | `sig` | Rows in `tags`, `sightings` | Bytes per event in `events` |
|---|---|---|---|---|---|---|
| `full` | 30 | kept | kept | kept | yes, yes | 447.1 (measured, test corpus) |
| `lean` | 20 | `''` | kept | kept | yes, yes | about 169 (estimate: 447.1 measured minus the 278.4 of `content`) |
| `meta` | 10 | `''` | only `d` (addressable kinds) and `expiration` | zeros | only `d`, yes | about 42 (estimate: id 31.9 + pubkey 7.1 + created_at 2.2 + small columns 0.7), and the `d` of an addressable event: 40 B on average before compression (measured, 109,954 events of bucket 00) |
| `skip` | — | not written | — | — | no, no | 0; the session counts the event (`skipped` in `sessions.rejected`) |

The level of each kind comes from `[collect.kinds]` with the precedence kind > range > `encrypted` > class > `default` ([config.md#kinds](config.md#kinds)). The defaults: `encrypted = "lean"` (the kinds whose content is ciphertext by their NIP, [config.md#encrypted](config.md#encrypted)), `default = "full"`, ephemeral kinds (20000 to 29999) `skip`. With `content_max` a large content of a kind that people do not read is stored `lean` too ([config.md#content-max](config.md#content-max)). An ephemeral kind that a rule names by number or range is stored live only; its coverage is always `unknown`.

Why `lean` keeps the signature: if the content comes back later from another source, the id and the signature can be checked without trust. The signature is not stored a second time anywhere: the dedupe map in RAM keeps only its fingerprint, the first 8 bytes of SHA-256 over the 64 signature bytes, so a later copy with another signature gets a full check ([collect.md#dedupe-map](collect.md#dedupe-map), [collect.md#verification](collect.md#verification)).

Why `meta` keeps two tags: the first `d` tag of an addressable event is a part of its address, and the first `expiration` tag is its mark `expired`; each stays as its first two elements, so a `["d"]` with no value stays `["d"]`. Without them a `meta` row shows an expired event, or one deleted by its address, with no mark, and the current version of the address falls back to an older one. In SQL:

```sql
arrayMap(n -> arraySlice(arrayFirst(t -> t[1] = n, tags), 1, 2),
         arrayFilter(n -> has(arrayMap(t -> t[1], tags), n),
                     if(kind BETWEEN 30000 AND 39999, ['d', 'expiration'], ['expiration'])))
```

What a level change does to stored rows:

- A raised level applies to new events and to imports. Stored rows become richer only through `bigbrotr refetch` (v0.5) or an import of full events ([#events](#events)), with the stored `ins`; nothing is deleted. Before v0.5, `config check` says exactly this and prints no count of rows that will become richer ([config.md#config-check](config.md#config-check)). The derived tables that read the tags or the content of a kind are rebuilt after its rows became richer ([statistics.md#richer-rows](statistics.md#richer-rows)).
- A lowered level changes only new rows. Old rows stay until `bigbrotr prune --kinds <list> --to lean|meta` rewrites them ([#prune](#prune)).
- `prune --marked --to lean|meta` (v0.5) lowers the stored rows of marked events: [#marked-level](#marked-level).

Release: v0.1 (levels); v0.3 (`encrypted` group and its default); v0.5 (`refetch`)

<a id="kind-groups"></a>
## Bytes per kind group

Where the bytes of a stored event are. `config check`, the `init` summary and the sizing of [deploy.md#sizing](deploy.md#sizing) estimate per kind group from this table, not from an average per level: the content is very unequal between kinds. The binary reads the table of bytes per kind from the header of the shipped `config/seeds.txt` ([census.md#seeds](census.md#seeds)); the project refreshes it with the seed list before each release, from its staging instance. A URL outside the seed list has no rate in the header: the estimate says "unknown until 24 h of collection".

Shares of events and of raw content bytes (measured, buckets 00 and 01, 20,930,327 events, 1,805 distinct kinds). Compressed content per event of all kinds (measured, bucket 00, the content as Parquet ZSTD level 6 ordered by kind, a proxy for the `content ZSTD(6)` column: 299 B against the 278.4 B that ClickHouse stores, within 8%):

| Group | Kinds | Events | Raw content | Compressed content, share of all |
|---|---|---|---|---|
| `encrypted` | 4, 13, 445, 1059, 1234, 7374 to 7376, 10013, 17375, 30024, 31234: the list of [config.md#encrypted](config.md#encrypted) (30024 was measured apart: 430 events, 0.002%, no change at this precision) | 9.79% | 43.46% | 59.5% (178 of 299 B) |
| of which 4 and 1059 | NIP-04 direct message, NIP-59 gift wrap | 8.81% | 42.21% | 57.9% (173 B) |
| application data and binary | 30078, 1000, 334 (default level: the `default`) | 2.56% | 16.00% | about 18% (about 53 B, estimate by difference) |
| eight social kinds | 0, 1, 3, 5, 6, 7, 9735, 10002 | 75.8% | 20.9% | not measured apart |
| kind 7 (reactions) | | 23.1% | 0.12% | — |
| ephemeral | 20000 to 29999 | 0.76% | 0.32% | — (default `skip`) |
| all kinds | | 100% | 100% (539 B raw per event on the whole test corpus) | 299 B proxy; 278.4 B in ClickHouse |

The `encrypted` shares agree with the 9.8% of events and 43.5% of raw content bytes of [config.md#encrypted](config.md#encrypted) (same sample, rounded). The compressed share (59.5%) is higher than the raw share because ciphertext does not compress, while text does. Fifteen kinds hold 90% of events, 64 hold 99%, 265 hold 99.9% (measured, same sample). Text kinds with large content are in no group (kind 1: 15.02% of the content bytes of the whole test corpus; DVM results 6300 and 6314: 5.83% and 1.41%).

<a id="kind-group-ids"></a>**The groups that the estimate uses.** Every stored kind is in one group: `encrypted` (the list of [config.md#encrypted](config.md#encrypted)), `app` (30078, 1000, 334), `social` (0, 1, 3, 5, 6, 7, 9735, 10002), `other` (every other kind). Ephemeral kinds are `skip` at the default levels and in no group. The bytes per event of a group are the bytes on disk of its `events` rows over its events: the rows of the group's kinds copied into a scratch table with the DDL of `events`, merged with `OPTIMIZE FINAL`, and `sum(bytes_on_disk)` of its active parts over its rows. The bytes per event in total are `sum(bytes_on_disk)` of the active parts of every table of the database `bigbrotr` but the working tables of the jobs ([statistics.md#working-new](statistics.md#working-new), with their `_slice`, `_next` and `_part`: they hold the rows of the last run, not of the record) over the distinct events. Neither number has the column `search_text` and its text index: the estimate adds the cost of the search by itself ([config.md#search-cost](config.md#search-cost)). The header of the seed list ([census.md#seeds](census.md#seeds)), the `init` estimate ([cli.md#init](cli.md#init)) and the check of [../EXIT.md#v1.0](../EXIT.md#v1.0) row 4 all use this definition.

Bytes per stored event by what is kept (estimate, from the measured coefficients above and in [#sizes](#sizes)). "Other" is sightings 67 B (52.1 measured plus about 15 B for millisecond times: 9.69 × 1.53 B, [#codecs](#codecs)), locators and statistics 117 B (80 B at `meta`: of `tags` only the `d` rows of addressable events), other record rows 15 B:

| What is kept | `events` per event | Total per event |
|---|---|---|
| every kind `full` | 447 (measured) | 646 |
| the defaults: `encrypted = "lean"`, all else `full` | 447 − 278 × 0.595 = 282 | 481 |
| no content anywhere (`lean`) | 169 | 368 |
| index only (`meta`) | 42 | 204 |

Provenance `off` removes the 67 B of sightings: 10% of the first total, 14% at the defaults, 33% at `meta` (estimate).

A slow volume for old data needs no kind list: whole months move by age with `TTL ... TO VOLUME` or `MOVE PARTITION` (a later row; trigger: a user with a second disk class asks).

Release: v0.3 (the table of bytes per kind in the seed list header; exit check in the 7-day run, a row of [../EXIT.md#v1.0](../EXIT.md#v1.0): the bytes per event of each kind group that holds at least 1% of the events, and the bytes per event in total, are each inside the range that `init` prints, or within 30% of its middle, that of the two printed numbers; so a group with one number has ±30% of it)

<a id="kind-registry"></a>
## The kind registry

One file names the kinds: `config/kinds.tsv`, shipped in the binary as the seed list is ([census.md#seeds](census.md#seeds)). It is the only list of kinds of the product. A line is one kind or one closed range of kinds, with tab-separated fields:

| Field | Meaning |
|---|---|
| `kind` | a number, or a range `first-last`; a single kind wins over a range that holds it. The lines of one kind are in ascending order, and so are the ranges, which never overlap |
| `name` | the name of the kind in its NIP, in lower case ("short text note") |
| `nip` | the NIP that defines the kind, as its number or letters (`01`, `65`, `B0`); empty when no NIP of the NIPs repository defines it |
| `family` | one word of a closed list, for a readable picture of the traffic: `profile`, `note`, `reaction`, `message`, `list`, `payment`, `relay`, `moderation`, `media`, `market`, `group`, `machine`, `other` (start list; the file is the authority) |
| `marks` | zero or more of `encrypted` (the storage group of [config.md#encrypted](config.md#encrypted)), `restricted` (the set of [collect.md#restricted](collect.md#restricted)), `text` (the default kinds of the search, [config.md#search-kinds](config.md#search-kinds)) and `one_time_key` (a fresh key signs each event, so it makes no author: [statistics.md#author-kind](statistics.md#author-kind)), in this order, separated by a space; only on a line of one kind |

The names come from the kind table of the NIPs README in its last form (commit `8efedb1263`, 2026-12-13) and from the list that replaced it, `nostr-protocol/registry-of-kinds` (read at `c3fb60fe13`), with the kinds of NIP-90, which neither lists, and the name of kind 9010 from NIP-29; a status that a list puts beside a name, such as "(deprecated)", is no part of the name. The NIP is the one whose text defines the kind: NIP-10 for kind 1, NIP-65 for kind 10002.

A kind that no line names has the family `other`, no NIP, no name and no mark. The NIP-01 class of a kind (regular, replaceable, addressable, ephemeral) is not in the file: it follows from the number.

**One list.** `core::kinds` reads the file at compile time, so a line that is not in this form, or a kind on two lines, stops the build and names the line; no run reads the file, and an installation cannot change it: an operator sets levels ([config.md#kinds](config.md#kinds)), never what a kind is. It gives every surface the name, the NIP and the family of a kind: the CLI, the documents of the API and the pages print a kind with them, and `bigbrotr.kinds/1` is the file itself with the levels of the installation ([api.md#res-kinds](api.md#res-kinds)). The `encrypted` group, the `restricted` set and the default kinds of the search are the lines with that mark: `core::policy` and the configuration read them from here and hold no list of their own, the job SQL takes the restricted kinds as a parameter (`{restricted}`), and the view `bb.presence` reads the mark from the table `kinds` below. The kinds with `one_time_key` are the view `one_time_kinds` over the same table, which every statement about authors reads. The test `kinds::one_list` reads the file and fails when the `encrypted` lines differ from the table of [config.md#encrypted](config.md#encrypted), when the `restricted` lines differ from the four kinds of [collect.md#restricted](collect.md#restricted), when the `text` lines differ from the table of [config.md#search-kinds](config.md#search-kinds), when the `one_time_key` lines are not 445 and 1059, or when code outside `core::kinds` and the tests holds one of the first three sets as a list of its own; the test `no_rule_about_authors_names_a_kind` fails when a job writes the number of a `one_time_key` kind in a rule about authors. The `restricted` set is part of the logical model ([#freeze](#freeze)): the file changes it only by a plan pull request, as before.

```sql
CREATE TABLE bigbrotr.kinds (               -- the rows of config/kinds.tsv, one per kind; ranges written out
  kind   UInt16,
  name   String,
  nip    LowCardinality(String),
  family LowCardinality(String),
  marks  Array(LowCardinality(String))
) ENGINE = MergeTree ORDER BY kind
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';
```

`migrate` writes the table from the file of its build at every run but `--dry-run`, under its lock, with nothing pending too: after it the table holds exactly the kinds of the file. A run that finds them there writes nothing; else the new rows take the place of the old ones in one statement (`EXCHANGE TABLES`), so no reader finds a part of the list. ClickHouse syncs no rename of a table, so a change of a setting to the value that it has follows: ClickHouse writes the definition again and syncs that, and the journals of ext4 and XFS take the exchange along ([code.md#power-cut](code.md#power-cut), form `exchange`). Without it a power cut in the seconds after `migrate` brings the old list back, and nothing writes the new one before the next `migrate`. `restore` writes it the same way, so the backup does not hold it. SQL readers join it by `kind`; `bb.kind_day` gives `name`, `nip` and `family` beside each kind, so events and content bytes by NIP and by family are one `GROUP BY` of a small read (q-109). A kind with no row reads `other`. A release that moves a kind to another family or NIP changes the answers that group by them from that release on; `author_volume_month` runs again for the months of that kind ([statistics.md#author-volume-rerun](statistics.md#author-volume-rerun)).

Release: v0.4

<a id="sightings"></a>
## sightings: who had what, and since when

One row means: the address of relay R returned bytes whose recomputed id is E (`live`, `req`), or announced E in a NIP-77 set (`neg`), or an import says so. `first_seen` is the first time, in milliseconds. A sighting is written only after its body is in `events`.

```sql
CREATE TABLE bigbrotr.sightings (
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
```

| Column | Why this way |
|---|---|
| `created_at`, `id` | First in the key. A month or a NIP-77 window is one contiguous range; "which relays had E" reads one granule. |
| `relay` | Registry number of the address that produced the row, 4 bytes, never reused, even after a restore. Imports included: an imported row names the address the source names. An address that is, or later becomes, an alias keeps its own rows; reads count them under its canonical relay through the relay map ([#canonical](#canonical)). So an alias decision is never written into the record, and a wrong one is undone by one map row. |
| `method` | The evidence class, in the key, so the first time of each class stays. `live`: arrived on a live subscription. `req`: served on request. `neg`: only announced in a NIP-77 set; it means "announced", not "served" ([collect.md#nip77](collect.md#nip77)). `import`: an imported row whose source names no live method (a JSONL dump, [#import](#import)). The three `*_auth` values are the same classes seen after NIP-42 AUTH; they are written only when `[collect] auth = "on"` ([collect.md#auth](collect.md#auth)). Surfaces show them as the base method plus `access = 'auth'`. |
| `src` | The source of the row, in the key: `0` for this installation, `N` for the import run `imports.id = N`. An imported row never takes the key of a local row, so it never replaces a local `first_seen`, and one import is removed with one delete `WHERE src = N` ([#import](#import)). Cost: 0.0007 B per sighting (measured on bucket 00, one value in this key position); a few values per event stay near that. |
| `first_seen` | The merge keeps the minimum per key. Milliseconds keep the order between relays; seconds would turn half of the comparisons into ties. |
| `ins` | The merge keeps the minimum: the insert day of the first row of this key. |
| `kind` | Copied from the event, so counts per kind and relay need no join. |

**What reads do with `src`.** Local evidence is `src = 0`. Presence, the relay statistics and `bb.sighting` count imported rows as evidence that the relay had the event and name them "imported" ([#presence](#presence), [#views](#views)). Every time statistic (delay, lead, spread) reads only `src = 0` rows of method `live`: a time from another installation or an archive is not an arrival here ([statistics.md#delay-first](statistics.md#delay-first)). The first and last times seen on a relay (`relay_span`) read only `src = 0` rows ([statistics.md#relay-span](statistics.md#relay-span)). Sessions are local only, so absence is local evidence only.

**Granularity.** 2,048 rows per granule, in blocks of 64 KiB and more (the default of the engine). "Who had this id?" is the read that collect makes most, and each id opens a granule in each part of its month. Measured (ClickHouse 26.8.73, 9 M rows of one month in 3 parts, one thread, the files in memory, half of the ids absent; bytes from the files and CPU, medians; two values are two tables with the same settings):

| Rows of a granule, smallest block | 200 ids | 2,000 ids | Export of all, `FINAL` | Merge into one part | Disk |
|---|---|---|---|---|---|
| 8,192, 64 KiB | 39 MB, 72 and 78 ms | 55 MB, 185 and 187 ms | 1.13 and 1.08 s | 1.91 and 2.02 s | 96.2 MiB |
| **2,048, 64 KiB** | 17 MB, 36 ms | 54 MB, 167 ms | 1.01 s | 2.03 s | 104.4 MiB |
| 2,048, 16 KiB | 16 MB, 37 ms | 54 MB, 138 ms | 0.99 s | 2.20 s | 107.3 MiB |
| 1,024, 64 KiB | 13 MB, 38 ms | 53 MB, 150 ms | 1.09 s | 2.36 s | 107.7 MiB |
| 1,024, 16 KiB | 9 MB, 28 ms | 51 MB, 139 ms | 1.09 s | not measured | 111.4 MiB |
| 8,192, 16 KiB | 39 MB, 66 ms | 55 MB, 181 ms | 1.11 s | not measured | 96.5 MiB |

The reads by time cost the CPU that they did and a third to a half of the rows: an hour of a busy relay 18,432 rows for 40,960, a day of a quiet one 128,000 for 303,104. An insert of 20,000 events with their 120,000 sightings takes 56 ms of CPU, as it did (56 and 57 ms, 60 runs each). The key in memory takes about 33 bytes a granule (measured on a month of real rows): 330 MB at 20 G sightings, for 85 MB with 8,192 and 630 MB with 1,024, and 1.6 GB at the 97 G sightings of 10 billion events (estimate). `relay_set` (below) has a set for each granule, so the newest sighting of one relay reads 2.2 MB in place of 1.4, 14 ms in place of 10.

**The reads of one relay.** The key starts with `created_at`, so the rows of one relay lie in every month. The skip index `relay_set` keeps the set of relays of each granule, and a read `WHERE relay = R` skips the granules without R, in its estimate too ([api.md#read-paths](api.md#read-paths)). Measured on one month of 31.2 M rows and 1,300 relays, the newest 101 rows of one relay:

| Rows of the relay | No index | `relay_set` | Projection of row positions by (`relay`, `created_at`) |
|---|---|---|---|
| 31 | 31.2 M rows read, 129 ms CPU | 0.25 M, 21 ms | 4.1 M, 34 ms |
| 162 | 26.7 M, 125 ms | 1.19 M, 38 ms | 5.0 M, 54 ms |
| 115,711 | 0.25 M, 13 ms | 0.25 M, 20 ms | 0.25 M, 12 ms |
| Merge, CPU for 1,000 rows | 302 us | 311 us | 461 us |
| Disk | 469.6 MiB | 471.4 MiB | 687.1 MiB |

An insert of 24,455 rows takes 17.9, 18.4 and 19.9 ms of CPU. A key that starts with `relay` is not an option: "which relays had E" and the window of a NIP-77 session would read the rows of every relay.

**One time per sighting.** A sighting keeps one time: the first time on that relay, with its method. There is no "last seen" column. A last time would change at every pass and rewrite the table. "Is it still there?" is answered by `sessions` (which relay and window was checked, with what result) and `transitions` (`gone`, `back`) ([#presence](#presence)).

**Repeats.** A copy from the same address on a later day is the same key. It is not a new sighting: the merge keeps the earliest `first_seen` and `ins`, and the statistics job does not count it ([statistics.md#new](statistics.md#new)). Measured on bucket 00: three full copies of all sightings, then `OPTIMIZE FINAL` per partition: 241,554,259 rows, the original count; 100,000 of 100,000 sample keys kept the earliest `first_seen` and `ins`.

**No other provenance form.** One row per sighting is the record. There is no bitmap, no array of relays per event, no copy ordered by relay, no projection by relay. Measured on bucket 00, bytes per sighting: arrays per event 2.89, set union 1.91, bitmaps 0.53 plus an ordinal map, a copy ordered by relay 30.6, a projection by relay +35.4. The row table loses nothing and keeps the earliest time per class. The relay questions are answered by the per-relay statistics tables ([statistics.md](statistics.md)). Bitmaps stay a reserved row; the trigger: a question that needs set operations on many relays at once.

**No author column.** `pk8` in `sightings` costs 0.475 B per row (measured, month 2026-03), but the author is not in the key, so "relays of an author" would still scan a month. The table `author_relay` answers it by key ([statistics.md#author-relay](statistics.md#author-relay)).

**Provenance `off`.** No sighting row is written and no relay link is kept ([config.md#provenance](config.md#provenance)). Provenance can be turned off and on again; `config_log` records each period. A period without provenance reads "not recorded", never "zero relays" ([#views](#views)). Without sightings, a NIP-77 session compares the relay's set against the global id set from `events` for the window (no per-relay local set), and the known read asks `events` ([collect.md#loose-months](collect.md#loose-months)).

Bytes per row (measured): 3.00 B per address row on the whole test corpus (23.08 rows per event, 69.3 B per event); 5.38 B per row when the rows of one canonical relay are merged (9.69 rows per event, 52.1 B per event: the id repeats less). The `id` column costs 3.4 B of the 5.38. Live collection never connects an address already known as an alias, so live rows are close to one per canonical relay; an import keeps the address rows of its source ([#import](#import)). The `first_seen` of the test corpus is a crawl time in whole seconds; live times in milliseconds cost 1.53 B more per row (measured on the live staging record, 19 relays, [#codecs](#codecs); the full-density month measured 2.57 B for `first_seen` in milliseconds against 1.26 B in seconds). On that month (synthetic, 23.08 address rows per event, merged into one part) a row took 5.23 B, not the 4.53 B of 3.00 + 1.53: `relay` 0.90 B against 0.48, and `method` 0.22 B because the generator draws it at random (measured; without `method` about 5.0 B, estimate).

Release: v0.1. The columns, types, key, `method` values and `src` meaning, and the partition granularity, codecs and fsync settings, are settled at the tag `0.1.0`; all frozen at v1.0 ([#freeze](#freeze)).

<a id="sessions"></a>
## sessions: the proof of coverage

"We do not have it" and "we did not ask" are two answers. `sessions` is the only proof of coverage: what was asked of which relay, with which filter, over which window, and how it ended. One row is written at open with `ended = 0` (1970-01-01); the final row has the close time in `ended`, so it replaces the open row in the merge. A history session that asked its relay nothing has no row ([collect.md#asked](collect.md#asked)).

```sql
CREATE TABLE bigbrotr.sessions (
  id      UInt64 CODEC(LZ4),                        -- PostgreSQL sequence session_id, never reused
  relay   UInt32 CODEC(LZ4),
  access  Enum8('anon' = 1, 'auth' = 2) CODEC(LZ4),
  method  Enum8('live' = 1, 'req' = 2, 'neg' = 3) CODEC(LZ4),
  filter  String CODEC(ZSTD(3)),                    -- the filter as JSON, with the kinds the config skips (or keeps: collect.md#sessions)
  t_from  UInt64 CODEC(LZ4),                        -- created_at window, req and neg
  t_to    UInt64 CODEC(LZ4),
  started DateTime64(3) CODEC(LZ4),                 -- arrival window, live
  ended   DateTime64(3) CODEC(LZ4),
  ins     UInt16 DEFAULT toUInt16(toDate(ended, 'UTC')) CODEC(LZ4), -- insert day of the row: that of the epoch that wrote it
  found   UInt64 CODEC(LZ4),                        -- copies found; neg: of its samples and of the bodies that it asked
  missing UInt64 CODEC(LZ4),                        -- neg: ids unserved by the relay (collect.md#nip77)
  remote_ids UInt64 CODEC(LZ4),                     -- neg: size of the relay's set for the finished pieces; 0 for req and live
  bytes    UInt64 CODEC(LZ4),                       -- bytes received in the session
  messages UInt64 CODEC(LZ4),                       -- relay messages received
  pages    UInt32 CODEC(LZ4),                       -- REQ pages or NEG-MSG rounds
  rejected Map(LowCardinality(String), UInt32) CODEC(LZ4), -- copies not stored, by reason: reject reasons (too_large:<kind> per kind), skipped, out_of_filter
  unserved Array(FixedString(32)) CODEC(ZSTD(3)),   -- neg: the first 100 unserved ids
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
```

<a id="session-day"></a>**The day of a session is the insert day of its final row, `ins`,** not the UTC day of `ended`. A final row waits up to 300 s for the cold rows of its relay ([flow.md#cold-wait](flow.md#cold-wait)), so that of a session which ended just before midnight can come after its day is closed; and the start after a crash gives a session an `ended` of the past, with the insert day of the start. A closed insert day gets no row any more, so what is counted "of a day" or "up to a cut" takes `ins`, as for the events: the coverage, its denominators and [session_span](#session-span), the audits with their `transitions` and `retention` rows, and the monthly runs. A question about an instant takes `ended`: presence, and the sessions of a relay. Tests: `days_equal_a_rebuild`, `a_final_row_has_its_insert_day`.

<a id="sessions-key"></a>The key starts with the month of `started`, and `ended` has an index: so the sessions of an hour, and the open ones, are found without the months before, in the biggest part too. The page of an event asks for those, to name the session of each sighting: with 2.4 million sessions of a year and an event of the last hour on 700 relays that read takes 60 ms of CPU, and 215 with the key `(relay, method, id)`; a read of all sessions of one relay takes a granule of each month, 22 in place of 11 (measured). Test: `versions::older_sessions_cost_nothing`. A last row replaces its open row only in one month, so **every writer gives both rows of a session the same `started`**, also when the session ends in a later month: collect takes it once, when the session opens, and the start after a crash or a stop that gave up copies it from the open row. Test: `chain_1::a_session_over_the_end_of_a_month`.

| `status` | What happened | Does it cover the window? |
|---|---|---|
| `open` | In progress (the row written at open) | not yet |
| `ok` | `req`: the last page was empty. `neg`: complete, with `missing` at most 1% of its need ids, or `missing` below 10. `live`: closed cleanly | all of it |
| `interrupted` | Socket dropped, crash, generic `CLOSED`; a live recovery, also at its `EOSE` ([collect.md#live](collect.md#live)) | up to the point reached; a live recovery: no |
| `saturated` | More events in one second than the page limit, even split by kind | all except that second |
| `refused_auth` | `CLOSED` with `auth-required` or `restricted` | no |
| `refused_size` | Too many results for NIP-77 even at the smallest window | no |
| `refused_age` | NIP-77 refused for the age of the window | no |
| `refused` | The host pause began (`CLOSED rate-limited:`, or a refusal that stopped the next request, [collect.md#backoff](collect.md#backoff)) | up to the point reached |
| `violation` | Events outside the filter above 1% of a page, more than 1% bad ids or signatures, or unserved ids above 1% of the relay's set and at least 10 in a second `neg` session ([collect.md#nip77](collect.md#nip77)) | no |
| `no_credit` | Stopped by the governor; a `neg` session also when its visit ended before its window ([collect.md#nip77](collect.md#nip77), "Pieces") | up to the point reached; `neg`: the stretch of its finished pieces when its visit ended, else no |
| `inconsistent` | Two answers of the relay do not agree: a spot check got by id a sampled NIP-77 have id, or a sampled known id that a REQ walk did not return ([collect.md#spot-checks](collect.md#spot-checks)) | no |

The eleven values and their numbers are the list of [collect.md#sessions](collect.md#sessions). "Up to the point reached": the walk goes from newest to oldest, so at close the final row writes `t_from` = the oldest `created_at` covered by both a complete page and the last passed spot check. A `neg` session whose visit ended first writes the bottom of its finished pieces in `t_from`; if it stops before the end in any other way, the final row sets `t_from = t_to` and covers nothing ([collect.md#sessions](collect.md#sessions)). Its unserved ids do not stop it unless those that count against the relay are above 1% of the relay's set and at least 10: an `ok` `neg` row covers its window with its count in `missing` and the first 100 in `unserved` ([collect.md#nip77](collect.md#nip77)), and proves no absence of them ([#presence](#presence)). A final row with status `refused_auth`, `refused_size`, `refused_age`, `violation` or `inconsistent` also sets `t_from = t_to`, so the written window is always exactly what the session covers. The asked window is a separate fact: the `since` and `until` of the `filter` JSON. Coverage and the presence reason `refused` find a session that covered nothing by its asked window ([#presence](#presence), [statistics.md#coverage](statistics.md#coverage)). A live recovery is the `req` row whose `t_to` (its `until` + 1) is above the second of its `started`; it covers nothing, and from v0.2 history asks its asked window again ([collect.md#recovery-windows](collect.md#recovery-windows)). `remote_ids` of a `neg` session is the size of the relay's set for the pieces that the session finished, as the reconciliation gives it: their local ids − `have` + `need`, each id once ([collect.md#nip77](collect.md#nip77)); it is the denominator of the NIP-77 bytes per id. A live session that stops reading its socket for longer than the pause limit of [collect.md#live](collect.md#live) ends `interrupted` at the instant reading stopped, so its window never covers events the relay dropped while it waited. The keys of `rejected` are the closed list of reject reasons of [collect.md#verification](collect.md#verification), plus `skipped` (a kind at level `skip`) and `out_of_filter`. A certificate error is a connection failure, so no session exists over an invalid certificate ([collect.md#dial-guard](collect.md#dial-guard)); the certificate facts are in the census `ssl` check ([census.md#checks](census.md#checks)). After an unclean stop, `collect` closes the open sessions as `interrupted` at the watermark W ([flow.md#epoch](flow.md#epoch)). `missing_known` of a `req` session is the size of the set that its spot check samples from ([collect.md#spot-checks](collect.md#spot-checks)): the whole count, not the sample of at most 20 for each month, so the spot checks of paged relays can later be scaled to an estimate of what they no longer serve (a `later` row of [statistics.md#later](statistics.md#later)).

<a id="lost-month"></a>**A lost month.** A restore can lose a month of the record ([deploy.md#damaged-backup](deploy.md#damaged-backup)). Then no row may say any more that the month was covered. So the restore changes `sessions` in two ways: the written window of each `req` and `neg` row that meets the month loses the part in it (a window on both sides of the month keeps the newer part), and each relay with a session in that month or since gets one more `req` row, `interrupted`, with `t_from = t_to`, whose `filter` has the month as `since` and `until` and the key `"lost":true`. That row says what is true: the relay was asked for this window and it is not covered. It is a recovery of the gap kind, so the history plan of collect asks its window again, also of a relay whose history is at its end. Its `ended` is the end of the newest session of the record, so no session is beyond the data. `bb.coverage` shows such a row as it shows any recovery that gave nothing.

<a id="session-bytes"></a>**What `bytes` counts.** The payload bytes of every text message that the relay sent for the session, as received after TLS and without the WebSocket frame headers (no compression is negotiated, so there is no other size), whatever the message holds: a new or a known copy, an event of a kind at `skip`, a reject, the bytes read of a message above the message limit, an `EOSE`, a `CLOSED`, a `NOTICE`, an `AUTH`, an `OK`, a `COUNT`, a `NEG-MSG`. `messages` counts the same messages. Each one counts once, in one session:

- on the live socket, a message of a subscription in the session of that subscription, and any other (it names no subscription, or one that has no session now) in the live session; while none runs, in the next live session of the relay;
- on the history socket, a message in the session that reads it, also a late one of an earlier request; during an `AUTH`, in the session after it.

In no session:

- what collect sent; pings, pongs, close frames, binary messages and the upgrade;
- a message that the actor had not read when the socket ended: one that the end cuts, each one behind the last message read, and one that is no UTF-8, which ends the socket. Of a message above the message limit the bytes read count all the same: on the live socket all of them, on the history socket from its first 128 B on;
- the messages that wait for a next session when the actor of the relay ends: collect stops, the relay is removed, it gets or loses its live place ([collect.md#relays](collect.md#relays)), or the 403 rule holds its host ([collect.md#backoff](collect.md#backoff), rule 7);
- a session that the start repair closed: its row keeps 0.

<a id="fetch-bytes"></a>**The bodies asked by id stay outside `bytes`.** The bodies that a NIP-77 session asks count in its `found`, and no row counts their bytes; a refetch and the probe have no session row at all. Why: `bytes` over `remote_ids` of a `neg` row is the cost of an id ([collect.md#nip77](collect.md#nip77)), and most ids need no body. Their bytes are in the counter `bb_net_received_bytes_total`, by method, which counts every byte read from the sockets after TLS, frame headers included. That counter, and not `sessions`, is what the monthly transfer counts against `transfer_per_month` ([flow.md#transfer](flow.md#transfer)), and what the governor and `status` read.

So `bytes / messages` is the mean size of a message, and `bytes / found` is not the size of a copy: `found` holds the new and the known copies, not the skipped events and the rejects, whose bytes count. For a live session the difference is large, because live asks for every kind ([collect.md#live](collect.md#live)) and a relay can send far more ephemeral events than events to keep: in 5 live sessions of one busy relay, 87% of 298,833 messages were skipped events, so the same rows give 3.3 KB per message and 25.6 KB per copy found (measured on staging, 2026-12-23).

Tests: `session::each_byte_in_one_session`, `session::counts_before_the_start`, `session::ended_before_the_start`, `session::counts_a_message_without_a_permit`, `neg::remote_ids` (the source of truth is the log of a tap in front of the relay).

Release: v0.1; `remote_ids` v0.2; the meaning of the columns and status values (`inconsistent` and `remote_ids` included) and the codecs are settled at the tag `0.1.0`; all frozen at v1.0; `compared` is an additive column of v0.5; `missing_known` an additive column of v0.3: the count of missing known ids of a `req` session ([collect.md#spot-checks](collect.md#spot-checks)), of which each spot check samples at most 20 for each month, so a loss on a paged relay can later be estimated from the whole count ([statistics.md#later](statistics.md#later)). Open: sessions bytes per day, measured in the 72 h run, a row of [../EXIT.md#v1.0](../EXIT.md#v1.0); the soak on staging reports it earlier ([code.md#staging](code.md#staging)).

<a id="transitions"></a>
## transitions and retention: what a relay stopped serving

Many relays keep events for a limited time. For such a relay every sighting older than its horizon ends at the next audit, so one row per gone event would grow toward the size of `sightings`. Two tables record what is gone instead: one **retention** fact per horizon that an `ok` audit session found for the common case (everything below it is gone), and one **transition** row per event only for a hole inside the retained range, or for a return.

```sql
-- One row per horizon that an ok audit session (neg, anonymous or auth) found: of the whole relay, or of one kind
CREATE TABLE bigbrotr.retention (
  relay   UInt32         CODEC(ZSTD(3)),
  at      DateTime64(3)  CODEC(ZSTD(3)),   -- start of the session
  ended   DateTime64(3)  DEFAULT at CODEC(ZSTD(3)),   -- its end
  session UInt64         CODEC(ZSTD(3)),
  access  Enum8('anon' = 1, 'auth' = 2) CODEC(LZ4),
  t_from  UInt64         CODEC(ZSTD(3)),   -- start of the audited window
  t_min   UInt64         CODEC(ZSTD(3)),   -- the relay holds nothing with created_at in [t_from, t_min), but of skipped
  n       UInt64         CODEC(ZSTD(3)),   -- ids of the local set in [t_from, t_min) proven gone: since the last horizon
  skipped Array(Tuple(UInt16, UInt16)) CODEC(ZSTD(3)),   -- the runs of kinds of which the row says nothing
  kind    Nullable(UInt16) MATERIALIZED if(arraySum(k -> toUInt32(k.2) - k.1 + 1, skipped) = 65535, toUInt16(if(skipped[1].1 = 1, 0, skipped[1].2 + 1)), NULL)
                         CODEC(ZSTD(3)),   -- of a row of one kind alone
  ins     UInt16 DEFAULT toUInt16(toDate(at, 'UTC')) CODEC(ZSTD(3))   -- insert day, as sessions.ins
) ENGINE = ReplacingMergeTree
PRIMARY KEY (relay, at)
ORDER BY (relay, at, sipHash64(tuple(ended, session, access, t_from, t_min, n, skipped, kind, ins)))   -- the whole row: #retention-key
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row per event: a hole inside the retained range (gone), or a return (back)
CREATE TABLE bigbrotr.transitions (
  created_at UInt64                        CODEC(Delta, ZSTD(3)),
  id         FixedString(32)               CODEC(ZSTD(3)),
  relay      UInt32                        CODEC(ZSTD(3)),
  at         DateTime64(3)                 CODEC(ZSTD(3)),   -- start of the session
  ended      DateTime64(3) DEFAULT at      CODEC(ZSTD(3)),   -- its end
  state      Enum8('gone' = 1, 'back' = 2) CODEC(ZSTD(3)),
  session    UInt64                        CODEC(ZSTD(3)),
  ins        UInt16 DEFAULT toUInt16(toDate(at, 'UTC')) CODEC(ZSTD(3))   -- insert day, as sessions.ins
) ENGINE = ReplacingMergeTree
PARTITION BY multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (created_at, id, relay, at)       -- same head as sightings: read together
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         min_age_to_force_merge_seconds = 2592000, min_age_to_force_merge_on_partition_only = 1,
         enable_max_bytes_limit_for_min_age_to_force_merge = 1, storage_policy = 'record';
```

Rules:

- Only an `ok` session whose spot checks passed writes either table: an audit ([collect.md#audit](collect.md#audit)) writes horizons and `gone` rows, a `req` walk the `gone` row of a known id that it missed (below), and each of them, the revisits and the NIP-77 sessions of history too, the `back` rows. A session that fails a spot check writes nothing here, nor does any session with `provenance = "off"`.
- **Only beside the `ok` final row.** The rows of a session are written in the epoch that holds its `ok` final row, on the same relay, and in no epoch before it. Collect sends them to the chain before that row; when the session ends with another status, or does not end, they are dropped. An epoch that holds a row of either table without that final row is a bug of the code that built it: the writer refuses the epoch before its first insert, nothing of it is written or acknowledged, and collect exits 1 with the problem `internal`, the text "an epoch holds a transition or a retention row without the ok final row of its session" and the fix `docker compose logs collect --tail 50`. Test: `writer::transitions_need_ok_final_row`.
- **Horizon.** When the relay holds no event below some `created_at` inside the audited window while the local set has ids there, one of which at least the silence of the relay proves gone ([#silence](#silence)), the session writes one `retention` row with `t_min` = the oldest `created_at` the relay holds in the window, and `t_min` = `t_to` when it holds nothing there. A horizon is a silence of its own session, so it says something only of the events of which that silence proves something ([#silence](#silence)): not of a kind that the session did not ask (in `skipped`), nor of an id that the relay named there and did not serve, nor of a replaced version, nor, when the session is anonymous, of an event that only authenticated sessions got. Every other sighting of that relay with `created_at` in `[t_from, t_min)` is gone at `at`; `n` counts them. The NIP-77 local set of the relay then leaves out the ids below the horizon, so the next audit counts only the newly lost ids in `n`.
- **The horizon of a kind.** Many relays drop their notes after some days and keep their profiles, as NIP-11 lets them state (`retention` with `kinds`). One old profile then sets `t_min` for the whole relay, and each dropped note would be a hole, with the cause `unexplained`. So a kind has a horizon of its own when the relay holds none of it below some `created_at` above that `t_min`, and at least 10 (start value) of the ids of the kind between the two are proven gone with no cause of their own ([statistics.md#removal-causes](statistics.md#removal-causes)): not deleted by their author, nor expired. The ids that an earlier audit proved gone count too, as a relay that drops a kind loses a few of it a day. Where the kind has a horizon of its own already, one such id is enough: the relay goes on. With fewer, each id gets its `gone` row with its cause. The horizon is one more row of the session, in the same epoch: its `t_min` is the oldest `created_at` of the kind that the relay holds in the window, `t_to` with none, its `skipped` names every other kind, and the column `kind` names it. The row of the whole relay has the kind in its `skipped`, so no kind is in two rows of a session, and a reader that keeps the rows whose `skipped` leaves a kind out needs no other rule. Tests: `audit::horizon_of_a_kind`, `audit::a_horizon_of_a_kind_goes_on`, `audit::what_expired_is_no_horizon`, `audit::a_target_that_waits_ends_no_horizon`, `removals::runs_that_touch_are_one`.
- **A retried epoch.** Its rows go again, and both tables merge equal ones (`ReplacingMergeTree`), so whoever counts or sums them reads with `FINAL` ([#equal-rows](#equal-rows)).
- <a id="retention-key"></a>**The key of `retention` is the whole row.** One audit has a row for each kind that the relay drops sooner, all with the same `relay` and `at`, so no part of the row tells two of them apart: two that differ in one column alone, `n` or `skipped` too, stay two rows. `relay` and `at` come first, for a read by them, and are the primary key; the hash holds the rest and is no column. A new column goes into the hash (test `views::near_horizons_stay_apart`). Why not a plain table and `DISTINCT` in the view: that holds every horizon in memory, and `FINAL` the blocks that it merges. Measured on 26.8.73 with 6 unmerged parts, the whole view at 20,000 and at 100,000 made-up horizons: 9 and 13 MiB, against 11 and 25 MiB with `DISTINCT`, in the same time (44 and 39 ms at 100,000). The price: a read of one relay through `bb.retention` reads the whole table, 44 ms in place of 13 ms.
- **What the local set leaves out.** The ids with a removal in force on the relay ([#presence](#presence)), read for the one address that the session asks. So an id below `t_from` stays in the set (no session audited it), and so does an id that the relay gave after the horizon was found, an id of a kind of the `restricted` set, whose absence no session proves, one of a kind that the audit of the horizon did not ask, and, for an authenticated session, one that only such sessions got, below an anonymous horizon. For a session with no key the set has none of what only authenticated sessions got ([collect.md#auth](collect.md#auth)). The load names the ids it left out: one of them in the set of the relay is a return. Test: `dedupe::local_set_excludes_removed`.
- **Holes.** An id of the local set at or above `t_min` that the relay no longer holds gets one `gone` row when its silence proves the absence ([#silence](#silence)): not a version of which the record holds a newer one, nor one whose body the record does not hold.
- **Returns.** An id with a removal in force that an `ok` session of either method gets, or that its relay names and serves, gets one `back` row, beside its sighting, also when that method had not given it before. When the relay gave the id again before the session looked, by a method that had not given it before, that sighting is the proof of the return: no removal is in force any more, and the session writes no `back` row for it. A session with no key looks only at what the relay gave with no login: for an id that came back behind a login alone it writes the row when it gets the id too. No session writes one for an id of a `restricted` kind, which has no removal.
- **Known ids that a walk misses.** A known id of the relay that a `req` walk did not return, and that the spot check then asks by id and finds not served, gets one `gone` row when the session ends `ok`, on paged relays too ([collect.md#spot-checks](collect.md#spot-checks)).
- **Targets of deletion requests.** A relay can leave a deleted event out of its lists and serve it still by id. So of a target that a session asks for, or that the relay served before, the lists prove nothing: it is gone when the relay does not serve it by id to that session. One that gets no answer, or that waits for its turn, gets no row, and the start of what the relay holds of its kind does not count it; a horizon above it holds for it as for any other event. One that the relay serves by id is held, listed or not: no horizon of that session lies above it. While a removal of it is in force it gets a `back` row ([collect.md#spot-checks](collect.md#spot-checks), "Deleted targets"). A `gone` row from before this rule stays in force until the relay lists the event again or a new request names it, as no session asks for a lost target of an old request.
- An event of a kind in the `restricted` set is never `gone`, in any session ([#silence](#silence)).
- <a id="two-times"></a>**The two times of a session.** A relay says what it holds at some second between the start and the end of a session, and nothing says at which one. So a row has both: `at`, the start, and `ended`, the end, never before `at` (`DEFAULT at`: a row that states no end is of a session of no length; the chain states it always, and nothing else writes a row here). Each reader takes the time with which the row claims less:

| The question | Time | Who asks |
|---|---|---|
| Did the relay lack something that came to it, or to another one? A sighting, a copy held elsewhere, what a relay did an hour after a deletion request | `at`: what came later can be missing from what the relay said | [#presence](#presence) (a sighting after a removal, `absent_as_of`), the local set, `month_events`, [selective_absence](statistics.md#selective-absence), the classes of [deletion_compliance](statistics.md#deletion-compliance); the month and the horizon of a removal in the statistics |
| Can the relay have dropped the event for a reason that began while the session ran? An expiration; a deletion request, for the question whether the relay held the event when it came | `ended`: the relay can have obeyed at once | the cause `expired` ([statistics.md#removal-causes](statistics.md#removal-causes)) in `gone_causes`, `month_events`, `bb.presence` and the horizon of a kind; the targets of a session ([collect.md#spot-checks](collect.md#spot-checks)); `told` of `deletion_compliance`; "did not return it since the request" of the event and of the author |
| Was the removal known at an instant T, or at the end of a closed day? | `ended`: between the two times no answer is `absent` by this session, and the word is the one from before it | [#presence](#presence), [statistics.md#coverage](statistics.md#coverage) |
| Is a removal over by a `back`? | `ended` of the `back` and `at` of the removal: a session that goes on with the lists of an earlier one ([collect.md#sessions](collect.md#sessions), `lists_ms`) can find an event that an audit in between missed | each reader of a removal in force |

  A reader that puts the marks of an event in one order gives a removal the place of its `at`, a `back` that of its `ended`, and leaves out what it did not know at its instant: so a sighting that came while the audit ran is after the removal. A mark of the audit itself has the place of its `ended`, after the rows that it wrote; what it says is of its `at`. A `back` is after a deletion request when its `at` is.

  A newer version, a deletion request and a request to vanish are a cause whatever their time ([statistics.md#removal-causes](statistics.md#removal-causes)), so nothing compares them with the row. `bb.transition`, `bb.retention` and the files of an export give both, as `observed_at` and `ended`. The end takes 3.0 to 4.7 bytes of the 43 to 47 of a row of `transitions` (measured on 2 M rows, of 300 relays with 8 audits each and of 1,000 with 30): 3 to 5 GB at 10 G events for each 1% of the pairs of an event and a relay that are gone (estimate; [#projection](#projection)).
- The oldest event observed on a relay does not prove when the relay started to serve it, and a `gone` or a horizon does not prove when it stopped. Both are bounds.
- A `gone` row is not a loss. A relay may drop an older version, a deleted, vanished or expired event, and events past its retention. The statistics job classes every `gone` row and every `retention` row by removal cause; only the cause `unexplained` is called loss ([statistics.md#removal-causes](statistics.md#removal-causes)).

Both tables are settled at the tag `0.1.0` and frozen at v1.0 ([#freeze](#freeze)). The study "transitions per sighting on 20 live relays for 14 days", runs in the harden phase and gates nothing; a result that changes either table arrives before the freeze as a plan pull request. The audit writes the size of the local set it compared in `sessions.compared`, the denominator of the removal statistics ([statistics.md#relay-removal-month](statistics.md#relay-removal-month)).

Release: v0.5

<a id="samples"></a>
## samples: what each spot check asked and got

A spot check asks a relay again, by id, for ids that a session claims ([collect.md#spot-checks](collect.md#spot-checks)). The status of the session says only whether the check passed. `samples` keeps one row per id asked: which id, why it was asked, and what the relay did. It is the record of what relays give when they are asked directly, and the input of the answers to id checks and of deletion compliance ([statistics.md#id-checks](statistics.md#id-checks), [statistics.md#deletion-compliance](statistics.md#deletion-compliance)).

```sql
CREATE TABLE bigbrotr.samples (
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
```

| `claim` | Why the id was asked | Spot checks ([collect.md#spot-checks](collect.md#spot-checks)) |
|---|---|---|
| `known` | the relay served it before: a sighting of the id on that relay exists | NIP-77 have ids; the missing known ids of a REQ walk |
| `announced` | the relay announced it: a NIP-77 need id | NIP-77 need ids |
| `elsewhere` | another relay holds it, and this relay never served or announced it | ids held elsewhere, after a REQ walk or a reconciliation |
| `deleted_target` | the relay held it, and later served a deletion request of its author that names it | the check of deleted targets (v0.8), at least 1 h after the request's first sighting on the relay, and again while the relay serves the target and leaves it out of its lists |

| `outcome` | What the relay did with the request |
|---|---|
| `served` | it sent the event, and the body passed the full verification |
| `not_served` | `EOSE` without the id, after every attempt the check makes (3 for need ids, 1 for the others); or a body that failed verification |
| `not_checkable` | `CLOSED auth-required:` or `restricted:`; or the request ended without `EOSE` (no answer within the request timeout, the socket closed, another `CLOSED`) |

Rules:

- One row per id asked per session. The samples of the claims of one session are disjoint (a need id is not in the local set, a have id is, an id held elsewhere is in neither, each walk check covers its own stretch, and a deleted target is left out of the other samples of its session), so `(relay, session, id)` is unique. A replayed epoch writes the same rows, and the merge keeps one.
- Every final status writes its rows, `violation` and `inconsistent` included: the rows are the proof of the status. A sampled id whose request never went out (a host pause began, the session ended first) has no row.
- No id of a kind in the `restricted` set is ever sampled ([collect.md#restricted](collect.md#restricted)), so no row holds one.
- The probe of a relay is not a session: its check sets only the flag `broad filters refused` and writes no row ([collect.md#class](collect.md#class)).
- The chain writes the rows in the step of the session's final row, after that row is acknowledged, and the journal rows of the epoch hold them until the epoch is acknowledged ([flow.md#epoch](flow.md#epoch), steps 1 and 4; [#postgresql](#postgresql)). A crash before the final rows are acknowledged can leave some of them, which get their rows from the journal row at the next start, as below; a session whose final row did not land is closed `interrupted` by the start repair and has no rows. A crash after the final row and before its rows leaves the final row without them until the next start of collect, which writes them from the journal row before it closes any session ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3.0).
- `samples` is local evidence only: it is never imported, as `sessions` and `transitions` are not.

Size: 40.3 B per row on disk, 32 B of it the id (measured: 2 M synthetic rows with random ids in this DDL, ClickHouse 26.8.59.11; real rows not measured). A `neg` session writes at most 20 rows of need ids and, for each month of its window, 20 of have ids and 20 of ids held elsewhere, and at most 5,000 more when a need id of its sample was not served ([collect.md#nip77](collect.md#nip77)); each check of a REQ walk at most 40 for each month of its stretch. At 24 visits a day per NIP-77 relay and one walk a day per paged relay ([collect.md#limits](collect.md#limits)), about 1,000 rows per NIP-77 relay per day: at 1,000 relays about 1 M rows and 40 MB per day (estimate), about 4 B per event at 10 M events a day ([#projection](#projection)).

Tests: `samples::one_row_per_asked_id` (a replay relay serves 5 of 20 have ids, hides 1 need id, answers 2 ids held elsewhere with `CLOSED auth-required:`: the rows hold exactly those outcomes with their claims), `samples::written_with_final_row` (the rows and the final session row are in one epoch; a crash before the final row is acknowledged leaves neither; a crash between the final row and its rows leaves the final row, and the next start writes its rows), `samples::no_row_without_request` (a host pause before the check: no row), `samples::restricted_never_written`.

Release: v0.3 (the claims `known`, `announced`, `elsewhere`); v0.8 (rows of the claim `deleted_target`, whose value is in the v0.3 DDL); part of the physical layout, settled at the tag `0.1.0`; frozen at v1.0.

<a id="presence"></a>
## The presence rule

For a pair (E, R) and an instant T there are four answers, never two. R is a canonical relay: the sightings, sessions, transitions and retention rows of every address that the relay map counts as R are read together ([#canonical](#canonical)).

**A removal in force.** A removal of (E, R) is a `gone` transition, or a `retention` row of R whose `[t_from, t_min)` holds `created_at(E)`; an event of a kind in the `restricted` set has none. It is in force at T when its session ended at or before T and, up to T, no `back` of (E, R) comes after it and no sighting of E on R, by any method, is at or after its start ([#two-times](#two-times)). A return leaves a sighting when the method had not given the event before. Else its only trace is the `back` row of a later `ok` session that finds it ([#transitions](#transitions), "Returns"): until that row is written the answer stays `absent`. An `ok` audit that does not find the event again writes no second row for a removal in force. So neither a missing `back` proves that the relay lost the event, nor an audit without a row that the relay has it: a reader asks for the removal in force.

| Answer | Rule |
|---|---|
| `served` | A sighting of E on R with method `live`, `req` or `import` (or their `*_auth` forms) and `first_seen ≤ T`, and no removal of (E, R) in force at T. |
| `announced` | Only `neg` sightings with `first_seen ≤ T`, and no removal of (E, R) in force at T. |
| `absent` | A removal of (E, R) in force at T. Or: no sighting of E on R up to T, and a session on R that ended at or before T and whose silence proves that R does not hold E ([#silence](#silence)). |
| `unknown` | Anything else. Unknown is not zero. It carries one reason: `not_asked` (no closed history session covers that time, or only one that asked the present state of people and not the kind of E, [collect.md#present-state](collect.md#present-state)), `refused` (the sessions whose asked window, the `since` and `until` of their filter, holds that time ended `refused_auth`, `refused_size` or `refused_age`, [#sessions](#sessions)), `not_provable` (a session asked for that time, and its silence says nothing of E: [#silence](#silence)), `restricted_kind` (the kind is in the `restricted` set; no session proves its absence), `removed` (see below). |

<a id="silence"></a>**What the silence of a relay proves.** A session did not get E, and its relay did not name it. That proves that the relay does not hold E when every line of this table holds, and nothing when one does not:

| Line | The silence proves something when | Else |
|---|---|---|
| the window | the session is closed (any status but `open`), of method `req` or `neg`, and its written window `[t_from, t_to)`, which is exactly what it covers ([collect.md#sessions](collect.md#sessions)), holds `created_at(E)` | `not_asked`, or `refused` |
| the check | the session is not `inconsistent`: there two answers of the relay do not agree, and its window is not proven | `not_provable` |
| the second | `created_at(E)` is not in a `saturated` second of the session | `not_provable` |
| the kind | the filter of the session asked the kind of E: it is not `skipped` | `not_provable`; `not_asked` when the session asked the present state of people alone |
| the id | E is not an unserved id of a `neg` session, which the relay named and did not serve: E is in `unserved`, or `missing` is above the length of `unserved` (more than 100) | `not_provable` |
| the version | the record holds no newer version of a replaceable or addressable E ([#current-state](#current-state)), also one that came today: a relay lists the newest version only, as NIP-01 lets it, and can still serve the old one by id | `not_provable` |
| the party | the kind of E is not in the `restricted` set (kinds 4, 1059, 78, 30078, [collect.md#restricted](collect.md#restricted)): relays serve those kinds only to a party of the event (NIP-17, NIP-78, and common relay software for kind 4), and the keys of the installation are never a party, in an anonymous or an authenticated session | `restricted_kind` |

Each place that takes an absence from a silence uses these lines and has no list of its own: the views `bb.presence` and `bb.presence_of`; the ids that a session samples ([collect.md#spot-checks](collect.md#spot-checks)); the `gone` rows and the horizons ([#transitions](#transitions)); the denominators `relays_covered` ([statistics.md#coverage](statistics.md#coverage)), which ask the lines of the window, the check, the kind and the party for a whole month, and take a relay out also for what is below its horizons; and the class `still_announced` ([statistics.md#deletion-compliance](statistics.md#deletion-compliance)). Tests: `presence::rule_is_one`, `presence::presence_by_session_and_prune`, `presence::replaced_version_is_unknown`, `presence::a_horizon_keeps_the_rule`.

Every answer carries its proof: the sighting (method, `import_id`, `first_seen`), the session, the transition or the retention row. Of the sightings the proof is the first one that needed no AUTH; one behind AUTH (`access: auth`) is the proof only when no reader without a key got the event. An `absent` answer also carries `absent_as_of`, the start of the session that proves it (`at` of the transition or retention row): R said what it holds at some second after it, and a copy that came to R since, also while the session ran, is not seen until the next session covers that time. A NIP-77 session that goes on with the lists of the ones before it stands on what R said then, so its time is the start of the first of them (`lists_ms` in its `filter`, [collect.md#sessions](collect.md#sessions)). So a time of proof is never later than the oldest list of the proof. So surfaces print "absent as of D" for one relay and "absent at the last check" in a summary, and never "absent" alone. A `served` or `announced` answer from rows with `src ≠ 0` says "imported" and names the import. `absent` is local evidence only: sessions, transitions and retention rows are never imported.

Absence holds for one access class only: a relay can show an authenticated reader more than an anonymous one. So an anonymous session never takes back what only authenticated sessions got: it writes no `gone` row for such an event, and its horizon says nothing of it; an authenticated session proves for both. The `restricted` set is part of the logical model ([#freeze](#freeze)). The `encrypted` group of [config.md#encrypted](config.md#encrypted) is a storage group only and plays no part here.

**Removed data.** When `prune` or `keep` removed the sightings or the body of E for a window, the answer for that window is `unknown` with the reason `removed` and the `prune_log` row as its proof, never `absent` ([#prune](#prune)). Sessions are never pruned, so without this rule a pruned month would read "covered, not seen". A row is a marker from its step 0, so a `running` row counts. The window of a row, by its `what` (`arg`: [#small-record](#small-record)):

| `what` | Events whose answer is `removed` |
|---|---|
| `months`, `provenance`, `keep` | every event whose `mon(created_at)` is in the list |
| `kind` | the events of its kinds with a `created_at` before the month `before`; with no `before`, those up to the start of the action (`at`) |
| `author` | the events of the author with a `created_at` up to `at` |
| `id` | the events of its list |
| `level` | none: every sighting stays |
| `import` | none: an import is not an observation of this installation, so without it the answer is the one of a record that never had it |

An event with no body here was removed, so `kind` and `author` hold for it also with a later `created_at` (a date in the future). Once maintain has built `id_index` again ([#locators](#locators)), only an `id` row still tells that such an event was here; any other is an id that the record does not know, and `bb.presence` has no row for it. An `id_index` row holds 8 bytes of an id: the row of a stored event says nothing of another id with the same 8 bytes, and a text that is not 32 bytes in hex names no event (test `presence::presence_of_an_id_with_a_stored_prefix`).

A sighting of E on R written after the prune wins over the marker: the answer is `served` or `announced`, with that sighting as its proof. A `done` action has deleted every sighting that it removes, so each one that the record still holds was written after it, also on the same day; beside a `running` row only a sighting with an `ins` after the day of its `at` counts. Test: `views::presence_reads_prune_forms`.

**Known limit.** An event that a paged relay served and later deleted stays `served` there until a walk of its time samples it: a session proves the absence of an id that the relay gave before only by a `gone` row or a horizon ([#transitions](#transitions)), and a walk samples at most 20 of the known ids that it missed.

Release: v0.3 (`served`, `announced`, `absent` from sessions, `removed`); v0.5 (`absent` from transitions and retention, the lines of the version)

<a id="relays"></a>
## relays and hosts: identity copies

The identity lives in PostgreSQL ([#postgresql](#postgresql)). ClickHouse keeps copies for joins. The writer inserts the copy of a new relay or host, synchronously, before the first row that cites it. An id is never reused, not even after a restore: `reconcile` moves the sequences above the highest id in ClickHouse.

```sql
CREATE TABLE bigbrotr.relays (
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

CREATE TABLE bigbrotr.hosts (
  id      UInt32 CODEC(LZ4),
  name    String CODEC(LZ4),               -- lower case, IDN in punycode
  network Enum8('clearnet' = 1, 'tor' = 2, 'i2p' = 3, 'loki' = 4) CODEC(LZ4)
) ENGINE = ReplacingMergeTree ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- Copy of the PostgreSQL relay_state_log: one row per change of state, health or round outcome
CREATE TABLE bigbrotr.relay_state_log (
  relay      UInt32 CODEC(LZ4),
  at         DateTime64(3) CODEC(LZ4),
  from_state Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4) CODEC(LZ4),
  to_state   Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4) CODEC(LZ4),
  health     Enum8('' = 0, 'up' = 1, 'down' = 2, 'unknown' = 3) CODEC(LZ4), -- after the change
  round_outcome Enum8('' = 0, 'answered' = 1, 'limited' = 2, 'failed' = 3,
                      'refused' = 4, 'unknown' = 5) CODEC(LZ4), -- outcome of the round that wrote the row ('' when no round did)
  alias_of   UInt32 CODEC(LZ4),            -- 0 unless to_state = 'alias'
  reason     LowCardinality(String) CODEC(LZ4), -- e.g. 'validated', 'alias-test', 'down-7d', 'refused-30d', 'relay-block', 'round'; with round 0 only the reasons listed below
  round      UInt32 CODEC(LZ4)             -- 0 when not from a census round
) ENGINE = MergeTree ORDER BY (relay, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';
```

A `relay_state_log` row that no census round wrote (`round` 0) has one of these reasons, and no other: `validated` (validation passed), `alias-test` and `alias-retest` (the census's alias decisions), `relay-block` and `relay-unblock` (the CLI), `operator` (`relay alias`), `listed` (a URL of a `[collect] relays` list, [census.md#scope](census.md#scope)), `import:<id>` (the starting state of an imported address, [#import](#import)). Why closed: the life-cycle check of the census ([EXIT v0.3](../EXIT.md#v0.3) row 11) computes the state again from the `checks` rows and cannot compute these rows, so it takes only them as given; a census rule must not hide behind round 0.

A relay is a canonical URL with its path, so two addresses on one host can be two relays. An alias is a `relay` row with `state = 'alias'`: an address proved to be a copy of another relay on the same endpoint (scheme, host and port), or a `ws` address proved to be a copy of a `wss` relay of the same host on the default ports ([census.md#scheme-pair](census.md#scheme-pair)). It keeps its registry row and its own sightings (imported ones, and those written before the alias decision), but it is never connected and never measured after the decision; reads count its rows under its canonical relay ([#canonical](#canonical)). A candidate is not a relay: it lives in the PostgreSQL table `candidate` and has no relay id ([#postgresql](#postgresql)). The URL rules, the alias test and the life cycle are in [census.md](census.md). `relay_state_log` keeps every change with its date, so an analysis can split at the moment an address became an alias or a relay again. It also keeps every change of the round outcome (`answered`, `limited`, `failed`, `refused`, `unknown`, [census.md#health-evidence](census.md#health-evidence)) with the reason `round`; such a row repeats the current state and health (`from_state` = `to_state`). The outcome of a row holds until the next row of the relay, so the intervals give reachable, `limited`, unreachable, refused and unknown time; a reader cuts them by the `rounds` slices, because time outside every slice is not judged. The census writes the PostgreSQL row in the transaction of the change; the census alone copies each PostgreSQL row, also of the CLI and of an import, to ClickHouse once, at a round end, from the rows not `copied` ([#postgresql](#postgresql), "Log copies"). A `relay` row lost in PostgreSQL is rebuilt from `relays` (identity and discovery columns) and the latest `relay_state_log` row (state, health, `alias_of`, `state_at`). Why the discovery columns are in the copy: they are census facts that no job can compute again, and only ClickHouse is the record.

Release: `relays` v0.1; `hosts` v0.3; `relay_state_log` v0.3 (states and health, from the minimal census loop). Relay identity (URL rules v1, ids never reused, one row per address) is settled at the tag `0.1.0`; frozen at v1.0 ([census.md#url-rules](census.md#url-rules)).

<a id="canonical"></a>
## The canonical relay: the relay map

A sighting names the address that produced it. Which relay that address counts as is a separate, versioned fact: the relay map. The day pass, the rebuilds and the `bb.*` views apply it at read time. Nothing in `sightings` changes when an alias decision changes.

```sql
-- One row per change: from version `version` on, address `relay` counts as `canonical`
CREATE TABLE bigbrotr.relay_canon (
  relay     UInt32 CODEC(LZ4),
  canonical UInt32 CODEC(LZ4),              -- = relay when the address is not an alias
  version   UInt32 CODEC(LZ4),              -- map version; +1 at each reload that changes a row
  at        DateTime64(3) CODEC(LZ4),
  reason    LowCardinality(String) CODEC(LZ4) -- e.g. 'alias-test', 'alias-retest', 'import:12', 'operator'
) ENGINE = MergeTree ORDER BY (relay, version)   -- every version stays
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The loaded map: an address without a row is its own canonical relay
CREATE DICTIONARY bigbrotr.canon (relay UInt64, canonical UInt32, version UInt32)   -- a simple dictionary key is UInt64
PRIMARY KEY relay
SOURCE(CLICKHOUSE(USER 'canon_loader'
                  QUERY 'SELECT toUInt64(relay), argMax(canonical, version), (SELECT max(version) FROM bigbrotr.relay_canon)
                         FROM bigbrotr.relay_canon GROUP BY relay'))   -- version: that of the loaded map, in each row
LAYOUT(HASHED()) LIFETIME(0);               -- never reloads by itself
```

<a id="map-load"></a>**When the map is loaded.** ClickHouse does not hold a statement that loads a dictionary at its first use to its memory limit (measured on 26.8.73.10: a statement with a limit of 100 MiB took 1,024 MiB and ended well; with the dictionary loaded before, it was refused at 97 MiB). So no statement should load it:

| When | Who loads it |
|---|---|
| it is made (`migrate`), or made again (a job makes `canon_was`, the map of an earlier version, for each count of moved relays) | ClickHouse, in the `CREATE`, which fails when it cannot |
| ClickHouse starts | ClickHouse. When it cannot read the table (it is missing or damaged, or `canon_loader` may not read it), it starts all the same and the map is `FAILED`. ClickHouse tries again by itself, after waits that grow (measured: 10, 20, 30, 40, 55 and 90 seconds after the start) |
| the map is not loaded, or `FAILED` | `maintain`, at each tick, so within 10 seconds once the cause is gone |
| the map changes | [the reload](#canonical), below |
| a restore | `restore`, once the rows of `relay_canon` are back: its migrations made the dictionary, and loaded it, while the table was empty |

While it is `FAILED`, each read of the map ends with the error of ClickHouse that names the cause. No number is wrong: `dictGetOrDefault` gives its default for an address with no row, never for a map that is not there. So `serve` answers a page that counts relays with an error, a statistic of relays fails and is tried again ([statistics.md#failed](statistics.md#failed)), `census` goes on, for it never reads the map, and `collect` goes on, but asks no target of a deletion request, and an audit that needs the map ends `interrupted`, until the map is back. `doctor` names it as a problem, with the error code, and the log of `maintain` has the whole error. Loading at the start and in the `CREATE` is the setting `dictionaries_lazy_load` = false of ClickHouse. The shared engine of the tests does not have it: there the user `canon_loader` does not exist yet when a migration makes the dictionary. Tests: `a_first_use_of_the_relay_map_keeps_its_limit`, `a_map_that_failed_is_loaded_again`, and each test that restores.

Every read applies it the same way: `dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay)`. The `reader` user has `dictGet` on `bigbrotr.canon` ([api.md#sql](api.md#sql)). The map at an earlier version V is `argMax(canonical, version)` over the rows with `version ≤ V`: `relay_canon` is a plain `MergeTree`, so a merge keeps every version (measured on the probe: 4 rows of 4 after `OPTIMIZE FINAL`; with `ReplacingMergeTree(version)` 3 versions of one address became 1 row).

**The source user.** The dictionary loads its rows as `canon_loader`, a ClickHouse user that the generated `users.d` defines ([security.md#secrets](security.md#secrets)): no password, allowed only from the ClickHouse container itself (`::1` and `127.0.0.1`), `SELECT` on `bigbrotr.relay_canon` only. Why no password: the table is not secret, and no other container can log in as the user. Why a named user: the installation removes the `default` user, and a source without `USER` logs in as `default`. Measured on ClickHouse 26.8.59.11 with `default` removed: `dictGet` through `canon_loader` returns the map; the same source without `USER` fails with code 516 (`AUTHENTICATION_FAILED`); `canon_loader` from another container fails with code 516; `canon_loader` on another table fails with code 497 (`ACCESS_DENIED`); a `reader` with only `dictGet` reads the map.

**Where the map comes from.** The registry in PostgreSQL is the authority of relay state ([#postgresql](#postgresql)). The canonical relay of an address is `alias_of` followed while the target is itself an alias, at most 8 steps; a longer chain or a cycle maps the address to itself and raises the alert `RelayMapCycle` (from v0.4, when imports can bring alias chains; [flow.md#alerts](flow.md#alerts)). From v0.4 a chain also forms when the target of an alias later becomes an alias itself (`relay alias`, and from v0.5 the alias test), for example a path alias of `ws://h` after `ws://h` becomes an alias of `wss://h` ([census.md#alias-test](census.md#alias-test)); `alias_of` keeps what was decided, so an undo of the later decision restores the count. `relay_state_log` keeps when each address became or stopped being an alias; `relay_canon` keeps which map the reads applied, and from which version. Until the first alias decision (an import that brings alias states, or `relay alias`, at v0.4; the live alias test at v0.5) the map is the identity: `relay_canon` has no rows and every address is its own relay. Before v0.5 a wrong alias decision is undone only by `bigbrotr relay alias <url> --none` ([cli.md#relay](cli.md#relay)).

**The reload.** Once a day, at the hour for heavy jobs, `maintain` computes the map from the registry and compares it with the loaded one. When rows differ and one of these holds, it reloads:

1. the last reload is at least 7 days old (start value). The loaded version and its time are in the checkpoint of the job row `canon`, never the time of the newest `relay_canon` row, because a version whose reload failed is written and not loaded. Two events write the checkpoint: `SYSTEM RELOAD DICTIONARY` answered, and a daily step that finds the dictionary equal to the newest written version, which then is `max(version)` of `relay_canon`. That step reads `max(version)` first and then the written map up to that version, so a version that another writer adds between the two reads is not taken as loaded. It writes the version with the time of the step, and only when the checkpoint holds another version or none: a write on every equal day would keep the age under 7 days for ever, so the 7 days count from the first step that found the load. The second is a load outside the reload: the dictionary has `LIFETIME(0)` and loads its source each time ClickHouse loads it, so a version written before a crash of ClickHouse, or a reload whose answer was lost, is loaded after the next start. So after a failed reload the changes do not wait 7 days more (the next daily step reloads again), and a version that ClickHouse loaded at its start still moves the relay tables;
2. an import that brought alias decisions has ended ([#import](#import));
3. the user asks for it with `bigbrotr rebuild` of a relay statistics table ([cli.md#rebuild](cli.md#rebuild));
4. `bigbrotr relay alias` changed the registry since the last reload ([cli.md#relay](cli.md#relay)): an operator decision is rare and takes effect at the next day pass.

A reload writes the changed rows with version V + 1 and runs `SYSTEM RELOAD DICTIONARY bigbrotr.canon`; then `maintain` counts again what the changed addresses touch in each statistics table with a relay column ([statistics.md#moved](statistics.md#moved)). The record views switch at the reload; each statistics table switches when its new rows swap in. While changes wait, every surface that shows a relay number says "relay map: N changes pending since T". Why batched: each version costs one read of the months that its addresses touch, some tables are still rebuilt whole ([statistics.md#moved](statistics.md#moved)), and alias changes come in bursts (the first census pass, an import).

**Cost.** The map is a few thousand rows (19,286 addresses of the test corpus: 196 KiB loaded, measured). Applying it costs nothing measurable: the pair count of the densest test corpus month, 2026-03, from the address rows through the map gave 147,701,071 pairs in 4.2 to 4.7 s, the same count as the merged rows in 3.6 to 4.8 s (measured, audit probe, 28 threads, two runs each).

**Undo test (`relay_map_undo`, v0.4, a confirmation row of the v0.4 exit, [../EXIT.md#v0.4](../EXIT.md#v0.4) row 5).** Import an export folder whose relays file makes address A an alias of B; build every statistics table. Then undo the decision through the product path: `bigbrotr relay alias A --none` writes the registry row of A (state `active`, `alias_of` NULL) as a user transition with reason `operator`, and `bigbrotr rebuild relay_day` asks for the reload (trigger 3). Pass: every statistics table equals a build from a map in which A was never an alias, `bb.presence` and `bb.sighting` answer for A and B as in that build, `relay_canon` keeps the old version next to the new one, and `sightings` is unchanged (same rows, same checksums). The reverse case (`bigbrotr relay alias A --of B`) passes the same way. The store-level gate of the logical model is smaller: on a fixture, the pair count from the address rows through `dictGetOrDefault` equals the count from the merged rows ([#freeze](#freeze)).

Release: v0.3 (`relay_canon`, the dictionary, `canon_loader` and the views; the map is the identity until aliases exist); v0.4 (the statistics tables follow a reload, `bigbrotr relay alias`, the alert `RelayMapCycle`); v0.5 (map changes from the live alias test)

<a id="small-record"></a>
## Small record tables

```sql
-- One row per collect start, and one when the bottom of history moves
CREATE TABLE bigbrotr.config_log (
  at          DateTime64(3) CODEC(LZ4),
  config_hash FixedString(32) CODEC(LZ4),  -- sha256 of the normalized [collect] table
  provenance  Enum8('all' = 1, 'off' = 2) CODEC(LZ4),
  levels      String CODEC(ZSTD(3)),       -- the effective level per kind rule, as JSON
  since       UInt64 DEFAULT 0 CODEC(LZ4), -- the oldest created_at that history asks for; 0: all, 2^64 - 1: none
  networks    Array(LowCardinality(String)) DEFAULT [] CODEC(LZ4)  -- the networks of [collect], in the order of the file
) ENGINE = MergeTree ORDER BY at
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The kinds that a live subscription names, once per list: sessions.filter names the row (collect.md#sessions)
CREATE TABLE bigbrotr.kind_lists (
  name  String CODEC(LZ4),                 -- the first 16 hex of the sha256 of the kinds, in decimal, ascending, joined by commas
  kinds Array(UInt16) CODEC(ZSTD(3))       -- ascending
) ENGINE = ReplacingMergeTree ORDER BY name
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- One row per prune or keep action; a new version of the row after each step (#prune-restart)
CREATE TABLE bigbrotr.prune_log (
  id         UInt64 CODEC(LZ4),            -- max(id) + 1 under the advisory lock prune (#prune-restart); never reused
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

-- One headline value as the installation showed it after one closed insert day (statistics.md#headline-log)
CREATE TABLE bigbrotr.headline_log (
  insert_day Date CODEC(LZ4),              -- the cut: the closed insert day whose job had ended
  name   LowCardinality(String) CODEC(LZ4), -- the headline, from the fixed list of statistics.md#headline-log
  start  Date CODEC(LZ4),                  -- the first day of the period of the value; 1970-01-01: all time
  value  Float64 CODEC(LZ4),
  relays_covered   UInt32 CODEC(LZ4),      -- the kind-less coverage of the period at the cut; 0 when the value has none
  relays_collected UInt32 CODEC(LZ4),
  low_coverage     UInt8 CODEC(LZ4),
  at     DateTime64(3) CODEC(LZ4)          -- when the row was written
) ENGINE = ReplacingMergeTree(at) ORDER BY (name, start, insert_day)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- What the requests to delete and to vanish asked for after one closed insert day (statistics.md#deletion-log)
CREATE TABLE bigbrotr.deletion_log (
  insert_day    Date CODEC(LZ4),            -- the closed insert day whose job had ended
  ids_stored      UInt64 CODEC(LZ4),        -- distinct event ids of a request of their author: stored
  ids_not_stored  UInt64 CODEC(LZ4),        -- not stored, or of a restricted kind
  coordinates     UInt64 CODEC(LZ4),        -- distinct coordinates of a request of their author
  vanish_requests UInt64 CODEC(LZ4),        -- authors who asked to vanish
  marked_by_id         UInt64 CODEC(LZ4),   -- current events that a request marks
  marked_by_coordinate UInt64 CODEC(LZ4),
  marked_by_vanish     UInt64 CODEC(LZ4),
  at            DateTime64(3) CODEC(LZ4)    -- when the row was written
) ENGINE = ReplacingMergeTree(at) ORDER BY insert_day
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The keys of the events that one prune action removes or lowers, written before any change (#prune-restart): the key
-- of events, so that a statement on it reads only their granules. An import names an event by its sightings: its rows
-- have no kind and no pubkey
CREATE TABLE bigbrotr.prune_keys (
  run        UInt64,                       -- prune_log.id
  kind       UInt16           CODEC(ZSTD(3)),
  pubkey     FixedString(32)  CODEC(ZSTD(3)),
  created_at UInt64           CODEC(Delta, ZSTD(3)),
  id         FixedString(32)  CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree ORDER BY (run, created_at, id)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- One row per event that prune --import kept with no sighting, where its insert day and its month say that it has one
-- (#prune-import-events)
CREATE TABLE bigbrotr.prune_kept (
  ins        UInt16           CODEC(ZSTD(3)),        -- the insert day of its body
  created_at UInt64           CODEC(Delta, ZSTD(3)),
  id         FixedString(32)  CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
PARTITION BY multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))
ORDER BY (ins, created_at, id)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

-- The statistics rows of the months that a removal took from the record, copied before it (#prune-stats)
CREATE TABLE bigbrotr.prune_stats (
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
CREATE TABLE bigbrotr.imports (
  id        UInt16 CODEC(LZ4),             -- the src value of its sightings; PostgreSQL sequence import_id, never reused
  job       UInt64 CODEC(LZ4),             -- the PostgreSQL job id (job name import:<id>)
  source    String CODEC(LZ4),             -- e.g. 'jsonl:v0l-2026-03', 'export:<name>'
  format    Enum8('jsonl' = 1, 'export' = 2) CODEC(LZ4),
  relay     UInt32 CODEC(LZ4),             -- pseudo relay of the source; 0 if every row names a real address
  alias_map String CODEC(LZ4),             -- name of the alias decisions the import brought (e.g. 'export:<name>:canon-14'), '' if none
  started   DateTime64(3) CODEC(LZ4),
  ended     DateTime64(3) CODEC(LZ4),
  events    UInt64 CODEC(LZ4),
  sightings UInt64 CODEC(LZ4),
  not_verifiable UInt64 CODEC(LZ4),        -- lean and meta rows imported as the source states them (no id or signature check)
  rejected  UInt64 CODEC(LZ4),             -- rows that failed admission, written to rejects/
  meta_kinds Array(Nullable(UInt16)) DEFAULT [NULL] CODEC(LZ4) -- kinds of which the run stored an event at meta; NULL in it: not known
) ENGINE = ReplacingMergeTree(ended) ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';
```

**The `config_log` row.** collect writes one row at each start, a resume after a pause too, and one with a new `since` when the bottom of history moves while it runs. The row of a start is written once it holds the collect lock and has repaired the record ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3), as the user `collect`; `at` is the time of that start, or of the move. `levels` is a JSON object with sorted keys: each kind rule of the file, its left side without quotes (`default`, `encrypted`, `7`, `30000-30099`, a class name), and its level, and the member `content_max` with its bytes when the file sets a limit ([config.md#content-max](config.md#content-max)), as `{"7":"full","content_max":16384,"default":"full","encrypted":"lean"}`; a reader resolves a kind with the precedence of [config.md#kinds](config.md#kinds). `config_hash` is the sha256 of the JSON text, with sorted keys and no spaces, of the `[collect]` table with each key that the build reads at its value or its default: `content_max` in bytes, or `null`; `default`; `kinds`, the rules of `levels` but `default`; `max_event_size` in bytes; `networks`; `provenance`; `relays`, the canonical URLs in the order of the file, a secret path as `/…` (the hash is public, and a path made of a public key could be found back by trying keys); `since`, as `all`, `none`, a date `YYYY-MM-DD` or `<n> days`, `months` or `years` (`1 day` for one). So two files that differ only in order, comments and keys written at their default give the same hash, and a key that a later release reads changes the hash at that upgrade. From v0.4 (#690, [statistics.md#kind-runs](statistics.md#kind-runs)) the column `since` holds the bottom of history in Unix seconds, one rule for the plan of collect, for every coverage and for `config check`: the first second of the date that the key `since` gives ([config.md#time-window](config.md#time-window)), 0 for `all`, or the bottom that `keep` sets when that is later ([collect.md#history-asks](collect.md#history-asks)); 2^64 − 1 for `none`. It moves with the calendar and with what `keep` removes, so neither the file of today nor `config_hash` can give the value of an earlier cut: a reader takes the last row with `at` before its cut. The column `networks` holds the key `networks`: `/v1/meta` prints it for each period, and a hash gives it to nobody ([api.md#res-meta](api.md#res-meta)). Both columns have a default, so they are additive and the pinned logical hash stays ([#freeze](#freeze)). Tests: `collect::tests::config_log_row_is_normalized`; the bottom of `keep`, `collect::tests::a_finished_relay_under_keep_is_covered`; the rows of two starts: `admit::provenance_off`.

**The `prune_log` row.** `arg` is JSON with no spaces, one shape per `what`: `months`, `provenance` and `keep` the months removed, as partition values in order (`[202411,202412]`; 0 is every `created_at` before 2020); `kind` `{"kinds":[4],"before":202501}` and `level` `{"kinds":[4],"to":"lean","before":202501}`, with `before` the partition value of the month of `--before` and only with it; `level` for the marked events `{"marked":true,"to":"lean"}` ([#marked-level](#marked-level)); `author` the pubkey as a JSON string of 64 lowercase hex; `id` the ids as a JSON array of such strings; `import` the number of the run and, for a run that did not end, the insert day on which it started, as days since 1970 (`{"import":2}`, `{"import":2,"since":20810}`), and from its end on `meta`, the kinds that imports left at `meta`, with `unread` where a mark waits for `deletion` (`{"import":2,"meta":[7],"unread":[5]}`, [#import-meta-kinds](#import-meta-kinds)). A reader of a removed window reads `arg` by `what` ([#presence](#presence)). `tables` names the record tables the action changes: `sightings` and `transitions` for `provenance`, these two and `events` for `kind`, `author`, `id` and `import`, `events` for `level`, which removes no window; `[]` for an action by author or id that ended and had found no event, so that no table is built again and no count is taken anew after it. Test: `prune::removed_marker`.

`config_log` lets every surface tell "this kind was `skip`" or "provenance was off" from "nothing was there". `prune_log` lets `doctor`, the presence rule and the views tell removed data from missing data ([#presence](#presence)); readers read it with `FINAL`, and a `running` row already marks its windows removed. `prune_keys` is a working table: a run deletes its rows when it ends. `prune_kept` is a record: no other row tells an event that a prune kept from one that lost its sightings ([#prune-kept](#prune-kept)). `imports.id` is a `UInt16` because it is the `src` of the import's sightings: an installation has at most 65,535 import runs.

**`headline_log` and `deletion_log`** are the record of what was shown, not statistics: a table that keeps only its last state cannot give its value of last month again, and a rebuild computes the present. `maintain` writes the rows of an insert day once ([statistics.md#headline-log](statistics.md#headline-log) and [#deletion-log](statistics.md#deletion-log) say when); no rebuild, roll-up, `prune` or `keep` touches them, and the backup copies them. `deletion_log` has one row of 66 bytes a day. `LZ4` is the default codec of a small table ([#codec-rule](#codec-rule)).

**`kind_lists`.** With the default levels a live subscription lists the known kinds, up to 2,000 ([collect.md#live-filter](collect.md#live-filter)), too many for the `filter` of each session row. So the row names the list and this table holds its kinds. The name comes from the kinds, so one set of kinds has one name, and a list written again is the same row; readers use `FINAL`. collect writes its two lists (`known` and `public`) as the user `collect` at each start and at each daily read of the kinds of the record, before a subscription names them. A session row whose name has no row here says only that its kinds are not known.

Release: `config_log` v0.1; `kind_lists` v0.3; `prune_log` and `prune_keys` v0.3 (`months`), v0.4 (`keep`, `import`), v0.5 (the other forms); `imports`, `prune_kept`, `prune_stats`, `headline_log` and `deletion_log` v0.4

<a id="census-tables"></a>
## Census record tables

The census measures each fact at its own level: DNS and TLS once per host, network and location once per address, open, read, write, NIP-11 and HTTP once per relay. One row per check per subject per round, with a status and a reason from a closed list. Documents, certificates and address data are stored once by content. The census logic is in [census.md](census.md); what is published is in [nip66.md](nip66.md).

```sql
CREATE TABLE bigbrotr.rounds (
  round    UInt32 CODEC(LZ4),
  monitor  UInt16 CODEC(LZ4),                   -- vantage id of this census: 1 (one census per database)
  started  DateTime64(3) CODEC(LZ4),
  finished DateTime64(3) CODEC(LZ4),
  canary   Enum8('ok' = 1, 'fail' = 2) CODEC(LZ4),
  status   Enum8('ok' = 1, 'unknown' = 2) CODEC(LZ4), -- unknown: the canary failed; nothing is relay evidence
  subjects UInt32 CODEC(LZ4),                   -- the relays whose `open` check the round ran (relay level; a host or address check is not a subject)
  families Enum8('' = 0, 'v4' = 4, 'v6' = 6, 'v4v6' = 10) CODEC(LZ4), -- address families whose canary passed
  vantage  LowCardinality(String) CODEC(LZ4),   -- 2-character geohash of the vantage; '' = unknown or turned off
  vantage_asn Nullable(UInt32) CODEC(LZ4),      -- AS number of the egress address (asn_database); never the address
  clock_offset_s Nullable(Int64) CODEC(LZ4)     -- how far the clock of this host was ahead at the end; NULL = unknown
) ENGINE = MergeTree ORDER BY round
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE bigbrotr.checks (
  type   Enum8('open' = 1, 'read' = 2, 'write' = 3, 'nip11' = 4, 'http' = 5,
               'dns' = 6, 'ssl' = 7, 'net' = 8, 'geo' = 9, 'stored' = 10, 'retained' = 11,
               'live' = 12) CODEC(LZ4),          -- live: written by collect only
  host   UInt32 CODEC(LZ4),                      -- always set
  relay  UInt32 CODEC(LZ4),                      -- 0 for host and address checks (dns, ssl, net, geo)
  at     DateTime64(3) CODEC(LZ4),               -- start of the check
  port   UInt16 CODEC(LZ4),                      -- ssl: the port of the handshake; 0 otherwise
  round  UInt32 CODEC(LZ4),                      -- 0 for a row of collect
  monitor UInt16 CODEC(LZ4),                     -- vantage id of this census
  method UInt8 CODEC(LZ4),                       -- version of the check definition: census from 1 (census-v1 = 1),
                                                 -- collect from 128 (collect-v1 = 128)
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
  ms          Nullable(UInt32) CODEC(LZ4),       -- open: TCP connect start to upgrade (no DNS); read: REQ to first
                                                 -- EVENT or EOSE; write: EVENT to OK; nip11: GET; dns; ssl: handshake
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
  events      Nullable(UInt32) CODEC(LZ4),       -- read: events before EOSE (0 = empty relay, still ok);
                                                 -- live: EVENT messages in the bucket
  last_at     Nullable(DateTime64(3)) CODEC(LZ4), -- live: last message or pong of the bucket (at = the first)
  doc         Nullable(FixedString(32)) CODEC(LZ4), -- nip11: sha256 of the raw body -> docs
  doc_norm    Nullable(FixedString(32)) CODEC(LZ4), -- nip11: hash without volatile fields (change detection)
  server      LowCardinality(Nullable(String)) CODEC(LZ4), -- http, and open with an answer other than 101: Server header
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
  conformance Array(LowCardinality(String)) DEFAULT [] CODEC(LZ4), -- nip11: codes of the conformance rules, sorted (v0.5)
  rule_version UInt8 DEFAULT 0 CODEC(LZ4)        -- nip11: the version of those rules; 0 on other rows (v0.5)
) ENGINE = MergeTree
PARTITION BY toYYYYMM(at)
ORDER BY (type, method, host, relay, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE bigbrotr.docs (                     -- NIP-11 documents, global by content
  sha256   FixedString(32) CODEC(LZ4),
  body     String CODEC(ZSTD(9)),
  first_at DateTime64(3) CODEC(LZ4),
  facts    String DEFAULT '' CODEC(ZSTD(3)),  -- the fields that the census extracted: the JSON object of latest.nip11 from
                                             -- software to retention (census.md#checks)
  rule_version UInt8 DEFAULT 0 CODEC(LZ4)    -- the version of the conformance rules that made facts; the newest row wins
) ENGINE = ReplacingMergeTree(rule_version) ORDER BY sha256
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE bigbrotr.certs (
  fingerprint FixedString(32) CODEC(LZ4),
  der         String CODEC(ZSTD(9)),
  subject_cn  String CODEC(LZ4),
  san         Array(String) CODEC(LZ4),
  issuer_org  LowCardinality(String) CODEC(LZ4),
  issuer_cn   String CODEC(LZ4),
  not_before  DateTime CODEC(LZ4),
  not_after   DateTime CODEC(LZ4),
  key_type    LowCardinality(String) CODEC(LZ4)  -- rsa-2048, ecdsa-p256, ed25519; the object identifier of a type with
                                                 -- no word
) ENGINE = ReplacingMergeTree ORDER BY fingerprint
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE bigbrotr.ip_info (
  ip          IPv6 CODEC(LZ4),
  edition     LowCardinality(String) CODEC(LZ4),
  asn         Nullable(UInt32) CODEC(LZ4),
  as_org      LowCardinality(String) CODEC(LZ4),
  prefix      String CODEC(LZ4),
  country     FixedString(2) CODEC(LZ4),
  lat         Nullable(Float32) CODEC(LZ4),
  lon         Nullable(Float32) CODEC(LZ4),
  accuracy_km Nullable(UInt16) CODEC(LZ4),
  cdn         LowCardinality(String) CODEC(LZ4)  -- provider when the address is in config/cdn-ranges.txt; '' otherwise
) ENGINE = ReplacingMergeTree ORDER BY (ip, edition)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'record';

CREATE TABLE bigbrotr.alias_tests (
  relay       UInt32 CODEC(LZ4),                 -- the tested address: relay id, or 0 for a candidate
  url         String CODEC(LZ4),                 -- the tested address
  reference   UInt32 CODEC(LZ4),                 -- the relay it is compared with
  at          DateTime64(3) CODEC(LZ4),
  method      LowCardinality(String) CODEC(LZ4), -- 'live-v1'
  step        Enum8('none' = 0, 'random-path' = 1, 'document' = 2, 'content' = 3, 'one-document' = 4) CODEC(LZ4), -- 'none': a result with no connection (census.md#alias-retest); 'document': an alias verdict by the document rule (census.md#document-rule)
  catch_all   Nullable(UInt8) CODEC(LZ4),        -- step 1, made in this test or cached from an earlier one (30 days): the host answers on a path that cannot exist; NULL: no step 1 (a pair test), or no result at step 1 (step 'random-path', verdict 'inconclusive')
  doc_norm_relay Nullable(FixedString(32)) CODEC(LZ4), -- NIP-11 doc_norm of each side (step 2: recorded, never decisive)
  doc_norm_ref   Nullable(FixedString(32)) CODEC(LZ4),
  n_relay     UInt16 CODEC(LZ4),                 -- events returned by each side
  n_ref       UInt16 CODEC(LZ4),
  overlap     Float32 CODEC(LZ4),                -- Jaccard overlap of the id sets
  access_relay LowCardinality(String) CODEC(LZ4), -- access answer of each side: '', 'auth', or the CLOSED prefix
  access_ref   LowCardinality(String) CODEC(LZ4),
  verdict     Enum8('alias' = 1, 'separate' = 2, 'inconclusive' = 3) CODEC(LZ4)
) ENGINE = ReplacingMergeTree
ORDER BY (reference, at, sipHash64(tuple(relay, url, method, step, catch_all, doc_norm_relay, doc_norm_ref, n_relay, n_ref,
                                         overlap, access_relay, access_ref, verdict)))
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'record';
```

Rules that the columns carry:

- `fail` and `skip` always have a `reason`. `unknown` means the round failed the canary or the monitor itself was at fault (for example no IPv6 route); such rows never count as relay evidence.
- A NULL value with `status = ok` means "ran, no such value" only where that is possible (an `http` answer with no `Server` header). A list is never NULL: an AAAA answer that is empty is `[]`; a failed AAAA query has `status = fail`. The one exception is `cname` and `ptr` of a `dns` row: `''` is "answered, no record" and NULL "the query failed", or for `ptr` "not asked", in an `ok` row ([census.md#check-result](census.md#check-result)).
- There is no boolean such as `ssl_valid`. TLS has one handshake with chain verification; `verify` is its result, and the certificate is read from the same handshake. Why: in the test corpus `ssl_valid` flips on 17,153 of 18,206 relays (measured), an error of measurement.
- DNS answers are sorted and kept in typed arrays; the TTL is not stored. Why: 331,184 DNS documents in the test corpus become 6,972 without the TTL (measured).
- NIP-11 change detection uses `doc_norm`, which drops `created_at_lower_limit` and `created_at_upper_limit`: 3,784 distinct documents in the test corpus become 2,230 (measured).
- The write probe writes up to three rows a day: `retained` (the event of the day before is still there, with `probe_age_s`), `write` (the relay's answer to the new one) and `stored` (that one read back on another connection). A `write` that is `ok` carries the reason `after-auth` when the write succeeded only after NIP-42 AUTH with the probe key ([census.md#write-probe](census.md#write-probe)).
- **Rows of collect.** collect writes the outcome of each new connection it opens as a `checks` row through its writer, in its own epoch: type `open`, and `read` when it read, `method` = 128 (`collect-v1`), `round = 0`, the reason of [census.md#check-result](census.md#check-result) and `ms`; and one `live` row per relay and 5-min bucket in which its sockets delivered, with `at`, `last_at` and `events`. The census judges these rows by time, so a round that failed the canary discards the rows of its time ([census.md#health-evidence](census.md#health-evidence)). collect never writes relay state; `relay_status.failed_run` and `live_event_at` are only counters for `status`.
- **The open clock.** `open.ms` starts at the TCP connect of the attempt that won and ends at the 101: `tcp_ms + tls_ms + upgrade_ms`. `dns_ms` is apart, so a cold or a cached resolution does not change a latency. `tcp_v4` and `tcp_v6` are written by the census only; collect writes `family` and leaves them `''`.
- **Kept headers.** `retry_after`, `server`, `cf_mitigated` and `via` are kept only from an upgrade answer other than 101; they tell an nginx limit from an upstream that is gone, and a CDN bot challenge from an operator who refuses ([census.md#refusals](census.md#refusals)).
- The key starts with `type`, the order of [census.md#check-result](census.md#check-result): the derived tables and publication read one check type over all relays of a round. The history of one relay reads one range per type.
- <a id="equal-rows"></a>**An equal row can be there twice, so that none is missing.** An epoch goes again after an insert that failed, and ClickHouse can have the rows of it already: its answer was lost, one of its views failed ([#collect-span](#collect-span)), or a call for the disk failed ([flow.md#one-sync](flow.md#one-sync)). What a start does not surely find on the disk goes again too ([flow.md#doubt](flow.md#doubt)). So the reader takes equal rows as one, by the engine of the table:

  | Table | Two equal rows | How to read it |
  |---|---|---|
  | `checks`, `rounds`, `relay_state_log` | for good: a plain `MergeTree` | `SELECT DISTINCT` of what tells two rows apart, wherever rows are counted, summed or replayed, or the newest few are taken. A `max`, an `argMax`, a set and an `IN` need nothing |
  | `sessions`, `events`, `transitions`, `retention`, `samples`, `alias_tests`, `imports`, `relays`, `hosts`, `docs`, `certs`, `ip_info`, `kind_lists`, `prune_log`, `prune_kept`, `headline_log`, `deletion_log`, `rank_runs`; beside the record `relay_latest`, `derived_state`, `prune_keys` and the locators `id_index`, `tags`, `by_time`, `by_author`, `by_arrival` | until a merge: a `ReplacingMergeTree` | `FINAL`, or `GROUP BY` the key; the same exceptions |
  | `sightings` | until a merge: `min` of `first_seen` and of `ins` for each key | `GROUP BY` the key |
  | `config_log`, `prune_stats`, `relay_canon` | no: nothing sends such an insert again. A start that failed writes a row of its own time, a removal that goes again a copy of its own time, and a change of the map a version of its own | as it is; the map by the newest version |

  What merges into statistics or a list of days follows its own rule ([statistics.md#sum-once](statistics.md#sum-once)); `check_day`, `collect_span` and `session_span` hold sets, a least and a largest time, which a second copy leaves as they are. The views of `bb` and of an exported folder give each row once. Rows as they are stored, so two equal ones too, are in the files of an export, in `bigbrotr sql` on a table, and in the numbers of rows of `status disk`, which are those of the parts. A page of the checks of a relay takes equal rows as one after its read, because they stand side by side in its order, and reads more when it came out short: a `DISTINCT` holds every check of the relay (measured on 26.8.73, 90,000 made-up checks of one relay: 92 ms and 57 MiB, against 18 ms and 9 MiB).

  A machine check in the gate reads every statement of the product, of the job SQL and of the views on `checks`, `rounds` and `relay_state_log` ([code.md#ci](code.md#ci)): a read whose form does not clear it stands in the list of the check, with the reason why a second row changes nothing (test `exact::equal_rows_are_read_as_one`). No page, no document of `/v1` or `status` and no statistics table moves when each row is there twice (tests `states_matrix::every_row_twice_changes_no_answer`, `states_matrix::every_row_twice_changes_no_statistics_table_of_the_first_half`, `…_of_the_second_half`). A stored count also moves when equal rows merge, so one that decides whether something is computed again has a second sign beside it: two rows can merge while one comes.

  Why no insert token (`insert_deduplication_token` with `non_replicated_deduplication_window`), which would skip the second insert: ClickHouse writes the token into its list before the part has its place, and does not look for the part later. Measured on 26.8.73: when the move of the part fails, or the server is killed right before it, the insert with the same token is taken for done and its rows are gone, with no error. After an error the writer cannot tell that case from a view that failed. A row twice is read as one; a row that is missing is never found.
- <a id="alias-tests-key"></a>**The key of `alias_tests` is the whole row.** A row can go again after a lost answer, a kill or a restore ([census.md#alias-journal](census.md#alias-journal)); it is equal in every column, so the two merge. Two tests that differ in any column stay two rows, a NULL beside a 0 too. No part of the row is enough: tests of many URLs against one reference run at once and can start in one ms, one verdict can have two tests of one URL, and two of these can compare the same two addresses and end apart. `reference` and `at` come first, for a read by them; the hash holds the rest. The table has no partition, so the two rows meet however late the second comes. Until a merge both are there: a count of tests reads with `FINAL`, and any other reader with `FINAL` or `DISTINCT`. A new column goes into the hash (test `alias_journal::the_key_is_the_whole_row`). `checks` has no such key: every reader would have to read with `FINAL`.
- An alias test row is written for each run, all rows of a round as one insert ([census.md#alias-journal](census.md#alias-journal)); the registry keeps only the latest verdict (`alias_method`, `alias_at`) ([#postgresql](#postgresql)). Tests of candidates have `relay = 0` and the `url`. A pair test ([census.md#alias-test](census.md#alias-test)) has no step 1: `catch_all` is NULL, and `url` and the reference differ only in the scheme. A path test that ends at step 1 has `step = 'random-path'`, counts and overlap 0, and empty access answers: `catch_all = 0` and the verdict `separate` when the endpoint routes by path, `catch_all` NULL and the verdict `inconclusive` when step 1 has no result ([census.md#alias-row](census.md#alias-row)). A test that uses the cached step 1 of its endpoint and parent path makes no step 1 connection and writes the same row, with the cached `catch_all`. A verdict by the document rule ([census.md#document-rule](census.md#document-rule)) has `step = 'document'`, the verdict `alias`, equal access answers, both `doc_norm` equal, and fewer than 10 events on a side; every other row of a test that compared events has `step = 'content'`. When step 3 made a second comparison, the counts, the overlap and the access answers are those of the second; so a row can be `inconclusive` with 10 or more events on both sides and an overlap below 0.5, when the first comparison did not say separate.

Size: per round, 5 rows per relay (open, read, write, nip11, http) plus 2 per host (dns, ssl); `net` and `geo` rows point to `ip_info`. With the probe on, 2 more rows per probed relay. collect adds one or two rows per new connection, and one `live` row per collected relay and 5-min bucket (at most 288 a day). Not measured in this DDL.

Release: v0.3 (`rounds`, and `checks` of types `open`, `read` and `live` for the minimal census loop and for collect, with every column of this DDL but `conformance` and `rule_version`; `rounds.vantage`, `rounds.vantage_asn` and `cdn` in `ip_info` are filled from v0.5, when the databases exist); v0.5 (the other check types, the `checks` columns `conformance` and `rule_version`, `docs`, `certs`, `ip_info`, `alias_tests`). The census tables are settled at the tag `0.1.0`; frozen at v1.0.

<a id="locators"></a>
## Locators: id_index, tags, by_time, by_author

The locators do not hold events. They hold the coordinates to find an event in `events`: `kind`, a pubkey prefix and `created_at` give a narrow range of the `events` key, and the full id decides. They live on the `derived` policy and are rebuilt by `INSERT ... SELECT` from `events`.

```sql
CREATE TABLE bigbrotr.id_index (
  id8        FixedString(8) CODEC(ZSTD(3)),
  created_at UInt64         CODEC(ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3)),
  restricted UInt8          MATERIALIZED kind IN (4, 78, 1059, 30078)   -- 1: hidden from a reader without a token
) ENGINE = ReplacingMergeTree
PARTITION BY restricted
ORDER BY (id8, created_at, kind, pk4)
SETTINGS index_granularity = 256, min_compress_block_size = 4096,  -- a block for each granule, not for 32
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE TABLE bigbrotr.tags (                     -- single-letter tags only (NIP-01)
  name       FixedString(1) CODEC(ZSTD(3)),
  value      String         CODEC(ZSTD(3)),
  created_at UInt64         CODEC(ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3)),
  id4        FixedString(4) CODEC(ZSTD(3)),
  restricted UInt8          MATERIALIZED kind IN (4, 78, 1059, 30078)
) ENGINE = ReplacingMergeTree
PARTITION BY restricted
ORDER BY (name, value, created_at, kind, pk4, id4)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
         primary_key_ratio_of_unique_prefix_values_to_skip_suffix_columns = 1;   -- else the index has no created_at

CREATE TABLE bigbrotr.by_time (                  -- feed of a kind, newest first
  kind       UInt16         CODEC(ZSTD(3)),
  created_at UInt64         CODEC(Delta, ZSTD(3)),
  id8        FixedString(8) CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
ORDER BY (kind, created_at, id8, pk4)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         storage_policy = 'derived';

CREATE TABLE bigbrotr.by_author (                -- everything of an author, newest first
  pk8        FixedString(8) CODEC(ZSTD(3)),
  created_at UInt64         CODEC(Delta, ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  id8        FixedString(8) CODEC(ZSTD(3)),
  restricted UInt8          MATERIALIZED kind IN (4, 78, 1059, 30078)
) ENGINE = ReplacingMergeTree
PARTITION BY restricted
ORDER BY (pk8, created_at, kind, id8)
SETTINGS index_granularity = 1024, min_compress_block_size = 16384,
         fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived',
         primary_key_ratio_of_unique_prefix_values_to_skip_suffix_columns = 1;
```

| Locator | Bytes (measured, test corpus) | Rebuild from `events` (measured, test corpus) | Read (measured, test corpus) | Without it |
|---|---|---|---|---|
| `id_index` | 2.72 GB, 16.3 B/event | 10.4 s | event by id, p95 20.5 ms cold, 8.7 ms warm (bucket 00) | — |
| `tags` | 6.26 GB, 479 M rows, 37 B/event | 80.7 s | latest 100 of one value: 2–3 ms warm, 14–49 ms cold | — |
| `by_time` | 1.87 GB, 11.2 B/event | 4.7 s + 24.4 s OPTIMIZE | latest 100 of kind 1, 7 or 9735: 2–3 ms | 21–116 ms, a scan of the kind (4 threads) |
| `by_author` | 1.89 GB, 11.3 B/event | 5.8 s + 25.3 s OPTIMIZE | latest 100 of an author with bodies: 4–7 ms | 52–88 ms direct; 27–37 ms through `author_kind` |

Rules:

- **Written in the chain.** The four locators above are written in the parallel step of the write chain, for every body row of the epoch, a richer row of a stored id (a level raise) included ([flow.md#epoch](flow.md#epoch), step 3). `by_arrival` is written before the bodies (below). So each body of an acknowledged epoch has its rows. A writer that stops after its bodies leaves them without: the next start of collect writes the rows of a cut epoch from the keys in its journal, and the release of a stopped import those of its block ([#unclean-stop](#unclean-stop)). While the `state` of the table in `derived` is not `ok` ([statistics.md#rebuild](statistics.md#rebuild)), an id not found in `id_index` answers "index incomplete", never "not found". It answers the same, with a wait of seconds, while the body is in an epoch that is not acknowledged: a miss asks `by_arrival` for the id under each open number, each number that a journal of collect holds and each later one, as that table names a body before it is stored. This is one more statement for each answer that misses an id, and it reads the epochs that are not done, whatever the size of the record: of 31 M rows none with nothing open, and 166,016 in 39 ms for 100 ids with an epoch of each lane and an import block of 1,000,000 bodies open (measured; test `incomplete::a_missed_id_reads_the_epochs_that_are_not_done`). A rebuild of `by_arrival` empties it, and says when in its `job` row: from its start until then, and as long as an epoch that was open then is open, every miss answers "index incomplete"; so it does for an epoch that a journal held then, until the start of collect ends it or the locator is rebuilt. A restore, and a part that the engine set aside, count as emptied when they wrote the state (tests `chain::a_cut_epoch_gets_its_locators`, `incomplete::a_body_that_is_being_stored_is_not_absent`, `chain_5::one_sync::a_miss_in_an_epoch_of_a_journal_is_index_incomplete`). A list says only what is acknowledged. Why in the chain and not in the daily job: a feed must show the last minutes, and the direct feed read is the one that slows the writer under load.
- **Levels.** `tags` holds the single-letter tags that the row keeps: of a `meta` event only the `d` of an addressable kind. The other three cover every level.
- **`tags` holds single-letter tags only.** Multi-letter tags (`expiration`, `client`, `bolt11`) are read from the body. The third element of a tag (NIP-10 marker, relay hint) stays in the body: a thread is a multi-hop read anyway.
- <a id="restricted-partition"></a>**The restricted kinds are a partition of `id_index`, `tags` and `by_author`**, and of `author_relay` and `author_kind` ([statistics.md#author-relay](statistics.md#author-relay), [statistics.md#author-kind](statistics.md#author-kind)). The rule: a table that a reader without a token reads by an id or a person, and that holds these kinds, is cut by `restricted`. The keys of the five start with an id or a person and hold the kind late or not at all, so in one partition the rows of a read would tell such a reader that an id is stored, or how many hidden events a person has ([api.md#restricted-cost](api.md#restricted-cost)). The engine computes `restricted` from `kind`, so no writer names it but in `author_relay`, which has no kind, and its row policy closes the partition 1. A statement of that reader has no `FINAL` on them: there the engine reads the partition 1 too, unless `restricted` is in the key, as in `author_relay` (measured on 26.8.73, a receiver in `tags`: 24,597 rows with it, 16,389 without). Nor does one name `_part_offset`: in a table with no cut it counts the hidden rows too (measured: 0 and 4 for two public rows with 3 hidden ones between them; 0 and 1 with the cut). Other tables need no cut, but for one: in one whose key starts with the kind (`events`, `by_time`, `current`, `list_span`) the policy closes a range of the key; `sightings` is read by an id only at the `created_at` of an event that the reader already has; the rest holds no row of these kinds, or that reader has no grant on it ([security.md#public-mode](security.md#public-mode)). The one is `by_arrival`, whose key is the epoch and then the id. A walk by arrival asks it only for ids that the reader may see, but a cursor written by hand is a position in that key, and the rows of the walk change where it passes a hidden row that starts a block of 1,024 or ends a part. What a visitor can learn from that is accepted ([api.md#arrival-cost](api.md#arrival-cost)), because of the price of a cut there: every live epoch writes this table, a synced insert of 1,338 rows took 140 ms without a cut and 280 ms with one (p50 of 200, 26.8.73, 4 cores, a busy disk, so rough), and the parts are twice as many. A read of the five by a user with no policy, as one with a token or the known read of collect, takes up to one granule more for a person and one in each part more for an id, and an insert with both sorts of kinds makes two parts; the thresholds of the governor are of a partition. Measured on `id_index` with 107 M rows, 17% of them of these kinds, one table without and one with the cut (26.8.73, 4 cores, a loaded host): an insert of an epoch of 1,338 rows 9 and 15 ms at p50 (server time), 6.3 and 8.8 ms of CPU; an id with a token 5.3 and 8.2 ms, without one 9.1 and 9.0 ms; 1.73 GB both. A change of the set is a new table and a rebuild. Tests: `rebuild::locator_equals_events` (the rows of these kinds, and they alone, are the partition 1 after a rebuild), `chain::locator_parts_are_of_a_partition` (160 parts in each partition are 160 for the governor), `public::a_key_of_an_id_or_a_person_is_cut` (a table that gets the grant is red until it has the partition), `public::hidden_rows_move_no_granule`.
- **The index of `tags` and `by_author` has every column of the key.** By default the engine leaves the later ones out of the index in memory when the first ones differ in 90% of the granules; then a slice of time of a person with many events reads all of them. Measured on 26.8.73, 2% of the time of a receiver of 1,000,000 events: 24,576 rows with the setting, 1,007,616 without; the index of `by_author` for 11 M rows grows from 87 to 282 KB. Test `public::a_slice_of_a_person_is_a_slice`.
- <a id="lookup-blocks"></a>**The blocks fit the read by one key.** The engine unpacks a whole compressed block, and by default closes none under 64 KiB: 32 granules of `id_index`. Measured (ClickHouse 26.8.73, 18 M rows in 3 parts, one thread, the files in memory; bytes from the files and CPU, medians; two values are two tables with the same settings):

  | Table, smallest block | Read by keys | Merge into one part | Disk |
  |---|---|---|---|
  | `id_index`, 64 KiB | 200 ids 37 MB, 61 and 57 ms; 2,000 ids 172 MB, 274 and 281 ms | 5.71 and 5.67 s | 262.4 MiB |
  | `id_index`, 16 KiB | 13 MB, 32 ms; 106 MB, 188 ms | 5.74 s | 254.8 MiB |
  | **`id_index`, 4 KiB** | 4 MB, 22 ms; 50 MB, 128 ms | 6.62 s | 258.5 MiB |
  | `by_author`, 64 KiB | 200 authors in one day 27 MB, 66 and 71 ms | 3.47 and 3.32 s | 204.1 MiB |
  | **`by_author`, 16 KiB** | 10 MB, 41 ms | 3.70 s | 204.4 MiB |
  | `by_author`, 4 KiB | 6 MB, 27 ms | 3.95 s | 207.0 MiB |
  | [`deletion`](statistics.md#deletion), 8,192 rows, 64 KiB | the marks of 50 events 87 MB, 291 and 296 ms; of 1,000 385 MB, 1,256 and 1,255 ms | 6.33 and 6.63 s | 409.9 MiB |
  | **`deletion`, 1,024 rows, 16 KiB** | 17 MB, 74 ms; 312 MB, 830 ms | 6.54 s | 426.5 MiB |
  | `deletion`, 256 rows, 16 KiB | 5 MB, 50 ms; 175 MB, 618 ms | 7.69 s | 432.4 MiB |

  A merge of `id_index` costs 16% more CPU than with 64 KiB. That is little beside the lookups of collect: in three hours of a running installation its merges took 54 s of CPU and its lookups 2,938 s. A read of the whole table takes a third more too (96 → 128 ms of CPU for 4 M rows); no reader makes one. `by_author` and `deletion` are read by the lists of the API, so their merge decides: `deletion` has 6.6 M rows here, and blocks alone save nothing, for a granule of 8,192 of its rows is over 64 KiB. An insert costs the same with each of them (20,000 rows, 60 runs each: 7.8 to 8.0 ms and 6.4 to 6.7 ms). `tags` and [`transitions`](#transitions) keep the default: their granules of 8,192 rows fill a block of 64 KiB in most columns, and no smaller block made a read of 200 keys faster.
- **Prefix collisions.** A prefix only narrows the range. `pk4` collides (about 11,600 pairs at 10 M authors, estimate), so the full pubkey and id in `events` decide what a page shows. A count takes the key of a locator for the event, and 8 bytes for an author ([api.md#counts](api.md#counts)).

**`by_arrival`** (v0.4) is the locator of the walk `sort=arrived_ms` ([api.md#arrival](api.md#arrival)): one row per body that arrives, of every writer, keyed by `(epoch, id8)`, with the number of the epoch that holds the row ([flow.md#epoch-number](flow.md#epoch-number)). Every writer writes these rows first, then its bodies, and an epoch or a block is not acknowledged without them ([flow.md#epoch](flow.md#epoch), step 2; [#import](#import)). After a crash between the two, the journal row of the epoch gives the rows of the bodies that landed again at the next start, and none to a body that was stored before the epoch. So no body is without its row, the bodies of an import are on the walk as those of collect, and a client that keeps its cursor misses no row, also across a power loss. Cost: 15.6 B per event (measured on 2.6 M events of the test corpus with under one row an epoch; a longer epoch costs less) and one more part per epoch or block. A rebuild (after a restore, after the engine set a part aside, after a migration, or by hand) cannot know the epoch of an old row, so it keys each row with the last epoch of its insert day `ins` (from `batch`, of any writer; a day with no epoch gets the last number of all): a client then gets the rows of the day of its cursor again. The rows of a broken part whose day is behind a client's cursor do not reach that client: to get them it walks again from that day. A writer writes the rows before the bodies, so the rebuild waits, after it emptied the table, until each number that was open then is acknowledged or its writer has stopped ([#writer-stopped](#writer-stopped)); only then it reads the bodies. While the table is incomplete every page by arrival is `503 index-incomplete` ([api.md#read-paths](api.md#read-paths)) (tests `rebuild::by_arrival_rebuild_epochs`, `rebuild::by_arrival_waits_for_an_epoch_in_flight`). Test `chain::cut_epoch_arrives_on_the_walk` ([api.md#arrival](api.md#arrival)).

```sql
CREATE TABLE bigbrotr.by_arrival (               -- body rows in acknowledged order (v0.4)
  epoch      UInt64         CODEC(Delta, ZSTD(3)),
  id8        FixedString(8) CODEC(ZSTD(3)),
  kind       UInt16         CODEC(ZSTD(3)),
  created_at UInt64         CODEC(ZSTD(3)),
  pk4        FixedString(4) CODEC(ZSTD(3))
) ENGINE = ReplacingMergeTree
PARTITION BY intDiv(epoch, 604800000)            -- a week of epoch numbers, which are milliseconds
ORDER BY (epoch, id8, kind, created_at, pk4)
SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1,
         storage_policy = 'derived';
```

<a id="arrival-window"></a>**The window of `by_arrival`.** Its readers are the walk of the clients that follow the newest, the passes of discovery ([census.md#sources](census.md#sources)) and a count of whole days of kinds, for what came since the last closed day ([api.md#count-of-days](api.md#count-of-days)), so it keeps the arrivals of `[resources] arrivals`, 35 days by default (start value), and not all for ever: at 10 G events and 10 M a day 5.5 GB in place of 156 GB (computed). The record loses nothing: `events` and `sightings` keep every row and every time. A partition is a week of epoch numbers, and maintain drops, once a day, each week that ended before the window ([code.md#maintain-jobs](code.md#maintain-jobs), `keep`); the newest week with rows stays at any age, so a client that waits at the end of the data of a stopped installation is not refused. Before the first drop maintain writes the last insert day that goes into `rolled` of the `derived` row of `by_arrival`. A walk reads it before its rows, and refuses a position before the day after it ([api.md#arrival](api.md#arrival)); when it moved while the walk read, the page is `503 index-incomplete`, and the client asks again; a rebuild reads only the rows with a later `ins`. A longer window takes back nothing that is gone: it grows from the day of the change (tests `rebuild::arrivals_keep_a_window`, `a_position_before_the_window_is_refused`).

The read cost of an arrival page: [api.md#arrival](api.md#arrival), "Cost".

Release: `id_index`, `tags` v0.1; `by_time`, `by_author` v0.3; `by_arrival` v0.4. Locators are not frozen: a change is a drop and a rebuild.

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
  health Enum8('' = 0, 'up' = 1, 'down' = 2, 'unknown' = 3)
) ENGINE = ReplacingMergeTree(at)
ORDER BY (relay, host, type, port)
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

-- Health of a relay per day
CREATE TABLE bigbrotr.relay_health_day (
  relay        UInt32,
  day          Date,
  rounds       UInt16,                                                          -- rounds of the day that judged the relay: the sum of the five outcomes
  answered     UInt16,                                                          -- answered rounds of both writers
  limited      UInt16,                                                          -- new connections failed while a socket delivered
  failed       UInt16,
  refused      UInt16,
  unknown      UInt16,                                                          -- rounds with status ok whose check of the relay is unknown
  open_ok      UInt16,
  read_ok      UInt16,
  write_ok     UInt16,
  open_p50_ms  Nullable(UInt32),
  read_p50_ms  Nullable(UInt32),
  state        Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4),  -- at the end of the day
  health       Enum8('' = 0, 'up' = 1, 'down' = 2, 'unknown' = 3),  -- at the end of the day
  doc          Nullable(FixedString(32)),                                       -- NIP-11 at the end of the day: raw sha256 -> docs
  doc_norm     Nullable(FixedString(32))                                        -- the same document without volatile fields
) ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(day)                                                      -- a day reads the rows of the day before
ORDER BY (relay, day)
SETTINGS index_granularity = 1024, min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';
```

The census writes `relay_latest` after each round, from its own rows (`method` below 128), but none for a `nip11` or an `ssl` that this installation held back (`skip`, `monitor`): the document and the certificate of the check before it stay. A reader that needs the other values of a check (addresses, DNS answers, `verify`, `ip_edition`, probe columns), such as the NIP-66 builder, reads the `checks` row with the same `(type, host, relay, at)` (and `port`). `maintain` writes `relay_health_day` for each UTC day of `at` that has ended, from the census rows of `checks` (`method` below 128; collect's rows are evidence of the life cycle only, [#census-tables](#census-tables)); rounds with `status = unknown` are left out; `rounds` and its five outcomes (`answered`, `limited`, `failed`, `refused`, `unknown`) are the rounds of the day that judged the relay, each with the outcome `core::relay_state` gives it from `checks` and `rounds`, the function the census runs; they come from both writers (a round with only a collect row of the relay counts), and they add up to `rounds`. The other columns come from the census rows only. A relay is online on day D when `answered` is above 0 on D; the last day written is the `done_ins` of its `derived` row (a day number, as `ins`). Both are rebuilt from `checks`.

- **Which relays have a row on day D.** Each relay with a state or a document at the end of D, a census check in D or a round of D that judged it; the counts are 0 where it has none. `state` and `health` are those of its last `relay_state_log` row before the end of D, and `doc` and `doc_norm` those of its last `nip11` row with a document before that time. What D does not change stands in the row of the day before: only the first day that is written reads the rows of all time.
- **The outcomes.** The step reads the rounds and checks again from 7 days and one round before D, from the state that each relay had then in `relay_state_log`, as the census does when it starts; a change of state that no round made (an operator, a validation) begins its evidence again. A round counts on the day of the check that gave it, also when its slice runs across midnight.
- **When a day is written.** D has ended and a round that ended after it is stored, so no row with an `at` in D is still to come ([statistics.md#reach-cut](statistics.md#reach-cut)); without such a round, as when the census has stopped, a day after its end (start value). The statistics job of maintain writes it before the insert days ([code.md#maintain-jobs](code.md#maintain-jobs)), so `relay_census_day` has its day in the same run, the oldest day first, from the day of the first round on. A `job` row `rebuild:relay_health_day`, which a broken part, the load of a backup or the removal of an import run queues, makes it write every day again; the rows are the same.

Release: `relay_latest` v0.3; `relay_health_day` v0.5

<a id="collect-span"></a>
## collect_span: when collect read each address

One row per address that collect ever asked, with the first and the last time at which it surely read it: from the start of a session to its end, live or history, or at a connection that it tried, also one that failed (an `open` or `read` row of collect in `checks`). It also has the newest session of each of the two sockets of the address, live and history, and whether that one has ended. So it says which relays collect reads since a time, which it reads now, and since when it reads each one. `sessions` and `checks` grow with every year of history, and the times of a relay lie between those of all others; this table has a few rows for each address.

```sql
CREATE TABLE bigbrotr.collect_span (
  relay    UInt32                                       CODEC(LZ4), -- the address asked, as sessions.relay
  first_at SimpleAggregateFunction(min, DateTime64(3))  CODEC(LZ4),
  last_at  SimpleAggregateFunction(max, DateTime64(3))  CODEC(LZ4),
  live     SimpleAggregateFunction(max, Tuple(id UInt64, closed UInt8)) CODEC(LZ4), -- the newest live session; id 0: none
  history  SimpleAggregateFunction(max, Tuple(id UInt64, closed UInt8)) CODEC(LZ4)  -- the newest req or neg session
) ENGINE = AggregatingMergeTree ORDER BY relay
SETTINGS min_rows_to_fsync_after_merge = 1, storage_policy = 'derived';

CREATE MATERIALIZED VIEW bigbrotr.collect_span_of_sessions TO bigbrotr.collect_span SQL SECURITY NONE AS
SELECT relay, min(started) AS first_at, max(greatest(started, ended)) AS last_at,
       maxIf((id, status != 'open'), method = 'live') AS live, maxIf((id, status != 'open'), method != 'live') AS history
FROM bigbrotr.sessions WHERE NOT JSONExtractBool(filter, 'lost') GROUP BY relay;

CREATE MATERIALIZED VIEW bigbrotr.collect_span_of_checks TO bigbrotr.collect_span SQL SECURITY NONE AS
SELECT relay, min(at) AS first_at, max(at) AS last_at, (0, 0) AS live, (0, 0) AS history FROM bigbrotr.checks
WHERE type IN ('open', 'read') AND method = 128 AND relay != 0 GROUP BY relay;
```

- **Kept at insert.** Each insert into `sessions` or `checks` writes its addresses here too, whoever sends it: collect, the census, the close of the open sessions at a start. The rows of the census, and the `live` rows of collect, say nothing here. Neither does the row that a restore writes for a lost month ([#lost-month](#lost-month)): its times are the end of the month and the end of the record, and no relay was read then. The collected relays of a month leave out the same row ([statistics.md#coverage](statistics.md#coverage); test `coverage::a_lost_month_is_no_read`). A session of history with no kind to ask (`"kept":[]`, [collect.md#asked](collect.md#asked)) counts in both as any other: no request went out, but its row is an answer for that relay, `unknown` with the reason `not_provable` ([#presence](#presence)). A least and a greatest time are right for a row that came twice, so the reason against a view for a sum ([statistics.md#rejected](statistics.md#rejected)) does not hold.
- **An open session has only its start in the two times.** Its row has no end yet, and a live session goes on for a day: a relay that is read at this moment can have a `last_at` of yesterday. So "read since T" is `last_at` at or after T, or a newest session that is open, as `covered_window.sql` asks it. Each socket has one session after the other, their ids grow, and the row of the end is greater than the one of the start: so `max` gives the state of the newest one, in any order of the rows and with no `FINAL`. The recovery of a live gap is a `req` session beside the history socket: while an older history session goes on after it, on an address with no live session, the address counts as read up to `last_at` only. A session that a crash left open counts as open until the next start of collect closes it, at the time up to which its rows are acknowledged ([#sessions](#sessions)).
- **A read** takes `min(first_at)`, and `max` of the others, by `relay`, because merges come late. A comparison with a time needs neither: one row of the address with `last_at` at or after T, or `first_at` at or before it, is enough. `first_at` has one reader: `bb.presence_of`, which lists for a question with a time only the relays that collect had read by then, and those with a sighting of the event. The address is that of `sessions.relay`; a reader maps it to its canonical relay ([#canonical](#canonical)).
- **Who writes.** The two views alone. They write with the rights of no user (`SQL SECURITY NONE`), so the right to insert into `sessions` or `checks` is enough, and no writer has `INSERT` on this table.
- **When a view fails,** the insert is refused as a whole to its writer, but the engine can have stored the rows of `sessions` or `checks` already (measured on 26.8.73). The chain sends the step again, as after a lost answer ([#writer-stopped](#writer-stopped)), and the address is here then; a row of `checks` can be there twice ([#equal-rows](#equal-rows)).
- **Computed again.** A stop can come between a row and what the views write of it, in the epoch that it cuts. After each start of ClickHouse or of the host `maintain` sends the `SELECT` of both views over all rows, at its first tick ([#unclean-stop](#unclean-stop)). Until then only an address that collect read in that epoch, and at no other time of the question, is missing from an answer. Cost, measured on 26.8.73 with 3 cores: 2.4 M sessions and the 41.9 M `open` and `read` rows of a year take 0.4 s, and 1.6 s with nothing in the page cache, in 5 MB of memory; the `live` rows, the most of `checks`, are not read, because the key starts with `type`. `restore` does the same before it ends, because a backup does not hold the table and the parts that it brings back pass no view.
- **What a removal changes: nothing.** `prune`, `keep` and an alias of a relay leave `sessions` and `checks` as they are ([#prune](#prune)), so the two times are always those of stored rows, and "read since then" stays true when the events of that time are gone. An import brings no session and no check, so the relays of a folder have no row until collect asks them.

Release: v0.6

<a id="session-span"></a>
## session_span: what the sessions of a day covered

The windows that the closed `req` and `neg` sessions wrote, by the insert day of the session ([#session-day](#session-day)). `coverage_span` has the days that the statistics closed ([statistics.md#coverage](statistics.md#coverage)); a count takes the days since then from here ([api.md#counts](api.md#counts)), so it reads no session: with 2.4 million sessions of a year its read of the coverage takes 7,535 rows and about 30 ms of CPU, and from `sessions` itself 248,993 rows and 132 ms (measured). With no closed day, as after a restore until `coverage_span` is there again, it takes every window of this table, and gives a few rows for each relay all the same.

```sql
CREATE TABLE bigbrotr.session_span (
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

CREATE MATERIALIZED VIEW bigbrotr.session_span_of_sessions TO bigbrotr.session_span SQL SECURITY NONE AS
WITH if(JSONHas(filter, 'kept'),
        arrayFilter(k -> k.1 <= k.2, arrayZip(arrayPushFront(arrayMap(k -> k.2 + 1,
                                                JSONExtract(filter, 'kept', 'Array(Tuple(UInt16, UInt16))') AS kept), 0),
                                              arrayPushBack(arrayMap(k -> k.1 - 1, kept), 65535))),
        JSONExtract(filter, 'skipped', 'Array(Tuple(UInt16, UInt16))')) AS skipped
SELECT ins AS day, relay, access, method,
       groupUniqArray((t_from, t_to, skipped, found > 0)) AS spans
FROM bigbrotr.sessions WHERE method IN ('req', 'neg') AND status != 'open' AND (t_from < t_to OR found > 0)
  AND NOT JSONExtractBool(filter, 'present')
GROUP BY day, relay, access, method;
```

- **Kept at insert.** Its view `session_span_of_sessions` writes it at each insert into `sessions`: a session that covered nothing and found nothing has no window here, and neither has one that asked the present state of people alone ([collect.md#present-state](collect.md#present-state)): no count has its months. A window that comes twice is there once, so a row that is sent again, or unmerged rows, change no answer. What [#collect-span](#collect-span) says of the writers and of a view that fails holds here too.
- **Computed again** by `maintain` at the start of ClickHouse or of the host ([#unclean-stop](#unclean-stop)), and by `restore` before it ends: a backup does not hold the table. Each statement has the limits of a job ([flow.md#jobs-limits](flow.md#jobs-limits)) and reads the sessions of one month: 34 months with 6.6 million sessions take 8 s and 38 MB of memory at most (measured), where one statement for all of them takes 851 MB and fails at a limit of 500 MB; the rows are there twice, 10 MB more, until a merge. A count does not wait for it and is right meanwhile: the table is never emptied, and windows that are there already add nothing. Only after an unclean stop the sessions of the epoch that it cut are missing until then. A restore that lost a month first takes the month out of the windows of `sessions` ([#lost-month](#lost-month)), so none is here.
- **What it does not have: the saturated seconds** of a session. `coverage_span` has them (`holes`) from the close of the day, and until then a count takes such a second as covered.
- **What a removal changes: nothing.** `prune`, `keep` and an alias leave `sessions` as it is, and a horizon that a removal at the relay made is in `retention`, which the count reads beside this table.
- **What a reader learns.** When a session of a relay ended, the time and the kinds that it asked, and whether it found an event: no number, no id and no kind of an event. A relay that gave only events of the restricted kinds has the same rows as any other.

Release: v0.6

<a id="check-day"></a>
## check_day: what the checks of a day say of a relay

One row per relay and UTC day, with the newest check of each kind and the runs of that day. The relay list and the document of a relay need the newest check of 30 days, and the median and the failures of 24 h; `checks` has a hundred rows for each relay and day, in the order of the relays, so a read of the newest ones reads them all.

```sql
CREATE TABLE bigbrotr.check_day (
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

CREATE MATERIALIZED VIEW bigbrotr.check_day_of_checks TO bigbrotr.check_day SQL SECURITY NONE AS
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
      FROM bigbrotr.checks WHERE relay != 0 AND type IN ('open', 'read', 'write', 'nip11', 'stored', 'retained')
                    AND (method < 128 OR auth_challenge = 1))
GROUP BY day, relay;
```

- **Kept at insert.** Its view `check_day_of_checks` writes it at each insert into `checks`, by the census and by collect. Of a check of collect it takes one thing, the AUTH challenge of a `read`; a `skip` says nothing. Each value is the greatest one or a set, so rows in another order, a row that comes twice, or unmerged rows change no answer. What [#collect-span](#collect-span) says of the writers and of a view that fails holds here too.
- **It keeps the rows and not the rules.** Which answer refuses, asks for a login or fails is judged by the reader, with the functions of the census ([census.md#failing](census.md#failing)): a changed rule needs no new table.
- **A read** takes the days of its window, `max` of the newest checks and the union of the sets, and leaves out what is older than its first millisecond: the greatest row of a day is in the window, or no row of that day is.
- **What it costs.** Measured on 26.8.77 with 5,000 relays, 30 days of `open` and `read` rows (14.4 M), 1.05 M rows of the other checks and 20,000 documents: the statement of the relay list reads 0.34 M rows, and 0.99 M before a merge, 90 MB, in 0.6 s with 2 threads; from `checks` it read 15.5 M rows, 1.69 GB, in 2.1 s. A visitor has 20 M rows a statement ([api.md#sql-limits](api.md#sql-limits)), so this statement ends at about 100,000 relays in place of 6,500. One relay takes 28,000 to 63,000 rows. An insert of 200 checks takes 19 to 23 ms in place of 11 to 17.
- **It has a window.** `maintain` drops, once a day, each month that ended 40 days ago or earlier ([code.md#maintain-jobs](code.md#maintain-jobs), `keep`): no reader looks back further than 30 days. So it does not grow with the record. `checks` keeps every row.
- **Computed again** by `maintain` at the start of ClickHouse or of the host ([#unclean-stop](#unclean-stop)), and by `restore` before it ends, from the checks of the last 40 days: a backup does not hold the table. Each statement has the limits of a job ([flow.md#jobs-limits](flow.md#jobs-limits)) and reads the checks of one day: 40 days of 1,800 relays, 3.0 M `open` and `read` rows as staging has them, take 39 MB of memory at most, and of 5,000 relays 164 MB (measured), where one statement for all the days fails at the 477 MB of a job on the smallest machine.

Release: v0.10

<a id="postgresql"></a>
## PostgreSQL: registry, cursors, epochs, jobs

Everything that must change together, in one transaction, and that weighs megabytes.

```sql
CREATE TABLE host (                      -- one row per host name; v0.1, so relay.host references it from the first migration
  id      integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  name    text NOT NULL UNIQUE,          -- lower case, IDN in punycode
  network text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki')),
  conns_full timestamptz,                -- when the 60 new connections of the host are all back (collect.md#limits); NULL = all are there
  pace       smallint,                   -- the requests a minute of collect that the host takes, from its answers (collect.md#pace); NULL = the start value
  pace_refused       smallint,           -- the pace that the host refused last
  pace_refused_until timestamptz         -- until then the pace stays below pace_refused
);

CREATE TABLE endpoint (                  -- one row per (host, scheme, port, parent path): the scope of step 1 of the path test (the pair test writes no row)
  host         integer REFERENCES host(id),
  scheme       text NOT NULL CHECK (scheme IN ('ws', 'wss')),
  port         integer NOT NULL,
  parent       text NOT NULL DEFAULT '', -- the parent path of the tested URLs: '' at the root, '/relay' for /relay/x (census.md#alias-test)
  catch_all    boolean,                  -- alias test step 1; NULL = not tested, or no result yet
  catch_all_at timestamptz,              -- re-tested after 30 days
  random_access   text,                  -- what the random path of that step 1 answered, for the document rule (census.md#document-rule):
  random_event    boolean,               --   its access answer ('', 'auth', or the CLOSED prefix), whether it returned an event,
  random_doc_norm bytea,                 --   and the doc_norm of its NIP-11 document; all NULL when catch_all is not true, random_doc_norm also with no document
  PRIMARY KEY (host, scheme, port, parent)
);

CREATE TABLE relay (
  id                integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,  -- never reused
  url               text NOT NULL UNIQUE,      -- canonical URL with its path
  norm_version      smallint NOT NULL,
  host              integer REFERENCES host(id),   -- NULL for import pseudo relays
  network           text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki', 'import')),
  state             text NOT NULL CHECK (state IN ('active', 'dormant', 'alias', 'blocked')),
  health            text NOT NULL DEFAULT 'unknown' CHECK (health IN ('up', 'down', 'unknown')),  -- the word of the last judged round; a reader shows it until health_until
  evidence_at       timestamptz,               -- newest evidence that the census judged of the relay (census.md#health-word); NULL before the first
  health_until      timestamptz,               -- until when that evidence keeps the word of health; NULL: no word holds
  state_at          timestamptz NOT NULL,
  alias_of          integer REFERENCES relay(id),  -- set only when state = 'alias'
  alias_method      text CHECK (alias_method IN ('live-v1', 'import', 'operator')),  -- import: an alias state an import brought; operator: bigbrotr relay alias
  alias_at          timestamptz,
  recheck_at        timestamptz,               -- next alias test or dormant check
  secret_path       boolean NOT NULL DEFAULT false,  -- never published
  discovered_at     timestamptz NOT NULL,
  discovered_source text NOT NULL,             -- seed | event | nip66 | directory:<name> | operator | import:<id>
  discovered_from   bytea,                     -- id of the first source event; NULL for seed, operator, directory
  last_mentioned_at timestamptz
);
CREATE INDEX relay_host ON relay (host);  -- each session, pause and new connection asks for the relays of one host: without it, a read of the whole registry

CREATE TABLE alias_journal (             -- the rows of the alias tests that ClickHouse does not hold yet: the transaction of a verdict writes them, the census epoch of the next round sends them and deletes them (census.md#alias-journal)
  id   bigserial PRIMARY KEY,            -- in the order of the commits: the session of the census lock alone writes here
  test jsonb NOT NULL                    -- a row of alias_tests, by column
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

CREATE TABLE candidate_day (             -- the URLs found to be no relay: how many each UTC day, and why
  day     date NOT NULL,                       -- of the last attempt
  network text NOT NULL,
  reason  text NOT NULL,                       -- candidate.last_reason of that attempt
  urls    integer NOT NULL,                    -- the candidates that it made 'expired'
  PRIMARY KEY (day, network, reason)
);

CREATE TABLE relay_state_log (           -- every change of state, health or round outcome
  relay      integer REFERENCES relay(id),
  at         timestamptz NOT NULL,
  from_state text,
  to_state   text NOT NULL,
  health     text,
  round_outcome text CHECK (round_outcome IN ('answered', 'limited', 'failed', 'refused', 'unknown')),  -- NULL when no round wrote the row
  alias_of   integer,
  reason     text NOT NULL,
  round      integer,
  copied     boolean NOT NULL DEFAULT false,  -- v0.3: the census copied the row to ClickHouse (census.md#registry-writes)
  PRIMARY KEY (relay, at)
);

CREATE INDEX relay_state_log_not_copied ON relay_state_log (relay, at) WHERE NOT copied;  -- v0.3: the rows the census copies next

CREATE TABLE cursor (
  relay  integer PRIMARY KEY REFERENCES relay(id),
  pos    bigint,                         -- start of the oldest gap of live that no recovery answered, Unix ms, NULL = none (collect.md#live)
  pinned bigint                          -- oldest receive time not yet acknowledged of a cold partition, Unix ms
);

CREATE TABLE batch (                     -- one row per acknowledged epoch: the history of W
  epoch    bigint PRIMARY KEY,           -- from v0.4 the number that the writer took in open_epoch: the millisecond of the seal (flow.md#epoch-number)
  writer   text NOT NULL,                -- live | bulk (the lanes of collect) | import:<id>
  w        timestamptz NOT NULL,         -- all rows of this writer up to w are written
  ins      integer NOT NULL,             -- insert day of the rows of this epoch
  rows     bigint NOT NULL,
  chain_ms integer NOT NULL
);
CREATE INDEX batch_w ON batch (writer, w);      -- for W of a lane, which each answer reads: without it, a read of every epoch since the start
CREATE INDEX batch_ins ON batch (writer, ins);  -- for the last insert day of a writer, which maintain reads to know whether a day is closed

CREATE TABLE open_epoch (                -- v0.4: one row per epoch number that is taken and not acknowledged; the walk by arrival ends below the lowest (flow.md#epoch-number)
  epoch    bigint PRIMARY KEY,           -- the millisecond of the seal, or 1 above the highest number of batch and open_epoch when that is higher
  writer   text NOT NULL,                -- live | bulk (the lanes of collect) | import:<id>
  bodies   integer NOT NULL DEFAULT 0    -- of an import: how many bodies its block writes; open_body holds their keys (#import)
);
CREATE TABLE open_body (                 -- v0.4: the bodies of each open block of an import, by their whole keys, written before the first of them is sent: nothing else names each of them once the writer has stopped (#import); they go with the number
  epoch    bigint NOT NULL REFERENCES open_epoch (epoch) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
  part     integer NOT NULL,             -- the place of the row among those of its block, from 0
  keys     bytea STORAGE EXTERNAL NOT NULL, -- at most 10,000 keys of 74 B: kind 2, pubkey 32, created_at 8, id 32; little-endian
  PRIMARY KEY (epoch, part)
);

CREATE TABLE epoch_journal (             -- v0.2: each epoch of collect with a body row or, from v0.3, a sample, in rows of at most 5,000 entries and 5,000 samples: one transaction writes all rows of an epoch before its bodies, and its acknowledgement deletes them all (flow.md#epoch); collect only: an import (v0.4) writes none
  epoch    bigint NOT NULL,              -- the number of the epoch, from v0.4 the one taken in open_epoch, for live in the same transaction; a retry writes the rows again
  part     integer NOT NULL DEFAULT 0,   -- the place of the row among those of its epoch, from 0
  parts    integer NOT NULL DEFAULT 1,   -- how many rows the epoch has: a reader takes no part of it for the whole
  ins      integer NOT NULL,             -- insert day of the epoch's sightings and samples
  n        integer NOT NULL,             -- entries in rows
  rows     bytea NOT NULL,               -- n entries of 88 B, one for each sighting of a body of the epoch: kind 2, pubkey 32, created_at 8, id 32 (the events key), relay 4, method 1, first_seen 8 (ms), level 1 (the stored number at which the body arrives, 0 when the store held it before the epoch: api.md#arrival); little-endian; relay, method and first_seen 0 for a body with no sighting (provenance off)
  m        integer NOT NULL DEFAULT 0,   -- v0.3: samples rows in samples; 0 in a row written before v0.3
  samples  bytea NOT NULL DEFAULT '',    -- v0.3: m `samples` rows of the epoch's final session rows, 64 B each in the column order of #samples: relay 4, session 8, id 32, created_at 8, kind 2, claim 1, outcome 1 (the stored numbers), asked_at 8 (ms); little-endian; their ins is the row's ins
  PRIMARY KEY (epoch, part)
);

CREATE TABLE live_journal (              -- each epoch of live from its seal until a sync has put it on the disk of ClickHouse, whole (flow.md#one-sync); empty where ClickHouse syncs each insert, and after a clean stop
  epoch    bigint NOT NULL,              -- the number of the epoch
  part     integer NOT NULL,             -- the place of the row among those of its epoch, from 0
  parts    integer NOT NULL,             -- how many rows the epoch has
  ins      integer NOT NULL,             -- its insert day, which stays open for the day job while the row is there
  acked    boolean NOT NULL DEFAULT false,  -- the epoch has its batch row, and its cursors have moved
  whole    bytea STORAGE EXTERNAL NOT NULL,  -- a cut of at most 1 MB of the epoch: its rows of each table and its cursor moves, as JSON in one zstd frame
  PRIMARY KEY (epoch, part)
);

CREATE TABLE chain_token (               -- v0.2: one row, written once by migrate (id 1, ON CONFLICT DO NOTHING) and never changed: the end of every chain query id of collect (#writer-stopped)
  id       smallint PRIMARY KEY CHECK (id = 1),
  token    uuid NOT NULL DEFAULT gen_random_uuid()  -- 122 random bits of the engine; no ClickHouse user but collect can read it; never printed, logged or served
);

CREATE TABLE installation (              -- one row, written by migrate: the id of this record, by which a backup target names the installation that writes to it (deploy.md#target-owner)
  one      boolean PRIMARY KEY DEFAULT true CHECK (one),
  id       uuid NOT NULL DEFAULT gen_random_uuid()  -- no secret: it opens nothing; a restore writes a new one
);

CREATE TABLE collect_fence (             -- v0.3: one row, written by migrate (id 1, ON CONFLICT DO NOTHING); the first take of the collect lock by each writer, and a prune that removes events before it reads the collect lock, replace the token (collect.md#collect-fence)
  id       smallint PRIMARY KEY CHECK (id = 1),
  token    uuid NOT NULL DEFAULT gen_random_uuid()  -- no secret: it opens nothing; a writer of collect that takes its lock again and finds another token exits 1
);

CREATE TABLE collect_stop (              -- v0.3: one row, written by migrate (id 1, ON CONFLICT DO NOTHING); the clean-stop mark that the day closure reads (statistics.md#clean-stop)
  id       smallint PRIMARY KEY CHECK (id = 1),
  clean    boolean NOT NULL DEFAULT false   -- true only after a clean stop: the chain of collect sets it when it ends normally; the first take of the collect lock by a writer clears it
);

CREATE TABLE seen (                      -- v0.3: one row for each lane, made by its first epoch transaction and added to by each one (migrate writes none): what collect has written since its first start; an import is not in it
  lane          text PRIMARY KEY CHECK (lane IN ('live', 'bulk')),
  events        bigint NOT NULL,         -- new bodies: an id that the record held before the epoch is not one
  relays        integer[] NOT NULL,      -- the relays that gave a sighting, each once
  since         timestamptz NOT NULL,    -- the seal of the first epoch
  ins           integer NOT NULL,        -- the insert day of the newest epoch, a day number as ins of the record
  events_ins    bigint NOT NULL,         -- the new bodies of the day ins
  events_before bigint NOT NULL          -- and of the day before it
);

CREATE TABLE job (                      -- jobs and positions, e.g. 'discover:event', 'rebuild:relay_day', 'import:<id>', 'sync:<relay id>:<from>-<to>', 'backup', 'keep', 'canon'
  id         bigserial PRIMARY KEY,
  name       text NOT NULL,
  args       jsonb,
  state      text NOT NULL CHECK (state IN ('queued', 'running', 'done', 'failed', 'refused')),  -- refused: it did not start, and wrote nothing
  started    timestamptz,
  ended      timestamptz,
  checkpoint jsonb
);
CREATE UNIQUE INDEX job_queued ON job (name) WHERE state = 'queued';  -- one queued row per name

CREATE TABLE derived (                   -- one row per derived table: the checkpoint
  tbl      text PRIMARY KEY,
  done_ins integer NOT NULL,             -- last insert day done
  epoch    integer NOT NULL DEFAULT 1,   -- rebuild number; a run of a whole table reads it before and after (statistics.md#monthly-whole)
  canon    integer NOT NULL DEFAULT 0,   -- relay map version the table was built with (data.md#canonical)
  canon_removed integer,                 -- oldest map version of the rows that a rebuild kept for removed months; NULL: none (statistics.md#rebuild)
  kept_months integer[] NOT NULL DEFAULT '{}',  -- months (YYYYMM) a monthly job keeps because their source was removed (statistics.md#month-kept)
  moved_months integer[] NOT NULL DEFAULT '{}', -- months (YYYYMM) of a monthly table that still count by an older map than canon (statistics.md#moved)
  rolled   integer NOT NULL DEFAULT 0,   -- insert day up to which rows are rolled up (statistics.md#roll-up); of by_arrival, up to which they are gone (data.md#arrival-window)
  state    text NOT NULL CHECK (state IN ('ok', 'rebuilding', 'failed')),
  since    timestamptz,                  -- since when state is not 'ok', over every try; NULL while it is
  updated  timestamptz NOT NULL
);

CREATE TABLE invariant_day (             -- the invariant checks of one closed insert day (data.md#write-chain)
  ins        integer,
  name       text,                       -- 'sightings_without_event', 'events_without_sighting'
  value      bigint NOT NULL,            -- rows that break it; 0: it holds
  checked_at timestamptz NOT NULL,
  ms         integer NOT NULL,           -- time of the pass that counted it, per day of the pass
  PRIMARY KEY (ins, name)
);

CREATE TABLE repeats (                   -- harm counters per record partition (data.md#compaction)
  tbl   text,                            -- 'events' | 'sightings' | 'transitions'
  part  integer,                         -- the partition value: YYYYMM, 0 or 1
  rows  bigint NOT NULL DEFAULT 0,       -- rows known to repeat a stored key; added in the epoch transaction
  pruned_at timestamptz,                 -- last prune action whose space returns with a rewrite of the partition; NULL when none
  compacted_at timestamptz,              -- end of the last compaction of the partition, for the base of the backup; NULL when none
  PRIMARY KEY (tbl, part)                -- rows and pruned_at are reset when the partition is compacted
);

CREATE TABLE migration_announce (        -- one row while a migration waits for the schema lock (deploy.md#upgrade)
  id      smallint PRIMARY KEY CHECK (id = 1),
  version text NOT NULL,                 -- the name of the last migration to apply, e.g. 'NNNN_relay_alias'
  at      timestamptz NOT NULL
);

CREATE TABLE part_snapshot (             -- active parts of the record tables at maintain's last daily snapshot
  tbl       text,
  partition text,                        -- partition id, as system.parts gives it
  min_block bigint,                      -- block range of the part
  max_block bigint NOT NULL,
  rows      bigint NOT NULL,
  at        timestamptz NOT NULL,
  PRIMARY KEY (tbl, partition, min_block)
);

CREATE TABLE backup_proof (              -- the last proof of each backed-up table partition (deploy.md#backup-verify)
  tbl       text,                        -- a ClickHouse table, or 'pg:<table>' for a PostgreSQL table
  partition text,                        -- partition id; '' for a table without partitions
  backup    text NOT NULL,               -- the backup whose manifest named the proven piece
  piece     text NOT NULL,               -- the newest piece of the chain that was restored
  cycle     integer NOT NULL,            -- the verify cycle of this proof
  proven_at timestamptz NOT NULL,
  result    text NOT NULL CHECK (result IN ('ok', 'fail')),
  detail    text,                        -- the failed step: file, restore, count, checksum, id, signature
  chain_bad boolean NOT NULL DEFAULT false,  -- set by a failed proof: the next backup starts a new base here
  record_bad boolean NOT NULL DEFAULT false, -- set in its place when the partition of the record is damaged too: a new
                                         -- copy would be damaged as this one
  ok_backup text,                        -- the newest backup on which a proof passed; null before one, and once the
                                         -- piece that passed fails
  restored    text,                      -- which files were restored by which engine (deploy.md#proof-ways); null before
                                         -- a proof that passed by a restore, and after a failed one
  restored_at timestamptz,               -- when
  PRIMARY KEY (tbl, partition)
);

CREATE TABLE refetch (                   -- the stored ids that a refetch asks again for a richer body
  job    bigint,                         -- job.id of the refetch
  id     bytea,
  relays integer[] NOT NULL,             -- relay.id of those that can hold it, the last that gave it first
  PRIMARY KEY (job, id)
);

CREATE TABLE richer_rows (               -- the stored events of a kind that got a richer row (statistics.md#richer-rows)
  kind integer PRIMARY KEY,
  rows bigint NOT NULL                   -- from an import, a refetch or a live copy, since the installation began
);

CREATE TABLE own_events (                -- events this installation signs for the network, exact bytes
  publication text NOT NULL CHECK (publication IN ('nip66', 'nip85')),  -- the publication that signed it: its relays and its rests (nip66.md#own-events)
  pubkey     bytea NOT NULL,             -- the signing key: identity or key_file (NIP-66), a service key (NIP-85)
  addr       text NOT NULL,              -- 'kind:d' of the address; a NIP-85 kind 5 holds the address it deletes
  id         bytea NOT NULL UNIQUE,      -- event id
  kind       integer NOT NULL,
  created_at bigint NOT NULL,            -- a 30166 is removed 3 × frequency after it (nip66.md#expiration); no other row expires but those of an ended NIP-85 view (nip85.md#signing)
  event      bytea NOT NULL,             -- the exact signed JSON; a retry and a REQ send the same bytes
  send_until timestamptz,                -- a 30166: created + 28,800 s, then undelivered sends give up; NULL: no limit
  PRIMARY KEY (pubkey, addr)             -- one event per signing key and address: a newer one replaces it
);

-- The events of a key in the order of a NIP-01 answer: a floor set of 82,000 leaves in pages, each one range of it.
CREATE INDEX own_events_newest ON own_events (pubkey, (-created_at), id);

CREATE TABLE own_event_send (            -- one row per (event, listed relay)
  event       bytea REFERENCES own_events(id) ON DELETE CASCADE,
  relay_url   text NOT NULL,
  sent_at     timestamptz,
  answer      text,                      -- last OK or CLOSED answer, or 'timeout'
  attempts    smallint NOT NULL DEFAULT 0,
  next_try_at timestamptz,               -- tries at 1, 5 and 30 min, then every 30 min
  publication text NOT NULL,             -- those of the event: the sends of a publication go newest first
  created_at  bigint NOT NULL,
  PRIMARY KEY (event, relay_url)
);

-- The due sends in the order they go: a first push of NIP-85 leaves about 82,000 open for each relay.
CREATE INDEX own_event_send_open ON own_event_send (relay_url, publication, created_at DESC, event)
  WHERE sent_at IS NULL;

CREATE TABLE governor (                  -- one row, upserted every 10 s by collect
  id         smallint PRIMARY KEY CHECK (id = 1),
  at         timestamptz NOT NULL,
  credit     bigint NOT NULL,            -- history credit, bytes
  cap        bigint NOT NULL,
  live       text NOT NULL CHECK (live IN ('reading', 'closed')),
  bulk       text NOT NULL CHECK (bulk IN ('may_start', 'days', 'pause', 'stop')),
  guard      text NOT NULL CHECK (guard IN ('none', 'history', 'collection')),  -- disk guard (flow.md#disk)
  p          real, m real, l real,       -- the governor signals of flow.md
  delayed    bigint NOT NULL,            -- engine DelayedInserts, last value
  rejected   bigint NOT NULL,            -- engine RejectedInserts plus NOT_ENOUGH_SPACE errors, last value
  disk_free  bigint NOT NULL,
  wanted     bigint NOT NULL,            -- the ids that wait for a body: in the memory of collect, and `refetch`
  reason     text NOT NULL,              -- reason of the last change
  stages     jsonb NOT NULL              -- the stage summary of status collect
);

CREATE TABLE path_pace (                 -- at most one row, written by the census after each probe, and when dials pass again; no row: the pace of the new connections is the key (collect.md#learned-pace)
  id       smallint PRIMARY KEY CHECK (id = 1),
  at       timestamptz NOT NULL,         -- when it was written: 24 h later the row counts for nothing
  broken   text CHECK (broken IN ('all', 'v4')), -- the last probe reached nothing, over both families or over IPv4 alone, and the dials since fail; NULL: it works
  pace     integer CHECK (pace > 0),     -- new connections a second of the whole host, under the key; NULL: the key
  broke    integer CHECK (broke > 0),    -- the pace that broke the path last: for 24 h pace stays at half of it or less
  broke_at timestamptz,
  holds    integer,                      -- the live sockets of collect while the path took no new connection at 1 a second; NULL: it takes them
  CHECK ((pace IS NULL) = (broke IS NULL) AND (pace IS NULL) = (broke_at IS NULL))
);

CREATE TABLE relay_status (              -- one row per relay, upserted at the 10 s tick when values change
  relay          integer PRIMARY KEY REFERENCES relay(id),
  at             timestamptz NOT NULL,
  socket         text NOT NULL,          -- socket state of collect.md
  class          text CHECK (class IN ('nip77', 'paged', 'live')),  -- history class from the probe; NULL = not probed
  probed_at      timestamptz,
  page           integer,                -- the count at which the relay cut an answer (collect.md#page); NULL = no answer was cut since the last probe
  depth_limit    bigint,                 -- created_at top of the deepest window the relay refuses (collect.md#spot-checks); NULL = none; a probe clears it
  auth_required  boolean,                -- the relay refused an anonymous read
  refused_until  timestamptz,            -- end of the host pause, written into every relay row of the host (collect.md#backoff)
  refused_wait   integer,                -- current pause in seconds; doubles at each refusal in a row, up to 6 h
  refused_daily  boolean NOT NULL DEFAULT false,  -- the pause is the 24 h one of the 403 rule (collect.md#backoff, rule 7), not one that the relay asked for
  refused_since  timestamptz,            -- first refused round of the current run of refusals; NULL after an answer or a failure
  outcome        text CHECK (outcome IN ('answered', 'failed', 'refused')),  -- last new connection, any role; a status counter (the census evidence is the checks rows)
  outcome_reason text,                   -- check reason of census.md#check-result, or the refused answer
  outcome_at     timestamptz,
  failed_run     smallint NOT NULL DEFAULT 0,  -- failed new connections in a row; a counter for status only (the census reads the checks rows)
  conns_full     timestamptz,            -- when the 12 new connections of the relay are all back, for all roles and the CLI (collect.md#limits); NULL = all are there
  day            date,                   -- the UTC day of the counters below
  conns_day      integer NOT NULL DEFAULT 0,   -- new connection attempts of all roles and the CLI that day, refused and failed ones included
  requests_day   integer NOT NULL DEFAULT 0,   -- REQ, COUNT, NEG-OPEN, requests by ids, all roles
  refusals_day   jsonb,                  -- refusals by answer, each once: the HTTP status, rate-limited, blocked, notice_rate, notice_limit, notice_slow
  spot_checks_day jsonb,                 -- spot checks by claim and result (collect.md#spot-checks)
  broad_filters_refused boolean,         -- the probe flag of collect.md#class; NULL = not probed
  history_filter text CHECK (history_filter IN ('kept', 'known', 'public', 'all')),  -- the kinds of the history requests that the relay took at its last probe (collect.md#class); NULL = not probed
  attempts       integer NOT NULL,
  next_attempt   timestamptz,
  last_error     text,
  live_rate      real,                   -- events/s
  live_event_at  timestamptz,            -- last event received on the live socket; a counter for status (the census evidence is the live rows of checks)
  live_filter    text CHECK (live_filter IN ('kept', 'known', 'public', 'all')),  -- the kinds of the last live subscription that the relay took (collect.md#live-filter); NULL = none yet
  bucket         real,                   -- live token bucket level
  read_pause_ms  bigint,                 -- live read pause today: the actor starts it again at 0 at each UTC day
  credit_bytes   bigint,                 -- history credit in flight
  served_today   bigint,                 -- bytes served today (history and audit)
  cold_bytes     bigint,
  pinned         bigint,                 -- oldest receive time not acknowledged of a cold partition
  wanted         integer,                -- its ids that wait for a body, in the memory of collect and in `refetch`
  invalid        jsonb,                  -- counts by reject reason today: a session's on the day it ends, those of bodies asked by id on their day
  silence_closes integer,                -- closes for silence today: 0 again at each UTC day
  seen_on_no_other real,                 -- share of the bodies that live made new and that no other relay gave, last 24 h
  no_live        text CHECK (no_live IN ('live_budget', 'address_cap', 'traffic_limit', 'auth_required', 'blocked', 'broad_filters_refused')),  -- why no live connection is kept, by rule: a limit (collect.md#relays, rule 3), or what the relay refuses until a probe says otherwise (collect.md#no-live); NULL when neither holds it
  history        text CHECK (history IN ('asking', 'done', 'refused_age', 'refused_auth', 'refused_size', 'depth_limit', 'not_asked')),  -- whether history goes on (collect.md#history-asks); NULL = not looked at yet, or collect does not read the relay now
  open_found     jsonb                   -- the copies so far of each session that is open, by its id: sessions.found of a row that is not written yet; NULL with none
);

CREATE TABLE role_status (               -- v0.3: one row per role but collect, upserted at each 10 s tick of the role; the status row of collect is governor (flow.md#status)
  role   text PRIMARY KEY CHECK (role IN ('census', 'serve', 'maintain')),
  at     timestamptz NOT NULL,           -- the heartbeat: the time of the last tick of the role
  state  text NOT NULL CHECK (state IN ('running', 'idle', 'stopped')),  -- never 'stale': a reader judges that from at
  since  timestamptz NOT NULL,           -- the start of this run of the role: since_ms of api.md#res-status
  fields jsonb NOT NULL CHECK (jsonb_typeof(fields) = 'object')  -- the fields of the role in bigbrotr.status/1 (api.md#res-status) but state, since_ms and heartbeat_age_s: that document versions them; and config_loaded, the hash of what the role runs (config.md#reload)
);

CREATE TABLE role_start (                -- one row per role that ever started after a run with no clean stop (flow.md#alerts, RoleDown)
  role    text PRIMARY KEY CHECK (role IN ('collect', 'census', 'serve', 'maintain')),
  unclean timestamptz[] NOT NULL         -- those starts, the oldest first: the newest one and those of the 10 min before it
);

CREATE TABLE statement_wait (            -- one row per role that ever waited for ClickHouse to take a statement (flow.md#alerts, ClickHouseBusy); written each 10 s of a wait
  role  text PRIMARY KEY CHECK (role IN ('collect', 'census', 'serve', 'maintain')),
  since timestamptz NOT NULL,            -- since when the oldest statement that ClickHouse refuses waits
  at    timestamptz NOT NULL             -- when the role last said so: a row older than 30 s is of a wait that is over
);

CREATE TABLE alert_state (               -- one row per alert rule, written by maintain (flow.md#alerts)
  alert          text PRIMARY KEY,       -- the rule name, e.g. 'DiskLow'; the row 'heartbeat' holds the last heartbeat request
  severity       text NOT NULL CHECK (severity IN ('critical', 'warn')),
  state          text NOT NULL CHECK (state IN ('firing', 'resolved')),
  since          timestamptz,            -- start of the current or last firing
  value          text,                   -- the value that fired, as shown
  resolved_at    timestamptz,
  notified_at    timestamptz,            -- last delivery to notify_url (or last heartbeat request)
  notify_error   text,                   -- last delivery error; NULL after a success
  reading        bigint                  -- the counter that the rule compared last: for InsertRejected the column rejected of governor; else NULL
);

CREATE TABLE status_hour (               -- v0.3: what maintain saw at its first tick of each UTC hour that ClickHouse answered (flow.md#hours)
  hour      integer PRIMARY KEY,         -- hours since 1970-01-01, UTC
  at        timestamptz NOT NULL,        -- the time of that tick
  tables    bigint NOT NULL,             -- bytes on disk of the active parts of every table, record and derived
  disk_free bigint,                      -- free bytes of the volume; NULL with no new row of governor
  memory    bigint,                      -- bytes of memory that collect uses; NULL while it does not run
  events    bigint,                      -- the events that collect has written since its first start (seen); NULL before the first
  delay_ms  bigint                       -- from the receipt of a live event to its acknowledged row, p95 of the last minute; NULL with no live event in it
);

CREATE SEQUENCE session_id;              -- taken in blocks of 1,000 per process
CREATE SEQUENCE import_id MAXVALUE 65535; -- imports.id and the src of its sightings; never reused
CREATE SEQUENCE rank_run;                -- rank_runs.run, one per ranking computation; never reused (v0.10)
```

Rules:

- A candidate has no relay id; it gets one when validation moves it into `relay` ([census.md#validation](census.md#validation)). `relay block URL` on an unknown URL creates a `relay` row with `state = 'blocked'`, so discovery skips it. The discovery columns are census facts that no later job can rebuild (new relays per day, where a relay was found).
- **One collect per database.** `collect` takes the advisory lock `pg_try_advisory_lock(0x6262636f6c6c6563)` on a session it keeps open, and exits if the lock is taken ([collect.md#role](collect.md#role)). The lock is not a table; it ends with the session.
- **One census per database.** `census` holds `pg_try_advisory_lock(0x626263656e737573)` ("bbcensus") on a session it keeps open. The census is the only process that judges relay state and health; `collect` never writes them ([census.md#life-cycle](census.md#life-cycle)). Two other writes are not judgments: a user transition (`relay add`, `relay block`, `relay alias`, a listed URL, [cli.md#relay](cli.md#relay)), and the alias state that an import brings for an address new to the installation ([#import](#import)). Every later change of such a row is the census's.
- **URL lock.** Each writer of the rows of one relay URL in `relay` or `candidate` (the census, `relay add`, `relay block`, `relay unblock`, the entry of a listed URL, a seed) takes `pg_advisory_xact_lock(0x62627572, hashtext(url))` ("bbur"; the two-key form is a key space apart from the bigint keys of the other locks) in a statement of its own, before its first read of the URL, and holds it to the end of its transaction: a statement that locks and reads would read with a snapshot from before the lock. A seed, a pass of discovery and a group of an import hold many URL locks at once ([#import](#import), "Addresses"): each takes them in one statement, in the order of the hashes, so no two wait for each other. So one URL has one row ([census.md#registry-writes](census.md#registry-writes)). Two URLs with one hash wait for each other, which costs time and no row.
- **Log copies.** The writer marks a `relay_state_log` row `copied` in the last step of the census epoch that holds its ClickHouse copy, or that found the copy on the disk of ClickHouse ([flow.md#doubt](flow.md#doubt)), after the ClickHouse steps of that epoch. It marks the `(relay, at)` set that the census read, never `WHERE NOT copied`, so a row committed after the read waits for the next copy ([census.md#registry-writes](census.md#registry-writes)).
- **Job lock.** A running job (an import, a rebuild, the day job of one table) holds `pg_try_advisory_lock(hashtext(name))` on a session it keeps open; a second runner of the same name exits. A job row in state `running` whose lock nobody holds belongs to a dead process: the next runner takes it over from its `checkpoint`. A row `sync:…` has no lock of its own: only collect runs it, so its lock is the collect lock ([collect.md#relay-sync](collect.md#relay-sync)).
- **One queued row per name.** The index `job_queued` holds it, so two writers that queue a job at once leave one row, and a queued job runs once. A job that runs, or ended in any state, can be queued again: a row that is `queued` has not started, so its run reads the record as it is then.
- **The `keep` announcement.** From v0.4 a `keep` round that picks a month writes the one job row `keep` in state `queued`, with `args` `{"month": "YYYY-MM", "at_ms": <the time the round was due + 24 h>, "keep": <the value of the key>}`, so the round of the next day removes it. A later round at or after `at_ms` removes that month as a `prune_log` action ([#prune-restart](#prune-restart)) and sets the row `done`; the same round announces the next month, when there is one. A round whose `keep` no longer removes that month (longer, larger or `"off"`) deletes the row, or writes the month that it now removes with 24 h of its own, and removes nothing; a changed `keep` that still removes the month keeps `at_ms`. A round that finds `at_ms` more than 24 h ahead (the clock was set back) or more than 7 days past (maintain was stopped, or the clock jumped) announces the month again. maintain copies the `queued` row into `maintain.keep` of its status row ([api.md#res-status](api.md#res-status)), so the announcement and its 24 h survive a restart of maintain ([config.md#keep](config.md#keep)).
- **Import job locks and the prune.** From v0.4 an import takes its job lock `import:<id>` and writes its `running` job row before its first read of `prune_pause`, and reads `prune_pause` and the state of that row again on that session before it loads each block; the prune waits for every import with a `running` row, as for collect ([collect.md#prune-pause](collect.md#prune-pause), steps 2 and 3).
- **Prune pause.** From v0.3 a prune or `keep` that removes events holds `pg_advisory_lock(hashtext('prune_pause'))` on a session of its own from before the row of step 0, under the lock `prune`, until it frees it itself: `pg_advisory_unlock` on that session, after the last change of the record and before the row `done`. Only the answer true lets it write `done`: it proves that the session held the lock through every step. With false or a session error (the session ended while the prune ran: a PostgreSQL restart, a terminated backend) the prune exits 1 and the row stays `running`, as after a kill. collect pauses while a session holds the lock, and a start of collect waits ([collect.md#prune-pause](collect.md#prune-pause)). A crash of the prune frees it, so collect never waits for a dead process. A collect that waits holds `pg_advisory_lock_shared(hashtext('prune_waits'))` on a session of its own, which no process waits for: it says that collect lives. The key is in the key space of the job locks: a job whose name has the same 32-bit hash would pause collect while it runs, which costs arrival seconds and no row.
- **Collect fence.** From v0.3 the session that takes the collect lock reads `collect_fence.token` once it holds the lock. The first session of a writer replaces the token (`gen_random_uuid()`) and keeps the new value, so the start of a collect fences every earlier writer; a later session of that writer that finds another value ends the writer, and collect exits 1 ([collect.md#collect-fence](collect.md#collect-fence)). A prune that removes events replaces the token (`UPDATE collect_fence SET token = gen_random_uuid()`) after it takes `prune_pause` and before it reads the collect lock. From v0.4 `maintain` replaces it too, under the collect lock, when it frees the open number of a collect that nobody starts again ([flow.md#epoch-number](flow.md#epoch-number), rule 3). A table with no row is an error of the take, which frees the lock, never a lock without a fence. The take comes only after both ledgers were read as those of this binary ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 2), so the table is there.
- **Clean stop.** From v0.3 the one row `collect_stop` holds the mark that the day closure reads ([statistics.md#clean-stop](statistics.md#clean-stop)). The first take of the collect lock by a writer sets `clean = false`, in a statement of its own after the write of the fence token and before its first request; a later take of the same writer does not write it. The chain of collect sets `clean = true` when it ends normally, after its last acknowledged epoch. A table with no row is an error of the take, which frees the lock. The table is there at the first take, as for the fence; `migrate` makes its row with `clean` false. From v0.4 `migrate` sets `clean = true` on a database where collect never ran, in a step of its own after its files, at every run that applies, as its user step. In one transaction the step tries the collect key (`pg_try_advisory_xact_lock`, so no take can come until it commits); when it gets the key, the mark is false and there is no `batch` row of collect and no `epoch_journal` row, it sets the mark and writes a new fence token. A writer that took the lock before and lost its session then finds another token at its next take and exits 1, so it sends no PostgreSQL request under the set mark. A stated limit: an epoch with no body and no sample writes no journal row ([flow.md#epoch](flow.md#epoch)), so the first epoch ever of such a writer, in flight while the step runs, can still land its `sightings`, `checks` and `sessions` rows. So a new database starts with the mark set. The rule is in no numbered file ([#migrations](#migrations), "Search path only"). Every role uses the one PostgreSQL user, so who can write the token can already stop collect; a wrong write costs one restart of a collect that lost its session.
- **`seen`.** One row for each lane, so an epoch of live never waits for the row lock of one of history; a reader adds the two (the relays are one list, each once). The transaction that acknowledges an epoch of collect adds the counts of that epoch to the row of its lane, so the two hold each acknowledged epoch once, also when an epoch is sent again. The sightings that a start completes from the `epoch_journal` row of a killed collect are of no acknowledged epoch, so they are not in it. An epoch of the next UTC day moves `events_ins` to `events_before`; one of any other day starts both again. A reader takes the counts of a day by `ins`, so after a midnight with no epoch the count of the new day is 0. The relays are a list and no count: `relay_status` does not say whether a relay ever gave a copy. A writer sends a relay once in its life, so an epoch rewrites the list only when a relay is new.
- **The sessions of the two lanes.** Each lane of the writer has a PostgreSQL session ([flow.md#lanes](flow.md#lanes)). Both hold the collect lock: the first session of a writer takes it alone, writes the fence token, clears the clean-stop mark, takes it in shared mode too and gives the exclusive hold back, and every later session of the writer takes it in shared mode. Each also holds alone the lock of its lane, 0x62626c616c697665 ("bblalive") or 0x62626c6162756c6b ("bblabulk"), so no lane has two writers. A session that ends is opened again: it takes the collect lock, compares the fence token, then takes the lock of its lane. So a writer that has one session left still holds the lock against another collect, and a lane that another collect fenced is not in the way of the session that this collect opens for the same lane (tests `one_lane_loses_its_session`, `fenced_lane_stops_no_other_collect`), and a collect that starts beside it and goes again ends no lane (test `a_start_beside_a_lost_session_stops_no_lane`).
- **Epoch number.** From v0.4 a take of an epoch number holds the lock `epoch_number`, `pg_advisory_xact_lock(0x626265706f63686e)` ("bbepochn"), from before the statement that computes the number to the end of its transaction ([flow.md#epoch-number](flow.md#epoch-number)). A key of its own, not a hash as a job lock has: a job of the same hash would stop the chain of collect while it runs.
- **Per host by sum.** The connection budget and the refusal measure need counts per host. Each relay row counts its own; the count of a host is the sum over the `relay_status` rows of its relays, read in the same statement that reads the host pause before a new connection ([collect.md#limits](collect.md#limits)). The pause itself is written into every row of the host, so a read of one row is enough to obey it.
- **No key table.** The public parts of `identity_key` and `probe_key` are read from their files (`bigbrotr key show`, [cli.md#key](cli.md#key)); no table copies them.
- `relay_status.invalid` takes the reject counts of a session at its end, on the UTC day of the end, and those of the bodies that a refetch asks on the day of the request ([collect.md#verification](collect.md#verification), "Where counters go"). So a live session, which runs up to 24 h before its renewal, gives its counts at its end, all on that day. Why not as they come: the 1% rule ends a session at once ([collect.md#verification](collect.md#verification)), so a relay that sends bad ids or signatures above it shows in the row at the next tick; and the exact counts of each session are in its row of `sessions`.
- `governor` and `relay_status` let `status` work when ClickHouse is down and show the last state when collect is stopped ([flow.md#status](flow.md#status)). They are state, not history: metrics keep the history. `relay_status.seen_on_no_other` is the share of [flow.md#seen-on-no-other](flow.md#seen-on-no-other): of the bodies that live copies made new in the last 24 h, the share that no other relay gave, counted on a sample of 1 id in 64; NULL while the sample holds fewer than 1,000 ids, and for a relay that collect does not ask.
- **`role_status`.** census and maintain from v0.3, and serve from v0.6 (the release of the role, [code.md](code.md#roles)), each upsert their one row at each 10 s tick through `store::Coordination`, in one statement that replaces every column: the heartbeat `at`, the `state` (`running`, `idle`, or `stopped` at a clean stop), the start of the run `since`, and `fields`; the `fields` of maintain also hold the list `setup` of that document and `backup_target` (`s3`, `file`, `unknown` for a `BIGBROTR_BACKUP_URL` that names no target, `null` with none), because maintain is the role that reads the three targets, and `evaluated_ms`, the last tick that evaluated the alert rules, and `pending`, the rules whose condition holds and has not fired them ([flow.md#who-watches](flow.md#who-watches)). maintain writes the row again after each evaluation, and its start takes the time of the run before out of the row. census reads its `fields` from the registry, its checks and its rounds at its start and after each stored round, beside the ticks; they are `{}` until the first read of the run has ended, and `last_round_ms`, the end of its newest round, is `null` before the first. serve writes `listen`, `access_mode` and `requests` from its first tick, which comes once it listens. A role that never ran has no row. collect has no row here: its heartbeat is `at_ms` of the `collect` part of the `governor` row ([flow.md#status](flow.md#status)), so one row per role holds each heartbeat. A reader judges a role from `at` and from the session that holds its schema lock ([flow.md#late-role](flow.md#late-role)): with `at` older than 3 ticks (30 s) and no session the role is down (`RoleDown`, [flow.md#alerts](flow.md#alerts)), with a session it is late, but for a row that says `stopped`: its operator stopped the role, and the row stays until the role runs again. A start ends that word before it reads its file: it sets `state` to `running`, and `at` and `since` to its own time, in a row that says `stopped`, takes `evaluated_ms` out of its `fields`, because the run before says nothing of this one, and leaves the other `fields` and every other row as they are. So the row of a start that fails (a wrong file, a ClickHouse that does not answer) grows old, also when Compose starts the role again and again, and `RoleDown` judges it. `status` reads every row in the one snapshot that reads the `governor` row, so all roles come from one committed state ([api.md#res-status](api.md#res-status)).
- `refetch`: at most 18,000 rows of a job ([collect.md#refetch](collect.md#refetch)). An id of a NIP-77 session has no row: it waits for its body in the memory of collect, and a restart of collect loses it with the piece that it belongs to, which covers nothing before its bodies are in the record ([collect.md#nip77](collect.md#nip77)).
- **The trigger `batch_fence`** (v0.3, `migrations/postgres/0001_record.sql`) on `batch`: before each insert, its function takes the schema lock in shared mode for the transaction, with no wait; while a `migrate` holds it in exclusive mode the row is refused (SQLSTATE 55P03), so the epoch is not acknowledged and is sent again ([deploy.md#upgrade](deploy.md#upgrade), "Two versions never write at the same time"). A transaction that wrote the row holds the shared mode to its end, so a `migrate` takes the lock only after it. The trigger runs at an insert, not when its file runs, so the file keeps the rule "Search path only" of [the migrations](#migrations); step 3 of `backup verify` turns off this one trigger on its scratch table (`ALTER TABLE batch DISABLE TRIGGER batch_fence`) before it loads the files, because a scratch copy is no live table and the fence would take the schema lock of the live database; it is the only trigger of the schema ([deploy.md#backup-verify](deploy.md#backup-verify)).
- `derived.done_ins` and `derived.epoch` are copied to the ClickHouse table `derived_state` after each job, so SQL readers see how fresh a table is ([statistics.md#checkpoint](statistics.md#checkpoint)).
- **Day counters.** `conns_day`, `requests_day`, `refusals_day` and `spot_checks_day` start again at 0 when `day` changes. The refusal share of a relay on a day is the sum of `refusals_day` over `conns_day`. The connection and refusal counters are written from v0.3 (`DECISIONS.md`, the day counters row): the connection budget statement writes `conns_day` with `conns_full`; a role counts its requests and refusals in memory and adds them to the rows at its 10 s tick, one statement for all relays: collect in the statement that writes the rows, the census in one of its own; a command of the CLI adds its own at its end. So a crash loses at most one tick of requests and refusals (10 s), and a clean stop loses none; a reader of another process (`status`, the alert `RefusedHigh`) sees them up to one tick behind; a tick that failed gives its counts to the next one, and one whose answer was lost with the connection can count its 10 s twice. A count of a day that is over by the clock of its role goes nowhere, for the row may count the next day already. A connection alone is counted at once, in a statement and a commit of its own: the other roles read `conns_full` before each dial, and a count that waited in memory would let a host get more than its connections ([collect.md#limits](collect.md#limits)). At v0.2 nothing writes them. collect writes `spot_checks_day` from v0.2 ([collect.md#spot-checks](collect.md#spot-checks)). From v0.3 the `checks` rows of collect and census also hold every new connection ([#census-tables](#census-tables)), and the refusal measure reads those ([collect.md#limits](collect.md#limits)).
- **`migration_announce`.** `migrate` writes the row only when a migration is pending (a plain `docker compose up -d` starts `migrate` again and must not pause collect), then waits for the schema lock in exclusive mode. Every role holds that lock in shared mode while it runs and reads the row at each governor tick; maintain cancels its running bulk statement (`KILL QUERY`) when it sees the row. `migrate` deletes the row when it has applied the migrations, and also when it gives up after its wait, so the old roles resume ([deploy.md#upgrade](deploy.md#upgrade)).
- **`part_snapshot`.** Each day maintain replaces all rows in one transaction with the active parts of every record table (`system.parts`: partition, `min_block_number`, `max_block_number`, `rows`). `doctor` checks that each block range of the snapshot lies inside the range of an active part of the same partition, unless `prune` or `keep` dropped that partition since the snapshot (`prune_log`). A merge or a mutation keeps the block range of its source parts, so the check holds while merges run; a part lost in a move leaves a range uncovered ([deploy.md#move-clickhouse](deploy.md#move-clickhouse), [cli.md#doctor](cli.md#doctor)). A prune by kind, author or id can empty a part, which the engine then removes: such a prune deletes the `part_snapshot` rows of each partition it touched, and the snapshot leaves out a part with no row or with deleted rows, so a part of a pruned partition that is lost is seen only from the first snapshot after its compaction. No backup holds the table: `RESTORE` gives each part new block numbers, so a snapshot says nothing on another host. After a restore the check begins again with the first snapshot of maintain there; what the restore itself brought back is proven by the row counts of its manifest ([deploy.md#backup](deploy.md#backup)).
- **Backup runs.** maintain and `backup run` write one `job` row `backup` per backup run, with `args.by` `backup run`, and `args.daily` true in a run of maintain, which the busy message of another command then names ([cli.md#backup](cli.md#backup)): `state` `done`, `failed` or `refused`, with `started` and `ended`. While a backup run goes on, its checkpoint is `{"moved_ms"}`, the time of its last sign of life ([flow.md#alerts](flow.md#alerts), `BackupLate`). `backup verify` holds the same job lock and writes its own row `backup` with `args.by` `backup verify`, and `args.daily` in the step of maintain; its end is no backup. Each writes at its end the checkpoint `{"cycle": {"cycle", "done", "total", "unproven", "oldest_ms", "late"}, "waits", "room": {"used_bytes", "free_bytes", "in_30_days_bytes"}, "error", "fix"}`: the verify cycle on the newest complete backup, its partitions with no passed proof, the time of its oldest proof and how many are late (`cycle` is `null` when the run did not know that backup; [deploy.md#backup-verify](deploy.md#backup-verify), "How far it is"), what a verify waits for with a partition of its turn left, the room of the target after a backup run ([deploy.md#target-room](deploy.md#target-room)), and why it failed or was refused, at most 2,000 characters, with the ways on; each is `null` when there is nothing to say. So `status` shows the proofs and the last error while the target does not answer. A run that a check ends before its first write is `refused`, not `failed` ([deploy.md#backup](deploy.md#backup), "A refused run"); before it has the lock it writes one row with no `args.id`. A refused row is no sign of a record, so `restore` takes engines that hold no more than it and the rows of `migrate` as empty ([deploy.md#restore](deploy.md#restore)). When maintain sees a backup target while no backup run is `done` and no row `backup` is `queued`, it writes one in state `queued` with `started` = that time: once, also with two maintain processes, and also when the first backups failed. A backup run that ended later than the clock says, made while the clock of the host was ahead, counts as none here, and a `queued` row from such a time gets the time of the read, so the alert is not silent until that date. `BackupLate` and `status` read these rows ([flow.md#alerts](flow.md#alerts)).
- **`installation`.** The id of this record, a random UUID: `migrate` writes it once, `restore` replaces it, and nothing else reads or writes it but the commands that write to the backup target ([deploy.md#target-owner](deploy.md#target-owner)).
- **`restore`.** `restore` writes one `job` row `restore`, `done`, with `args.id` = the backup: `migrate` reads it ([deploy.md#upgrade](deploy.md#upgrade)). <a id="recount"></a>At its end it counts the events of the record, each once. `seen` and the counts of the imports came with the backup: they have the events of a month that it lost and those that `prune` or `keep` removed before it, and none that arrived while it ran. The difference goes into a `job` row `recount`, `done`, with `args.events` (negative when events are missing), and `stored` ([api.md#res-status](api.md#res-status)) adds it. With no difference there is no row. `prune --import` writes such a row too: `stored` falls by the events that went with the import, not by those that the import had counted as new, because a restore can have lost some of them, and one that collect saw too stays. Each delete of a month takes off the events that it removes, before collect writes again, and when the prune goes on after a stop also those that a folder import, stopped before its sightings, had brought back. `args.going` names the month, the events, the keys that are absent and the highest data version of the parts, before the delete: a prune that stopped in it or just before it sees by them whether the delete ran, also when events are back or were seen again. A backup copies these rows with the others, and the next restore takes the difference to the sum with them, so nothing is added twice. An event of the lost month that comes again is a new one of `seen`. Tests: `damaged::one_bad_partition`, `damaged::each_restore_counts_once`, `damaged::an_undone_import_counts_what_went`, `damaged::an_undone_import_that_stops_counts_once`, `prune::an_undone_import_beside_another_one_counts_once`, `restored::damaged_month_is_asked_again`.
- **`status_hour`.** maintain writes one row at its first tick of each UTC hour that ClickHouse answered, gives it at a later tick the samples that it does not have (`disk_free`, `memory`, `delay_ms`: NULL until collect has run for ten minutes), and removes those more than 400 days older: the source of the charts of the status page ([flow.md#hours](flow.md#hours)) and of the growth of the last 7 days ([flow.md#growth](flow.md#growth)).
- **`backup_proof`.** The verify step of maintain and `bigbrotr backup verify` write one row per proven partition. A partition with no row is proven first, then the one whose `proven_at` is oldest. `ok_backup` keeps the newest backup on which a proof of the partition passed, also after a failed proof of a newer piece: expiry keeps that backup until a newer piece is proven ([deploy.md#backup](deploy.md#backup)), and `status` and `doctor` show the oldest of them as the last proven one. A failed proof of the piece that passed, whose copy at the target went bad since, makes it NULL. A failed proof sets `chain_bad`; the next backup starts a new base for each such partition and ends every mark, also that of a PostgreSQL file and of a partition that left the record, and the fix text of the alert says that `bigbrotr backup run` does this now. When the same partition of the record is damaged on the data disk too, the row gets `record_bad` in its place, which ends with a proof that finds the record whole, or with a backup that does not name the partition ([deploy.md#record-bad](deploy.md#record-bad)). `restored` and `restored_at` say which files the last restore that passed brought back, by which engine, and when: with the same files and the same engine the next proof reads them alone ([deploy.md#proof-ways](deploy.md#proof-ways)). `status` reads the rows of the current `cycle` ("verified 41 of 112 partitions this cycle") ([deploy.md#backup-verify](deploy.md#backup-verify)).

The end-of-epoch transaction of history, as PostgreSQL logs it (one of live moves `pos` and `pinned` of the live cursors):

```sql
BEGIN;
INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms)
  VALUES (1796811262031, 'bulk', '2026-12-09 10:14:22.000+00', 20796, 41877, 352);
DELETE FROM open_epoch WHERE epoch = 1796811262031;   -- from v0.4: the number is no longer open
COMMIT;
```

If the commit fails, the epoch is not acknowledged: a live cursor stays behind, a session of history covers nothing, and the next round fetches the same window again. The rows already in ClickHouse are not duplicated, because each row has a content key.

Release: v0.1 (`host` with its identity columns `id`, `name`, `network`; `relay`, `cursor`, `batch`, `job`, `session_id`); v0.2 (`governor`, `relay_status`, `epoch_journal`, `chain_token`); v0.3 (`endpoint`, `candidate`, `relay_state_log` with its column `copied`, `derived`, `richer_rows`, `invariant_day`, `repeats`, `alert_state`, `status_hour`, `role_status`, `migration_announce`, `part_snapshot`, `backup_proof`, `collect_fence`, `collect_stop`, `seen`, the columns `m` and `samples` of `epoch_journal`); v0.4 (`import_id`, `open_epoch`, `open_body`, the alias columns of `relay`: an import and `relay alias` write them); v0.5 (`alias_journal`, `candidate_day`, `own_events`, `own_event_send`, `refetch`); v0.6 (`path_pace`); v1.0 (`statement_wait`, `live_journal`)

`host` holds only its identity columns, and its key (`id`) and `name` are settled at the tag `0.1.0` and frozen at v1.0. What the checks find about a host goes into `endpoint` (v0.3) and the census tables (v0.3 and v0.5), never into new columns of `host`.

<a id="write-chain"></a>
## The write chain and the invariants

collect writes in epochs, those of live and those of history each in a chain of its own ([flow.md#lanes](flow.md#lanes)), and each epoch in a fixed order: from v0.4 the number of the epoch, from v0.2 its journal rows, those of live in one transaction with the number ([flow.md#one-sync](flow.md#one-sync) says which journal); `relays` and `hosts` copies that do not exist yet; `events`, from v0.4 `by_arrival` and from v0.5 `transitions`, in parallel; then `sightings`, the locators (`id_index`, `tags`, `by_time`, `by_author`) and, from v0.5, `retention`, in parallel; then `sessions`; then, from v0.3, `samples`; then one PostgreSQL transaction, which also deletes the journal rows. The timing, the permits and the cold partitions are in [flow.md#epoch](flow.md#epoch). The data invariants:

| Invariant | Who keeps it | Who checks it |
|---|---|---|
| No sighting before its body | `events` is the first step; a sighting whose body is in the other lane waits for the acknowledgement of that body ([flow.md#lanes](flow.md#lanes)); NIP-77 ids without a body wait in memory, and their session closes after their bodies | `sightings_without_event` = 0 |
| Every event has at least one sighting when provenance is `all` | Body and first sighting are in the same epoch; from v0.2 the epoch's `epoch_journal` rows hold those sightings until the epoch is acknowledged, and the next start of collect writes them after a crash between the two steps ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3.0) | `events_without_sighting`, outside `off` periods and removed months, and without the events of `prune_kept`, which a `prune --import` kept with no sighting and `doctor` names by their number ([#prune-import-events](#prune-import-events)); a body that a journal row holds is not counted while collect does not run ([cli.md#doctor](cli.md#doctor)). Until that start the statistics job reads `events` by `ins`, so counts stay exact ([statistics.md#no-sighting](statistics.md#no-sighting)) |
| No session beyond the data | `sessions` after `sightings`; a final row waits for the cold rows of its relay ([flow.md#cold-wait](flow.md#cold-wait)) | `doctor`: sessions beyond data = 0 |
| Progress is never newer than the data | cursors and W move only in the last transaction; a cursor move waits with its final row; collect takes a window as covered only once its epoch is acknowledged ([collect.md#coverage-ram](collect.md#coverage-ram)) | `doctor`: cursors beyond acknowledged = 0 |
| The moves of one cursor are written in the order they were reported (from v0.2) | the final rows that move one cursor keep their report order from the actor to the commit ([flow.md#move-order](flow.md#move-order)) | `admit::final_rows_keep_order`, `chain::held_moves_keep_order`, `chain::moves_never_go_back` |
| A relay or host has its copy before its first row | the copy is inserted synchronously before the first insert that cites it | `doctor`; `reconcile` copies missing rows both ways |
| A relay, session or import id and the number of a ranking run are never reused | PostgreSQL sequences; after a restore `reconcile` moves them above the maximum in ClickHouse (`import_id` above `imports.id`, `sightings.src` and the runs that `prune_log` names: an import that was cut can have sightings and no `imports` row, and one that `prune --import` removed has neither; `rank_run` above `rank_runs.run`) | restore test with the two stores at different times |
| `events.ins` is the first insert day of the id | the writer copies the stored `ins` from the dedupe map or the body store ([#events](#events)) | statistics validation against the record |
| No record part with acknowledged rows was set aside by the engine | the sync that covers each acknowledged epoch, and the journal of live before it ([flow.md#one-sync](flow.md#one-sync)) | `doctor`: no loss in `system.detached_parts` for a record table ([#unclean-stop](#unclean-stop)) |

<a id="writer-stopped"></a>**The writer of collect has stopped.** A free collect lock does not prove that nothing more of collect lands. A killed collect leaves its last insert running on the server: ClickHouse cancels an HTTP query when its client closes only if the query is read-only (`cancel_http_readonly_queries_on_client_close`). Measured (#1454, ClickHouse 26.8.59.11, a 400,000-row `events` INSERT of corpus bodies, the client killed 1 s after the server took it): rows kept landing for 6.7 s, 19 s and 47.5 s after the kill. So, from v0.2:

- **The rule.** The writer of collect has stopped only when no session holds the collect lock and no query with a chain id runs.
- **The chain id.** `chain:<database>:<table>:<lane>:<token>`: the inserts of the two lanes run at the same time, so each lane has ids of its own ([flow.md#lanes](flow.md#lanes)). `<token>` is the text of `chain_token.token`, the one PostgreSQL row that `migrate` writes once ([#postgresql](#postgresql)); the writer reads it when it opens. Why a token: ClickHouse keeps a query id unique across all users, the id is a parameter of the HTTP request and no setting, so `readonly = 2` does not restrict it, and the engine never replaces a query of another user. With the public id `chain:<database>:<table>`, any ClickHouse user could hold it: `reader` (the user of `bigbrotr sql`, the BI tools and the MCP agents, [security.md#hostile-reader](security.md#hostile-reader)) with one query of up to 3,600 s, sent again each hour. Measured (#1454, own database and users): while a user with `readonly = 2` and `SELECT` only held `chain:<database>:t`, the insert of the writer user with that id got code 216 in 2.3 ms, and its replace got code 216 in 1.6 ms. Every epoch would fail, every start would exit 1, and `doctor` and the prune would wait. With the token, while the same read-only user held `chain:<database>:t` and an id with a wrong token, the writer user's inserts with the true id were acknowledged (3 of 3) and its replace answered in 2.4 to 3.1 ms (3 of 3).
- **Who can know the token.** PostgreSQL has no user for a reader of SQL, and no ClickHouse user but `collect` and `admin` can read a query id of another user: the read-only user got code 497 on `system.processes`, `SHOW PROCESSLIST`, `system.query_log`, `system.errors` and `KILL QUERY`; of the 153 system tables it could read 24, and none of them held the token while `system.query_log` held 17 rows with it (`system.user_query_log` showed that user only its own queries). So no migration grants a system table that holds query ids or error texts (`system.processes`, `system.errors`, the `system.*_log` tables) to `census`, `reader` or `reader_public`. The token is no credential: it opens nothing, and who learns it can only hold a chain id. collect logs the table of a chain id, never the id; the error of the writer for code 216 names the table and holds no text of the engine ([security.md#logs](security.md#logs)). A copy of the PostgreSQL database keeps its token, so two installations from one backup on one ClickHouse server still differ in `<database>`.
- **The inserts with a chain id.** Each insert of collect's chain carries its chain id: `relays`, `hosts`, `events`, `sightings`, `sessions`, `id_index` and `tags`; from v0.3 `by_time`, `by_author`, `checks` and `samples`; from v0.4 `by_arrival`; from v0.5 `transitions` and `retention`. One id per table and lane, as the id form above. A live writer never leaves such an insert behind: each lane sends one insert into a table at a time and waits for every step. The server still lists a query for a moment after its answer: it sends the answer, logs the query, and only then drops it from the list (#1518). So the next request with the same id can meet the writer's own ended query: measured on 2 cores under CPU load, a second INSERT with the same id sent at once on another connection got code 216 13 times in 1,000, and on hosted CI the second `events` insert of an epoch of two months failed this way (#1834). So when every earlier request of the writer with that id was answered (the stop at start, or the insert before it), code 216 on an insert waits: the writer reads `system.processes` by that id (the column `query_id`, below) until the server lists it no more, at most 60 s, then makes one request on the session of its collect lock, and sends the insert once more. No insert carries `replace_running_query`, so nothing cancels a query: a live insert of another writer with the id keeps it, the waiting writer fails with code 216 when that insert outlasts the 60 s, and after the wait it sends only while its lock session lives, so a writer that lost its lock to another collect goes no further (`CollectLocked`). The chain id stays a fence between two writers of one database. A new writer that sent no stop, and a writer whose request with that id failed or was dropped, do not wait: after a lost connection the server can still run the earlier insert, the retry then fails with code 216 (`QUERY_WITH_SAME_ID_IS_ALREADY_RUNNING`), and the epoch is sent again after the retry wait.
- **No other writer sends a chain id.** The census epoch does not, though it writes `relays`, `hosts` and `checks` through the same writer code, and an import (v0.4) does not: each runs beside collect, and with the ids of collect each would get code 216 for the other's insert. Each sends ids of its own (below).
- <a id="census-ids"></a>**The census ids** (v0.3). A free census lock does not prove that nothing of an earlier census lands either, and the census numbers its rounds from the last stored one ([census.md#check-result](census.md#check-result)). Measured (#1912, ClickHouse 26.8): `INSERT … SELECT number + 1 FROM numbers(3) WHERE sleepEachRow(1) = 0`, the client cut at 1 s: 0 rows right after the cut, 3 rows 4 s later. So a census that Compose starts again after a crash or a lost lock could read its last round before the `rounds` or `checks` rows of the process before it land, and number a round twice; an fsync stall of the record disk is enough to hold such an insert. So each insert of a census epoch (`hosts`, `relays`, `docs`, `checks`, `relay_state_log`, `alias_tests`, `rounds`, `relay_latest`: the census chain waits for each, with no deadline) carries the census id `census:<database>:<table>:<token>`, with the token above, so no reader can hold it. After the census takes its lock ([#postgresql](#postgresql)) and before it reads anything, it sends `SELECT 1` once with each census id and the settings `replace_running_query = 1` and `replace_running_query_max_wait_ms = 60000`, as collect does at its start (below): the engine cancels such an insert of the user `census` and answers only after it ended. Then it reads its last round and copies the missing `relay_state_log` rows ([census.md#registry-writes](census.md#registry-writes)), in a record in which nothing of an earlier census lands. Code 216 there (an insert that did not end in the 60 s, or a query of another user with the id) is an error of the take: the census gives up the lock, logs the table and never the id, and exits 1, and the next start sends the replace again. The replace needs no grant, so `census` still reads no system table that holds a query id. Code 216 on an insert of the census (its own earlier request, which the server still runs after a lost connection or still lists a moment after its answer, #1518) is an error of the epoch, which the census chain sends again after its wait. `doctor` and the prune do not count a census id: they wait for collect only. Not covered, as for collect: a request of the process before that the server has not yet listed when the replace arrives; and, beside a second census process on the same database (a stated limit, [deploy.md#more-than-one-host](deploy.md#more-than-one-host)), an insert that a census that lost its lock session sends before it sees the end of that session. Tests: `census_doors::lock_waits_for_the_earlier_insert`, `census_epoch::inserts_carry_the_census_id`.
- **The import id** (v0.4). An insert of an import carries an id of its own, never a chain id: `import:<database>:<run>:<n>:<token>`, `<run>` the import id and `<n>` the number of the insert in the run, so its parallel streams and its next insert never meet an id that is still listed (#1518). The store function of the chain ids builds it and reads it, by the same rule (the start `import:<database>:` and the end `:<token>`). The writer of an import has stopped when no session holds its job lock `import:<run>` and no query with an import id of that run runs: a killed import's last insert still lands, as collect's does. The prune reads this rule for every import with a `running` job row ([collect.md#prune-pause](collect.md#prune-pause), step 3), and so does the release of its open epoch numbers ([flow.md#epoch-number](flow.md#epoch-number), rule 3). The day closure reads the lock and these numbers in place of the queries ([statistics.md#day-job](statistics.md#day-job)). An import sends each insert only after a read on the session of its lock: an import that lost that session sends nothing more. Not covered, as for collect: a session that ends between that read and the insert (milliseconds); `doctor` counts a body that lands so with no sighting.
- <a id="no-row-comes-back"></a>**No copy brings a removed row back** (v0.5). A statement that writes stored rows again reads them at its start and puts them there at its end, and ClickHouse goes on with it when its client has died: beside a removal it brings back what the removal took. So there is one door for both (`writer::copies`), and nobody asks who writes, or what became of a job, an epoch number or a process.
  - **A copy** holds `pg_advisory_lock_shared(hashtext('copies'))` on a session of its own and has the id `copy:<database>:<session>:<n>:<token>`, `<session>` a UUID: the rows in doubt ([flow.md#doubt](flow.md#doubt)) with the locator rows of a cut epoch or block ([below](#lacking-locators)), the poorer rows of `--to` and of `--marked`, and the partition that takes the place of one whose newest versions stay ([#prune](#prune)).
  - **A removal** is each `DELETE`, dropped or replaced partition of a prune. It takes that lock alone while no query with such an id runs, and frees the lock at its end. The lock shows a copy whose process lives, the id one whose process died.
  - **The waits.** A prune waits at most 300 s (start value) for the copies that run, first before it removes anything, then exits 1. Meanwhile the lock is free, so a start waits for no copy (test `import_writer::a_start_waits_for_no_copy`), only for the one statement that removes rows: 0.6 s for a `DELETE` of 250,000 of 1 M rows, 0.4 s for 1 M of 4 M rows (measured on a busy host). `maintain` does not wait: its release of a stopped import comes at a later tick.
  - **No door is needed** for new rows, for which a prune pauses the writers ([collect.md#prune-pause](collect.md#prune-pause)); for an insert into a working table `<table>_next`, which goes with that table (tried: one that ran on had no row in the next table of that name); and for a locator and a statistics table, which are made again from the record. A statement whose process died before ClickHouse listed it is not covered, as below.

  Tests: `import_writer::no_removed_event_comes_back_with_a_cut_block`, `import_writer::no_richer_row_comes_back_with_a_cut_block`, `import_writer::a_cut_block_waits_for_a_removal`, `import_writer::a_prune_waits_for_the_insert_of_a_dead_release`, `import_writer::a_prune_waits_for_the_copy_of_a_dead_one`, `chain::a_prune_waits_for_the_insert_of_a_dead_start`, `maintain::prune_waits_for_its_release`.
- **The condition.** `async_insert = 0` on the client of the writer ([flow.md#epoch](flow.md#epoch)). Why: the server's queue flushes an asynchronous insert, not the query, so neither the id nor a cancel of the query would cover its rows.
- **collect makes the rule true at its start, with no grant.** `KILL QUERY` needs `SELECT ON system.processes` as a whole (code 497 for a user with `SELECT` and `INSERT` only, and for one that has only the column `query_id`). So after it takes the lock, it sends `SELECT 1` once with each chain id and the settings `replace_running_query = 1` and `replace_running_query_max_wait_ms = 60000`. The engine cancels a running query with that id of the same user and answers only after that query has ended. Measured: 34 to 60 ms in 3 runs on the 400,000-row INSERT, and no row landed after the answer (the count was the same 10 s later); 1.0 ms (median of 20 runs) when nothing runs.
- **When the engine cannot stop the query.** It answers code 216 when the query did not end inside the wait ("already running and can't be stopped"; measured with a wait of 500 ms: the answer came at 502 ms). The start then does not go on: collect exits 1, and the next start sends the replace again ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3.0). The 60 s are above the longest measured `events` step (33 s). The engine gives the same code at once (1 to 2 ms) when a query of another user holds the id; no user can do that without the token, and a test that reads the token uses it to get this answer with no wait (`start::replace_refused_stops_the_start`).
- **`doctor` and `maintain` read the rule** in `system.processes` and wait for it: a query counts when its id starts with `chain:<database>:` and ends with `:<token>`, never by the start alone, so a query of another user with an id of that start is no insert of the chain and holds nothing (`doctor::foreign_query_is_no_chain_insert`). One function of the store builds the ids and makes this read; no other code knows the form. The read needs the column `query_id` and no other. `collect` has that one column (`GRANT SELECT(query_id) ON system.processes TO collect`, a migration of v0.2), because at v0.2 `doctor` runs with the user of the collect service, and the writer reads it in its wait at code 216 (above); `maintain` and, from v0.3, the `cli` service read as `admin`. Measured: a user with this column grant read the chain id of a running insert of another user in 5 ms; `SELECT user`, `SELECT query`, `SELECT *` and `KILL QUERY` gave it code 497, and the insert went on. A user without the grant gets code 497, never an empty answer. A reader that cannot read `system.processes` never takes the writer as stopped: `doctor` prints no document and exits 2 ([cli.md#doctor](cli.md#doctor)), and the prune removes nothing.
- **Not covered.** A request of the killed process that the server holds and has not yet put in its process list when the replace arrives. The server lists an insert when it has the whole body or its first 256 KiB (`max_query_size`). Measured: a whole 8 kB insert was listed 0.3 to 0.8 ms after the client sent it (5 runs), and an insert whose client closed before 256 KiB of its body was never run (0 rows, 3 sizes). The start reaches the replace only after it read its configuration, connected to both engines and took the lock. The crash drill of v0.2 ([code.md#crash-drill](code.md#crash-drill)) is the check: such a body would show as `events_without_sighting` after the next start.
- **Not covered: a second collect beside a live one that lost its lock session.** One collect per database is a stated limit ([collect.md#role](collect.md#role)), and the lock enforces it but for one gap: when the PostgreSQL session of a live collect A ends, the lock is free until A's next request. A writes the journal row of an epoch on its lock session before the `events` step, so A sends no body once it has found the lock taken. What is left needs three things: A's session ends after that journal write; a second collect B starts and completes A's journal row at a moment when no `events` insert of A is listed (B's replace cancels an insert that is listed, and B's completion then finds the bodies that it wrote); A's `events` insert then lands and A's `sightings` step fails. A exits 1 on the lock, and those bodies have no sighting and no journal row. The fault is not silent: `doctor` counts them and exits 3. Reasoned from the code of #1431, not reproduced. From v0.3 the same gap can leave final session rows of A without their samples: A sends its `sessions` insert after B's replace, it lands after B's completion has read the final rows, and A's `samples` insert does not land: A is killed first, or the insert fails and A's retry finds the lock taken. No check counts such a row. Reasoned from the code of #1779, not reproduced.

Readers of this rule: [collect.md#start-stop-crash](collect.md#start-stop-crash) step 3.0, the epoch in flight below, [collect.md#prune-pause](collect.md#prune-pause). The day closure does not read it: a live collect without its lock session can pass it ([statistics.md#clean-stop](statistics.md#clean-stop)). Tests: `chain::earlier_insert_cancelled_at_start`, `chain::a_held_locator_holds_its_own_epoch_alone`, `chain::foreign_query_holds_no_chain_id`, `chain::replace_refused_names_the_table`, `chain::epochs_of_many_months_acknowledged_at_once`, `chain::answered_id_waits_for_its_listed_query`, `chain::lost_lock_in_the_wait_sends_nothing`, `start::replace_refused_stops_the_start`, `doctor::waits_for_a_running_chain_insert`, `doctor::foreign_query_is_no_chain_insert`, `doctor::no_processes_read_is_an_error`.

**The epoch in flight.** The two checks that read the record must not count an epoch that is between its steps: its bodies are on disk and its sightings are not yet. So `doctor` reads the keys that break each check, and counts a key only when a second read finds it too. Before the second read of `events_without_sighting` it waits until each epoch of collect that was in flight is over: the open number of each lane that it saw is gone from `open_epoch`, or the writer of collect has stopped ([#writer-stopped](#writer-stopped)), because then nothing of it can still land and what it left is a fault that the count shows. One exception, from v0.2: a body whose key a row of `epoch_journal` or `live_journal` holds is of an epoch that the next start of collect completes ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3.0), so the second read does not count it ([cli.md#doctor](cli.md#doctor), `epoch-cut`), nor does the check of the sightings count one of `live_journal`, whose body a power cut can have taken. `doctor` reads the journal keys first and makes the second read after it: a start of collect that completes the row between the two has written the sightings before it deleted the row, so in this order no cut body counts; in the other order `doctor` would exit 3 once. Collect seals an epoch at each epoch length, also one with no row, so beside a healthy collect the wait is seconds. A chain has no deadline ([flow.md#epoch](flow.md#epoch)): on the staging host one chain took 29 s and one epoch stayed unacknowledged for 169 s while collect was ready. So the wait has a bound of 300 s (start value: above both measured times, and the wait of `migrate` for the schema lock, [deploy.md#upgrade](deploy.md#upgrade)). When the bound ends the wait, with the lock held and one of those numbers still open, or with the lock free and an insert with a chain id still running, `doctor` prints no document and exits 1 with the problem `epoch-in-flight`, which names the oldest epoch in flight ([cli.md#doctor](cli.md#doctor)). It never prints 0 for a check it did not do: a real fault would pass every reader of the invariants. A collect that is frozen with its session open holds the lock, so it gives the same exit. A sighting is never written before its body, so the second read of `sightings_without_event` needs no wait. The keys stay inside `doctor`; it prints counts only. Tests: `doctor::epoch_between_its_steps_is_no_fault`, `doctor::collect_killed_mid_epoch_leaves_a_fault` (from v0.2 a body with no journal row), `doctor::journaled_cut_epoch_is_no_fault`, `doctor::what_live_sends_again_is_no_fault`, `doctor::journal_row_hides_only_its_cut_bodies`, `doctor::start_between_the_reads_is_no_fault`, `doctor::epoch_in_flight_past_the_wait_is_exit_1`.

**What each check costs.** A check over the whole record is an anti-join of billions of keys: hours of reads, and more memory than the limit of the reader. So the two checks that read the record run once per closed insert day, on the rows of that day only, and keep their result; `doctor` reads the results.

- The day pass of `maintain` counts both checks of its closed insert days while it fills its working tables ([statistics.md#day-faults](statistics.md#day-faults); the closure rule of [statistics.md#day-job](statistics.md#day-job): for collect, a `batch` row with `ins` > *d* or the clean-stop mark), and writes one `invariant_day` row per day and check. They have a position of their own: with no table that lacks the day, or while the tables wait, a pass fills the working tables for the checks alone, and while a prune runs, or after one that began during the pass, the checks wait for a later run ([#prune-restart](#prune-restart)).
- `doctor` reads `invariant_day` (the sum of `value`, the days with `value > 0`, the last day checked), runs the two checks for each open day (every day after the last closed day: after an unclean stop of collect, several, and while collect has not started again it warns `collect-unclean-stop`, [cli.md#doctor](cli.md#doctor)), reads the two PostgreSQL checks and `system.detached_parts`, and answers in under 10 s (start value). Its `doctor/1` fields keep their names ([cli.md#doctor](cli.md#doctor)).
- `doctor --full` runs the two checks over every closed day again, one partition at a time, with progress. Cost: about one read of the record (estimate: hours at 10 G events).

The rule of each check, as `doctor` reads it for an open day *d* and with `--full` (each reads the rows with `ins = d`; the `ins` minmax index leaves out only the granules with no row near that day, so on a month that is collected live it leaves out almost none, 0 of 21, and on an old month with a few late rows most, 785 of 970, measured; the other table is read by the keys of those rows, which its primary key limits to their granules). The pass gives the same counts:

```sql
-- sightings_without_event: ids whose first sighting row is on day d and that have no body
-- (a body stored on an earlier day is found by its key)
SELECT created_at, id FROM bigbrotr.sightings
WHERE (created_at, id) IN (SELECT created_at, id FROM bigbrotr.sightings WHERE ins = {d})
GROUP BY created_at, id
HAVING min(ins) = {d}
  AND (created_at, id) NOT IN (SELECT created_at, id FROM bigbrotr.events
         WHERE (created_at, id) IN (SELECT created_at, id FROM bigbrotr.sightings WHERE ins = {d}))
SETTINGS max_memory_usage = {limit};

-- events_without_sighting (provenance all on day d, no removed month): bodies of day d with no sighting
SELECT count() FROM bigbrotr.events
WHERE ins = {d}
  AND (ins, created_at, id) NOT IN (SELECT ins, created_at, id FROM bigbrotr.prune_kept WHERE ins = {d})
  AND (created_at, id) NOT IN (SELECT created_at, id FROM bigbrotr.sightings
         WHERE (created_at, id) IN (SELECT created_at, id FROM bigbrotr.events WHERE ins = {d}))
SETTINGS max_memory_usage = {limit};
```

**The memory limit of a check.** `{limit}` is min(8 GB, ClickHouse share / 2) in bytes, where the share is that of `[resources] memory` ([config.md#shares](config.md#shares)), and at least 1 B: ClickHouse reads 0 as no limit (start value). Each read of the two checks by `doctor` carries it as a setting of its own query, on the open days and with `--full`; the statements of the pass have the limits of the jobs ([flow.md#jobs-limits](flow.md#jobs-limits)). Why: 8 GB alone is above the whole ClickHouse share of a small installation (1.43 GB at `"3GB"`, 6.95 GB at `"11GB"`), so a check could grow to the limit of the server, and the next allocation could then fail an insert of the writer or a merge (the kind of defect of #1226). With half the share as its limit, a check that needs more fails as its own query (`MEMORY_LIMIT_EXCEEDED`, code 241) with a line that names the check and its limit, and leaves the other half to the writer and the merges. Values: 0.72 GB at `"3GB"`, 3.48 GB at `"11GB"`, 5.20 GB at `"16GB"`, 8 GB from `"25GB"`. 8 GB stays the most: each read takes its days in parts of the keys that fit its limit (below), so no size of day needs more. `doctor` takes the share from the configuration file that it reads and checks; with no such file it uses 8 GB. Tests: `doctor::check_memory_follows_the_share`, `doctor::check_over_its_memory_fails_alone`.

**The parts of a check.** A read of a check holds its keys in hash sets and a hash table of the engine. Measured on the engines of `compose.yaml` (#2027: one read of each check with no range, on the keys of one day with one sighting each and the first *n* M of them in the range): `sightings_without_event` holds 622 B per key at 1.05 M keys, 808 B at 2.11 M (1.59 GiB), 551 B at 3.15 M, 619 B at 4.2 M and 423 B at 6.3 M (2.48 GiB); `events_without_sighting` 409, 528, 361, 402 and 277 B, and where `prune_kept` names each event of the read and each one has a sighting too, the most it can hold, 631 B at 1.05 M keys, 819 B at 2.11 M and 627 B at 4.2 M. The memory per key moves with the hash tables, which double at powers of two of the keys. The keys of the open days have no bound while no role stores a closed day (v0.2: 10.56 M sightings and 6.05 M events after 9.5 h on 200 relays, staging; its one read needed more than 2.18 GiB), and neither do those of a `--full` partition. So each read of a check (of `maintain`, of `doctor` on the open days and with `--full`) takes its days in parts of the keys, each of at most {limit} / 1 KB rows of the table whose keys it reads (`sightings` for `sightings_without_event`, `events` for `events_without_sighting`): 819 B, the most measured, and 20 % above it, rounded up. A row count is at least the key count, so a part stays under its limit. The parts are ranges of `(created_at, id)`, the key of `sightings`: a read of that table takes the granules of its part only, and one of `events` leaves out the months outside it (ranges of the id made each part read every row of the days). One read counts the rows of the days by the top 16 bits of `created_at` (`count()` by bucket, under the same limit), and consecutive buckets join into a part up to its rows; a bucket over them is counted again by the next 16 bits, and inside one second by the first 8 bytes of the id, 16 bits at a time, down to one value, which is a part of its own (hostile ids that share 8 bytes need 2^64 tries of SHA-256 per id). With all rows in one part the read is the read above, with no range. The parts cover every id once, so a key that a writer adds after the count is read once too, and each fault belongs to one key, so the parts count what one read counts. Cost: one more read of the rows of the days. Tests: `doctor::open_days_read_in_parts`, `doctor::epochs_between_the_parts_are_no_fault`, `doctor::one_second_split_by_ids`.

A sighting of a later day counts for a body of day *d*: an epoch whose `events` step landed and whose transaction did not is sent again by the next writer with the insert day of its new seal, so its bodies keep day *d* and its sightings have the later day (test `chain::many_months_stopped_between_partitions`). The day is checked when it closes, so a sighting that lands later leaves the stored value as it was; `doctor --full` counts the day again. Each fault belongs to one day, so `doctor` reads the open days as one range of days with the same rule (in parts of the keys, above), and the stored days and the open days count each fault once.

An id whose first sighting is before day *d* was checked on its own day, so a late sighting of an old event costs nothing here. Cost: one read of the day's keys, the same read as the day pass (20.9 s per test corpus day, measured; about 10.5 min for a day that touches every month at 10 G events, estimate); a day of 10 M keys holds 4.2 to 8.1 GB in one read (423 to 808 B per key, measured, above), so it is read in parts of the keys.

**After a restore.** A backup copies `sessions`, then `sightings`, then `events` ([deploy.md#backup](deploy.md#backup)), the reverse of the chain. So the restored `events` can hold bodies written while the backup ran, with no sighting in the restored `sightings`. `restore` removes them, for the insert days at and after the cut of the backup (the insert day of its last acknowledged epoch, or that of the lane that is behind when collect ran: an epoch of that lane can be sealed on the older day and have no journal row yet) that had provenance `all` (`config_log`), with their rows of `transitions`, which the backup copies after `sightings`, prints the count, and marks those days for the locators. It leaves the events that a prune left with no sighting: those of a month that `prune --provenance` took, and those of `prune_kept` ([#prune-import-events](#prune-import-events)). For the others:

```sql
DELETE FROM bigbrotr.transitions
WHERE (created_at, id) IN (SELECT created_at, id FROM bigbrotr.events
  WHERE ins >= {cut}
    AND (created_at, id) NOT IN (SELECT created_at, id FROM bigbrotr.sightings WHERE ins >= {cut}));
DELETE FROM bigbrotr.events
WHERE ins >= {cut}
  AND (created_at, id) NOT IN (SELECT created_at, id FROM bigbrotr.sightings WHERE ins >= {cut});
```

A body with `ins` at or after the cut has all its sightings at or after it, because a sighting is never written before its body. The backup took `sessions` first ([#engines](#engines)), so no restored session covers those events and `collect` fetches them again, with their real arrival time. Then `events_without_sighting` is 0 and `doctor` exits 0 after a restore ([deploy.md#restore](deploy.md#restore)).

Release: v0.1 (the invariants); v0.3 (`invariant_day`, `doctor` from stored results, `--full`, the detached-parts check, the cleanup after a restore)

<a id="unclean-stop"></a>
## After an unclean stop

An acknowledged epoch comes to no harm: it is on the disk with its locator rows, or `collect` sends it again from the journal of live ([flow.md#one-sync](flow.md#one-sync)). So an unclean stop leaves one thing to repair: the epoch that it cut, which nobody acknowledged.

**A stop of ClickHouse alone loses nothing that it wrote,** also a kill: the kernel keeps the pages, and only a new boot of it empties them (40 kills of the server in the middle of inserts with no sync: each acknowledged row was there, and no part was broken). So such a stop marks no day, and every read answers from the first moment.

**The cut epoch** is ended by `collect` at its start ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3.0). One of history has its keys in `epoch_journal`. Before `collect` ends it, it writes for each body that the epoch stored the rows of `id_index`, `tags`, `by_time` and `by_author`: the stop can have come before them, and a known body writes none later. The key of a body gives its rows but those of `tags`, for which `events` is read by that key, with the id in `PREWHERE`: a granule holds events of others too, and only the tags of the own bodies are read. The release of a stopped import does the same for its block ([#import](#import)). ClickHouse looks for a key in each part that a statement asks, so the keys go one month at a time, and only the parts of that month are asked: 1,000 keys of 24 months read 5.70 M of 6.00 M rows in one statement, and 1,000 keys of one month 0.24 M (measured, 113 parts). Then it counts: each of these bodies has its row in `id_index`, `by_time` and `by_author`, or the epoch stays in the journal, `collect` names the table and ends, and its next start tries again (`tags` is not counted, as a body can have none). So the cost of the end of an epoch follows what the epoch held, whatever the size of the record (tests `chain::the_end_of_a_cut_epoch_follows_what_it_held`, `chain::a_cut_epoch_reads_the_tags_of_its_own_bodies`, `chain::an_epoch_whose_locator_lacks_a_row_stays_in_the_journal`, `chain::a_lowered_body_of_a_cut_epoch_gets_its_locators`).

<a id="lacking-locators"></a>
**What can stop between a body and its locators.** The rule: before a writer sends a body, something that a power cut does not take names it by its key, and stays until its rows are in every locator and on the disk. So each case has one that finds it:

| What stops | What names the bodies | What writes the rows, and when |
|---|---|---|
| An epoch of live | `live_journal`, with the number: the epoch whole (where ClickHouse syncs each insert: as one of history) | the next start of collect sends all of it again, the bodies and the rows of each locator |
| An epoch of history, a refetch, a level raise | `epoch_journal`: their keys | the next start of collect; it counts the rows before it deletes the journal |
| A block of an import | `open_body`, with the number: their keys | the run that goes on, else `maintain` at its next tick; counted before the number goes ([#import](#import)) |
| The start of collect in the middle of this, or the release of a block | the same rows, which go in its last transaction | the next start or tick, from the beginning: a row that is there merges |
| A collect that nobody starts again | its journal: `maintain` frees the number alone | the next start of collect. Until then a miss asks `by_arrival` for the epochs of the journals too, and answers "index incomplete" ([#locators](#locators)) |
| A prune that removes events | none needed: it takes bodies away, never a row of one that stays | `maintain`: the prune queues a whole rebuild of the four locators, as below ([#prune](#prune)) |
| A prune that lowers events | the id, the author and the time stay, and with them the rows of three locators; a body of a cut epoch is a stored body at any level | `maintain`: the prune queues a whole rebuild of `tags` |
| A rebuild of a locator, a restore | none needed: every body is read | `maintain`: the state in `derived` stays `rebuilding` until the end of a whole rebuild ([statistics.md#rebuild](statistics.md#rebuild)) |
| The host, at any of these steps | `live_journal`, `epoch_journal` and `open_body` are in PostgreSQL, committed before the first body; a number and a journal go only after a call of the disk ([flow.md#one-sync](flow.md#one-sync)) | as above; a part of a locator that the engine sets aside and that held acknowledged rows starts a whole rebuild (below) |

`tags` is the one that nothing counts: a body can have no tag, and a count would read the tags of each body again. For it stand the same keys, the answer of the insert, and the call of the disk after it, before the number or the journal goes. Between a power cut and the next start or tick a row of `by_arrival` can be gone too, and a miss of such a body then says "not found" for that time.

**The tables and the parts** are looked at by `maintain`. In the checkpoint of its job row `repair` ([#postgresql](#postgresql)) it keeps the start time of ClickHouse, the boot of the kernel, the form of the sync and, for each table, the highest block number that is on the disk: at each tick it reads the numbers, then makes the sync. It keeps the numbers of before the last boot too, for as long as the ClickHouse of that boot runs. The boot is two values: the boot id of its own host (`/proc/sys/kernel/random/boot_id`, one value for each boot, the same in every container), and the second at which the kernel under ClickHouse started, from the uptime that ClickHouse tells of it (`OSUptime` in `system.asynchronous_metrics`). The second one stands for the boot id of a ClickHouse on another host. A new boot is another id, or a start more than 5 s away: a clock that was set can make one boot look like two, and then a torn part counts as cut only where its blocks are newer than those on the disk. On every start of ClickHouse and after a new boot, `maintain` does the two steps below, and the second one at every other tick too:

1. fills `collect_span`, `session_span` and `check_day` again from the rows of `sessions` and `checks` ([#collect-span](#collect-span), [#session-span](#session-span), [#check-day](#check-day));
2. reads the parts that ClickHouse set aside because it could not read them (`system.detached_parts`). A broken part is **no loss** when the kernel started again and every block of it is newer than the blocks that were on the disk, as nobody acknowledged it, or `collect` has it in the journal of live. `maintain` removes it, with a line in the log. ClickHouse reads the parts that a merge had replaced behind its start, and sets a torn one of them aside up to some seconds later: so each part that the first ClickHouse after a boot sets aside is judged by the blocks of before that boot, at any tick. Every other broken part is a loss, also each one that is found after a later start on the same boot, because then the page cache lost nothing:
   - one of a derived table starts a rebuild of that table ([statistics.md#rebuild](statistics.md#rebuild)) and writes its state `rebuilding` in the same transaction, because the part can hold rows of any insert day (not that of a table that a step fills, as the next step makes it new ([statistics.md#settle](statistics.md#settle)), nor that of `derived_state`: no job rebuilds it, and its inserts are synced, so only the part of a merge breaks there, whose sources the engine still has): until the whole rebuild ends, a miss in a locator answers "index incomplete", and a statistics table gets no day ([statistics.md#lost-rows](statistics.md#lost-rows));
   - a run of the ranking with a broken part in `rank` or `rank_edges`, also one that the cut tore, is dropped whole from both, with one line in the log that names it, and the next run follows ([statistics.md#rank](statistics.md#rank));
   - one of a record table makes `doctor` fail and raises the alert `RecordPartBroken`, because a record row cannot be rebuilt ([flow.md#alerts](flow.md#alerts)).

**A part that ClickHouse can no longer read, while it runs.** On a disk that refused a write, an insert that no good call covered is there as long as the page cache keeps it. After that each read and each merge that meets it fails, for ever, and ClickHouse sets nothing aside. At each tick `maintain` reads the new errors of ClickHouse. One that says that a file cannot be read, or that names a part in doubt ([flow.md#doubt](flow.md#doubt)), starts a look: `CHECK TABLE` reads every part in doubt of the record, the locators and the tables of the views that an insert made (level 0 or 1, so it is small), and `maintain` takes each one that it cannot read out of its table into the folder `detached` and names it in the log. The look needs no name of a file: ClickHouse keeps an error as it was at first, and adds the file later, so for a wrong size or a file cut short `system.errors` names none (measured on 26.8.74), and a disk that refused one write refused more. After a look that takes nothing no error is read for 10 s, and each such look in a row doubles that wait, up to 10 min (start values); an error of the wait is read at its end. A damaged part that stays for a person gives an error at each read and each merge, and a wrong statement of an operator can give one too, while a look at 1,000 parts takes some seconds of the tick. Not looked at are the statistics tables, whose inserts ClickHouse syncs, and the tables of a step, also of a prune: a part that went out of one would be missing in the table that takes its rows. Nobody can say what such a part held, so it counts as a loss, as above. `CHECK TABLE` also calls a part bad that it cannot open at that moment, and an acknowledged one can be among them: its rows stay in `detached`, and ``ALTER TABLE `<table>` ATTACH PART '<part>'``, with the two names from the log, brings them back. The start that follows goes on, and history asks for its bodies again: a body that no good call covered has no sighting and no session that speaks for it ([flow.md#one-sync](flow.md#one-sync); tests `chain_5::one_sync::a_damaged_part_holds_no_start_for_ever`, `chain_5::one_sync::bodies_of_a_damaged_part_are_asked_again`). Any other damaged part was on the disk: that is a fault of the disk, and the part stays where it is for a person.

The steps are idempotent, and they cost seconds. ClickHouse refuses a table with more than 100 broken parts at its start, and a cut epoch of history has one for each of its months, 160 in the test: so the generated configuration lifts the limit (`max_suspicious_broken_parts`, `max_suspicious_broken_parts_bytes`), and the rule above tells a loss.

The statistics tables sync their files and the rename of each part ([#engines](#engines)), so their checkpoint is never newer than their rows. The two `sum` tables (`author_kind`, `current`) are written once: a day whose step did not reach its checkpoint leaves the table marked, and the next run of the day job finds the mark and rebuilds the table, never writes the day again ([statistics.md#sum-once](statistics.md#sum-once), with the cost of that rebuild). ClickHouse syncs each merged part itself, in every table whose rows have to be there after a power cut ([flow.md#one-sync](flow.md#one-sync)).

**The crash drill** ([code.md#crash-drill](code.md#crash-drill)) checks after each cycle:

- no acknowledged event is lost, and after the next start of `collect` each one has its rows in `id_index`, `tags`, `by_time` and `by_author`;
- from v0.4: also, every statistics table equals its rebuild, and `by_arrival` has a row for every acknowledged body row.

Release: v0.2 (the cut epoch and the drill); v0.3 (step 2); v0.6 (step 1)

<a id="partitions"></a>
## Partitions

| Table | Partition | Count |
|---|---|---|
| `events` | `mon(created_at)` | at most 242 for 2020 to 2039 plus overflow (measured on the test corpus: 78 months and partition `0` have rows; partition `1` is empty) |
| `sightings`, `transitions`, `prune_kept` | `mon(created_at)` | at most 242 |
| `prune_stats` | the removed month | at most 242 |
| `checks` | `toYYYYMM(at)` | one per month of census |
| `samples` | `toYYYYMM(asked_at)` | one per month of collect |
| `by_arrival` | a week of epoch numbers | those of its window ([#arrival-window](#arrival-window)) |
| `id_index`, `tags`, `by_author`, `author_relay`, `author_kind` | `restricted` ([#restricted-partition](#restricted-partition)) | 2 |
| the statistics tables of months | the month of the row | [statistics.md](statistics.md) |
| all others | none | — |

The partition of a record table holds no kind list: a list of kinds in a partition expression would freeze for ever, and a scan of some kinds already reads only their granules, because `kind` is first in the `events` key. One partition per month also means one `events` part per hot month per epoch, not two.

The two overflow partitions take absurd dates: `0` holds everything before 2020-01-01, `1` everything from 2040-01-01, up to `created_at = 2^64 − 1`. A valid event with an absurd date is accepted ([collect.md#verification](collect.md#verification)). Partition `0` holds 1,026,522 events (0.61%) and 1.31% of serialized bytes of the test corpus, mostly kinds 2003 and 34236 with original content dates; it ranks 35th of 79 by bytes (measured on the test corpus, #522). More buckets buy nothing, so the two overflow partitions stay; the soak on staging reports the share of partition `0`, and nothing waits for it. Future-dated events do not win as replaceable versions ([#current-state](#current-state)).

The month is the unit of compaction, of `prune` by date, of `keep` and of a move to another volume. It is not a unit of correctness: rows for any month can arrive at any time ([#compaction](#compaction)).

A block of random events touches many partitions: up to 135 for one 1 M-row block of the test corpus (measured). Bulk inserts and the writer (every epoch of collect and of census) set `max_partitions_per_insert_block = 0`: one relay can send valid events of every month in one epoch, and with the default limit of 100 ClickHouse refuses the `sightings` insert of that epoch, which the chain then sends again for ever. The limit saves no part (one insert per partition makes the same parts), and `events` and `sightings` have at most 242 partitions (tests: `chain::many_months_in_one_epoch`, `census_epoch::checks_of_101_months`). The limits on cold parts per epoch are in [flow.md#path](flow.md#path).

**The largest partition.** A compaction or a prune rewrite of a partition needs about its size free (up to 1.34 × measured at full density, [#compaction](#compaction)), so the disk guard `disk_free_min = "auto"` is computed from the largest record partition ([flow.md#disk](flow.md#disk)). The governor reads it at each tick and `maintain` at its own; a record table is one of the storage policy `record`, and an unpartitioned one (`sessions`, `relays`: the one partition `all`) has no month to size:

```sql
SELECT max(b) FROM (
  SELECT table, partition, sum(bytes_on_disk) AS b FROM system.parts
  WHERE database = 'bigbrotr' AND active AND partition_id != 'all' AND table IN
    (SELECT name FROM system.tables WHERE database = 'bigbrotr' AND storage_policy = 'record')
  GROUP BY table, partition);
```

| Partition | Rows | Bytes |
|---|---|---|
| `events` 2026-03, the largest month of the test corpus in bytes (2023-03 has the most events: 13,573,244 against 12,554,003) | 13,338,269 (with the replay rows of test r2) | 11.04 GiB (measured, audit probe) |
| `sightings` 2026-03, one row per canonical relay / per address | 157,073,217 / 210,230,949 | 738 MiB / 831 MiB (measured, same) |
| `events`, a month of 300 M events at the default levels | 300 M | about 85 GB (estimate: 282 B × 300 M) |
| `events`, a month of 300 M events, heavy bodies, every kind `full` | 300 M | about 345 GB (estimate: 1,150 B × 300 M) |
| `sightings`, a month of 300 M events | 2.9 G to 6.9 G | about 20 to 48 GB (estimate: 67.0 to 159.5 B × 300 M) |
| `events`, the full-density month: 434 M events, every kind `full`, test corpus bodies | 434,401,737 | 195.9 GB = 182.4 GiB in one part after `OPTIMIZE` (measured, merged); 191.7 GiB in 54 parts before (measured) |
| `sightings`, the same month, one row per address, live millisecond times | 10,026,331,550 | 52.5 GB = 48.9 GiB (measured, merged) |

The engine merges in the background only up to `max_bytes_to_merge_at_max_space_in_pool` (150 GiB, the 26.8 default, measured). A month in the base case stays below the limit (433 M events × 282 B = 114 GiB, estimate). A month with every kind `full` at full density does not: 182.4 GiB merged (measured), and a heavy month is 345 GB = 321 GiB (estimate). Such a month stays in several parts. What the engine does with it (measured on the full-density month, #523):

- Background merges stop at parts that fit the limit together: after the bulk fill, 4 parts (119.2, 54.5, 6.6 and 2.7 GiB); after 30 minutes of writes at 10 × live, 13 parts.
- The forced merge of a quiet month keeps the limit (`enable_max_bytes_limit_for_min_age_to_force_merge = 1`, the 26.8 default; engine source, `MergeTreeDataMergerMutator.cpp`). With `min_age_to_force_merge_on_partition_only = 1`, which the record tables name, it merges only a whole partition, so a month above the limit never gets it: 13 parts stayed 13 for 25 min with the age lowered to 300 s (measured). The value `0` would merge any range of old parts that fits the limit (three small parts beside the 182.4 GiB part became one within 6 min, measured), but on a month below the limit it also rewrites the whole month for each late part, 30 days after the part lands (measured at small size on 26.8.59.11): with the weekly audit of v0.5, that is the weekly rewrite that [#compaction](#compaction) rejects. So the tables keep `1`, and a month above the limit is left to maintain's harm rule.
- `OPTIMIZE ... FINAL` ignores the limit: 13 parts became 1 part of 182.4 GiB in 1,985 s, with 1.07 × the partition free at the peak ([#compaction](#compaction)).

Several parts cost little up to 30 parts. On the full-density month, warm p50 at 1, 10, 30 and 100 parts: relays of one event 3.1, 3.9, 4.7, 6.8 ms; event by id 8.5, 10.1, 11.6, 14.5 ms; latest kind 0 of a pubkey 3.7, 4.5, 6.2, 11.9 ms; `tags` only 2.2, 2.3, 2.3, 28.2 ms; `REPLACE PARTITION` of the month 18, 45, 119, 361 ms (measured). `FINAL` is cheap only on one part: one day of sightings with `FINAL` took 85 ms on 1 part and 2.5 to 2.6 s at 10 to 100 parts (measured). maintain's harm rule (`OPTIMIZE` above 30 parts, [#compaction](#compaction)) keeps a month out of the costly range. So the partition is the month, and it stays the month: half a month would still be 160.6 GiB in the heavy case, and a week crosses the month border that `prune --before`, `keep` and a move by age use. A higher merge limit is not used: it buys about 0.2 ms per lookup (3.1 ms on 1 part, 3.3 ms on 4 parts) and makes every late part of a quiet month cost a rewrite of the whole month, 33 min of disk at full density.

Release: v0.1; the partition expression is settled at the tag `0.1.0`; frozen at v1.0 ([#freeze](#freeze))

<a id="codecs"></a>
## Codecs and bytes per column

Bytes per row after `OPTIMIZE FINAL`, compressed, with marks and primary key (measured):

| `events` column | Codec | B/event, test corpus | Note |
|---|---|---|---|
| `content` | ZSTD(6) | 278.4 | 539 B raw per event (90.3 GB raw) |
| `tags` | ZSTD(6) | 66.0 | 306 B raw per event as JSON |
| `sig` | ZSTD(1) | 63.7 (measured with NONE) | random bytes: no codec gains; zeros at `meta` |
| `id` | NONE | 31.9 | |
| `pubkey` | ZSTD(3) | 7.1 | |
| `created_at` | Delta, ZSTD(3) | 2.2 | |
| `content_len`, `kind`, `level`, `ins`, `ver` | ZSTD(1 to 3) | 0.72 (bucket 00) | |
| **total** | | **447.1** | 74.86 GB for 167.4 M events; 76.27 GB before `OPTIMIZE`. The column figures (from `system.parts_columns`) add up to about 450 B, 0.6% above the table bytes; both are as measured |

| `sightings` column | Codec | B/row, bucket 00, per address | Alternatives measured (B/row) |
|---|---|---|---|
| `id` | ZSTD(3) | 1.440 | ZSTD(1) 1.454, ZSTD(19) 1.447, LZ4 1.663, NONE 32.0 |
| `first_seen` | ZSTD(3) | 1.263 | Delta+ZSTD 1.733; seconds 0.896 (live data needs milliseconds). Live staging record, 19.0 M rows, 2.43 rows per event (#524): ZSTD(3) 2.075, Delta+ZSTD 2.237, DoubleDelta+ZSTD 2.249, seconds 0.541 |
| `relay` | Delta, ZSTD(3) | 0.479 | ZSTD(3) 0.482, T64+ZSTD 0.550, T64 1.734 |
| `created_at` | Delta, ZSTD(3) | 0.101 | DoubleDelta 0.110, T64 0.176 |
| `kind` | ZSTD(1) | 0.057 | T64+ZSTD 0.134 |
| `ins`, `method` | ZSTD(1) | 0.002 | |
| `src` | ZSTD(1) | 0.0007 (bucket 00, one value) | |
| marks, primary key | — | 0.003 | |
| **total** | | **3.375** | 3.00 on the whole test corpus per address; **5.38 with the rows of one canonical relay merged** |

On the merged test corpus month 2026-03 (157 M rows): `id` 2.79, `first_seen` 1.23, `relay` 0.62 B/row (measured). The ZSTD level does not matter for `id`: the id repeats once per relay in adjacent rows and ZSTD finds it at any level.

Relay ids at import are given in descending order of sightings, so the busy relays have small ids.

<a id="codec-rule"></a>**Every column of a record table names its codec** (an `ALIAS` column is not stored and has none) in the DDL of this file and in its migration: a measured codec (the tables above, `transitions`, `retention`, `prune_kept`, the `String` and array columns of the small tables), the `ZSTD(3)` of the statistics tables (`rank`, `rank_runs`, `rank_edges`, whose node numbers have a `Delta` before it), or `CODEC(LZ4)`, which is ClickHouse's default codec written out, so that `system.columns.compression_codec` names it and the test `every_column_names_a_codec` can read it. `LZ4` means "default", and its reason is one of these:

| Tables | Why the default |
|---|---|
| `sessions`, `samples` | not measured yet: the study "Sessions bytes per day" informs them and gates nothing ([../../ROADMAP.md#studies](../../ROADMAP.md#studies)); 15 B per event for `sessions` and the census tables together (estimate); a result that changes a codec is a plan pull request |
| `relays`, `hosts`, `relay_state_log`, `relay_canon`, `config_log`, `kind_lists`, `prune_log`, `imports`, `docs`, `certs`, `ip_info` | small: one row per relay, host, change, list, action or import, at most a few MB in total (estimate); a codec saves nothing that counts |
| `rounds`, `checks`, `alias_tests` | not measured yet: the soak on staging measures their bytes per day and gates nothing; a result that changes a codec is a plan pull request, like any change of a settled item ([#freeze](#freeze)) |

A derived table may leave a column without a codec (the default): it is rebuilt from the record, and its codecs never freeze ([#freeze](#freeze)). A derived table that grows with the record names its codecs, as the locators and `relay_reach` do. Every other statistics table names one codec for all its columns with the table setting `default_compression_codec = 'ZSTD(3)'`, and `<table>_next`, made `AS` the table, takes it too. The working tables of the day pass keep the default: they hold one day.

Measured on ClickHouse 26.8.59.11, one part per table, on every author of bucket 00 whose key starts with a byte below 26 (967,407 events, 21,763,714 pairs, insert days given by a hash of the id): the twelve large tables `author_day`, `author_kind`, `author_relay`, `current`, `deletion`, `follows`, `kind_day`, `relay_day`, `relay_kind_month`, `relay_list`, `replication` and `write_relay_span` took 55.9 MB with `ZSTD(3)`, 61.8 MB with `ZSTD(1)` and 90.8 MB with the default `LZ4`; `author_relay`, the largest, 1.23 B a row against 2.37 B. `Delta` or `T64` before `ZSTD(3)` on every number took 58.4 and 56.5 MB. One column would gain by a codec of its own: `Delta` on `author_relay.relay` saves 2.3 MB of the 55.9 (that table: 0.97 B a row); the best codec saves less than 0.3 MB on every other column that the engine gives a size for. One codec for all is kept.

Release: v0.1; the codecs of `events` and `sightings` are settled at the tag `0.1.0`; frozen at v1.0

<a id="compaction"></a>
## Duplicates and compaction

Collection is at least once ([flow.md#epoch](flow.md#epoch)). A crash, a retry or a second walk writes rows with the same key. ClickHouse merges them, but not in useful time:

- After two full replays of bucket 00, background merges went from 447 to 10 parts per partition in 2 minutes and then stopped. After 15 minutes, 74% of the duplicate sightings and 99.8% of the duplicate events were still there (measured).
- With duplicates, exact reads stay correct and a plain `count()` is wrong: 724,662,777 instead of 241,554,259 (measured).
- With duplicates, a lookup is slower: relays of one event p50 45.1 ms with 447 parts against 2.0 ms merged (measured).

**Exact reads never depend on compaction.** `FINAL`, `GROUP BY` the key and `uniqExact` are exact at any part count (measured, [#exact-counts](#exact-counts)). Compaction buys disk space and lookup time, never correctness. A few parts cost little: relays of one event, 300 random events of the whole test corpus, p50 14.6 to 17.5 ms on a 1-part partition and 15.6 to 23.4 ms on a 9-part partition (measured, engine checks, three runs each). Hundreds of parts cost: 45.1 ms at 447 parts. At full density the same read took 3.1, 3.9, 4.7 and 6.8 ms warm at 1, 10, 30 and 100 parts (measured, [#partitions](#partitions)).

**Rule: compact on harm, not on age.** Two mechanisms:

1. **The engine merges a quiet month by itself.** `events`, `sightings` and `transitions` set `min_age_to_force_merge_seconds = 2592000` (30 days, start value), `min_age_to_force_merge_on_partition_only = 1` and `enable_max_bytes_limit_for_min_age_to_force_merge = 1`: once every part of a partition is older than 30 days, the engine merges the partition, within its own merge size limit ([#partitions](#partitions)). A month above the limit never gets this merge (measured on the full-density month); the harm rule below covers it. No job and no schedule.
2. **`maintain` runs `OPTIMIZE TABLE ... PARTITION ... FINAL` only on harm.** Once a day, at the hour for heavy jobs, on each partition of `events`, `sightings` and `transitions` that meets one of these (start values):
   - more than 30 active parts (also a month above the merge limit: `OPTIMIZE ... FINAL` is not bound by it and makes one part; 1,985 s and 1.07 × the partition free for the full-density month, measured);
   - known repeated rows above 5% of the partition's rows: the writer adds, in the epoch transaction, the rows it knows to repeat a stored key (every row of an epoch replayed after a crash, a body of an id it found stored, a `req` page of a window already covered) to `repeats.rows` for that partition;
   - a prune action with lightweight deletes on the partition since its last compaction: `prune` sets `repeats.pruned_at` for each partition it touched ([#prune](#prune)). Deleted rows keep their space until the partition is rewritten, so without this rule `prune --kinds 4 --to lean` would free nothing until a partition passed 30 parts.

   The counters are reset when the partition is compacted: the reset takes off the `rows` and the `pruned_at` that maintain read before the `OPTIMIZE`, in one statement, and from v0.5 writes `compacted_at`, the end of the rewrite, also for a partition that had no counter (test `compact::lowered_leaves`). So the repeats that the writer adds and a prune mark written while the rewrite runs stay for the next round (their rows can be in parts that the rewrite did not take; test `compact::writes_during_rewrite_stay`).

Order: the partition with the most harm first (a pruned partition counts as harm above any repeat share; else the harm is the larger of active parts / 30 and the repeat share / 5%, an exact fraction); one partition at a time per table; only when free disk minus 1.4 × the size of the partition stays above the history guard (an `OPTIMIZE` took up to 1.34 × the size of the partition free on the full-density month: 1.07 × for `events`, 1.34 × for `sightings`, measured; so the check reserves 1.4 × the partition size); never under the history guard ([flow.md#disk](flow.md#disk)). The current month is left to background merges.

One run at a time holds the job lock `compact`; a second run changes nothing. A run rewrites one partition, and maintain starts the next run at its next tick, so each other job that is due goes between two partitions: a removal over the whole archive, whose rewrites take days, holds no statistics back (test `maintain::jobs_go_between_two_partitions`). The runs that try each partition once are a round, and one round begins each day. Each run reads the parts, the counters, the free space and the go-ahead of the governor (`bulk = may_start` in a row at most 30 s old) again: the free space then holds what the last rewrite took, and a pause stops the round, which goes on an hour later, or a minute later in a wait for live ([flow.md#jobs-wait](flow.md#jobs-wait)). <a id="replaced-parts"></a>After an `OPTIMIZE` that rewrote, no run starts another one until the parts that it replaced are gone: `system.parts` lists no inactive part of that table and partition whose `remove_time` (the time it became inactive) is at or before the end of that `OPTIMIZE`. The read names the column `_state`: without it `system.parts` leaves out the parts in the state `Deleting`, whose files the engine removes now and which are still on disk (measured on 26.8.59.11: a read without it gave 0 when it started 12 ms, for 32 small parts, to 9.6 s, for 1,000, before the last one was gone). Parts that a merge of the engine replaced later do not count: on a partition that gets rows they come all the time. A run that finds such a part ends at once, and maintain asks again a minute later, for at most 900 s after the end of the rewrite (start value): the wait holds no other job. Each rewrite writes the table, the partition and its end into the checkpoint of the job row `compact`, so a run after a kill waits for that partition the same way. Why: the engine keeps the replaced parts for its `old_parts_lifetime` (480 s) and then removes them; on the full-density month they went 651 s after the end of the rewrite (measured, #523), so a rewrite that starts at once finds the old parts and its own new part on disk together, up to about 2 × the partition (#950). With the wait, the peak of the compaction is that of one rewrite, at most 1.4 × the partition ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 7). Each `OPTIMIZE` has the `query_id` `compact_<database>_<table>`, and maintain cancels them by these ids, the three of its own database: a run on another database of the same server is never cancelled. The engine goes on with an `OPTIMIZE` whose client went (a killed maintain), and its disk does not show in the free space yet: so while one of the three ids of its database runs (`system.processes`), the run starts no `OPTIMIZE` and the round goes on an hour later, as after a pause. Each `OPTIMIZE` has `optimize_throw_if_noop = 1`: an `OPTIMIZE` that merges nothing (a merge or a mutation of the partition that runs past `lock_acquire_timeout_for_background_operations`, which is normal for a merge of minutes) then answers with the error 388 (measured on 26.8.59.11), never with an OK that resets the counters. On that answer the run leaves the parts and the counters of the partition, reports it as held, and goes on to the next partition; the next round tries the held one again. So one partition with a merge or a mutation that never ends costs each round one wait of that timeout, and stops no other rewrite and no snapshot. Any other error of an `OPTIMIZE` ends the run, with the counters of its partition unchanged, and the round goes on an hour later with the other partitions; the one that failed is tried again after them, also in the next rounds (test `compact::a_failed_partition_holds_back_no_other`). A round that ends or stops and leaves a partition (it waits, it is held, it has no room, or its `OPTIMIZE` failed) writes that time into the same checkpoint as `waits_since` (Unix ms), unless an earlier one is there, and a round that leaves none removes it: from it the metric `bb_jobs_lag_seconds{job="compact"}` counts ([flow.md#metrics](flow.md#metrics)). The run that ends or stops the round replaces the part snapshot ([#postgresql](#postgresql)), and so does a run whose `OPTIMIZE` failed when only partitions that failed are left, because such a round has no end. Tests: `compact::harm_rules`, `compact::order_and_room`, `compact::waits_for_bulk`, `compact::pause_after_a_rewrite`, `compact::plan_read_again`, `compact::exact_counts_unchanged`, `compact::snapshot_matches_parts`, `compact::second_run_is_busy`, `compact::killed_after_rewrite`, `compact::no_room_no_rewrite`, `compact::user_without_grant`, `compact::noop_is_no_rewrite`, `compact::waits_for_a_left_rewrite`, `compact::one_partition_a_run`, `compact::waits_for_replaced_parts`, `compact::replaced_wait_limit`.

A trickle of late rows into old months (audit `neg` sightings, late bodies) adds a few small parts and repeats nothing, so it triggers no rule. From v0.5 the audit writes into old months every week, so a month seldom stays quiet for 30 days and the forced merge seldom runs; the harm rules cover what it leaves, and a few parts cost little. Why not a daily rewrite of each partition that got rows: from v0.5 the audit writes into every old month every week, so that rule would rewrite the whole record each week (5.3 to 13.2 TB at 10 G events, 270 to 690 TB written a year, estimate) for no gain in correctness. ClickHouse documents `OPTIMIZE ... FINAL` as an administration tool, not a daily operation.

Measured cost (development disk): 79 partitions of bucket 00 sightings with 3 copies, 47.8 s in total (slowest 3.96 s for 22 M rows); 135 partitions of bucket 00 events with 2 copies, 68.8 s; the whole test corpus `events`, 333.8 s for 74.86 GB (224 MB/s); the whole test corpus address sightings, 81 s for 11.59 GB. `FINAL` on a fully merged partition costs nothing: `sum(relay)` 10 ms with and without `FINAL` on 22 M rows (measured). On the full-density month (measured, #523): `events`, 13 parts, 197.1 GB, 1,985 s (about 99 MB/s written) to 1 part; peak extra disk 211 GB (1.07 × the partition); the merged-away parts went 651 s after the end (the engine's lifetime of merged-away parts). `sightings`, 1 part already, 52.5 GB: 1,228 s, peak extra disk 1.34 ×: `OPTIMIZE FINAL` rewrites a one-part partition too, so a rule that fires on a one-part partition (repeats, a prune) costs a full rewrite.

Derived tables are compacted by the statistics job after a rebuild ([statistics.md#rebuild](statistics.md#rebuild)).

Release: v0.3

<a id="exact-counts"></a>
## Exact counts

Every count that is published is exact and goes through a `bb.*` view ([#views](#views)) or a statistics table ([statistics.md](statistics.md)). A number that only decides whether a read fits its budget is no such count: it is an estimate of cost. Nor is an upper bound that is named as one.

| Rule | Why |
|---|---|
| No published count uses a plain `count()`, `sum()` or `uniq()` on `events`, `sightings`, `transitions`, `sessions` or `retention`. A machine check in the gate rejects them in all code outside `bb.*`, the job SQL files and, for `count()` alone, the module of the estimates ([code.md#ci](code.md#ci)). | Unmerged rows are counted again: 3× after two replays (measured). |
| An estimate of cost counts rows, unmerged ones too, for a read takes them. All of them are in the module `crates/query/src/walk/estimate.rs`; no answer gives such a number as a number of events, and a refusal speaks of the rows to read. Two are published as what they are, upper bounds: `matching_at_most` of a search ([api.md#search](api.md#search)), and before the first closed day `count_at_most` of the sightings ([statistics.md#sighting-count](statistics.md#sighting-count)). The name and the text of each say "at most". | The text index gives the rows of a search with no row read (p50 17 ms at 120.4 M events, measured); an exact count reads the key of each. |
| Exact forms: `FINAL`, `GROUP BY` the full key, or `uniqExact` of the key. | All three gave 241,554,259 on 724,662,777 rows (measured). |
| An exact count over a whole record table runs per partition and sums the results, never as one query. The scan views set `do_not_merge_across_partitions_select_final = 1` inside their definition, so a `FINAL` through them merges inside each partition only. | One `uniqExact` over 241 M keys used 28.8 GB of memory (measured); `FINAL` over the whole table with every column 17.3 GB. Per month: 1.06 to 1.22 s for 20 M rows (measured, 3 copies). `SELECT kind, count() ... GROUP BY kind` over the whole test corpus with `FINAL`, under the 4 GB reader cap: `events` (177.9 M rows) 8.8 s and 514 MiB without the setting, 1.1 s and 621 MiB with it, and 1.1 s and 634 MiB through a view that sets it; `sightings` (1.72 G rows) 11.6 s and 680 MiB without, 9.7 s and 718 MiB with (measured, audit probe). |
| Statistics are exact as of an insert day: each value says `as_of = d`. Later insert days add to it; only another relay map ([statistics.md#moved](statistics.md#moved)) and a rebuild (richer rows, a request, `prune --import`) change it otherwise, and the `canon` or the `epoch` of the table says so. A removal of whole months (`prune --before`, `--provenance`, `keep`) never removes what the statistics counted; the partial forms of `prune` leave the counts at the next rebuild ([#prune](#prune)). | Late rows are normal (history sync); a month is never "closed". |
| A period with provenance `off`, a removed window and a kind at `skip` read as "not recorded" or `removed`, never as zero. | Unknown is not zero. |

Release: v0.1 (rules); v0.3 (the gate check)

<a id="views"></a>
## Public views: bb.*

The `bb` database is the public SQL contract: correct by default, exact, ids in hex. The raw tables stay readable for those who know the merge rules. The `reader` user has `SELECT` on both ([api.md#sql](api.md#sql)). Views of the scan type read everything they cover; views of the lookup type are parametric and hit a key. Every view and column has a `COMMENT`; `bigbrotr schema docs` renders them into the reference. No view needs a setting for its answer: the session of the anonymous reader (`readonly = 1`) ignores the `SETTINGS` of a view, so a joined column that can miss is Nullable by itself. ClickHouse learns the columns of a view with parameters by one more plan of its body, at each level of a view inside a view; a read of one event is mostly plan, so the core puts the body of such a view, as the schema file has it, into its statement (`migrations::view`). The same views exist in DuckDB form in each export (`views.sql`), but for those that a folder cannot give ("Not in a folder" below), and both forms are tested on the same rows ([code.md#tests](code.md#tests)).

| View | Type | Columns | Rules |
|---|---|---|---|
| `bb.event` | scan | `id, pubkey, kind, created_at, tags, content, sig, level, received_bytes, insert_day, deletion_requested, expired, vanish_requested` | one row per id (`FINAL`, per partition); `content` NULL unless `level = 'full'`; `sig` in lower-case hex, NULL at `meta`; `tags` holds at `meta` only the tags that the level keeps ([#levels](#levels)); the three marks from [#current-state](#current-state) (v0.4): `deletion_requested` and `vanish_requested` are NULL until the job of `deletion` has ended one day; a query that names no mark reads nothing for them (measured) |
| `bb.sighting` | scan | `id, created_at, kind, relay, method, access, import_id, first_seen, insert_day` | one row per (id, canonical relay, method, access, import run), `min(first_seen)` over the addresses mapped to the relay; `method` is the base method (`live`, `req`, `neg`, `import`) and `access` is `anon` or `auth` (from the `*_auth` values); `import_id` is NULL for a sighting of this installation, and the number of the import run for any other (`nullIf(src, 0)`) |
| `bb.relay` | scan | `relay_id, url, relay, network, state, state_reason, health, round_outcome, alias_of, discovered_at, discovered_source, software, version` | `relays` with the latest `relay_state_log` row per relay (`state` and `health` NULL when the URL has no log row, such as the placeholder relay of an import); `state_reason` is the reason of the latest row that changed the state (`down-7d` or `refused-30d` for a `dormant` relay); `relay` is the canonical relay of the URL, from the loaded relay map; `url` is the URL of the row; `software` and `version` are what the latest NIP-11 document of the URL states (`docs.facts` of the latest `nip11` row of `relay_latest`), NULL with no document (v0.5) |
| `bb.coverage(relay, method, access)` | lookup | `t_from, t_to, sessions, as_of` | union of the covering intervals of the closed sessions of every address of the canonical relay (statuses and rules of [#sessions](#sessions)), read from `coverage_span` ([statistics.md#coverage](statistics.md#coverage)), which holds the sessions of the insert days up to `as_of` ([#session-day](#session-day)); `sessions` counts those that cover a second of the window; a month that a `months`, `provenance` or `keep` row removed is left out of the intervals (`bb.presence` answers `unknown` with the reason `removed` there); the other forms remove some events of a window, and it stays covered |
| `bb.relay_check_latest` | scan | `relay, type, checked_at, status, reason, ms, health` | from `relay_latest`; host checks joined to each relay of the host, an `ssl` check to the `wss` relays of its port, and the one of port 0 to the relays with no public certificate; `reason` is NULL for a check that is `ok`, `health` NULL while the relay itself has no check |
| `bb.relay_health_day(relay)` | lookup | `relay, day, rounds, answered, limited, failed, refused, unknown, open_ok, read_ok, write_ok, open_p50_ms, read_p50_ms, state, health, doc, doc_norm` | one row per day of one relay, by the URL of any of its addresses, or of each canonical relay with `relay = ''`, from `relay_health_day` (v0.5): the row of the canonical address, and with none on that day the row of the alias with the most rounds (the lowest id of equal ones), because the medians and the rounds of two addresses do not add; `state` and `health` NULL when the relay had none; `doc` and `doc_norm` in lower-case hex, NULL with no document |
| `bb.event_by_id(id)` | lookup | as `bb.event` | through `id_index` (up to 8 rows of one 8-byte prefix), then the `events` key range of each row (kind, `pk4` as the pubkey prefix, `created_at`); the full id decides |
| `bb.sightings_of(id)` | lookup | `id, relay, method, access, import_id, first_seen, delay_ms` (`delay_ms` for a live sighting of this installation only, else NULL) | through `id_index`, then the `sightings` key; 0 rows when provenance was off: the caller tells "not recorded" from "no relay" with `config_log` |
| `bb.events_of(author, kinds)` | lookup | as `bb.event` | `events` key per kind; `kinds = []` goes through `by_author` |
| `bb.feed(kind)` | lookup | as `bb.event` | the newest 100 events of the kind, newest first: the newest 100 `by_time` rows, each counted once however many times unmerged parts hold it (the read goes in key order from the end of each part and stops at row 100, so it reads the copies of those rows and about 2 granules of each part: 8,192 rows on one part of 3 M rows, 446,084 on 302 parts with the newest rows 100 times, measured; test `views::feed_exact_at_any_copy_count`), each read on its own `events` key range (kind, `pk4` as the pubkey prefix, `created_at`), and the full row decides; the rows read do not grow with the kind (test `views::lookups_do_not_grow_with_the_kind`). Older events of a kind: `bb.event` with the kind and a `created_at` range |
| `bb.tagged(name, value)` | lookup | `id, kind, pubkey, created_at` | through `tags`, then the `events` key range of each author of the tag rows (kind, `pk4` as the pubkey prefix, `created_at`), for up to 100 authors: the rows read do not grow with the kind (test `views::tagged_reads_its_authors_only`). With more, `events` is read over the kinds and months of the tag rows: the key finds no range for a list of prefixes, only for one constant prefix per term |
| `bb.presence(relay, id, at)` | lookup | `id, relay, presence, reason, absent_as_of, cause, proof` | the presence rule ([#presence](#presence)); `presence` is `served`, `announced`, `absent` or `unknown` (the column is not named `state`: that word is the relay state); `reason` is one of the five reasons of `unknown`, else NULL; `absent_as_of` is for `absent` the start of the proving session, or of the audit session that found the removal, else NULL; `cause` is the removal cause of a removal in force (v0.5), computed at read time with the rule of [statistics.md#removal-causes](statistics.md#removal-causes), else NULL: `retention` when a horizon is in force, else the cause of the newest `gone` row; the `proof` of a removal is the `transition` or the `retention` row with `served_before`, the sighting before it |
| `bb.presence_of(id, at)` | lookup | `id, relay, presence, reason, absent_as_of, cause, proof` | the presence of one event on every canonical relay that collect read or that has a sighting of it, at once, one row per relay: the sightings through `id_index` and the `sightings` key, the sessions through their covered and asked windows, `t_from`, `t_to`, `asked_from` and `asked_to` of `sessions`, the relays through `collect_span` ([#collect-span](#collect-span)), so the rows that it reads do not grow with the checks; the documents of an event read the same rule, `event_presence` |
| `bb.transition` | scan | `id, created_at, relay, change, observed_at, ended, session` | one row per `transitions` key (`FINAL`), the relay as canonical URL (v0.5) |
| `bb.retention` | scan | `relay, access, observed_at, ended, session, t_from, t_min, gone_events, kind, kinds_skipped` | the `retention` rows, the relay as canonical URL; a horizon says nothing of the kinds in `kinds_skipped`, and `kind` is the one that it speaks of, NULL for a horizon of the whole relay (v0.5) |
| `bb.session` | scan | the columns of `sessions` but `ins` and those that are computed from another one (`filter` has the asked window), with `url` (the URL that was asked) and `relay_id` (its registry number, the column `relay` of the table) | one row per session (`FINAL`, per partition); `ended` is NULL while the session is open, and `remote_ids`, the size of the set of the relay, is NULL for a method other than `neg` (v0.3); `compared` (v0.5) is NULL for a session that compared no local set: every session but an audit |
| `bb.kind_list` | scan | `kind_list, kinds` | one row per list of kinds that a live subscription named (`FINAL`): `kind_list` is the name of the list, as the key `listed` of `bb.session.filter` gives it, `kinds` are in ascending order; a live session with a list says nothing of a kind outside it (v0.3) |
| `bb.spot_check` | scan | `id, created_at, kind, relay, session, claim, outcome, asked_at, insert_day` | one row per spot check: the key of the raw table (`FINAL`, per partition), the relay as canonical URL (v0.3) |
| `bb.kind_day` | scan | `day, kind, name, nip, family, events, received_bytes, as_of` | distinct events per day of `created_at` and kind ([statistics.md#kind-day](statistics.md#kind-day)), with the kind registry beside each kind ([#kind-registry](#kind-registry)): `name` is NULL for a kind that the registry does not name, `nip` for one that no NIP defines, and a kind with no row reads the family `other` |
| `bb.relay_day(relay)` | lookup | `relay, day, events, as_of` | distinct events seen per day on one relay, by its URL, or on each with `relay = ''` ([statistics.md#relay-day](statistics.md#relay-day)) |
| `bb.relay_kind_month(relay)` | lookup | `relay, month, kind, events, as_of` | the same per month and kind ([statistics.md#relay-kind-month](statistics.md#relay-kind-month)) |
| `bb.relay_span` | scan | `relay, first_created_at, last_created_at, first_seen, last_seen, as_of` | `first_seen` and `last_seen` are NULL when only imports brought the events of the relay ([statistics.md#relay-span](statistics.md#relay-span)) |
| `bb.replication` | scan | `month, kind, relays, events, relays_collected, relays_covered, weighted_share, low_coverage, as_of` | events per number of relays seen holding them, with the denominators of the month for the kind ([statistics.md#replication](statistics.md#replication), [statistics.md#coverage](statistics.md#coverage)); the four are NULL for a month that history does not ask for, and `weighted_share` also when no relay had an event in the 3 months before |
| `bb.replication_month` | scan | `month, kind, count_by, relays, events, relays_collected, relays_covered, weighted_share, low_coverage, as_of` | the same by another count of holders: `held_at_last_audit` or `content_groups` ([statistics.md#replication-month](statistics.md#replication-month)) |
| `bb.seen_on_no_other` | scan | `relay, month, declared, events, relays_collected, relays_covered, weighted_share, low_coverage, as_of` | the table `seen_only_here` ([statistics.md#seen-only-here](statistics.md#seen-only-here)); a covered relay is one that covered the month for every kind that history asks for |
| `bb.overlap` | scan | `month, relay_a, relay_b, shared, events_a, events_b, jaccard, a_in_b, b_in_a, covered_share_a, covered_share_b, as_of` | one row per pair in both orders; the events of a relay are its row with itself, of the same run ([statistics.md#overlap](statistics.md#overlap)); the covered share of a relay is the best `covered_s / window_s` of its rows of `coverage_month` for the month, NULL with none and for a month that history does not ask for |
| `bb.coverage_month` | scan | `relay, month, access, method, covered_s, window_s, kinds_skipped, statuses, as_of` | one row per month that a session asked ([statistics.md#coverage](statistics.md#coverage)); `window_s` and `as_of` are of the last insert day that changed the row, `window_s` is 0 for a month that history does not ask for |
| `bb.active_authors` | scan | `period, start, authors, as_of` | `period` is `day`, `week` or `month` ([statistics.md#author-day](statistics.md#author-day)) |
| `bb.author_day` | scan | `day, pubkey_prefix, as_of` | the first 8 bytes of each key active on the day, as 16 hex digits: a distinct count over any days ([statistics.md#author-day](statistics.md#author-day)) |
| `bb.author_kind` | scan | `pubkey, kind, events, first_created_at, last_created_at, first_insert_day, as_of` | one row per key and kind ([statistics.md#author-kind](statistics.md#author-kind)) |
| `bb.author_relay` | scan | `pubkey_prefix, relay, events, first_insert_day, as_of` | one row per author and relay ([statistics.md#author-relay](statistics.md#author-relay)); `first_insert_day` is the smallest insert day of the pair |
| `bb.relay_declared` | scan | `relay, events, declared_events, declared_share, authors, declared_authors, as_of` | what the authors seen on the relay declare ([statistics.md#relay-declared](statistics.md#relay-declared)); `declared_share` is NULL with no event |
| `bb.current` | scan | `kind, pubkey, d, created_at, id, versions, as_of` | the current version of each coordinate ([#current-state](#current-state)) |
| `bb.deletion` | scan | `asked, target, pubkey, scope, created_at, as_of` | one row per target and author of a request: `asked` is `event` (`target` is the id), `coordinate` (`kind:pubkey:d`) or `vanish` (`target` is the author); `scope` is NULL but for `vanish`: `ALL_RELAYS`, `none` for a request that names no relay, or the relays that it names, separated by a space |
| `bb.follows` | scan | `followed, follower, as_of` | the edges of the current kind 3 ([statistics.md#follows](statistics.md#follows)) |
| `bb.relay_list` | scan | `pubkey, url, relay, marker, as_of` | the relays of the current kind 10002 ([statistics.md#relay-list](statistics.md#relay-list)); `url` is the listed URL in the form of the URL rules, `relay` its canonical relay, the URL itself when the registry does not hold it; `marker` is NULL for a relay with no marker, which is for both |
| `bb.write_relay_span` | scan | `pubkey, url, relay, t_from, t_to, list_id, insert_day, tags_known, as_of` | which relays a list declared for writes, and from when to when ([statistics.md#write-relay-span](statistics.md#write-relay-span)); `url` and `relay` are NULL on the one row that stands for the list; `t_to` is NULL for the newest list |
| `bb.current_profile`, `bb.current_follows`, `bb.current_relay_list` | scan | `pubkey, created_at, id, deletion_requested, content, tags` | winner per author ([#current-state](#current-state)), from `current`: the whole kind is read, so one author is faster in `bb.events_of(author, kinds)` |
| `bb.<statistics table>` | scan | the columns of the item of the document that reads the table, by the rule "Names and types" below: a count under the name of what it counts (`events`, `relays`, `authors`), summed over the insert days; `month` and `day` as dates; a bucket as its two bounds; `as_of` (the cut, a `Date`); `relay` for a table with a relay column. These names hold for each statistics view, also one with no row here yet. Where a section of [statistics.md](statistics.md) lists the columns of such a view under the storage names of its table (`k`, `n`, `b`, `relay_url`, `r2_url`, `ins`, a month as `YYYYMM`), that list is an earlier one: [api.md#names](api.md#names) gives the names | one view per statistics table ([statistics.md#reads](statistics.md#reads)); `coverage_span` is read through `bb.coverage`; `relay_reach`, which has no `ins`, has the lookup view `bb.relay_reach(days)` ([statistics.md#relay-reach](statistics.md#relay-reach)); the working tables, `absence_pairs` among them, and `zap_invoice`, the repeat check of the zap job, have none |
| `bb.seen_day` | scan | `insert_day, month, events, received_bytes, events_on_relays, as_of` | what each insert day brought ([statistics.md#seen-day](statistics.md#seen-day)) (v0.4) |
| `bb.facet_month` | scan | `facet, month, kind, value, received_bytes_min, received_bytes_max, events, uses, as_of` | the events by a property of the event ([statistics.md#facet-month](statistics.md#facet-month)); the two bounds are those of the bucket of `size`, NULL for any other facet; in the row of the values that the bound left out, `value` and `events` are NULL and `uses` holds the number (v0.4) |
| `bb.facet_day` | scan | `facet, day, value, events, uses, keys_min, keys_max, insert_days, as_of` | the same per day, with two bounds of the keys: the most keys of one insert day, and their sum over the insert days, both NULL in the row of the values left out ([statistics.md#facet-day](statistics.md#facet-day)) (v0.8) |
| `bb.cited_day` | scan | `insert_day, reference, id, authors, ranked, replies, quotes, reactions, reposts, zaps, rank_run, as_of` | the 1,000 events that the most different authors referred to on an insert day, per kind of reference and for `any` ([statistics.md#cited-day](statistics.md#cited-day)); read one `reference` at a time (v0.8) |
| `bb.author_volume_month` | scan | `month, scope, kind, nip, family, events_min, events_max, authors, events, in_no_other, top10, top100, top1000, as_of` | one row per month, group and bucket, and one with both bounds NULL for every author of the group, which alone has the three sums ([statistics.md#author-volume-month](statistics.md#author-volume-month)); `kind`, `nip` and `family` are NULL but in their scope, and `nip` also for the kinds that no NIP defines (v0.4) |
| `bb.author_cohort` | scan | `class, month, key, authors, as_of` | [statistics.md#author-cohort](statistics.md#author-cohort) (v0.4) |
| `bb.author_dist` | scan | `metric, value_min, value_max, insert_month, authors, as_of` | the authors whose metric is from `value_min` to `value_max`, both included; `value_max` is NULL for the last row of a metric that ends with "or more" ([statistics.md#author-dist](statistics.md#author-dist)); the metric `first_ins` is a month, in `insert_month` (v0.4); `followers`, `follows`, `list_age`, `mutual`, `muted_by` and `reports_recd` (v0.10) |
| `bb.holder_month` | scan | `month, dim, key, position, events, notes, on_one_relay, relays_collected, relays_covered, weighted_share, low_coverage, as_of` | `key` is the relay as canonical URL, or the name of the host, the network or the census group, where a relay with no value of the dim is its own group, named by its URL; `position` is NULL but for `rank` and `cover`, `notes` and `on_one_relay` for `rank`; the denominators are those of `bb.seen_on_no_other` ([statistics.md#holder-month](statistics.md#holder-month)) (v0.4) |
| `bb.relay_list_stats` | scan | `class, key, authors, declarations, write_authors, read_authors, as_of` | `key` is the relay as canonical URL in the class `relay`; a count that the class does not have is NULL ([statistics.md#relay-list-stats](statistics.md#relay-list-stats)) (v0.4) |
| `bb.replication_summary` | scan | `month, kind, events, relays_mean, relays_p50, relays_p90, one_relay, one_relay_share, relays_collected, relays_covered, weighted_share, low_coverage, as_of` | a read of `bb.replication`, nothing stored ([statistics.md#summary-views](statistics.md#summary-views)) (v0.4) |
| `bb.relay_cover` | scan | `month, position, relay, relay_events, events, notes, events_cum, share_cum, as_of` | a read of `holder_month`, nothing stored ([statistics.md#summary-views](statistics.md#summary-views)) (v0.4) |
| `bb.headline_log` | scan | `insert_day, name, start, value, relays_covered, relays_collected, low_coverage, written_at` | one row per (`name`, `start`, `insert_day`) (`FINAL`); `start` is NULL for a value of all time (the marker 1970-01-01 of the table), and the three of the coverage are NULL for a value that has none; `written_at` is the column `at` of the table (v0.4) |
| `bb.deletion_log` | scan | `insert_day, ids_stored, ids_not_stored, coordinates, vanish_requests, marked_by_id, marked_by_coordinate, marked_by_vanish, written_at` | one row per insert day (`FINAL`); `written_at` is the column `at` of the table (v0.4) |
| `bb.delay_summary` | scan | `month, kind, events, events_live, p50_from_s, p50_to_s, p95_from_s, p95_to_s, as_of` | a summary too: both counts are taken at one cut, the last insert day that `kind_day` and `delay_first` both hold; with no live arrival the bounds are NULL; kind 1059 has no row (v0.5, [statistics.md#summary-views](statistics.md#summary-views)) |
| `bb.relay_lag_summary` | scan | `relay, month, events, p50_from_ms, p50_to_ms, p95_from_ms, p95_to_ms, as_of` | a summary too: `events` is the denominator of the two buckets (v0.5, [statistics.md#summary-views](statistics.md#summary-views)) |
| `bb.retention_horizon` | scan | `relay, access, kind, observed_at, session, t_from, t_min, horizon_s, kinds_skipped, declared` | a summary too: one row per canonical relay and access with a horizon, and one per kind that has its own (`kind`, NULL for the rest); `declared` is JSON text, NULL when the relay states no retention (v0.5, [statistics.md#summary-views](statistics.md#summary-views)) |
| `bb.relay_first` | scan | `relay, month, declared, arrived_first, arrived_live, as_of` | `arrived_live` is the denominator (v0.5, [statistics.md#relay-first](statistics.md#relay-first)) |
| `bb.restricted_served` | scan | `relay, month, kind, events, as_of` | (v0.5, [statistics.md#restricted-served](statistics.md#restricted-served)) |
| `bb.relay_removal_month` | scan | `relay, month, retention, superseded, deleted, expired, unexplained, back, audited, unexplained_share, as_of` | copies gone per relay and month of the audits, by cause; `audited` is per month of `created_at` the largest day of the month (one pass), summed; `unexplained_share` is NULL with `audited` 0 (v0.5, [statistics.md#relay-removal-month](statistics.md#relay-removal-month)) |
| `bb.delay_first` | scan | `month, kind, from_s, to_s, late, events, as_of` | the log2 bucket as `from_s` ≤ delay < `to_s`; an arrival before `created_at` has `from_s` NULL and `to_s` 0; no kind 1059 (v0.5, [statistics.md#delay-first](statistics.md#delay-first)) |
| `bb.relay_lag` | scan | `relay, month, from_ms, to_ms, events, as_of` | the same buckets in milliseconds per relay, the first one 0 to 1 (v0.5, [statistics.md#relay-lag](statistics.md#relay-lag)) |
| `bb.gone_month` | scan | `month, window_month, retention, superseded, deleted, expired, unexplained, back, audited, unexplained_audited, unexplained_share, relays, as_of` | `month` is the month of the audit, `window_month` (`w_month`) that of the event; `unexplained_share` is `unexplained_audited / audited`, NULL with `audited` 0; `as_of` is the last audit day in the counts (v0.5, [statistics.md#gone-month](statistics.md#gone-month)) |
| `bb.relay_reach(days)` | lookup | `relay, network, reachable_s, unreachable_s, unknown_s, refused_s, reachable_share, checks, open_p50_ms, open_values, read_p50_ms, read_values, as_of` | the last `days` days up to `as_of`, the last day of `relay_reach`: per canonical relay and day the row of the canonical address, and with none the row of the alias with the most checks, as in `bb.relay_health_day`, so each second counts once; `reachable_share` is NULL under 5 checks or with no judged second; `open_values` and `read_values` count the times of each median (v0.5, [statistics.md#relay-reach](statistics.md#relay-reach)) |
| `bb.relay_census_day` | scan | `day, scope, dim, value, relays, counted, addresses, addresses_cdn, as_of` | `value` is NULL where the table has an empty one (v0.5, [statistics.md#relay-census-day](statistics.md#relay-census-day)) |
| `bb.arrival_spread` | scan | `month, kind, k_band, from_ms, to_ms, events, as_of` | the histogram of the spread per band of k, from which the read takes the median, the 95th percentile and the largest bucket (v0.8, [statistics.md#arrival-spread](statistics.md#arrival-spread)) |
| `bb.id_checks` | scan | `relay, month, announced_served, announced_not_served, announced_not_checkable, announced_not_served_share, claimed_absent_served, claimed_absent_not_served, claimed_absent_not_checkable, claimed_absent_served_share, as_of` | one row per relay and month; a share is NULL with no classified answer, and the read decides how many a share needs; the claim `deleted_target` is in neither (v0.8, [statistics.md#id-checks](statistics.md#id-checks)) |
| `bb.deletion_compliance` | scan | `month, relay, kind, told, still_served, still_announced, removed, unknown, as_of` | `unknown` is `told` less the other three (v0.8, [statistics.md#deletion-compliance](statistics.md#deletion-compliance)) |
| `bb.no_holder_left` | scan | `month, kind, events, none_left, caused, not_audited, as_of` | `events` is the denominator (v0.8, [statistics.md#no-holder-left](statistics.md#no-holder-left)) |
| `bb.selective_absence` | scan | `month, relay, kind, expected, refused_or_never, removed, audited, missing_share, as_of` | `removed` is NULL when none of the expected events was audited; `missing_share` is NULL when `expected` is 0, and when `removed` is NULL and none was refused (v0.8, [statistics.md#selective-absence](statistics.md#selective-absence)) |
| `bb.selective_absence_author` | scan | `month, relay, author, kind, expected, days, refused_or_never, removed, audited, missing_share, as_of` | the row of each stored cell, never a sum: the days of two slices do not add (v0.8, [statistics.md#selective-absence](statistics.md#selective-absence)) |
| `bb.rank_runs` | scan | `run, as_of, started, ended, seeds, seeds_hash, algorithm, nodes, listed, dangling, edges, aged_lists, passes, l1, converged, floor, max_score, service_key` | every run, also one that did not converge; `service_key` is NULL when publication was off (v0.10, [statistics.md#rank](statistics.md#rank)) |
| `bb.rank` | scan | `pubkey, position, rank, score, followers, notes, replies, reactions_recd, reports_recd, reports_sent, first_created_at, run, as_of, started, ended, seeds, seeds_hash, algorithm, nodes, listed, dangling, edges, aged_lists, passes, l1, converged, floor, max_score, service_key` | the keys of the newest converged run only, with the counts at the cut and the columns of `bb.rank_runs` (v0.10, [statistics.md#rank](statistics.md#rank)) |
| `bb.follow_span` | scan | `followed, follower, t_from, t_to, list_id, insert_day, tags_known, as_of` | one row per edge and unbroken span of lists that name it, `list_id` the first of them, and one row per list with `followed` NULL; `t_to` is NULL while the newest list of the author names the key (v0.4, [statistics.md#follow-span](statistics.md#follow-span)) |
| `bb.mutes` | scan | `muted, muter, as_of` | the mute edges (v0.4, [statistics.md#mutes](statistics.md#mutes)) |
| `bb.author_counts` | scan | `pubkey, notes, replies, reactions_recd, reports_recd, reports_sent, first_created_at, as_of` | the counts summed and `first_created_at` the minimum over the insert days up to `as_of`, NULL when no event of the key is stored; `notes` is every kind 1 event (the columns `posts` and `replies` of the table together) (v0.10, [statistics.md#author-counts](statistics.md#author-counts)) |
| `bb.zap_month` | scan | `month, target_type, target, receipts, msat, p50_msat, invalid, repeated, implausible, self_count, self_msat, receiver_signed_count, receiver_signed_msat, as_of` | `p50_msat` is the nearest-rank median of the amounts of every insert day together, NULL when no receipt counts (v0.10, [statistics.md#zap-month](statistics.md#zap-month)) |
| `bb.zap_signer_month` | scan | `month, signer, receipts, invalid, repeated, implausible, self_count, receiver_signed_count, unknown, as_of` | the receipts by the key that signed them, each one in one row and in one count; `unknown` are those stored at `meta` (v0.10, [statistics.md#zap-month](statistics.md#zap-month)) |
| `bb.help` | scan | `view, family, parameters, answers, cost, example` | one row per view of `bb`: its family (`lookup`, `statistics`, `scan`), its parameters, the question that it answers, what a read costs, and one query that runs; generated from the list that `bigbrotr schema docs` renders ([api.md#sql-views](api.md#sql-views)) (v0.3) |
| `bb.derived_state` | scan | `table_name, as_of, epoch, canon, canon_removed, kept_months, moved_months, state, updated` | freshness of each derived table, the relay map version it was built with, and the oldest map version of the rows that a rebuild kept for removed months (NULL: it kept none; 0 is a version, the map before the first alias decision, [#canonical](#canonical)); `as_of` is the last insert day the table holds, NULL before the first; `kept_months` are dates, the first day of each month, with 1970-01-01 for every month before 2020 and 2040-01-01 for every month from 2040 (`mon` 0 and 1, [#conventions](#conventions)); `moved_months` has the same form: the months of a monthly table that still count by an older map than `canon` ([statistics.md#moved](statistics.md#moved)) |

Rules:

- **Names and types.** A column has the name of the field that holds the same value in a document ([README.md#vocabulary](README.md#vocabulary), [api.md#sql-views](api.md#sql-views)): `relay` is the canonical URL of a relay and `relay_id` its registry number; `insert_day` is the day a row entered, a `Date` (the raw tables keep the storage key `ins`, a day number, and `src` for `import_id`); a count has the name of what it counts (`gone_events`, `received_bytes`, never `n`); a bucket is its two bounds, `*_min` and `*_max` for a closed range of a count and `from_*` and `to_*` for a range of a measure; a month is the `Date` of its first day; a time of this installation is a `DateTime64(3)` with no suffix (`first_seen`); a field inside an object of the document has the name of the object before its own (`self.count` is `self_count`). A column is never named by a word that an engine of the views refuses with no quotes: `table_name`, not `table`; `checked_at` and `observed_at`, not `at`, which DuckDB 2.0.1 refuses in `SELECT at FROM ...` (measured).
- **No sentinel.** Where a document has `null`, a view has NULL: `import_id` of a sighting of this installation, `ended` of an open session, `state` and `health` of a URL with no log row, `reason`, `state_reason` and `cause` when there is none, `canon_removed` when a rebuild kept no removed month. A view never gives an empty string, a zero or the year 1970 for "no value". One exception: `tags` is never NULL, because the engine has no nullable array; at `meta` it holds only the tags that the level keeps ([#levels](#levels)), and `level` says that they are not the whole list.
- **Canonical relays.** Every view that names a relay applies the loaded relay map ([#canonical](#canonical)), except `bb.session.url` and `bb.relay.url`, which name the URL that was asked or registered, and the views of a table that counts distinct events, authors or seconds per relay: `bb.relay_day`, `bb.relay_kind_month`, `bb.relay_span`, `bb.author_relay`, `bb.relay_declared`, `bb.relay_list_stats`, `bb.coverage_month`, `bb.overlap`, `bb.seen_on_no_other`, `bb.holder_month`, `bb.relay_cover`, `bb.deletion_compliance`, `bb.selective_absence` and `bb.selective_absence_author`. One event can be on two addresses, so their counts do not add when a later map makes the two one relay. Those views name the relay of the map that the table was built with (`canon` in `bb.derived_state`), until the table counts by the loaded one ([statistics.md#moved](statistics.md#moved)).
- **Not in a view.** The rows of `checks` have no view: the latest result per check is `bb.relay_check_latest`, and the reader reads `bigbrotr.checks` itself for the rows of one relay and day. Whether collect reads a relay now is a fact of the running role, not of the record, so `bb.relay` has no column for it: with `[collect] relays = "discovered"` and collect running, the collected relays are the rows with `state = 'active'`. The country of an address (the `geo` check, `ip_info`) has no view either; its counts are `/v1/relays/count?by=country`.
- **Not in a folder.** `views.sql` of a Parquet export gives each view from the files of the folder up to its cut, with the names and the types of this table, a lookup view as a macro (`FROM bb.event_by_id(id := '…')`). The views of the per-period tables read the files of `stats/`, the counts of the whole installation ([#export](#export)). The others are computed from the events and the sightings: their counts are those of the folder, with a filter of the filter, and with no removed month. It has no view that needs what a folder does not hold, never one with a guess: the state of the instance (`bb.help`, `bb.derived_state`, `bb.relay_health_day`); the removals and the oldest `created_at` that the configuration asks for (`bb.presence`, `bb.presence_of`, `bb.coverage`, `bb.coverage_month`, and the counts whose denominators need them: `bb.replication_month`, `bb.seen_on_no_other`, `bb.holder_month`, `bb.relay_cover`); the URL rules, which are code (`bb.relay_list`, `bb.write_relay_span`, `bb.relay_declared`, `bb.relay_list_stats`, `bb.deletion`); the counts of the instance by its own insert days and months (`bb.seen_day`, `bb.facet_month`, `bb.facet_day`, `bb.cited_day`, `bb.author_volume_month`, `bb.author_cohort`, `bb.author_dist`, `bb.headline_log`, `bb.deletion_log`); the tables that keep only their last state (`bb.relay_census_day`, `bb.relay_reach`); the removals by the month of the event, which the file of the removals per relay does not have (`bb.gone_month`); the NIP-11 documents, of which it has the software and the version alone (`bb.retention_horizon`); the lists of kinds that live sessions name (`bb.kind_list`); the summaries of a histogram that it has whole (`bb.replication_summary`, `bb.delay_summary`, `bb.relay_lag_summary`); and the tables of v0.8 and v0.10 of which it has no file yet (`bb.arrival_spread`, `bb.id_checks`, `bb.deletion_compliance`, `bb.no_holder_left`, `bb.selective_absence`, `bb.selective_absence_author`, `bb.mutes`, `bb.author_counts`, `bb.zap_month`, `bb.zap_signer_month`); `bb.follow_span`, `bb.rank` and `bb.rank_runs`, whose files are read by themselves ([graph tables](#graph-files)). The two covered shares of the pairs of relays are NULL there, because the coverage is not. A JSONL folder has the views of its files, those of `stats/` among them, and the lookup views only: its lines hold no insert day, and only events at `full`. Tests `io::format::folder_has_the_views_of_the_schema` (the two lists) and `io::views::views_on_duckdb` (the rows).
- **Helper views.** Seventeen views of the database `bigbrotr` are no part of the contract: `one_time_kinds`, the kinds that one-time keys sign ([#kind-registry](#kind-registry)); `lists_at` and `named_at`, the list of a kind of each author at a cut and the keys that these lists name: the follows and the public mutes ([statistics.md#rank](statistics.md#rank)); `nip11_facts`, the facts of the latest NIP-11 document of each address; `address_place`, the AS and the country of each address by its last look-ups up to a time ([statistics.md#relay-census-day](statistics.md#relay-census-day), [statistics.md#holder-groups](statistics.md#holder-groups)); `event_causes`, for each event of a range, what lets a relay drop it, and `gone_causes`, the `gone` rows of a range with their removal causes ([statistics.md#removal-causes](statistics.md#removal-causes)); `event_found`, the row of one event by its id, for `bb.event_by_id` and for the core, which reads the marks by itself; `event_presence`, the presence rule for the facts of one event, with what each audit found gone there and back (`moves`); `stored_facts`, these facts of each stored event, and `event_facts`, those of one id, also when its body was removed; `ok_windows`, the `ok` history sessions that meet a range of `created_at`, up to the end of an insert day, with the kinds that each did not ask and whether it was authenticated; `horizon_ranges`, the horizons that meet such a range, one row for each range of kinds that a horizon speaks of, and from it `horizon_kinds` and `horizon_steps`, with which a pair of an event and a relay joins the newest horizon above it as one row, however many kinds the relay drops ([statistics.md#month-events](statistics.md#month-events)); `relay_list`, the relays of the current list of each author ([statistics.md#write-relay-span](statistics.md#write-relay-span)); and `expected_pairs`, the events that a relay was expected to hold ([statistics.md#selective-absence](statistics.md#selective-absence)). Each holds one rule that a view of `bb`, a job or the core shares with another. The engine reads a scalar query again wherever a view names it, so the facts of an event go into `event_presence` as one value.
- **Scan views merge per partition.** A scan view with `FINAL` sets `do_not_merge_across_partitions_select_final = 1` in its own query, so `SELECT kind, count() FROM bb.event GROUP BY kind` runs per month under the memory limit of the reader ([#exact-counts](#exact-counts)). Still, a scan view reads everything it covers: the SQL reference starts with one page "question → view" that lists the statistics views first and marks each slow scan view with what to filter by ([api.md#sql-questions](api.md#sql-questions)). A slow scan view says the same in its comment (`Slow: give ...`), which `SCHEMA.md` shows: `bb.event` and `bb.sighting` need a kind and a `created_at` range, `bb.session` a relay (`sessions` is sorted by relay). The others read a small table or one row per relay and are not slow. `bb.follow_span` and `bb.author_counts` hold a row per key and list or day: a filter on a hex column reads every row (5 M rows of `follow_span` in 0.10 s with 2 threads, measured on ClickHouse 26.8.73.10; about 124 M rows are seconds, estimate), and the same filter on the raw table, `WHERE target = unhex('…')`, reads the key (0.01 s). Their `cost` in `bb.help` says so.

Four of the definitions:

```sql
CREATE VIEW bb.event AS
SELECT lower(hex(id)) AS id, lower(hex(pubkey)) AS pubkey, kind, created_at, tags,
       if(level = 'full', content, NULL) AS content, if(level = 'meta', NULL, lower(hex(sig))) AS sig, level,
       content_len AS received_bytes, toDate(ins) AS insert_day
FROM bigbrotr.events FINAL
SETTINGS do_not_merge_across_partitions_select_final = 1
COMMENT 'One row per event id. content is NULL unless level = full. Exact: rows merged with FINAL, per month.';
-- the schema file adds the marks deletion_requested, expired and vanish_requested (data.md#current-state)

CREATE VIEW bb.sightings_of AS
WITH loc AS (SELECT created_at FROM bigbrotr.id_index
             WHERE id8 = substring(unhex({id:String}), 1, 8))   -- every id8 match: prefixes collide
SELECT {id:String} AS id, r.url AS relay,
       replaceOne(toString(s.method), '_auth', '') AS method,
       if(endsWith(toString(s.method), '_auth'), 'auth', 'anon') AS access,
       nullIf(s.src, 0) AS import_id, min(s.first_seen) AS first_seen,
       if(method = 'live' AND s.src = 0,
          toUnixTimestamp64Milli(min(s.first_seen)) - any(s.created_at) * 1000, NULL) AS delay_ms
FROM bigbrotr.sightings AS s
INNER JOIN bigbrotr.relays AS r
        ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(s.relay), s.relay)
WHERE s.created_at IN (SELECT created_at FROM loc) AND s.id = unhex({id:String})
GROUP BY r.url, method, access, s.src
COMMENT 'Which relays had event {id}, by method, access and import run, first seen when. Reads about ten rows.';

CREATE VIEW bb.sighting AS
SELECT lower(hex(g.id)) AS id, g.created_at AS created_at, g.kind AS kind, r.url AS relay,
       replaceOne(toString(g.method), '_auth', '') AS method,
       if(endsWith(toString(g.method), '_auth'), 'auth', 'anon') AS access,
       nullIf(g.src, 0) AS import_id, g.first_seen AS first_seen, toDate(g.ins) AS insert_day
FROM (SELECT s.created_at AS created_at, s.id AS id,
             dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(s.relay), s.relay) AS canonical,
             s.method AS method, s.src AS src, any(s.kind) AS kind, min(s.first_seen) AS first_seen, min(s.ins) AS ins
      FROM bigbrotr.sightings AS s
      GROUP BY s.created_at, s.id, canonical, s.method, s.src) AS g
INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r ON r.id = g.canonical
COMMENT 'One row per event, canonical relay, method, access and import run; first_seen is the first over the addresses of the relay.';

-- one view with the parameter kind behind the three bb.current_* views; it is not in bb
CREATE VIEW current_rows AS
WITH (SELECT max(done_ins) > 0 FROM bigbrotr.derived_state FINAL WHERE tbl = 'deletion') AS asked
SELECT lower(hex(e.pubkey)) AS pubkey, e.created_at AS created_at, lower(hex(e.id)) AS id,
       toBool(if(asked, (substring(e.id, 1, 32), e.pubkey) IN (SELECT target, author FROM bigbrotr.deletion WHERE tk = 'e')   -- toString drops trailing zero bytes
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

CREATE VIEW bb.current_profile AS SELECT * FROM bigbrotr.current_rows(kind = 0)   -- kinds 3 and 10002: the other two
COMMENT 'The current kind 0 of each author. ...';
```

`bb.sighting` groups the rows of `sightings` by numbers, the canonical relay among them, and takes the address of the relay after that. ClickHouse holds the groups of the range that is asked in memory, and at half of the reader's cap it writes them to the disk: a longer range takes more time, never more memory. (`optimize_aggregation_in_order` inside a view does nothing: the engine takes it from the question alone, [api.md#sql-streams](api.md#sql-streams).) The `bb.current_*` views take the winner of each coordinate from `current` and its row from `events`; `deletion_requested` is the mark of [#current-state](#current-state) from `deletion` (an `e` row of the same author, or an `a` row of the coordinate at or after the version), NULL until the job of `deletion` has ended one day.

Release: v0.3 (the base views, `bb.presence_of`, `bb.spot_check`, `bb.help`, the relay map in every view); v0.4 (`bb.current_*`, the statistics views, the marks of `bb.event`, `bb.coverage` from `coverage_span`); v0.5 (`bb.transition`, `bb.retention`, `bb.relay_health_day`, `bb.presence` with losses); v0.8 and v0.10 (the views of their statistics tables, `bb.follow_span`, `bb.mutes`, `bb.author_counts`, `bb.rank`, `bb.rank_runs`). The views are settled at the tag `0.1.0`: from then a change keeps every existing column; frozen at v1.0.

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
| Vanish (kind 62) | NIP-62: the request names the relays it is for in `relay` tags, or `ALL_RELAYS`. With `ALL_RELAYS` it marks every event of that author with `created_at` at or before the request (`vanish_requested`). With a list of relays it marks those events only in the reads about those relays (presence, the outbox check and deletion compliance), never for the whole archive. A request with no `relay` tag is invalid (NIP-62: it "MUST include at least one `relay` value") and marks nothing. `deletion` keeps the scope of each request ([statistics.md#deletion](statistics.md#deletion)). |
| Expiration (NIP-40) | Marks the event when its `expiration` tag is in the past at read time. A huge value never wraps: it is read as `UInt64`, saturated. The value `0`, one with a minus sign and a text that is no number are no expiration. |
| Order | Winner first, then deletion and expiration marks. Marks are computed at read time; nothing is deleted. |
| Levels | Coordinates and the mark `expired` work at every level: `meta` keeps the tags `d` and `expiration` ([#levels](#levels)). Deletion marks need kind 5 (and vanish marks kind 62) at `lean` or `full`; `init` stores both at `full`, and `config check` warns when either is below it ([config.md#requests-whole](config.md#requests-whole)). |
| Where marks show | `bb.event`, `bb.event_by_id`, `bb.events_of`, `bb.feed` and every export carry `deletion_requested`, `expired` and `vanish_requested` (v0.4). `bb.event_by_id` finds the requests in the record as it is now, as the event document does ([api.md#res-event](api.md#res-event)); the others know those of the insert days that `deletion` has. |

Two paths:

- **Direct**, from v0.1: one coordinate reads its versions from the `events` key (kind, pubkey), newest first, and applies the future rule with one `sightings` key read per version. Latest kind 0 of one pubkey: 1–4 ms warm, 36 ms cold (measured, test corpus). For an addressable kind the `d` rows of `tags` give the times of the versions, so the other addresses of the author cost nothing: 9,216 rows and 15 ms of CPU for one of the 3,000,000 of a key that signs an assertion for each user (synthetic, measured). While `tags` is not whole ([#locators](#locators)), and for the empty `d`, which an event with no `d` tag has too, ClickHouse reads all of them (820 ms of CPU). Test: `versions::other_addresses_cost_nothing`. An `e` or `a` deletion is found through `tags` (`#e` or `#a` with kind 5).
- **The `current` table**, from v0.4: all winners at once, with the deletion marks ([statistics.md#current](statistics.md#current)). 20,993,745 winners on the test corpus; marks on all winners in 8.5 s (measured).

The test corpus has no future-dated event, so the future rule was not exercised on real data (0 versions skipped). A test vector covers it ([code.md#tests](code.md#tests)).

Release: v0.1 direct; v0.4 `current`

<a id="prune"></a>
## Freeing space: prune and keep

The configuration file never deletes. `bigbrotr prune` deletes; its grammar is in [cli.md#prune](cli.md#prune), its forms and protections in [config.md#prune](config.md#prune), and `keep` in [config.md#keep](config.md#keep). What each form does to the tables:

| Form | Mechanism | Space returns | From |
|---|---|---|---|
| By date (whole months), and `keep` | the keys of the rows that stay ([#present-state](#present-state)) into `prune_keys`; `ALTER TABLE ... DROP PARTITION`, or `REPLACE PARTITION` by the rows that stay, on `sightings` and `transitions`, and `DROP PARTITION` on `samples` for the `asked_at` months before the first kept `created_at` month; then the same on `events` | at once | v0.3 (`--before`), v0.4 (`keep` by a duration or a size) |
| Provenance of a period (whole months) | `DROP PARTITION` on `sightings` and `transitions` only | at once | v0.5 |
| By kind, by author, by id | the keys into `prune_keys`; lightweight `DELETE FROM ... WHERE (created_at, id) IN` the keys on `sightings` and `transitions`, then on `events` | rows are hidden at once; space returns when maintain compacts the partition ([#compaction](#compaction)) | v0.5 |
| A kind to a poorer level (`--kinds <list> --to lean\|meta`) | per partition: `INSERT ... SELECT` of the poorer copy of each row of kind K (same `ins` and `lowered`; [code.md#level-copy](code.md#level-copy)), then lightweight `DELETE` of the rows of kind K above the target whose copy is there ([#marked-level](#marked-level)) | when maintain compacts the partition | v0.5 |
| The marked events to a poorer level (`--marked --to lean\|meta`) | the keys into `prune_keys`; per partition the lowered row of each ([#marked-level](#marked-level)); no delete, because a lowered row wins | when maintain compacts the partition | v0.5 |
| One import run (`prune --import <N>`, [cli.md#prune](cli.md#prune)) | the keys of the events that only the run brought ([#prune-import](#prune-import)) into `prune_keys`, and of those that stay with no sighting into `prune_kept`, per partition; `DELETE FROM sightings WHERE src = N`, with the transitions of the keys that no sighting names now; then the events of these keys; then a rebuild of every statistics table | when maintain compacts the partition | v0.4 |

Every form with a lightweight delete, and `--marked`, sets `repeats.pruned_at` for each partition it touched, so the next daily compaction rewrites them ([#compaction](#compaction)).

<a id="present-state"></a>**What a removal of whole months leaves.** `prune --before` and `keep` leave of each author the newest profile, contact list and relay list (kinds 0, 3 and 10002), as `since` does not limit them either ([collect.md#present-state](collect.md#present-state)), the requests that name one of them, and the sightings and transitions of both. So "who is this author" keeps its answer when the months of its last profile go.

- *Which version.* The newest one of the whole record by the rules of [#current-state](#current-state): the highest `created_at`, then the lowest id, not dated more than a day after its arrival. Step 1 knows the arrival by the insert day alone, so a version dated up to two days after the start of that day stays beside the newest one that competes for certain.
- *Which requests.* Those of kind 5 and 62 that mark such a version, by the rules of [#current-state](#current-state): by its id, by its address, or as all events of the author up to a time, also when the version is in another month. Without them a profile that its author asked to delete would show as live after the next rebuild of `deletion`, as in an export without its requests ([#export-requests](#export-requests)). A request to vanish from some relays stays too.
- *How.* Step 1 writes the keys of these versions and requests into `prune_keys`. Steps 2 and 3 take one partition after the other. One with no such key is dropped. For any other one, its rows of the keys go into a new table `<table>_next`, and one `REPLACE PARTITION` puts them in the place of all its rows: a reader finds them at each moment, and the space returns at once. A partition in which every row stays is left as it is. `repeats.compacted_at` takes the time, so the next backup copies the partition whole ([deploy.md#backup](deploy.md#backup)). The few rows that are written first pass under every disk guard.
- *A month that a removal took* counts as removed for every question ([#presence](#presence)): a sighting that stayed is a sighting, and everything else of the month is `unknown`. What stays makes no month due again, removed before or not: a plan counts only the events that go, and is empty when none does. The sightings and the transitions, and the bytes, it takes in the proportion of the events, an estimate: a count would read the ids of every sighting. A version that a newer one replaced since goes with the next removal, and its requests with it.
- *The statistics* keep the month from its copy ([#prune-stats](#prune-stats)). A rebuild of `current` finds the newest versions in the record. With `--drop-removed` the rows that stayed count in `readded`, as those that came again.
- *To take them out too:* the level `skip` for the kinds, then `prune --kinds 0,3,10002 --before <month>`.

Tests: `prune::present::the_present_state_stays`, `prune::present::a_replaced_version_goes_with_the_next_prune`, `prune::present::the_requests_of_what_stays`, `prune::present::what_went_leaves_the_target`, `keep::a_profile_stays`, `keep::a_month_of_the_present_state_is_no_removal`, `rebuild::removed_months`.

<a id="prune-import"></a>**One import run.** While a process writes import N, `prune --import N` changes nothing and exits 1, also a dry run ([cli.md#prune](cli.md#prune)). The plan reads whether a session holds the job lock `import:<N>`. The action takes that lock after the question and the check of the room, and holds it to its end, so no process goes on with the run.

<a id="prune-import-events"></a>**Which events go with import N.** Those that only N brought. A sighting names its source, so an event with a sighting of another source stays, whichever came first. The table has each way in which the record can hold an event beside N, and what tells it from "only N". An event that the record cannot tell apart stays, and the plan counts it.

| Who else holds the event | What the record has of it | With `prune --import N` |
|---|---|---|
| collect, with provenance `all` | a sighting with `src = 0`, also of an event that N had brought before | stays |
| an import M of a file of events: ended, stopped or running now | a sighting with `src = M` in the block that read the event, also of a known event | stays; the event of a block that was cut can go, and M reads that block again when it goes on |
| an import M of a folder that ended | a sighting with `src = M`: that of the folder, else one on the pseudo relay of M, when the folder has no sighting of the event or only one on an address that the URL rules refuse, and collect has none ([#import-pseudo-relay](#import-pseudo-relay)) | stays |
| an import M of a folder that stopped | perhaps nothing yet: the sightings come after the events | can go; M is set back and brings it again ([below](#prune-import-others)) |
| an import M of a folder that runs now | perhaps nothing yet | the prune is refused ([below](#prune-import-others)) |
| an import M that a prune removed | nothing | goes |
| collect, with provenance `off` on the insert day of the event or on a later day | nothing: collect writes no sighting of a new event, and nothing at all for a copy of a known one | not told apart: each event with an insert day up to the last day with provenance `off` stays, counted |
| anyone, before a `prune --provenance` of the month of the event | nothing: the sightings of the month are gone | not told apart: each event of the month with an insert day up to the day on which that prune ended stays. It is counted when N has a sighting of it, which came after that prune, or when N did not end; else no row says that N had it |
| collect, in an epoch that was cut before its sightings | for a new event the `epoch_journal` rows of the epoch, for a copy of a known one nothing | goes; the epoch was never acknowledged, so the next start of collect asks for its range again ([collect.md#start-stop-crash](collect.md#start-stop-crash)) |
| nobody | only sightings with `src = N`; for a run N that did not end also no sighting at all, with an insert day from the day on which the run started: a folder writes its events first, and a cut block can leave bodies with no sighting ([#import](#import)) | goes |

The insert day of an event is that of its first body: a richer body keeps it. Before each delete the prune asks again, by the same rules, which of its keys have no sighting left and can be told apart, so an event that another source brought between a stop and the next start stays, also when collect ran with provenance `off` in between.

<a id="prune-kept"></a>**The events that stay with no sighting.** An event that stays by the two rows "not told apart" has none after the prune, also when provenance was `all` on its insert day and no prune took its month. Then nothing in the record tells it from an event that lost its sightings by a fault. So the prune names each such event in `prune_kept`, with its insert day: step 1 those that stay by the rules then, and the end those that stay since, before the prune is `done`. `events_without_sighting` leaves out these events and no other, whatever the days of the import, and `doctor` gives the number of those that have no sighting now as `events_kept_by_prune` ([cli.md#doctor](cli.md#doctor)). A restore does not remove them ([#write-chain](#write-chain)), and it adds the events whose sightings it could not bring back ([deploy.md#damaged-backup](deploy.md#damaged-backup)). The end of each later prune, of any form, deletes the rows whose event it removed, so the table is in the backup and holds no key of a removed event. Two limits. With a run N that did not end, an event of collect that had lost its sightings before the prune, on an insert day of the run, is among those that stay, and it is named with them. And the row of an event that gets a sighting again stays: when that sighting is lost by a fault, `doctor` counts the event as kept, not as a fault.

- <a id="prune-import-others"></a>*Another import of a folder.* It wrote no body for an event that import N had brought before it, and its sighting of that event comes only with the second part of its folder. So the prune can take an event that such an import counts on. While a process writes one, the prune changes nothing and exits 1, also a dry run. One that did not end is set back: inside the pause, before the first step and before the next step of a prune that stopped, its job row becomes `failed`. The same command then reads its source from the start with the same number and writes again what is missing, and a process that waited for the pause ends ([collect.md#prune-pause](collect.md#prune-pause)). A run with no checkpoint yet counts as one of a folder. An import of a file of events writes the sightings of a block with its bodies, so it keeps its checkpoint.
- *What else goes.* The job row of the run, before step 1 and inside the pause: from there the same source is a new import with a new number. Its `imports` row at the end, once the `prune_log` row names the kinds that are left at `meta` ([#import-meta-kinds](#import-meta-kinds)): no later cut lists N ([api.md#cut](api.md#cut)). The number is not given again: the `prune_log` row keeps it. The registry rows of the relays that the import added stay, as do `imports/<N>.json` and `rejects/<N>.jsonl` of the install folder.
- *The statistics.* The end queues `rebuild:<table>` for every table of the trigger ([statistics.md#rebuild](statistics.md#rebuild)). A month that `prune --before` or `keep` removed before keeps its counts, those of import N too: its rows are gone, so no rebuild can compute it again.

Tests: `prune::import_removes_one_run`, `prune::import_confirm`, `prune::import_that_did_not_end`, `prune::import_cut_in_a_block`, `prune::import_sets_a_stopped_folder_back`, `prune::import_counts_the_events_that_stay`, `prune::import_keeps_local_bodies`, `prune::import_keeps_what_collect_can_have_seen`, `prune::import_keeps_the_events_of_a_month_with_no_provenance`, `prune::a_lost_sighting_after_an_import_went`, `prune::import_with_no_event`, `prune::import_goes_on_after_a_stop`, `prune::import_goes_on_after_provenance_went_off`, `prune::import_takes_what_a_cut_epoch_left`, `prune::an_import_keeps_what_another_one_holds`, `prune::import_rebuilds_statistics`, `prune::import_again_after_its_prune`, `prune::a_folder_beside_a_prune_leaves_no_sighting_alone`, `prune::a_folder_brings_back_what_a_prune_took`.

<a id="drop-limits"></a>**The engine's drop limits.** ClickHouse refuses to remove a partition or a table above 50 GB (`max_partition_size_to_drop`, `max_table_size_to_drop`, the 26.8 defaults; error `TABLE_SIZE_EXCEEDS_MAX_DROP_SIZE_LIMIT`). A full-density month is 196 GB, and the refusal covers `DROP PARTITION`, `REPLACE PARTITION` over a stored partition, `TRUNCATE` and `DROP TABLE` (measured on that month, #523). A base-case month passes the limit too (85 GB for 300 M events, about 114 GiB at full density, estimates). `DROP DATABASE` is refused the same way (measured at small size with a 1-byte limit). So every such statement that bigbrotr runs (prune and `keep` by month, the provenance prune, the rebuilds and the month replace of [statistics.md#rebuild](statistics.md#rebuild), the roll-up swap, the `follows` swap, the drop of an old working table ([statistics.md#working-new](statistics.md#working-new)), the drop of old `rank` partitions, the clean-up of `backup verify` in [deploy.md#backup-verify](deploy.md#backup-verify)) ends with `SETTINGS max_partition_size_to_drop = 0, max_table_size_to_drop = 0`. The server keeps its defaults, so the limit still protects a person at the SQL prompt. Test `prune::drops_pass_engine_limits`: with both limits set to 1 byte in the profile of the test user, `prune --before`, a locator rebuild, a month replace and a `backup verify` succeed.

<a id="prune-restart"></a>**Restart after a crash.** `prune` and `keep` are restartable: a crash in the middle never leaves the record in a state that the next start does not finish. One action runs at a time, under the PostgreSQL advisory lock `prune` (`pg_try_advisory_lock(hashtext('prune'))`, named as a job lock), which its session holds; a crash frees it. An action that goes on first writes its keys and its poorer rows again that can be missing on the disk ([flow.md#doubt](flow.md#doubt)). Every form takes the same steps, in this order:

| Step | What it does | `prune_log` after it |
|---|---|---|
| 0 | take the lock; a form that removes whole months waits for the day job and copies their statistics rows ([#prune-stats](#prune-stats)); a form that removes events takes the pause of collect and waits until its writer has stopped ([collect.md#prune-pause](collect.md#prune-pause)); write the row: a new `id`, one above every `id` of `prune_log` (the lock makes it unique: no sequence), the arguments, `state = 'running'` | `running`, step 0 |
| 1 | the forms that name events by key (`kind`, `author`, `id`, `import`, and `level` for the marked events): write the keys into `prune_keys` with `run` = the `id`; `import` also names the events that stay ([#prune-kept](#prune-kept)); `months` and `keep`: write the keys of the versions and requests that stay ([#present-state](#present-state)); `provenance` and `--to` of kinds skip it | `running`, step 1 |
| 2 | remove the rows that point to an event: `sightings`, `transitions`, `samples` (by partition or by the keys); for `--to`, insert the poorer copies; for the marked events, their lowered rows | `running`, step 2 |
| 3 | remove the events (by partition or by the keys); for `--to`, delete the richer rows (nothing for the marked events) | `running`, step 3 |
| end | the forms by partition: remove with a lightweight delete the sightings and the transitions of the removed partitions whose event is gone; the forms by key: delete the sightings and the transitions of the keys again, as a run that stopped after step 2 freed its pause and collect could write one; `import` names the events that stay since step 1 ([#prune-kept](#prune-kept)); delete the run's rows of `prune_keys`, and the rows of `prune_kept` whose event is gone; set `repeats.pruned_at`; a form that removes events frees the pause with `pg_advisory_unlock` on the session that took it, and only the answer true goes on (false or a session error: exit 1, the row stays `running` at step 3, [collect.md#prune-pause](collect.md#prune-pause) step 4); `author` takes the author out of the statistics tables ([#stays-removed](#stays-removed)); write `state = 'done'` with `rows`; free the lock | `done`, step 3 |

- **Each step is idempotent.** Its statements name the rows by the arguments of the row and by `prune_keys`, never by what an earlier step left: a `DROP PARTITION` of a dropped partition and a `DELETE` of deleted rows change nothing. So a step that ran in part runs again whole. collect is paused while the steps run, but an action that stopped in the middle, or whose pause session ended, has freed its pause, and collect writes into every month until the next run pauses it again (a drop runs under every guard, [flow.md#disk](flow.md#disk)), so a step that runs again also removes the rows that collect wrote into its months since the first run of the step. A drop of whole months that stopped after step 1 or 2 writes its keys again before it goes on, because a newer profile, contact list or relay list can have come meanwhile, and a restore brings no `prune_keys` back; `events` holds every version until step 3 (tests `prune::present::a_newer_version_after_a_stop_stays`, `prune::present::a_run_without_its_keys`). The row takes step 3 right after the drop of the events, before the wait of the end: only a crash between a drop and the log of its step makes the restart drop again (test `prune::killed_between_drop_and_log`).
- **The order keeps the record readable.** The rows that point to an event go before the event, so "no sighting before its body" holds at every step ([collect.md#nip77](collect.md#nip77)). Between steps 2 and 3 an event can have no sighting: that is the one invariant a crash can raise, and only while the row is `running`. No epoch of collect is in flight at a drop: the steps run inside the pause, after the writer of collect has stopped (tests `prune::pauses_collect`, `prune::waits_for_a_killed_insert`), and `done` is written only after the unlock proves the pause (tests `prune::pause_session_lost`, `prune::pause_lost_in_the_wait`, `prune::finish_loses_its_pause`). After an action that stopped in the middle, collect writes beside the months removed in part, so the record can hold a sighting or a transition of a body that step 3 then drops; the delete of the end removes it, with the writer stopped again (test `prune::fences_a_writer_without_its_session`). `rows` takes from that delete the rows it removed, each key once at any number of unmerged copies ([#exact-counts](#exact-counts); test `prune::end_counts_each_sighting_once`); a drop adds the rows of its parts.
- **A start finishes the logged run first.** maintain at start and at each tick, and `bigbrotr prune` before its own action, read `prune_log FINAL` for a `running` row. When one exists and they get the lock, they run its next steps to `done` before anything else: maintain before its first job, `prune` before its plan. When they do not get the lock, the action is still running in another process, and `prune` exits 1 and names each `running` row; a row that waits for room or for the index is marked so, as no process runs it. One exception: a rewrite (by kind, author, id or import, or `--to`) whose next partition has no room ([Rewrites under a full disk](#prune)) waits. The start leaves its row `running`, takes no pause for it and goes on, so a drop and the start of maintain never wait for it; the next start with room finishes it (tests `prune::level_on_a_full_disk`, `prune::stop_for_room_keeps_the_row`). A second one: step 1 of `--id` finds its event through `id_index`, and an index that is incomplete ([#locators](#locators)) can hide the event since the plan. With no key written then, the action stops: nothing is removed, its row stays `running` at step 0, and the start goes on, because maintain is what rebuilds the index; the next start with the index complete finishes it. A start asks the index before it takes the pause, so a row that waits pauses nothing; step 1 looks again, as a rebuild can begin in the wait for the writer of collect. So `done` never stands for an event that is still stored (test `prune::id_while_index_empties_before_step_1`). A third one: the row of a `prune --import N` waits while a process writes import N, which can start again until the prune removes its job row, before step 1; the next start finishes it (test `prune::import_goes_on_after_a_stop`).
- **The action proves its lock.** The lock is a session lock, so a PostgreSQL restart or a terminated backend frees it while the action runs, and a second action can then take it. So before each statement that changes the record or the row, the action sends a query on the session of its lock: before each `DROP PARTITION` of each table (also the one drop of a prune with only `samples` months, which writes no row), before the delete of the end, before each version of the row, and before the statement that queues the rebuild jobs. That session is never opened again and only the end frees the lock on it, so an answer proves that the action has held the lock since step 0. With no answer the action exits 1 and changes nothing more: the row stays as logged, and the second action or the next start finishes it. A session that ends during one statement lets a second action start beside that statement only: a drop or a delete that runs twice changes nothing more, and an action that shares its step-0 `id` with a second one stops before its first drop. The marks of `repeats.pruned_at` follow their delete with no query of their own: they name only the partitions that this delete touched, and a mark written twice changes only its time (tests `prune::lock_session_lost`, `prune::lock_lost_at_the_end`, `prune::lock_lost_before_samples_drop`).
- **`doctor` while a row is `running`.** It prints `prune in progress: <what> <arg>, step <n> of 3` as a warning, and it does not count `events_without_sighting` and `sightings_without_event` as broken: it reports their values with the note "prune in progress". With no `running` row both count as usual ([cli.md#doctor](cli.md#doctor)).

Test `prune::restart_after_crash` (the gate, from v0.3; [code.md#release-tests](code.md#release-tests)): a `prune --before` (v0.3), a `prune --import N` (v0.4) and a `prune --kinds K` (v0.5) are each killed after step 2 and before step 3. `doctor` then exits 0 with the warning and the two invariants not counted; a start of maintain finishes the run; after it the row is `done`, both invariants are 0, `prune_keys` holds no row of the run, and the record equals the record of the same action without a crash.

**Order of `--to`.** Insert first, delete second. `ALTER TABLE ... UPDATE level` is refused by the engine and an update of `content` alone leaves a false `level` ([#events](#events)). A crash between the two steps leaves both rows; the richer one wins by the version rule until the step runs again, so nothing is lost. Tested in ClickHouse: 1,000 of 1,000 rows at `lean` after `FINAL` and after `OPTIMIZE` (measured, engine checks). A merge between the two steps keeps the richer row and drops its copy, so the delete finds none: the step takes both steps again while a richer row is there, at most 5 times (start value), as a collect that still stores the kind above the target adds one at any time (test `import_writer::a_merge_between_the_steps_keeps_no_richer_row`). The epochs that a killed collect left in its journal hold their events at the level of their time, and its next start sends them again: until then `--to` exits 1, as the forms that remove events do ([collect.md#prune-pause](collect.md#prune-pause), step 3; test `prune::a_prune_to_a_level_waits_for_the_epochs_that_come_again`).

**Rewrites under a full disk.** The rewrites that return space run under the history guard but never under the collection guard, smallest partition first, and only while free space minus the partition size stays above the engine refusal ([flow.md#disk](flow.md#disk)). The collection guard is the go-ahead `stop` of a fresh `governor` row, or free space under 4/3 of the engine refusal that maintain wrote into the table, so a prune with collect stopped reads it too. The room of a rewrite is the room of the next partition that its steps rewrite. Before step 1 of a form by key no key is written, so its room is that of the smallest partition of `events` that the selection finds, which holds more than the `sightings` partition and the `transitions` partition of its month: a run that cannot reach its events does not delete the rows that point to them. Before step 0 a rewrite with no room exits 1 with the problem `prune-no-room` and writes no row. Before each partition of a step it checks again: with no room it stops, frees the pause of collect, its row stays `running` at its last step, and `prune` exits 1 with the same problem, which names the row and its step. Not enough disk is an error of the environment that a retry with room gets past ([cli.md#exit-codes](cli.md#exit-codes)): the next prune or start of maintain with room goes on from there, and a step that runs again writes only the copies still missing (tests `prune::level_on_a_full_disk`, `prune::stop_for_room_keeps_the_row`, `prune::level_writes_only_missing_copies`, `governor::prune_under_history_guard`). The action on marked events is no rewrite: it has a smaller room of its own ([#marked-level](#marked-level)). Large lightweight deletes slow reads until the next merge (engine documentation), so each rewrite of a partition with deleted rows follows its delete under the governor.

**What a prune does not remove.** Statistics count what was observed. The forms that remove whole months (`--before`, `--provenance`, `keep`) remove rows from the record and the locators, never from the statistics tables: a small disk keeps years of counts (the statistics take 40.8 B per event, measured, against 364 B for the record at the default levels, estimate, [#projection](#projection)). A rebuild takes the rows of those months from their copy in the record ([#prune-stats](#prune-stats)). `prune` prints "statistics keep these rows; `bigbrotr rebuild <table> --drop-removed` removes them". The partial forms (`--kinds`, `--author`, `--id`, `--to`) leave the month in the record, so the counts stay until the next rebuild, which computes the touched months again from the record; `prune` prints "statistics keep these rows until bigbrotr rebuild <table>", but after `--author` a statistic names the author only where others do ([#stays-removed](#stays-removed)). An import is not an observation: `prune --import N` starts a rebuild of every statistics table at once, and that rebuild has no row of import N ([statistics.md#rules](statistics.md#rules)).

<a id="prune-stats"></a>**The statistics of a removed month are record.** Once the events of a month are gone, nothing can count them again. So before `prune --before`, `prune --provenance` and `keep` write their `prune_log` row, they copy the rows of these months into the record table `prune_stats`: those of each statistics table that keeps a removed month ([statistics.md#rebuild](statistics.md#rebuild), step 5), of `prune --provenance` only the tables that count sightings. The copy holds each row as text, says that it is whole with its last row, and names the last insert day that it counts. From then on every rebuild takes the removed months from the copy and from nowhere else (test `rebuild::removed_months`). So a statistics table can always be built again from the record alone, also after a broken part, on a new disk for the derived tables and after a restore, and a backup holds the copy as it holds each record table, a month at a time.

- A copy fits a table with the same columns only. So `migrate` refuses a release that has others, or that has the table no more, while the record holds a copy of it ([#statistics-file](#statistics-file)).
- A copy never changes: what comes again in a removed month counts in `readded` ([below](#prune)), and a rebuild reads it from the record. When a removal takes that month again, its new copy holds these counts too and takes the place of the old one.
- A table that is not built holds no rows to copy, and one that waits for its rebuild can lack some: the copy that a month has stays, and a month that goes while such a table has none is counted by nobody. So `keep` waits until every such table is `ok`, but for a disk guard ([config.md#keep](config.md#keep)), and `prune` names the tables that are not. `zap_invoice`, `zap_month` and `zap_signer_month` are copied together, or none of them while one is not built: a count without its invoices would count the next receipt of one of them again ([statistics.md#zap-month](statistics.md#zap-month)).
- No day of the statistics is counted beside a removal: `keep` and `prune` take the lock of the day job, which a rebuild holds too, before the copy and hold it to the end, and `prune` says so while it waits for it. They do not wait for a holder that stands still until a removal frees space: under the collection guard anyone, and past the history guard a rebuild, but not the day job, which goes on there ([flow.md#days](flow.md#days)) and has the lock `day_job` too, so that a removal can tell them apart. Whether a day stands still is what the last tick of the governor says, for the day goes by it: the engine refusal, from which `prune` reads the guards, can be up to 1/8 above the value of the governor ([flow.md#disk](flow.md#disk)) (test `day_job::a_removal_waits_for_the_day_past_the_history_guard`). With no tick in the last 30 s, or that of a prune, the removal waits for the day, whose process makes a tick each time that it asks, or for the end of that process (test `prune::statistics::a_removal_waits_for_a_day_that_no_tick_stops`). Beside a rebuild the removal holds `day_job` itself: the rebuild can end at the guard, and no day starts before the removal is over, neither of the day job nor between two months of the rebuild (tests `day_job::no_day_starts_beside_a_removal_that_met_a_rebuild`, `rebuild::no_day_beside_a_removal`). No two of the three wait for each other: a rebuild and a removal wait for `day_pass` alone, and everyone takes `day_job` only when it is free. While a removal has either lock, `status` says on the line of maintain that the daily statistics wait for a prune. A day that was counted in part before the collection guard can lack the rows of the month in the copy. The rows are copied again right before the first drop when a table changed since the first copy, also by the start that finishes a removal which had stopped. That start waits 10 s for the lock: while a day is counted or a table rebuilt it leaves the row `running` for the next one.
- What came into the month since the last day that the tables count goes with it uncounted: with the day job on time, what came since 00:00 UTC.
- A backup copies `prune_log` and then `prune_stats` after every other table. So a month that a removal takes while the backup runs is either in the backup or has its row and its copy there.
- The copy is small: 15.6 MB for rows of a month that take 12.3 MB in their tables (measured on 1.2 M rows of `author_day`, 620,000 of `relay_day` and 300,000 of `facet_day`, made with their shapes). `author_day`, the largest of the tables that count, has 206 MB for the 78 months of the test corpus (estimate), 1.2 B per event against 364 B of the record. `write_relay_span` has a 32-byte id in each row, so its copy can be larger (not measured).
- A copy names what its table names: authors in `author_day` (the first 8 bytes of the key) and in `selective_absence_author`, with the relays that they listed in `write_relay_span`, the keys and events that zap receipts name in `zap_month` and their signers in `zap_signer_month`, and in `facet_month` and `facet_day` the words of the tags, also one that a single key used. A deletion or a vanish request of an author takes none of it out, from the table or from the copy, because the events of the month are gone. A later `prune --author` takes the author out of the table, and the copy keeps the rows on the disk: no answer reads a copy, and a rebuild takes no row of an author from one that is older than the removal ([#stays-removed](#stays-removed)).
- `bigbrotr rebuild <table> --drop-removed` deletes the copies of the months that the person confirmed, and so no rebuild and no later backup brings them back.

Tests: `prune::statistics::a_month_goes_into_the_record`, `prune::statistics::the_newest_copy_counts`, `prune::statistics::a_prune_waits_for_the_day_job`, `prune::statistics::a_day_that_ends_before_the_drop_is_in_the_copy`, `prune::statistics::a_backup_beside_a_removal_holds_the_copy`, `rebuild::a_removed_month_through_a_backup_and_a_restore`.

**Re-added rows of a removed month.** A month removed as a whole stays removed for the statistics. A body or a pair whose `created_at` month was removed (`prune_log`), and that arrives again later (a client sends an old kind 0 again, a history sync of a new relay), counts only in the `readded` column of `kind_day` and `relay_day`, never a second time on top of the kept count ([statistics.md#day-job](statistics.md#day-job)). The presence rule answers `served` from such a sighting ([#presence](#presence)).

<a id="stays-removed"></a>**What a person removed by name stays away.** The `prune_log` rows `author` and `id` hold for good, from the start of the action: collect stores no copy of an event that one of them names, whichever way it comes (live, a recovery, history, an audit, a body asked by id), and no import brings one back. The events are those of the marker ([#presence](#presence), "Removed data"): of an `author` row those dated up to its `at`, so what the author dates later is collected as before, and of an `id` row the ids of its list. Such a copy is counted as one of a kind at `skip` ([collect.md#levels](collect.md#levels)): no body, no sighting, and the need split of a NIP-77 session takes its id as present. So a relay that still lists the event is not asked for it while the dedupe map holds the id, and the event is never counted as lost there: with no sighting it is in no local set.

- One place decides: `Removed` in the storage policy of `core`, by which each copy is admitted. collect reads the rows at each start and after each pause, before its first request: a prune that removes events pauses collect ([collect.md#prune-pause](collect.md#prune-pause)), so an audit that runs beside it ends `interrupted`, writes nothing, and starts again with the new row. An import reads them inside the turn of each block.
- `--author` keeps out an author with no stored event too, as one with no profile and no list whose months `keep` took: the action removes nothing, and its row and its pause are those of every removal. The same author again, with a stored event or with none, is out up to the new removal: what the author dated between the two and no relay had sent yet stays away too. The dry run and the result say up to when the author was out (`removed_at_ms`). `--id` of an event that is not stored writes no row.
- A restore brings the rows back with the record. A backup that is older than the action holds the events and not the row, so the action must run again ([deploy.md#restore](deploy.md#restore)).
- **A statistic names the author only where others do.** At its end `--author` takes the author out of every statistics table, with no rebuild and no lock of the day job, so it waits for no job. The rows of the key go from `author_day`, `author_kind`, `author_relay`, `current`, `deletion`, `list_span`, `selective_absence_author`, `write_relay_span` and `zap_signer_month`. A row of `author_counts` or `rank` counts beside the events of the key what others wrote about it: it stays as that of a key with no event, or goes when nobody names the key. The follows of the author go from `rank_edges`, and the run says in `rank_runs` how many are left. When the author signed a zap receipt, `maintain` counts the zap tables again.
- **What others wrote stays.** A key that an event of someone else names, as in a follow list, a reaction, a report or a zap receipt, is of that event. `prune` says so before its question. A number that names nobody stays too, until a rebuild counts it from the record: the events of a relay or a kind on a day, and in the ranking the scores of the others, up to its next run.
- **A job that read the record before does not bring the author back.** A day, a rebuild, a month and a ranking can hold rows of the author while the action runs. Each takes them out before its rows go in place and once more after that, by the rows of `prune_log` that run or ended after its last insert day. So one of the two finds them, whichever ends first.
- **Until the action ends, an answer can name the author:** the author's own document and events, `bb.author_kind` and the other views of the tables above, the follows and the ranking. `selective-absence`, the one answer under `/v1/stats` that lists authors, leaves the author out from the start of the action, in every month and whatever the author dates later; so do the names beside the keys of the ranking ([api.md#declared-name](api.md#declared-name)), unless a later profile gives one. The command prints its result after that end: the wait for collect, 300 s at most, then the steps. When it stopped in the middle, as with a closed terminal, `maintain` ends the action: at its next tick of 10 s, or after the light job that runs then ([code.md#maintain-jobs](code.md#maintain-jobs)); after a try that failed, an hour later; and with no room for the rewrite, once the disk has it. Where no `maintain` runs, its next start or the next `bigbrotr prune` of any form ends the action. Until then `status` has it in the line `prune`.
- The other forms remove a period or a kind, and hold by the file: `since`, `keep` and `[collect.kinds]` say what collect asks and stores. An audit asks no month from which one of them took events ([collect.md#audit-schedule](collect.md#audit-schedule)).

Tests: `policy::what_a_person_removed_is_skip`, `coverage::removed_by_name`, `audit::a_pruned_author_stays_removed`, `collect::a_removed_author_stays_away`, `import::what_a_person_removed_stays_away`, `http::a_removed_event_is_gone`, `stats::an_author_whose_months_went_is_removed`, `schema::statistics_views`, `prune::a_removed_author_leaves_the_statistics`, `prune::a_removed_author_is_left_out_of_a_copy`, `prune::a_removal_beside_a_job`, `prune::a_killed_removal_ends_later`, `maintain::a_stopped_prune_ends_at_a_tick`.

**`keep` by a size** counts all ClickHouse data of the installation on disk: record, locators and statistics, the size that the user sees on the disk ([config.md#keep](config.md#keep)). maintain reads it from `system.parts` (`bytes_on_disk` of the active parts of the `bigbrotr` database) and removes the oldest month that is not small while the sum is above the size. The rows of removed months that `id_index`, `tags`, `by_time` and `by_author` still hold do not count for a removal, because the rebuild of these locators frees them; under a disk guard, which keeps rebuilds stopped ([flow.md#disk](flow.md#disk)), they count. No prune starts a rebuild of `by_arrival`, so its rows always count.

**The `removed` marker.** Every action writes a `prune_log` row. It is an input of the presence rule and of `bb.coverage`: a question about a removed window answers `unknown` with the reason `removed`, never `absent`, covered or zero ([#presence](#presence)). Sessions and census checks are never pruned. A `samples` month goes with the record months it describes and needs no marker, because no answer reads a sample as absence; a rebuild of `id_checks` finds the removed months by their copies ([statistics.md#id-checks](statistics.md#id-checks)). After a prune `maintain` rebuilds the locators of the touched months.

Test (v0.5): right after `prune --before`, `prune --provenance` and one `keep` round, every statistics table equals its value before; after a rebuild the rows of the removed months still do in every table that copies them, a table made from other tables equals a build from them, and every other row equals a build from the record as it is ([statistics.md#rebuild](statistics.md#rebuild), step 5); after `prune --kinds` and `prune --kinds --to lean`, every statistics table equals its value before until a rebuild, and a build from the record after it; no row is lost in a crash between the two steps of `--to` ([restart after a crash](#prune-restart)); an old event of a removed month that arrives again adds to `readded` only; and the presence rule answers `unknown` with the reason `removed` for each pruned window. Test (v0.4): after `prune --import N`, every statistics table equals a build from a record that never had import N.

Release: v0.3 (`--before`), v0.4 (`keep`, `--import`), v0.5 (the other forms)

<a id="marked-level"></a>
## The level of marked events

A **marked event** has the mark `deletion_requested`, `vanish_requested` or `expired` ([#current-state](#current-state)); `replaced` makes none. A mark is computed at the read, and nothing in BigBrotr lowers an event because of it. The one way is the operator's command `prune --marked --to lean|meta` ([config.md#marked](config.md#marked)), which lowers it with the level copy ([code.md#level-copy](code.md#level-copy)). The id, author, kind, time, marks and sightings stay, so every answer about deletion stays. Kinds 5 and 62 are never lowered, because the marks of other events are computed from their tags (of 102,597 kind 5 events of bucket 00, 763 have an `expiration`, all of them passed, measured).

**The selection.** The command takes every stored event whose mark holds at the end of the insert day that `deletion` has done (its `done_ins`, [statistics.md#checkpoint](statistics.md#checkpoint)): the last closed day, or an earlier one while the day job is behind. Before the first closed day no mark is known, and it takes none. While `deletion` waits for its rebuild or runs it, as after a restore, the marks are not known either: the command changes nothing and exits 1 with the problem `index-incomplete` (test `marks_wait_for_the_rebuild_of_deletion`). Two groups stay whole: the requests, of the kinds 5 and 62, and each event of a key that signed one of `own_events` ([nip66.md#own-events](nip66.md#own-events)), because a sweep must not take out what this installation itself said; `--id` removes such an event. The reasons, each as the view `bb.event` has it, and an event with more than one counts once, by the first:

1. deleted: a kind 5 of its own author names it, in the table `deletion` ([statistics.md#deletion](statistics.md#deletion)), by its id (`e`), or by its coordinate (`a`) in a request that is not older;
2. expired: the first `expiration` tag of the stored row is a number of at most 19 digits after the zeros, above 0, and before that end;
3. vanished: a kind 62 of its author with `ALL_RELAYS` is not older.

One statement reads all partitions, because no table holds the expiration times: of the stored rows it reads the keys and `tags` with `FINAL`, and it holds the requests of its authors in memory. So the authors go in parts of at most 2 M rows of `deletion` (start value), by the first byte of their key, which is the second column of the key of `events`. On 523,848 events of bucket 00 in 79 partitions one statement read 592,344 rows (96 MiB of files) in 47 MiB of memory and found 3,204 events: 3,022 deleted, 172 expired, 10 vanished (measured). At 10 G events a selection reads about 1.2 TB (estimate), less than the 2.8 TB or more that the compaction after the command then writes. The plan makes the selection to count it, and the run makes it again to write the keys, as a day can close between the two.

An event that becomes marked after a run, or whose first copy comes in after it, is stored at the level of its kind and stays whole until the next run. Admission looks nothing up.

**The lowered row** has the lower of the stored level and `--to`, the stored `ins`, and `lowered = 1`. By the version rule ([#events](#events)) it wins over every other row of its id, so nothing raises it again: not a body that the chain repeats ([collect.md#dedupe-map](collect.md#dedupe-map)), not an import, not a raised level; `refetch` does not ask for it. For this reason an event that is stored at or below `--to` gets its lowered row too, at its own level.

**A copy that comes later** writes neither a body nor a row of `tags`: the chain reads the stored key of each body that its map cannot tell, before it writes the bodies of the epoch ([flow.md#epoch](flow.md#epoch), step 1), an import before each block ([#import](#import)), a refetch before it takes the body ([collect.md#refetch](collect.md#refetch)), and each leaves an id with a lowered row as it is. The sighting is written as always. Only a body that was read before the lowering and lands after it is written: it loses in `events`, and its rows of `tags` go with the rebuild that the command queues ([#marked-gone](#marked-gone)). Test: `writer::lowered_row_wins`.

**A prune by kind keeps it.** `prune --kinds <list> --to T` copies `lowered` with the row, and its copy and its delete count a row as copied by one rule: by a row at T, or by a lowered row below T; a lowered row only by a lowered one. Without the last part, an id with a `meta` row of an earlier level of its kind, a `full` row and a lowered `lean` row lost its lowered row to `--to meta`, and the next `full` copy won. With it, that id and four other mixes stayed lowered (measured, ClickHouse 26.8.59.11).

```sql
-- the rows of kind K above T that count as copied: IN for the delete, NOT IN for the copy (one partition at a time)
(created_at, id, lowered) IN (SELECT created_at, id, arrayJoin(range(toUInt8(lowered + 1))) FROM bigbrotr.events
                              WHERE kind = K AND (level = 'T' OR (lowered = 1 AND level < 'T')))
```

**The action** has the lock, the log and the restart of every prune ([#prune-restart](#prune-restart)), and takes no pause of collect. The plan reads the selection before step 0: with no event nothing is written, no row and no key. Then come the row (step 0) and the keys (step 1), as in every form by key; never a key before its row, because the next action would take the id and the keys. The row does not hold the selection, so a `running` row at step 0 is ended with the keys that it has (step 2 to the end). The command, run again, then selects the rest under a row of its own. Step 2 writes the lowered rows, one partition at a time, the smallest first, and adds them to `repeats.rows`; step 3 has no work: the old row loses at every read and leaves at the merge. A step that runs again writes only the rows still missing, and a second run writes nothing. The end sets `repeats.pruned_at` of each partition of the keys, before the keys go, so a run that stopped anywhere marks each partition that it wrote into; at `meta` it queues the rebuild of `tags`, as `--kinds --to meta` does. `rows` of the action are the events lowered. The rows of `prune_log` with `"marked":true` say when the command ran, and to which level.

**Its room** is that of the rows it writes, not of the partition, because it rewrites nothing: the rows to write in a partition times its bytes per row (`bytes_on_disk / rows`) must leave the free space above the engine refusal, and it never runs under the collection guard ([flow.md#disk](flow.md#disk)). It is read before each partition; before step 0, when no key says how many rows a partition gets, the guards alone are read. With no room it exits 1 and its row stays `running`, as any rewrite ([#prune](#prune), "Rewrites under a full disk").

Why no delete in `events`: a lightweight delete took a median of 3.8 s per partition, the copy 0.2 s (3,522 events in 25 partitions on a busy development disk, measured), and the marked events are in every month. Why no delete in `tags`: its key holds the first 4 bytes of the id and of the author, so a delete by key can take the row of another event, which a hostile author can make on purpose; and it costs no less: the delete of 9,130 rows of 1.5 M and the mask after it read 476 MiB and wrote the table once, a rebuild read 224 MiB and wrote it once (measured on the sample above).

<a id="marked-gone"></a>**When the rest is gone.** Every view, page, route and export reads with `FINAL`, so it gives the lowered row at once. The old row stays longer in other places:

| Where a body or its tags are | After the lowered row |
|---|---|
| `events` | SQL on this table without `FINAL` finds the old row until it leaves the disk: at a merge, at the latest with the next daily compaction that has room for the partition; a partition of the current month after that month has ended ([#compaction](#compaction)) |
| the text index (v0.9) | a search reads the event as it is now ([api.md#search](api.md#search)), and so does SQL with `FINAL` ([api.md#sql-limits](api.md#sql-limits), `use_skip_indexes_if_final_exact_mode`); the index data leaves with the old row |
| `tags` | `lean`: nothing changes. `meta`: the rows of the tags that went stay until the rebuild of `tags` that the command queues, which reads the winning rows ([statistics.md#rebuild](statistics.md#rebuild)): then only the `d` of an addressable event is left. No page shows an event for a tag that it lost, because it checks the tags of the stored event, and until the rebuild has ended a count by `tags` reads the bodies ([api.md#counts](api.md#counts)) |
| the other locators, `sightings`, `samples`, `transitions` | hold no body and no tag: nothing changes |
| `day_bodies`, `day_new`, from v0.8 `day_tags` | hold no content; the tags of the requests to delete, the `d` of the addressable events and from v0.8 the facets of the events of the days of the last pass, and what its zap receipts state (v0.10), until the next pass makes the table new ([statistics.md#working-new](statistics.md#working-new)) |
| `month_bodies`, `month_events` | hold no content; the `d` and `expiration` tags of the events of one month, until the run of that month ends ([statistics.md#month-events](statistics.md#month-events)) |
| the statistics | keep their counts, as after `prune --to` ([#prune](#prune)). A later build reads the lowered row: `facet_month` counts it at its new level and, from v0.8, without the facets of its content; at `meta` each table that reads tags ([statistics.md#richer-rows](statistics.md#richer-rows)) loses what those tags gave, `follows`, `relay_list` and `write_relay_span` at the rebuild that the command queues |
| backups | until the days of `[resources] backups`, 35 by default, after that compaction: the next backup of a compacted partition starts a new base, so no backup made after it needs the old pieces ([deploy.md#backup](deploy.md#backup)). The two backups with a tag that expiry keeps at any age hold it until a newer one takes their place. So does a last proven backup while the proof of a newer piece, of this partition or of another one, is late: `bigbrotr backup verify` makes that proof now, and the next backup removes the old one |
| a restore | each event comes back as the backup holds it ([deploy.md#restore](deploy.md#restore)) |
| export folders made before | do not change |

Tests: `writer::lowered_row_wins`, `writer::lowered_poorest_wins`, `prune::level_keeps_lowered`, `prune::marked::marked_form` (the events lowered are those whose reason the test writes beside each, and no other row of the record changes), `prune::marked::marked_dry_run`, `prune::marked::lower_by_keys`, `prune::marked::marked_twice_writes_nothing`, `prune::marked::lower_finishes_running_row`, `prune::marked::lower_waits_for_room`, `presence::level_removes_nothing`, `whole::a_lowered_list_rebuilds_the_lists`.

Release: v0.5

<a id="import"></a>
## Import

Two formats, one rule: the provenance never lies. Every import run takes an id from the sequence `import_id`, writes one `imports` row, and writes its sightings with `src` = that id ([#sightings](#sightings)).

| Source | `events` | `sightings` |
|---|---|---|
| BigBrotr export folder ([#export](#export)) | all rows, with their levels, or the level that `[collect.kinds]` gives to the kind here when that is poorer; a richer row of a stored id keeps the stored `ins`, and loses against a lowered row; an event that the source had lowered comes in at its level, not lowered, so a full copy can still raise it here until `prune --marked` runs on this record ([#marked-level](#marked-level)); a `full` row is verified (id and signature), a `lean` or `meta` row cannot be and is imported as the folder states it, counted in `imports.not_verifiable`. One is not believed: a `lean` request to delete or to vanish (kinds 5 and 62) would mark the events of its author, so with an empty content its id and signature are verified, and with a content that is not in the folder it comes in at `meta`, without the tags that mark. The rows of `requests` come in as those of `events` do | the exported rows, `method` kept, each on the address the folder names, `src = N` |
| JSONL file of signed events | full events only | one row per event on the pseudo relay `import:<source>` (network `import`), `method = 'import'`, `src = N` |

**Addresses.** A row names the address the source names, never a relay it is thought to copy. An address the installation does not know enters as a `relay` row with `discovered_source = 'import:<id>'` and a starting state: `active` when the source shows a successful `open` in its last 30 days, else `dormant`. Alias decisions that the folder carries (the `state` and `alias_of` of its relays file) become registry rows only for addresses new to the installation, and reach the reads through the relay map; an import that changed the map triggers the reload at its end ([#canonical](#canonical)). For an address the installation already knows, its own registry row wins: the import changes nothing there and lists each conflict (address, state here, state in the folder) in its report. An address that the URL rules refuse enters no registry: its sightings are left out, and the report counts both. The copies of these rows in ClickHouse go out in one insert for each of the two tables, with the first sighting on a relay that has none, not once for each block (`import::the_relays_of_a_folder_are_copied_once`). The new addresses enter in groups of 500, each in one transaction under the locks of its URLs, the target of an alias before the alias: a stop leaves whole groups, the same command goes on with the rest, and another writer of one URL holds one group ([census.md#registry-writes](census.md#registry-writes)). Every later change of an imported state is the census's ([#postgresql](#postgresql)).

**A folder is read as a folder.** A path that holds `MANIFEST.json` is an export folder, in the Parquet form or in the JSONL form: the import reads its events and its sightings files, so the sightings of a JSONL folder keep their relay, method, access and first time. A line of `sightings/` names its event by the id alone: the record, which holds the events of the folder by then, gives the second and the kind. A JSONL folder with no `sightings` table is read too, and its events have no sighting there. A sighting whose first time is before 1970 or after the last day of the cut is a row that no export writes: it is left out and counted under its reason, in both forms, as is a line that is no JSON ([#own-folder](#own-folder)). A single file of signed events with no manifest is the other source. A folder that `export --public` wrote (`"access_mode": "public"`, [#export](#export)) is imported as any folder: its events are the rows of the source, at their levels and with their content. A URL whose path was replaced (`/…`) names no relay that can be asked, so it enters no registry: its sightings are read by the `views.sql` of the folder only, the plan names these URLs, the report of the import counts them, two secret paths of one host as two, and their sightings (`replaced`), an alias of such a URL enters as a relay of its own, and an event with no other sighting gets that of the pseudo relay.

**What an import writes.** `events` and `sightings`, for each body row the locator rows that the chain writes (`by_arrival` and the four others, [#locators](#locators)), the `imports` row and the registry rows of addresses new to the installation; nothing else. The other tables of an export folder (sessions, checks, documents, transitions, retention, samples) are facts of the other installation: its coverage is not coverage here, so only the folder's `views.sql` reads them. The plan, the result (`stays`) and the report (`not_read`) name what stays, with its rows, and with the command that reads it there or that it is computed here again ([#graph-files](#graph-files)): one calculation, so the three agree. The statistics tables, `current` among them, are computed again by the importing installation. The report of the run is `bigbrotr.import/1`, kept as `imports/<N>.json` in the install folder ([cli.md#import](cli.md#import)).

<a id="own-folder"></a>**A folder of another maker.** A person who has events, and the relays that gave them, writes the same folder with any program; the guide page [Bring your own data](../guide/bring-your-own-data.md) makes one with DuckDB. An import asks for what it reads and for nothing else:

- *The manifest* needs `format` and `files`, each file with `path`, `bytes`, `rows` and `sha256`. Every other key can be absent: with no `cut` a sighting can have any time from 1970 to now; with no `source` the folder is `unnamed`.
- *The tables.* `events` alone. A folder with `sightings` and no `relays` names its relays by the `url` of the sightings, each `dormant`. A folder with `relays` and no `state` in it is the same.
- *The columns* of a Parquet file, by name, whatever the width of a number: `events` has `id`, `pubkey`, `kind`, `created_at`, `tags`, `content` and `sig`, and may have `level` (else `full`) and `received_bytes`, which a row below `full` must have; `sightings` has `id`, `created_at`, `kind`, `url`, `method`, `access` and `first_seen`. A column that an import does not read can be there.

Before a number is taken, the folder is proven: each path is a path below the folder, once, and no link; each file has its bytes and its SHA-256; the engine reads the footer of each Parquet file, and it has the columns, values of their kind, the rows of its entry, and at most 1 GB before compression; and each of its pages can be unpacked ([#parquet-pages](#parquet-pages)). Else exit 2 with the file and what is wrong with it. A value that does not fit its column in the record is wrong; it is never cut to fit.

<a id="parquet-pages"></a>*The pages of a Parquet file.* ClickHouse 26.8 unpacks a page packed with zstd or brotli in a loop that ends when it has the bytes that the header of the page names. When the page has fewer, one wrong byte is enough, the loop never ends: it holds a core until the server starts again, and neither `KILL QUERY`, `max_execution_time` nor a setting of its reader ends it (measured on 26.8.73.10; for snappy, lz4, gzip and no compression the reader gives an error at once). So an import unpacks each zstd page itself before the server gets the file, and holds none: a page is one frame of exactly the size that its header names. It takes the places of the pages from the footer, as the server does, and the server gets `input_format_parquet_use_offset_index = 0`, so no index gives it another place. What the format allows and the two could read in two ways is refused: a data page that does not follow its dictionary, a field out of order, a number with more bits than its type, a list that names another type for its elements than the format has (the server reads them as the format says), an encrypted column, and row groups whose rows are not together those of the file: the server takes memory by the rows that a group names, past the limit of the statement, and a file of 4 KB ended one with 4 GB in 3 s (measured). The server gets the bytes that were proven: a file whose SHA-256 is another one when its turn comes stops the import before its last bytes go. A file with brotli is refused in words, for nothing here can unpack it. The cost: 0.8 s of one core and 10 MB of memory per GB of rows (measured). Tests: `pages::pages_of_each_writer`, `pages::pages_as_the_engine_goes`, `pages::lists_as_the_engine_reads_them`, `pages::lists_of_a_writer_of_its_own`, `import::no_file_holds_a_core`, `import::a_file_that_changes_under_the_import`, the fuzz target `parquet_pages`.

*Rows that are left out* have one reason each, counted in the report (`events.rejected_by`, `sightings.left_out_by`) and on the screen. Wrong in the row itself, and so in `rejects/<N>.jsonl` too: the reasons of [collect.md#verification](collect.md#verification) for an event; for a sighting `bad_field` (an `id`, a `created_at` or a `kind` that no event has), `unknown_method`, `unknown_access` and `bad_time`. Right, with nothing here to stand on: `refused_url`, `unlisted_url` (the folder has `relays`, and not this URL) and `no_event` (its event is not in the record: rejected, of a `skip` kind here, or not in the folder). The end is `✓` and exit 0 only when no row was wrong and, of each table with rows, one at least came in. A `skip` kind and an event over `max_event_size` are rules of this installation, no mistake of the folder: they are counted, and change no mark. Tests: `import::left_out_rows_say_why`, `import::a_parquet_file_from_a_stranger`, `import::smallest_foreign_folder`.

**The levels here.** The plan counts, before anything is written, the events that come with a content and would stand here without it, and those of a `skip` kind (`levels` of the report). So a person who imports an archive to keep its contents sees the wrong level before it costs them.

**The source.** The `imports` row names an export folder as `export:<name>`, from `source` of its manifest ([#export](#export)): `source.name`; when it is `null`, `source.npub`; when both are `null`, the word `unnamed`. The report of the run keeps the `source` object and `signed`: `true` when `MANIFEST.sig` verifies against `source.npub`, `false` when the folder has no signature; a signature that does not verify refuses the folder (exit 2). So every surface that says "imported" can say "declared by <name>". An import holds what the source saw, not what the source asked: its sessions stay in the folder, so inside the importing installation only presence can be compared, and "A saw it, B did not" needs the two folders side by side ([product.md#releases](product.md#releases), the later row of the recipe "two points of view").

<a id="import-pseudo-relay"></a>**The pseudo relay** of a source has network `import`, no host, and the state `dormant` for good. It is never connected and is no relay evidence: the relay statistics leave it out ([statistics.md#day-job](statistics.md#day-job)). It exists so that an imported event without any known relay still has a sighting: each event of a folder that neither this run nor collect has a sighting of, as those of an installation with provenance `off`, gets one on it at the start of the run, method `import`. The `<source>` of a folder is `source.name` when a URL can hold it (1 to 64 lower-case letters, digits, `.`, `_` and `-`), else its `npub`, else `unnamed`. A sighting of another import does not count: `prune --import` of that one removes it, and then nothing would say that this run brought the event too ([#prune-import-events](#prune-import-events)).

**Local and imported evidence.** An imported row never takes the key of a local row (`src` is in the key), so it never replaces a local `first_seen`. Imported sightings count as evidence that a relay had an event; their times never count as an arrival time on a relay here, nor as coverage ([#sightings](#sightings)). The body that an import brings is an arrival of the walk by arrival, at the time of its block ([api.md#arrival](api.md#arrival)). Test: an export of installation B, imported into A, changes no local `first_seen` of A, adds nothing to `delay_first` and `relay_lag`, and is removed again with one `src = N` delete.

An import waits for the disk twice in each block, after its bodies and at its end ([flow.md#one-sync](flow.md#one-sync)), and ends with a count check against the source. So an acknowledged block is on disk, and the checkpoint of a run is never ahead of its rows. Blocks run beside each other, each under its own number: with no sync, four streams loaded the test corpus in 32.0 min (measured). Where ClickHouse syncs each insert, one stream reached about 30,000 events per second (measured; one 1 M-row block makes about 270 parts). The import writes its batches to `batch` with `writer = 'import:<id>'`, so the statistics job knows when an insert day is closed ([statistics.md#day-job](statistics.md#day-job)).

**A block is an epoch.** A block of an import takes its number as every writer does ([flow.md#epoch-number](flow.md#epoch-number)). It writes the `by_arrival` rows of its body rows first, then the bodies, then, once these are on the disk, the sightings and the rows of the four other locators; one PostgreSQL transaction then writes its `batch` row and deletes its open number. The `by_arrival` insert is one part a block, about 11 MB at 1,000,000 rows (estimate, 11 B a row), where the bodies of such a block make about 270 parts. So an import writes beside a running collect, each acknowledges in its own time, and the walk by arrival gives the bodies of both in the order of their numbers ([api.md#arrival](api.md#arrival)). An id that is new to an open block and to an epoch of collect at the same time has a `by_arrival` row under both numbers, so the walk gives it twice. An event that the record already holds gets its sighting and no `by_arrival` row: it is no arrival. An import waits for nothing of collect: its `running` job row is committed before its first block, and from then on collect asks `events` too for each copy that the record does not know by its sightings ([collect.md#loose-months](collect.md#loose-months)). A block that was cut is read again from the source under a new number. Its first number is freed only after the run has stopped and its bodies are on the disk ([flow.md#doubt](flow.md#doubt)): by the run that goes on, after its wait ([#writer-stopped](#writer-stopped)), or by `maintain` under the job lock of the run. A body that the cut block stored has its `by_arrival` row under that first number. It can lack its rows in the four other locators, and the run that goes on writes none for a body that it finds stored. So the release writes them before it frees the number. It finds the bodies by their whole keys, which the transaction of the number writes into `open_body`: they are on the disk of PostgreSQL before the first row of the block goes out, and they go with the number. Why not the rows of `by_arrival`: they go to the same disk as the bodies, in one call that keeps no order, so a power cut can take them and leave the bodies; a rebuild gives the bodies other numbers while the block is open, and the window takes old weeks ([#arrival-window](#arrival-window)). Then nothing would name a body that lacks its rows, and nobody would say so. Cost: 74 B a body, 79 MB of WAL and 0.2 s for a block of 1,000,000 bodies, and 20 MB and 0.04 s for 250,000, whose block takes 7 s (measured with no sync); they are sent before the lock of the numbers is taken, so no other writer waits for them. Keys that are not whole are an error, and the number stays open. A block that was cut before its bodies names some that nobody stored, so a key is done when `events` has no body of it, or when the body has its rows in the locators, counted as at the end of a cut epoch ([#unclean-stop](#unclean-stop)), and one in `by_arrival` under the number; else the number stays open, and the log names the table. The line of the release says how many bodies the block has and how many are stored. The release goes on in slices of at most 10,000 bodies (start value), one month after the other, under the limits of a job. In `maintain` it runs beside the ticks, one release at a time, so no alert and no status row waits for a slow disk; one release writes at most 5 slices (start value), and a `migrate` or a stop waits for its end. It waits for no go-ahead of the governor, as each walk by arrival ends below the number until then. Until then a lookup that misses one of them answers "index incomplete" (tests `import_writer::cut_block_gets_its_locators`, `import_writer::a_cut_block_is_released_in_slices_of_its_keys`, `import_writer::a_cut_block_is_whole_whatever_the_parts`, `import_writer::a_block_whose_keys_are_not_whole_keeps_its_number_open`, `import_writer::a_cut_block_is_whole_after_its_arrivals_are_lost`, `import_writer::cut_block_reads_the_tags_of_its_own_bodies`, `import_writer::a_block_whose_locator_lacks_a_row_keeps_its_number`, `import_writer::a_block_with_no_stored_body_is_released`, `import_writer::a_slice_of_tags_that_does_not_fit_is_cut`, `a_release_that_waits_holds_no_tick`, `import::second_ctrl_c_keeps_the_locators`).

**The run.** A file of a folder is one block: every `events` file, then every `requests` file, then every `sightings` file, then the events that no sighting names. A block of a JSONL file is at most 250,000 lines or 64 MiB. The checkpoint of a block, in the `job` row, holds the source, the place after the block and the counts so far, so a run that goes on reads no whole block again. A run that a prune of another import set back reads its source from the start, with new counts ([#prune-import](#prune-import)). The counts of a run that goes on from its checkpoint are those of a run with no stop, but for a block that was cut off after its bodies were stored (a second Ctrl-C, an error, a kill): the run that goes on counts these bodies as known. The `imports` row is there from the start, with `ended` 1970-01-01 and no counts, so a sighting always names its source; the row of the end takes its place.

<a id="import-meta-kinds"></a>**The kinds at `meta`.** An event stored at `meta` keeps no tags but `d` and `expiration`, so an answer over the tags of its kind is not known while the record can hold one ([api.md#res-event](api.md#res-event)). The levels of `config_log` do not say it of an import: a folder brings rows at its own levels, and a dump comes in at the level of the file of today, which `config_log` has only after a start of collect. So `imports.meta_kinds` names the kinds of which the run stored an event at `meta`:

- *Before the events.* A block adds its kinds to the row before it writes, so neither a stop between two blocks nor an answer beside the import meets such an event with no name. An event that the record holds already is not stored again, so it names nothing.
- *For good.* A run that goes on, its end and `--again` keep the names that are there. An import of the same kind at `full` takes none away: it need not bring the same events.
- *Not known.* The column has the default `[NULL]`: a `NULL` in the list says that the kinds of the run are not known, as in a row from before the column, and stands for every kind.
- *After `prune --import N`.* An event that another source has too stays, at `meta` as well ([#prune-import-events](#prune-import-events)), and the `imports` row goes. So at its end the prune looks for events at `meta` of the kinds that run N and the last prune of an import name, and its `prune_log` row names those that have one (`meta`), before the `imports` row goes. The last such row counts: with no name left the values are known again. The marks wait for one thing more: `deletion` lacks the tags that another import gave to a stored request of kind 5 or 62, as the row keeps its insert day. So the `prune_log` row names under `unread` those of the two kinds that `meta` names no more. While the newest rebuild of `deletion`, the one that the prune queues or a later one, waits, runs or has failed, a mark by these kinds is known only where a request is found, and then it is `true`. The document of one event looks in the record itself ([api.md#res-event](api.md#res-event)), so it finds such a request before that rebuild; an item of a list does not.
- *A prune to `meta`.* `prune --kinds 7 --to meta` takes the tags in the same way, whatever `config_log` says: its `prune_log` row names the kind. The row of the marked events stands for no kind: what their tags said is gone with them, as when a prune removes an event, and each value is of the events whose tags are stored.
- *Known again.* A refetch of the kind that started after the end of each of these, of the import run by its `job` row, and that left no event at `meta` but the lowered ones ([collect.md#refetch](collect.md#refetch)). While an import that names the kind runs or stands stopped, or a prune to `meta` has not ended, no refetch counts.

Tests: `import::meta_kinds_before_rows`, `presence::import_at_meta`, `presence::import_at_meta_removed_month`, `presence::import_at_meta_pruned`, `presence::a_raised_request_after_the_prune`, `presence::a_kind_pruned_to_meta`, `presence::an_answer_beside_an_import`, `kinds_with_no_tags`, `known_again_after_a_refetch`.

Release: v0.4 (export folders, JSONL dumps, removal of one import run with `prune --import <N>`)

<a id="export"></a>
## Export format

`bigbrotr export` writes Parquet or JSONL on demand ([cli.md#export](cli.md#export)). There is no continuous export. Backup is a separate command with native engine backups ([deploy.md#backup](deploy.md#backup)).

```
<target>/
  README.md  MANIFEST.json  MANIFEST.sig  SHA256SUMS  SCHEMA.md  views.sql   # views.sql: the bb.* views in DuckDB form
  relays/part-0000.parquet
  stats/kind_day/part-0000.parquet …                 # one folder per statistics view of a per-period table, at the cut
  sessions/part-0000.parquet …                       # transitions, retention, samples, checks, docs the same way; from v0.10 follows, rank, rank_runs
  events/month=2026-09/part-0000.parquet …
  requests/part-0000.parquet …                       # the deletion and vanish requests that the marks rest on and the filter leaves out
  sightings/month=2026-09/part-0000.parquet …
  follows/part-0000.parquet …  follow_span/part-0000.parquet …   # v0.10: the edge tables
  rank/part-0000.parquet …  rank_runs/part-0000.parquet         # v0.10
```

```json
{
  "format": "bigbrotr.export/1",
  "created_ms": 1796815207000,
  "software": { "version": "0.4.0", "commit": "3f9c2ab", "clickhouse": "26.8.59.11" },
  "source": { "name": "observatory", "npub": "npub16277…af3ram", "vantage": "u0", "networks": ["clearnet"] },
  "coverage": { "sessions": { "ok": 1998211, "other": 115693 }, "months": ["2026-06", "2026-11"] },
  "schema": 8,
  "access_mode": "private",
  "licence": null,
  "cite": "observatory (npub16277…af3ram) · bigbrotr 0.4.0 · export kinds 1, 7 · created_at 2026-11-01..2026-11-30 · as of insert day 2026-12-08 · map 14 · config e67d23e7820c",
  "cut": { "as_of": "2026-12-08", "canon": 14, "imports": [], "after": null, "base_sha256": null },
  "filter": { "kinds": [1, 7], "since": 1793491200, "until": 1796083199, "relay": null },
  "collect": [ { "from_ms": 1780388050000, "to_ms": null, "config_hash": "e67d23e7820c", "provenance": "all",
                 "levels": { "default": "skip", "1": "full", "7": "lean" } } ],
  "left_out": { "secret_paths": 0 },
  "removed": [ { "gone": "events", "by": "month", "months": ["2026-06"], "kinds": null, "before": null, "to": null,
                 "last_ms": 1794900000000 },
               { "gone": "content", "by": "kind", "months": null, "kinds": [7], "before": null, "to": "lean",
                 "last_ms": 1795000000000 } ],
  "evidence": null,
  "tables": { "events": { "rows": 149369213, "files": 668,
                          "columns": [ { "name": "id", "type": "VARCHAR", "meaning": "Event id, lower-case hex." },
                                       { "name": "insert_day", "type": "DATE", "meaning": "The UTC day the row entered the installation that made the folder." } ] },
              "requests": { "rows": 402, "files": 3, "columns": [ … ] },
              "sightings": { "rows": 1446000000, "files": 2155, "columns": [ … ] },
              "sessions": { "rows": 2113904, "files": 5, "columns": [ … ] }, "relays": { "rows": 21604, "files": 1, "columns": [ … ] } },
  "files": [ { "path": "events/month=2026-11/part-0000.parquet", "bytes": 43021876, "rows": 227314,
               "created_at": [1793491203, 1796083186], "sha256": "e3a7f1…90c2" } ]
}
```

Rules:

- The manifest is written last: if it is there, the export is complete. `export` refuses a target that exists and is not empty (exit 2, it names the folder): old part files would be read by the globs of `views.sql`, and `sha256sum -c SHA256SUMS` checks only the listed files. Of two exports to one target one alone writes: the other is refused in the same way, also when it started first. A stop or a full disk leaves a folder with no `MANIFEST.json`: delete it and run again. A folder that is still written has none either, so a refusal never says to delete it.
- <a id="export-prune"></a>**A prune beside an export.** Neither waits for the other, and no folder with a manifest holds a part of what an action removed. The row of an action is in `prune_log` before its first change of the record, and `done` after its last one ([#prune-restart](#prune-restart)). `export` reads `prune_log` at its plan, before the first row, and again after each file and at the end of each table. An action that has not ended at the plan (it runs, it stopped in the middle, or its row waits) is exit 1 with its name, and no folder is made. The text says what ends it: a start of maintain for one that stopped; one that waits goes on only with what it waits for, which the same prune, run again, names ([#prune-restart](#prune-restart)). An action that began after the plan is exit 1 with its name, and no manifest. The last look is after the last row is read, also after the count of the events that a JSONL folder leaves out and after `removed` and `evidence` of the manifest, so an action that begins later takes nothing from the folder. Every action counts, also one outside the filter: a mark can rest on a request of any month, and `samples` go by the month of `asked_at`. One does not count: the lowering of marked events ([#marked-level](#marked-level)): every event keeps its row, and no request is lowered. A prune of `samples` months alone writes no row: when a file has other rows than its plan, the export stops too. A prune that is refused before its row, and a compaction, take nothing from the folder. Tests: `export::a_month_goes_while_it_runs`, `export::a_prune_has_not_ended`, `export::a_prune_waits`, `export::a_prune_takes_nothing`, `export::a_month_outside_the_filter`, `export::a_month_goes_after_the_last_line`.
- Each record table that a view of `views.sql` reads is exported, so every DuckDB view answers over the folder: `transitions` and `retention` (v0.5) for `bb.transition` and `bb.retention`. A change is in the folder by the `created_at` and the kind of its event, a horizon when its window `[t_from, t_min)` meets the filter; the filter on kinds takes no horizon out. Both, and `sessions`, count to the cut by the insert day of the session ([#session-day](#session-day)). Each column of a record table is in its file, or a test names it as left out (`format::no_column_is_left_out_in_silence`).
- `sessions` holds the closed sessions whose window overlaps the filter. The window of a history session is the one that it covered, `[t_from, t_to)`; when it covered nothing, the one that it asked, the `since` and `until` of its `filter` ([#sessions](#sessions)): so the folder of a month says which relay refused that month. The window of a live session is its arrival window. The filter on kinds takes no session out.
- Columns are as in the `bb.*` views, with their names and types ([#views](#views), "Names and types"): ids in hex, `level`, `content` NULL unless `full`, `received_bytes`, `insert_day` as a `DATE`, and the marks `deletion_requested`, `expired`, `vanish_requested`, each true at the cut of the folder. Three exceptions keep an export importable without loss: `events` files also hold `sig` (lower-case hex; zeros at `meta`); `sightings` files hold one row per registry URL, with `url` (the URL that produced the row, as in the record) beside `relay` (its canonical relay), `method`, `access` and `import_id`; the `relays` file holds `state`, `alias_of` and `relay`, so the alias decisions travel with the rows ([#import](#import)).
- **The cut.** The manifest names its cut in the words of every statistics document ([api.md#cut](api.md#cut)): `cut.as_of`, the last insert day that the files hold, a date; `canon`, the relay map version that the relay URLs follow; `imports`, the import runs whose rows are in the files. The cut is the last insert day that is closed and whose statistics job has ended (`complete_to`), never the current day: a row that enters later on the day of the export is in no file of this folder and in the folder of the next `--after`, so no row falls between two folders. With no such day (an installation on its first day, or one whose statistics job has ended no day yet) `export` exits 2, names the first insert day that can be exported and from when (`no insert day can be exported yet: the first, 2026-12-09, is counted from 2026-12-10 00:30 UTC on`), and leaves no folder. The plan of the command counts the rows that entered after the cut and are in no folder, in one line of its `plan` block: `cut insert day 2026-12-08 · 1,204,331 rows entered after it and are in no folder · export --after this manifest once 2026-12-09 is closed`; so an operator who exports, imports elsewhere and deletes the installation is told what the folder does not hold. A mark is true at the cut: by the requests that entered up to `cut.as_of`, and for `expired` at the last second of that day. For a folder written with `--after`, `cut.after` is the `as_of` of the manifest that was given and `cut.base_sha256` the SHA-256 of that manifest, else both are `null`. This is the one example of `MANIFEST.json`; [api.md#export](api.md#export) links it.
- One form for a time: an instant is `*_ms` (`created_ms`, `from_ms`, `to_ms`), a day is a date. `filter` is the filter of the query core ([api.md#time-values](api.md#time-values)): `since` and `until` are `created_at` seconds and `until` includes its end. `schema` is the number of the last applied ClickHouse migration, the key that a cut has.
- **From where the source observed, and how much.** `source` holds the two keys of `cut.source` ([api.md#cut](api.md#cut)): `name`, which is `[identity] name` and `null` when the operator set none (the name of the install folder never leaves the machine), and `npub`, the public part of the identity key, the installation's one name on the network ([census.md#keys](census.md#keys)); it is the identity key also when `[census.publish] key_file` signs the NIP-66 events. `export` takes it from the key file that signs the manifest, never from `.env`, so a signature always verifies against the `npub` beside it; with no key file it is `null` and there is no signature. Without `source` two folders of two installations look the same, and an import cannot say whose evidence it holds. Beside them: `vantage` (the 2-character cell of [nip66.md#announcement](nip66.md#announcement) of the newest census round that ended up to `cut.as_of`, so two exports of one cut agree; `null` when it is unknown or turned off) and `networks` (the networks that collect reads). A folder holds nothing else of `rounds`, as none of its views reads it, so not `clock_offset_s` either: the arrival times are those of the clock of the source, also in a time when that was wrong ([census.md#clock](census.md#clock)). `coverage` counts the `sessions` rows of the folder, `ok` and every other status together, and names the first and the last `created_at` month that an `ok` session covers (a live session covers its arrival window); `months` is `null` when no `ok` session covers a time. So a reader sees at once whether the folder can answer "not seen", or only "seen", and from which point of view.
- The manifest is signed when the identity key file exists (`init` makes it from v0.3): `MANIFEST.sig` holds one line, the BIP-340 signature in hex, by the identity key, of the SHA-256 of the bytes of `MANIFEST.json`, made with 32 zero bytes as the auxiliary data of BIP-340, so one manifest has one signature. A reader checks it against `source.npub`, the key that also signs the NIP-66 events of the installation. No option turns it on or off. A signature says who made the folder and that no byte of it changed since. It does not say that a relay ever served an event, or when: that is the word of the installation, and the `README.md` and the guide say so.
- **The manifest describes a dataset.** `cite` is the line to quote: the source, the software, the filter, the cut, the relay map and the configuration hash. `licence` is one SPDX word for the observations of the installation that made the folder (its sightings, sessions and checks), from `[identity] licence`; `null` when the operator stated none. The events belong to their authors, and the `README.md` of the folder says so. `tables.<table>.columns` lists every column of the files of a table with its Parquet type and its meaning, the text of the column comment: the data dictionary for a program, as `SCHEMA.md` is for a person.
- **`README.md`** is generated from the manifest: what the folder is; who made it; the cut and the filter; how to open it (`duckdb -init views.sql` in the folder, then three queries that run); the limits (one point of view, the levels of the kinds, the coverage of the months; for a folder of `--after`, the two limits of a delta below); how to cite it. It names no path of the machine that wrote it, and no time of the export, so two exports of one cut have the same one.
- **`export --public`** writes a folder that may leave the machine. The URL of a relay with `secret_path` is written with the path replaced by `/…` in every file that names it: the `relays` file, the sightings, the sessions, the statistics files, and also `MANIFEST.json` (`filter.relay`, `cite`) and `README.md`, which `--relay <URL with a secret path>` would fill. Two secret paths of one host read as one relay: `bb.relay` has one row for them, and a file of `stats/` one row for a key, with the sum of their counts. A row of a replaced URL says its own canonical relay, because an alias of another relay can have the same `/…` URL. What a relay wrote in its own words can name such a path too, its own or that of another host, whole or in part. So the texts of relays, `reason_text`, `retry_after`, `cf_mitigated`, `via` and `server` in `checks`, and `software` and `version` in `relays`, are `NULL` for a host that has a relay with a secret path, and, when the registry has such a relay, for any host whose text has a run of 20 or more letters, digits, `-` and `_`, the length of the shortest secret of rule R11 ([census.md#url-rules](census.md#url-rules)); `reason`, the word of our own list, stays, and the `README.md` of a public folder says it. Nothing else differs from the complete folder: every event is written as it is stored, at its level, with its content and with its marks as facts, as a reader with no token gets the record in `public` mode; so an event that names such a URL in its own signed text keeps it, and the `README.md` says so. The manifest says `"access_mode": "public"`, and `left_out.secret_paths` counts the relay URLs whose path was replaced: those of the `relays` file and those of `stats/`. Without the flag the folder is the complete copy (`"access_mode": "private"`), the form that a move between two installations needs: `left_out.secret_paths` is 0, and the plan of the command names what a public folder would replace, in one line of its `plan` block: `holds 3 relay URLs with a secret path · --public replaces their paths`. The plan of `--dry-run` has the same two facts as `access_mode` and `secret_paths`. No line on the screen shows a secret path, also with `--relay` and in both forms: a printed command has `/…` in its place, which `--relay` refuses with the reason. The plan of an `--after` whose base has the other `access_mode` says that a relay with a secret path reads as two over both folders. Test `export::public_leaves_out`: a public export of a fixture with two secret paths of one host holds neither path as text in any file, also where relays named it in the texts of their checks and of their NIP-11 documents, `left_out.secret_paths` is 2, and every other row, a deleted event with its content and its mark among them, equals the complete export.
- **`stats/`** holds one folder of Parquet files per statistics view of a per-period table at the cut of the folder (`delay_first`, `kind_day`, `relay_day`, `relay_first`, `relay_kind_month`, `relay_lag`, `relay_removal_month`, `replication`, `restricted_served`), with the columns of the view ([#views](#views)) and the key `stats/<view>` in `tables` of the manifest, Parquet in a JSONL folder too, for the whole installation and not for the filter of the folder: megabytes, where the record is gigabytes (measured on the test corpus: `kind_day` 7.4 MB, `replication` 6.0 MB, `relay_kind_month` 68 MB, `relay_day` 151 MB; 232 MB together, where the record is 111 GB as Parquet). A table that keeps only its last state (`overlap` and the other tables of [api.md#cut](api.md#cut), "Where it is not") is not written: it is not at the cut, and a second export of one cut would have other bytes. The entity tables (`author_kind`, `author_relay`, `current`, `follows`: more than 1 GB each on the test corpus) are not written: `views.sql` computes them from the events of the folder. `views.sql` reads the files under the names of the views; over several folders it reads the statistics files of the folder with the newest `cut.as_of` only, so no count is added twice. A table is at the cut also when the job has gone on to later days: the files take the rows up to the cut, and the denominators of `replication` are those of the cut ([statistics.md#coverage](statistics.md#coverage)). A rebuild puts a new table in place and writes no row of `prune_log`, so `export` looks at the `epoch` of each of these tables, and of the two that their denominators read (`coverage_month`, `relay_span`), at its plan and after the last file of `stats/`, which it writes first: a rebuild that runs at the plan, or begins before that file, is exit 1. A table whose last step has failed holds the days before it, so the cut is in it too. `import` reads none of these files: the importing installation computes its own. Tests: `export::stats_files_equal_views`, `export::a_rebuild_while_it_runs`.
- **A folder and its deltas are read as one.** `views.sql` reads the folders of the DuckDB variable `folders` (the default is its own folder): `SET VARIABLE folders = ['../2026-11', '.'];`, before or after `.read views.sql`, because each read of a view looks at the list again. A folder in the list twice counts once; one that the list names in two ways (`../base` and `../new/../base`) is an error where its rows would count twice. Over a folder with no manifest, with one that is cut off or of another format, the views give an error. Over several folders each view gives one row per key, as the view of the instance does: an event once, as the newest folder has it, with its first `insert_day`; a sighting with its first time, under the relay that the newest folder says for its `url`, because the relay map can change between two cuts; a relay URL with its state in the newest folder that has it. A mark is true when a row of the event has it, or when a kind 5 or kind 62 event of the folders makes it so; `expired` also when the `expiration` tag of the row is at or before the last second of the newest `cut.as_of`. Two limits, which the `README.md` of a folder of `--after` says: a body that became richer after the first cut keeps its first insert day and so is not in a delta (a full export has it); and a folder whose filter has no kind 5 and 62 cannot show a deletion or vanish request made after its cut (the plan of such an export names the two kinds to add). Test `export::delta_reads_as_one`: an export at noon, then new rows on the same day and on the next (one an old event that arrives late, one a deletion request of an event of the first folder), then `--after` the first manifest once the next day is closed; `bb.event` and `bb.sighting` over both folders in DuckDB hold every row once and equal the same views of the instance at the second cut, marks included.
- JSONL holds only `full` rows, because only they verify as Nostr events. `lean` and `meta` rows go only to Parquet. The command prints how many rows it left out and why. A JSONL folder has the tree of a Parquet folder (`events/month=…/part-0000.jsonl.zst`, `sightings/month=…/part-0000.jsonl.zst`), and a line of a sightings file is `{"id", "url", "relay", "method", "access", "import_id", "first_seen_ms"}`: the registry URL beside its canonical relay, as in a Parquet row, so an alias is not lost. The other tables are Parquet files in both forms. A line has no level, insert day and marks: the views give the level `full`, and `NULL` for the others.
- One checksum: the SHA-256 of each file, in the manifest and in `SHA256SUMS`, which lists every data file: every file but `MANIFEST.json`, `MANIFEST.sig` and itself.
- `--after <manifest>` exports the rows whose insert day is after the cut of that manifest and at or before the new cut: a delta that also holds old events that arrived later.
- `collect` lists the configuration periods from `config_log`, so a missing kind at `skip` is not read as absent.
- <a id="export-removed"></a>**What went on purpose.** `removed` lists what `prune` and `keep` took from the rows of the filter, from `prune_log`: without it a month that is not there reads as a month in which the relays had nothing. An entry stands for all actions of one form, with the time of the newest (`last_ms`): `gone` says what went (`events`, with their sightings; `sightings`, whose events stay; `content`, lowered to the level `to`), and `by` what named the rows (`month` with `months`, `kind` with `kinds` and `before`, `author`, `id`, `import`, `mark`). An author and an event that a person had removed are not named. A month or a kind outside the filter is not listed. `[]`: nothing went. The `README.md` says it in one line of its limits, and the plan in its line `removed`. Tests: `export::a_pruned_month_says_removed`, `removals_of_a_filter`.
- <a id="export-requests"></a>**The requests of the marks.** A mark `deletion_requested` or `vanish_requested` rests on a stored request of kind 5 or 62, and the request can be of another month or kind than the filter. The table `requests` holds the requests that name an event of the folder, by its id or by its address (the `a` tag), or whose author asks for all events up to a time, and that `events` does not hold; its columns are those of `events`. So the importing installation computes the same marks: without them an import lost the mark of each event whose request was elsewhere (measured on a fixture: `export::requests_of_its_marks`). `views.sql` reads the two tables as one. The requests are gathered in the engine on its disk, file by file, so their memory does not follow from the size of a month. The plan says how many there are, not how large they are.
- <a id="export-evidence"></a>**Own and imported.** `evidence` is `null` when no row of an import is in the folder. Else it counts apart what this installation saw itself (`own`: its sightings, and the events that they name) and what came with an import (`imported`: those sightings, and the events that no own sighting names), and names each import with its source (`sources`). The `README.md` says it in the line `Seen by`. An event that both have is `own`: this installation saw it. Test `export::readme_counts_imported_apart`.
- `level`, `method` and `access` are written as text, not as enum numbers. The schema number is only in `MANIFEST.json`: the Parquet files carry no custom metadata (the ClickHouse writer has no setting for it).
- **One file, one row group.** ClickHouse writes the Parquet files with its default formats (ZSTD level 3, strings as UTF-8, `FixedString` as `FIXED_LEN_BYTE_ARRAY`) and one row group in each file: both limits of a row group are set above every file (`output_format_parquet_row_group_size = 1000000000`, `output_format_parquet_row_group_size_bytes = 1099511627776`). A file of any table, in both formats, `stats/` and the graph tables included, holds about 128 MiB before compression: it ends where the bytes of the rows, added up in the order of the key (a key that is not unique, as in `checks`, is ended by a hash of the row), pass a multiple of 128 MiB. A row counts for at least 135 bytes, so a file has at most 1 M rows. The cut follows from the rows alone. With `--relay` the events of a month come in spans of `created_at` that hold 500,000 ids of the relay each, and a span ends its last file: the ids of the relay are a set in memory, which does not spill to disk, and with the month of a relay of 10 M events the read failed (measured). No statement of an export takes more memory than a job has on the smallest machine ([flow.md#jobs-limits](flow.md#jobs-limits)): 0.80 GB, where a file of 128 MiB took at most 0.60 GB and a file of 512 MiB failed (measured). The memory of a statement follows from its file, not from the size of the record: the ids, the addresses and the authors of a file of `events` select the deletion and vanish requests that its marks read, and equal rows of `checks` are dropped in the order of the key, inside a step. The two partitions for the times before 2020 and from 2040 on ([#conventions](#conventions)) are the folders `month=1970-01` and `month=2040-01`. A table with no row has one file with no row, in the folder of the table, so each view reads. `import` refuses invalid UTF-8 as intake does ([collect.md#verification](collect.md#verification)): DuckDB refuses such a file.
- **Equal bytes.** Two exports of the same filter and cut have equal data files, byte for byte, when the rows are the same and one version of BigBrotr and one of ClickHouse wrote both; `software` names the two. The parts of the tables, the threads, the block size, the memory and a sort on disk change nothing, because the engine joins the blocks of a row group before it encodes a column (measured on amd64). Another ClickHouse version writes other bytes, a patch release too: each Parquet file names the version that wrote it. A row that changed since (a richer body, a prune) changes its file and can move the cuts after it in its month. Export then import gives the same rows, `sig` included (exit test).
- <a id="graph-files"></a>**Graph tables (v0.10).** `follows` (`followed`, `follower`: one row per current follow) and `follow_span` (every column of `bb.follow_span`: one row per edge and unbroken span of lists that name it, plus one row per list with `followed` NULL) are written in full with every export that has no filter and that the installation can fill, keys as 64 lowercase hex, so graph tools read them with no join ([statistics.md#list-span](statistics.md#list-span)). With `[rank] seeds` and a converged run up to the cut whose keys are kept (`rank` holds those of the two newest runs), the folder also has `rank` (the columns of `bb.rank` up to its `run`: the keys of the newest such run, by position) and `rank_runs` (the columns of `bb.rank_runs`: every run up to the cut, whose row says whose opinion the rank is). All four are of the whole installation in both formats, so a folder with a filter (`--kinds`, `--since`, `--until`, `--month`, `--relay`) has none of them, unless `--graph` asks for them: they were 3.4 of the 4.2 GB of one week of notes of an installation (measured). Its plan says so, with their size and the flag (`without_graph_bytes`). A folder has none that its installation cannot fill: no `follows` where no kind 3 with its tags is stored, no `rank` with no seeds. A late list changes the spans of the days before it, so `list_span` has the edges of its last insert day alone: when that day is not the cut, because the statistics of the next day run or failed, or while the table is rebuilt, the folder has the record and no edges, and the plan says which it is; when the table changes while its files are written, the export stops, as for a rebuild of a table of `stats/`. `follow_span` has about 53 M rows for the test corpus (estimate). `--after` exports the whole tables again. `import` reads none of them, so a folder without them gives the same record: derived tables are computed again by the importing installation ([api.md#export](api.md#export)). It names each table with a row that it did not take, in `not_read` and on its screen ([cli.md#import](cli.md#import)).

Release: v0.4; the graph tables v0.10

<a id="migrations"></a>
## Migrations

| Rule | Text |
|---|---|
| Files | `migrations/clickhouse/0001_record.sql` and `migrations/postgres/0001_record.sql` hold the tables ([#fold](#fold)), but for those of ClickHouse that maintain can count again, which `migrations/clickhouse/statistics.sql` holds ([#statistics-file](#statistics-file)). `migrations/clickhouse/views.sql` holds what keeps no row in ClickHouse ([#views-file](#views-file)). Until the tag `1.0.0` they are the only files. From that tag a change of the tables of `0001_record.sql` is a new file `NNNN_<name>.sql` after them, numbered, forward only; `statistics.sql` and `views.sql` are edited in place also then. |
| Changes | Until the tag `1.0.0` a schema change edits `0001_record.sql` of its engine in place, or `statistics.sql` or `views.sql`, in the same pull request as every consumer: the DDL of this specification, `SCHEMA.md`, the code and the tests. It adds no other file and no statement for an earlier state of the schema: no `ALTER TABLE`, no `DROP`, no `RENAME` ([#fold](#fold)). From that tag a merged file of tables is never edited: a change is a new file, which takes the next free number of its engine when its pull request merges and is named by what it holds (`NNNN_<name>`). No issue and no specification sentence fixes a number in advance. The numbers in the example outputs of [cli.md](cli.md#migrate) show the form only. |
| Ledger | Each engine has a table `schema_migrations`, one row per applied file: `version` the number of the file, `name` its name part (`record` for `0001_record.sql`), `sha256` its fingerprint ([#fingerprint](#fingerprint)), which a role compares, `applied` the time. DDL below. |
| Who applies | `bigbrotr migrate`, once, before the roles start ([deploy.md#upgrade](deploy.md#upgrade)). A role refuses a schema newer than the one it knows and a ledger whose hashes differ from its own files. So a database that other statements of `0001_record.sql` made is refused, with the message that names the rebuild ([#earlier-database](#earlier-database)). One with another `statistics.sql` or `views.sql` waits for `migrate`, which runs that file. |
| Run again | A PostgreSQL file and its ledger row commit in one transaction. ClickHouse has no transaction: `migrate` runs the statements of a file one by one and writes the ledger row after the last, so a run that stopped half way (a restart, a lost connection, a full disk) leaves no row, and the next run applies the whole file again. Before the first statement of a file `migrate` writes its name and its fingerprint as the comment of the ledger table, the mark `applying 0001_record <sha256>`, and takes the mark away after the ledger row. So only the same file goes on: a mark with another fingerprint, or tables with neither a ledger row nor a mark, is a database that another content of the file left half built, and `migrate` and every role refuse it with the rebuild message ([#earlier-database](#earlier-database)); `CREATE TABLE IF NOT EXISTS` would keep its tables as they are. So each ClickHouse statement is safe to run again after the statements before it ran: `CREATE TABLE IF NOT EXISTS` and `CREATE MATERIALIZED VIEW IF NOT EXISTS`, which `migrate` sends as `CREATE OR REPLACE TABLE` for a table of `statistics.sql` that changed; in `views.sql` `CREATE OR REPLACE VIEW`, `CREATE OR REPLACE DICTIONARY`, `GRANT`, a `REVOKE` of one privilege on one table after the wider `GRANT` on its database, and the forms of the objects of the whole server ([#global-objects](#global-objects)); in a file added after the tag `1.0.0` also `ALTER TABLE … ADD COLUMN IF NOT EXISTS` and `DROP … IF EXISTS`. The test `migrate::stopped_file_finishes` stops every file after each of its statements and runs the statements before the stop again: the schema stays as the stop left it, so the rest is the run that never stopped. After the first, the middle and the last statement, with the mark, it runs `migrate` itself; `migrate::half_built_by_another_file_is_refused` gives a database one table of another content, with no ledger row, with and without the mark of another fingerprint. |
| Search path only | A PostgreSQL file changes only objects of the search path: tables, indexes and their rows. Step 3 of `backup verify` runs every file again in a scratch schema of the live database, in one transaction that it rolls back ([deploy.md#backup-verify](deploy.md#backup-verify)). So a file takes no advisory lock: an advisory key belongs to the database, not to a schema, and the daily step would hold it on the live installation until its rollback. What depends on the state of the installation is a step of `migrate` after its files, as its user step: from v0.4 the clean-stop mark of a database where collect never ran ([#postgresql](#postgresql), "Clean stop"). The test `migrate::replay_takes_no_lock` runs every file as that step runs them and finds no advisory lock of its session. |
| Record tables before `1.0.0` | Everything may change: a type, a key, the meaning of a value, the physical layout. A change needs no migration path: it edits the `CREATE` of the table in `0001_record.sql`, because no data is kept and a database with other tables is made new ([#fold](#fold)). A change against a row of `DECISIONS.md` waits for the row that replaces it ([../../AGENTS.md](../../AGENTS.md)). |
| Record tables from `1.0.0` | Additive only: a new column with a default, a new value at the end of an `Enum8`, a new table. A change of a column type, a key, the meaning of a value or the physical layout (partition granularity, codecs, fsync settings) needs a `DECISIONS.md` row and a heavy migration that keeps every row ([#freeze](#freeze)). |
| Derived tables | A change of a table of the statistics edits its statement in `statistics.sql`, before the tag `1.0.0` and after it: `migrate` makes that table new, and maintain counts it and those made from it again ([#statistics-file](#statistics-file)). A change of what a table counts that leaves its statement as it is needs a rebuild ([statistics.md#rebuild](statistics.md#rebuild)). |
| Views, rights and limits | A change edits the statement in `views.sql`, before the tag `1.0.0` and after it, and keeps every row ([#views-file](#views-file)). |
| Heavy migration | One that rewrites a record table asks for `--confirm=<migration name>` and prints the estimate first. The first line of every file is `-- online` or `-- heavy`. Only a ClickHouse file is heavy: a PostgreSQL file holds coordination tables and runs in its one transaction while every role waits. A heavy file has one line `-- rewrite`: `migrate` applies the statements before it, which rewrite no part, and writes the ledger row; the statements after it are the rewrite. Each of them is an `ALTER` or an `OPTIMIZE` of one table and names the partition that it rewrites as `{partition:String}` (`ALTER TABLE tags MATERIALIZE COLUMN v IN PARTITION ID {partition:String};`), for which maintain writes the id of one partition after the other. `migrate --confirm=NNNN_<name>` queues the rewrite once, as the `job` row `migrate:clickhouse/NNNN_<name>` with `args` `{"engine", "version", "name"}` and state `queued`, which maintain runs ([cli.md#migrate](cli.md#migrate)); a second confirm adds no row. A heavy file in the ledger with no `job` row waits for consent. Until the tag `1.0.0` no file is heavy ([#fold](#fold)). |

```sql
CREATE TABLE bigbrotr.schema_migrations (    -- one row per applied file of migrations/clickhouse/
  version UInt32 CODEC(LZ4),                 -- the number NNNN of the file
  name    String CODEC(LZ4),                 -- the name part, without number and .sql: 'record' for 0001_record.sql
  sha256  FixedString(64) CODEC(LZ4),        -- the fingerprint of the file, lower-case hex
  applied DateTime64(3) CODEC(LZ4)
) ENGINE = MergeTree ORDER BY version
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1;

-- PostgreSQL
CREATE TABLE schema_migrations (            -- one row per applied file of migrations/postgres/
  version integer PRIMARY KEY,              -- the number NNNN of the file
  name    text NOT NULL,                    -- the name part, without number and .sql
  sha256  char(64) NOT NULL,                -- the fingerprint of the file, lower-case hex
  applied timestamptz NOT NULL
);
```

Both were loaded on ClickHouse 26.8.59.11 and PostgreSQL 18. A held-out script compares the ledger with the files by its own SQL: one row per file, `version` and `name` from the file name, `sha256` by the rule of [#fingerprint](#fingerprint), and no other row ([../EXIT.md#upgrades](../EXIT.md#upgrades)). `statistics.sql` and `views.sql` are not in this ledger.

Release: v0.1; one file of tables per engine and `views.sql` v0.2

<a id="fingerprint"></a>
### The fingerprint of a file of tables

`sha256` of `schema_migrations` tells one set of tables from another. White space, a comment and the `COMMENT` of a column make no other table, so the fingerprint leaves them out: a change of these empties no database. It is made from the bytes of the file. Read them from the first to the last; at each place take the first row that fits, then go on behind what it took:

| At this place | Take | Token |
|---|---|---|
| a blank, a tab, a form feed or a line end | that byte | none |
| `--` | the bytes up to the end of the line | none |
| `/*` | the bytes up to the next `*/`, with it | none |
| `COMMENT` in capitals, then white space, then a text in `'` | the word, the white space and the text | none |
| `'`, `"` or `` ` `` | a quoted text: up to the next quote of the same kind, with it. A backslash takes the byte behind it along. Two quotes of that kind side by side do not end the text | the text with its quotes, byte for byte |
| one of `A-Z`, `a-z`, `0-9`, `_` | the longest run of these bytes: a word | the word |
| any other byte | that byte | the byte |

The fingerprint is the SHA-256 of the tokens in their order with one blank between two of them, in lower-case hex. An example:

```sql
-- online: it's a comment; no text begins here
CREATE TABLE a (          -- the first one
  b String DEFAULT '-- it''s \' kept',
  `c  d` UInt8 COMMENT 'This is not; ''neither'' this.',  /* nor
                                                             this */
  e UInt8
);
```

Its tokens in one line are ``CREATE TABLE a ( b String DEFAULT '-- it''s \' kept' , `c  d` UInt8 , e UInt8 ) ;`` and its fingerprint is `203a867c9841f2c3bbd423c262e4bae5c75df35beecf5fc812e618aaf7f43072`.

- A text over more than one line counts with its line ends, as each byte between two quotes does.
- Only the form of ClickHouse goes away, the word `COMMENT` with its text right behind it. The text of a `COMMENT ON` of PostgreSQL would count, so no file has one.
- The rule reads a quoted text as ClickHouse does. PostgreSQL ends one at a quote behind a backslash, takes a text between dollars and lets a comment hold another one: there two files with other tables could have one fingerprint. So its file has no backslash, no `/*`, and `$$` only around the body of a function (`schema::no_trail`).
- An installation keeps the words that its tables were made with: a change of a `COMMENT` alone does not reach a table that is there. The words of the views are new with each other `views.sql`.

The tests `fingerprint::the_example_of_the_specification` (the text above), `fingerprint::only_what_makes_a_table_counts`, `fingerprint::the_engine_reads_the_tokens_as_the_file` (ClickHouse reads the tokens of each statement as the statement) and `views_file::a_sentence_is_no_other_table`.

<a id="views-file"></a>
### What keeps no row

`migrations/clickhouse/views.sql` makes all of ClickHouse that keeps no row: the views, the dictionary, the users with their rights and row policies, the settings profiles, the resource and the workloads. A change of it touches no stored row, so it empties no database: `migrate` runs the whole file on a database that has another one, and every row stays, before the tag `1.0.0` as after it. PostgreSQL has no such file, for its schema file makes tables only.

```sql
-- Made by `migrate` before the file runs, in the database of the record.
CREATE TABLE bigbrotr.schema_views (        -- the runs of views.sql; the newest row counts
  applied DateTime64(6) CODEC(LZ4),         -- later than each row before it, also when the clock was set back
  sha256  String CODEC(LZ4),                -- SHA-256 of the bytes of the file, lower-case hex; '' while the run is open
  names   Array(String) CODEC(LZ4)          -- what it made: each view, and each row policy as `<policy> ON <table>`
) ENGINE = MergeTree ORDER BY applied
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1;
```

A run on a database that has another `views.sql`, after the files of both engines and under the same lock:

1. It writes an open row, with the names of the row before and of the file. From here until step 4 each build finds that its views wait for `migrate`, the earlier one too, so a run that stopped half way needs nothing but `migrate` again.
2. It takes the rights of `collect`, `census`, `reader` and `reader_public` on the databases of the installation and on `system`, then drops the views and the row policies that the open row names and the file does not. Until step 3 gives the rights again, a read of these users is refused, so none reads a row in between that a policy hides. A right that a person gave one of these four users goes too; the rights of any other user stay. A view or a row policy that a person made is in no row, so it stays, and with it what that policy hides from a user of that person. In a database with another name than `bigbrotr`, which shares its server, the rights on `system` stay.
3. It runs the statements of the file one by one ([#global-objects](#global-objects)). None sets the password of a user that is there: this is the user step, from the secret files ([deploy.md#secrets](deploy.md#secrets)). So after a stop in the middle `status` still logs in as `reader`, and says what to do.
4. It writes the closed row.

Step 2 also runs with no row before: the rights can be those of a build that had no such ledger. A user whose file ClickHouse cannot read after a power loss is dropped there, and step 3 makes it again ([deploy.md#power-loss](deploy.md#power-loss)). The hash is of the bytes, so also another comment in `views.sql` runs it again: a run takes about 1 s, and one rule fewer can be wrong. A role compares the hash at its start, as it does the ledger: with another one, older or newer, it waits for `migrate`; `status` says `SchemaBehind` and `doctor` has the finding `schema.views`, both with the fix `bigbrotr migrate`. No backup is asked for before such a run, and a manifest names the files of the tables only, so a backup of a build with another `views.sql` is restored.

Tests: `views_file::another_file_keeps_every_row` (every row stays, a view, a right and a row policy go, the view and the row policy of a person stay, and the build before goes back the same way), `views_file::a_stop_in_the_middle_says_migrate`, `views_file::a_first_run_takes_what_was_there`, `views_file::a_clock_set_back_ends_the_wait`, `views_file::a_stop_leaves_the_password_of_reader`, `views_file::a_role_holds_the_views_off`, `status::views_of_another_build_say_migrate`, and `migrate::stopped_file_finishes`, which stops this file too.

<a id="statistics-file"></a>
### What is counted again

`migrations/clickhouse/statistics.sql` makes the tables that maintain can count again from the record ([statistics.md#rebuild](statistics.md#rebuild)) and the working tables of its jobs. No row of them is the only one, so a change of such a table empties that table and no other: `migrate` makes it new and maintain counts it again. The file is edited in place, before the tag `1.0.0` and after it.

**The mark.** The comment of each of these tables is `statistics.sql`, the name of the table and the fingerprint of the statement that made it ([#fingerprint](#fingerprint)), in which the list of the hidden kinds stands as the engine got it ([security.md#public-mode](security.md#public-mode)). A table with the mark of the file of this binary is current. `migrate` makes every other table of the file new, whatever the reason, and drops a table that the file does not name any more. The statement that makes a table writes its mark. A step puts its rows in place by a copy of the table (`CREATE TABLE … AS`), and the copy has the mark too. So no stop parts a table from its mark. A copy that a person made has another name than its mark says: no run changes it. An installation from before the marks has none, and its first `migrate` has every table counted again once.

A run on a database with a table that is not current, after the files of both engines, before `views.sql` and under the same lock:

1. It takes the job locks `prune`, `day_job` and `day_pass` and holds them to its end. A command that a person started holds no schema lock, only these: a `rebuild` would put a table of the build before in the place of the new one, and a `prune` would copy an empty table as the numbers of the month that it removes. While one of them runs, `migrate` is refused after 5 s, and nothing is changed ([deploy.md#by-hand](deploy.md#by-hand)).
2. It reads the marks, and refuses when the numbers of a removed month would be lost (below). It does this under the locks, because a `prune` can copy a month while the run waits for them.
3. One PostgreSQL transaction says what waits for a count, as a restore does ([deploy.md#restore](deploy.md#restore)): each table that is made new has the state `rebuilding`, no day, and a job `rebuild:<table>`. So has each table that is made from one of them, but it keeps its rows and its day until its own count ends. The state and the queued job of a table that goes are deleted. This is before step 4, so no empty table is ever `ok`. In a new database no table has a state, and nothing waits.
4. It makes the tables with `CREATE OR REPLACE TABLE`, which is whole or absent, and drops those that go, with the tables of their steps. Both pass the drop limits of the engine ([#drop-limits](#drop-limits)).

A run that stopped needs nothing but `migrate` again: the tables that it did not reach still have no mark of the file.

A `rebuild` or a `prune` that a person starts while `migrate` runs changes nothing beside it. The `prune` is refused at once, because another process holds its lock. The `rebuild` waits for the end of `migrate`. Each of the two compares the schema with its own under the lock, so a command of the build before is refused with `the schema is not the one of this binary` and exit 3; typed again, it runs in the new build (tests `rebuild::a_rebuild_that_waited_for_another_build_changes_nothing`, `prune::statistics::a_prune_beside_another_build_removes_nothing`).

`migrate` names the tables that are counted again, also with `--dry-run` ([cli.md#migrate](cli.md#migrate)). It asks for no backup before such a run. A role compares the marks at its start: with others, older or newer, it waits for `migrate`; `status` says `SchemaBehind` and `doctor` has the finding `schema.statistics`, both with the fix `bigbrotr migrate`.

**What bounds a run.** Its own statements read no row that a stranger wrote. It makes and drops empty and full tables whole, which costs files and no memory, and it reads one row of `prune_stats` for each table and removed month, whose number the operator decides. The count that follows is that of a rebuild, one table and one month at a time, with the cuts of [statistics.md#slice-cut](statistics.md#slice-cut): where a piece does not fit even so, that table stays `rebuilding`, `status` and its pages say so, the other tables end, and the next run of maintain begins its count again. `migrate` has ended long before.

**The numbers of a removed month.** The rows of [`prune_stats`](#prune-stats) are the only thing here that no count gives again, and each one is a row of its table as text. It fits a table with another key, codec or comment, and no table with other columns. So `migrate` refuses, with exit 2, a file that gives other columns to a table with such rows, or that has the table no more. It compares the columns of the table in the engine with those of the file, not the marks. The message names each table with its months (the first, the last and how many) and says that nothing was changed. Two ways go on: the release that ran before goes on with every number, or that release gives up those of these months (`bigbrotr rebuild <table> --drop-removed --confirm=<table>`, [cli.md#rebuild](cli.md#rebuild)) and the upgrade starts again. A way that keeps these rows is needed only from the release `1.0.0`.

A manifest names the columns of each table with rows in `prune_stats`, and a restore by a build that has others is refused ([deploy.md#restore](deploy.md#restore)). A backup of a build with other statistics and no such rows is restored, because a restore counts every one of these tables again.

<a id="fold"></a>
### One file of tables per engine

No installation has data to keep before the release `1.0.0`, so only the current schema counts ([README.md#no-trail](README.md#no-trail)). Until that tag, also between two `0.x` releases, the repository holds the tables of an engine as one file, and a schema change edits that file (the owner, 2026-12-21 and 2026-12-23).

- **The file.** `0001_record.sql` holds the `CREATE` statements of the tables of its engine in dependency order, with the materialized views that fill them and the rows that `migrate` writes. The tables of ClickHouse that maintain can count again are in `statistics.sql` ([#statistics-file](#statistics-file)), and what keeps no row there is in `views.sql` ([#views-file](#views-file)). It is `online`. It has no statement for an earlier state of the schema: no `ALTER TABLE`, no `DROP`, no `RENAME`, no statement that moves rows. A column, an index, a setting or a codec is inside its `CREATE`. The ledger of an installation has one row per engine.
- **A change.** One pull request in the lane `store-schema` edits the file and every consumer: the DDL of this specification, which `schema::tables_match_data_md` compares; `views.sql` and `migrations/clickhouse/SCHEMA.md` when a view changes; the code and the tests. A new column goes where that DDL has it. The diff of the file is the diff of the schema: the repository holds no second copy of it, so no dump and no fixture of the catalog is committed.
- **From the tag `1.0.0`** the file is never edited, with no exception. A change of the tables is then a new file that keeps the data ([#migrations](#migrations)), in the list of `schema::no_trail`.

<a id="global-objects"></a>**Objects of the whole server.** A ClickHouse user, settings profile, resource and workload, and a grant on a `system` table, belong to the server, not to a database. The shared development engines keep them from one test database to the next ([code.md#isolation](code.md#isolation)), so a statement that only creates a missing object would leave there the definition of an earlier content of the file. So each such statement of `views.sql` gives its object the definition of the file on a server that has another one, and takes nothing from another database:

| Object | Form in the file | Why (measured on 26.8.59.11, 2026-12-21, on an engine of its own, where no other version stands) |
|---|---|---|
| settings profile | `CREATE SETTINGS PROFILE IF NOT EXISTS p`, then `ALTER SETTINGS PROFILE p SETTINGS …` with every setting | The `ALTER` replaces the whole list and keeps the id of the profile. `CREATE SETTINGS PROFILE OR REPLACE` gives the profile a new id, and a user that named it then has no profile: its limits are gone, with no error |
| user | `CREATE USER IF NOT EXISTS u IDENTIFIED …` with no other clause, then one `ALTER USER u SETTINGS PROFILE …` with the whole profile list; for `collect` and `census` one `ALTER USER u MODIFY SETTINGS …` ([api.md#part-statistics](api.md#part-statistics)) | `ALTER USER … SETTINGS` replaces the whole list. No statement sets the password of a user that is there ([#views-file](#views-file)). `MODIFY SETTINGS` changes one setting: maintain keeps another one on `collect` ([config.md#search](config.md#search)). `CREATE USER OR REPLACE` gives the user a new id and removes its grants on every database |
| resource, workload | `CREATE OR REPLACE RESOURCE`, `CREATE OR REPLACE WORKLOAD` | 26.8 has no `ALTER WORKLOAD`. A replaced workload keeps its children, which name their parent. No read gives a wrong sum beside a replace (0 of 3,422), but the replace and the reads in flight wait for each other, also when the definition stays the same. So `migrate` sends the statement only when `create_query` of `system.resources` and `system.workloads` differs from it in the formatting of the engine (`formatQuerySingleLine`). Measured on 26.8.73.10 with 4 cores, two anonymous reads of 0.13 to 0.2 s of CPU at once, beside three clients that run the six statements again and again: 22 of 82 reads ended by their limit of 5 s (code 159), in each of 6 windows of 25 s; with the comparison in their place, 0 of 1,075. One replace of `reads_public` beside reads with no time limit took up to 3.3 s, one of the resource up to 9 s. A start that finds another definition still holds up the reads in flight, once. After a change of the cores it replaces `reads`, `reads_public` and `jobs`: 0.3 to 3.6 s in 22 starts, the longest of 2,996 anonymous reads 1.9 s. After an edit of all six: 0.6 to 7.1 s in 14 starts, the longest of 2,245 reads 2.3 s. Each of these reads gave its sum; a longer wait ends an anonymous read by its limit of 5 s, as above. Short statements pay most: 60 one after the other in `reads_operator` took 1.2 s alone and 45 s beside one run of the six statements a second, and in `jobs` 0.5 s and over 170 s; with the comparison 0.9 and 0.7 s |
| grant | `GRANT` on the database of the engine URL, or on one `system` table; a `REVOKE` of one privilege on one table after the wider `GRANT` (`REVOKE INSERT ON relay_state_log FROM collect`); for `reader_public` one `GRANT` with the name of each table and view that it reads ([security.md#public-mode](security.md#public-mode)) | A grant adds. `GRANT … WITH REPLACE OPTION` removes the grants of the user on every other database. The engine has no grant on every table but one: it keeps the `REVOKE` as a partial revoke of the wider grant, and a run of both statements again ends in the same grants (the test `users::earlier_objects_take_the_file` reads them after a second start) |
| row policy | `CREATE ROW POLICY OR REPLACE p ON t1, t2, … USING … TO reader_public`, one statement for all tables with one condition ([security.md#public-mode](security.md#public-mode)) | The name of a policy belongs to its table, so a database changes no policy of another one. A replaced policy is never away for a read. It goes by the name of the table: it holds after an `EXCHANGE TABLES`, and it stays after the drop of the table, so `TempDb` drops its own. A read through a view and through `merge()` has it, the primary index uses it, and a user that no policy names reads every row (measured on 26.8.73.10, 2026-12-24). What it takes from its user: an answer from the parts or from the text index, such as `min()` or `count()` of a table, reads the rows (59 granules in place of none for `min(epoch)` of 60,000 rows), and the engine refuses `mergeTreeIndex` (code 497), so a read of the core that needs one of them and names nobody asks the core of `reader`. `FINAL` with a policy on a column of the sorting key keeps the use of the index; no read of `reader_public` has `FINAL` on another one. Test `public::no_statement_costs_a_visitor_more`. One statement for 22 tables takes 6 ms on a server with no policy, 26 ms beside 1,000 and 200 ms beside 4,000; no read gets slower |

The file has no role, quota, named collection or SQL function. A pull request that adds one measures its form on an engine of its own and adds the row. Measured already: `CREATE ROLE OR REPLACE` takes the role from every user that has it; `ALTER QUOTA` changes only the intervals that it names, and `CREATE QUOTA OR REPLACE` replaces the quota. PostgreSQL has no such object: a file changes only objects of the search path ([#migrations](#migrations)), and the image makes the one role.

What `migrate` does with these statements. On a new database, and on one that has another `views.sql`, it runs the file, so each test database sets the objects again on the shared engines. At every start with nothing pending, its user step runs them again ([deploy.md#secrets](deploy.md#secrets)). In both, a resource or a workload that the server holds with the same definition gets no statement. On a database that it refuses it runs none. Test `users::earlier_objects_take_the_file`, on a server of its own ([code.md#own-engine](code.md#own-engine)): the file on a new server gives the users, profiles, resource, workloads and grants G; then each profile and each workload gets another definition, and each user with a profile list gets another list; the user step on that database gives G again, and after the same change `migrate` of a second database gives G again. Its case `same_definitions_are_not_replaced`: on a server that holds G, neither of the two sends a statement that replaces the resource or a workload.

An edit cannot take a user, a profile, a resource or a workload back from a server that has it: the statement for that is a statement for an earlier state. A right goes with the next run of `views.sql` ([#views-file](#views-file)), but one on a `system` table only on a server whose database is `bigbrotr`. Hosted CI, staging and every stack of a test start on new engines ([below](#earlier-database)), so they hold only what the file makes, and a merge is judged on the file alone. On the shared development pair the removed object stays, and a test there can pass with it. The pull request that removes one names the statement in its body (`Shared engines: DROP WORKLOAD x`), and the owner runs it after the merge. Two branches that give one object two definitions set it in turn on that pair while both run tests; hosted CI does not see it.

<a id="earlier-database"></a>**A database with other tables.** Its ledger row has another fingerprint, so `migrate` exits 2, writes nothing, runs no user step and names the rebuild ([deploy.md#upgrade](deploy.md#upgrade); tests `migrate::changed_file_refused`, `migrate::fingerprint_names_data_folder`); a role refuses it the same way. A ClickHouse database that such a file left half built has no ledger row yet: the mark of its file, or its tables with no row and no mark, show it, and it is refused the same way ([#migrations](#migrations), "Run again"). No statement brings such a database forward: it is made new.

| Database | How it is made new |
|---|---|
| A test database `t_<unix>_<random>` | new for each test ([code.md#isolation](code.md#isolation)) |
| Hosted CI | new engines in every job |
| Staging | `deploy/staging/install --fresh` drops the data of the stack; without it the install stops when `migrate` says that another build made the database ([deploy.md#staging](deploy.md#staging)) |
| The stacks of the load test, the crash drill, the deploy tests and the jobs of `tools/longrun` | a Compose project of their own, whose volumes go at each run |
| The databases `bigbrotr` and `bb` of the shared development pair (the tracer of `compose.yaml`) | by hand, the two commands below: only these databases go |
| An installation of a build before `1.0.0`, a `0.x` release too | the data folder is deleted, as the message says; [export](cli.md#export) before it and [import](cli.md#import) after it keep the events |
| A backup | it is not: its manifest holds the fingerprint of each schema file of its database, and `restore` and `backup verify` refuse a backup of other schema files before they write anything; only the build that made it restores it, and the next backup is one of this build ([deploy.md#restore](deploy.md#restore), step 6) |

```
docker compose exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr -q "DROP DATABASE IF EXISTS bb SYNC; DROP DATABASE IF EXISTS bigbrotr SYNC; CREATE DATABASE bigbrotr"
docker compose exec -T postgres psql -U bigbrotr -d postgres -c "DROP DATABASE IF EXISTS bigbrotr WITH (FORCE)" -c "CREATE DATABASE bigbrotr"
```

**The tests of the files**, all in the gate:

- `schema::tables_match_data_md` ([#freeze](#freeze)): each table, dictionary, PostgreSQL relation and sequence that the file builds equals its DDL in this specification, which is the independent source of truth.
- `schema_md_is_fresh`: `SCHEMA.md` equals the views that the file builds.
- `users::earlier_objects_take_the_file` (above), beside the tests of the users, the grants and the reader limits ([api.md#sql-limits](api.md#sql-limits)).
- `schema::no_trail` ([README.md#no-trail](README.md#no-trail)): one file of tables per engine and `views.sql`, with no statement for an earlier state.
- `list_equals_directory`, `every_column_names_a_codec`, `rewriting_alter_is_declared_heavy` and `migrate::stopped_file_finishes`.

Each of them compares with the present. No test holds a hash of the schema before the tag `1.0.0` ([#freeze](#freeze)).

Release: v0.2 (one file of tables per engine, `views.sql`, `schema::no_trail` and `users::earlier_objects_take_the_file`); the tag `1.0.0` (from it a change of the tables is a new file)

<a id="freeze"></a>
## What freezes

Nothing is frozen before the release `1.0.0`. Until then everything may change, also between two `0.x` releases, and no data is kept: a database of another build is refused and made new ([#earlier-database](#earlier-database); `DECISIONS.md`, "Everything may change until `1.0.0`").

At the tag `1.0.0` two things freeze together. The logical model is what a row means (columns, types, keys, enum values, the version rule, `ins`, `src`, the meaning and statuses of sessions, the presence rule with the `restricted` set, relay identity). The physical layout is how rows lie on disk (partition granularity, fsync policy, codecs, index granularity). From that tag a change needs a migration that keeps data ([#migrations](#migrations)), and an upgrade is supported from the release before only.

Each item has a fast check: the gate, a load test on replay, the crash drill, the oracles on a run of at most about one hour. All but the gate are judged in the harden phase. The long proofs that the layout holds at size are rows of the v1.0 exit ([../EXIT.md#v1.0](../EXIT.md#v1.0)), before the release `0.1.0`: a proof that fails changes the item while a change costs only the work. The studies (the full-density month, the write path and the others of [../../ROADMAP.md#studies](../../ROADMAP.md#studies)) inform the layout; each is a `Study:` issue of v1.0, run in the harden phase (`DECISIONS.md`). Nothing in the build phase waits for a study or a long proof.

| What | Fast check | Long proof (a row of [../EXIT.md#v1.0](../EXIT.md#v1.0)) | Why it is costly to reverse after the freeze |
|---|---|---|---|
| The set of engines | engine probe (done) | the long runs on the engines | everything rests on it |
| Columns, types and keys of `events` `(kind, pubkey, created_at, id)` and `sightings` `(created_at, id, relay, method, src)` | key sizes (measured, [#events](#events)); load test row 0: no copy lost, none extra ([flow.md#load-test](flow.md#load-test)); the live oracle of v0.1 and its history part on 20 real relays of 5 software families | the 72 h and 7-day runs | a rewrite in place: `events` 328,600 rows/s, so 10 G events take 8.5 h plus 14.3 h of `OPTIMIZE`; `sightings` 3.32 M rows/s, so 97 G rows take 8.1 h plus the merge (estimate, linear from bucket 00) |
| `level` values `meta = 10`, `lean = 20`, `full = 30` and the version rule | version rule test on bucket 00 (measured) | — | they decide which row survives every merge |
| `method` values and meaning; `src` meaning (`0` local, `N` an import run) | `schema::src_rows_stay_apart` on one key: rows with `src` 0 and N stay apart after `OPTIMIZE FINAL`, `min(first_seen)` is kept per `src`, and one `DELETE ... WHERE src = N` removes only the rows of N | — | in the key of `sightings`; a new value at the end is free, a changed meaning is not |
| `ins` meaning (first insert day, UTC); time units (`created_at` UInt64 seconds, `first_seen` milliseconds) | replay tests r1 to r3 (measured) | — | every statistic, export delta and rebuild selects by them |
| Meaning and statuses of sessions (with `inconsistent` and `remote_ids`); the presence rule; the `restricted` set (kinds 4, 1059, 78, 30078, [collect.md#restricted](collect.md#restricted)) | the oracle's history part: every `ok` session holds every id that an independent paged `REQ` of the same window returns; NIP-77 against real strfry relays; no session claims absence of a `restricted` kind, anonymous or authenticated | the 72 h and 7-day runs | every coverage and absence answer; after the freeze the set changes only under the rules of [#migrations](#migrations), never with the `encrypted` group |
| Relay identity: canonical URL with path, URL rules v1, ids never reused, one id per address in every sighting; the canonical relay applied at read time | URL rules on the 19,286 URLs of the test corpus with 0 collisions; `schema::canon_map_equals_merged` on a fixture: the pair count from address rows through `dictGetOrDefault` equals the count from the merged rows. The undo test of [#canonical](#canonical) confirms it at v0.4 | — | relay ids are in the key of every sighting |
| Partition granularity of `events` and `sightings` (month, with no half-month form) | the gate test pins the partition expression | the full-density run (one month at 10 G sightings: write, read, an `OPTIMIZE FINAL` of one partition with time and peak free space, lookups at 1, 10, 30 and 100 parts); the multi-month test (6 months at full density, then a history sync into all 6 at once: compaction backlog, peak free disk, `bb.*` read times during it); the owner's run on a disk of the target class | a change of partition rewrites the table; a heavy month stays in a few parts below the engine merge limit ([#partitions](#partitions)) |
| Fsync policy (`syncfs` for the rows of an epoch where the role sees the disk of ClickHouse, else a sync of each insert into the record and `by_arrival`; the statistics and `derived_state` always synced) | the crash drill ([#unclean-stop](#unclean-stop)) | chain p95 at 1 s with this policy on the target disk class | the chain time and what a power loss can lose |
| `samples`: columns, key, partition, codecs ([#samples](#samples)) | `schema::tables_match_data_md`; the `samples::*` tests | the 72 h and 7-day runs | the input of the id checks and of deletion compliance; rows lost cannot be asked again |
| Codecs and index granularity of `events`, `sightings`, `sessions` | the codec table on the test corpus (measured, [#codecs](#codecs)) | sessions bytes per day in the 72 h run | a codec change rewrites the parts |

**The DDL in code.** The test `schema::tables_match_data_md` (crate `bigbrotr-store`) builds the tables with the migrations and compares every column, type, key, enum value, codec, setting and partition expression with the DDL of this file. A failure names the table and the column. The test also plants changes in a copy of this file and checks that each one is found. It is in the gate ([../EXIT.md#v0.10](../EXIT.md#v0.10) row 10). No test compares the DDL with an earlier state: before `1.0.0` there is none to protect. The pull request of the freeze pins the frozen items (#922).

Frozen at the tag `1.0.0` too:

- `transitions` and `retention`: `retention` created at v0.4 and empty until v0.5, `transitions` created at v0.5. The study "transitions per sighting on 20 live relays for 14 days" informs them and gates nothing ([#transitions](#transitions)).
- The census tables.
- The `bb.*` views: after the freeze a change keeps every existing column.

Never frozen: every derived table (rebuilt from the record) and the codecs of small tables.

Release: v0.2 (the logical model), v0.3 (the physical layout); `1.0.0` (both frozen)

<a id="sizes"></a>
## Sizes

Measured on the test corpus in this DDL, after `OPTIMIZE FINAL`, on the development disk (measured; the statistics rows are sums of measured table sizes):

| Table | Rows | Bytes | Per event |
|---|---|---|---|
| `events` (every kind `full`) | 167,425,709 | 74.86 GB | 447.1 B |
| `sightings`, rows of one canonical relay merged | 1,621,771,175 | 8.72 GB | 52.1 B (5.38 B/row × 9.69) |
| `sightings`, one row per address (as an import writes them) | 3,864,316,584 | 11.59 GB | 69.3 B (3.00 B/row × 23.08) |
| `id_index` | 167,425,709 | 2.72 GB | 16.3 B |
| `tags` | 479,001,153 | 6.26 GB | 37 B |
| `by_time`, `by_author` | 167.4 M each | 1.87 GB, 1.89 GB | 11.2 B, 11.3 B |
| statistics, first set (v0.4) | | 6.80 GB | 40.6 B |
| statistics, second set (v0.5) | | 0.02 GB | 0.1 B |
| **Record (`events` + address `sightings`), as imported** | | **86.5 GB** | **516.4 B** |
| `events`, full-density month (every kind `full`, synthetic copies of the test corpus, one part) | 434,401,737 | 195.9 GB | 450.9 B |
| `sightings`, the same month, one row per address, live millisecond times, one part | 10,026,331,550 | 52.5 GB | 120.7 B (5.23 B/row × 23.08) |
| locators of the same month: `tags`, `id_index`, `by_arrival`, `by_time`, `by_author` | | 39.1 GB | 38.3, 15.4, 13.1, 11.5, 11.5 B |

The same test corpus is 111 GB as Parquet with URL strings (663 B per event). 9.69 sightings per event count canonical relays; 23.08 count addresses. The `src` column adds about 0.0007 B per row (measured on bucket 00). The test corpus content is short (539 B raw per event); newer data may have more, which changes the `events` bytes, not the `sightings` bytes. At the default levels (`encrypted = "lean"`) the test corpus `events` would take about 282 B per event (estimate, [#kind-groups](#kind-groups)). The full-density rows (#523) confirm `events` within 1% (450.9 against 447.1 B); before the merge the same month took 475.1 B per event in 54 parts.

Release: v0.1

<a id="projection"></a>
## Projection to 10 G events

Arithmetic from the measured bytes per event; every result is an estimate. Three cases: **base** = the default levels (`encrypted = "lean"`, every other kind `full`) on test corpus bodies (282 B, [#kind-groups](#kind-groups)), and 9.69 relays per event (live collection does not connect known aliases); **all full** = the same with every kind `full` (447.1 B); **heavy** = larger bodies at `full` (1,150 B, the earlier estimate from samples of late 2026) and 23.08 rows per event. Live `first_seen` in milliseconds adds 1.53 B per sighting in every case (measured on the live staging record, [#codecs](#codecs)). `sessions`, `samples`, `transitions`, `retention`, `relays` and the census are 15 B per event (estimate; `samples` about 4 B of it, [#samples](#samples)).

| Part | Base, per event | Base at 10 G | All full, per event | All full at 10 G | Heavy, per event | Heavy at 10 G |
|---|---|---|---|---|---|---|
| `events` | 282 | 2.82 TB | 447.1 | 4.47 TB | 1,150 | 11.50 TB |
| `sightings` | 9.69 × (5.38 + 1.53) = 67.0 | 0.67 TB | 67.0 | 0.67 TB | 23.08 × 6.91 = 159.5 | 1.59 TB |
| other record | 15 | 0.15 TB | 15 | 0.15 TB | 15 | 0.15 TB |
| locators | 16.3 + 37 + 11.2 + 11.3 = 75.8 | 0.76 TB | 75.8 | 0.76 TB | 75.8 | 0.76 TB |
| statistics | 40.8 (both sets: 6.82 GB on the test corpus) | 0.41 TB | 40.8 | 0.41 TB | 40.8 | 0.41 TB |
| **total** | **481** | **4.81 TB** | **646** | **6.46 TB** | **1,441** | **14.41 TB** |
| record only | 364 | 3.64 TB | 529 | 5.29 TB | 1,324 | 13.24 TB |

Check on the full-density month (#523): `events` 450.9 B at `full` (measured, merged; 447.1 above), so about 284 B at the default levels (450.9 − 279.8 × 0.595, estimate); `sightings` 5.23 B per address row with millisecond times (measured) against the 4.53 B of 3.00 + 1.53, about 5.0 B without the generator's random `method` (estimate), so about 7.8 B per canonical row and 75.8 B per event; locators 76.7 B (measured). The base total with these is about 493 B (estimate), 2.5% above 481 and inside the estimate check for the range 436 to 481 B, which passes from 321 to 596 B ([#kind-groups](#kind-groups)). The planning numbers stay at 481 B until the next refresh of the seed header, which carries the measured bytes per kind.

At 10 M events per day the base case grows by 4.8 GB per day. The statistics row is linear in events only because the roll-up keeps the per-insert-day rows of each table bounded ([statistics.md#roll-up](statistics.md#roll-up)). The largest partition, which sets the free space for compaction and the disk guard, is a month: about 85 GB of `events` and 20 GB of `sightings` for a month of 300 M events in the base case, 345 GB and 48 GB in the heavy case (estimates); 196 GB and 52 GB for the full-density month of 433 M events with every kind `full` (measured, merged, [#partitions](#partitions)).

Release: v0.1

<a id="queries"></a>
## Typical queries

Warm unless marked cold. "Load" = with the writer at 300,000 sightings and 20,000 events per second.

| Question | Path | Time (measured) | Data |
|---|---|---|---|
| Event by id | `id_index`, then the `events` key | p50 17.2, p95 20.5 ms cold; p50 5.9, p95 8.7 ms warm | bucket 00 |
| Event by id, under load | same | 1 client p50 5.5 ms; 128 clients p99 183.5 ms; the writer keeps its rate | test corpus |
| Relays of one event | `sightings` key | p50 2.0, p95 2.7 ms merged; p50 45.1 ms with 447 unmerged parts | bucket 00 |
| Relays of one event, under load | same | 1 client p50 2.9 ms; 32 clients p99 33.6 ms; 128 clients p99 493.5 ms | test corpus |
| Latest 100 of a kind | `by_time` | 2–3 ms (direct on `events`: 21–116 ms) | test corpus, 4 threads |
| Latest 100 of an author, with bodies | `by_author` | 4–7 ms (direct: 52–88 ms) | test corpus, 4 threads |
| Latest 100 with one tag value | `tags` | 2–3 ms warm, 14–49 ms cold | test corpus |
| Latest kind 0 of one pubkey | `events` key | 1–4 ms; 36 ms cold | test corpus |
| Latest kind 0 of 10,000 pubkeys | `events` key or `current` | 22–36 ms | test corpus |
| The ids that were seen, of one day | `sightings` range | 0.06–0.07 s warm, 0.33 s cold (7.3 M rows) | densest month |
| 50,000 (created_at, id) pairs | `sightings` key, external table | 0.12 s warm, 0.23 s cold | densest month |
| All events of a relay in a month | `sightings` scan of the month | 0.81 s for a large relay (140.7 M rows read) | densest month |
| Relay page (90 days, kinds, last 20 events) | `relay_day`, `relay_kind_month` | p50 6.1 ms (224 ms with the day first in the key) | test corpus |
| Exact count of a month | `count() FINAL` | 1.06 s for 20 M rows with 3 copies | bucket 00 |
| Events per kind, whole table | `bb.event` (`FINAL` per partition), `GROUP BY kind` | 1.1 s, 634 MiB (8.8 s merging across partitions) | test corpus with replay rows |
| Pair count of a month through the relay map | address rows, `dictGetOrDefault`, `GROUP BY` | 4.2–4.7 s for 147.7 M pairs (merged rows: 3.6–4.8 s) | densest month |

Release: v0.3

<a id="not-verified"></a>
## Not verified

- Production disks, a production-size store and live data. Every time above is on the development disk; every figure at 10 G events is a linear estimate.
- Live `first_seen` in milliseconds at every relay of the registry: its bytes per row and the best codec (measured on 19 relays of staging, [#codecs](#codecs); the study measures the full relay set).
- The bytes of `sessions`, `transitions` and the census tables.
- `sig` with `ZSTD(1)` (measured with `NONE`); the bytes of a table of only `lean` or `meta` rows.
- Reads of `by_time` and `by_author` under write load.
- Reads at 10 × the months of the test corpus. The full-density month (one month at 10 G sightings, synthetic copies with rewritten ids) is measured (#523); the pass row at size is row 6 of [../EXIT.md#v1.0](../EXIT.md#v1.0). Not measured on it: real arrival times and `method` mix, reads while the chain writes, and the chain during an `OPTIMIZE` (the multi-month test reports it, [../EXIT.md#v1.0](../EXIT.md#v1.0) row 7).
- Many months at full density: compaction backlog, peak free disk and `bb.*` read times while a history sync writes into every month. Open: the multi-month test (6 months at full density), a row of [../EXIT.md#v1.0](../EXIT.md#v1.0).
- The chain time that the synced `by_arrival` adds (measured before v0.4).
- The bytes of `retention` and the rows of `transitions` per sighting (no live audit data yet).

Release: —
