# Architecture

Lock: `plan`. One page: what freezes at `1.0.0`, the data model, the size budget. The mechanisms are in [spec/](spec/); the decisions with their reasons are in [../DECISIONS.md](../DECISIONS.md). A section goes when code or a test states it.

<a id="what-freezes"></a>
## What freezes

Until `1.0.0` nothing is frozen and no data is kept: a change of a table edits the one file of its engine ([spec/data.md#fold](spec/data.md#fold)), and a database with other tables is made new; a table of the statistics changes with every other row kept, and is counted again ([spec/data.md#statistics-file](spec/data.md#statistics-file)); a view, a right or a limit changes with every row kept ([spec/data.md#views-file](spec/data.md#views-file)). At `1.0.0` the logical model (what a row means) and the physical layout (how rows lie on disk) of the record freeze together: from then on a change needs a migration that keeps data, and an upgrade is supported from the release before only ([spec/deploy.md#upgrade](spec/deploy.md#upgrade)). The gate test `schema::tables_match_data_md` holds the schema files to the DDL of the specification. The long proofs that the layout holds at size run before that ([EXIT.md](EXIT.md)); a result that changes an item changes it while a change costs only the work.

Why each item is costly to change later; its checks and proofs are in [spec/data.md#freeze](spec/data.md#freeze):

| What freezes | What rests on it, at 10 G events |
|---|---|
| The set of engines: ClickHouse 26.8 holds the record and answers reads; PostgreSQL 18 coordinates | 4.8 to 14.4 TB in ClickHouse (estimate); megabytes in PostgreSQL |
| `events`: columns, types, key `(kind, pubkey, created_at, id)`, the values and the version rule of `level`, and the rule of a lowered row ([spec/data.md#levels](spec/data.md#levels)) | 2.8 to 11.5 TB; a rewrite takes about 8.5 h plus 14.3 h of merge (estimate from 328,600 rows/s measured) |
| `sightings`: columns, types, key `(created_at, id, relay, method, src)`; `relay` is the address that produced the row; one time per sighting (`first_seen`, ms); `method` values; `src` (`0` local, `N` an import run) | 97 to 231 G rows, 0.7 to 1.6 TB; a rewrite takes about 8.1 h plus the merge (estimate from 3.32 M rows/s measured) |
| `ins`: the first insert day (UTC) of a row, in `events` and `sightings`; time units: `created_at` UInt64 seconds, `first_seen` DateTime64(3) | every statistic, export delta and rebuild selects by it |
| The meaning and statuses of `sessions` (with `inconsistent`, `remote_ids`); the presence rule (unknown is not zero) with the `restricted` set (kinds 4, 1059, 78, 30078) | every coverage and absence answer |
| Relay identity: canonical URL with path, the URL rules, ids never reused, one id per address in every sighting; the canonical relay applied at read time through the relay map ([spec/data.md#canonical](spec/data.md#canonical)) | the relay id is in the key of every sighting; alias decisions live in the map, never in the record |
| Partition granularity: `events` and `sightings` by month of `created_at` (no kind list) | a month: about 85 GB of `events` in the base case, 345 GB in the heavy case, kept in a few parts below the engine merge limit (150 GiB) |
| Fsync policy: ClickHouse syncs every merged part; a `syncfs` covers the inserts, of the record and of every locator, and where it cannot reach the disk of ClickHouse each insert of the record, the statistics and `by_arrival` has its own sync ([spec/flow.md#one-sync](spec/flow.md#one-sync)) | the chain time and what a power loss can lose |
| Codecs and index granularity of `events`, `sightings`, `sessions` | a codec change rewrites the parts |

`samples`, `transitions`, `retention`, the census tables and the `bb.*` views freeze then too. Never frozen: every derived table (rebuilt from the record) and the codecs of small tables. The API, the `--json` documents, the export format and the configuration freeze at the same release.

## Data model

```mermaid
flowchart LR
  subgraph PG[PostgreSQL: coordination]
    relay[relay / host / endpoint / candidate] --- cursor[cursor]
    batch[batch: one row per acknowledged epoch] --- derived[derived: checkpoint per table]
    refetch[refetch] --- job[job] --- gov[governor / relay_status] --- inv[invariant_day / repeats]
  end
  subgraph REC[ClickHouse record]
    events[(events)] --> sightings[(sightings)]
    sightings --- sessions[(sessions)] --- samples[(samples)]
    sessions --- removal[(transitions / retention: no writer yet)]
    checks[(rounds / checks / docs / certs / ip_info / alias_tests)]
    relays[(relays / hosts / relay_state_log / relay_canon)]
  end
  subgraph DER[ClickHouse derived, rebuilt by SQL]
    loc[id_index / tags / by_time / by_author / by_arrival]
    stats[statistics and coverage tables]
    census[relay_latest / relay_health_day]
  end
  events --> loc
  events --> stats
  sightings --> stats
  relays -. relay map .-> stats
  checks --> census
  batch -. closes insert days .-> stats
```

| Table | One row is | Key | Rows per event |
|---|---|---|---|
| `events` | a signed event at the level of its kind | `(kind, pubkey, created_at, id)` | 1 |
| `sightings` | the address of relay R served or announced event E, first time, by method and source | `(created_at, id, relay, method, src)` | 9.69 per canonical relay, 23.08 per address (measured, test corpus) |
| `sessions` | one request to one relay: method, access, window, result | `(relay, method, id)` | ≪ 1 |
| `samples` | one id that a spot check asked again, with its claim and outcome | `(relay, session, id)` | ≪ 1 (about 4 B per event, estimate) |
| `transitions`, `retention` | an event a relay no longer serves inside its retained range, or serves again; the retained range of a relay in one audit | `(created_at, id, relay, at)`; `(relay, at)` | ≪ 1 (not measured) |
| `relay_canon` | one version of the canonical relay of an address | `(relay, version)` | — |
| `checks` | one census check of one subject in one round | `(type, method, host, relay, at)` | — |
| `id_index`, `tags`, `by_time`, `by_author`, `by_arrival` | locators into the `events` key; `by_arrival` keeps the last 35 days (default) | by id, tag, kind and time, author and time, arrival | 1, 2.86, 1, 1, 1 |
| statistics tables | counts per insert day, exact by `FINAL` or `GROUP BY` | see [spec/statistics.md](spec/statistics.md) | — |

Rules that hold the model together:

- **Order instead of foreign keys.** Every 2 to 10 s the writer closes an epoch and writes the bodies (`by_arrival`, `events`), then `sightings` and the other locators, then `sessions`, then `samples`, then one PostgreSQL transaction. A sighting never exists without its body; progress is never newer than the data ([spec/data.md#write-chain](spec/data.md#write-chain)).
- **Exact counts only through the merge rules.** Rows repeat until a merge. Public counts read `FINAL` (per partition) or `GROUP BY` the key through `bb.*` views. Exact reads never depend on compaction; `maintain` compacts a partition only on harm: too many parts or known repeated rows ([spec/data.md#compaction](spec/data.md#compaction)).
- **The record names addresses; reads name relays.** A sighting keeps the address that produced it, imports included; the canonical relay comes from the versioned relay map, applied by the day pass, the rebuilds and the views ([spec/data.md#canonical](spec/data.md#canonical)).
- **Statistics per insert day, and they keep what they observed.** One job per closed insert day fills every statistics table; a re-run writes the same rows. `prune` and `keep` never remove counts ([spec/statistics.md#day-job](spec/statistics.md#day-job)).

Full DDL: [spec/data.md](spec/data.md) and [spec/statistics.md](spec/statistics.md).

## Size budget

Measured on the whole test corpus (167.4 M events, 1.62 G pairs of an event and a canonical relay) in the final DDL, after `OPTIMIZE FINAL`, on the development disk ([spec/data.md#sizes](spec/data.md#sizes)):

| Part | Bytes per event |
|---|---|
| `events`, every kind `full` | 447.1 (measured) |
| `events`, the default levels (`encrypted = "lean"`) | about 282 (estimate from measured shares, [spec/data.md#kind-groups](spec/data.md#kind-groups)) |
| `sightings`, one row per canonical relay | 52.1 (measured: 5.38 B per row × 9.69) |
| `sightings`, one row per address, as an import writes them | 69.3 (measured: 3.00 B per row × 23.08) |
| locators | 75.8 (measured: `id_index` 16.3, `tags` 37, `by_time` 11.2, `by_author` 11.3) |
| statistics | 40.8 (measured: 6.82 GB on the test corpus, with fewer tables than today) |
| `samples` | about 4 (estimate: 40.3 B per row, measured on synthetic rows, [spec/data.md#samples](spec/data.md#samples)) |

The test corpus has short bodies: on staging, with real relays of 2026-12, `events` alone takes about 510 B an event ([spec/deploy.md#sizing](spec/deploy.md#sizing)), so an installation lies between the base and the heavy case.

Planning size: 10 G events at about 10 M new events per day (estimate). The statistics grow with the events only once the monthly roll-up of old days runs, which is not built yet: #2120. Arithmetic in [spec/data.md#projection](spec/data.md#projection):

| Case | Per event | At 10 G events | Record only |
|---|---|---|---|
| base: default levels on test corpus bodies, 9.69 relays per event, ms times (+1.53 B per sighting, measured) | 481 B | 4.81 TB | 3.64 TB |
| all full: the same with every kind `full` | 646 B | 6.46 TB | 5.29 TB |
| heavy: 1,150 B bodies at `full`, 23.08 rows per event | 1,441 B | 14.41 TB | 13.24 TB |

Against the target machine:

| Resource | Need | Source |
|---|---|---|
| Disk growth | 4.8 GB per day in the base case | 481 B × 10 M (estimate) |
| Free space for compaction and the disk guard | the largest record partition: a month of 300 M events is about 85 GB of `events` (base), 345 GB (heavy) | estimate ([spec/data.md#partitions](spec/data.md#partitions)) |
| Write rate | 300,000 sightings/s peak in a history sync; the chain wrote 2 M sightings/s with fsync | measured, engine probe |
| Statistics job | 54.3 s per test corpus day for all tables of both sets; 10.5 to 22 min for a day that touches every month at 10 G events | measured; estimate, linear |
| Collector memory | 1.92 GB for the whole network: sockets 1.05 GB, the pools and lists in fixed parts of the rest | estimate ([spec/flow.md#permits](spec/flow.md#permits)) |
| Read latency | event by id p95 20.5 ms cold; statistics reads 2 to 20 ms | measured |

Sizing for an installation: [spec/deploy.md#sizing](spec/deploy.md#sizing).

Mechanisms that are reserved, each with its trigger and the room that the design keeps for it: [../ROADMAP.md#reserved-mechanisms](../ROADMAP.md#reserved-mechanisms).
