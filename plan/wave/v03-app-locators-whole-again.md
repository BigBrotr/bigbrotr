Title: maintain rebuilds each locator that lacks rows, whole and id_index first, then the marked insert days, with no command
Type: Bug
Labels: correctness, critical
Milestone: v0.3
Lane: app, store-ops
Depends on: #625, #2553

Replaces: #2558

**Goal.** `bigbrotr maintain` makes a locator that lacks rows whole again with no command of the user: after an unclean stop, a `restore` or a removal a lookup answers "index incomplete" until then, never "not found", and the locators of removed months leave the disk.

**Context.** `docs/spec/data.md#unclean-stop` steps 1 and 2, `#locators`; `docs/spec/deploy.md#restore` step 8; `docs/spec/code.md#maintain-jobs` (#625). Nobody works on three signs today: a `job` row `rebuild:<locator>` that `repair::run`, a `prune` or a `keep` queued; the `derived` state `rebuilding` that `restore` writes (#2553); the marked insert days. `repair::rebuild_marked` alone never ends that state; a whole rebuild closes the marks of its own table. #2001 waits for this issue: with `keep` by a size the data stays above the size until the locators are rebuilt (#1991).

**Design.** Two heavy rows in the job table of `crates/bigbrotr/src/maintain/jobs.rs`, both on the go-ahead, after `backup_verify` and before `compaction`:

- `locators`: due while a locator has a `derived` state that is not `ok`, or a `rebuild:` row that is queued or was left `running`. A run is `ops::rebuild::run` of the first one, `id_index` first, so a due backup goes between two runs. `Rebuild::Busy` (another process rebuilds it): again a minute later.
- `marked_days`: `repair::rebuild_marked`, due while a mark is open and no locator is due.

`crates/bigbrotr` holds no PostgreSQL client (`docs/spec/code.md#dependency-rules`, rule 7): one public door in `crates/store/src/ops/` answers what is due, over `rebuild::due` (#2553), the `job` rows and the marks. The row `backup` in state `queued` is a date, never work. Out of scope: the statistics tables (#2001).

**Acceptance**
- [ ] `maintain::locators_after_a_restore`: after a restore on new engines the ticks rebuild the four locators, `id_index` first, then no mark is open; an event of an old insert day answers "index incomplete" before and is found after; a due backup runs between two of them
- [ ] `maintain::queued_locator_is_rebuilt`: a queued `rebuild:id_index` row runs once; a maintain that starts again finds one queued or left `running` and runs it; with no go-ahead nothing runs
- [ ] `maintain::marked_days_close`: with an open mark and no locator due, the tick rebuilds the day and the mark goes; with no go-ahead it stays
- [ ] `docs/spec/code.md#maintain-jobs` names the two jobs, and the texts of `restore` and `doctor` on an open locator name maintain
