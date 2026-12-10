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
11. **A statistic says what was measured, and its name claims no more** ([README.md#claims](README.md#claims)). Its name survives a reader who knows Nostr: clients send events to relays, relays do not fetch them, a relay may drop what the NIPs let it drop, and one installation is one point of view. A statement that a relay holds, lacks or is late on an event counts only events that the relay was expected to hold: events whose author declares it ([#write-relay-span](#write-relay-span)), inside covered windows, and with removals classed by cause ([#removal-causes](#removal-causes)). Every number has a named denominator, a count of things, shown with it. An author statistic counts authors only ([README.md#vocabulary](README.md#vocabulary)): no kind 1059 event enters it. Words that assert intent or value ("censorship", "mirror", "quality", "cannot be replaced", "dead", "on purpose", "loses data") name no statistic.

Release: v0.4

Decides: R-08, C-DATA-14

<a id="day-job"></a>
## The job per insert day

`maintain` runs the job. It is the only writer of the statistics tables.

**When a day is closed.** Every writer (the `collect` chain, a running import) writes one `batch` row per acknowledged epoch, with the insert day of its rows ([data.md#postgresql](data.md#postgresql)). Day *d* is closed when the UTC day *d* has ended and every writer that wrote rows on day *d* has an acknowledged batch with `ins > d`, or has stopped. A writer has stopped when nobody holds its lock: the advisory lock of `collect`, or the job lock of `import:<id>` ([data.md#postgresql](data.md#postgresql)). Why this is enough: a writer acknowledges its epochs in order and writes its ClickHouse rows before the commit, so after its first batch of day *d* + 1 no row of day *d* can still come; a writer that starts again after midnight writes day *d* + 1 or later. `maintain` checks at 00:15 UTC (start value) and then every 5 minutes. The day closure runs from v0.3, for the invariant checks of each closed day ([data.md#write-chain](data.md#write-chain)); the statistics steps start at v0.4.

**Discovery.** The same job runs the census pass "links in events" over the new events of day *d* ([census.md#sources](census.md#sources)).

**Order.** Let L be the last closed day. For each day *x* from the lowest `done_ins + 1` of all tables up to L: build the three working tables for *x* once (the day pass below), run the invariant checks of *x*, then run the step of every table whose `done_ins = x − 1`, each followed by its checkpoint ([#checkpoint](#checkpoint)). A table never runs a day at or below its `done_ins`. Inside a day the steps run in the order of this file, with these dependencies: `active_authors` after `author_day`; `follows`, `relay_list` and `write_relay_span` after `current`; `relay_declared` after `relay_list` and `author_relay`; `relay_lag` after `write_relay_span`; `delay_first` before `coverage_span` and `coverage_month`, because it reads the coverage of the days before *d* ([#delay-first](#delay-first)). A table in state `rebuilding` is left out until its rebuild ends.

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
  fl_relay UInt32          -- the relay of that first local live arrival; 0: none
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
       ifNull(argMinIf(relay, fl, fl IS NOT NULL), 0)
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
- **A changed relay count** moves the event in the replication histogram: −1 at `k_before`, +1 at `k_after` (signed deltas). The count "seen only here" is computed again by the monthly job for the month of the event ([#seen-only-here](#seen-only-here)).

Measured late-row test (r3): 300,000 sightings on insert day 20637 for events of month 2023-03 (200,000 on a new relay, 100,000 on relay 7, 50,000 of them already stored). `relay_day` grew by exactly 300,000; the repeated sightings were not counted; `relay_day`, `relay_kind_month`, `replication` and `delay_first` equal the direct query with 0 differences. The pass read one month in 0.67 s. On the earlier definition of "seen only here" (a daily table with signed deltas, restricted kinds in, no split by declared relay) the same test moved the count from 57,139,019 to 57,099,905 (measured on the earlier definition); the monthly form is not measured.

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
| `ReplacingMergeTree` with `ins` in the key | `kind_day`, `relay_day`, `relay_kind_month`, `replication`, `delay_first`, `relay_lag`, `author_relay`, `relay_removal_month` | a re-run writes the same key with the same value |
| Idempotent aggregates or sets | `relay_span`, `deletion`, `author_day`, `active_authors` | `min`, `max` and a set of the same rows give the same result |
| `sum` with an insert token and a pinned block size | `author_kind`, `current` | the second insert with the same token is skipped ([#rules](#rules)) |
| Recomputed for the cells a day touches | `coverage_span`, `coverage_month` | the latest `as_of` replaces the cell |
| Rebuilt as a whole | `follows`, `relay_list`, `write_relay_span`, `relay_declared`, and per month `overlap`, `seen_only_here`, `replication_month` | a full rewrite after its input changes |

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
4. One `INSERT ... SELECT` into `<table>_next` per `created_at` month of the record that still has record rows and that step 5 does not copy, reading `ins ≤ D` with `FINAL` or `GROUP BY` the key, token `'<table>:<epoch>:m<YYYYMM>'`, the block size pinned ([#rules](#rules)). The rows are exactly those that the day job and the roll-up would have written: tables keyed by the first `ins` of a key get that `ins`, rolled up as [#roll-up](#roll-up) does for the insert days up to `rolled`. The signed-delta table `replication` writes, per event, one delta at each first-insert day on which its relay count changed (rolled up the same way), so their history before D is rebuilt too.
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

The token matters only on the tables with `non_replicated_deduplication_window` (the `sum` tables); elsewhere it is ignored and a repeated month replaces itself. A rebuild that stops is started again from step 1 with a new epoch. `overlap`, `seen_only_here` and `replication_month` are rebuilt by running the monthly job for every month; `follows`, `relay_list`, `write_relay_span` and `relay_declared` by their own step.

**Locators** (`id_index`, `tags`, `by_time`, `by_author`) take steps 1, 3, 4 and 7 directly on the table (after a `TRUNCATE`) with two changes: step 4 reads every row of `events` in the month, with no `ins` limit and no token, because the chain keeps writing the locators during the rebuild (a duplicate row merges away); and their `derived` row is used only for `state`. While `state = 'rebuilding'`, a miss in the locator answers "index incomplete", as with an open mark ([data.md#locators](data.md#locators)).

Why per month: all sightings of an event share its `created_at`, so a month is exact on its own, and a one-pass rebuild of `relay_day` or `author_relay` needed 34 to 40 GB of memory on the test corpus (measured).

When a table is rebuilt:

| Trigger | Tables |
|---|---|
| a migration adds or changes the table | that table |
| a relay map reload ([data.md#canonical](data.md#canonical)) | every table with a relay column: `relay_day`, `relay_kind_month`, `relay_span`, `replication`, `seen_only_here`, `replication_month`, `author_relay`, `relay_declared`, `relay_lag`, `overlap`, `coverage_span`, `coverage_month`, `relay_removal_month` |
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

Tables: `kind_day`, `relay_day`, `relay_kind_month`, `replication`, `delay_first`, `relay_lag`, `author_relay`, `relay_removal_month`.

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

Three tables need the whole set of relays of each event of a month, so one job builds them per month, not per day: `overlap` (every pair of relays of an event), `seen_only_here` (the events of exactly one relay, [#seen-only-here](#seen-only-here)) and `replication_month` (relays per event counted after removals and over content groups, [#replication-month](#replication-month)).

- It runs for month M on the first closed day after M ends.
- It runs again for M when `relay_day` shows that M got at least 1% more (event, relay) pairs since its last run, or when `relay_removal_month` shows that the relays removed at least 1% of the month's pairs since then (start values).
- `overlap` covers the 1,000 relays with the most events in M (from `relay_day`). For a relay outside them, a read of `overlap` runs the direct pair count of that one relay against all others for M (about 1 s for a large relay on the test corpus, measured), and the answer says which form answered ([#overlap](#overlap)). `seen_only_here` and `replication_month` cover every relay.
- It reads M in slices of `created_at` days, at most 200 M sightings per slice (start value), and sums the counts. A slice is exact, because all sightings of an event share its `created_at`.
- Each table keeps only its latest state per month (`as_of`), so a request with `as_of` gets `422 invalid-filter` ([api.md#cut](api.md#cut)).

Measured: top 1,000, densest month 2026-03, direct pair count 9.9 s and 12.8 GB; top 200, all 267 months, 83.5 s. At 10 G events a dense month has about 18 times the sightings of 2026-03: about 3 min (estimate, linear).

Open: the 1% re-run thresholds and the slice size are start values; the first live month sets them. The cost of `seen_only_here` and `replication_month` in the slice read is not measured.

Release: v0.4

Decides: R-05

<a id="v03"></a>
## The tables and their sets

Two sets, by release. Every table reads only the record, so a set follows what its first user needs, not a dependency.

| Set | Release | Tables | Size on the test corpus | Job per day |
|---|---|---|---|---|
| first | v0.4 | `kind_day`, `relay_day`, `relay_kind_month`, `relay_span`, `replication`, `author_kind`, `coverage_span`, `coverage_month`, `author_day`, `active_authors`, `current`, `deletion`, `follows`, `relay_list`, `write_relay_span`, `author_relay`, `relay_declared`; monthly: `overlap`, `seen_only_here`, `replication_month` (its `content_groups` count) | 6.80 GB, 40.6 B per event (measured on the earlier set, which held a daily `exclusive` table of 0.42 MB in place of `seen_only_here`, and `author_day` with kind 1059 rows; coverage tables, `write_relay_span`, `relay_declared`, `seen_only_here` and `replication_month` not measured) | shared pass 45.4 s + steps 7.22 s (measured on the earlier set: 0.05 + 0.43 + 0.55 + 0.13 + 0.07 + 0.02 + 0.67 + 0.47 + 1.31 + 0.55 + 2.97, the 0.02 s of the daily `exclusive` step included), plus 26 s to rebuild `follows` and `relay_list` after `current` (measured); `write_relay_span` and `relay_declared` not measured |
| second | v0.5 | `delay_first`, `relay_lag`, `relay_removal_month`; the `held_at_last_audit` count of `replication_month` | 0.02 GB, 0.1 B per event (measured on the earlier definitions of `delay_first` and `relay_lag`; `relay_removal_month` not measured) | steps 1.65 s (measured on the earlier definitions: 0.03 + 1.62) |

Why `follows`, `relay_list`, `write_relay_span`, `author_relay` and `relay_declared` are in the first set: the v0.4 author document and its outbox check read them ([api.md#res-author](api.md#res-author)), and they cost little: `author_relay` 2.97 s per day, `follows` and `relay_list` 26 s per `current` step (measured). `delay_first` and `relay_lag` stay in the second set, so `stats delay` and the lag part of `stats relay` are v0.5.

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

`k` counts canonical relays, from every source ([#rules](#rules)), that were seen holding the event at any time: a relay that served or announced it once counts, also after it removed it. So the statistic is named "relays seen holding at any time". Two counts sit beside it in `replication_month` ([#replication-month](#replication-month)): "held at last audit" (k less the relays whose latest removal has no `back` after it) and the same k counted over distinct content groups ([#overlap](#overlap)), because one operator often runs many relay addresses on one database and an aggregator holds what other relays hold. The view `bb.replication` has the columns `month, kind, k, n` (`n` = the sum of `delta` over `ins`: events seen on exactly `k` relays at any time), `relays_collected, relays_covered, weighted_ratio, as_of`. Every read names its denominator: `bb.replication` adds, per (month, kind), `relays_collected(M)`, `relays_covered(M, K)` and `weighted_ratio(M, K)` as [#coverage](#coverage) defines them, and marks the month "low coverage" below `low_coverage_ratio`. A histogram compared across months without these numbers would mix network change with collector change.

Questions: q-64. Needs: provenance `all`. Measured: 6.0 MB, 1.68 M rows; 0.07 s per day; rebuild 45.8 s; all months 19 ms (direct 35.0 s). Equal to the direct query after the 16 days, after r2 and after r3. On the test corpus it describes the crawler that collected it, not when clients sent the events.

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

`author_kind` keeps every key and kind, kind 1059 included, so the gift-wrap keys can be counted. Every author read leaves the kind 1059 rows out ([README.md#vocabulary](README.md#vocabulary)): a key with only kind 1059 rows is in no author answer, and a key with other rows is counted without its kind 1059 rows. The reads:

```sql
-- New authors per created_at month (q-75): the entry of an author is the month of its first created_at
SELECT toYYYYMM(toDateTime(least(first_ca, 4294967295))) AS month, count() AS new_authors
FROM (SELECT pubkey, min(first_ca) AS first_ca FROM bigbrotr.author_kind WHERE kind != 1059 GROUP BY pubkey)
GROUP BY month;

-- New to this installation per insert month: the only use of first_ins, always with this name
SELECT toYYYYMM(toDate(first_ins)) AS month, count() AS new_to_this_installation
FROM (SELECT pubkey, min(first_ins) AS first_ins FROM bigbrotr.author_kind WHERE kind != 1059 GROUP BY pubkey)
GROUP BY month;

-- Gift-wrap keys: every row of the key is kind 1059
SELECT count() AS gift_wrap_keys
FROM (SELECT pubkey FROM bigbrotr.author_kind GROUP BY pubkey HAVING min(kind) = 1059 AND max(kind) = 1059);
```

"New authors in month M" is on the `created_at` axis, the axis of `author_day`, so a retention cohort enters and is active on one axis. It is shown with the kind-less coverage denominator of M ([#coverage](#coverage)): a month that few relays covered has fewer new authors. `first_ins` is the day this installation first stored an event of the key: on a new installation every history walk makes old authors new to it, so it is published only as "new to this installation", never as "new authors". Authors measured on the test corpus: 24,681,122 keys, of which 8,575,041 (34.7%) are gift-wrap keys, so 16,106,081 authors (measured with DuckDB on the test corpus).

Questions: q-5 (the kinds of an author), q-7, q-75 (new authors by the first `created_at`), q-80 (by kind), q-102, q-103, q-105. Needs: any level, any provenance. Measured: 1.24 GB, 30.3 M rows; 0.67 s per day; rebuild 17.8 s; author summary 2 ms (direct 13 ms); new authors per month by `first_ins` 0.68 s (direct 2.03 s; the read by `first_ca` not measured); events per pubkey 0.82 s (direct 0.98 s).

Release: v0.4

Decides: —

<a id="coverage"></a>
### coverage_span and coverage_month

The coverage that every count rests on: which windows of `created_at` each canonical relay answered completely, per access and method, and which asked windows it did not answer. One source for the event coverage line, `bb.coverage`, `bigbrotr coverage`, the coverage resource of the API and the denominators of every count by month.

**The denominators.** This section owns them; every other file links here.

- `relays_collected(M)`: the canonical relays that collect read at any time from the start of month M to the cut: a relay with a `sessions` row whose `started` is at or after the start of M, or a `checks` row of collect (`method` = 128, `collect-v1`) with `at` at or after it ([data.md#census-tables](data.md#census-tables)). A relay read today counts for an old month, because a history session can still cover it; a relay that refuses every connection counts too (its `checks` rows).
- `relays_covered(M, K)`: the relays of `relays_collected(M)` that could have held events of M and whose sessions covered M: their `coverage_month` row for M (the best of its access and method rows) has `covered_s ≥ 0.9 × window_s` (start value) and K not in `kinds_skipped`; their `relay_span.first_ca` is at or before the end of M (a relay whose oldest event is younger than M held nothing of M); and no `retention` row of the relay, as of the cut, has a range `[t_from, t_min)` that meets M (the relay keeps nothing of that part of M). The kind-less form, for counts with no kind (`seen_only_here`, events per day, active authors, new authors): no kind that the configuration stores is in `kinds_skipped`. A month with `window_s = 0` is outside the configured time window and has no denominator.
- `weighted_ratio(M, K)`: the same ratio weighted by events. The weight of a relay is its events in `relay_day` over the 3 `created_at` months before M (start value); `weighted_ratio` is the weight of the covered relays over the weight of the collected relays. It is `null` when the collected relays have no events in those 3 months. Why: a month whose three largest relays are not covered has a fine relay ratio and has lost most of its events; the count of relays cannot show it.
- `low_coverage_ratio = 0.8` (start value): a month is "low coverage" when `relays_covered / relays_collected` or `weighted_ratio` is below it, month-wide, for every count of that month.

So `relays_covered ≤ relays_collected` always holds. The test `coverage_tables_equal_sessions` holds a relay whose first event is younger than M and a relay with a retention horizon inside M; both are collected and not covered for M.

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

`author_day`, `active_authors`, `current`, `deletion`, `follows`, `relay_list`, `write_relay_span`, `author_relay`, `relay_declared` and the monthly tables `overlap`, `seen_only_here` and `replication_month` belong to the first set (v0.4); `delay_first`, `relay_lag` and `relay_removal_month` to the second set (v0.5) ([The tables and their sets](#v03)). [Removal causes](#removal-causes) is the rule that every count of copies that are gone follows.

Release: v0.4 (first set), v0.5 (second set)

Decides: —

<a id="author-day"></a>
### author_day and active_authors

```sql
CREATE TABLE bigbrotr.author_day (       -- exact set of active authors per day (no kind 1059 event)
  day Date, pk8 FixedString(8)
) ENGINE = ReplacingMergeTree ORDER BY (day, pk8)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.author_day
SELECT DISTINCT toDate(toDateTime(least(created_at, 4294967295))) AS day,
       toFixedString(substring(pubkey, 1, 8), 8)
FROM bigbrotr.day_new WHERE readded = 0 AND kind != 1059;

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
                              FROM bigbrotr.day_new WHERE readded = 0 AND kind != 1059)
GROUP BY start;                          -- the same for 'day' (start = day) and 'week' (start = toMonday(day))
```

An author is active on day D when it has a stored event with `created_at` on D that is not a kind 1059 gift wrap: every key in `author_day` is an author ([README.md#vocabulary](README.md#vocabulary)), and no gift-wrap key is. Why: NIP-59 signs each wrap with a fresh random key, and one NIP-17 message makes two or more wraps. On the test corpus the monthly active keys of April 2026 are 2,141,660 with the kind 1059 events and 302,262 authors without them (measured with DuckDB), so a count with the wraps is 7.1 times the authors. The active-authors document carries `gift_wrap_keys`, the keys whose every stored event is kind 1059, from `author_kind` ([#author-kind](#author-kind)).

Questions: q-74, q-75 (retention cohorts: entry by the first `created_at` of the author from `author_kind`, activity from `author_day`, one axis). Needs: any level, any provenance. Measured `author_day`: 274 MB, 8 B per row, with the kind 1059 rows (measured on the earlier definition); without them 25,751,235 rows of (day, key) in place of 34,327,850 (measured with DuckDB on the test corpus), about 206 MB (estimate at 8 B per row); 0.47 s per day; DAU of a month 5 ms (direct 88 ms); MAU over all months 0.60 s (direct 1.07 s) (times measured on the earlier definition). `pk8` collisions at 16.1 M authors: about 7.0 × 10⁻⁶ pairs (estimate). `active_authors` exists because MAU computed with `uniqExact` at read time slowed the writer at 32 clients (measured); a read of `active_authors` is one row. Neither table keeps `ins`, so active authors at an earlier cut cannot be computed again (a late event adds an author to an old day for ever): a request with `as_of` gets `422 invalid-filter`, and a SQL recipe gives the number at a cut from the record ([api.md#cut](api.md#cut)).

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

The deletions resource reads only existing tables ([api.md#res-stats](api.md#res-stats)): `requests` per month is the count of kind 5 and kind 62 events of that month in `kind_day`; `targets` counts only the targets of the same author, because NIP-09 makes a request for another author's event invalid; `marked` counts current winners with a mark (`deletion` joined with `current`: 8.5 s on the test corpus, measured). The same-author rule of `targets`, by `tk`:

- `e`: the stored event with the target id has the request's author. The read joins the `e` rows of `deletion` with `id_index` (the `created_at` and kind of each id) and then the `events` key `(kind, author, created_at, id)`. A target id that is not stored counts apart, as `id_not_stored`: its author is not known.
- `a`: the pubkey part of the coordinate `kind:pubkey:d` equals the author.
- `v`: the target is the author, always. It has no `authors` column, because no table gives authors per month. The number of marked events in the whole record is a SQL recipe, not a resource.

Questions: q-29. Needs: `lean` or `full` for kind 5 and kind 62. The read of `targets` with the same-author rule is not measured. Measured: 10.1 M rows, 0.49 GB; 0.55 s per day; marks on all 20,993,745 winners in 8.5 s: 84,732 deleted by id, 742,580 by coordinate, 12,534 expired before the test corpus end. Rebuild about 20 s (estimate). The `v` rows are not measured.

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

<a id="write-relay-span"></a>
### write_relay_span

"R is a declared write relay of event E" means: the kind 10002 version of E's author that held at `created_at(E)` lists R with no marker or with the `write` marker (NIP-65). A version holds from its `created_at` to the `created_at` of the author's next stored version; the newest has no end. Every statement that a relay holds, lacks or is late on an event of an author reads this table: the event document (`write_relays`), the outbox check, the arrival delay of copies on a relay (`relay_lag`), "seen only here", selective absence and the order of the seed list. Nothing judges an old event against the author's current list.

```sql
CREATE TABLE bigbrotr.write_relay_span (
  pubkey     FixedString(32),
  url        String,          -- a write relay of the version, canonical by the URL rules v1; '' on the row of the version itself
  t_from     UInt64,          -- created_at of the version
  t_to       UInt64,          -- created_at of the author's next competing version; 18446744073709551615: none
  list       FixedString(32), -- id of the version
  tags_known UInt8            -- 0: the version is stored at meta, so its relays are not known
) ENGINE = MergeTree ORDER BY (pubkey, url, t_from)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

-- input of the step: every competing kind 10002 version, with the created_at of the next one
WITH v AS (
  SELECT e.pubkey AS pubkey, e.created_at AS created_at, e.id AS id, argMax(e.tags, e.level) AS tags,
         max(e.level) AS level, min(e.ins) AS ins
  FROM bigbrotr.events AS e WHERE e.kind = 10002
  GROUP BY e.pubkey, e.created_at, e.id),
a AS (
  SELECT created_at, id, min(first_seen) AS fs FROM bigbrotr.sightings
  WHERE (created_at, id) IN (SELECT created_at, id FROM v)
  GROUP BY created_at, id),
c AS (
  SELECT v.pubkey AS pubkey, v.created_at AS created_at, v.id AS id, v.tags AS tags, v.level AS level,
         leadInFrame(v.created_at, 1, toUInt64(18446744073709551615))
           OVER (PARTITION BY v.pubkey ORDER BY v.created_at ASC, v.id DESC
                 ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) AS t_to
  FROM v LEFT JOIN a ON a.created_at = v.created_at AND a.id = v.id
  WHERE v.created_at <= toUInt64(toUnixTimestamp(ifNull(a.fs, toDateTime64(toDate(v.ins) + 1, 3, 'UTC')))) + 86400)
SELECT pubkey, '' AS url, created_at AS t_from, t_to, id AS list, toUInt8(level != 'meta') AS tags_known FROM c
UNION ALL
SELECT pubkey, t[2], created_at, t_to, id, 1 FROM c ARRAY JOIN tags AS t
WHERE level != 'meta' AND t[1] = 'r' AND length(t) >= 2 AND (length(t) = 2 OR t[3] IN ('', 'write'))
SETTINGS join_use_nulls = 1;
```

Rebuilt after each `current` step, with the swap of `follows` (`write_relay_span_next`, then `EXCHANGE TABLES`). The job reads the input above, puts each `url` but `''` in canonical form with the URL rules v1, drops the URLs the rules reject and the duplicate rows, and inserts the rest, as `relay_list` does. The rules of a version are those of [data.md#current-state](data.md#current-state): the future rule (a version more than 86,400 s after its arrival does not compete) and the order (at equal `created_at` the lowest id wins, so the other version gets an empty span, `t_to = t_from`).

The read, for author P, relay R and instant T (a `created_at`):

```sql
SELECT multiIf(countIf(url = '') = 0, 'unknown',        -- no_list: no stored version held T
               max(tags_known) = 0, 'unknown',          -- list_not_kept: the version is stored at meta
               countIf(url != '') > 0, 'yes', 'no') AS declared
FROM bigbrotr.write_relay_span
WHERE pubkey = {P} AND t_from <= {T} AND {T} < t_to
  AND (url = '' OR url IN (SELECT url FROM bigbrotr.relays
                           WHERE dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) = {R}));
```

The answer is `yes`, `no` or `unknown` with one reason: `no_list` or `list_not_kept`. The read maps `url` through `relays` and the relay map, so a URL that is an alias counts for its canonical relay. **Limit, stated wherever the table is used: only the kind 10002 versions that this installation stored count.** A version that no relay of the installation served is not known, and the version before it then holds longer than it did. Questions: q-36 (the event page), q-42, q-66, q-38. Needs: `lean` or `full` for kind 10002; a version at `meta` makes its span `unknown`. Measured on the test corpus (DuckDB): 3,963,703 stored kind 10002 versions of 1,881,571 authors, with 8,065,427 write relays (no marker or `write`), so about 12.0 M rows before the URL rules drop and merge some (estimate). Size, rebuild time and read time not measured.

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
WHERE p.mi = {d} AND p.readded = 0 AND p.kind != 1059   -- authors only
GROUP BY pk8, p.relay;
```

The author comes first in the key because the main read is "relays of an author"; "authors of a relay" was measured fast enough on this key. Pairs of kind 1059 events are left out, so every `pk8` is an author ([README.md#vocabulary](README.md#vocabulary)). Questions: q-40, q-42, q-80 (by relay), q-86. Needs: provenance `all`. Measured (on the earlier definition, with the kind 1059 pairs): 390.3 M rows, 1.34 GB; 2.97 s per day; rebuild 704.7 s, 40.0 GB; relays of an author 4–5 ms (direct 68 ms); distinct authors of a large relay 0.14 s (direct 130.5 s). The authors of old events come from `events` (188 M rows read on the replay day).

Release: v0.4 (first set)

Decides: —

<a id="relay-declared"></a>
### relay_declared

For each relay: how many of the (event, relay) pairs of its authors come from authors that list the relay in their current kind 10002 (any marker). The outbox check reads it to leave out the relays that hold an author's events because other people's clients send them there: aggregators, and the inbox relays that NIP-65 clients write replies to ([api.md#res-author](api.md#res-author)).

```sql
CREATE TABLE bigbrotr.relay_declared (
  relay    UInt32,          -- canonical
  events   UInt64,          -- (event, relay) pairs of authors on this relay, from author_relay
  declared UInt64           -- of them, the pairs of authors whose current kind 10002 lists the relay
) ENGINE = MergeTree ORDER BY relay
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

-- after each relay_list step: build relay_declared_next, then swap it in, as follows
INSERT INTO bigbrotr.relay_declared_next
SELECT ar.relay, sum(ar.n), sumIf(ar.n, d.relay IS NOT NULL)
FROM (SELECT pk8, relay, sum(n) AS n FROM bigbrotr.author_relay GROUP BY pk8, relay) AS ar
LEFT JOIN (SELECT DISTINCT toFixedString(substring(l.pubkey, 1, 8), 8) AS pk8,
                  dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.id), r.id) AS relay
           FROM bigbrotr.relay_list AS l INNER JOIN bigbrotr.relays AS r ON r.url = l.url) AS d
       ON d.pk8 = ar.pk8 AND d.relay = ar.relay
GROUP BY ar.relay
SETTINGS join_use_nulls = 1;
```

`declared / events` is the declared share of a relay. Questions: q-42. Needs: provenance `all`, `lean` or `full` for kind 10002. Cost: about 7.0 s per rebuild (estimate: the measured query "declared against seen for all authors" reads the same rows). `pk8` collisions are as in `author_relay`.

Release: v0.4 (first set)

Decides: —

<a id="delay-first"></a>
### delay_first

```sql
CREATE TABLE bigbrotr.delay_first (
  month UInt32, kind UInt16,
  b     Int8,             -- -1: first live arrival before created_at; 0: same second; i: 2^(i-1) <= delay < 2^i s
  late  Enum8('no' = 0, 'unclassified' = 1, 'sync' = 2, 'backdated' = 3),
  ins   UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, b, late, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.delay_first
WITH e AS (
  SELECT n.created_at AS created_at, n.id AS id, n.kind AS kind, assumeNotNull(de.fl) AS fl, de.fl_relay AS fl_relay,
         toInt64(toUnixTimestamp(assumeNotNull(de.fl))) - toInt64(n.created_at) AS delay
  FROM bigbrotr.day_new AS n
  INNER JOIN bigbrotr.day_events AS de ON de.created_at = n.created_at AND de.id = n.id
  WHERE n.readded = 0 AND n.kind != 1059 AND de.fl IS NOT NULL),
burst AS (     -- sync: at least 20 late first live arrivals on one relay in one UTC minute
  SELECT fl_relay, toStartOfMinute(fl) AS m FROM e WHERE delay >= 3600
  GROUP BY fl_relay, m HAVING count() >= 20),
covered AS (   -- backdated: a session of another relay covered created_at and ended before the insert day
  SELECT DISTINCT e.created_at, e.id
  FROM e CROSS JOIN (SELECT relay, spans, holes FROM bigbrotr.coverage_span FINAL) AS c
  WHERE e.delay >= 3600 AND c.relay != e.fl_relay AND NOT has(c.holes, e.created_at)
    AND arrayExists(sp -> sp.1 <= e.created_at AND e.created_at < sp.2 AND NOT has(sp.3, e.kind), c.spans))
SELECT toYYYYMM(toDateTime(least(e.created_at, 4294967295))) AS month, e.kind AS kind,
       multiIf(e.delay < 0, toInt8(-1), e.delay = 0, toInt8(0), toInt8(floor(log2(e.delay)) + 1)) AS b,
       multiIf(e.delay < 3600, 'no',
               (e.fl_relay, toStartOfMinute(e.fl)) IN (SELECT fl_relay, m FROM burst), 'sync',
               (e.created_at, e.id) IN (SELECT created_at, id FROM covered), 'backdated',
               'unclassified') AS late,
       {d}, count()
FROM e
GROUP BY month, kind, b, late;
```

From `day_new` joined with `day_events`: the first live arrival minus `created_at` of each new event, in whole seconds. Only local sightings (`src = 0`) of method `live` (and `live_auth`) count: a `req`, `neg` or `import` time says when BigBrotr asked or what an archive wrote, and a time from another installation is not an arrival here ([data.md#sightings](data.md#sightings)). A new event without a live sighting has no delay and is not in the table. Kind 1059 is left out: NIP-59 sets the `created_at` of a wrap up to 2 days in the past by design of the protocol, so its delay says nothing. Every surface shows the table by kind.

**Late first live arrival.** An arrival with a delay of at least 1 h (start value) is a late first live arrival. A late arrival has three common causes that are not backdating: NIP-59 dates, a rebroadcast or relay sync of old events that this installation never stored, and history coverage that is partial. So `late` classes it, in this order:

- `sync`: the relay of the first live arrival (`fl_relay`) delivered at least 20 late first live arrivals in the same UTC minute (start values): a burst of old `created_at` values is a sync or a rebroadcast.
- `backdated`: a history session of another relay covered `created_at(E)` for its kind, outside a saturated second, and ended before the insert day of E, so before E arrived anywhere. That relay was asked for E's time and did not have E: the event was signed with a `created_at` before it existed on that relay. The step reads `coverage_span` before the coverage step of day *d* updates it (the order rule of [#day-job](#day-job)); E is new on day *d*, so no relay had a sighting of E before that day. A session that ended on day *d* before the arrival is not used.
- `unclassified`: the rest.

`b = -1` is a first live arrival before `created_at`: the event is dated in the future of its arrival. A rebuild takes the sessions with `ended` before the first insert day of each event from `sessions`, which are never pruned. Questions: q-32, q-67 (late first live arrival by class: large b; future: b = -1). Needs: provenance `all`. Measured (on the earlier definition, without `late`): 0.65 MB; 0.03 s per day; all months 10 ms (direct 20.6 s). Rebuild about 46 s (estimate). The cost of the `covered` join is not measured.

Release: v0.5

Decides: —

<a id="relay-lag"></a>
### relay_lag

```sql
CREATE TABLE bigbrotr.relay_lag (
  relay UInt32, month UInt32,
  b     Int8,             -- 0: lag < 1 ms; i: 2^(i-1) <= lag < 2^i ms, lag = first live arrival on this relay − first live arrival anywhere
  ins   UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, b, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

INSERT INTO bigbrotr.relay_lag
WITH a AS (    -- the author of each event of day_pairs, as in author_relay
  SELECT created_at, id, pubkey FROM bigbrotr.day_new
  UNION ALL
  SELECT created_at, id, any(pubkey) FROM bigbrotr.events
  WHERE (created_at, id) IN (SELECT created_at, id FROM bigbrotr.day_events WHERE k_before > 0)
  GROUP BY created_at, id),
w AS (         -- declared write relays, canonical
  SELECT w.pubkey AS pubkey, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.id), r.id) AS relay,
         w.t_from AS t_from, w.t_to AS t_to
  FROM bigbrotr.write_relay_span AS w INNER JOIN bigbrotr.relays AS r ON r.url = w.url
  WHERE w.url != '')
SELECT p.relay, toYYYYMM(toDateTime(least(p.created_at, 4294967295))) AS month,
       multiIf(p.lag_ms = 0, toInt8(0), toInt8(floor(log2(p.lag_ms)) + 1)) AS b, {d}, count()
FROM (SELECT p.relay AS relay, p.created_at AS created_at, a.pubkey AS pubkey,
             dateDiff('millisecond', assumeNotNull(e.fl), assumeNotNull(p.fl)) AS lag_ms   -- never negative
      FROM bigbrotr.day_pairs AS p
      INNER JOIN bigbrotr.day_events AS e ON e.created_at = p.created_at AND e.id = p.id
      INNER JOIN a ON a.created_at = p.created_at AND a.id = p.id
      WHERE p.mi = {d} AND p.fl IS NOT NULL AND p.readded = 0) AS p
INNER JOIN w ON w.pubkey = p.pubkey AND w.relay = p.relay
WHERE w.t_from <= p.created_at AND p.created_at < w.t_to
GROUP BY p.relay, month, b;
```

The statistic is named "arrival delay of copies on R, measured from this host". Clients send events to relays, and relays do not fetch them, so a copy that reaches R late was sent late, by the author's client or by someone who sent it again. So the table counts only the pairs whose author declares R as a write relay at `created_at` ([#write-relay-span](#write-relay-span)): the copies that the author's client is expected to send to R. The lag is in milliseconds, from the first local live arrival anywhere to the first local live arrival on R, as in `delay_first`: a pair whose first sighting on day *d* has no `live` row is not in the table. It holds the network distance from this host to each relay, and only relays with a live socket enter it ([collect.md#relays](collect.md#relays)). The lag of a pair is fixed on the day the pair is new; a later, earlier live arrival on another relay does not change it. Questions: q-66. Needs: provenance `all`, `lean` or `full` for kind 10002. Measured (on the earlier definition, in whole seconds over every pair): 19 MB; 1.62 s per day; one month 5 ms (direct 4.1 s). Rebuild about 400 s (estimate). The join with `write_relay_span` is not measured.

The measurements of `delay_first` and `relay_lag` were taken on the test corpus over all sightings, before the live-only rule; they are an upper bound of the cost. With the rule both tables are empty on the test corpus: its `first_seen` values are crawl times, not arrivals, and a row with method `import` is never an arrival ([data.md#import](data.md#import)). The `fo` and `fl` columns add two nullable timestamps per row to the working tables (cost not measured).

Release: v0.5

Decides: —

<a id="removal-causes"></a>
### Removal causes

A relay may drop events that the NIPs let it drop: an older version of a replaceable or addressable event (NIP-01), an event its author deleted (NIP-09) or vanished (NIP-62), an expired event (NIP-40), and every event past its retention. So every statistic that counts a copy that is gone (a `gone` transition, or an id below a `retention` horizon, [data.md#transitions](data.md#transitions)) classes it by cause. The statistics job computes the cause from the record, the first that holds, in this order:

| Cause | When |
|---|---|
| `retention` | the id is below a horizon of the relay: a `retention` row |
| `superseded` | a newer version of the same coordinate is stored: `current` holds a winner after (`created_at`, id) of the event, for a replaceable kind (0, 3, 10000 to 19999) or an addressable kind (30000 to 39999, with its `d` tag) |
| `deleted` | a kind 5 of the same author names the id (`e`), or names the coordinate (`a`) with a `created_at` at or after the event's; or a kind 62 of the author, at or after the event, is scoped to this relay or to `ALL_RELAYS` (`deletion`) |
| `expired` | the event has an `expiration` tag (NIP-40) that is not after the end of the audit session (`at`) |
| `not_classifiable` | none of the above, and the event is stored at `meta`: its tags are not known, so `expired` and an addressable coordinate cannot be tested |
| `unexplained` | the rest |

Only `unexplained` is called loss, used to sort relays, or summed into a share. The other causes are behaviour that the NIPs allow, and the surfaces show them as removals by cause. A cause is fixed on the day the job classes the row; a deletion or a newer version stored later does not change an old row. The rule reads `current` and `deletion` as of the day of the step. Restricted kinds have no `gone` row ([collect.md#restricted](collect.md#restricted)).

The classification of the `gone` rows of day *d*:

```sql
WITH g AS (
  SELECT t.created_at AS created_at, t.id AS id, t.at AS at,
         dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(t.relay), t.relay) AS relay
  FROM bigbrotr.transitions AS t FINAL WHERE t.state = 'gone' AND toDate(t.at) = {d}),
ev AS (
  SELECT e.created_at AS created_at, e.id AS id, any(e.kind) AS kind, any(e.pubkey) AS pubkey,
         max(e.level) AS level, argMax(e.tags, e.level) AS tags
  FROM bigbrotr.events AS e WHERE (e.created_at, e.id) IN (SELECT created_at, id FROM g)
  GROUP BY e.created_at, e.id),
x AS (
  SELECT g.relay AS relay, g.at AS at, g.created_at AS created_at, ev.kind AS kind, ev.pubkey AS pubkey,
         ev.level AS level, ev.id AS id,
         (ev.kind IN (0, 3) OR ev.kind BETWEEN 10000 AND 19999
          OR (ev.kind BETWEEN 30000 AND 39999 AND ev.level != 'meta')) AS repl,
         if(ev.kind BETWEEN 30000 AND 39999, arrayElement(arrayFilter(t -> t[1] = 'd', ev.tags), 1)[2], '') AS dt,
         concat(toString(ev.kind), ':', lower(hex(ev.pubkey)), ':', dt) AS coord,
         toUInt64OrZero(arrayElement(arrayFilter(t -> t[1] = 'expiration', ev.tags), 1)[2]) AS exp
  FROM g INNER JOIN ev ON ev.created_at = g.created_at AND ev.id = g.id),
sup AS (SELECT kind, pubkey, d, max(w).1 AS w_ca, max(w).2 AS w_nid FROM bigbrotr.current   -- the winner of each coordinate
        WHERE (kind, pubkey) IN (SELECT kind, pubkey FROM x) GROUP BY kind, pubkey, d),
de AS (SELECT target, author, 1 AS hit FROM bigbrotr.deletion                              -- e: by id
       WHERE tk = 'e' AND target IN (SELECT toString(id) FROM x) GROUP BY target, author),
da AS (SELECT target, author, max(del_ca) AS del_ca FROM bigbrotr.deletion                 -- a: by coordinate
       WHERE tk = 'a' AND target IN (SELECT coord FROM x) GROUP BY target, author),
dv AS (SELECT v.author AS author, r.id AS relay, max(v.del_ca) AS del_ca                    -- v: vanish, per relay of its scope
       FROM bigbrotr.deletion AS v CROSS JOIN bigbrotr.relays AS r
       WHERE v.tk = 'v' AND (v.scope = '' OR has(splitByChar(' ', v.scope), r.url)) GROUP BY author, relay)
SELECT x.relay AS relay, toYYYYMM(x.at) AS month, toYYYYMM(toDateTime(least(x.created_at, 4294967295))) AS w_month,
  multiIf(
    x.repl AND (sup.w_ca, sup.w_nid) > (x.created_at, bitNot(x.id)), 'superseded',
    de.hit = 1 OR da.del_ca >= x.created_at OR dv.del_ca >= x.created_at, 'deleted',   -- same author: joined on author
    x.level != 'meta' AND x.exp > 0 AND x.exp <= toUnixTimestamp(x.at), 'expired',
    x.level = 'meta', 'not_classifiable',
    'unexplained') AS cause,
  count() AS n
FROM x
LEFT JOIN sup ON sup.kind = x.kind AND sup.pubkey = x.pubkey AND sup.d = x.dt
LEFT JOIN de ON de.target = toString(x.id) AND de.author = x.pubkey
LEFT JOIN da ON da.target = x.coord AND da.author = x.pubkey
LEFT JOIN dv ON dv.author = x.pubkey AND dv.relay = x.relay
GROUP BY relay, month, w_month, cause
SETTINGS join_use_nulls = 1;
```

Test `removal_causes_equal_direct` (v0.5, [code.md#integration](code.md#integration)): a fixture relay drops a superseded kind 0 version, an addressable version, an event deleted by `e` and one by `a`, an event that a kind 5 of another author names (`unexplained`), an addressable event newer than the `a` request that names its coordinate (`unexplained`), an event of an author who vanished for that relay and one for another relay, an expired event, a `meta` event, one event with no cause, and one gone on an alias address (counted for its canonical relay); each row gets its cause, and the counts of `relay_removal_month` equal this query run directly, with `audited` from two passes over the same windows on two days counted once.

Release: v0.5

Decides: —

<a id="relay-removal-month"></a>
### relay_removal_month

```sql
CREATE TABLE bigbrotr.relay_removal_month (
  relay    UInt32,          -- canonical
  month    UInt32,          -- YYYYMM of the audit day (at)
  w_month  UInt32,          -- YYYYMM of the created_at window that the rows fall in
  ins      UInt16,          -- the day of the audit
  retention UInt64, superseded UInt64, deleted UInt64, expired UInt64,
  not_classifiable UInt64, unexplained UInt64,   -- ids gone, by removal cause (#removal-causes)
  back     UInt64,          -- back transitions
  audited  UInt64           -- ids that one audit pass of this day compared in this window
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, w_month, ins)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';
```

The step of day *d* writes, per canonical relay and `created_at` window month: the `gone` rows of the transitions whose `at` is on day *d*, each counted under its cause ([#removal-causes](#removal-causes)); the `n` of the `retention` rows of day *d* under `retention` (window month: that of `t_from`); the `back` rows of day *d*; and `audited`, the sum of `compared` over the `ok` audit sessions (`neg`, `compared > 0`) of the relay that ended on day *d* with a written window in that month: the ids of one pass over the window.

**The audited denominator counts ids, not comparisons.** The audit visits months younger than 30 days once a day and older months once a week ([collect.md#scheduler](collect.md#scheduler)), so a sum of `compared` over a month would count one id about 30 times or about 4 times, by the age of the relay's data. The view takes, per relay, period and window month, the largest `audited` of the period (one pass), and sums that over the window months:

```sql
CREATE VIEW bb.relay_removal_month AS
SELECT r.url AS relay_url, t.relay AS relay, t.month AS month,
       sum(t.retention) AS retention, sum(t.superseded) AS superseded, sum(t.deleted) AS deleted,
       sum(t.expired) AS expired, sum(t.not_classifiable) AS not_classifiable, sum(t.unexplained) AS unexplained,
       sum(t.back) AS back, sum(t.audited_w) AS audited,
       if(sum(t.audited_w) > 0, sum(t.unexplained) / sum(t.audited_w), NULL) AS unexplained_share,
       (SELECT done_ins FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_removal_month') AS as_of
FROM (SELECT relay, month, w_month, sum(retention) AS retention, sum(superseded) AS superseded,
             sum(deleted) AS deleted, sum(expired) AS expired, sum(not_classifiable) AS not_classifiable,
             sum(unexplained) AS unexplained, sum(back) AS back, max(audited) AS audited_w
      FROM bigbrotr.relay_removal_month FINAL GROUP BY relay, month, w_month) AS t
INNER JOIN bigbrotr.relays AS r ON r.id = t.relay
GROUP BY relay_url, t.relay, t.month
COMMENT 'Copies gone per relay and audit month, by removal cause; audited counts ids. Exact as of insert day as_of.';
```

"Unexplained removals" of a relay in a month is `unexplained`, always shown with `audited` as its denominator, and `unexplained_share` is the only share; the surfaces sort on it. A relay with `audited = 0` (a paged relay: its `gone` rows come from the sampled spot checks of its walks, at most 20 ids per walk, [collect.md#audit](collect.md#audit); or a relay that the audit never reached) reads "not audited", never a share: its counts by cause are shown as counts. `retention` is shown beside the NIP-11 `retention` that the relay declares, which the census extracts ([census.md#checks](census.md#checks)). Events of a kind in the `restricted` set never count, in any session ([data.md#transitions](data.md#transitions)). Questions: which relays stop serving events they had, by cause (product question; no catalogue number). Needs: provenance `all` and the audit. Not measured. Open: its size per event and the time of its day step are measured in the audit round of [../EXIT.md#v1.0](../EXIT.md#v1.0) row 15, the first live audit data.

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

Built by the monthly job ([#monthly](#monthly)). `bb.overlap` publishes, per pair and month, `n`, the Jaccard index n / (events(r1) + events(r2) − n) and the containment of r1 in r2, n / events(r1), with events per relay and month from `relay_day`.

**Content groups.** Groups are not stored: the grouping is a parameter of the read. Two relays join one group only when each holds at least 0.99 of the other's events of the month (containment in both directions) and they share at least 10,000 events (start values); the groups are the connected components of these pairs, and a relay in no such pair is a group of one. The number of groups is "distinct content groups", and every answer states the parameters it used. One-way containment joins nothing: it is published per pair as "the events of R are also on X" (containment of R in X at least 0.99). Why: a small relay whose users' clients also write to a large relay, the normal case under the outbox model (NIP-65), is contained in that relay without any copy between the two; and one aggregator that contains many relays would join them all into one group through itself. Partial history coverage also makes a relay look contained, so a pair is read with the coverage of both relays. A read for a relay outside the 1,000 of the month runs the direct pair count for that relay and says so ([#monthly](#monthly)). Open: the default thresholds are set on the first months of live data. Questions: q-71, q-72. Needs: provenance `all`. Measured: top 1,000 over all months 27.6 MB one way; top 200 1.5 MB; equal to the bitmap method in every pair; a read is milliseconds. `overlap` keeps only its latest state per month (`as_of`), so a request with `as_of` gets `422 invalid-filter` ([api.md#cut](api.md#cut)).

Release: v0.4 (first set)

Decides: —

<a id="seen-only-here"></a>
### seen_only_here

```sql
CREATE TABLE bigbrotr.seen_only_here (
  relay    UInt32, month UInt32,                    -- canonical relay, created_at month
  declared Enum8('yes' = 1, 'no' = 2, 'unknown' = 3),  -- the author declares the relay at created_at (#write-relay-span)
  n        UInt64,                                  -- events of the month seen on this relay and on no other collected relay
  as_of    UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (relay, month, declared)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';

-- one slice of month M (monthly job): the events with exactly one canonical relay, all sources
SELECT relay, {M} AS month, declared, count() AS n, {d} AS as_of FROM (
WITH one AS (
  SELECT created_at, id, any(c) AS relay
  FROM (SELECT created_at, id, kind, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS c
        FROM bigbrotr.sightings
        WHERE created_at >= {s_from} AND created_at < {s_to}
          AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import'))
  GROUP BY created_at, id
  HAVING uniqExact(c) = 1 AND any(kind) NOT IN (4, 78, 1059, 30078)),  -- restricted kinds: served only to a party
a AS (SELECT created_at, id, any(pubkey) AS pubkey FROM bigbrotr.events
      WHERE (created_at, id) IN (SELECT created_at, id FROM one) GROUP BY created_at, id),
w AS (SELECT w.pubkey AS pubkey, w.url AS url, w.t_from AS t_from, w.t_to AS t_to, w.tags_known AS tags_known,
             if(w.url = '', 0, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(r.id), r.id)) AS relay
      FROM bigbrotr.write_relay_span AS w LEFT JOIN bigbrotr.relays AS r ON r.url = w.url
      WHERE w.pubkey IN (SELECT pubkey FROM a))
SELECT one.relay AS relay,
       multiIf(countIf(w.url = '') = 0 OR max(w.tags_known) = 0, 'unknown',   -- no version held, or it is at meta
               countIf(w.relay = one.relay) > 0, 'yes', 'no') AS declared
FROM one INNER JOIN a USING (created_at, id)
LEFT JOIN w ON w.pubkey = a.pubkey AND w.t_from <= one.created_at AND one.created_at < w.t_to
GROUP BY one.relay, one.created_at, one.id)
GROUP BY relay, declared
SETTINGS join_use_nulls = 1;   -- an event with no version of its time gets NULL rows, so it reads unknown
-- the job sums the slices per (relay, month, declared) and inserts the month with as_of = d
```

The statistic is named "seen only here": events of the month seen on this relay and on no other collected relay of this installation. It says what this installation saw, not what the network holds:

- A copy can sit on a relay that is not collected, that refuses this installation, or that serves the event only to a party (the `restricted` kinds 4, 78, 1059 and 30078 are left out for this reason: a relay that serves them to anyone would get the credit for the relays that follow NIP-17 and NIP-78).
- For an old month, other relays may have held the event and dropped it past their retention before this installation asked. The surfaces print this for every month that ended more than 30 days (start value) before the cut.
- An event that every other relay refused (spam, for example) is seen only here too.

So the count is split by `declared`: whether the author declares this relay as a write relay at `created_at` (`yes`), does not (`no`), or no stored list version tells (`unknown`, [#write-relay-span](#write-relay-span)). It is always shown with its denominator: `bb.seen_only_here` adds `relays_covered`, `relays_collected` and `weighted_ratio` for the month in their kind-less form ([#coverage](#coverage)) ("seen only here among 1,301 relays that covered 2026-11"), and below `low_coverage_ratio` the surfaces mark it "low coverage". It is never hidden. A list version stored after the run of a month changes `declared` at the next run of that month. Questions: q-38. Needs: provenance `all`. Not measured (the daily form of the earlier definition: all months 6 ms, direct 35.6 s, measured).

Release: v0.4 (first set)

Decides: —

<a id="replication-month"></a>
### replication_month

```sql
CREATE TABLE bigbrotr.replication_month (
  month UInt32, kind UInt16,
  count_by Enum8('held_at_last_audit' = 1, 'content_groups' = 2),
  k     UInt32,           -- relays (held_at_last_audit) or distinct content groups (content_groups) that hold the event
  n     UInt64,           -- events
  as_of UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (month, kind, count_by, k)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'derived';
```

Built by the monthly job ([#monthly](#monthly)) from the same slices, beside `replication`, which counts "relays seen holding at any time" ([#replication](#replication)). Per event of month M:

- `held_at_last_audit`: the canonical relays that were seen holding it, less the relays whose latest removal of it (a `gone` transition, or a `retention` row whose range holds `created_at`) has no `back` after it. A relay that was never audited counts as holding. Release v0.5, with the audit.
- `content_groups`: the distinct content groups among the relays seen holding it, with the default parameters of [#overlap](#overlap) and the `overlap` rows of M; a relay outside the 1,000 of `overlap` is a group of one. Release v0.4.

`bb.replication_month` carries the same denominators as `bb.replication`. An event on 30 relays that each hold the other's events (one operator's copies of one relay) counts 1 content group; an event on a small relay and on an aggregator that contains it counts 2, because one-way containment joins no group. Questions: q-64. Needs: provenance `all`; the audit for `held_at_last_audit`. Not measured.

Release: v0.4 (`content_groups`); v0.5 (`held_at_last_audit`)

Decides: —

<a id="claim-tests"></a>
### Tests of the claims

Each statistic that rule 11 names has one test. The test builds a fixture that holds the case that would make the old name false, runs the table's job, and checks that the table equals its direct query on the record ([code.md#integration](code.md#integration)). The direct query is the definition of this file written as one plain SQL query over `events`, `sightings`, `sessions`, `transitions` and `retention`, with no working table.

| Test | Release | The confounding case in the fixture |
|---|---|---|
| `write_relay_span_equals_versions` | v0.4 | an author with three versions out of arrival order, two versions with the same `created_at` (the lowest id wins, the other gets an empty span), a version dated more than 86,400 s after its arrival (it does not compete), a version at `meta` (`unknown`, `list_not_kept`), a `read` relay (never a write relay), an alias URL (counts for its canonical relay) |
| `authors_exclude_gift_wrap_keys` | v0.4 | a key with only kind 1059 events and a key with kind 1059 and kind 1 events: the first is in `gift_wrap_keys` and in no row of `author_day`, `active_authors`, `author_relay` or the new-author counts; the second is an author, counted by its kind 1 events only |
| `seen_only_here_equals_direct` | v0.4 | an event on one relay and on an alias of it (seen only here), on two canonical relays (not), on one relay and an import pseudo relay (seen only here), a kind 4 event on one relay (left out), and one event each with `declared` `yes`, `no` (the author's list of that time names another relay, the current list names this one) and `unknown` (no list version, a version at `meta`) |
| `overlap_groups_two_way` | v0.4 | a small relay whose events are all on an aggregator (one-way: two groups, "the events of A are also on B"), two relays that hold the same events (one group), and an aggregator that contains three small relays (four groups, never one) |
| `replication_month_equals_direct` | v0.4, v0.5 | an event on two relays of one content group (`content_groups` 1, `seen_at_any_time` 2); from v0.5 an event with a `gone` row and no `back` on one of its relays (`held_at_last_audit` one less), and one with `gone` then `back` (no change) |
| `coverage_tables_equal_sessions` | v0.4 | a relay whose first event is younger than M and a relay with a retention horizon inside M (both `partial`, not `relays_covered`); a large relay that refused M and many small relays that covered it (`weighted_ratio` below the plain ratio, `low_coverage` set by it) |
| `outbox_share_direct` | v0.4 | an author with events before and after a list change (only the events of the version that names R are expected on R), a kind 4 event (not expected), an event outside every covered window of R (not expected), an event below a retention horizon of R (not expected), a relay that is not collected (`reason` `not_collected`), and a relay that holds 90% of the author's events with a `declared_share` under 0.5 (not listed as undeclared) |
| `deletion_targets_same_author` | v0.4 | a kind 5 that names an event of another author (left out), one that names an id that is not stored (`id_not_stored`), and one that names a coordinate of another author (left out) |
| `removal_causes_equal_direct` | v0.5 | the fixture of [#removal-causes](#removal-causes) |
| `removal_table_equals_audit_rows` | v0.5 | a relay audited every day in a month younger than 30 days: `audited` is the ids of one pass, not 30 passes; a paged relay with `gone` rows from spot checks only (`audited` 0, "not audited", no share); restricted kinds in the audit sessions (never counted) |
| `relay_lag_declared_only` | v0.5 | copies on a relay that the author declared at `created_at` (counted, with a lag under 1 s in its millisecond bucket) and copies on a relay that the author does not declare, or declared only in a later version (not counted) |
| `delay_first_late_classes` | v0.5 | a burst of 20 late first live arrivals on one relay in one minute (`sync`), a late event whose `created_at` another relay's history session covered and that ended the day before (`backdated`), a late event with a session that ended on the insert day (`unclassified`), and a kind 1059 event 2 days old (not in the table) |

The SQL of this file for `write_relay_span` (input and read), `day_events`, `author_kind` (reads), `author_day`, `active_authors`, `author_relay`, `relay_declared`, `seen_only_here`, `relay_lag`, `delay_first`, the removal causes and `bb.relay_removal_month` was run on ClickHouse 26.8.59 on one fixture with the cases above (alias, import pseudo relay, list versions with a tie and a future version, a `meta` version, gift-wrap keys, a sync burst, a covered and a saturated second, a skipped kind, each removal cause, two audit passes): each result equalled a direct computation of the definition from the raw rows (measured, 2026-12-10). It shows what the steps compute, not their cost at size. The outbox check, the content groups, `replication_month` and the coverage denominators have no SQL in this file yet; their tests are written with the code.

Release: v0.4 (first set); v0.5 (the audit and the second set)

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

**A number as of an insert day T** (q-78) is the same sum with `ins ≤ T`. It is exact for any T after `rolled` (so for any T in the last 90 days) and for the last day of every month up to `rolled` (the roll-up keeps that grain, [#roll-up](#roll-up)), for every per-period table: the tables of the roll-up list, `replication` included, also after a rebuild ([#rebuild](#rebuild)). The query core accepts it as `as_of` ([api.md#cut](api.md#cut)); in SQL it is `ins ≤ T` on the table. Some tables keep only their latest state and are not exact at an earlier cut: `active_authors`, `overlap`, `seen_only_here` and `replication_month` refuse `as_of` (`422 invalid-filter`; a SQL recipe gives the number at a cut from the record), and the coverage tables, so the denominators of a count with `as_of`, are computed again from `sessions` ([#coverage](#coverage)). Test: after a rebuild, `as_of` at each month end gives the same rows as before it.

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
| q-7 | Summary of an author | `author_kind` (2 ms); a gift-wrap key says so | v0.4 |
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
| q-32 | First sighting anywhere; delay (local live arrivals only, by kind, kind 1059 out) | `sightings` key; distribution in `delay_first` | v0.1, v0.5 |
| q-33 | Is E on R at T | presence rule, `bb.presence` | v0.3 |
| q-34 | Proven absence per access class | presence rule with `sessions.access` | v0.5 |
| q-35 | Spread across relays of a set of events | direct, `sightings` key per event | v0.3 |
| q-36 | Page of an event | direct: `sightings`, `coverage_span`, the author's kind 10002 version at `created_at` (`write_relay_span` from v0.4); `transitions` and `retention` with their removal causes from v0.5 | v0.3 |
| q-37 | What do you keep of my relay R | `relay_day` (1–3 ms) | v0.4 |
| q-38 | Events seen only on R in month M, by whether the author declares R | `seen_only_here` (monthly job; not measured) | v0.4 |
| q-39 | Counts per kind and relay | `relay_kind_month` (15 ms) | v0.4 |
| q-40 | Authors per relay; relays of an author | `author_relay`, authors only (4–5 ms; 0.14 s, measured with the kind 1059 pairs) | v0.4 |
| q-41 | Summary of a relay | `relay_day` + `relay_span` + `relay_kind_month` (2–5 ms); authors from `author_relay` | v0.4 |
| q-42 | Outbox check: an author's events on the relays it declared | direct per author: `by_author`, `write_relay_span`, `coverage_span`, `retention`, the `sightings` key; undeclared holders from `author_relay` with `relay_declared` (not measured) | v0.4 |
| q-43 | List of relays with state, NIP-11, RTT | `bb.relay`, `relay_latest` | v0.5 |
| q-44 | Health history of R | `relay_health_day`, `checks` | v0.5 |
| q-45 | NIP-11 history, conformance | `checks` (nip11) + `docs` | v0.5 |
| q-46 | Software and versions over time | `relay_health_day.doc` + `docs` | v0.5 |
| q-47 | NIP support | `relay_latest` + `docs` | v0.5 |
| q-48 | Relays and events per network | `relays.network` + `relay_day` | v0.5 |
| q-49 | Relays online, new, dead per day | `relay_health_day`, `relay_state_log` | v0.5 |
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
| q-64 | Relays seen holding an event at any time, per kind and month; held at last audit; distinct content groups | `replication` (19 ms); `replication_month` (not measured) | v0.4; v0.5 (held at last audit) |
| q-65 | Spread per event, live only | spread table ([#later](#later)) | v0.8 |
| q-66 | Arrival delay of copies on R, measured from this host (live arrivals, authors that declare R) | `relay_lag` (5 ms per month, measured on the earlier definition) | v0.5 |
| q-67 | Publication delay by kind; late first live arrival (`backdated`, `sync`, unclassified); future (live arrivals only) | `delay_first` (10 ms, measured on the earlier definition) | v0.5 |
| q-68 | Selective availability | availability ([#later](#later)) | v0.8 |
| q-69 | Events that all relays lost | [#later](#later) | v0.8 |
| q-70 | Evidence of censorship | [#later](#later) | v0.8 |
| — | Which relays stop serving events they had, by removal cause | `relay_removal_month`, with `audited` (ids) as the denominator; unexplained removals only in the share | v0.5 |
| q-71 | Overlap, Jaccard, containment, distinct content groups | `overlap` | v0.4 |
| q-72 | Relays that also hold the events of R | `overlap` (containment of R in each relay); outside the top 1,000, the direct pair count for R (about 1 s) | v0.4 |
| q-73 | Events per day by kind and class | `kind_day` (20 ms for 90 days) | v0.4 |
| q-74 | Active authors per day, week, month; gift-wrap keys apart | `active_authors`, `author_day`; `author_kind` for the gift-wrap keys | v0.4 |
| q-75 | New authors by their first `created_at`, retention cohorts; new to this installation | `author_kind` (`first_ca`; `first_ins` only for "new to this installation": 0.68 s, measured) + `author_day` | v0.4 |
| q-76 | New and unknown kinds per month | direct on `kind_day` (first month of each kind 16 ms) | v0.4 |
| q-77 | Client usage | dropped now: needs the `client` tag (multi-letter); later row | later |
| q-78 | Reproducible numbers at an instant | sums with `ins ≤ T` over `kind_day`, `relay_day` | v0.4 |
| q-79 | Byte share of each kind | `kind_day` | v0.4 |
| q-80 | Concentration of authors per relay or kind | direct on `author_relay`, `author_kind` without kind 1059; not measured | v0.4 |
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
| q-102 | Lifetime classes of authors | `author_kind` (first, last) without kind 1059 | v0.4 |
| q-103 | Events per author; authors with one event | direct on `author_kind` without kind 1059 (0.82 s, measured with it); on the test corpus 20,845,965 keys have one event, 8,572,499 of them gift-wrap keys (measured with DuckDB) | v0.4 |
| q-104 | Coverage of the top N relays | direct per month on `sightings` with the top N from `relay_day`; not measured | v0.4 |
| q-105 | Intersections of author sets per kind | `author_kind` (one scan of 1.24 GB); not measured | v0.4 |
| q-106 | RTT distribution, clearnet against Tor | direct on `checks` with `relays.network` | v0.5 |
| q-107 | Monthly share per kind | `kind_day` (13 ms) | v0.4 |

The catalogue has no q-96 and no q-98 to q-101.

Release: v0.1 to v0.10

Decides: —

<a id="not-verified"></a>
## Not verified

- Production disks, a production-size store and live data; every figure at 10 G events is a linear estimate.
- Rebuilds of `relay_kind_month`, `relay_span`, `relay_lag`, `delay_first`, `author_day`, `deletion`: estimated from tables with the same input.
- `write_relay_span`, `relay_declared`, `seen_only_here`, `replication_month`, the `late` classes of `delay_first`, the same-author read of `deletions.targets` and the `weighted_ratio` denominator: size and time not measured.
- The future rule (the test corpus has no future-dated event), the `v` deletion rows, `active_authors`.
- The direct pair count for the top 1,000 relays over all months (one month measured).
- Month-by-month rebuilds at 10 G events.
- The reads marked "not measured" in the question map.
- `coverage_span` and `coverage_month`: size, step time, and the read of the event coverage line.
- `relay_removal_month`, the removal causes, `transitions` and `retention`: no live audit data yet.
- Replay tests r4 to r8, the rebuild with `EXCHANGE TABLES` and the kept months of removed data, the roll-up under the day-job lock.
- The cost of `relays_collected(M)` and of the denominators at an earlier cut.
- That `fsync_part_directory` keeps a statistics part across a real power loss, and the rebuild of the two `sum` tables after a host restart at full size.
- The day pass on a day that touches every month at full density (an audit day), and the size of its key set.
- The `day_new` check on the full `events` key, timed apart from the bodies step.

Release: —

Decides: —
