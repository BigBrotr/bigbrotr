# Architecture

Lock: `plan`. Only what must be decided before the first row of data to keep, and what code cannot state yet. A section is deleted when code or a test states it. The mechanisms are in [spec/](spec/); the decisions with their studies are in [../DECISIONS.md](../DECISIONS.md).

## What freezes

The data of v0.1 and v0.2 is disposable. The data to keep starts at v0.3. After the freeze, a change to the keys of `sightings` at the size below rewrites about 97 G rows (estimate).

| What | Frozen from | Size at the last row of the train |
|---|---|---|
| The set of engines: ClickHouse 26.8 holds the record and answers reads; PostgreSQL 18 coordinates | v0.1 | 6.4 to 14.4 TB in ClickHouse at 10 G events (estimate); megabytes in PostgreSQL |
| `events`: key `(kind, pubkey, created_at, id)`, partition (class, month of `created_at`), types, codecs, version rule `65536 × level + (65535 − ins)` | v0.2 | 10 G rows, 4.5 to 11.5 TB; a rewrite takes about 8.5 h plus 14.3 h of merge (estimate from 328,600 rows/s measured) |
| The class 1 kind list (4, 334, 445, 1000, 1059, 30078, 31234) | v0.2 | in the partition expression of `events` |
| `sightings`: key `(created_at, id, relay, method)`, one time per sighting (`first_seen`, ms), `method` values | v0.2 | 97 to 231 G rows, 0.6 to 1.5 TB; a rewrite takes about 8.1 h plus the merge (estimate from 3.32 M rows/s measured) |
| `level` values `full`, `lean`, `meta`, `skip`; `lean` keeps tags and signature | v0.2 | decides the surviving row in every merge |
| `ins`: the first insert day (UTC) of a row, in `events` and `sightings` | v0.2 | every statistic, export delta and rebuild selects by it |
| Time units: `created_at` UInt64 seconds, `first_seen` DateTime64(3) | v0.2 | in the keys and every delay statistic |
| The meaning of `sessions` and of the presence rule (unknown is not zero) | v0.2 | every coverage and absence answer |
| Relay identity: canonical URL with path, URL rules v1, ids never reused, aliases merged into their relay | v0.3 | the relay id is in the key of every sighting |

