Title: status --watch redraws every 2 s, and status disk names who uses the file system and the whole months that prune --before can drop
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, store
Depends on: #2213, #2429

**Goal.** The last stub of `docs/spec/cli.md#status` works, and `status disk` prints the two facts of its screen that no row holds yet.

**Context.** `docs/spec/cli.md#status` ("Parts": `--watch`), `#errors` (the screen of `status disk`), `docs/spec/flow.md#disk` ("Freeing space under the guards": `clickhouse_bytes` and `months` of the `store` part). `crates/bigbrotr/src/status/mod.rs` sends `--watch` to `unbuilt`. The `store` part of the `governor` row holds the bytes of the record parts only (`crates/store/src/governor.rs`), so `used by` and the block "whole months" have no source. The thresholds that the governor uses come with #2213, the screen in 80 columns with #2429, the line `growth` with #637.

**Design.** One statement on `system.parts` in the tick of the governor gives both facts: `clickhouse_bytes`, active and replaced parts of every database, and `months`, at most 3. `status disk` prints `used by` (other files = the volume less the free space less `clickhouse_bytes`, never below 0) and the block of the months, with the command `prune --before <the month after the last>`; `bigbrotr.status.disk/1` gains `clickhouse_bytes`, `other_bytes` and `months`. A row of an earlier build has neither key: the two lines print `not read`. `--watch` reads and prints the chosen form again every 2 s: on a terminal over the frame before, else one read after the other. PostgreSQL down during `--watch` prints the problem and exits 1.

**Acceptance**
- [ ] `governor::store_part_months` (real engines): with rows of five `created_at` months, one of them before 2020 and one the current month, `months` holds the three oldest whole ones in order, each with the test's own sum over `system.parts` of `events` and `sightings`; `clickhouse_bytes` equals the test's sum over every database
- [ ] `render::status_disk`: the document of `docs/spec/cli.md#errors` renders to its screen, line by line, the line `growth` apart; the value 0 prints `before 2020-01`
- [ ] `status::disk_no_whole_month`: a record of the current month only prints that no month can be dropped and no `prune` command; a row with no `months` prints `not read`; both exit 0
- [ ] `status::watch`: on a pseudo-terminal a second frame follows the first and SIGINT exits 130; with stdout a pipe two reads follow each other with no control code; with `--json` each read is one document
