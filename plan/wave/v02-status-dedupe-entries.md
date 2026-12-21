Title: status --stages prints the ids of the dedupe map on the dedupe line
Type: Feature
Labels: critical
Milestone: v0.2
Lane: app, collect
Depends on: #2070

**Goal.** The dedupe line of `bigbrotr status --stages` ends with the ids that the dedupe map holds at collect's tick, the value of `bb_store_dedupe_entries`, read from PostgreSQL alone.

**Context.** Box 3 of #2070 asks for the gauge and this line (risk 2 of the risk review of 2026-12-21: a history backfill can grow the map past the collect share). The `Spec answer:` on PR #2104 puts the gauge, `Map::len` and the read of the map in #2070: collect's 10 s tick (`Flow::reading` in `crates/bigbrotr/src/collect/flow.rs`) reads `Map::len` once into `Reading.map_entries` and sets the gauge from it. The line is here: `crates/bigbrotr/src/status/stages.rs` owns the shape of the `collect` part of the `governor` row (lane app), `crates/bigbrotr/src/status/text.rs` prints it, and `Tally::collect` in `crates/bigbrotr/src/collect/stages.rs` fills it (lane collect). `bigbrotr.status/1` has no stage keys, so `crates/core/schemas/status-1.json` does not change. `docs/spec/flow.md#status` gives the line (the example and the `map` sentence). `status::stages::Dedupe` is `deny_unknown_fields` with every key required: a new required key makes a part written by a collect before this change `Unread::Collect` (`build` in `status/mod.rs`) until collect writes again.

**Design.** `Dedupe` gains `entries: Option<u64>`, a missing key read as `None`. `Tally::collect` copies `Reading.map_entries` into it (`None` until collect's first read of the map), so the part and the gauge come from the same read at the same tick. The USE cell of the dedupe line ends with ` · map <n> ids` (`<n>` through `render::form::count`), or ` · map —` for `None`. The bottleneck rule does not read it. Out of scope: a meter against the share of the map; a key in `bigbrotr.status/1`.

**Acceptance**
- [ ] `stages::dedupe_entries_in_summary` (real engines; oracle: the ids that the test sends, counted by the test): after the stage enters N ids, the `collect` part of the `governor` row of the next tick has `stages.dedupe.entries` = N, equal to `bb_store_dedupe_entries` at that tick; after the ids expire on the stage's clock, the part of the next tick has the smaller count
- [ ] `status::dedupe_map_line`: a part with `entries` 6120334 prints `map 6,120,334 ids` at the end of the dedupe line on a terminal, as the example of `docs/spec/flow.md#status`, and in the tab form its fifth cell ends with `map 6120334 ids` (a bare number, `docs/spec/cli.md#output`)
- [ ] `status::collect_part_without_entries` (restricted and hostile): a part with no `entries` key reads and prints `map —`; `entries` as a string, a negative number or a float is `Unread::Collect`, never 0
