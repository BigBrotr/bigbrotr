<a id="statistics"></a>
# Statistics

The derived tables that answer the statistics questions, the job per insert day that fills them, the replay rules, and the release of each table. The record tables they read are in [data.md](data.md). The locators `by_time` and `by_author` are in [data.md#locators](data.md#locators).

Every number marked `(measured)` comes from the statistics study on the whole test corpus (167,425,709 events, 1,621,771,175 pairs of an event and a canonical relay under the offline alias rule of [census.md#relay-identity](census.md#relay-identity)), loaded as 16 insert days of about 10.5 M events and 101 M sightings each, on the development disk (QEMU disk on two SATA SSDs, 28 vCPU, 72 GB RAM, ClickHouse 26.8.59.11). One insert day of the test corpus has the volume of one production day. "Direct" is the same answer computed from the record, warm, 28 threads.

<a id="rules"></a>
## Rules

1. **One mechanism.** A job per insert day builds every statistic. No insert-time view, no projection, no refreshable view over a large table ([#rejected](#rejected)).
2. **The input is closed.** The job for insert day *d* runs once day *d* is closed ([#day-job](#day-job)). It reads only rows with `ins ≤ d`. A re-run of day *d* sees the same input and writes the same rows.
3. **Per-period tables are replaced, not added.** A table with `ins` in its key is a `ReplacingMergeTree`; the job writes the rows of (…, *d*); a re-run writes the same keys and the merge or `FINAL` keeps one.
4. **Entity tables use idempotent aggregates.** `min`, `max` and sets: the same rows give the same result.
5. **Sums use insert tokens, with a fixed block size.** A table with `sum` takes `insert_deduplication_token = '<table>:<epoch>:<d>'` and `non_replicated_deduplication_window = 10000`. The epoch changes at every rebuild ([#rebuild](#rebuild)). Every job `INSERT` pins the block size: `max_insert_block_size = 1048449, min_insert_block_size_rows = 1048449, min_insert_block_size_bytes = 268402944` (the 26.8 defaults, written out), because the token is matched per block. Measured (audit study 5): the same `INSERT ... SELECT` run again with another `max_insert_block_size` (100,000 then 70,000 rows) added 300,000 of 1,000,000 rows; with the same block size it added 0, also across thread counts (28 then 4) and with the `GROUP BY` spilled to disk (8 cases). The gate rejects a job `INSERT` that does not name the three settings ([code.md#ci](code.md#ci)). The examples in this file write them out where a token or a block matters (the day pass, the rebuild, `author_kind`, `current`); the job SQL files name them on every `INSERT`.
6. **Reads are exact.** Reads use `FINAL` or `GROUP BY` the key, through the `bb.*` views ([#reads](#reads)). Each value is exact as of an insert day.
7. **Event statistics read `events`; relay statistics read `sightings`.** The relay tables need provenance `all`.
8. **Relays are canonical.** Every table with a relay column holds canonical relays: the day pass and the rebuilds map each address through the loaded relay map ([data.md#canonical](data.md#canonical)). The `derived` row of each table keeps the map version it was built with (`canon`). A map reload rebuilds every such table.
9. **Imported evidence counts as presence, never as time.** Pairs (event, relay) come from every source: an imported sighting on a real address says that relay had the event. Pseudo relays of imports (network `import`) are no relay evidence and make no pair. Every time statistic (`delay_first`, `relay_lag`, the spread) reads only local live rows (`src = 0`, method `live` or `live_auth`); the first and last times of `relay_span` read only local rows (`src = 0`).
10. **Statistics count what was observed.** A removal of whole months (`prune --before`, `--provenance`, `keep`) removes rows from the record and the locators, never from the statistics tables, and a rebuild copies those months unchanged ([#rebuild](#rebuild), [data.md#prune](data.md#prune)). A row that arrives again later in a removed month counts only in `readded` ([#day-job](#day-job)). The partial forms of `prune` (`--kind`, `--author`, `--id`, `--to`) leave their month in the record: the counts stay until the next rebuild, which computes the month again from the record. An import is not an observation of this installation: `prune --import N` starts a rebuild of every table, and the result has no row of import N. A statistic changes otherwise only by a rebuild, which says so.

Release: v0.4

Decides: R-08, C-DATA-14

<a id="day-job"></a>
## The job per insert day

`maintain` runs the job. It is the only writer of the statistics tables.

**When a day is closed.** Every writer (the `collect` chain, a running import) writes one `batch` row per acknowledged epoch, with the insert day of its rows ([data.md#postgresql](data.md#postgresql)). Day *d* is closed when the UTC day *d* has ended and every writer that wrote rows on day *d* has an acknowledged batch with `ins > d`, or has stopped. A writer has stopped when nobody holds its lock: the advisory lock of `collect`, or the job lock of `import:<id>` ([data.md#postgresql](data.md#postgresql)). Why this is enough: a writer acknowledges its epochs in order and writes its ClickHouse rows before the commit, so after its first batch of day *d* + 1 no row of day *d* can still come; a writer that starts again after midnight writes day *d* + 1 or later. `maintain` checks at 00:15 UTC (start value) and then every 5 minutes. The day closure runs from v0.3, for the invariant checks of each closed day ([data.md#write-chain](data.md#write-chain)); the statistics steps start at v0.4.

**Discovery.** The same job runs the census pass "links in events" over the new events of day *d* ([census.md#sources](census.md#sources)).

**Order.** Let L be the last closed day. For each day *x* from the lowest `done_ins + 1` of all tables up to L: build the three working tables for *x* once (the day pass below), run the invariant checks of *x*, then run the step of every table whose `done_ins = x − 1`, each followed by its checkpoint ([#checkpoint](#checkpoint)). A table never runs a day at or below its `done_ins`. Inside a day the steps run in the order of this file, with two dependencies: `active_authors` after `author_day`, and `follows` and `relay_list` after `current`. A table in state `rebuilding` is left out until its rebuild ends.

**Lock.** The step of each table runs under the job lock of that table ([data.md#postgresql](data.md#postgresql)); the roll-up of the table takes the same lock ([#roll-up](#roll-up)), so the two never write the table at the same time.

**Failure.** A step that fails sets `state = 'failed'` on its table and keeps its `done_ins`; the other tables go on. `maintain` tries the failed table again at the next check. Its delay grows and the `DerivedLag` alert fires after 24 h ([flow.md#alerts](flow.md#alerts)). A table without a `derived` row is new (a migration added it): `maintain` builds it with a rebuild ([#rebuild](#rebuild)), which creates the row.

**The day pass.** Three working tables, truncated at the start of each run, so a crash in the middle means "run the day again". Two lists from `prune_log` enter it as parameters: `{removed_ev}`, the partition values (`mon(created_at)`, [data.md#conventions](data.md#conventions)) of the months removed as a whole from `events` (`what` = `months` or `keep`), and `{removed_sg}`, the same for `sightings` (`months`, `keep` or `provenance`). A row of a removed month is marked `readded` and counts only there ([#rules](#rules)):

```sql
-- Every (event, canonical relay) pair of the events that got a sighting row on day d, with ins <= d
CREATE TABLE bigbrotr.day_pairs (
  created_at UInt64, id FixedString(32), relay UInt32, kind UInt16,   -- relay: canonical
  mi UInt16,               -- min(ins) of the pair over all its addresses, methods and sources: its first insert day
  fs DateTime64(3),        -- min(first_seen) of the pair, any method, any source
  fo Nullable(DateTime64(3)),  -- min(first_seen) over local rows (src 0), any method; NULL: none
  fl Nullable(DateTime64(3)),  -- min(first_seen) over local live arrivals (src 0, method live, live_auth); NULL: none
  readded UInt8            -- 1: the created_at month of the pair is in {removed_sg}
) ENGINE = MergeTree ORDER BY (created_at, id, relay) SETTINGS storage_policy = 'derived';

-- One row per event of day_pairs
CREATE TABLE bigbrotr.day_events (
  created_at UInt64, id FixedString(32), kind UInt16,
  k_before UInt32,         -- relays with mi < d
  k_after  UInt32,         -- relays with mi <= d
  fs DateTime64(3),        -- first sighting anywhere, any method, any source
  fl Nullable(DateTime64(3)),  -- first local live arrival anywhere; NULL: none
  only_before UInt32,      -- the relay, if k_before = 1
  only_after  UInt32       -- the relay, if k_after = 1
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS storage_policy = 'derived';

-- The events that are new on day d, with the columns the steps need
CREATE TABLE bigbrotr.day_new (
  kind UInt16, pubkey FixedString(32), created_at UInt64, id FixedString(32),
  content_len UInt32, level Enum8('meta' = 10, 'lean' = 20, 'full' = 30),
  tags Array(Array(String)),   -- only for kinds 0, 3, 5, 62, 10000-19999, 30000-39999; else []
  arrival DateTime64(3),       -- first sighting, or the end of day d when there is none
  readded UInt8                -- 1: the created_at month of the key is in {removed_ev}
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS storage_policy = 'derived';
```

```sql
INSERT INTO bigbrotr.day_pairs
SELECT created_at, id,
       dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canon,
       any(kind), min(ins), min(first_seen),
       minIfOrNull(first_seen, src = 0),
       minIfOrNull(first_seen, method IN ('live', 'live_auth') AND src = 0),
       has({removed_sg}, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                                 toYYYYMM(toDateTime(least(created_at, 4294967295)))))
FROM bigbrotr.sightings
WHERE (created_at, id) IN (SELECT created_at, id FROM bigbrotr.sightings WHERE ins = {d})
  AND ins <= {d}
  AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')   -- pseudo relays
GROUP BY created_at, id, canon
SETTINGS max_insert_block_size = 1048449, min_insert_block_size_rows = 1048449,
         min_insert_block_size_bytes = 268402944;

-- re-added pairs of a removed month never move the relay counts of an event
INSERT INTO bigbrotr.day_events
SELECT created_at, id, any(kind), countIf(mi < {d}) AS kb, count() AS ka, min(fs), min(fl),
       if(kb = 1, anyIf(relay, mi < {d}), 0), if(ka = 1, any(relay), 0)
FROM bigbrotr.day_pairs WHERE readded = 0 GROUP BY created_at, id;

-- New on day d: the first body row of the key has ins = d. Checked on the body store, never on sightings
INSERT INTO bigbrotr.day_new
SELECT e.kind, e.pubkey, e.created_at, e.id, any(e.content_len), max(e.level),
       if(e.kind IN (0, 3, 5, 62) OR e.kind BETWEEN 10000 AND 19999 OR e.kind BETWEEN 30000 AND 39999,
          argMax(e.tags, e.level), []),
       ifNull(any(de.fs), toDateTime64(toDate({d}) + 1, 3, 'UTC')),
       has({removed_ev}, multiIf(e.created_at < 1577836800, 0, e.created_at >= 2208988800, 1,
                                 toYYYYMM(toDateTime(least(e.created_at, 4294967295)))))
FROM bigbrotr.events AS e
LEFT JOIN bigbrotr.day_events AS de ON de.created_at = e.created_at AND de.id = e.id
WHERE e.ins = {d}
  AND (e.kind, e.pubkey, e.created_at, e.id) NOT IN          -- a key stored on an earlier day is not new
      (SELECT kind, pubkey, created_at, id FROM bigbrotr.events
       WHERE ins < {d} AND (kind, pubkey, created_at, id) IN
             (SELECT kind, pubkey, created_at, id FROM bigbrotr.events WHERE ins = {d}))
GROUP BY e.kind, e.pubkey, e.created_at, e.id
SETTINGS join_use_nulls = 1;
```

The last query reads the full `events` key of the day's ids a second time: the key is `(kind, pubkey, created_at, id)`, so the `IN` on the full key reads only their granules (not measured apart; the bodies step that reads the same rows took 24.5 s per test corpus day). Why the body store and not `sightings`: an event stored with no sighting (provenance `off`, a pruned provenance month, a crash between two steps) whose copy returns later is written again by a writer that missed it; its new row has today's `ins`, and only the body store shows that the key is old ([data.md#events](data.md#events)).

Measured, median of 14 normal days: day pass 20.9 s (18.5–22.9), reading 3.23 G `sightings` rows; bodies 24.5 s (15.6–43.9), reading the `events` rows of 10.5 M new ids. All table steps of both sets together add 8.9 s (7.22 first set + 1.65 second set). Total 54.3 s per day for every table (measured, sum of step medians). The measured run also ran the dropped bitmap and sketch steps (15.6 s): 69.8 s as a sum of medians, 59–98 s per day (measured). The working tables hold 68 MB (measured). The relay map adds nothing measurable to the pass: the densest month through the map, 4.2–4.7 s against 3.6–4.8 s on merged rows (measured, [data.md#canonical](data.md#canonical)). The test corpus as imported has 23.08 address rows per event instead of 9.69, so a day that touches the test corpus months reads 2.4 times the rows (estimate).

Release: v0.3 (day closure, for the invariant checks); v0.4 (the statistics steps)

Decides: R-08

<a id="new"></a>
## What "new" means

| Unit | New on day *d* when | Source |
|---|---|---|
| Event | it has a body row with `ins = d`, and no body row of the same key with `ins < d` | `events` by `ins`, checked on the `events` key |
| (event, relay) pair | its first sighting row, over every address of the canonical relay, every method and every source, has `ins = d` (`mi = d`) | `day_pairs` |

Every `method` makes a pair, `neg` and `import` included: a NIP-77 set lists the ids a relay holds, and an imported sighting names a real address. Sightings on an import pseudo relay (network `import`) make no pair: they are not relay evidence ([data.md#import](data.md#import)).

`events.ins` is the first insert day of the id: a richer row of a stored id keeps the stored `ins` ([data.md#events](data.md#events)); the tables that need the richer rows are rebuilt ([A level raise](#level-raise)). The check on the `events` key catches a body that was written again after a missed dedupe.

Consequences:

- **A repeat is not new.** A copy from the same address on a later day has the same key, so `mi < d`: it adds nothing (R-04). A copy from a second address of the same canonical relay, or from an import, is not a new pair either.
- **A late sighting** of an old event, from a new relay: the event is not new, so event counts (`kind_day`, `author_kind`, `author_day`) do not change. The pair is new, so `relay_day`, `relay_kind_month`, `relay_span` and `author_relay` add one.
- **A changed relay count** moves the event in the replication histogram: −1 at `k_before`, +1 at `k_after` (signed deltas). `exclusive` does the same: −1 for the relay that held it alone before, +1 for the relay that holds it alone after.

Measured late-row test (r3): 300,000 sightings on insert day 20637 for events of month 2023-03 (200,000 on a new relay, 100,000 on relay 7, 50,000 of them already stored). `relay_day` grew by exactly 300,000; the repeated sightings were not counted; `exclusive` went from 57,139,019 to 57,099,905; `relay_day`, `relay_kind_month`, `replication`, `exclusive` and `delay_first` equal the direct query with 0 differences. The pass read one month in 0.67 s.

Release: v0.4

Decides: R-03, R-04

<a id="no-sighting"></a>
## Events without sightings

Invariant: every stored event has at least one sighting when provenance is `all` ([data.md#write-chain](data.md#write-chain)). It can break: a crash between the `events` and `sightings` steps, a provenance `off` period, a pruned provenance month, and in the test corpus 840,232 events (0.5%) that its crawler stored without a relay (measured). The first version of the job found new events only through `sightings` and missed all of them: `kind_day` differed in 38,655 rows and `author_kind` in 134,619 rows from a rebuild (measured).

So the job finds new events in `events` by `ins` and checks them on the `events` key (the `day_new` query above), never through `sightings`. An event without sightings counts in every event statistic and in no relay statistic. Its arrival for the future rule is the end of its insert day. An import gives such events one sighting on the pseudo relay of the source ([data.md#import](data.md#import)); the day pass leaves pseudo relays out, so they stay events without sightings here.

Release: v0.4

Decides: R-18

<a id="replay"></a>
## Replay safety

| Form | Tables | Why a re-run is safe |
|---|---|---|
| `ReplacingMergeTree` with `ins` in the key | `kind_day`, `relay_day`, `relay_kind_month`, `replication`, `exclusive`, `delay_first`, `relay_lag`, `author_relay`, `relay_loss_month` | a re-run writes the same key with the same value |
| Idempotent aggregates or sets | `relay_span`, `deletion`, `author_day`, `active_authors` | `min`, `max` and a set of the same rows give the same result |
| `sum` with an insert token and a pinned block size | `author_kind`, `current` | the second insert with the same token is skipped ([#rules](#rules)) |
| Recomputed for the cells a day touches | `coverage_span`, `coverage_month` | the latest `as_of` replaces the cell |
| Rebuilt as a whole | `follows`, `relay_list`, `overlap` | a full rewrite after its input changes |

Measured replay tests:

| Test | Result |
|---|---|
| r1: the job of insert day 20623 run a second time | `relay_day`, `replication`, `author_relay` equal to a rebuild; `kind_day` and `author_kind` unchanged (sum of `n` = 166,585,477); the token blocked the second insert |
| r2: bucket 03 inserted a second time as insert day 20636 (101.5 M sightings, 10.47 M events) | the job finds 0 new pairs and 0 new events; all fingerprints unchanged; pass 21.7 + 3.6 s |
| r3: 300,000 late sightings in an old month | exact counts ([#new](#new)) |

Replay tests to pass before v0.4 (not run yet), each against a rebuild:

| Test | Case |
|---|---|
| r4 | events stored with provenance `off`, then provenance `all`, then a copy of each arrives: no event counted twice |
| r5 | `prune --provenance` of a month, then a copy of its events arrives: no event counted twice |
| r6 | a crash between the `events` and `sightings` steps, then the replay of the epoch: counts equal a rebuild |
| r7 | an export of another installation imported: no local `first_seen` changes, `delay_first`, `relay_lag` and the times of `relay_span` unchanged, pairs counted once |
| r8 | `prune --before` of a month, then an old event of that month arrives again: `kind_day.readded` and `relay_day.readded` add one; `n`, `author_kind` and `replication` do not change |

A plain `count()` on the record after r2 was wrong: 1,723,310,453 sightings and 177,893,010 events instead of 1,621,771,175 and 167,425,709 (measured). Only the job and the exact forms gave the right numbers.

Release: v0.4

Decides: —

<a id="checkpoint"></a>
## Checkpoint

Each table has a row in the PostgreSQL table `derived` (`tbl`, `done_ins`, `epoch`, `canon`, `canon_removed`, `rolled`, `state`) ([data.md#postgresql](data.md#postgresql)). After each step the job writes the new values first to ClickHouse, then commits them to PostgreSQL, which is the authority. The statistics tables and `derived_state` sync the files and the rename of each part on insert ([data.md#engines](data.md#engines)), so after a power loss a committed `done_ins` never points past rows that were lost. The insert tokens of the two `sum` tables are not synced by the engine, so after a host restart `maintain` rebuilds `author_kind` and `current` ([data.md#unclean-stop](data.md#unclean-stop)).

```sql
CREATE TABLE bigbrotr.derived_state (
  tbl      LowCardinality(String),
  done_ins UInt16,
  epoch    UInt32,
  canon    UInt32,                         -- relay map version the table was built with
  canon_removed UInt32,                    -- oldest map version of the rows kept for removed months; 0: none
  state    Enum8('ok' = 1, 'rebuilding' = 2, 'failed' = 3),
  updated  DateTime64(3)
) ENGINE = ReplacingMergeTree(updated) ORDER BY tbl
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';
```

The delay of a derived table (q-63) is today minus `done_ins`. Each surface shows it; a stopped table is stale, never empty.

Release: v0.3 (locators), v0.4 (statistics)

Decides: —

<a id="rebuild"></a>
## Tokens and rebuilds

An insert token survives `TRUNCATE` and `DROP PARTITION` (measured: the same token after either was skipped). So a rebuild that kept the old tokens would skip its own inserts. A rebuild always takes a new epoch.

Rebuild of one table:

1. In PostgreSQL: `state = 'rebuilding'`, `epoch = epoch + 1`. Reads keep reading the current table and say "rebuilding since T" with the age of its last good state.
2. Create `<table>_next` as the table.
3. D = the last closed insert day at the start; the relay map is the loaded one.
4. One `INSERT ... SELECT` into `<table>_next` per `created_at` month of the record that still has record rows and that step 5 does not copy, reading `ins ≤ D` with `FINAL` or `GROUP BY` the key, token `'<table>:<epoch>:m<YYYYMM>'`, the block size pinned ([#rules](#rules)). The rows are exactly those that the day job and the roll-up would have written: tables keyed by the first `ins` of a key get that `ins`, rolled up as [#roll-up](#roll-up) does for the insert days up to `rolled`. Signed-delta tables (`replication`, `exclusive`) write, per event, one delta at each first-insert day on which its relay count changed (rolled up the same way), so their history before D is rebuilt too.
5. For tables keyed by `created_at` day or month: copy into `<table>_next`, unchanged, the rows of the months removed as a whole: `prune_log.what` = `months` or `keep` for every such table, and also `provenance` for the tables that read `sightings`. Those rows hold the re-added counts of the month too (`readded`, [#day-job](#day-job)). So a rebuild never erases what the statistics observed ([#rules](#rules)); only `bigbrotr maintain rebuild <table> --drop-removed` skips this step, on the user's request ([cli.md#rebuild](cli.md#rebuild)). Nothing else is copied. The partial forms of `prune` (`--kind`, `--author`, `--id`, `--to`) leave their months in the record, so step 4 computes those months again from the record as it is; the rebuild report and `prune` say so. Import N after `prune --import N` is not in the record, so it is in no row. The copied rows keep the relay map of the build that wrote them: `canon_removed` = the oldest map version among the copied months (0 when step 5 copies nothing), and the cut names it apart from `canon` ([#reads](#reads)). The entity tables (`relay_span`, `author_kind`, `author_relay`, `current`, `deletion`) have no month in their key: every rebuild computes them from the record as it is, so after `prune` or `keep` they cover only the months still in the record; their `bb.*` views print "since <oldest kept month>", the rebuild report names the removed months they no longer count, and `config check` prints this limit when `keep` is set ([config.md#keep](config.md#keep)).
6. `EXCHANGE TABLES <table>_next AND <table>`, then drop the old table, `OPTIMIZE TABLE ... FINAL`.
7. `done_ins = D`, `canon` = the loaded map version, `canon_removed` as in step 5, `state = 'ok'`. The daily job continues at D + 1.

Step 4 for `relay_day`, one month (`{m_start}` and `{m_end}` are the bounds of the month in Unix seconds; the range prunes to one partition):

```sql
INSERT INTO bigbrotr.relay_day_next
SETTINGS insert_deduplication_token = 'relay_day:{epoch}:m{YYYYMM}',
         max_insert_block_size = 1048449, min_insert_block_size_rows = 1048449,
         min_insert_block_size_bytes = 268402944
SELECT relay, toDate(toDateTime(least(created_at, 4294967295))) AS day, rolled_ins(mi), count(), 0
FROM (SELECT created_at, id,
             dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS relay,
             min(ins) AS mi
      FROM bigbrotr.sightings
      WHERE created_at >= {m_start} AND created_at < {m_end} AND ins <= {D}
        AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
      GROUP BY created_at, id, relay)
GROUP BY relay, day, rolled_ins(mi);
-- rolled_ins(x): x when x > rolled, else the last day of the month of x (statistics.md#roll-up)
-- readded is 0: step 4 never reads a month that step 5 copies
```

The token matters only on the tables with `non_replicated_deduplication_window` (the `sum` tables); elsewhere it is ignored and a repeated month replaces itself. A rebuild that stops is started again from step 1 with a new epoch. `overlap` is rebuilt by running the monthly job for every month; `follows` and `relay_list` by their own step.

**Locators** (`id_index`, `tags`, `by_time`, `by_author`) take steps 1, 3, 4 and 7 directly on the table (after a `TRUNCATE`) with two changes: step 4 reads every row of `events` in the month, with no `ins` limit and no token, because the chain keeps writing the locators during the rebuild (a duplicate row merges away); and their `derived` row is used only for `state`. While `state = 'rebuilding'`, a miss in the locator answers "index incomplete", as with an open mark ([data.md#locators](data.md#locators)).

Why per month: all sightings of an event share its `created_at`, so a month is exact on its own, and a one-pass rebuild of `relay_day` or `author_relay` needed 34 to 40 GB of memory on the test corpus (measured).

When a table is rebuilt:

| Trigger | Tables |
|---|---|
| a migration adds or changes the table | that table |
| a relay map reload ([data.md#canonical](data.md#canonical)) | every table with a relay column: `relay_day`, `relay_kind_month`, `relay_span`, `replication`, `exclusive`, `author_relay`, `relay_lag`, `overlap`, `coverage_span`, `coverage_month`, `relay_loss_month` |
| a level raise from `meta` ([A level raise](#level-raise)) | `current`, `deletion` |
| a restore | every table |
| `prune --import N` ([data.md#prune](data.md#prune)) | every table |
| a broken part of the table set aside by the engine ([data.md#unclean-stop](data.md#unclean-stop)) | that table |
| a host restart ([data.md#unclean-stop](data.md#unclean-stop)) | `author_kind`, `current` |
| the user asks: `bigbrotr maintain rebuild <table>` ([cli.md#rebuild](cli.md#rebuild)) | that table; with `--drop-removed` it is the one way to remove pruned rows from the statistics |

No other prune form and no `keep` round is a trigger ([#rules](#rules)). At 10 G events (60 times the test corpus) a rebuild of `relay_day` takes about 60 × 389 s = 6.5 h, and of all relay tables after a map reload, each month read once for all of them, about 10 h (estimate, linear; the tables share the month read of step 4).

Open: month-by-month rebuild times at 10 G events are not measured; the full-density test (R-25) measures one month: first the study, in parallel with the build, then the full-density run of [../EXIT.md#v1.0](../EXIT.md#v1.0).

Release: v0.3 (locators), v0.4 (statistics tables)

Decides: R-18

<a id="roll-up"></a>
## Roll-up

A table keyed by `(…, ins)` grows with the insert days times the cells each day touches, not with events: from v0.5 the audit writes late pairs into every month every day. `replication` had 1.68 M rows after 16 wide days (about 105,000 per day, measured); after 1,800 insert days that would be about 190 M rows (estimate), and every read sums them all.

Once a month `maintain` rolls each per-period table up. It rolls only whole insert months that ended before today − 90 days (start value): the rows with `ins` in such a month become one row per key and insert month, with `ins` = the last day of that month. The cut is always a month end: `rolled` in the table's `derived` row is set to the last day of the newest rolled month. It builds `<table>_next` with the rolled rows and the newer rows unchanged, swaps it in with `EXCHANGE TABLES`, and holds the job lock of the table's day step from the build of `<table>_next` to the swap, so no day is written into the old table between the two ([#day-job](#day-job)). Signed deltas and counts sum correctly; no token is needed, because the swap replaces the whole table.

Tables: `kind_day`, `relay_day`, `relay_kind_month`, `replication`, `exclusive`, `delay_first`, `relay_lag`, `author_relay`, `relay_loss_month`.

What it keeps: a value "as of insert day T" stays exact for any T after `rolled`, so for any T in the last 90 days, and for the last day of every month up to `rolled` ([#reads](#reads)). A cut in the middle of a month would break this: rows of the days before the cut would get the month end as `ins`, after a T that falls between the cut and the month end. A rebuild writes the same rolled rows ([#rebuild](#rebuild)), so the history survives a rebuild at the same grain.

Open: the day pass on a full-density month with a simulated audit day (late pairs in every month) is measured in the full-density run of [../EXIT.md#v1.0](../EXIT.md#v1.0); the study measures it earlier, and no stage waits for it. The 90-day cut is a start value.

Release: v0.4

Decides: —

<a id="level-raise"></a>
## A level raise

`events.ins` stays the first insert day of the id when a level is raised ([data.md#events](data.md#events)). So a richer row of an old event never enters `day_new`, and a daily step that reads `tags` from `day_new` never sees it. This section closes that gap.

A stored row becomes richer only by a new body row: an import of full events (v0.4) or `bigbrotr refetch --kind K [--since …]` (v0.5), which asks the relays that hold each id of kind K below the target level by `ids` and writes the richer row with the stored `ins` ([collect.md#levels](collect.md#levels)). A live or history copy of a stored id writes only its sighting. Before v0.5 a raise applies to new events and imports only, and `config check` says exactly that and prints no count of rows that will become richer ([config.md#config-check](config.md#config-check)).

A raise from `meta` to `lean` or `full` gives tags to rows that had none. No derived table reads `content` (byte counts use `content_len`, kept at every level), so a raise from `lean` to `full` changes no derived table. What each table that reads tags does after a raise of kind K from `meta`:

| Table | Reads tags of | After a raise from `meta` |
|---|---|---|
| `current` | addressable kinds 30000–39999 (the `d` tag; `meta` rows are left out) | marked for rebuild when K is addressable |
| `deletion` | kinds 5 (`e` and `a` tags) and 62 (`relay` tags) | marked for rebuild when K is 5 or 62 |
| `follows` | kind 3 winners, from `events` | no mark: rebuilt from `events` after each `current` step, so a richer winner enters at the next step |
| `relay_list` | kind 10002 winners, from `events` | no mark: as `follows` |
| `tags` (locator) | every kind | no mark: the chain writes the locator rows of every body row it writes, a richer row of a stored id included ([data.md#locators](data.md#locators)) |

A table added later that reads tags or content from `day_new` joins the first two rows of this table, in the issue that adds it.

The rule:

1. `maintain` compares the levels of each new `config_log` row with the row before it ([data.md#small-record](data.md#small-record)). For each kind K raised from `meta` and each table marked in the table above, it writes a `level_raise` row (table, K) in state `waiting` ([data.md#postgresql](data.md#postgresql)).
2. The mark waits while a `refetch` of kind K runs, and until it ends. With no refetch running, it waits one day.
3. `maintain` then runs the rebuild of the table ([#rebuild](#rebuild)) and sets the mark to `done`. The rebuild covers the whole table: `current` and `deletion` hold several kinds per part, and a rebuild is cheaper than a delete mutation (measured on the test corpus: `current` 70.1 s; `deletion` about 20 s, estimate).
4. A richer row of kind K written after that rebuild (an import, a later `refetch`) adds 1 to `late` of the mark, in the PostgreSQL transaction of its `batch` row. `maintain` runs the rebuild again when `late > 0` and the last rebuild of the table is at least 7 days old, then sets `late = 0`.
5. While a mark is `waiting` or `rebuilding`, each surface that reads the table says "level raise of kind K: rebuild pending since T" next to the answer, as for a stale table.

`config check` prints, for each raise from `meta`, the tables that will be rebuilt and the estimated time of each ([config.md#config-check](config.md#config-check)). The estimate is the rebuild time measured on the test corpus times the ratio of stored events to the 167,425,709 events of the test corpus, marked "estimate".

Release: v0.3 (the mark and the `config check` text), v0.4 (`current`, `deletion`), v0.5 (the wait for `refetch`)

Decides: R-10 (level raise keeps `ins`; the derived tables follow)

<a id="wide-day"></a>
## When one insert day touches all months

`WHERE ins = d` prunes little when one insert day has rows in every month: after merges, a granule holds rows of many insert days. The day pass then reads the whole `sightings` table. Measured: 3.23 G rows in 20.9 s per test corpus day (each test corpus bucket covers all months). Live data alone touches the newest one or two months and a few late rows: the late-row test read one month in 0.67 s (measured).

Wide days are a history import, a complete history sync, and from v0.5 every audit day: the audit writes late pairs into every month. The job cannot skip old months, because a late row in any month changes its statistics. Cost at 10 G events (about 97 G sightings): about 97 / 3.23 × 20.9 s = 10.5 min per wide day for the pass, if the table sits in the page cache as the test corpus did; read from SATA disks at about 0.5 GB/s, the 0.64 TB of sightings take at least 21 min (estimate). The size of the day's key set (the `IN` of the pass) grows with the daily late pairs, which nothing has measured yet.

Open: the day pass on a full-density month with a simulated audit day, in the full-density run of v1.0 ([#roll-up](#roll-up)).

Release: v0.4

Decides: R-09

<a id="monthly"></a>
## Monthly jobs

`overlap` needs every pair of relays of an event, so it runs per month, not per day.

- It runs for month M on the first closed day after M ends.
- It runs again for M when `relay_day` shows that M got at least 1% more (event, relay) pairs since its last run (start value).
- It covers the 1,000 relays with the most events in M (from `relay_day`). For a relay outside them, a read of `overlap` runs the direct pair count of that one relay against all others for M (about 1 s for a large relay on the test corpus, measured), and the answer says which form answered ([#overlap](#overlap)).
- It reads M in slices of `created_at` days, at most 200 M sightings per slice (start value), and sums the pair counts. A slice is exact, because all sightings of an event share its `created_at`.

Measured: top 1,000, densest month 2026-03, direct pair count 9.9 s and 12.8 GB; top 200, all 267 months, 83.5 s. At 10 G events a dense month has about 18 times the sightings of 2026-03: about 3 min (estimate, linear).

Open: the 1% re-run threshold and the slice size are start values; the first live month sets them.

Release: v0.4

Decides: R-05

<a id="v03"></a>
## The tables and their sets

Two sets, by release. Every table reads only the record, so a set follows what its first user needs, not a dependency.

| Set | Release | Tables | Size on the test corpus | Job per day |
|---|---|---|---|---|
| first | v0.4 | `kind_day`, `relay_day`, `relay_kind_month`, `relay_span`, `replication`, `exclusive`, `author_kind`, `coverage_span`, `coverage_month`, `author_day`, `active_authors`, `current`, `deletion`, `follows`, `relay_list`, `author_relay`, `overlap` (monthly) | 6.80 GB, 40.6 B per event (measured, sum of table sizes; coverage tables not measured) | shared pass 45.4 s + steps 7.22 s (measured: 0.05 + 0.43 + 0.55 + 0.13 + 0.07 + 0.02 + 0.67 + 0.47 + 1.31 + 0.55 + 2.97), plus 26 s to rebuild `follows` and `relay_list` after `current` (measured) |
| second | v0.5 | `delay_first`, `relay_lag`, `relay_loss_month` | 0.02 GB, 0.1 B per event (measured; `relay_loss_month` not measured) | steps 1.65 s (measured: 0.03 + 1.62) |

Why `follows`, `relay_list` and `author_relay` are in the first set: the v0.4 author document and its outbox check read them ([api.md#res-author](api.md#res-author)), and they cost little: `author_relay` 2.97 s per day, `follows` and `relay_list` 26 s per `current` step (measured). `delay_first` and `relay_lag` stay in the second set, so `stats delay` and the lag part of `stats relay` are v0.5.

The sections below give each table in the order of the job.

Release: per row

Decides: —

<a id="kind-day"></a>
### kind_day

```sql
CREATE TABLE bigbrotr.kind_day (
  day   Date,             -- day(created_at)
  kind  UInt16,
  ins   UInt16,
  n     UInt64,           -- new events
  bytes UInt64,           -- sum of content_len
  readded UInt64          -- events of a removed month that arrived again; never in n or bytes
) ENGINE = ReplacingMergeTree ORDER BY (day, kind, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.kind_day
SELECT toDate(toDateTime(least(created_at, 4294967295))) AS day, kind, {d},
       countIf(readded = 0), sumIf(content_len, readded = 0), countIf(readded = 1)
FROM bigbrotr.day_new GROUP BY day, kind;
```

Questions: q-12, q-73, q-78, q-79, q-107. The NIP-01 class is computed from `kind` at read time. Needs: any level, any provenance. Measured: 7.4 MB, 1.15 M rows; 0.05 s per day; rebuild 13.6 s; 90 days by class 20 ms (direct 542 ms); content bytes per kind and month 13 ms (direct 7.45 s).

Release: v0.4

Decides: —

<a id="relay-day"></a>
### relay_day

```sql
CREATE TABLE bigbrotr.relay_day (
  relay UInt32, day Date, ins UInt16,
  n     UInt64,           -- new (event, relay) pairs
  readded UInt64          -- pairs of a removed month that arrived again; never in n
) ENGINE = ReplacingMergeTree ORDER BY (relay, day, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.relay_day
SELECT relay, toDate(toDateTime(least(created_at, 4294967295))) AS day, {d},
       countIf(readded = 0), countIf(readded = 1)
FROM bigbrotr.day_pairs WHERE mi = {d} GROUP BY relay, day;
```

Questions: q-37, q-41, q-78, part of q-49 (relays with events per day, not relays online). Needs: provenance `all`. Measured: 151 MB, 47.5 M rows; 0.43 s per day; rebuild 389 s, 34.0 GB; one relay over 90 days 1–3 ms (direct 78–137 ms); relay page p50 6.1 ms (224 ms with the day first in the key).

Release: v0.4

Decides: —

<a id="relay-kind-month"></a>
### relay_kind_month

```sql
CREATE TABLE bigbrotr.relay_kind_month (
  relay UInt32, month UInt32, kind UInt16, ins UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, kind, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.relay_kind_month
SELECT relay, toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, {d}, count()
FROM bigbrotr.day_pairs WHERE mi = {d} AND readded = 0 GROUP BY relay, month, kind;
```

Questions: q-39, q-41. Needs: provenance `all`. Measured: 68 MB, 19.8 M rows; 0.55 s per day; all relays and kinds of one month 15 ms (direct 1.90 s). Rebuild about 390 s (estimate, same input as `relay_day`).

Release: v0.4

Decides: —

<a id="relay-span"></a>
### relay_span

```sql
CREATE TABLE bigbrotr.relay_span (
  relay      UInt32,
  first_ca   SimpleAggregateFunction(min, UInt64),
  last_ca    SimpleAggregateFunction(max, UInt64),
  first_seen SimpleAggregateFunction(min, Nullable(DateTime64(3))),  -- first local sighting on this relay
  last_seen  SimpleAggregateFunction(max, Nullable(DateTime64(3)))   -- latest first local sighting on this relay
) ENGINE = AggregatingMergeTree ORDER BY relay
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.relay_span
SELECT relay, min(created_at), max(created_at), min(fo), max(fo)
FROM bigbrotr.day_pairs WHERE mi = {d} AND readded = 0 GROUP BY relay;
```

`first_seen` and `last_seen` are times of this installation (`fo`: `src = 0`, any method), never of an import ([#rules](#rules)); a relay known only from imported rows has `NULL` there. Questions: q-41. Needs: provenance `all`. Measured: 0.18 MB, 7,260 rows; 0.13 s per day; relay summary with `relay_day` and `relay_kind_month` 2–5 ms (direct 0.63–0.81 s). Rebuild about 400 s (estimate).

Release: v0.4

Decides: —

<a id="replication"></a>
### replication

```sql
CREATE TABLE bigbrotr.replication (
  month UInt32, kind UInt16,
  k     UInt32,           -- relays that hold the event
  ins   UInt16,
  delta Int64             -- signed: the sum over ins is the histogram
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, k, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.replication
SELECT month, kind, k, {d}, sum(delta) FROM (
  SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, k_before AS k, toInt64(-1) AS delta
  FROM bigbrotr.day_events WHERE k_before > 0 AND k_after != k_before
  UNION ALL
  SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, k_after AS k, toInt64(1) AS delta
  FROM bigbrotr.day_events WHERE k_after != k_before)
GROUP BY month, kind, k;
```

`k` counts canonical relays, from every source ([#rules](#rules)). The view `bb.replication` has the columns `month, kind, k, n` (`n` = the sum of `delta` over `ins`: events on exactly `k` relays), `relays_collected, relays_covered, as_of`. Every read names its denominator: `bb.replication` adds, per (month, kind), `relays_collected(M)` and `relays_covered(M, K)` as [#coverage](#coverage) defines them, and marks the month "low coverage" below `low_coverage_ratio`. A histogram compared across months without these two numbers would mix network change with collector change.

Questions: q-64. Needs: provenance `all`. Measured: 6.0 MB, 1.68 M rows; 0.07 s per day; rebuild 45.8 s; all months 19 ms (direct 35.0 s). Equal to the direct query after the 16 days, after r2 and after r3. On the test corpus it describes the crawler that collected it, not live propagation.

Release: v0.4

Decides: —

<a id="exclusive"></a>
### exclusive

```sql
CREATE TABLE bigbrotr.exclusive (
  relay UInt32, month UInt32, ins UInt16,
  delta Int64             -- events that this relay alone holds, signed
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.exclusive
SELECT relay, month, {d}, sum(delta) FROM (
  SELECT only_after AS relay, toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, toInt64(1) AS delta
  FROM bigbrotr.day_events WHERE k_after = 1 AND k_before != 1
  UNION ALL
  SELECT only_before AS relay, toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, toInt64(-1) AS delta
  FROM bigbrotr.day_events WHERE k_before = 1 AND k_after > 1)
GROUP BY relay, month;
```

"Only here" means seen on no other collected relay, not "on no other relay". So it is always shown with its denominator: `bb.exclusive` adds `relays_covered` and `relays_collected` for the month in their kind-less form ([#coverage](#coverage)) ("only seen here among 1,301 relays that covered 2026-11"), and below `low_coverage_ratio` the surfaces mark it "low coverage". It is never hidden.

Questions: q-38. Needs: provenance `all`. Measured: 0.42 MB; 0.02 s per day; all months 6 ms (direct 35.6 s). Rebuild about 46 s (estimate).

Release: v0.4

Decides: —

<a id="author-kind"></a>
### author_kind

```sql
CREATE TABLE bigbrotr.author_kind (
  pubkey    FixedString(32),
  kind      UInt16,
  n         SimpleAggregateFunction(sum, UInt64),
  first_ca  SimpleAggregateFunction(min, UInt64),
  last_ca   SimpleAggregateFunction(max, UInt64),
  first_ins SimpleAggregateFunction(min, UInt16)
) ENGINE = AggregatingMergeTree ORDER BY (pubkey, kind)
SETTINGS non_replicated_deduplication_window = 10000, fsync_after_insert = 1, fsync_part_directory = 1,
         storage_policy = 'derived';

INSERT INTO bigbrotr.author_kind
SETTINGS insert_deduplication_token = 'author_kind:{epoch}:{d}',
         max_insert_block_size = 1048449, min_insert_block_size_rows = 1048449,
         min_insert_block_size_bytes = 268402944
SELECT pubkey, kind, count(), min(created_at), max(created_at), {d}
FROM bigbrotr.day_new WHERE readded = 0 GROUP BY pubkey, kind;
```

Questions: q-5 (the kinds of an author), q-7, q-75 (new authors by `first_ins`), q-80 (by kind), q-102, q-103, q-105. Needs: any level, any provenance. Measured: 1.24 GB, 30.3 M rows; 0.67 s per day; rebuild 17.8 s; author summary 2 ms (direct 13 ms); new authors per month 0.68 s (direct 2.03 s); events per pubkey 0.82 s (direct 0.98 s).

Release: v0.4

Decides: —

<a id="coverage"></a>
### coverage_span and coverage_month

The coverage that every count rests on: which windows of `created_at` each canonical relay answered completely, per access and method, and which asked windows it did not answer. One source for the event coverage line, `bb.coverage`, `bigbrotr coverage`, the coverage resource of the API and the denominators of every count by month.

**The denominators.** This section owns them; every other file links here.

- `relays_collected(M)`: the canonical relays that collect read at any time from the start of month M to the cut: a relay with a `sessions` row whose `started` is at or after the start of M, or a `checks` row of collect (`method` = 128, `collect-v1`) with `at` at or after it ([data.md#census-tables](data.md#census-tables)). A relay read today counts for an old month, because a history session can still cover it; a relay that refuses every connection counts too (its `checks` rows).
- `relays_covered(M, K)`: the relays of `relays_collected(M)` whose `coverage_month` row for M (the best of its access and method rows) has `covered_s ≥ 0.9 × window_s` (start value) and K not in `kinds_skipped`. The kind-less form, for counts with no kind (`exclusive`, events per day, active authors): no kind that the configuration stores is in `kinds_skipped`. A month with `window_s = 0` is outside the configured time window and has no denominator.
- `low_coverage_ratio = 0.8` (start value): a month is "low coverage" when `relays_covered / relays_collected` is below it, month-wide, for every count of that month.

So `relays_covered ≤ relays_collected` always holds.

```sql
CREATE TABLE bigbrotr.coverage_span (        -- the merged covering windows of one relay, access and method
  relay  UInt32,                             -- canonical
  access Enum8('anon' = 1, 'auth' = 2),
  method Enum8('req' = 2, 'neg' = 3),
  spans  Array(Tuple(t_from UInt64, t_to UInt64, skipped Array(UInt16))),  -- sorted, disjoint; skipped kinds
  holes  Array(UInt64),                      -- saturated seconds inside the spans
  failed Array(Tuple(t_from UInt64, t_to UInt64, status LowCardinality(String))),  -- asked windows that did not cover, by final status
  as_of  UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (relay, access, method)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

CREATE TABLE bigbrotr.coverage_month (
  relay     UInt32,                          -- canonical
  month     UInt32,                          -- YYYYMM of created_at
  access    Enum8('anon' = 1, 'auth' = 2),
  method    Enum8('req' = 2, 'neg' = 3),
  covered_s UInt32,                          -- seconds of the month inside the spans
  window_s  UInt32,                          -- seconds of the month inside the configured time window (since)
  kinds_skipped Array(UInt16),               -- kinds skipped by any session that covered part of the month
  statuses  Map(LowCardinality(String), UInt32),  -- sessions that asked the month, by final status
  as_of     UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (relay, month, access, method)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';
```

The step of day *d*: the relays (mapped to canonical) of the sessions whose final row has `toDate(ended) = d`; for each of them, read all its closed `req` and `neg` sessions (the `sessions` key starts with `relay`), merge their written windows into spans by the rules of [data.md#sessions](data.md#sessions) (two windows join only when their skipped kinds are equal), put the asked window (the `since` and `until` of the filter) of each session that covered less than it asked into `failed` with its status, and write one `coverage_span` row per (relay, access, method) and the `coverage_month` rows of every month that a session asked, covered or not, with `as_of = d`. So a relay that refused the window 2024 with `refused_age` has a `failed` entry and `coverage_month` rows for 2024 with `covered_s = 0`: presence answers `unknown` with the reason `refused` there, never `not_asked` ([data.md#presence](data.md#presence)). Live sessions never cover: presence needs `req` or `neg`. A removed window (`prune_log`) is cut out of the spans, so it reads `unknown` with the reason `removed`, not covered.

Reads: the coverage line of an event reads `coverage_span` (one row per relay, access and method: about 10,000 rows for 5,000 relays) and tests `created_at` against the spans and the `failed` windows; it never scans `sessions`. An event whose second is in `holes` is tested against `sessions` directly. `relays_collected(M)` reads `sessions` and the `checks` rows of collect since the start of M. Coverage at an earlier cut, and so the denominators of a count with `as_of`, is computed again from `sessions` with `ended` before the cut: sessions are never pruned. Test `coverage_tables_equal_sessions` (v0.4, [code.md#release-tests](code.md#release-tests)) compares both tables, the `failed` windows and the presence reasons with a computation from `sessions`.

Questions: q-58, q-59, q-60. Needs: any level, any provenance. Not measured: the size (relays × months × 4 rows, small), the read of the event coverage line, the read of `relays_collected(M)`, and the cost of the denominators at an earlier cut; all are measured before v0.4.

Release: v0.4 (first set)

Decides: —

<a id="v04"></a>
## The tables that read authors, the current state and time

`author_day`, `active_authors`, `current`, `deletion`, `follows`, `relay_list`, `author_relay` and `overlap` belong to the first set (v0.4); `delay_first`, `relay_lag` and `relay_loss_month` to the second set (v0.5) ([The tables and their sets](#v03)).

Release: v0.4 (first set), v0.5 (second set)

Decides: —

<a id="author-day"></a>
### author_day and active_authors

```sql
CREATE TABLE bigbrotr.author_day (       -- exact set of active authors per day
  day Date, pk8 FixedString(8)
) ENGINE = ReplacingMergeTree ORDER BY (day, pk8)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.author_day
SELECT DISTINCT toDate(toDateTime(least(created_at, 4294967295))) AS day,
       toFixedString(substring(pubkey, 1, 8), 8)
FROM bigbrotr.day_new WHERE readded = 0;

CREATE TABLE bigbrotr.active_authors (   -- exact counts per period, recomputed for the periods day d touched
  period Enum8('day' = 1, 'week' = 2, 'month' = 3),
  start  Date,
  n      UInt64,
  as_of  UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (period, start)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.active_authors
SELECT 'month', toStartOfMonth(day) AS start, uniqExact(pk8), {d}
FROM bigbrotr.author_day
WHERE toStartOfMonth(day) IN (SELECT DISTINCT toStartOfMonth(toDate(toDateTime(least(created_at, 4294967295))))
                              FROM bigbrotr.day_new WHERE readded = 0)
GROUP BY start;                          -- the same for 'day' (start = day) and 'week' (start = toMonday(day))
```

Questions: q-74, q-75 (retention cohorts with `author_kind.first_ins`). Needs: any level, any provenance. Measured `author_day`: 274 MB, 8 B per row; 0.47 s per day; DAU of a month 5 ms (direct 88 ms); MAU over all months 0.60 s (direct 1.07 s). `pk8` collisions at 24.7 M authors: about 1.7 × 10⁻⁵ pairs (estimate). `active_authors` exists because MAU computed with `uniqExact` at read time slowed the writer at 32 clients (measured); a read of `active_authors` is one row. Neither table keeps `ins`, so active authors at an earlier cut cannot be computed again (a late event adds an author to an old day for ever): a request with `as_of` gets `422 invalid-filter`, and a SQL recipe gives the number at a cut from the record ([api.md#cut](api.md#cut)).

Release: v0.4

Decides: —

<a id="current"></a>
### current

```sql
CREATE TABLE bigbrotr.current (
  kind     UInt16,
  pubkey   FixedString(32),
  d        String,                                                   -- '' for replaceable kinds
  w        SimpleAggregateFunction(max, Tuple(UInt64, FixedString(32))),  -- (created_at, bitNot(id))
  versions SimpleAggregateFunction(sum, UInt64)
) ENGINE = AggregatingMergeTree ORDER BY (kind, pubkey, d)
SETTINGS non_replicated_deduplication_window = 10000, fsync_after_insert = 1, fsync_part_directory = 1,
         storage_policy = 'derived';

INSERT INTO bigbrotr.current
SETTINGS insert_deduplication_token = 'current:{epoch}:{d}',
         max_insert_block_size = 1048449, min_insert_block_size_rows = 1048449,
         min_insert_block_size_bytes = 268402944
SELECT kind, pubkey,
       if(kind >= 30000, arrayElement(arrayFilter(t -> t[1] = 'd', tags), 1)[2], '') AS dt,
       max((created_at, bitNot(id))), count()
FROM bigbrotr.day_new
WHERE (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999
       OR (kind BETWEEN 30000 AND 39999 AND level != 'meta'))
  AND created_at <= toUInt64(toUnixTimestamp(arrival)) + 86400     -- the future rule
  AND readded = 0
GROUP BY kind, pubkey, dt;
```

The rules (winner, future rule, marks) are in [data.md#current-state](data.md#current-state). Questions: q-23, q-24, q-25 (also direct), q-26, q-29 (with `deletion`). Needs: any level for replaceable kinds, `lean` or `full` for addressable kinds. Measured: 20,993,745 winners (kind 0: 6,778,477; kind 3: 6,410,641; kind 10002: 1,879,050; addressable: 5,683,855) of 25,652,715 versions; 1.46 GB; 1.31 s per day; rebuild 70.1 s, 38.6 GB; kind 3 equal to the record over all time; latest kind 0 of 10,000 pubkeys 22–26 ms (direct 33–36 ms). Exit test: the latest kind 0 of one author reads in less than 20 ms (start value).

Release: v0.4

Decides: —

<a id="deletion"></a>
### deletion

```sql
CREATE TABLE bigbrotr.deletion (
  tk     Enum8('e' = 1, 'a' = 2, 'v' = 3),   -- id, coordinate, vanish (kind 62)
  target String,                             -- id bytes, 'kind:pubkey:d', or pubkey bytes
  author FixedString(32),
  scope  String,                             -- v: '' for ALL_RELAYS, 'none' with no relay tag, else the relay tags,
                                             --    canonical, sorted, space-separated
  del_ca SimpleAggregateFunction(max, UInt64)
) ENGINE = AggregatingMergeTree ORDER BY (tk, target, author, scope)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.deletion
SELECT if(t[1] = 'e', 'e', 'a') AS tk, if(t[1] = 'e', unhex(t[2]), t[2]) AS target, pubkey, '', max(created_at)
FROM (SELECT * FROM bigbrotr.day_new WHERE kind = 5 AND readded = 0) ARRAY JOIN tags AS t
WHERE t[1] IN ('e', 'a') AND length(t) >= 2 AND (t[1] = 'a' OR length(t[2]) = 64)
GROUP BY tk, target, pubkey;

INSERT INTO bigbrotr.deletion                -- vanish requests (kind 62): the target is the author
SELECT 'v', toString(pubkey), pubkey, scope, max(created_at)
FROM (SELECT pubkey, created_at, arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'relay', tags)) AS r,
             multiIf(length(r) = 0, 'none', has(r, 'ALL_RELAYS'), '', arrayStringConcat(arraySort(r), ' ')) AS scope
      FROM bigbrotr.day_new WHERE kind = 62 AND readded = 0)
GROUP BY pubkey, scope;
-- the job puts each relay tag in canonical form with the URL rules v1 before the insert, as relay_list does
```

A vanish request with `ALL_RELAYS` (empty `scope`) marks the author's earlier events for the whole archive; one with a list of relays marks them only in the reads about those relays ([data.md#current-state](data.md#current-state)). A request with no `relay` tag at all is invalid under NIP-62 and is stored with `scope = 'none'`, which marks nothing; without the first branch of the `multiIf` it would get `''`, the scope of `ALL_RELAYS` (measured on the probe), and one malformed event would hide an author in the whole archive.

The deletions resource reads only existing tables ([api.md#res-stats](api.md#res-stats)): `requests` per month is the count of kind 5 and kind 62 events of that month in `kind_day`; `targets` is the number of distinct targets in `deletion`, by `tk`; `marked` counts current winners with a mark (`deletion` joined with `current`: 8.5 s on the test corpus, measured). It has no `authors` column, because no table gives authors per month. The number of marked events in the whole record is a SQL recipe, not a resource.

Questions: q-29. Needs: `lean` or `full` for kind 5 and kind 62. Measured: 10.1 M rows, 0.49 GB; 0.55 s per day; marks on all 20,993,745 winners in 8.5 s: 84,732 deleted by id, 742,580 by coordinate, 12,534 expired before the test corpus end. Rebuild about 20 s (estimate). The `v` rows are not measured.

Release: v0.4

Decides: —

<a id="follows"></a>
### follows

```sql
CREATE TABLE bigbrotr.follows (dst FixedString(32), src FixedString(32))
ENGINE = MergeTree ORDER BY (dst, src)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

-- after each current step: build a fresh copy, then swap it in, so a read never sees an empty table
CREATE TABLE bigbrotr.follows_next AS bigbrotr.follows;
INSERT INTO bigbrotr.follows_next
SELECT DISTINCT unhex(t[2]) AS dst, e.pubkey AS src
FROM bigbrotr.events AS e ARRAY JOIN e.tags AS t
WHERE e.kind = 3
  AND (e.kind, e.pubkey, e.created_at, e.id) IN
      (SELECT 3, pubkey, w.1, bitNot(w.2)
       FROM (SELECT pubkey, max(w) AS w FROM bigbrotr.current WHERE kind = 3 GROUP BY pubkey))
  AND t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{64}$') AND unhex(t[2]) != e.pubkey;
EXCHANGE TABLES bigbrotr.follows_next AND bigbrotr.follows;
DROP TABLE bigbrotr.follows_next;
```

Rebuilt after each `current` step from the current kind 3 winners: valid 64-hex `p` tags, no self-follows. Mutes are not subtracted: a follow is what the author declared. Questions: q-27, q-81, q-82, q-86 (with `author_relay`). Needs: `lean` or `full` for kind 3. Measured: 50,676,158 edges, 1.64 GB; rebuild 23.0 s; followers of the top pubkey 2–3 ms (direct 6.0 s), 2,259,849 both ways. Followers per pubkey p50 1, p90 48, p99 431, max 2,259,849.

Release: v0.4 (first set)

Decides: —

<a id="relay-list"></a>
### relay_list

```sql
CREATE TABLE bigbrotr.relay_list (
  pubkey FixedString(32),
  url    String,                         -- canonical form by the URL rules
  marker LowCardinality(String)          -- '', 'read', 'write'
) ENGINE = MergeTree ORDER BY (pubkey, url)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

-- input of the step: the r tags of the current kind 10002 winners
SELECT e.pubkey, t[2] AS url, if(length(t) >= 3, t[3], '') AS marker
FROM bigbrotr.events AS e ARRAY JOIN e.tags AS t
WHERE e.kind = 10002
  AND (e.kind, e.pubkey, e.created_at, e.id) IN
      (SELECT 10002, pubkey, w.1, bitNot(w.2)
       FROM (SELECT pubkey, max(w) AS w FROM bigbrotr.current WHERE kind = 10002 GROUP BY pubkey))
  AND t[1] = 'r' AND length(t) >= 2;
```

Rebuilt after each `current` step from the current kind 10002 winners, with the same swap as `follows` (`relay_list_next`, then `EXCHANGE TABLES`). The job reads the input above, puts each URL in canonical form with the URL rules v1 (`core::url`, [census.md#url-rules](census.md#url-rules)), drops the URLs the rules reject and the duplicate rows, and inserts the rest; so `url` joins `relays.url` directly. A marker other than `read` or `write` is stored as `''`. Questions: q-42, q-86. Needs: `lean` or `full` for kind 10002. Measured: 4,977,293 rows, 0.10 GB; rebuild 2.9 s; declared against seen for all authors 7.0 s.

Release: v0.4 (first set)

Decides: —

<a id="author-relay"></a>
### author_relay

```sql
CREATE TABLE bigbrotr.author_relay (
  pk8 FixedString(8), relay UInt32, ins UInt16,
  n   UInt64                             -- new (event, relay) pairs of this author
) ENGINE = ReplacingMergeTree ORDER BY (pk8, relay, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.author_relay
SELECT toFixedString(substring(b.pubkey, 1, 8), 8) AS pk8, p.relay, {d}, count()
FROM bigbrotr.day_pairs AS p
JOIN (SELECT created_at, id, pubkey FROM bigbrotr.day_new
      UNION ALL
      SELECT created_at, id, any(pubkey) FROM bigbrotr.events
      WHERE (created_at, id) IN (SELECT created_at, id FROM bigbrotr.day_events WHERE k_before > 0)
      GROUP BY created_at, id) AS b USING (created_at, id)
WHERE p.mi = {d} AND p.readded = 0
GROUP BY pk8, p.relay;
```

The author comes first in the key because the main read is "relays of an author"; "authors of a relay" was measured fast enough on this key. Questions: q-40, q-42, q-80 (by relay), q-86. Needs: provenance `all`. Measured: 390.3 M rows, 1.34 GB; 2.97 s per day; rebuild 704.7 s, 40.0 GB; relays of an author 4–5 ms (direct 68 ms); distinct authors of a large relay 0.14 s (direct 130.5 s). The authors of old events come from `events` (188 M rows read on the replay day).

Release: v0.4 (first set)

Decides: —

<a id="delay-first"></a>
### delay_first

```sql
CREATE TABLE bigbrotr.delay_first (
  month UInt32, kind UInt16,
  b     Int8,             -- -1: first sighting before created_at; 0: same second; i: 2^(i-1) <= delay < 2^i s
  ins   UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, b, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.delay_first
SELECT toYYYYMM(toDateTime(least(n.created_at, 4294967295))) AS month, n.kind,
       multiIf(e.fs_s < n.created_at, toInt8(-1), e.fs_s = n.created_at, toInt8(0),
               toInt8(floor(log2(e.fs_s - n.created_at)) + 1)) AS b,
       {d}, count()
FROM bigbrotr.day_new AS n
INNER JOIN (SELECT created_at, id, toUInt64(toUnixTimestamp(assumeNotNull(fl))) AS fs_s
            FROM bigbrotr.day_events WHERE fl IS NOT NULL) AS e
        ON e.created_at = n.created_at AND e.id = n.id
WHERE n.readded = 0
GROUP BY month, n.kind, b;
```

From `day_new` joined with `day_events`: the first live arrival minus `created_at` of each new event, in whole seconds. Only local sightings (`src = 0`) of method `live` (and `live_auth`) count: a `req`, `neg` or `import` time says when BigBrotr asked or what an archive wrote, and a time from another installation is not an arrival here ([data.md#sightings](data.md#sightings)). A new event without a live sighting has no delay and is not in the table. Questions: q-32, q-67 (backdated: large b; future: b = -1). Needs: provenance `all`. Measured: 0.65 MB; 0.03 s per day; all months 10 ms (direct 20.6 s). Rebuild about 46 s (estimate).

Release: v0.5

Decides: —

<a id="relay-lag"></a>
### relay_lag

```sql
CREATE TABLE bigbrotr.relay_lag (
  relay UInt32, month UInt32,
  b     Int8,             -- buckets as delay_first, of (first live arrival on this relay − first live arrival anywhere)
  ins   UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, b, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.relay_lag
SELECT p.relay, toYYYYMM(toDateTime(least(p.created_at, 4294967295))) AS month,
       multiIf(lag = 0, toInt8(0), toInt8(floor(log2(lag)) + 1)) AS b, {d}, count()
FROM (SELECT p.relay, p.created_at,
             toUInt64(toUnixTimestamp(assumeNotNull(p.fl))) - toUInt64(toUnixTimestamp(assumeNotNull(e.fl))) AS lag   -- never negative
      FROM bigbrotr.day_pairs AS p
      INNER JOIN bigbrotr.day_events AS e ON e.created_at = p.created_at AND e.id = p.id
      WHERE p.mi = {d} AND p.fl IS NOT NULL AND p.readded = 0) AS p
GROUP BY p.relay, month, b;
```

From `day_pairs` with `mi = d` joined with `day_events`, local live arrivals only, as in `delay_first`: a pair whose first sighting on day *d* has no `live` row is not in the table, and the reference time is the first live arrival anywhere. The lag of a pair is fixed on the day the pair is new; a later, earlier live arrival on another relay does not change it. Questions: q-66. Needs: provenance `all`. Measured: 19 MB; 1.62 s per day; one month 5 ms (direct 4.1 s). Rebuild about 400 s (estimate).

The measurements of `delay_first` and `relay_lag` were taken on the test corpus over all sightings, before the live-only rule; they are an upper bound of the cost. With the rule both tables are empty on the test corpus: its `first_seen` values are crawl times, not arrivals, and a row with method `import` is never an arrival ([data.md#import](data.md#import)). The `fo` and `fl` columns add two nullable timestamps per row to the working tables (cost not measured).

Release: v0.5

Decides: —

<a id="relay-loss-month"></a>
### relay_loss_month

```sql
CREATE TABLE bigbrotr.relay_loss_month (
  relay   UInt32,          -- canonical
  month   UInt32,          -- YYYYMM of the audit that observed the loss
  ins     UInt16,
  gone    UInt64,          -- ids lost: gone transitions plus the n of retention rows
  back    UInt64,          -- back transitions
  audited UInt64           -- ids the audit compared (sessions.compared of the ok audit sessions)
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';
```

The step of day *d* sums, per canonical relay and month of `at`, the `transitions` and `retention` rows and the `compared` of the `ok` audit sessions written on day *d*. "Lost in 30 days" for a relay is `sum(gone)` over the rows of the last 30 days of audits, always shown with `sum(audited)` as its denominator ([data.md#transitions](data.md#transitions)). Events of a kind in the `restricted` set never count as lost, in any session ([data.md#transitions](data.md#transitions)). `bb.relay_loss_month` is the view. Questions: which relays lose data (product question; no catalogue number). Needs: provenance `all` and the audit. Not measured. Open: its size per event and the time of its day step are measured in the audit round of [../EXIT.md#v1.0](../EXIT.md#v1.0) row 15, the first live audit data.

Release: v0.5

Decides: —

<a id="overlap"></a>
### overlap

```sql
CREATE TABLE bigbrotr.overlap (
  r1 UInt32, month UInt32, r2 UInt32,
  n  UInt64,              -- events held by both
  as_of UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (r1, month, r2)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';
-- each pair is stored in both directions, so a read by one relay hits the key
```

Built by the monthly job ([#monthly](#monthly)). `bb.overlap` publishes, per pair and month, `n`, the Jaccard index n / (events(r1) + events(r2) − n) and the containment of r1 in r2, n / events(r1), with events per relay and month from `relay_day`. Groups are not stored: the grouping is a parameter of the read. Default: Jaccard ≥ 0.99 or containment ≥ 0.99, and at least 10,000 shared events (start values); the corrected relay count is the number of groups, and every answer states the parameters it used. Containment is in the default because a mirror that holds only the last year of a relay has a low Jaccard index and a containment of 1. A read for a relay outside the 1,000 of the month runs the direct pair count for that relay and says so ([#monthly](#monthly)). Open: the default thresholds are set on the first months of live data. Questions: q-71, q-72. Needs: provenance `all`. Measured: top 1,000 over all months 27.6 MB one way; top 200 1.5 MB; equal to the bitmap method in every pair; a read is milliseconds. `overlap` keeps only its latest state per month (`as_of`), so a request with `as_of` gets `422 invalid-filter` ([api.md#cut](api.md#cut)).

Release: v0.4 (first set)

Decides: —

<a id="reads"></a>
## Reads

One `bb.*` view per statistics table ([data.md#views](data.md#views)). Each view reads with `FINAL` (or `GROUP BY` the key), sums over `ins`, and adds `as_of` from `derived_state`:

```sql
CREATE VIEW bb.relay_day AS
SELECT r.url AS relay_url, t.relay AS relay, t.day AS day, sum(t.n) AS n,   -- t.relay is canonical
       (SELECT done_ins FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_day') AS as_of
FROM bigbrotr.relay_day AS t FINAL
INNER JOIN bigbrotr.relays AS r ON r.id = t.relay
GROUP BY relay_url, relay, day
COMMENT 'New (event, relay) pairs per relay and created day. Exact as of insert day as_of.';
```

**The cut.** Every statistics answer names the cut it rests on: `ins_max` (the table's `done_ins`), the relay map version (`canon`), the oldest map version of the rows kept for removed months (`canon_removed`, when not 0, [#rebuild](#rebuild)), the import runs whose rows are in the counts (`imports`, the `src` values), the configuration hash of `config_log` and the schema version. The same query with the same cut gives the same number. Relay numbers depend on the relay map, so `canon` is part of the cut. The `cite` string that prints a cut has one format, owned by [api.md#cut](api.md#cut).

**A number as of an insert day T** (q-78) is the same sum with `ins ≤ T`. It is exact for any T after `rolled` (so for any T in the last 90 days) and for the last day of every month up to `rolled` (the roll-up keeps that grain, [#roll-up](#roll-up)), for every per-period table: the tables of the roll-up list, `replication` and `exclusive` included, also after a rebuild ([#rebuild](#rebuild)). The query core accepts it as `as_of` ([api.md#cut](api.md#cut)); in SQL it is `ins ≤ T` on the table. Three tables keep only their latest state and are not exact at an earlier cut: `active_authors` and `overlap` refuse `as_of` (`422 invalid-filter`; a SQL recipe gives the number at a cut from the record), and the coverage tables, so the denominators of a count with `as_of`, are computed again from `sessions` ([#coverage](#coverage)). Test: after a rebuild, `as_of` at each month end gives the same rows as before it.

A relay statistic for a period with provenance `off` reads "not recorded"; a removed window keeps its counts ([#rules](#rules), [data.md#exact-counts](data.md#exact-counts)).

Release: v0.4

Decides: —

<a id="rejected"></a>
## Mechanisms rejected

| Mechanism | Measured reason |
|---|---|
| Insert-time materialized view with `sum` or `count` | Counted twice on a replay: 1,723,310,453 instead of 1,621,771,175; counted the 50,000 repeats of r3; the `sightings` insert went from 40.2 s to 133.0 s with 3 views (3.3×) |
| Insert-time view with `uniqExactState` | Exact, but its state was 9.99 GB, more than `sightings` (9.4 GB) |
| Insert-time view with `uniqCombined64State` | Approximate (1,621,749,069), 5.36 GB |
| Projection `(day, relay)` on `sightings` | Counted twice until a merge: 68,406,780 instead of 67,406,780 after 1 M replayed rows; needs `deduplicate_merge_projection_mode = 'rebuild'`; +53% on a full insert in the probe |
| Refreshable view over a large table | A full recompute at each refresh: 270 s for the `relay_day` query. Allowed only for small recomputes |
| Bitmaps per (month, relay) with an event ordinal | 8.3 GB of state (`relay_bitmap` 2.30 GB + `ev_ord` 5.88 GB) and 14.8 s per day; at 1,000 relays the direct pair count is as fast (9.9 s against 11.1 s for the densest month); all months in one join ran out of memory (41 GB) |
| HLL sketches for active authors | `uniq` 188 MB and `uniqCombined64` 280 MB, with error up to 0.26%; the exact set is 274 MB and reads as fast |
| `pk8` in `sightings` | 0.475 B per row, but "relays of an author" still scans a month |
| Day first in the key of per-relay tables | Relay page 224 ms against 6 ms with the relay first |
| A month seal for correctness | Late rows are normal; `ins` carries correctness instead |
| Merging alias sightings into the target relay at write or import time | A wrong alias decision could never be undone, and a late decision never reached the statistics; the relay map at read time costs nothing measurable ([data.md#canonical](data.md#canonical)) |

Release: v0.4

Decides: R-05, R-08, R-18

<a id="later"></a>
## Later

Definitions fixed now, tables built in the release named.

| What | Definition | Release |
|---|---|---|
| Spread per event | max − min `first_seen` over local `live` sightings (`src = 0`) of an event with k ≥ 2; nearest-rank p50, p95, max per (month, kind). Rows of method `req`, `neg` or `import`, and imported rows, never enter a delay, as in `delay_first` and `relay_lag`. Table form as `delay_first` | v0.8 |
| Selective availability | Sample ids requested again per relay: served (S), not served (N), unknown (U). Report N / (S + N) only with at least 20 classified; unknown is not zero | v0.8 |
| Deletion compliance | Relays that still serve an event after a valid deletion: `deletion` joined with `sightings`, and sessions for "still". A vanish request counts only for the relays of its scope (all relays with `ALL_RELAYS`), and covers the gift wraps (kind 1059) that tag the vanished key with `p` (NIP-62) | v0.8 |
| Events every relay lost | Events whose every relay has a latest loss (a `gone` transition or a retention horizon) with no `back` after it | v0.8 |
| Evidence of censorship | E on k relays, `absent` on R within an `ok` window, kind not skipped ([data.md#presence](data.md#presence)) | v0.8 |
| Relay quality | A = S / (S + F) over time-weighted checks; L = exp(−p50 µs / 10⁶); Q = 0.625 A + 0.375 L, only with at least 5 attempts | v0.10 |
| Ranking | Personalized PageRank with declared seeds: α = 0.85, stop at L1 change below 10⁻⁸ or 256 passes; no output without convergence; percentile normalization; one computation on a graph built from the installation's own record, filled to the size of the test corpus (the test corpus through `gates/corpus/` may fill it), ends in less than 15 minutes (start value) | v0.10 |
| Zap totals | Per receiver (`p`) and per zapped event (`e`), per month: count and sum of msat of the kind 9735 receipts, the amount read from the `bolt11` invoice in the receipt. A receipt without a valid amount is counted apart. The receipt is not checked against the LNURL server of the receiver (that lookup is a later row) | v0.10 |
| Multi-letter tags, client usage | A job on the tags of the day (`client`, `expiration`, `bolt11`, `alt`) | later row (trigger: a user asks) |

Release: v0.8, v0.10, later

Decides: —

<a id="question-map"></a>
## Question map

Every question of the catalogue: the table that serves it, a direct query, or why it is dropped. "Direct" names the record path. Times are measured unless marked.

| q | Question | Answer | Release |
|---|---|---|---|
| q-1 | Event by id | `id_index` → `events` (p95 20.5 ms cold) | v0.1 |
| q-2 | Batch of 1 to 10 k ids | `id_index` → `events`, batched | v0.1 |
| q-3 | Do you have X, since when, on how many relays | `id_index` → `sightings` key | v0.1 |
| q-4 | Event by naddr | `events` key (kind, pubkey) + `d` | v0.1 |
| q-5 | Timeline of an author, all kinds | `by_author` (4–7 ms) | v0.3 |
| q-6 | Author and kind | direct, `events` key | v0.1 |
| q-7 | Summary of an author | `author_kind` (2 ms) | v0.4 |
| q-8 | Activity of an author, 90 days | `by_author` | v0.3 |
| q-9 | Global feed of kind K | `by_time` (2–3 ms) | v0.3 |
| q-10 | All events of kind K in month M | direct, `events` partition and key | v0.1 |
| q-11 | Everything since T | `by_time` per kind, or a `sightings` window (0.06 s per day) | v0.3 |
| q-12 | Content bytes per kind and month | `kind_day` (13 ms) | v0.4 |
| q-13 | Events that cite pubkey P | `tags` #p (1–3 ms) | v0.1 |
| q-14 | Replies, reactions, reposts, zaps of X | `tags` #e | v0.1 |
| q-15 | Hashtag search, daily trend | `tags` #t (count 1–2 ms) | v0.1 |
| q-16 | References to a coordinate, NIP-22 roots | `tags` #a, #A, #E, #I | v0.1 |
| q-17 | Searches by #d | `tags` #d | v0.1 |
| q-18 | Multi-letter tags | dropped now: later row (trigger: a user asks) | later |
| q-19 | Tag plus kind plus author | `tags` key, then `kind` and `pk4` | v0.1 |
| q-20 | Full thread of root X | direct: `tags` #e, then bodies (NIP-10 markers in the body) | v0.1 |
| q-21 | Interaction counts; most followed events per day | `tags` #e count (2–3 ms) | v0.1 |
| q-22 | Reports and mutes against P | `tags` #p with kind 1984 or 10000 | v0.1 |
| q-23 | Latest kind 0 / 3 / 10002 of P | direct with the future rule (1–4 ms); `current` | v0.1, v0.4 |
| q-24 | Latest for 10 k–100 k pubkeys | `current` (22–26 ms for 10 k) | v0.4 |
| q-25 | Latest addressable | direct; `current` | v0.1, v0.4 |
| q-26 | All current kind 0 / 3 / 10002 | `current` | v0.4 |
| q-27 | Followers of P | `follows` (2–3 ms) | v0.4 |
| q-28 | Profile history of P | direct, `events` key | v0.1 |
| q-29 | Deleted, expired, vanished | direct through `tags` (one event); `deletion` + `current` (all) | v0.1, v0.4 |
| q-30 | Relays that still serve deleted events | deletion compliance ([#later](#later)) | v0.8 |
| q-31 | Which relays had E, first seen when | `sightings` key (2.0 ms) | v0.1 |
| q-32 | First sighting anywhere; delay (local live arrivals only) | `sightings` key; distribution in `delay_first` | v0.1, v0.5 |
| q-33 | Is E on R at T | presence rule, `bb.presence` | v0.3 |
| q-34 | Proven absence per access class | presence rule with `sessions.access` | v0.5 |
| q-35 | Spread across relays of a set of events | direct, `sightings` key per event | v0.3 |
| q-36 | Page of an event | direct: `sightings`, `coverage_span`; `transitions` and `retention` from v0.5 | v0.3 |
| q-37 | What do you keep of my relay R | `relay_day` (1–3 ms) | v0.4 |
| q-38 | Events exclusive to R in month M | `exclusive` (6 ms) | v0.4 |
| q-39 | Counts per kind and relay | `relay_kind_month` (15 ms) | v0.4 |
| q-40 | Authors per relay; relays of an author | `author_relay` (4–5 ms; 0.14 s) | v0.4 |
| q-41 | Summary of a relay | `relay_day` + `relay_span` + `relay_kind_month` (2–5 ms); authors from `author_relay` | v0.4 |
| q-42 | Outbox correctness | `relay_list` + `author_relay` (7.0 s for all authors) | v0.4 |
| q-43 | List of relays with state, NIP-11, RTT | `bb.relay`, `relay_latest` | v0.5 |
| q-44 | Health history of R | `relay_health_day`, `checks` | v0.5 |
| q-45 | NIP-11 history, conformance | `checks` (nip11) + `docs` | v0.5 |
| q-46 | Software and versions over time | `relay_health_day.doc` + `docs` | v0.5 |
| q-47 | NIPs declared (NIP-11 `supported_nips`) and NIPs tested (`tested_nips`, [census.md#checks](census.md#checks)) | `relay_latest` + `docs` (declared); the relay documents of [api.md#res-relays](api.md#res-relays) (tested) | v0.5 |
| q-48 | Relays and events per network | `relays.network` + `relay_day` | v0.5 |
| q-49 | Relays online (at least one answered round on the day, `relay_health_day.answered`), new, gone `dormant` per day, with their distinct addresses; the online hours are in `relay_reach` | `relay_health_day`, `relay_state_log` | v0.5 |
| q-50 | TLS expiry, DNS, country, ASN | `checks` + `certs` + `ip_info` | v0.5 |
| q-51 | Relays that ask AUTH, payment, limit writes | `relay_latest` (reasons) + `docs` | v0.5 |
| q-52 | Availability, latency per relay and day | `relay_health_day` | v0.5 |
| q-53 | Behaviour of R toward collection | direct on `sessions` (status counts) | v0.3 |
| q-54 | Build the 30166 of R | `relay_latest` ([nip66.md](nip66.md)) | v0.5 |
| q-55 | The 30166 of other monitors | `tags` #d with kind 30166 | v0.5 |
| q-56 | Census of the monitors | direct on kinds 10166 and 30166 | v0.5 |
| q-57 | Candidate URLs from stored events | discovery job ([census.md#sources](census.md#sources)) | v0.5 |
| q-58 | Coverage of R: windows, holes, skipped kinds | `coverage_span`; direct on `sessions` for an earlier cut | v0.4 |
| q-59 | Coverage matrix per month | `coverage_month` (not measured) | v0.4 |
| q-60 | A count with an honest denominator | the count with `relays_covered` and `relays_collected` from `coverage_month` and `relay_kind_month` | v0.4 |
| q-61 | Completeness against other sets | direct on `sessions` (`found`, `missing`) of NIP-77 history | v0.5 |
| q-62 | Share of lean and meta rows per kind | direct on `events` per partition (`level`); not measured | v0.3 |
| q-63 | Delay of derived tables, watermark | `derived_state`, `batch` | v0.3 |
| q-64 | Replication factor per kind and month | `replication` (19 ms) | v0.4 |
| q-65 | Spread per event, live only | spread table ([#later](#later)) | v0.8 |
| q-66 | Lead ranking (live arrivals only) | `relay_lag` (5 ms per month) | v0.5 |
| q-67 | Publication delay, backdated, future (live arrivals only) | `delay_first` (10 ms) | v0.5 |
| q-68 | Selective availability | availability ([#later](#later)) | v0.8 |
| q-69 | Events that all relays lost | [#later](#later) | v0.8 |
| q-70 | Evidence of censorship | [#later](#later) | v0.8 |
| — | Which relays lose data | `relay_loss_month`, with `audited` as the denominator | v0.5 |
| q-71 | Overlap, Jaccard, groups, corrected count | `overlap` | v0.4 |
| q-72 | Who mirrors my relay R | `overlap` (containment); outside the top 1,000, the direct pair count for R (about 1 s) | v0.4 |
| q-73 | Events per day by kind and class | `kind_day` (20 ms for 90 days) | v0.4 |
| q-74 | Active users per day, week, month | `active_authors`, `author_day` | v0.4 |
| q-75 | New pubkeys, retention cohorts | `author_kind.first_ins` + `author_day` (0.68 s) | v0.4 |
| q-76 | New and unknown kinds per month | direct on `kind_day` (first month of each kind 16 ms) | v0.4 |
| q-77 | Client usage | dropped now: needs the `client` tag (multi-letter); later row | later |
| q-78 | Reproducible numbers at an instant | sums with `ins ≤ T` over `kind_day`, `relay_day` | v0.4 |
| q-79 | Byte share of each kind | `kind_day` | v0.4 |
| q-80 | Concentration of authors per relay or kind | direct on `author_relay`, `author_kind`; not measured | v0.4 |
| q-81 | Follow edges | `follows`; the followed list from the kind 3 winner | v0.4 |
| q-82 | Mutuals, 2-hop set | `follows` by key | v0.4 |
| q-83 | PageRank, NIP-85 | ranking ([#later](#later)) | v0.10 |
| q-84 | Zaps received and sent | counts: `tags` #p and #e with kind 9735 (v0.1); msat totals: zap totals ([#later](#later), v0.10) | v0.1 |
| q-85 | Quality score and ranking of relays | relay quality ([#later](#later)) | v0.10 |
| q-86 | Recommended relays | `follows` + `author_relay`; not measured | v0.4 |
| q-87 | Attestation of a compromised key | `tags` #p with the attestation kind | v0.1 |
| q-88 | Substring search | direct scan of `content` through read-only SQL | v0.3 |
| q-89 | NIP-50 full-text search | text index ([api.md](api.md)) | v0.9 |
| q-90 | Profile search by name or NIP-05 | text index over `current` kind 0 | v0.9 |
| q-91 | Daily rebuild of an analysis | read-only SQL with `ins > last` | v0.3 |
| q-92 | Export of a month | `bigbrotr export` with a month filter ([data.md#export](data.md#export)) | v0.4 |
| q-93 | Daily delta by insert day | `bigbrotr export --after` | v0.4 |
| q-94 | Custom slice, JSONL | `bigbrotr export` | v0.4 |
| q-95 | Provenance of a relay in a file | `bigbrotr export` of `sightings` for one relay | v0.4 |
| q-97 | Graph and ranking in Parquet | export of `follows` and ranks | v0.10 |
| q-102 | Lifetime classes of pubkeys | `author_kind` (first, last) | v0.4 |
| q-103 | Events per pubkey; pubkeys used once | direct on `author_kind` (0.82 s) | v0.4 |
| q-104 | Coverage of the top N relays | direct per month on `sightings` with the top N from `relay_day`; not measured | v0.4 |
| q-105 | Intersections of pubkey sets per kind | `author_kind` (one scan of 1.24 GB); not measured | v0.4 |
| q-106 | RTT distribution, clearnet against Tor | direct on `checks` with `relays.network` | v0.5 |
| q-107 | Monthly share per kind | `kind_day` (13 ms) | v0.4 |

The catalogue has no q-96 and no q-98 to q-101.

Release: v0.1 to v0.10

Decides: —

<a id="not-verified"></a>
## Not verified

- Production disks, a production-size store and live data; every figure at 10 G events is a linear estimate.
- Rebuilds of `relay_kind_month`, `relay_span`, `relay_lag`, `exclusive`, `delay_first`, `author_day`, `deletion`: estimated from tables with the same input.
- The future rule (the test corpus has no future-dated event), the `v` deletion rows, `active_authors`.
- The direct pair count for the top 1,000 relays over all months (one month measured).
- Month-by-month rebuilds at 10 G events.
- The reads marked "not measured" in the question map.
- `coverage_span` and `coverage_month`: size, step time, and the read of the event coverage line.
- `relay_loss_month`, `transitions` and `retention`: no live audit data yet.
- Replay tests r4 to r8, the rebuild with `EXCHANGE TABLES` and the kept months of removed data, the roll-up under the day-job lock.
- The cost of `relays_collected(M)` and of the denominators at an earlier cut.
- That `fsync_part_directory` keeps a statistics part across a real power loss, and the rebuild of the two `sum` tables after a host restart at full size.
- The day pass on a day that touches every month at full density (an audit day), and the size of its key set.
- The `day_new` check on the full `events` key, timed apart from the bodies step.

Release: —

Decides: —
