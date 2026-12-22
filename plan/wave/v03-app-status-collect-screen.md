Title: The parts of status print their screens in 80 columns: collect, history, disk, census and relay
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect, census
Depends on: v03-app-status-parts, v03-app-status-first-screen

**Goal.** Each part of `status` of v0.2 and v0.3 follows the four rules of the first screen, and its example in the specification is what the binary prints.

**Context.** `docs/spec/cli.md#first-screen`, `#status` ("Parts"; the example of `status history`), `#errors` (the example of `status disk`), `docs/spec/flow.md#status` (the stage table of `status collect`, lines of 89 to 109 columns; the example of `status relay`, up to 118), `docs/spec/census.md#reading` (the text of `status census`, 110 columns). Seen on staging on 2026-12-22 (`crates/bigbrotr/src/status/stages.rs`, `status/text.rs`): `derived     id_index, tags, by_time, by_author0 ms` (a cell runs into the next), the head `collect · up 0 d 00 h`, and the rate `187 cps`, which no text explains.

**Design.** The stage table of `status collect` has the columns `STAGE`, `IN FLIGHT`, `OLDEST`, `RATE` and `USE` in at most 80 columns: a cell longer than its column wraps onto the next line of the same row, and two cells always have a space between them. The use bar is `█` and `▁`, 10 cells. The head prints the time since the start as the other texts do (`up 31 min`, `up 6 d 3 h`). A rate has its unit in words (`events received/s`; never `cps`). The governor line, the write chain, the dedupe shares and the memory of each service follow the table, one fact per line. `status history`, `status disk`, `status census` and `status relay <relay>` print one group of facts per line, with the marks in their two places. The same pull request redraws the examples of `flow.md#status` and `census.md#reading` at 80 columns. Out of scope: the fields of the documents; `status relays` and `status backup` (#637).

**Acceptance**
- [ ] `render::status_collect_of_flow_md`: the stage document of `docs/spec/flow.md#status` renders to its example, line by line and space by space, the epoch cell apart (a count before v0.4)
- [ ] `render::part_screens_of_the_spec`: the documents of `status history`, `status disk`, `status census` and `status relay` render to their examples, each in at most 80 columns (`status census`: its v0.3 lines: the loop, the registry, the vantage, the canary)
- [ ] `render::first_screen_fits` holds for `status collect` with a derived cell of four table names and counts of 13 digits
- [ ] `render::stage_cells_never_touch`: in every line of the table two cells have at least one space between them
- [ ] `status::uptime_and_rate_words`: a start 31 minutes ago prints `up 31 min`; no text of `status` holds `cps`
