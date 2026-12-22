Title: status says what was seen: events, sightings and relays since the first start, today and yesterday
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, store-schema, app
Depends on: v03-app-status-first-screen

**Goal.** The `seen` line of `status` is true at any moment, also with ClickHouse down.

**Context.** `docs/spec/cli.md#status` (the line `seen`), `docs/spec/api.md#res-status` (`seen`: `events`, `sightings`, `relays`, `since_ms`, `events_today`, `events_yesterday`). Today only `doctor` says how many events the record holds, and it reads ClickHouse. The writer counts the rows of each acknowledged epoch per table (`bb_store_epoch_rows_total`); the status row of collect is the `governor` row (`docs/spec/flow.md#status`); `relay_status` holds the copies of each relay.

**Design.** The counts have a row of their own, the one row of a table `seen` in PostgreSQL: the schema file of PostgreSQL and the DDL of `docs/spec/data.md#postgresql` gain it together, because the settled-DDL tests compare them (`Spec change: data.md#postgresql`); collect upserts the whole `governor` row every 10 s, so a part of that row would be written by two paths. `migrate` seeds no row: with one, `restore` finds the engines not empty (`SEEDED`, `crates/store/src/ops/restore.rs`). In the transaction that acknowledges an epoch, the writer adds to it the new bodies and the sightings of the epoch: the two totals, the instant of the first epoch, and the new bodies of the current and of the previous UTC day (at the first epoch of a new day, today becomes yesterday). `status::read_rows` reads the row and counts the relays of `relay_status` with a copy; `status::build` gives `seen`, `null` while the table has no row; the text then prints `seen      nothing yet` in the first-start form. Out of scope: counts per kind or per relay (`stats`, v0.4).

**Acceptance**
- [ ] `status::seen_counts` (real engines, replay relays): after 3 epochs with 1,000 new events and 4,000 sightings from 5 relays, `seen` has these three counts, equal to the test's own SQL on the record
- [ ] `status::seen_days` (injected clock): epochs before and after 00:00 UTC give `events_today` and `events_yesterday` of each day; a second midnight moves them
- [ ] `status::seen_survives_restart`: after a stop and a start of collect the totals go on from the stored values; with ClickHouse stopped, `status` prints the `seen` line of the last acknowledged epoch
- [ ] `status::seen_nothing_yet` (real engines that `migrate` just made): the table `seen` has no row, `restore --dry-run` finds the engines empty, `status --json` has `"seen": null`, and the text prints `seen      nothing yet` with the `try` block
- [ ] `status::import_is_not_seen`: an import of 500 events changes no count of `seen`