Free after the freeze: every derived table (rebuilt from the record), the census tables until v0.4, the `bb.*` views until v0.5, the codecs of small tables. Details: [spec/data.md#freeze](spec/data.md#freeze), [spec/data.md#migrations](spec/data.md#migrations).

## Data model

```mermaid
flowchart LR
  subgraph PG[PostgreSQL: coordination]
    relay[relay / host / endpoint / candidate] --- cursor[cursor]
    batch[batch: one row per acknowledged epoch] --- derived[derived: checkpoint per table]
    wanted[wanted] --- job[job] --- gov[governor / relay_status] --- outbox[outbox]
  end
  subgraph REC[ClickHouse record, fsync]
    events[(events)] --> sightings[(sightings)]
    sightings --- sessions[(sessions)] --- transitions[(transitions)]
    checks[(rounds / checks / docs / certs / ip_info / alias_tests)]
    relays[(relays / hosts / relay_state_log)]
  end
  subgraph DER[ClickHouse derived, rebuilt by SQL]
    loc[id_index / tags / by_time / by_author]
    stats[statistics tables]
    census[relay_latest / relay_health_day]
  end
  events --> loc
  events --> stats
  sightings --> stats
  checks --> census
  batch -. closes insert days .-> stats
```

| Table | One row is | Key | Rows per event |
|---|---|---|---|
| `events` | a signed event at the level of its kind | `(kind, pubkey, created_at, id)` | 1 |
| `sightings` | relay R served or announced event E, first time, by method | `(created_at, id, relay, method)` | 9.69 (measured, corpus) |
| `sessions` | one request to one relay: method, access, window, result | `(relay, method, id)` | ≪ 1 |
| `transitions` | relay R stopped (`gone`) or resumed (`back`) serving E | `(created_at, id, relay, at)` | ≪ 1 |
| `checks` | one census check of one subject in one round | `(type, host, relay, at)` | — |
| `id_index`, `tags`, `by_time`, `by_author` | locators into the `events` key | by id, tag, kind and time, author and time | 1, 2.86, 1, 1 |
| statistics tables | counts per insert day, exact by `FINAL` or `GROUP BY` | see [spec/statistics.md](spec/statistics.md) | — |

Rules that hold the model together:

- **Order instead of foreign keys.** Every 2 s the writer writes `events`, then `sightings`, `transitions` and the locators, then `sessions`, then one PostgreSQL transaction. A sighting never exists without its body; progress is never newer than the data ([spec/data.md#write-chain](spec/data.md#write-chain)).
- **Exact counts only through the merge rules.** Rows repeat until a merge. Public counts read `FINAL` or `GROUP BY` the key through `bb.*` views; `maintain` compacts each partition that received rows ([spec/data.md#exact-counts](spec/data.md#exact-counts)).
- **Statistics per insert day.** One job per closed insert day fills every statistics table; a re-run writes the same rows ([spec/statistics.md#day-job](spec/statistics.md#day-job)).

Full DDL: [spec/data.md](spec/data.md) and [spec/statistics.md](spec/statistics.md).

## Size budget

Measured on the whole corpus (167,425,709 events, 1,621,771,175 sightings after the alias merge) in the final DDL, after `OPTIMIZE FINAL`, on the development disk ([spec/data.md#sizes](spec/data.md#sizes)):

| Part | Bytes per event (measured) |
|---|---|
| `events` (`full`) | 447.1 |
| `sightings` | 52.1 (5.38 B per row × 9.69) |
| locators | 75.8 (`id_index` 16.3, `tags` 37, `by_time` 11.2, `by_author` 11.3) |
| statistics, v0.3 and v0.4 sets | 40.8 |

Planning size of the last row of the train: 10 G events at about 10 M new events per day (estimate). Arithmetic in [spec/data.md#projection](spec/data.md#projection):

| Case | Per event | At 10 G events | Record only |
|---|---|---|---|
| base: corpus bodies, 9.69 relays per event, ms times (+1.25 B per sighting, estimate) | 643 B | 6.43 TB | 5.26 TB |
| heavy: 1,150 B bodies, 23.08 relays per event | 1,435 B | 14.35 TB | 13.18 TB |

Against the target machine:

| Resource | Need | Source |
|---|---|---|
| Disk growth | 6.4 GB per day in the base case | 643 B × 10 M (estimate) |
| Free space for compaction | the largest partition: about 134 GB of `events` and 19 GB of `sightings` for a month of 300 M events | estimate |
| Write rate | 300,000 sightings/s peak in a history sync; the chain wrote 2 M sightings/s with fsync | measured, engine probe |
| Statistics job | 54.3 s per corpus day for all tables of the v0.3 and v0.4 sets (sum of the step medians of 14 days); about 10.5 min for the pass of one wide day at 10 G events | measured; estimate, linear |
| Collector memory | dedupe map 1.28 GB for 48 h at 10 M events per day | estimate ([spec/collect.md#dedupe-map](spec/collect.md#dedupe-map)) |
| Read latency | event by id p95 20.5 ms cold; statistics reads 2 to 20 ms | measured |

Machine sizes per preset are in [spec/deploy.md#sizing](spec/deploy.md#sizing).

## Reserved

Nothing is built for these now. Each has its trigger.

| What | Room kept by the freeze | Trigger |
|---|---|---|
| `method` values `live_auth`, `req_auth`, `neg_auth` | values 5 to 7 of the `sightings` enum | AUTH to relays is turned on ([spec/collect.md#auth](spec/collect.md#auth)) |
| Bitmaps of events per relay | none needed: built from `sightings` | a question that needs set operations on many relays at once; measured cost today 8.3 GB of state for no speed gain |
| An id store in front of `events` | none needed: built from `events` | event by id p95 above 200 ms cold on a production disk |
| Cold volume for old partitions | the `record` storage policy can take a second volume; class 1 partitions move whole ([spec/data.md#class-1](spec/data.md#class-1)) | a user with a second disk class asks |
| A ClickHouse object storage disk | the `record` storage policy can take an S3 disk (backups already go to object storage when the user names it) | an installation outgrows its local disks (R-07) |
| A read replica | the reader user and the `bb.*` views are the only read contract | reads slow the writer under the limits of [spec/flow.md#reader-limits](spec/flow.md#reader-limits) |
| The partition overflow values `0` and `1` | dates before 2020 and from 2040 | none: they are the rule for absurd dates |
