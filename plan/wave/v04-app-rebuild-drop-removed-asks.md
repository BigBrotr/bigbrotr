Title: rebuild --drop-removed prints what leaves the table and asks for the table name
Type: Feature
Labels: critical
Milestone: v0.4
Lane: app, data
Depends on: #2003

**Goal.** The one command that removes statistics which cannot be computed again asks first, as every other delete does.

**Context.** `docs/spec/cli.md#rebuild` (`--drop-removed` prints the months and the rows that leave the table and asks for the table name), `#rules` (a delete asks for the object name; `--dry-run` on every command that changes data), `docs/spec/config.md#prune-keep` (statistics count what was observed), `docs/spec/statistics.md#rebuild`. #2003 runs a statistics table through `jobs::stats::rebuild`; with `--drop-removed` the rebuild leaves out the months whose record rows `prune` or `keep` removed, and those numbers are then gone for good. The plan before asked nothing, and a test of today expects `rebuild id_index --drop-removed` to exit 0 (`crates/bigbrotr/tests/rebuild.rs`): it changes with this issue.

**Design.** Before it takes a lock, `rebuild <table> --drop-removed` reads the removed months from the `removed` markers and the rows of the table that lie in them, and prints the plan: the table, the months, the rows, and `these numbers cannot be computed again: the record rows of these months are gone`. On a terminal it asks to type the table name; in a script it needs `--confirm=<table>`; outside both it exits 2 with the whole command. `--dry-run` prints the plan and exits 0. With no removed month it says so and rebuilds with no question. A locator takes no `--drop-removed`: exit 2. Out of scope: the rebuild itself, `prune`.

**Acceptance**
- [ ] `rebuild::drop_removed_asks` (real engines, a table with two pruned months): outside a terminal with no `--confirm` it exits 2, prints `bigbrotr rebuild relay_day --drop-removed --confirm=relay_day`, and the table is unchanged
- [ ] `rebuild::drop_removed_plan`: the plan names the two months and the count of rows in them, equal to the test's own SQL; `--dry-run` prints it and changes nothing
- [ ] `rebuild::drop_removed_confirmed`: with `--confirm=relay_day` the rebuilt table has no row of the two months, and every other month equals its value before
- [ ] `rebuild::drop_removed_only_for_statistics`: `rebuild id_index --drop-removed` exits 2; `rebuild relay_day --drop-removed` with no removed month rebuilds with no question
