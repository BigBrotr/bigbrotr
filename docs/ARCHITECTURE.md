# Architecture

Lock: `plan`. One page: what freezes at `1.0.0`, the data model, the size budget. The mechanisms are in [spec/](spec/); the decisions with their reasons are in [../DECISIONS.md](../DECISIONS.md). A section goes when code or a test states it.

<a id="what-freezes"></a>
## What freezes

Until `1.0.0` nothing is frozen and no data is kept: a change of a table edits the one file of its engine ([spec/data.md#fold](spec/data.md#fold)), and a database with other tables is made new; a changed table of the statistics alone is counted again ([spec/data.md#statistics-file](spec/data.md#statistics-file)); a view, a right or a limit changes with every row kept ([spec/data.md#views-file](spec/data.md#views-file), [spec/data.md#access-file](spec/data.md#access-file)). At `1.0.0` the logical model (what a row means) and the physical layout (how rows lie on disk) of the record freeze together: from then on a change needs a migration that keeps data, and an upgrade is supported from the release before only ([spec/deploy.md#upgrade](spec/deploy.md#upgrade)). The long proofs that the layout holds at size run before that ([EXIT.md](EXIT.md)); a result that changes an item changes it while a change costs only the work.

Why each item is costly to change later; its checks and proofs are in [spec/data.md#freeze](spec/data.md#freeze):

| What freezes | What rests on it, at 10 G events |
|---|---|
| The set of engines: ClickHouse 26.8 holds the record and answers reads; PostgreSQL 18 coordinates | 4.8 to 14.4 TB in ClickHouse (estimate); megabytes in PostgreSQL |
| `events`: columns, types, key `(kind, pubkey, created_at, id)`, the values and the version rule of `level`, and the rule of a lowered row ([spec/data.md#levels](spec/data.md#levels)) | 2.8 to 11.5 TB; a rewrite takes about 8.5 h plus 14.3 h of merge (estimate from 328,600 rows/s measured) |
| `copy_changes`: columns, types, key `(created_at, id, relay_url_id, change_number, method, with_auth, import_id)`; `relay_url_id` is the URL that was read; a row for each time that it changed whether the relay gives the event (0 found, 1 not found, 2 found again) | the largest table: one row for each copy that was found once and stays; a rewrite is the longest one |
| `insert_day`: the first insert day (UTC) of a row, in `events` and `copy_changes`; time units: `created_at` UInt64 seconds, `noticed_at` DateTime64(3) | every statistic and rebuild selects by it |
| The meaning of `readings`: what was looked at, how far down it was read, why it ended, and `listed` (NULL: the relay gave no list) | every answer that says that an event was not found: unknown is not zero |
| Relay identity: canonical URL with path, the URL rules, ids never reused, one `relay_url_id` per URL in every row; the whole relay (`relay_id`) applied at read time through the relay map ([spec/data.md#canonical](spec/data.md#canonical)) | the URL is in the key of every copy; alias decisions live in the map, never in the record |
| Partition granularity: `events` and `copy_changes` by month of `created_at`, and the kinds 0, 3, 5, 62 and 10002 of every time in one | a month: about 85 GB of `events` in the base case, 345 GB in the heavy case, kept in a few parts below the engine merge limit (150 GiB) |
| Fsync policy: ClickHouse syncs every merged part; a `syncfs` covers the inserts, of the record and of every locator, and where it cannot reach the disk of ClickHouse each insert of the record, the statistics and `by_arrival` has its own sync ([spec/flow.md#one-sync](spec/flow.md#one-sync)) | the chain time and what a power loss can lose |
| Codecs and index granularity of `events`, `copy_changes`, `readings` | a codec change rewrites the parts |

The census tables and the `bb.*` views freeze then too. Never frozen: every derived table (rebuilt from the record) and the codecs of small tables. The API, the `--json` documents, the export format and the configuration freeze at the same release.

## Data model

```mermaid
flowchart LR
  subgraph PG[PostgreSQL: coordination]
    relay[relay_url / host / endpoint / candidate]
    batch[batch: one row per acknowledged epoch] --- derived[derived: checkpoint per table]
    job[job] --- gov[governor / relay_status] --- inv[invariant_day / repeats]
  end
  subgraph REC[ClickHouse record]
    events[(events)] --> copies[(copy_changes)] --- readings[(readings)]
    checks[(rounds / checks / docs / certs / ip_info / alias_tests)]
    relays[(relay_urls / hosts / relay_state_log / relay_of_url)]
  end
  subgraph DER[ClickHouse derived, rebuilt by SQL]
    loc[ids / lists / by_arrival]
    stats[statistics and coverage tables]
    census[relay_latest / relay_health_day]
  end
  events --> loc
  events --> stats
  copies --> stats
  relays -. relay map .-> stats
  checks --> census
  batch -. closes insert days .-> stats
```

| Table | One row is | Key | Rows per event |
|---|---|---|---|
| `events` | a signed event at the level of its kind | `(kind, pubkey, created_at, id)` | 1 |
| `copy_changes` | one change of one copy: the event was found at a URL, was not found any more, or was found again | `(created_at, id, relay_url_id, change_number, method, with_auth, import_id)` | 9.69 per relay, 23.08 per URL (measured, test corpus) |
| `readings` | one reading of a URL: live or a past time, how far it got, why it ended | `(relay_url_id, started_at, looks_at)` | ≪ 1 |
| `relay_of_url` | one version of the relay that a URL belongs to | `(relay_url_id, version)` | — |
| `checks` | one census check of one subject in one round | `(type, written_by, host, relay_url_id, at)` | — |
| `ids`, `lists`, `by_arrival` | locators into the `events` key. An event is in a list of its pubkey, of its kind and of each one-letter tag; `by_arrival` keeps the last 35 days (default) | by id, by list and time, by arrival | 1, 4.86, 1 |
| statistics tables | the counts, as rows of which the sum is the number | see [spec/statistics.md](spec/statistics.md) | — |

Rules that hold the model together:

- **Order instead of foreign keys.** Every 2 to 10 s the writer closes an epoch and writes the tray, which names all that can land, then the bodies (`by_arrival`, `events`), then `copy_changes` and the other locators, then `readings`, then one PostgreSQL transaction. A copy never exists without its body; progress is never newer than the data ([spec/data.md#write-chain](spec/data.md#write-chain)).
- **Exact counts only through the merge rules.** Rows repeat until a merge. Public counts read `FINAL` (per partition) or `GROUP BY` the key through `bb.*` views. Exact reads never depend on compaction; `maintain` compacts a partition only on harm: too many parts or known repeated rows ([spec/data.md#compaction](spec/data.md#compaction)).
- **The record names URLs; reads name relays.** A copy keeps the URL that it was found at, imports included; the whole relay comes from the versioned relay map, applied by the day pass, the rebuilds and the views ([spec/data.md#canonical](spec/data.md#canonical)).
- **Statistics are counted each night, and each month again from nothing.** A night counts what changed on one insert day, and a month counted anew tells and mends what was wrong. What was removed counts no more, except that a month that was removed whole keeps its numbers ([spec/statistics.md#counts](spec/statistics.md#counts)).

The tables, for the reader: [spec/data.md](spec/data.md) and [spec/statistics.md](spec/statistics.md).

## Size budget

Measured on the whole test corpus (167.4 M events, 1.62 G pairs of an event and a canonical relay) in the final DDL, after `OPTIMIZE FINAL`, on the development disk ([spec/data.md#sizes](spec/data.md#sizes)):

| Part | Bytes per event |
|---|---|
| `events`, every kind `full` | 447.1 (measured) |
| `events`, the default levels (`encrypted = "lean"`) | about 282 (estimate from measured shares, [spec/data.md#kind-groups](spec/data.md#kind-groups)) |
| `sightings`, one row per canonical relay | 52.1 (measured: 5.38 B per row × 9.69) |
| `sightings`, one row per address, as an import writes them | 69.3 (measured: 3.00 B per row × 23.08) |
| locators | 63.9 (measured: `ids` 16.3, `lists` 47.6) |
| statistics | 40.8 (measured: 6.82 GB on the test corpus, with fewer tables than today) |
| `samples` | about 4 (estimate: 40.3 B per row, measured on synthetic rows, [spec/data.md#samples](spec/data.md#samples)) |

The test corpus has short bodies: on staging, with real relays of 2026-12, `events` alone takes about 510 B an event, so an installation lies between the base and the heavy case.

Planning size: 10 G events at about 10 M new events per day (estimate). The numbers of each night become one for the month after 90 days: [spec/statistics.md#when](spec/statistics.md#when). Arithmetic in [spec/data.md#projection](spec/data.md#projection):

| Case | Per event | At 10 G events | Record only |
|---|---|---|---|
| base: default levels on test corpus bodies, 9.69 relays per event, ms times (+1.53 B per sighting, measured) | 469 B | 4.69 TB | 3.64 TB |
| all full: the same with every kind `full` | 634 B | 6.34 TB | 5.29 TB |
| heavy: 1,150 B bodies at `full`, 23.08 rows per event | 1,429 B | 14.29 TB | 13.24 TB |

Against the target machine:

| Resource | Need | Source |
|---|---|---|
| Disk growth | 4.7 GB per day in the base case | 469 B × 10 M (estimate) |
| Free space for compaction and the disk guard | the largest month of the record: a month of 300 M events is about 85 GB of `events` (base), 345 GB (heavy) | estimate ([spec/data.md#partitions](spec/data.md#partitions)) |
| Write rate | 300,000 sightings/s peak in a history sync; the chain wrote 2 M sightings/s with fsync | measured, engine probe |
| Statistics job | 54.3 s per test corpus day for all tables of both sets; 10.5 to 22 min for a day that touches every month at 10 G events | measured; estimate, linear |
| Collector memory | 1.92 GB for the whole network: sockets 1.05 GB, the pools and lists in fixed parts of the rest | estimate ([spec/flow.md#permits](spec/flow.md#permits)) |
| Read latency | event by id p95 20.5 ms cold; statistics reads 2 to 20 ms | measured |

Sizing for an installation: [What it needs and what it costs](guide/requirements.md).

Mechanisms that are reserved, each with its trigger and the room that the design keeps for it: [../ROADMAP.md#reserved-mechanisms](../ROADMAP.md#reserved-mechanisms).
