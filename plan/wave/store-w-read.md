Title: The two findings left on #516 are fixed: the store gives W through one public read, and its command tree test names no ops command
Type: Task
Labels: critical
Milestone: v0.1
Lane: store

**Goal.** The two finding lines that #516 ("Hardening v0.1: store") left open have a fix with a test: collect and `health` read W through one public function of the store, and a new command of `OpsCmd` changes no file of lane `store`.

**Context.** PR #1143 closed #516 with only its `Cargo.lock` finding fixed; the finding of #508 came 13 minutes after the close. Left open:
- #508, again from #1148, and from #1149 on #611: `crates/store/src/pg/mod.rs` has no public read of W, the `w` of the newest `batch` row of `collect`. `Writer::close_open_sessions` (`crates/store/src/writer.rs`) reads it and returns only a count. `crates/bigbrotr` may hold no engine client (`docs/spec/code.md#dependency-rules`, rule 7). #health-collect and #collect-gap-from-w wait for it.
- #509, again from #594 on #611: the test `store_cmd_lists_migrate` (`crates/store/src/lib.rs`) holds the whole command list, so each command of lane `store-ops` changes it.

The chain seals an epoch every 2 s with the highest W that collect sent, and 0 before any (`crates/store/src/chain.rs`), so the first epoch after a restart can hold a `w` below an earlier one: the row with the highest `epoch` is not W.

**Design.** `Store::w_ms(&self) -> Result<Option<i64>, Error>` in `pg/mod.rs`: the highest `w` of the `batch` rows of writer `collect`, in Unix milliseconds, as `close_open_sessions`, `doctor` and `reconcile` read it; `None` with no such row. `close_open_sessions` takes W from the same SQL text. The tree test compares the tree of `StoreCmd` with `migrate` followed by the commands of `ops::OpsCmd` parsed alone. Out of scope: a door to PostgreSQL with ClickHouse down (the finding of #555 on #611); W inside `doctor` and `reconcile`, which read it in one statement with the cursors (lane `store-ops`); the epoch log line (#log-epoch-id).

**Acceptance**
- [ ] `pg::w_is_the_highest_collect_w`: `None` on a migrated `TempDb`; after two epochs through `Writer::commit` it is the `w_ms` of the second `Ack`; a third epoch sealed with W 0 does not lower it; a `batch` row of writer `import:1` with a later `w`, inserted by SQL in the test, does not change it
- [ ] `chain::close_open_sessions_closes_at_w`: after an unclean stop the open sessions close at the value that `Store::w_ms` returns
- [ ] `rg -c 'FROM batch WHERE writer' crates/store/src/writer.rs crates/store/src/pg/mod.rs` counts one line in all
- [ ] `store_cmd_flattens_ops`: the tree of `StoreCmd` is `migrate`, then each command of `OpsCmd` in its order, and no test of `crates/store/src/lib.rs` holds the name of a command of `OpsCmd`
