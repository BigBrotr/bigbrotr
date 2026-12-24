# Architecture

Lock: `plan`. Only what the lanes build against and what must be fixed before the first row of data to keep. A section is deleted when code or a test states it. The mechanisms are in [spec/](spec/); the decisions with their studies are in [../DECISIONS.md](../DECISIONS.md).

<a id="what-freezes"></a>
## What freezes

The data of v0.1 to v0.10 is disposable. These are build stages: the development and staging databases are dropped and built again when the schema changes, and no stage promises kept data or an upgrade path. The data to keep starts at v1.0 (validate), the first release for real use. Each item of the record has two times:

- **Settled**: the logical model (what a row means) and the physical layout (how rows lie on disk), both at the tag `0.1.0`, when the last feature has merged (`DECISIONS.md`, "Build first, harden after"). Until that tag a schema change needs no migration path: a database of an earlier build is built again. A change of a settled item needs a plan pull request with a `DECISIONS.md` row, and that pull request updates every consumer: the migrations, the DDL of [spec/data.md](spec/data.md), the pinned hash, the code and the tests. The logical hash was pinned before the tag and stays in the gate, so a non-additive change of a logical item is such a plan pull request now too. From that tag a schema change is a migration that keeps data ([spec/data.md#fold](spec/data.md#fold)).
- **Frozen**: both at the v1.0 tag. From then on a change needs a migration that keeps data, and an upgrade is supported from the release before only ([spec/deploy.md#upgrade](spec/deploy.md#upgrade)).

The gate tests `schema::tables_match_data_md` and `schema::frozen_ddl_hash` pin the settled DDL with three hashes: the logical items, the physical items, and the census tables with `transitions` and `retention`. So every change of a settled item is a decided one. An item is settled with fast checks only. Those that are not gate tests are judged in the harden phase, after the settle; a failure that needs a change of the item is a change of a settled item. The long proofs that the layout holds at size are rows of the v1.0 exit ([EXIT.md#v1.0](EXIT.md#v1.0)). The studies and the long proofs run in the harden phase; a study result that changes an item arrives before the freeze as a plan pull request. Nothing in the build phase waits for a study or a long run.

After the freeze, a change to the key of `sightings` at the size below rewrites about 97 G rows (estimate).

| What | Settled from | Frozen at | Gate: fast at the settle; long at v1.0 | Size at the last row of the train |
|---|---|---|---|---|
| The set of engines: ClickHouse 26.8 holds the record and answers reads; PostgreSQL 18 coordinates | v0.1 | v1.0 tag | settle: engine probe (done) | 4.8 to 14.4 TB in ClickHouse at 10 G events (estimate); megabytes in PostgreSQL |
| `events`: columns, types, key `(kind, pubkey, created_at, id)`, `level` values `meta = 10`, `lean = 20`, `full = 30`, version rule `65536 × level + (65535 − ins)`; of a lowered row (`lowered = 1`) `16777216 + 65536 × (255 − level) + (65535 − ins)` | tag `0.1.0` | v1.0 tag | settle: key and version rule measured on the test corpus; load test row 0 (no copy lost, none extra); the independent live oracle of v0.1 | 10 G rows, 2.8 to 11.5 TB; a rewrite takes about 8.5 h plus 14.3 h of merge (estimate from 328,600 rows/s measured) |
| `sightings`: columns, types, key `(created_at, id, relay, method, src)`; `relay` is the address that produced the row; one time per sighting (`first_seen`, ms); `method` values; `src` (`0` local, `N` an import run) | tag `0.1.0` | v1.0 tag | settle: as above, plus the oracle's history part: every `ok` session over 20 real relays of 5 software families holds every id that an independent paged `REQ` returns | 97 to 231 G rows, 0.7 to 1.6 TB; a rewrite takes about 8.1 h plus the merge (estimate from 3.32 M rows/s measured) |
| `ins`: the first insert day (UTC) of a row, in `events` and `sightings`; time units: `created_at` UInt64 seconds, `first_seen` DateTime64(3) | tag `0.1.0` | v1.0 tag | settle: replay tests r1 to r3 (measured) | every statistic, export delta and rebuild selects by it |
| The meaning and statuses of `sessions` (with `inconsistent`, `remote_ids`); the presence rule (unknown is not zero) with the `restricted` set (kinds 4, 1059, 78, 30078) | tag `0.1.0` | v1.0 tag | settle: the oracle's history part; NIP-77 against real relays | every coverage and absence answer |
| Relay identity: canonical URL with path, URL rules v1, ids never reused, one id per address in every sighting; the canonical relay applied at read time through the relay map | tag `0.1.0` | v1.0 tag | settle: URL rules on the 19,286 URLs of the test corpus with 0 collisions; a store test: the map over address rows gives the merged count ([spec/data.md#canonical](spec/data.md#canonical)) | the relay id is in the key of every sighting; alias decisions live in the map, never in the record |
| Partition granularity: `events` and `sightings` by month of `created_at` (no kind list) | tag `0.1.0` | v1.0 tag | settle: the gate test pins the expression; v1.0: the full-density run (one month at 10 G sightings, with one `OPTIMIZE FINAL`), the multi-month test (6 months, then a history sync into all 6) and the owner's run on a disk of the target class ([spec/data.md#freeze](spec/data.md#freeze)) | a month: about 85 GB of `events` in the base case, 345 GB in the heavy case, kept in a few parts below the engine merge limit (150 GiB) |
| Fsync policy: record, statistics and `by_arrival` synced with the part directory; other locators not | tag `0.1.0` | v1.0 tag | settle: the crash drill; v1.0: chain p95 at 1 s on the target disk class | the chain time and what a power loss can lose |
| Codecs and index granularity of `events`, `sightings`, `sessions` | tag `0.1.0` | v1.0 tag | settle: codec table on the test corpus (measured); v1.0: sessions bytes per day in the 72 h run | a codec change rewrites the parts |

Settled at the tag `0.1.0` and frozen at v1.0 too: `transitions` and `retention` (`retention` created at v0.4, `transitions` at v0.5; the study "transitions per sighting on 20 live relays for 14 days" informs them and gates nothing); the census tables; the `bb.*` views (after the settle additive only). Never frozen: every derived table (rebuilt from the record) and the codecs of small tables. Details: [spec/data.md#freeze](spec/data.md#freeze), [spec/data.md#migrations](spec/data.md#migrations).

## Data model

```mermaid
flowchart LR
  subgraph PG[PostgreSQL: coordination]
    relay[relay / host / endpoint / candidate] --- cursor[cursor]
    batch[batch: one row per acknowledged epoch] --- derived[derived: checkpoint per table]
    wanted[wanted / wanted_count] --- job[job] --- gov[governor / relay_status] --- inv[invariant_day / repeats]
  end
  subgraph REC[ClickHouse record, fsync]
    events[(events)] --> sightings[(sightings)]
    sightings --- sessions[(sessions)] --- removal[(transitions / retention, v0.5)]
    checks[(rounds / checks / docs / certs / ip_info / alias_tests)]
    relays[(relays / hosts / relay_state_log / relay_canon)]
  end
  subgraph DER[ClickHouse derived, rebuilt by SQL]
    loc[id_index / tags / by_time / by_author]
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
| `samples` | one id that a spot check asked again, with its claim and outcome (v0.3) | `(relay, session, id)` | ≪ 1 (about 4 B per event, estimate) |
| `transitions`, `retention` | an event a relay no longer serves inside its retained range, or serves again; the retained range of a relay in one audit | `(created_at, id, relay, at)`; `(relay, at)` | not measured (`retention` v0.4, `transitions` v0.5) |
| `relay_canon` | one version of the canonical relay of an address | `(relay, version)` | — |
| `checks` | one census check of one subject in one round | `(type, host, relay, at)` | — |
| `id_index`, `tags`, `by_time`, `by_author` | locators into the `events` key | by id, tag, kind and time, author and time | 1, 2.86, 1, 1 |
| statistics tables | counts per insert day, exact by `FINAL` or `GROUP BY` | see [spec/statistics.md](spec/statistics.md) | — |

Rules that hold the model together:

- **Order instead of foreign keys.** Every 2 s the writer writes `events`, then `sightings` and the locators (and from v0.5 `transitions` and `retention`), then `sessions` and from v0.3 `samples`, then one PostgreSQL transaction. A sighting never exists without its body; progress is never newer than the data ([spec/data.md#write-chain](spec/data.md#write-chain)).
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
| statistics, first and second sets | 40.8 (measured: 6.82 GB on the test corpus, on an earlier definition of the first set) |
| `samples` | about 4 (estimate: 40.3 B per row, measured on synthetic rows, [spec/data.md#samples](spec/data.md#samples)) |

Planning size of the last row of the train: 10 G events at about 10 M new events per day (estimate). Arithmetic in [spec/data.md#projection](spec/data.md#projection):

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

## Reserved

Nothing is built for these now. Each has its trigger.

| What | Room kept by the freeze | Trigger |
|---|---|---|
| `method` values `live_auth`, `req_auth`, `neg_auth` in use | values 5 to 7 of the `sightings` enum | `[collect] auth = "on"` ([spec/collect.md#auth](spec/collect.md#auth)) |
| A level between two levels | the gaps of 10 between `meta`, `lean` and `full` in the version rule | a user needs a storage depth that no level gives |
| Bitmaps of events per relay | none needed: built from `sightings` | a question that needs set operations on many relays at once; measured cost today 8.3 GB of state for no speed gain |
| An id store in front of `events` | none needed: built from `events` | event by id p95 above 200 ms cold on a disk of the target class |
| Cold volume for old months | the `record` storage policy can take a second volume; whole months move by age (`TTL ... TO VOLUME` or `MOVE PARTITION`) | a user with a second disk class asks |
| A ClickHouse object storage disk | the `record` storage policy can take an S3 disk | an installation outgrows its local disks |
| A read replica | the reader user and the `bb.*` views are the only read contract | reads slow the writer under the limits of [spec/flow.md#reader-limits](spec/flow.md#reader-limits) |
| The partition overflow values `0` and `1` | dates before 2020 and from 2040 | none: they are the rule for absurd dates |
