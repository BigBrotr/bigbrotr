Title: After a host restart the repair queues the rebuild of author_kind and current
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-ops

Replaces: #699

**Goal.** Step 3 of the repair after an unclean stop exists: a new boot id queues the job rows `rebuild:author_kind` and `rebuild:current` in the transaction of the checkpoint, so that the two statistics tables whose insert token log is not synced are rebuilt after a power loss.

**Context.** `docs/spec/data.md#unclean-stop`: step 3, "after a host restart only (the binary cannot tell a clean one from a power loss), rebuilds `author_kind` and `current`"; why: the insert token log of the two `sum` tables is not synced (the section's first paragraph). `crates/store/src/ops/repair.rs` holds steps 1 and 2 (#620): the checkpoint of the job row `repair` (`clickhouse_start`, `boot_id`, `broken`), `check` takes a new boot id or no checkpoint as a restart, and the marks, the jobs and the new checkpoint are one transaction. A start of ClickHouse alone is no host restart. The crash drill writes a boot id of its own into that checkpoint after each kill, so this step runs in every cycle (`docs/spec/code.md#closed-days`). The queued jobs run in `jobs::stats::rebuild::trigger` (#v04-data-rebuild-run); maintain calls both (#v04-app-maintain-jobs).

**Design.** `repair::run` adds the two job rows (`state = 'queued'`) to its transaction when the boot id differs from the stored one or nothing is stored; a row of the same name that is already `queued` or `running` is kept, not doubled; `Checked` names them. Out of scope: the rebuild itself, who calls the repair.

**Acceptance**
- [ ] `repair::host_restart_queues_rebuilds`: a stored checkpoint with another boot id queues `rebuild:author_kind` and `rebuild:current` once, and a second check with the same boot id queues nothing
- [ ] `repair::clickhouse_start_queues_no_statistics`: a newer ClickHouse start with the same boot id writes the marks of step 1 and queues neither job
- [ ] `repair::queue_is_in_the_checkpoint_transaction` (fault injection): the PostgreSQL commit refused for real (revoked right) leaves the old checkpoint and no job row; the next check queues both once
