Title: The old row of a lowered event leaves the disk, the index of tags and the backups at a known time
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store-ops
Depends on: v05-ops-lower-action

**Goal.** An operator can say when the content of a marked event is gone: from the disk 90 days after it was lowered, from the backups 35 days later.

**Context.** `docs/spec/data.md#compaction` (the rule of `lowered_at`, the rule of `tags`, the reset), `docs/spec/data.md#marked-gone`, `docs/spec/deploy.md#backup` ("Why a new base after a compaction", retention), `docs/spec/deploy.md#restore` ("A restore brings back what was removed after the backup"), `docs/spec/cli.md#backup` (the last lines of `restore`), `docs/spec/statistics.md#rebuild` ("Locators"). Code: `crates/store/src/ops/{compact,rebuild,repair,restore}.rs`, `backup/manifest.rs` (`choose`). Measured: `APPLY DELETED MASK` read no row of a part with no deleted row; an increment after a rewrite wrote 12.9 MB, the base 14.5 MB.

**Design.** `compact::plan` takes `lowered_at` with an injected clock, and `tags` as a target of the last two rules with its own statement. The reset writes `compacted_at` for each partition that it rewrote, with a `repeats` row or without one. `manifest::choose` starts a base when `compacted_at` is at or after the start of the newest complete manifest. The SQL of the locator `tags` reads `events FINAL`. Hostile, race and restricted cases: a row lowered while the rewrite runs; a compaction that ends while a backup runs; no room for the rewrite (it waits, `status` says so as for every compaction). Out of scope: the action.

**Acceptance**
- [ ] `compact::lowered_after_90_days` (injected clock): 89 days nothing; 91 days one rewrite, after which no part holds two rows of one id; a row lowered while the rewrite runs gets a new `lowered_at`
- [ ] `compact::tags_mask`: at `meta`, with the rule due, no part of `tags` holds a deleted row after the run, and a part that held none kept its bytes
- [ ] `backup::new_base_after_compaction`: a base, a lowered event, a compaction, then a quiet month: the next backup starts a base, and after 36 simulated days no piece at the target holds the old row; a compaction that ends during a backup gives the base to the next one
- [ ] `rebuild::tags_reads_winner`: with the `full` row and the lowered `meta` row unmerged, a rebuild of `tags` and the repair of a marked day write no `e` and no `p` row of the event
- [ ] `restore::says_what_is_back`: the last lines name the prunes of after the backup, and the `derived` row of `marked` keeps the `done_ins` of the backup
