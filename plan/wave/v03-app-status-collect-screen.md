Title: status collect prints its stages in 80 columns, with no cell that runs into the next
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect
Depends on: v03-app-status-parts, v03-app-status-first-screen

**Goal.** The detail of collect follows the four rules of the first screen, and its example in `docs/spec/flow.md#status` is what the binary prints.

**Context.** `docs/spec/cli.md#first-screen`, `#status` ("Parts": what `status collect` prints), `docs/spec/flow.md#status` (the example, with lines of 89 to 109 columns). Seen on staging on 2026-12-22 (`crates/bigbrotr/src/status/stages.rs`, `status/text.rs`): `derived     id_index, tags, by_time, by_author0 ms` (a cell runs into the next), the head `collect · up 0 d 00 h`, and the rate `187 cps`, which no text explains.

**Design.** The stage table has the columns `STAGE`, `IN FLIGHT`, `OLDEST`, `RATE` and `USE` in at most 80 columns: a cell longer than its column wraps onto the next line of the same row, and two cells always have a space between them. The use bar is `█` and `▁`, 10 cells. The head prints the time since the start as the other texts do (`up 31 min`, `up 6 d 3 h`). A rate has its unit in words (`events received/s`, the word of the vocabulary of 2026-12-22; never `cps`). The governor line, the write chain against the epoch, the dedupe shares and the memory of each service against its limit follow the table, one fact per line. The same pull request redraws the example of `flow.md#status` and keeps a render test on it. Out of scope: the fields of the stages, `status history`.

**Acceptance**
- [ ] `render::status_collect_of_flow_md`: the stage document of `docs/spec/flow.md#status` renders to its example, line by line and space by space
- [ ] `render::first_screen_fits` holds for `status collect` with a derived cell of four table names and counts of 13 digits
- [ ] `render::stage_cells_never_touch`: in every line of the table two cells have at least one space between them
- [ ] `status::uptime_and_rate_words`: a start 31 minutes ago prints `up 31 min`; no text of `status` holds `cps`
