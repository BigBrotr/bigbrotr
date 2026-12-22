Title: status says what was seen: events, sightings and relays since the first start, today and yesterday
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, store-schema, app
Depends on: v03-app-status-first-screen

**Goal.** The `seen` line of `status` is true at any moment, also with ClickHouse down: the writer counts what it acknowledged and keeps the counts in PostgreSQL.

**Context.** `docs/spec/cli.md#status` (the line `seen`), `docs/spec/api.md#res-status` (`seen`: `events`, `sightings`, `relays`, `since_ms`, `events_today`, `events_yesterday`). Today no surface but `doctor` says how many events the record holds, and `doctor` reads ClickHouse. The writer already counts the rows of each acknowledged epoch per table (`bb_store_epoch_rows_total`, `crates/store/src/metrics.rs`); the status row of collect is the `governor` row (`docs/spec/flow.md#status`, `docs/spec/data.md#postgresql`); `relay_status` holds the copies of each relay.

**Design.** The counts have a row of their own, the one row of a table `seen` in PostgreSQL: the schema file of PostgreSQL is edited in place, and the DDL of `docs/spec/data.md#postgresql` with it, because the settled-DDL tests compare the two (`Spec change: data.md#postgresql`); collect upserts the whole `governor` row every 10 s, so a part of that row would be written by two paths. In the transaction that acknowledges an epoch, the writer adds to it the new bodies and the sightings of the epoch: the two totals, the instant of the first epoch, and the new bodies of the current and of the previous UTC day (at the first epoch of a new day, today becomes yesterday). An epoch of an import adds nothing. `status::read_rows` reads the row and counts the relays of `relay_status` with a copy; `status::build` gives `seen`, `null` before the first epoch. The text rounds a count of a million or more with `about`: `58.2 M`, `1.71 billion`, never `G`. Out of scope: counts per kind or per relay (`stats`, v0.4).

**Acceptance**
- [ ] `status::seen_counts` (real engines, replay relays): after 3 epochs with 1,000 new events and 4,000 sightings from 5 relays, `status --json` gives `seen` = 1,000 events, 4,000 sightings, 5 relays, and the counts equal the test's own SQL on the record
- [ ] `status::seen_days` (injected clock): epochs before and after 00:00 UTC give `events_today` and `events_yesterday` of each day; a second midnight moves them
- [ ] `status::seen_survives_restart`: after a stop and a start of collect the totals go on from the stored values
- [ ] `status::seen_with_clickhouse_down`: with ClickHouse stopped, `status` prints the `seen` line of the last acknowledged epoch
- [ ] `status::import_is_not_seen`: an import of 500 events changes no count of `seen`
