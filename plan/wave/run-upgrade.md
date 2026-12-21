Title: Run: upgrade and rollback from the v0.10 tag with data kept, idle and during a backup, as soon as the tag exists, pass EXIT v1.0 rows 11 and 12
Type: Task
Milestone: v1.0
Depends on: #915, owner-proof-verdict

Replaces: #924

**Goal.** As soon as the v0.10 tag exists, an installation of it with 24 h of collect moves to a candidate build of `dev` by the documented steps, rolls back from its `pre-` backup and upgrades again, each time with `doctor` exit 0 and equal `bb.*` counts, and the upgrade also passes during a running backup (`docs/EXIT.md#v1.0` rows 11 and 12).

**Context.** `docs/EXIT.md#v1.0` rows 11 and 12 hold the pass values. `docs/EXIT.md#upgrades`: the only upgrade with data kept before v1.0. `docs/spec/deploy.md#upgrade` (the steps, the schema lock, `migration_announce`, the backup before every migration, the 300 s wait), `docs/spec/cli.md#upgrade` (`bigbrotr upgrade` runs in the old binary; `--from <dir>` takes a candidate build), `docs/spec/deploy.md#restore` (the rollback on the same host). The v0.10 release holds those files (#915: this run installs it). `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the result counts at v1.0 while no file of the paths of rows 11 and 12 (build, stack) changed since the candidate commit; else it runs again; its checks keep their verdicts, so the close needs no upgrade stack ("Verdicts").

**Design.** A stack of its own Compose project under `/work/staging/upgrade`: `sh tests/acceptance/v1.0-upgrade.sh start` (the v0.10.0 release, `init --yes`, a `file://` backup target), comment `Check after: <RUN_START + 24 h, UTC, as 2027-01-05T14:00Z>`, label `needs-time`, end. Then the check on the newest green commit C of `dev` (`COMMIT=<C>`): its candidate is the image `dev-<C>` of its hosted CI push run, pinned by digest, with that run's `compose.yaml` and `SHA256SUMS` (`docs/spec/cli.md#upgrade`, "A candidate build"). If the v0.10 binary refuses the candidate, stop and report it here: that is a defect of the v0.10 tag. Then row 12 on the same record, the upgrade started while `backup run` copies a base. A failure removes `needs-time`. Out of scope: fixes (a `correctness` issue each).

**Acceptance**
- [ ] `COMMIT=<C> sh tests/acceptance/v1.0-upgrade.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 11 (Upgrade and rollback with data kept, from the v0.10 tag)
- [ ] `COMMIT=<C> sh tests/acceptance/v1.0-upgrade-busy.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 12 (Upgrade during a backup, at size)
- [ ] A comment whose first line is `Proof: v1.0 rows 11, 12: ok commit=<C> judge=<judge>` gives the `bb.*` counts after each step, the `migrate --plan` output, the resume time of collect and the candidate image digest
