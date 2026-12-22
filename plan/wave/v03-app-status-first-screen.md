Title: status prints the first screen of cli.md in 80 columns, with a state mark per role and the fix on its own line
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, core, store-ops
Depends on: v03-app-status-parts

**Goal.** `render::status` prints the first screen of `docs/spec/cli.md#status`, and the render tests hold the look of every example.

**Context.** `docs/spec/cli.md#first-screen`, `#status`, `docs/spec/api.md#res-status`. Today `render/status.rs` prints lines of 139 columns with no state mark, and `render/golden_texts.rs` compares each run of spaces as one.

**Design.** The document gains `seen`, `traffic` and `alerts_ended` (each `null` until its writer fills it), `disk.volume_bytes` (from the `store` part of the `governor` row) and the role state `paused`, as types in `core::doc` with the example of `api.md` as their golden file. `render::status` prints the lines of the table of `cli.md#status` in its order: a line is left out when its field is `null`, but `seen`, which then reads `nothing yet`; `memory` shows only above 90% of a limit; the first-start form shows while `seen` is `null` or `seen.since_ms` is under 24 hours old; the history line says `stopped at the history guard` while `disk.free_bytes` is below `disk.history_stop_bytes`. `assert_content` compares line by line and space by space. One mapping gives the thirteen marks, their words in a pipe and their ASCII forms. The same pull request replaces the two blocks under the line `Built today:` of `cli.md#status` and the example of `api.md#res-status` with the first screen and its document; there the fix of the `notify` and `heartbeat` gaps is the secret file, then `bigbrotr config env`, then `docker compose up -d`, because only `config env` mounts the file. Out of scope: who fills `seen` (#v03-store-seen-counts), `traffic` (#v03-app-status-traffic) and `alerts_ended` (#637); the `config` line (#v03-app-config-applied).

**Acceptance**
- [ ] `render::golden_texts::status_of_cli_md`: the document of `cli.md#status` renders to the first screen, line by line and space by space; `-q` prints the verdict line alone
- [ ] `render::status_first_start`: with `seen.since_ms` 2 minutes old the text is the first-start example, `try` block included; 25 hours old, no `try` block; with `seen` `null`, `seen      nothing yet` and the `try` block; with `days_left` `null` the history line has no days
- [ ] `render::first_screen_fits`: no line of the status texts is longer than 80 columns, also with 5 firing alerts
- [ ] `render::marks_three_ways`: each of the thirteen marks prints as its mark on a terminal, as its word or nothing in a pipe, and as its ASCII form with `LANG=C`; a progress bar is `█` and `▁`
- [ ] `core::doc` reads and writes the example of `api.md#res-status` with `seen`, `traffic`, `alerts_ended` and `"state": "paused"` unchanged; its `heartbeat` fix holds `bigbrotr config env`
