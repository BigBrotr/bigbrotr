Title: The crash drill reports the cold bytes, the pinned relays and the skipped locator inserts of each cycle, and judges loss only below each relay's pinned
Type: Task
Milestone: v0.2
Lane: measure
Depends on: #1709

**Goal.** Each crash drill cycle proves that it ran with cold months and pinned relays, and judges loss only on the rows of each relay received before its `pinned`.

**Context.** Rewrite of #1334 (lane store); its store work is merged. Since #1570 every copy that the drill feeds is a cold row: the 5,233,997 events of the first 2 corpus files are older than 2026-11, and only the current and the previous month are hot (`crates/store/src/writer/cold.rs`). The epoch transaction keeps a relay's live `pinned` at its oldest unwritten cold row (`docs/spec/flow.md#epoch`). So a row at or after `pinned` can be in the page cache inside the window of an acknowledged epoch and be dropped with no acknowledged epoch lost; the window check of `crates/replay/src/loadtest/crash.rs` counts it lost. #1709 fixes the other false loss. Spec: `docs/spec/code.md#crash-drill` (v0.2), `docs/spec/code.md#load-report`, `docs/EXIT.md#v0.2` row 3. Skip lines: `crates/store/src/writer.rs`.

**Design.** Right after the kill the drill reads `pinned` of each live cursor in PostgreSQL (not on LazyFS). The prints `before` and `after` of a window keep only the rows of a relay with `first_seen` before its `pinned`, all rows of a relay with none. During the load it reads `bb_store_cold_bytes` on `/metrics` of collect every 10 s and keeps the largest. It matches each skip line of an acknowledged epoch to `marked_day`. The module text names what the rule leaves out: the rows of a pinned relay from its `pinned` on. The PR adds `cold_bytes_max`, `pinned_relays`, `skipped_inserts` and `skipped_outside_marked` to the cycle object of `crash-drill/1` in `docs/spec/code.md#load-report` (`Spec change:` line) and to `Cycle::to_json` together: `cycle_fields_match_code_md` compares them. Optional (review of plan PR #1712): a field `judged_rows`, the rows judged, to show the check was not empty. Out of scope: the 20 cycles (#1619); the held-out scripts (#owner-v02-cold-scripts).

**Acceptance**
- [ ] `crash_drill::pinned_rows_not_counted` (engines, beside `crash_drill::detects_a_lost_epoch`): a relay with `pinned` P; its row with `first_seen` P (the boundary) or later, inside an acknowledged window and dropped after the kill, counts no epoch lost; its dropped row before P counts its epoch lost
- [ ] `crash_drill::skip_line_needs_marked_day`: a skip line of an acknowledged epoch with no `marked_day` row counts in `skipped_outside_marked`; with the row it does not; a skip line of an epoch that was not acknowledged counts in neither
- [ ] `tests/load/crash-drill --cycles 2` writes `crash-drill/1` with `cold_bytes_max` above 0 in each cycle and `pinned_relays`, `skipped_inserts`, `skipped_outside_marked` as numbers; the report in the PR
