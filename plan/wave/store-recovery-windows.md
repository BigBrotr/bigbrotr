Title: Store gives collect the asked window of each closed live recovery of each relay
Type: Task
Labels: critical
Milestone: v0.2
Lane: store
Depends on: #1432

**Goal.** One `Store` read gives the scheduler, per relay, the asked windows `[since, t_to)` of its closed live recoveries, which history asks again (`docs/spec/collect.md#recovery-windows`).

**Context.** A live recovery is the `req` row whose `t_to` (its `until` + 1) is above the second of its `started` (`docs/spec/data.md#sessions`, `docs/spec/collect.md#live`, "The session of a recovery"); no other row has that shape. Its `since` is in `filter` only (`crates/net/src/actor.rs`, `subscribe`). #1432 gives the written windows and the refused sessions of each relay from `sessions FINAL`; this read goes beside them, for #collect-recovery-history.

**Design.** A `Store` method beside the coverage read of #1432, one statement on `sessions FINAL` as the user `collect`: `method = 'req'`, `status != 'open'`, `t_to > toUnixTimestamp(started)`, `since` read from `filter` as a nullable integer. A row whose `since` is missing, not a number, or not below its `t_to` is left out and counted in a log line: a recovery window never starts at 0 by a parse error. Per relay the windows come sorted by `t_to`; collect merges and clips them. Out of scope: the plan (#collect-recovery-history), the refused read (#1432).

**Acceptance**
- [ ] `coverage::reads_recoveries`: per relay the windows equal the test's own fold of the inserted rows: recovery rows that ended `interrupted` and `refused_auth` are in; an `open` recovery row, a history `req` row with `t_from = t_to`, a `live` row and a `neg` row are out; two relays stay apart
- [ ] `coverage::recovery_final_replaces_open`: race: the open row of a recovery, read; its final row in a later insert, read: no window, then one window, also with the open row not yet merged away (`FINAL`)
- [ ] `coverage::recovery_bad_filter`: hostile: a recovery row whose `filter` has no `since`, a `since` of `"x"`, a `since` above its `t_to`, or is not JSON: each left out, the others of the relay read; no window starts at 0
- [ ] `coverage::recovery_read_as_collect`: restricted: the read runs as the SQL user `collect` with its grants of `migrations/` and gives the same windows as the test's fold
