Title: Run: backup, verify and restore of the 7-day record on an empty host, as soon as the 7-day run ends, pass EXIT v1.0 row 9
Type: Task
Milestone: v1.0
Locks: staging
Depends on: run-7d

Replaces: #923

**Goal.** The record of the 7-day run is backed up, verified and restored on an empty host with new engine passwords by the documented steps as soon as that run ends, and `v1.0-restore.sh` passes (`docs/EXIT.md#v1.0` row 9).

**Context.** `docs/EXIT.md#v1.0` row 9 (as v0.3 row 5: `backup verify` exit 0; `doctor` exit 0; the rows of each table and partition equal `BACKUP.json`, `events` less `orphans_removed`; collect fetches the gap). `docs/spec/deploy.md#restore` (the steps on a new host; the two kept keys are the only files from outside the backup), `docs/spec/deploy.md#backup`, `docs/spec/deploy.md#exit-tests` (a restore time objective is written after the restore on the target disks). The record: #run-7d. `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the drill counts at v1.0 while no file of its paths (build, stack) changed since the build of staging that it backed up and that build ran the run of row 2 that counts (the same `RUN_START`, "Verdicts"); else it runs again on the record of a newer 7-day run. The first plan (#923) took the record of a 7-day run on the final build.

**Design.** Lock `staging`. The script takes the backup of staging (`backup run`, then `backup verify`) to a `file://` target on `/work`. The empty host is a second stack, its own Compose project and folder under `/work/staging/restore`: the steps of deploy.md as written, a new `init --yes` (new engine passwords), the kept keys copied, `restore <id>`, `docker compose up -d`, `doctor`, then 1 h of collect to fetch the gap. Time each step. Judge with `COMMIT=<the revision of the staging build>`. Out of scope: fixes (a `correctness` issue each); the restore on the target disks (#owner-target-disks).

**Acceptance**
- [ ] `./bigbrotr backup verify` exits 0 on the backup of the 7-day record
- [ ] `COMMIT=<sha> sh tests/acceptance/v1.0-restore.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 9 (Restore drill at size)
- [ ] A comment whose first line is `Proof: v1.0 row 9: ok commit=<sha> judge=<judge>` gives the backup size, the time of backup, verify and restore, the events removed with no restored sighting and the counts against `BACKUP.json`
