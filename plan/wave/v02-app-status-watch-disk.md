Title: status --watch redraws every 2 s, and status --why disk names who uses the file system and the oldest whole months that prune --before can drop, with their sizes
Type: Feature
Labels: critical
Milestone: v0.2
Lane: app, store
Depends on: #2213

**Goal.** The two stubs of `docs/spec/cli.md#status` work: `--watch`, and the facts of `--why disk` that the `governor` row does not hold yet.

**Context.** `crates/bigbrotr/src/status/mod.rs:511-513` sends `--watch` to `unbuilt`. `--why disk` (`crates/bigbrotr/src/status/text.rs`, `disk`) lacks who uses the file system and the whole months that `prune --before` can drop (`docs/spec/cli.md#status`, the example of `docs/spec/cli.md#errors`, `docs/spec/flow.md#disk` and `#status`). The `guards` line of the example needs the thresholds that the governor uses with `"auto"` (`disk_free_min_bytes`, `largest_partition` of the `store` part): #2213. The 7-day growth needs #2042; #637 prints it.

**Design.** The governor adds `months` to the `store` part (`crates/store/src/governor.rs`): each whole `created_at` month, oldest first, with the bytes of its `events` and `sightings` partitions. `--why disk` prints the lines of the example but the growth: `disk`, `guards`, `who` (the record and the other files: volume − free − record), `free now` (the oldest whole months, at most 3, start value, with sizes and `bigbrotr prune --before <the month after the last>`), and the five ways forward. A row with no `months` prints "not read". `--watch` redraws the chosen variant from a new read every 2 s until Ctrl-C (exit 130); outside a terminal it prints each read in turn, with no control code. Hostile, race, restricted: a partition name that is no month (skipped); a row written during the read (one snapshot); PostgreSQL down during `--watch` (exit 1).

**Acceptance**
- [ ] `governor::months_in_store_part` (real engines): with rows in three `created_at` months, the `store` part names the whole months, oldest first, and the bytes of each equal the test's own sum over `system.parts` of `events` and `sightings`
- [ ] `status::why_disk_text`: on a fixture `governor` row the text equals the example of `docs/spec/cli.md#errors` but the growth line; with no `months` key it prints "not read" and exits 0
- [ ] `status::why_disk_no_whole_month`: a record of the current month only prints "free now  no whole month to drop" and no `prune` command
- [ ] `status --watch` on a pseudo-terminal prints a second frame after the first and exits 130 at SIGINT, with the interval of a test clock; with stdout a pipe it prints two reads and no control code
