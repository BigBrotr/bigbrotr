Title: The census alone copies relay_state_log to ClickHouse, each row once, from the rows that PostgreSQL marks as not yet copied
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, store-schema
Depends on: v03-store-census-doors

**Goal.** Each `relay_state_log` row of PostgreSQL, written by the census, the CLI or an import, reaches ClickHouse once, copied by the census alone, so the `cli` service needs no ClickHouse user that may insert (`docs/spec/census.md#registry-writes`).

**Context.** The review of plan PR #1730: `docs/spec/deploy.md#services` gives `cli` only `reader` and `admin`; `INSERT` on `relays`, `hosts` and `relay_state_log` is the `census` user's alone (`migrations/clickhouse/0003_census.sql`). The ClickHouse table is a plain `MergeTree` and the writer sends no dedup token, so a row sent twice stays twice. `docs/spec/data.md#relays`. `CensusLock` and `last_round`: PR #1724.

**Design.** A column `relay_state_log.copied boolean NOT NULL DEFAULT false` with a partial index `WHERE NOT copied` (a PostgreSQL migration; `Spec change:` of `docs/spec/data.md#postgresql`). `CensusLock::copy_missing(epoch)`, once a round: it reads the rows not `copied`, drops those whose `(relay, at)` ClickHouse holds, and pushes the rest, with the `relays` and `hosts` copies that they cite, into the census epoch before its `rounds` row; after the epoch's acknowledgement it marks them `copied`. It is never called while the epoch of its last call waits, so no row goes twice; a stop between the acknowledgement and the mark leaves rows that ClickHouse holds, and the next call drops them. The census pushes no log row by another path. `last_round` holds: a round's PostgreSQL rows still come before its ClickHouse rows, and a copy holds only rows that PostgreSQL has.

**Acceptance**
- [ ] `log_copies::each_row_once`: PostgreSQL log rows of rounds and of round 0 (written by the test's own SQL, one of a relay with no `relays` copy) reach ClickHouse once each, before the `rounds` row of their epoch, with the `relays` and `hosts` copies they cite
- [ ] `log_copies::stop_and_wait`: a stop after the acknowledgement and before the mark, a stop before the acknowledgement, and a call while an epoch waits give each row once in ClickHouse and every row marked after the next acknowledged call
- [ ] `log_copies::restricted`: every copy passes as the ClickHouse user `census`; the `reader` user may insert none
- [ ] Fault injection: a backend killed during the mark leaves the rows unmarked, and the next call sends none of them again
