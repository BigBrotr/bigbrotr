Title: collect logs one line in the span of each acknowledged epoch, and the log test requires it
Type: Task
Labels: critical
Milestone: v0.1
Lane: store, app

**Goal.** Each acknowledged epoch leaves one debug line of `collect` inside the span `epoch{id}`, and `logs::roles_write_json_lines` fails without it.

**Context.** This issue takes over #1182 (leftover of #647), which stopped: its box needs a line that only lane `store` can write. `docs/spec/code.md#logs`: the span `epoch{id}`. `Writer::commit` (`crates/store/src/writer.rs`) enters the span and logs nothing in it (the finding of #647 on #611), so the check of `crates/bigbrotr/tests/logs.rs` on `epoch.id` holds for zero lines. The line and its test are one mechanism in two lanes, so they land in one PR. `one_line_per_status_event` of the same file already allows one line per epoch.

**Design.** One `debug!` line per acknowledged epoch, inside the span, after the PostgreSQL transaction: its fields are the rows and the chain milliseconds of the `Ack`, both numbers; no id of an event, no text from a relay. A commit that fails logs its line in `chain::run` as today, not here. The test, which runs collect with `-v`, takes the epoch numbers of the `batch` rows of writer `collect` by SQL. Out of scope: an info line per epoch (a role at its start level stays at one line per status event); metrics (v0.2).

**Acceptance**
- [ ] `logs::roles_write_json_lines`: at least one line has `epoch.id`, and each `epoch.id` is a number equal to the `epoch` of a `batch` row of writer `collect`
- [ ] The check of that test, given the same lines with the epoch lines taken out, fails and names `epoch.id` (a planted case inside the test)
- [ ] `logs::one_line_per_status_event` passes with no change, and a run of collect with no `-v` has no line with `epoch.id` (`logs::epoch_line_is_debug`)
