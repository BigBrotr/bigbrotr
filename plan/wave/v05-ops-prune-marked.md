Title: prune --marked --to lean|meta lowers every event that is deleted, vanished or expired
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store-ops
Depends on: v05-ops-lower-action, v05-data-expiration-table, #694

**Goal.** An operator lowers the marked events that the record already holds with one command.

**Context.** `docs/spec/data.md#marked-level` ("When", selection 2, and the paragraph on the command), `docs/spec/cli.md#prune` (grammar, session, `prune-no-room`), `docs/spec/config.md#prune`. The action it calls: #v05-ops-lower-action. The commands of today: `crates/store/src/ops/prune.rs`.

**Design.** `OpsCmd::Prune` gains `--marked`, which needs `--to` and goes with no other selector; `--confirm=marked`. The selection, per partition: `expiration` up to the last closed day, and `deletion` by id, coordinate and author (`ALL_RELAYS`), never kinds 5 and 62. The mark is `pruned_at`, so the next daily compaction takes each partition. Hostile, race and restricted cases: an id that ends with a zero byte (`toString` drops it: `substring`); a kind 5 of another author; a coordinate request older than the version; a request that arrives while the command runs (its day takes the event); before the first closed day there is nothing to lower, and the command says so. Out of scope: the day's selection (#v05-data-marked-step).

**Acceptance**
- [ ] `prune::marked_form`: on a fixture with each reason, each confounding case above, an event already at `meta` and a kind 5 that expired, the lowered ids equal the direct query of the marks, and every statistics table is unchanged
- [ ] `prune::marked_dry_run`: `--dry-run` prints the counts per reason and writes nothing; outside a terminal without `--confirm=marked` it exits 2 and changes nothing
- [ ] `prune::marked_session`: the session, redrawn in at most 80 columns, prints the lines of `docs/spec/cli.md#prune`: what goes and what stays, when it is gone from the disk and from the backups, and what `[collect] marked` does from now on
