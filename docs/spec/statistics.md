<a id="statistics"></a>
# Statistics

The derived tables that answer the statistics questions, the job per insert day that fills them, the replay rules, and the release of each table. The record tables they read are in [data.md](data.md). The locators `by_time` and `by_author` are in [data.md#locators](data.md#locators).

Every number marked `(measured)` comes from the statistics study on the whole corpus (167,425,709 events, 1,621,771,175 sightings after the alias merge), loaded as 16 insert days of about 10.5 M events and 101 M sightings each, on the development disk (QEMU disk on two SATA SSDs, 28 vCPU, 72 GB RAM, ClickHouse 26.8.59.11). One corpus insert day has the volume of one production day. "Direct" is the same answer computed from the record, warm, 28 threads.

<a id="rules"></a>
## Rules

1. **One mechanism.** A job per insert day builds every statistic. No insert-time view, no projection, no refreshable view over a large table ([#rejected](#rejected)).
2. **The input is closed.** The job for insert day *d* runs once day *d* is closed ([#day-job](#day-job)). It reads only rows with `ins ≤ d`. A re-run of day *d* sees the same input and writes the same rows.
3. **Per-period tables are replaced, not added.** A table with `ins` in its key is a `ReplacingMergeTree`; the job writes the rows of (…, *d*); a re-run writes the same keys and the merge or `FINAL` keeps one.
4. **Entity tables use idempotent aggregates.** `min`, `max` and sets: the same rows give the same result.
5. **Sums use insert tokens.** A table with `sum` takes `insert_deduplication_token = '<table>:<epoch>:<d>'` and `non_replicated_deduplication_window = 10000`. The epoch changes at every rebuild ([#rebuild](#rebuild)).
6. **Reads are exact.** Reads use `FINAL` or `GROUP BY` the key, through the `bb.*` views ([#reads](#reads)). Each value is exact as of an insert day.
7. **Event statistics read `events`; relay statistics read `sightings`.** The relay tables need provenance `all`.

Release: v0.3

Decides: R-08, C-DATA-14

<a id="day-job"></a>
## The job per insert day

`maintain` runs the job. It is the only writer of the statistics tables.

**When a day is closed.** Every writer (the `collect` chain, a running import) writes one `batch` row per acknowledged epoch, with the insert day of its rows ([data.md#postgresql](data.md#postgresql)). Day *d* is closed when the UTC day *d* has ended and every writer that wrote rows on day *d* has an acknowledged batch with `ins > d`, or has stopped. A writer has stopped when nobody holds its lock: the advisory lock of `collect`, or the job lock of `import:<id>` ([data.md#postgresql](data.md#postgresql)). Why this is enough: a writer acknowledges its epochs in order and writes its ClickHouse rows before the commit, so after its first batch of day *d* + 1 no row of day *d* can still come; a writer that starts again after midnight writes day *d* + 1 or later. `maintain` checks at 00:15 UTC (start value) and then every 5 minutes.

**Discovery.** The same job runs the census pass "links in events" over the new events of day *d* ([census.md#sources](census.md#sources)).

**Order.** Let L be the last closed day. For each day *x* from the lowest `done_ins + 1` of all tables up to L: build the three working tables for *x* once (the day pass below), then run the step of every table whose `done_ins = x − 1`, each followed by its checkpoint ([#checkpoint](#checkpoint)). A table never runs a day at or below its `done_ins`. Inside a day the steps run in the order of this file, with two dependencies: `active_authors` after `author_day`, and `follows` and `relay_list` after `current`. A table in state `rebuilding` is left out until its rebuild ends.

**Failure.** A step that fails sets `state = 'failed'` on its table and keeps its `done_ins`; the other tables go on. `maintain` tries the failed table again at the next check. Its delay grows and the `DerivedLag` alert fires after 24 h ([flow.md#alerts](flow.md#alerts)). A table without a `derived` row is new (a migration added it): `maintain` builds it with a rebuild ([#rebuild](#rebuild)), which creates the row.

**The day pass.** Three working tables, truncated at the start of each run, so a crash in the middle means "run the day again":

```sql
-- Every (event, relay) pair of the events that got a sighting row on day d, with ins <= d
CREATE TABLE bigbrotr.day_pairs (
  created_at UInt64, id FixedString(32), relay UInt32, kind UInt16,
  mi UInt16,               -- min(ins) of the pair: its first insert day
  fs DateTime64(3),        -- min(first_seen) of the pair, any method
  fl Nullable(DateTime64(3))  -- min(first_seen) of the pair over live arrivals (method live, live_auth); NULL: none
) ENGINE = MergeTree ORDER BY (created_at, id, relay) SETTINGS storage_policy = 'derived';

-- One row per event of day_pairs
CREATE TABLE bigbrotr.day_events (
  created_at UInt64, id FixedString(32), kind UInt16,
  k_before UInt32,         -- relays with mi < d
  k_after  UInt32,         -- relays with mi <= d
  fs DateTime64(3),        -- first sighting anywhere, any method
  fl Nullable(DateTime64(3)),  -- first live arrival anywhere; NULL: no live sighting
  only_before UInt32,      -- the relay, if k_before = 1
  only_after  UInt32       -- the relay, if k_after = 1
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS storage_policy = 'derived';

-- The events that are new on day d, with the columns the steps need
CREATE TABLE bigbrotr.day_new (
  kind UInt16, pubkey FixedString(32), created_at UInt64, id FixedString(32),
  content_len UInt32, level Enum8('meta' = 1, 'lean' = 2, 'full' = 3),
  tags Array(Array(String)),   -- only for kinds 0, 3, 5, 10000-19999, 30000-39999; else []
  arrival DateTime64(3)        -- first sighting, or the end of day d when there is none
) ENGINE = MergeTree ORDER BY (created_at, id) SETTINGS storage_policy = 'derived';
```

```sql
INSERT INTO bigbrotr.day_pairs
SELECT created_at, id, relay, any(kind), min(ins), min(first_seen),
       minIfOrNull(first_seen, method IN ('live', 'live_auth'))
FROM bigbrotr.sightings
WHERE (created_at, id) IN (SELECT created_at, id FROM bigbrotr.sightings WHERE ins = {d})
  AND ins <= {d}
  AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')   -- pseudo relays
GROUP BY created_at, id, relay;

INSERT INTO bigbrotr.day_events
SELECT created_at, id, any(kind), countIf(mi < {d}) AS kb, count() AS ka, min(fs), min(fl),
       if(kb = 1, anyIf(relay, mi < {d}), 0), if(ka = 1, any(relay), 0)
FROM bigbrotr.day_pairs GROUP BY created_at, id;

INSERT INTO bigbrotr.day_new
SELECT e.kind, e.pubkey, e.created_at, e.id, any(e.content_len), max(e.level),
       if(e.kind IN (0, 3, 5) OR e.kind BETWEEN 10000 AND 19999 OR e.kind BETWEEN 30000 AND 39999,
          argMax(e.tags, e.level), []),
       ifNull(any(de.fs), toDateTime64(toDate({d}) + 1, 3, 'UTC'))
FROM bigbrotr.events AS e
LEFT JOIN bigbrotr.day_events AS de ON de.created_at = e.created_at AND de.id = e.id
WHERE e.ins = {d}
  AND (e.created_at, e.id) NOT IN (SELECT created_at, id FROM bigbrotr.day_events WHERE k_before > 0)
GROUP BY e.kind, e.pubkey, e.created_at, e.id
SETTINGS join_use_nulls = 1;
```

Measured, median of 14 normal days: day pass 20.9 s (18.5–22.9), reading 3.23 G `sightings` rows; bodies 24.5 s (15.6–43.9), reading the `events` rows of 10.5 M new ids. All table steps of the v0.3 and v0.4 sets together add 8.9 s (1.92 + 6.95). Total 54.3 s per day for every table of both sets (measured, sum of step medians). The measured run also ran the dropped bitmap and sketch steps (15.6 s): 69.8 s as a sum of medians, 59–98 s per day (measured). The working tables hold 68 MB (measured).

Release: v0.3

Decides: R-08

<a id="new"></a>
## What "new" means

| Unit | New on day *d* when | Source |
|---|---|---|
| Event | it has a body row with `ins = d`, and (when provenance is `all`) no sighting with `ins < d` | `events` by `ins`, checked against `day_events.k_before` |
| (event, relay) pair | its first sighting row has `ins = d` (`mi = d`) | `day_pairs` |

Every `method` makes a pair, `neg` and `import` included: a NIP-77 set lists the ids a relay holds, and an imported sighting names a real relay. Sightings on an import pseudo relay (network `import`) make no pair: they are not relay evidence ([data.md#import](data.md#import)).

`events.ins` is the first insert day of the id: a level raise keeps the stored `ins` ([data.md#events](data.md#events)); the tables that need the richer rows are rebuilt ([A level raise](#level-raise)). The check against `k_before` catches a body that was written again after a missed dedupe.

Consequences:

- **A repeat is not new.** A copy from the same relay on a later day has the same key, so `mi < d`: it adds nothing (R-04).
- **A late sighting** of an old event, from a new relay: the event is not new, so event counts (`kind_day`, `author_kind`, `author_day`) do not change. The pair is new, so `relay_day`, `relay_kind_month`, `relay_span` and `author_relay` add one.
- **A changed relay count** moves the event in the replication histogram: −1 at `k_before`, +1 at `k_after` (signed deltas). `exclusive` does the same: −1 for the relay that held it alone before, +1 for the relay that holds it alone after.

Measured late-row test (r3): 300,000 sightings on insert day 20637 for events of month 2023-03 (200,000 on a new relay, 100,000 on relay 7, 50,000 of them already stored). `relay_day` grew by exactly 300,000; the repeated sightings were not counted; `exclusive` went from 57,139,019 to 57,099,905; `relay_day`, `relay_kind_month`, `replication`, `exclusive` and `delay_first` equal the direct query with 0 differences. The pass read one month in 0.67 s.

Release: v0.3

Decides: R-03, R-04

<a id="no-sighting"></a>
## Events without sightings

Invariant: every stored event has at least one sighting when provenance is `all` ([data.md#write-chain](data.md#write-chain)). It can break: a crash between the `events` and `sightings` steps, a provenance `off` period, a pruned provenance month, and in the corpus 840,232 events (0.5%) that the Python predecessor stored without a relay (measured). The first version of the job found new events only through `sightings` and missed all of them: `kind_day` differed in 38,655 rows and `author_kind` in 134,619 rows from a rebuild (measured).

So the job finds new events in `events` by `ins` (the `day_new` query above), never only through `sightings`. An event without sightings counts in every event statistic and in no relay statistic. Its arrival for the future rule is the end of its insert day. The corpus import gives such events one sighting on the pseudo relay of the source ([data.md#import](data.md#import)); the day pass leaves pseudo relays out, so they stay events without sightings here.

Release: v0.3

Decides: R-18

<a id="replay"></a>
## Replay safety

| Form | Tables | Why a re-run is safe |
|---|---|---|
| `ReplacingMergeTree` with `ins` in the key | `kind_day`, `relay_day`, `relay_kind_month`, `replication`, `exclusive`, `delay_first`, `relay_lag`, `author_relay` | a re-run writes the same key with the same value |
| Idempotent aggregates or sets | `relay_span`, `deletion`, `author_day`, `active_authors` | `min`, `max` and a set of the same rows give the same result |
| `sum` with an insert token | `author_kind`, `current` | the second insert with the same token is skipped |
| Rebuilt as a whole | `follows`, `relay_list`, `overlap` | a full rewrite after its input changes |

Measured replay tests:

| Test | Result |
|---|---|
| r1: the job of insert day 20623 run a second time | `relay_day`, `replication`, `author_relay` equal to a rebuild; `kind_day` and `author_kind` unchanged (sum of `n` = 166,585,477); the token blocked the second insert |
| r2: bucket 03 inserted a second time as insert day 20636 (101.5 M sightings, 10.47 M events) | the job finds 0 new pairs and 0 new events; all fingerprints unchanged; pass 21.7 + 3.6 s |
| r3: 300,000 late sightings in an old month | exact counts ([#new](#new)) |

A plain `count()` on the record after r2 was wrong: 1,723,310,453 sightings and 177,893,010 events instead of 1,621,771,175 and 167,425,709 (measured). Only the job and the exact forms gave the right numbers.

Release: v0.3

Decides: —

<a id="checkpoint"></a>
## Checkpoint

Each table has a row in the PostgreSQL table `derived` (`tbl`, `done_ins`, `epoch`, `state`) ([data.md#postgresql](data.md#postgresql)). After each step the job writes the new values first to ClickHouse, then commits them to PostgreSQL, which is the authority:

```sql
CREATE TABLE bigbrotr.derived_state (
  tbl      LowCardinality(String),
  done_ins UInt16,
  epoch    UInt32,
  state    Enum8('ok' = 1, 'rebuilding' = 2, 'failed' = 3),
  updated  DateTime64(3)
) ENGINE = ReplacingMergeTree(updated) ORDER BY tbl
SETTINGS storage_policy = 'derived';
```

The delay of a derived table (q-63) is today minus `done_ins`. Each surface shows it; a stopped table is stale, never empty.

Release: v0.3

Decides: —

<a id="rebuild"></a>
## Tokens and rebuilds

An insert token survives `TRUNCATE` and `DROP PARTITION` (measured: the same token after either was skipped). So a rebuild that kept the old tokens would skip its own inserts. A rebuild always takes a new epoch.

Rebuild of one table:

1. In PostgreSQL: `state = 'rebuilding'`, `epoch = epoch + 1`. Reads of the table answer "rebuilding" with the age of the last good state.
2. `TRUNCATE` the table.
3. D = the last closed insert day at the start.
4. One `INSERT ... SELECT` per `created_at` month of the record, reading `ins ≤ D` with `FINAL` or `GROUP BY` the key, token `'<table>:<epoch>:m<YYYYMM>'`. Tables keyed by the first `ins` of a key get that `ins`, so their rows equal the day-by-day rows. Signed-delta tables (`replication`, `exclusive`) write the state at D with `ins = D`.
5. `OPTIMIZE TABLE ... FINAL`.
6. `done_ins = D`, `state = 'ok'`. The daily job continues at D + 1.

Step 4 for `relay_day`, one month (`{m_start}` and `{m_end}` are the bounds of the month in Unix seconds; the range prunes to one partition):

```sql
INSERT INTO bigbrotr.relay_day
SETTINGS insert_deduplication_token = 'relay_day:{epoch}:m{YYYYMM}'
SELECT relay, toDate(toDateTime(least(created_at, 4294967295))) AS day, mi, count()
FROM (SELECT created_at, id, relay, min(ins) AS mi FROM bigbrotr.sightings
      WHERE created_at >= {m_start} AND created_at < {m_end} AND ins <= {D}
        AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
      GROUP BY created_at, id, relay)
GROUP BY relay, day, mi;
```

The token matters only on the tables with `non_replicated_deduplication_window` (the `sum` tables); elsewhere it is ignored and a repeated month replaces itself. A rebuild that stops is started again from step 1 with a new epoch. `overlap` is rebuilt by running the monthly job for every month; `follows` and `relay_list` by their own step.

**Locators** (`id_index`, `tags`, `by_time`, `by_author`) take steps 1, 2, 4, 5 and 6 with two changes: step 4 reads every row of `events` in the month, with no `ins` limit and no token, because the chain keeps writing the locators during the rebuild (a duplicate row merges away); and their `derived` row is used only for `state`. While `state = 'rebuilding'`, a miss in the locator answers "index incomplete", as with an open mark ([data.md#locators](data.md#locators)).

Why per month: all sightings of an event share its `created_at`, so a month is exact on its own, and a one-pass rebuild of `relay_day` or `author_relay` needed 34 to 40 GB of memory on the corpus (measured). After a rebuild, `replication` and `exclusive` no longer show their state at days before D; `kind_day` and `relay_day` keep their per-day history.

When a table is rebuilt: it is new or its definition changed (migration), a prune removed rows it counted ([data.md#prune](data.md#prune)), a level raise from `meta` marked it ([A level raise](#level-raise)), a restore, or the user asks for it with `bigbrotr maintain rebuild <table>` ([cli.md](cli.md#rebuild)). At 10 G events (60 times the corpus) a rebuild of `relay_day` takes about 60 × 389 s = 6.5 h (estimate, linear).

Open: month-by-month rebuild times at 10 G events are not measured; the full-density test (R-25) measures one month.

Release: v0.3

Decides: R-18

<a id="level-raise"></a>
## A level raise

`events.ins` stays the first insert day of the id when a level is raised ([data.md#events](data.md#events)). So a richer row of an old event never enters `day_new`, and a daily step that reads `tags` from `day_new` never sees it. This section closes that gap.

A raise from `meta` to `lean` or `full` gives tags to rows that had none. No derived table reads `content` (byte counts use `content_len`, kept at every level), so a raise from `lean` to `full` changes no derived table. What each table that reads tags does after a raise of kind K from `meta`:

| Table | Reads tags of | After a raise from `meta` |
|---|---|---|
| `current` | addressable kinds 30000–39999 (the `d` tag; `meta` rows are left out) | marked for rebuild when K is addressable |
| `deletion` | kind 5 (`e` and `a` tags) | marked for rebuild when K = 5 |
| `follows` | kind 3 winners, from `events` | no mark: rebuilt from `events` after each `current` step, so a richer winner enters at the next step |
| `relay_list` | kind 10002 winners, from `events` | no mark: as `follows` |
| `tags` (locator) | every kind | no mark: the chain writes the locator rows of every body row it writes, a richer row of a stored id included ([data.md#locators](data.md#locators)) |

A table added later that reads tags or content from `day_new` joins the first two rows of this table, in the issue that adds it.

The rule:

1. `maintain` compares the levels of each new `config_log` row with the row before it ([data.md#small-record](data.md#small-record)). For each kind K raised from `meta` and each table marked in the table above, it writes a `level_raise` row (table, K) in state `waiting` ([data.md#postgresql](data.md#postgresql)).
2. The rows become richer as copies arrive again, live or by audit ([config.md#change-level](config.md#change-level)). The mark waits until the audit refetch of kind K that `config check` announced has ended (v0.4). With no refetch planned, and before v0.4, it waits one day.
3. `maintain` then runs the rebuild of the table ([#rebuild](#rebuild)) and sets the mark to `done`. The rebuild covers the whole table: `current` and `deletion` hold several kinds per part, and a rebuild is cheaper than a delete mutation (measured on the corpus: `current` 70.1 s; `deletion` about 20 s, estimate).
4. A richer row of kind K that collect writes after that rebuild adds 1 to `late` of the mark, in the PostgreSQL transaction of its `batch` row. `maintain` runs the rebuild again when `late > 0` and the last rebuild of the table is at least 7 days old, then sets `late = 0`.
5. While a mark is `waiting` or `rebuilding`, each surface that reads the table says "level raise of kind K: rebuild pending since T" next to the answer, as for a stale table.

`config check` prints, for each raise from `meta`, the tables that will be rebuilt and the estimated time of each ([config.md#config-check](config.md#config-check)). The estimate is the rebuild time measured on the corpus times the ratio of stored events to the 167,425,709 events of the corpus, marked "estimate".

Release: v0.3 (`current`), v0.4 (`deletion`, the audit wait)

Decides: R-10 (level raise keeps `ins`; the derived tables follow)

<a id="wide-day"></a>
## When one insert day touches all months

`WHERE ins = d` prunes little when one insert day has rows in every month: after merges, a granule holds rows of many insert days. The day pass then reads the whole `sightings` table. Measured: 3.23 G rows in 20.9 s per corpus day (each corpus bucket covers all months). Live data touches the newest one or two months and a few late rows: the late-row test read one month in 0.67 s (measured).

The worst case is a history import or a complete history sync: every insert day of it is wide. The job cannot skip old months, because a late row in any month changes its statistics. Cost at 10 G events (about 97 G sightings): about 97 / 3.23 × 20.9 s = 10.5 min per wide day for the pass (estimate, linear), plus the bodies of the new events. A long sync of N days costs N such passes; the job still finishes far inside one day.

Release: v0.3

Decides: R-09

<a id="monthly"></a>
## Monthly jobs

`overlap` needs every pair of relays of an event, so it runs per month, not per day.

- It runs for month M on the first closed day after M ends.
- It runs again for M when `relay_day` shows that M got at least 1% more (event, relay) pairs since its last run (start value).
- It covers the 1,000 relays with the most events in M (from `relay_day`).
- It reads M in slices of `created_at` days, at most 200 M sightings per slice (start value), and sums the pair counts. A slice is exact, because all sightings of an event share its `created_at`.

Measured: top 1,000, densest month 2026-03, direct pair count 9.9 s and 12.8 GB; top 200, all 267 months, 83.5 s. At 10 G events a dense month has about 18 times the sightings of 2026-03: about 3 min (estimate, linear).

Open: the 1% re-run threshold and the slice size are start values; the first live month sets them.

Release: v0.4

Decides: R-05

<a id="v03"></a>
## The tables, v0.3 set

Total 5.3 GB with the locators `by_time` and `by_author`, 31 B per event; 1.47 GB, 8.8 B per event without them (measured). Job about 47 s per day on this machine, most of it the shared pass (measured: 20.9 + 24.5 + 0.05 + 0.43 + 0.55 + 0.13 + 0.07 + 0.02 + 0.67 = 47.3 s).

<a id="kind-day"></a>
### kind_day

```sql
CREATE TABLE bigbrotr.kind_day (
  day   Date,             -- day(created_at)
  kind  UInt16,
  ins   UInt16,
  n     UInt64,           -- new events
  bytes UInt64            -- sum of content_len
) ENGINE = ReplacingMergeTree ORDER BY (day, kind, ins) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.kind_day
SELECT toDate(toDateTime(least(created_at, 4294967295))) AS day, kind, {d}, count(), sum(content_len)
FROM bigbrotr.day_new GROUP BY day, kind;
```

Questions: q-12, q-73, q-78, q-79, q-107. The NIP-01 class is computed from `kind` at read time. Needs: any level, any provenance. Measured: 7.4 MB, 1.15 M rows; 0.05 s per day; rebuild 13.6 s; 90 days by class 20 ms (direct 542 ms); content bytes per kind and month 13 ms (direct 7.45 s).

<a id="relay-day"></a>
### relay_day

```sql
CREATE TABLE bigbrotr.relay_day (
  relay UInt32, day Date, ins UInt16,
  n     UInt64            -- new (event, relay) pairs
) ENGINE = ReplacingMergeTree ORDER BY (relay, day, ins) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.relay_day
SELECT relay, toDate(toDateTime(least(created_at, 4294967295))) AS day, {d}, count()
FROM bigbrotr.day_pairs WHERE mi = {d} GROUP BY relay, day;
```

Questions: q-37, q-41, q-78, part of q-49 (relays with events per day, not relays online). Needs: provenance `all`. Measured: 151 MB, 47.5 M rows; 0.43 s per day; rebuild 389 s, 34.0 GB; one relay over 90 days 1–3 ms (direct 78–137 ms); relay page p50 6.1 ms (224 ms with the day first in the key).

<a id="relay-kind-month"></a>
### relay_kind_month

```sql
CREATE TABLE bigbrotr.relay_kind_month (
  relay UInt32, month UInt32, kind UInt16, ins UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, kind, ins) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.relay_kind_month
SELECT relay, toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, {d}, count()
FROM bigbrotr.day_pairs WHERE mi = {d} GROUP BY relay, month, kind;
```

Questions: q-39, q-41. Needs: provenance `all`. Measured: 68 MB, 19.8 M rows; 0.55 s per day; all relays and kinds of one month 15 ms (direct 1.90 s). Rebuild about 390 s (estimate, same input as `relay_day`).

<a id="relay-span"></a>
### relay_span

```sql
CREATE TABLE bigbrotr.relay_span (
  relay      UInt32,
  first_ca   SimpleAggregateFunction(min, UInt64),
  last_ca    SimpleAggregateFunction(max, UInt64),
  first_seen SimpleAggregateFunction(min, DateTime64(3)),
  last_seen  SimpleAggregateFunction(max, DateTime64(3))   -- latest first sighting on this relay
) ENGINE = AggregatingMergeTree ORDER BY relay SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.relay_span
SELECT relay, min(created_at), max(created_at), min(fs), max(fs)
FROM bigbrotr.day_pairs WHERE mi = {d} GROUP BY relay;
```

Questions: q-41. Needs: provenance `all`. Measured: 0.18 MB, 7,260 rows; 0.13 s per day; relay summary with `relay_day` and `relay_kind_month` 2–5 ms (direct 0.63–0.81 s). Rebuild about 400 s (estimate).

<a id="replication"></a>
### replication

```sql
CREATE TABLE bigbrotr.replication (
  month UInt32, kind UInt16,
  k     UInt32,           -- relays that hold the event
  ins   UInt16,
  delta Int64             -- signed: the sum over ins is the histogram
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, k, ins) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.replication
SELECT month, kind, k, {d}, sum(delta) FROM (
  SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, k_before AS k, toInt64(-1) AS delta
  FROM bigbrotr.day_events WHERE k_before > 0 AND k_after != k_before
  UNION ALL
  SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, k_after AS k, toInt64(1) AS delta
  FROM bigbrotr.day_events WHERE k_after != k_before)
GROUP BY month, kind, k;
```

Questions: q-64. Needs: provenance `all`. Measured: 6.0 MB, 1.68 M rows; 0.07 s per day; rebuild 45.8 s; all months 19 ms (direct 35.0 s). Equal to the direct query after the 16 days, after r2 and after r3. On the corpus it describes the Python crawler, not live propagation.

<a id="exclusive"></a>
### exclusive

```sql
CREATE TABLE bigbrotr.exclusive (
  relay UInt32, month UInt32, ins UInt16,
  delta Int64             -- events that this relay alone holds, signed
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, ins) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.exclusive
SELECT relay, month, {d}, sum(delta) FROM (
  SELECT only_after AS relay, toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, toInt64(1) AS delta
  FROM bigbrotr.day_events WHERE k_after = 1 AND k_before != 1
  UNION ALL
  SELECT only_before AS relay, toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, toInt64(-1) AS delta
  FROM bigbrotr.day_events WHERE k_before = 1 AND k_after > 1)
GROUP BY relay, month;
```

Questions: q-38. Needs: provenance `all`. Measured: 0.42 MB; 0.02 s per day; all months 6 ms (direct 35.6 s). Rebuild about 46 s (estimate).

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
SETTINGS non_replicated_deduplication_window = 10000, storage_policy = 'derived';

INSERT INTO bigbrotr.author_kind
SETTINGS insert_deduplication_token = 'author_kind:{epoch}:{d}'
SELECT pubkey, kind, count(), min(created_at), max(created_at), {d}
FROM bigbrotr.day_new GROUP BY pubkey, kind;
```

Questions: q-5 (the kinds of an author), q-7, q-75 (new authors by `first_ins`), q-80 (by kind), q-102, q-103, q-105. Needs: any level, any provenance. Measured: 1.24 GB, 30.3 M rows; 0.67 s per day; rebuild 17.8 s; author summary 2 ms (direct 13 ms); new authors per month 0.68 s (direct 2.03 s); events per pubkey 0.82 s (direct 0.98 s).

Release: v0.3

<a id="v04"></a>
## The tables, v0.4 set

Total 5.4 GB, 32 B per event (measured). The job grows by 7.0 s per day (measured: 0.47 + 1.31 + 0.55 + 2.97 + 0.03 + 1.62 = 6.95 s), plus 26 s to rebuild `follows` and `relay_list` after `current` (measured).

<a id="author-day"></a>
### author_day and active_authors

```sql
CREATE TABLE bigbrotr.author_day (       -- exact set of active authors per day
  day Date, pk8 FixedString(8)
) ENGINE = ReplacingMergeTree ORDER BY (day, pk8) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.author_day
SELECT DISTINCT toDate(toDateTime(least(created_at, 4294967295))) AS day,
       toFixedString(substring(pubkey, 1, 8), 8)
FROM bigbrotr.day_new;

CREATE TABLE bigbrotr.active_authors (   -- exact counts per period, recomputed for the periods day d touched
  period Enum8('day' = 1, 'week' = 2, 'month' = 3),
  start  Date,
  n      UInt64,
  as_of  UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (period, start) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.active_authors
SELECT 'month', toStartOfMonth(day) AS start, uniqExact(pk8), {d}
FROM bigbrotr.author_day
WHERE toStartOfMonth(day) IN (SELECT DISTINCT toStartOfMonth(toDate(toDateTime(least(created_at, 4294967295))))
                              FROM bigbrotr.day_new)
GROUP BY start;                          -- the same for 'day' (start = day) and 'week' (start = toMonday(day))
```

Questions: q-74, q-75 (retention cohorts with `author_kind.first_ins`). Needs: any level, any provenance. Measured `author_day`: 274 MB, 8 B per row; 0.47 s per day; DAU of a month 5 ms (direct 88 ms); MAU over all months 0.60 s (direct 1.07 s). `pk8` collisions at 24.7 M authors: about 1.7 × 10⁻⁵ pairs (estimate). `active_authors` exists because MAU computed with `uniqExact` at read time slowed the writer at 32 clients (measured); a read of `active_authors` is one row.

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
SETTINGS non_replicated_deduplication_window = 10000, storage_policy = 'derived';

INSERT INTO bigbrotr.current
SETTINGS insert_deduplication_token = 'current:{epoch}:{d}'
SELECT kind, pubkey,
       if(kind >= 30000, arrayElement(arrayFilter(t -> t[1] = 'd', tags), 1)[2], '') AS dt,
       max((created_at, bitNot(id))), count()
FROM bigbrotr.day_new
WHERE (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999
       OR (kind BETWEEN 30000 AND 39999 AND level != 'meta'))
  AND created_at <= toUInt64(toUnixTimestamp(arrival)) + 86400     -- the future rule
GROUP BY kind, pubkey, dt;
```

The rules (winner, future rule, marks) are in [data.md#current-state](data.md#current-state). Questions: q-23, q-24, q-25 (also direct), q-26, q-29 (with `deletion`). Needs: any level for replaceable kinds, `lean` or `full` for addressable kinds. Measured: 20,993,745 winners (kind 0: 6,778,477; kind 3: 6,410,641; kind 10002: 1,879,050; addressable: 5,683,855) of 25,652,715 versions; 1.46 GB; 1.31 s per day; rebuild 70.1 s, 38.6 GB; kind 3 equal to the record over all time; latest kind 0 of 10,000 pubkeys 22–26 ms (direct 33–36 ms). Exit test: the latest kind 0 of one author reads in less than 20 ms (start value).

<a id="deletion"></a>
### deletion

```sql
CREATE TABLE bigbrotr.deletion (
  tk     Enum8('e' = 1, 'a' = 2, 'v' = 3),   -- id, coordinate, vanish (kind 62)
  target String,                             -- id bytes, 'kind:pubkey:d', or pubkey bytes
  author FixedString(32),
  del_ca SimpleAggregateFunction(max, UInt64)
) ENGINE = AggregatingMergeTree ORDER BY (tk, target, author) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.deletion
SELECT if(t[1] = 'e', 'e', 'a') AS tk, if(t[1] = 'e', unhex(t[2]), t[2]) AS target, pubkey, max(created_at)
FROM (SELECT * FROM bigbrotr.day_new WHERE kind = 5) ARRAY JOIN tags AS t
WHERE t[1] IN ('e', 'a') AND length(t) >= 2 AND (t[1] = 'a' OR length(t[2]) = 64)
GROUP BY tk, target, pubkey;

INSERT INTO bigbrotr.deletion                -- vanish requests (kind 62): the target is the author
SELECT 'v', toString(pubkey), pubkey, max(created_at)
FROM bigbrotr.day_new WHERE kind = 62 GROUP BY pubkey;
```

Questions: q-29. Needs: `lean` or `full` for kind 5. Measured: 10.1 M rows, 0.49 GB; 0.55 s per day; marks on all 20,993,745 winners in 8.5 s: 84,732 deleted by id, 742,580 by coordinate, 12,534 expired before the corpus end. Rebuild about 20 s (estimate). The `v` rows are not measured.

<a id="follows"></a>
### follows

```sql
CREATE TABLE bigbrotr.follows (dst FixedString(32), src FixedString(32))
ENGINE = MergeTree ORDER BY (dst, src) SETTINGS storage_policy = 'derived';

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

<a id="relay-list"></a>
### relay_list

```sql
CREATE TABLE bigbrotr.relay_list (
  pubkey FixedString(32),
  url    String,                         -- canonical form by the URL rules
  marker LowCardinality(String)          -- '', 'read', 'write'
) ENGINE = MergeTree ORDER BY (pubkey, url) SETTINGS storage_policy = 'derived';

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

<a id="author-relay"></a>
### author_relay

```sql
CREATE TABLE bigbrotr.author_relay (
  pk8 FixedString(8), relay UInt32, ins UInt16,
  n   UInt64                             -- new (event, relay) pairs of this author
) ENGINE = ReplacingMergeTree ORDER BY (pk8, relay, ins) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.author_relay
SELECT toFixedString(substring(b.pubkey, 1, 8), 8) AS pk8, p.relay, {d}, count()
FROM bigbrotr.day_pairs AS p
JOIN (SELECT created_at, id, pubkey FROM bigbrotr.day_new
      UNION ALL
      SELECT created_at, id, any(pubkey) FROM bigbrotr.events
      WHERE (created_at, id) IN (SELECT created_at, id FROM bigbrotr.day_events WHERE k_before > 0)
      GROUP BY created_at, id) AS b USING (created_at, id)
WHERE p.mi = {d}
GROUP BY pk8, p.relay;
```

The author comes first in the key because the main read is "relays of an author"; "authors of a relay" was measured fast enough on this key. Questions: q-40, q-42, q-80 (by relay), q-86. Needs: provenance `all`. Measured: 390.3 M rows, 1.34 GB; 2.97 s per day; rebuild 704.7 s, 40.0 GB; relays of an author 4–5 ms (direct 68 ms); distinct authors of a large relay 0.14 s (direct 130.5 s). The authors of old events come from `events` (188 M rows read on the replay day).

<a id="delay-first"></a>
### delay_first

```sql
CREATE TABLE bigbrotr.delay_first (
  month UInt32, kind UInt16,
  b     Int8,             -- -1: first sighting before created_at; 0: same second; i: 2^(i-1) <= delay < 2^i s
  ins   UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (month, kind, b, ins) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.delay_first
SELECT toYYYYMM(toDateTime(least(n.created_at, 4294967295))) AS month, n.kind,
       multiIf(e.fs_s < n.created_at, toInt8(-1), e.fs_s = n.created_at, toInt8(0),
               toInt8(floor(log2(e.fs_s - n.created_at)) + 1)) AS b,
       {d}, count()
FROM bigbrotr.day_new AS n
INNER JOIN (SELECT created_at, id, toUInt64(toUnixTimestamp(assumeNotNull(fl))) AS fs_s
            FROM bigbrotr.day_events WHERE fl IS NOT NULL) AS e
        ON e.created_at = n.created_at AND e.id = n.id
GROUP BY month, n.kind, b;
```

From `day_new` joined with `day_events`: the first live arrival minus `created_at` of each new event, in whole seconds. Only sightings of method `live` (and `live_auth`) count: a `req`, `neg` or `import` time says when BigBrotr asked or what an archive wrote, not when the event arrived ([data.md#sightings](data.md#sightings)). A new event without a live sighting has no delay and is not in the table. Questions: q-32, q-67 (backdated: large b; future: b = -1). Needs: provenance `all`. Measured: 0.65 MB; 0.03 s per day; all months 10 ms (direct 20.6 s). Rebuild about 46 s (estimate).

<a id="relay-lag"></a>
### relay_lag

```sql
CREATE TABLE bigbrotr.relay_lag (
  relay UInt32, month UInt32,
  b     Int8,             -- buckets as delay_first, of (first live arrival on this relay − first live arrival anywhere)
  ins   UInt16, n UInt64
) ENGINE = ReplacingMergeTree ORDER BY (relay, month, b, ins) SETTINGS storage_policy = 'derived';

INSERT INTO bigbrotr.relay_lag
SELECT p.relay, toYYYYMM(toDateTime(least(p.created_at, 4294967295))) AS month,
       multiIf(lag = 0, toInt8(0), toInt8(floor(log2(lag)) + 1)) AS b, {d}, count()
FROM (SELECT p.relay, p.created_at,
             toUInt64(toUnixTimestamp(assumeNotNull(p.fl))) - toUInt64(toUnixTimestamp(assumeNotNull(e.fl))) AS lag   -- never negative
      FROM bigbrotr.day_pairs AS p
      INNER JOIN bigbrotr.day_events AS e ON e.created_at = p.created_at AND e.id = p.id
      WHERE p.mi = {d} AND p.fl IS NOT NULL) AS p
GROUP BY p.relay, month, b;
```

From `day_pairs` with `mi = d` joined with `day_events`, live arrivals only, as in `delay_first`: a pair whose first sighting on day *d* has no `live` row is not in the table, and the reference time is the first live arrival anywhere. The lag of a pair is fixed on the day the pair is new; a later, earlier live arrival on another relay does not change it. Questions: q-66. Needs: provenance `all`. Measured: 19 MB; 1.62 s per day; one month 5 ms (direct 4.1 s). Rebuild about 400 s (estimate).

The measurements of `delay_first` and `relay_lag` were taken on the corpus over all sightings, before the live-only rule; they are an upper bound of the cost. With the rule both tables are empty on the corpus, because the corpus import writes every sighting with method `import` ([data.md#import](data.md#import)): its `first_seen` is the crawl time of the Python predecessor, not an arrival. The `fl` column adds one nullable timestamp per row to the working tables (cost not measured).

<a id="overlap"></a>
### overlap

```sql
CREATE TABLE bigbrotr.overlap (
  r1 UInt32, month UInt32, r2 UInt32,
  n  UInt64,              -- events held by both
  as_of UInt16
) ENGINE = ReplacingMergeTree(as_of) ORDER BY (r1, month, r2) SETTINGS storage_policy = 'derived';
-- each pair is stored in both directions, so a read by one relay hits the key
```

Built by the monthly job ([#monthly](#monthly)). Read rules: Jaccard = n / (events(r1) + events(r2) − n), containment of r1 in r2 = n / events(r1), with events per relay and month from `relay_day`. Relays of one month with Jaccard ≥ 0.99 and at least 10,000 shared events form a group; the corrected relay count is the number of groups. Questions: q-71, q-72. Needs: provenance `all`. Measured: top 1,000 over all months 27.6 MB one way; top 200 1.5 MB; equal to the bitmap method in every pair; a read is milliseconds.

Release: v0.4

<a id="reads"></a>
## Reads

One `bb.*` view per statistics table ([data.md#views](data.md#views)). Each view reads with `FINAL` (or `GROUP BY` the key), sums over `ins`, and adds `as_of` from `derived_state`:

```sql
CREATE VIEW bb.relay_day AS
SELECT r.url AS relay_url, t.relay AS relay, t.day AS day, sum(t.n) AS n,
       (SELECT done_ins FROM bigbrotr.derived_state FINAL WHERE tbl = 'relay_day') AS as_of
FROM bigbrotr.relay_day AS t FINAL
INNER JOIN bigbrotr.relays AS r ON r.id = t.relay
GROUP BY relay_url, relay, day
COMMENT 'New (event, relay) pairs per relay and created day. Exact as of insert day as_of.';
```

A number "at an instant" (q-78) is the same sum with `ins ≤ T`: reproducible for the tables that keep per-day history. A relay statistic for a period with provenance `off` reads "not recorded" ([data.md#exact-counts](data.md#exact-counts)).

Release: v0.3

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

Release: v0.3

Decides: R-05, R-08, R-18

<a id="later"></a>
## Later

Definitions fixed now, tables built in the release named.

| What | Definition | Release |
|---|---|---|
| Spread per event | max − min `first_seen` over `live` sightings of an event with k ≥ 2; nearest-rank p50, p95, max per (month, kind). Rows of method `req`, `neg` or `import` never enter a delay, as in `delay_first` and `relay_lag`. Table form as `delay_first` | v0.6 |
| Selective availability | Sample ids requested again per relay: served (S), not served (N), unknown (U). Report N / (S + N) only with at least 20 classified; unknown is not zero | v0.6 |
| Deletion compliance | Relays that still serve an event after a valid deletion: `deletion` joined with `sightings`, and sessions for "still" | v0.6 |
| Events every relay lost | Events whose every relay has a latest transition `gone` | v0.6 |
| Evidence of censorship | E on k relays, `absent` on R within an `ok` window, kind not skipped ([data.md#presence](data.md#presence)) | v0.6 |
| Relay quality | A = S / (S + F) over time-weighted checks; L = exp(−p50 µs / 10⁶); Q = 0.625 A + 0.375 L, only with at least 5 attempts | v0.8 |
| Ranking | Personalized PageRank with declared seeds: α = 0.85, stop at L1 change below 10⁻⁸ or 256 passes; no output without convergence; percentile normalization; one computation on the corpus graph ends in less than 15 minutes (start value) | v0.8 |
| Zap totals | Per receiver (`p`) and per zapped event (`e`), per month: count and sum of msat of the kind 9735 receipts, the amount read from the `bolt11` invoice in the receipt. A receipt without a valid amount is counted apart. The receipt is not checked against the LNURL server of the receiver (that lookup is a later row) | v0.8 |
| Multi-letter tags, client usage | A job on the tags of the day (`client`, `expiration`, `bolt11`, `alt`) | later row (trigger: a user asks) |

Release: v0.6, v0.8, later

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
| q-7 | Summary of an author | `author_kind` (2 ms) | v0.3 |
| q-8 | Activity of an author, 90 days | `by_author` | v0.3 |
| q-9 | Global feed of kind K | `by_time` (2–3 ms) | v0.3 |
| q-10 | All events of kind K in month M | direct, `events` partition and key | v0.1 |
| q-11 | Everything since T | `by_time` per kind, or a `sightings` window (0.06 s per day) | v0.3 |
| q-12 | Content bytes per kind and month | `kind_day` (13 ms) | v0.3 |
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
| q-30 | Relays that still serve deleted events | deletion compliance ([#later](#later)) | v0.6 |
| q-31 | Which relays had E, first seen when | `sightings` key (2.0 ms) | v0.1 |
| q-32 | First sighting anywhere; delay (live arrivals only) | `sightings` key; distribution in `delay_first` | v0.1, v0.4 |
| q-33 | Is E on R at T | presence rule, `bb.presence` | v0.3 |
| q-34 | Proven absence per access class | presence rule with `sessions.access` | v0.4 |
| q-35 | Spread across relays of a set of events | direct, `sightings` key per event | v0.3 |
| q-36 | Page of an event | direct: `sightings`, `transitions`, `sessions` | v0.3 |
| q-37 | What do you keep of my relay R | `relay_day` (1–3 ms) | v0.3 |
| q-38 | Events exclusive to R in month M | `exclusive` (6 ms) | v0.3 |
| q-39 | Counts per kind and relay | `relay_kind_month` (15 ms) | v0.3 |
| q-40 | Authors per relay; relays of an author | `author_relay` (4–5 ms; 0.14 s) | v0.4 |
| q-41 | Summary of a relay | `relay_day` + `relay_span` + `relay_kind_month` (2–5 ms); authors from `author_relay` | v0.3 |
| q-42 | Outbox correctness | `relay_list` + `author_relay` (7.0 s for all authors) | v0.4 |
| q-43 | List of relays with state, NIP-11, RTT | `bb.relay`, `relay_latest` | v0.4 |
| q-44 | Health history of R | `relay_health_day`, `checks` | v0.4 |
| q-45 | NIP-11 history, conformance | `checks` (nip11) + `docs` | v0.4 |
| q-46 | Software and versions over time | `relay_health_day.doc` + `docs` | v0.4 |
| q-47 | NIP support | `relay_latest` + `docs` | v0.4 |
| q-48 | Relays and events per network | `relays.network` + `relay_day` | v0.4 |
| q-49 | Relays online, new, dead per day | `relay_health_day`, `relay_state_log` | v0.4 |
| q-50 | TLS expiry, DNS, country, ASN | `checks` + `certs` + `ip_info` | v0.4 |
| q-51 | Relays that ask AUTH, payment, limit writes | `relay_latest` (reasons) + `docs` | v0.4 |
| q-52 | Availability, latency per relay and day | `relay_health_day` | v0.4 |
| q-53 | Behaviour of R toward collection | direct on `sessions` (status counts) | v0.3 |
| q-54 | Build the 30166 of R | `relay_latest` ([nip66.md](nip66.md)) | v0.4 |
| q-55 | The 30166 of other monitors | `tags` #d with kind 30166 | v0.4 |
| q-56 | Census of the monitors | direct on kinds 10166 and 30166 | v0.4 |
| q-57 | Candidate URLs from stored events | discovery job ([census.md#sources](census.md#sources)) | v0.4 |
| q-58 | Coverage of R: windows, holes, skipped kinds | direct on `sessions` | v0.3 |
| q-59 | Coverage matrix per month | direct on `sessions` (≪ 1 row per event; not measured) | v0.3 |
| q-60 | A count with an honest denominator | direct: `sessions` windows joined to the count | v0.3 |
| q-61 | Completeness against other sets | direct on `sessions` (`found`, `missing`) of NIP-77 history | v0.4 |
| q-62 | Share of lean and meta rows per kind | direct on `events` per partition (`level`); not measured | v0.3 |
| q-63 | Delay of derived tables, watermark | `derived_state`, `batch` | v0.3 |
| q-64 | Replication factor per kind and month | `replication` (19 ms) | v0.3 |
| q-65 | Spread per event, live only | spread table ([#later](#later)) | v0.6 |
| q-66 | Lead ranking (live arrivals only) | `relay_lag` (5 ms per month) | v0.4 |
| q-67 | Publication delay, backdated, future (live arrivals only) | `delay_first` (10 ms) | v0.4 |
| q-68 | Selective availability | availability ([#later](#later)) | v0.6 |
| q-69 | Events that all relays lost | [#later](#later) | v0.6 |
| q-70 | Evidence of censorship | [#later](#later) | v0.6 |
| q-71 | Overlap, Jaccard, groups, corrected count | `overlap` | v0.4 |
| q-72 | Who mirrors my relay R | `overlap` (containment) | v0.4 |
| q-73 | Events per day by kind and class | `kind_day` (20 ms for 90 days) | v0.3 |
| q-74 | Active users per day, week, month | `active_authors`, `author_day` | v0.4 |
| q-75 | New pubkeys, retention cohorts | `author_kind.first_ins` + `author_day` (0.68 s) | v0.4 |
| q-76 | New and unknown kinds per month | direct on `kind_day` (first month of each kind 16 ms) | v0.3 |
| q-77 | Client usage | dropped now: needs the `client` tag (multi-letter); later row | later |
| q-78 | Reproducible numbers at an instant | sums with `ins ≤ T` over `kind_day`, `relay_day` | v0.3 |
| q-79 | Byte share of each kind | `kind_day` | v0.3 |
| q-80 | Concentration of authors per relay or kind | direct on `author_relay`, `author_kind`; not measured | v0.4 |
| q-81 | Follow edges | `follows`; the followed list from the kind 3 winner | v0.4 |
| q-82 | Mutuals, 2-hop set | `follows` by key | v0.4 |
| q-83 | PageRank, NIP-85 | ranking ([#later](#later)) | v0.8 |
| q-84 | Zaps received and sent | counts: `tags` #p and #e with kind 9735 (v0.1); msat totals: zap totals ([#later](#later), v0.8) | v0.1 |
| q-85 | Quality score and ranking of relays | relay quality ([#later](#later)) | v0.8 |
| q-86 | Recommended relays | `follows` + `author_relay`; not measured | v0.4 |
| q-87 | Attestation of a compromised key | `tags` #p with the attestation kind | v0.1 |
| q-88 | Substring search | direct scan of `content` through read-only SQL | v0.3 |
| q-89 | NIP-50 full-text search | text index ([api.md](api.md)) | v0.7 |
| q-90 | Profile search by name or NIP-05 | text index over `current` kind 0 | v0.7 |
| q-91 | Daily rebuild of an analysis | read-only SQL with `ins > last` | v0.3 |
| q-92 | Export of a month | `bigbrotr export` with a month filter ([data.md#export](data.md#export)) | v0.4 |
| q-93 | Daily delta by insert day | `bigbrotr export --after` | v0.4 |
| q-94 | Custom slice, JSONL | `bigbrotr export` | v0.4 |
| q-95 | Provenance of a relay in a file | `bigbrotr export` of `sightings` for one relay | v0.4 |
| q-97 | Graph and ranking in Parquet | export of `follows` and ranks | v0.8 |
| q-102 | Lifetime classes of pubkeys | `author_kind` (first, last) | v0.4 |
| q-103 | Events per pubkey; pubkeys used once | direct on `author_kind` (0.82 s) | v0.3 |
| q-104 | Coverage of the top N relays | direct per month on `sightings` with the top N from `relay_day`; not measured | v0.4 |
| q-105 | Intersections of pubkey sets per kind | `author_kind` (one scan of 1.24 GB); not measured | v0.4 |
| q-106 | RTT distribution, clearnet against Tor | direct on `checks` with `relays.network` | v0.4 |
| q-107 | Monthly share per kind | `kind_day` (13 ms) | v0.3 |

The catalogue has no q-96 and no q-98 to q-101.

Release: v0.1 to v0.8

Decides: —

<a id="not-verified"></a>
## Not verified

- Production disks, a production-size store and live data; every figure at 10 G events is a linear estimate.
- Rebuilds of `relay_kind_month`, `relay_span`, `relay_lag`, `exclusive`, `delay_first`, `author_day`, `deletion`: estimated from tables with the same input.
- The future rule (the corpus has no future-dated event), the `v` deletion rows, `active_authors`.
- The direct pair count for the top 1,000 relays over all months (one month measured).
- Month-by-month rebuilds at 10 G events.
- The reads marked "not measured" in the question map.

Release: —

Decides: —
