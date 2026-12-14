Title: Staging installs each green build with the user's steps at its computed need × 1.25, runs every relay of the registry, and proves backup, verify and restore
Type: Task
Milestone: v0.3
Lane: deploy
Depends on: #564, #615, staging-v02, longrun-staging-v03

Replaces: #650

**Goal.** `deploy/staging/install` puts the newest green build of `dev` into `/work/staging` with the user's steps (`init --yes`, `config env`, `docker compose up -d`) from the joined release `compose.yaml` and the `dev-<sha>` image, at the staging size of the host-budget rule, with a daily backup and verify, and a restore drill on empty engines.

**Context.** The `memory` "the need that `init` printed" of #650 goes (`DECISIONS.md#code-and-process`, host budget). `docs/spec/deploy.md#staging` (what runs from v0.3; size: `need_bytes` × 1.25, rounded up to a whole GB, about `"14GB"` to `"18GB"`; the one step that differs from a user's install), `docs/spec/code.md#staging`, `docs/EXIT.md` ("Runs"). The registry: the seed list (#651), before it `docs/spec/census.md#seeds-first`. `STAGING_KB`: #longrun-staging-v03.

**Design.** `deploy/staging/install [SHA]` (default: the newest commit of `dev` with a green push run) makes `/work/staging/<SHA>/` with `docker run --user "$(id -u):$(id -g)" ghcr.io/bigbrotr/bigbrotr:dev-<sha> init --yes --data /work/staging/data`. Who sizes it, when: `install`, at each install, because the registry and the build change the need: `config check --json` on the written `bigbrotr.toml` gives `.collect.need_bytes` N; `install` writes `memory = "⌈1.25 × N / 10⁹⌉GB"` over the value of `init`. Then `compose.override.yaml` (project `bigbrotr-staging`, `cpuset: "24-27"`, `127.0.0.1:28123`), `BIGBROTR_BACKUP_URL` to `file://` on its own ZFS dataset, `config env`, `docker compose up -d --wait`, `/work/staging/current` points at it. A size above `STAGING_KB`: a finding line on #679. `deploy/staging/restore-drill` restores the newest backup into a second project on an empty folder (`docs/spec/deploy.md#restore`), then removes it. Out of scope: v1.0 runs, the seed pass (#651).

**Acceptance**
- [ ] `deploy/staging/install $(git rev-parse origin/dev)` exits 0; `docker compose -p bigbrotr-staging ps` shows `clickhouse`, `postgres`, `collect`, `census` and `maintain` healthy
- [ ] `/work/staging/current/bigbrotr.toml` has `memory = "⌈1.25 × N / 10⁹⌉GB"`, N from `bigbrotr config check --json` on that file (`.collect.need_bytes`); `tools/profile --check` exits 0 and reads it; the PR body shows N and the value
- [ ] `docker compose -p bigbrotr-staging config` publishes nothing on `0.0.0.0`, and every container has the cpuset `24-27`
- [ ] After 24 h, `./bigbrotr backup list` shows that day's backup, `./bigbrotr status` shows verified partitions with no failure, and `deploy/staging/restore-drill` ends with `doctor` exit 0
- [ ] A build whose `migrate` exits 2 on the old data: `install` prints why, drops the data folder, and the new stack is healthy
- [ ] `docs/EXIT.md#v0.3` rows 1 and 11 run here: `sh tests/acceptance/v0.3-run.sh start` writes `RUN_START`, and the check runs to its end 65 min later
