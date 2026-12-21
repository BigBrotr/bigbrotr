Title: Run: backup, verify and restore of the 7-day record on an empty host, as soon as the 7-day run ends, pass EXIT v1.0 row 9
Type: Task
Milestone: v1.0
Locks: staging
Depends on: run-7d, owner-proof-own-stack

Replaces: #923

**Goal.** The record of the 7-day run is backed up, verified and restored on an empty host with new engine passwords by the documented steps as soon as that run ends, and `v1.0-restore.sh` passes (`docs/EXIT.md#v1.0` row 9).

**Context.** `docs/EXIT.md#v1.0` row 9 holds the pass values (as v0.3 row 5). `docs/spec/deploy.md#restore`, `#backup` and `#exit-tests`. `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the drill counts at v1.0 while no file of its paths (build, stack) changed since the build of staging that it backed up and that build ran the run of row 2 that counts ("Verdicts"); else it runs again on the record of a newer 7-day run. `docs/EXIT.md`, "Runs": one staging stack is up at a time, so the empty host takes the place of the staging stack (#owner-proof-own-stack).

**Design.** Run `COMMIT=<the revision of the staging build> sh tests/acceptance/v1.0-restore.sh` under `tmux` or `systemd-run`, its output to `/work/staging/run7d/restore.out`. The script takes the backup of staging (`backup run`, `backup verify`) to a `file://` target on `/work`, stops the staging stack and restores in its place: the empty host is its install `restore-v1.0` (project `acc-restore-v1-0`), on the cores and with the `memory` of staging, by the steps of deploy.md: a new `init --yes` (new engine passwords), `restore <id>`, `docker compose up -d`, `doctor`, then collect until it fetched the gap (at most 24 h); at its end it brings that install down and starts the staging stack again. Comment `Check after: <now + 36 h, UTC, as 2027-01-05T14:00Z> run=/work/staging/run7d project=acc-restore-v1-0`, label `needs-time`, end. At the `due` line: read the output (still running: a newer `Check after:` line, end); the same command prints the kept verdict. A failure: `needs-time` removed and one `correctness` issue per defect. Out of scope: the restore on the target disks (#owner-target-disks).

**Acceptance**
- [ ] `./bigbrotr backup verify` exits 0 on the backup of the 7-day record
- [ ] The output shows the stop of `bigbrotr-staging` after `backup verify`, the `cpuset` of the new install, its `down` and the start of `bigbrotr-staging`; after the drill the staging stack runs
- [ ] `COMMIT=<sha> sh tests/acceptance/v1.0-restore.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 9 (Restore drill at size)
- [ ] A comment whose first line is `Proof: v1.0 row 9: ok commit=<sha> judge=<judge>` gives the backup size, the time of backup, verify and restore, the events removed with no restored sighting and the counts against `BACKUP.json`
