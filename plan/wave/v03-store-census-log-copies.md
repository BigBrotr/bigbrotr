Title: The census alone copies relay_state_log to ClickHouse, each row once, from the rows that PostgreSQL marks as not yet copied
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, store-schema
Depends on: v03-store-census-doors

**Goal.** Each `relay_state_log` row of PostgreSQL, written by the census, the CLI or an import, reaches ClickHouse once, copied by the census alone, so the `cli` service needs no ClickHouse user that may insert (`docs/spec/census.md#registry-writes`).

**Context.** The review of plan PR #1730: `docs/spec/deploy.md#services` gives `cli` only `reader` and `admin`; only `census` may insert into `relays`, `hosts` and `relay_state_log` (`migrations/clickhouse/0003_census.sql`). The ClickHouse table is a plain `MergeTree` and the writer sends no dedup token: a row sent twice stays twice. `docs/spec/data.md#relays`. `CensusLock`, `last_round`: PR #1724.

**Design.** A column `relay_state_log.copied boolean NOT NULL DEFAULT false` with a partial index `WHERE NOT copied` (a PostgreSQL migration; `Spec change:` of `docs/spec/data.md#postgresql`). `CensusLock::copy_missing(epoch)`, once a round: it reads the rows not `copied`, drops those that ClickHouse holds, and pushes the rest, with the `relays` and `hosts` copies that they cite, into the census epoch before its `rounds` row; after the epoch's acknowledgement it marks `copied` the `(relay, at)` set that it read, never `WHERE NOT copied`. The drop compares whole rows, `at` cut to ms as in ClickHouse, by count: it drops as many equal rows as ClickHouse holds more than PostgreSQL marks `copied`, so two rows of one relay in one ms each go once. The round end waits for the acknowledgement of the last call and never skips a call: no row goes twice, and no `rounds` row comes before its log rows (`docs/spec/statistics.md#reach-cut`). The census pushes no log row by another path.

**Acceptance**
- [ ] `log_copies::each_row_once`: PostgreSQL log rows of rounds and of round 0 (written by the test's own SQL, one of a relay with no `relays` copy) reach ClickHouse once each, before the `rounds` row of their epoch, with the `relays` and `hosts` copies they cite; also two rows of one relay in one ms, the second written after the first's mark
- [ ] `log_copies::stop_and_wait`: a stop after the acknowledgement and before the mark, a stop before the acknowledgement, and a call while an epoch waits give each row once in ClickHouse and every row marked after the next acknowledged call; a row committed between the read and the mark stays unmarked for the next call
- [ ] `log_copies::restricted`: every copy passes as the ClickHouse user `census`; the `reader` user may insert none
- [ ] Fault injection: a backend killed during the mark leaves the rows unmarked, and the next call sends none of them again
