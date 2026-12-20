Title: The candidate builds on real push runs of dev: each artefact and both new jobs pass their checks, and EXIT v0.3 rows 3 and 15 pass with them
Type: Task
Labels: critical
Milestone: v0.3
Lane: deploy
Locks: ci
Depends on: v03-deploy-candidate-builds, v03-store-schema-pre-backup-tag, #615, #622, #625, #637, #638, #645, #651, #1174, #1753

**Goal.** The checks of #v03-deploy-candidate-builds that need a push run of `dev` pass on real runs, and `docs/EXIT.md#v0.3` rows 3 and 15 pass with those artefacts.

**Context.** `ci.yml` runs on a push only for `dev`, `artefact` of `tests/acceptance/lib.sh` reads only a green push run, and a hook refuses `gh workflow run ci.yml`. So the first artefacts exist after the merge of #v03-deploy-candidate-builds (as #1198). #638 box 4 (row 3) and #622 box 6 (row 15) stay open and name this issue. Both scripts install with `init --yes` (#615), so `relays = "discovered"`: the build ships its seed list (#651: with no `config/seeds.txt`, `config check` refuses every file), `migrate` sets the SQL users (#1174), a validated seed is `active` (#1753), and collect reads the registry (#645). The scripts also use `status --json` (#637), the maintain tick (#625), the alert targets (#622), `upgrade --from` (#638) and the backup `pre-<version>` (#v03-store-schema-pre-backup-tag).

**Design.** `COMMIT`: the newest commit of `dev` with a green push run that holds the merge of every dependency. The dev host is logged in to `ghcr.io`. The PR sets `timeout-minutes` of jobs `test-dial` and `next` from the runs seen, and fixes what a check finds in lane `deploy` or under lock `ci`. A script that fails for a defect of another lane: a `correctness` issue of that lane (v0.3) with that script as its box; the row box here stays open and names it. Out of scope: rows 4, 5 and 6.

**Acceptance**
- [ ] For each artefact N of `candidate`, `candidate-test-dial` and `candidate-next`, with `COMMIT`: `candidate "$(artefact N)"` of `tests/acceptance/lib.sh` passes; `docker run --rm "$IMAGE" --version` prints `bigbrotr $VERSION`; the digest in `IMAGE` equals that of `docker buildx imagetools inspect` of its tag
- [ ] In the push run of `COMMIT`, job `next` is green: its image prints the next version, and its `migrate` writes the ledger row of `tests/upgrade/probe.sql`. Differential: the loopback step of job `test-dial` logs no `blocked-address` for `wss://loopback.bigbrotr.test`, where that of `release-build` logs it
- [ ] In that push run each new job spends less time after its build step than `release-build`, the write of `candidate` under 15 s; `timeout-minutes` of each new job is about 1.5 times its slowest push run seen; the newest train run has neither job and a green `gate`
- [ ] Row 3: `tests/acceptance/v0.3-upgrade.sh` passes with `COMMIT`
- [ ] Row 15: `tests/acceptance/v0.3-alerts.sh` passes with `COMMIT`
