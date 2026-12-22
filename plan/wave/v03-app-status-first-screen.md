Title: status prints the first screen of cli.md in 80 columns, with a state mark per role and the fix on its own line
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, core, store-ops
Depends on: v03-app-status-parts

**Goal.** `render::status` prints the first screen of `docs/spec/cli.md#status` from `bigbrotr.status/1`, and the render tests hold the look of every example, not only its words.

**Context.** `docs/spec/cli.md#first-screen` (the four rules, the thirteen marks), `#status` (the screen, the line table, the first-start form, the two blocks under the line `Built today:`), `docs/spec/api.md#res-status` (`seen`, `traffic`, `alerts_ended`, the role state `paused`); `DECISIONS.md`, "The first screen of every command is at most 80 columns". Today `crates/bigbrotr/src/render/status.rs` prints the old screen (lines of up to 139 columns, no state mark), `render/golden_texts.rs` compares each example with each run of spaces as one, and the progress cells are `▮ ▯`.

**Design.** The document gains `seen`, `traffic` and `alerts_ended` (each `null` until its writer fills it) and the role state `paused`, as types in `core::doc` with the example of `api.md` as their golden file. `render::status` prints the lines of the table of `cli.md#status` in its order: a line is left out when its field is `null`; `memory` shows only above 90% of a limit; the `try` block shows while `seen.since_ms` is under 24 hours old. `assert_content` compares line by line and space by space, and `render::first_screen_fits` fails on a line of more than 80 columns. One mapping gives the thirteen marks, their words in a pipe and their ASCII forms. The same pull request replaces the two blocks under the line `Built today:` of `cli.md#status` and the example of `api.md#res-status` with the first screen and its document. Out of scope: who fills `seen` (#v03-store-seen-counts), `traffic` (#v03-app-status-traffic) and `alerts_ended` (#637).

**Acceptance**
- [ ] `render::golden_texts::status_of_cli_md`: the document of `cli.md#status` renders to the first screen, equal line by line and space by space; `-q` prints the verdict line alone
- [ ] `render::status_first_start`: with `seen.since_ms` 2 minutes old the text is the first-start example, `try` block included; 25 hours old, no `try` block
- [ ] `render::first_screen_fits`: no line of the status texts is longer than 80 columns, also with 5 firing alerts and a relay count of 7 digits
- [ ] `render::marks_three_ways`: each of the thirteen marks prints as its mark on a terminal, as its word or nothing in a pipe, and as its ASCII form with `LANG=C`; a progress bar is `█` and `▁`
- [ ] `core::doc` reads and writes the example of `api.md#res-status` with `seen`, `traffic`, `alerts_ended` and `"state": "paused"` unchanged
