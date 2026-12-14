Title: Staging runs 200 relays of at least five families, five of them NIP-77, with history, at their computed need × 1.25, for the v0.2 runs
Type: Task
Milestone: v0.2
Lane: deploy
Depends on: #512, #583, longrun-staging-reserve

Replaces: #596

**Goal.** The staging stack in `/work/staging` runs the newest green build of `dev` on the 200 relays of the v0.2 history configuration, at the `memory` that the host-budget rule gives for them, and the 65-minute run of `docs/EXIT.md#v0.2` row 4 starts on it with one command.

**Context.** The fixed `"8GB"` of #596 goes (`DECISIONS.md#code-and-process`, host budget). `docs/spec/deploy.md#staging` (size: `need_bytes` × 1.25, rounded up to a whole GB; on the v0.1 binary 7,101,192,448 B, so about `"9GB"`), `docs/spec/code.md#staging`, `docs/spec/code.md#acceptance`. Runs: `v0.2-run.sh`, `v0.2-history-oracle.sh`, `v0.2-nip77.sh` (`docs/EXIT.md#v0.2` rows 4 to 6). The stack, `install` and `deploy::staging_limits_are_its_shares`: #512. `STAGING_KB` holds the limits up to `"10GB"`: #longrun-staging-reserve.

**Design.** `deploy/staging/v0.2-relays.txt` holds 200 canonical URLs, one per host, from `families.tsv` (at least 5 families of at least 10 relays), all alive; `deploy/staging/v0.2.toml` is the staging `bigbrotr.toml` (`relays` = that list, `since = "all"`, default `bandwidth`). Who sizes it, when: this issue, once, on its start build of `dev`: `config check --json` on the file (any `memory` at or above the need; the need does not depend on it) gives `.collect.need_bytes` N; `memory = "⌈1.25 × N / 10⁹⌉GB"`, N and the date in a comment; `compose.override.yaml` takes its shares. Above `"10GB"`: a `Spec conflict:` on the host-budget row, never a smaller margin. The 5 NIP-77 relays: `relay probe` (#583) classes them `nip77`, strfry and one other family; a header comment names them. Out of scope: every relay of the registry (#staging-v03), the run's verdict (#612).

**Acceptance**
- [ ] `bigbrotr config check deploy/staging/v0.2.toml` exits 0 and prints 200 relays, 200 live sockets and a history pool of 200
- [ ] `bigbrotr config check --json deploy/staging/v0.2.toml | jq .collect.need_bytes` prints N, the `memory` of the file is `"⌈1.25 × N / 10⁹⌉GB"`, and `cargo test -p bigbrotr --test deploy` passes with `staging_limits_are_its_shares` on this file; the PR body shows N and the value
- [ ] A check over `deploy/staging/v0.2-relays.txt` and `families.tsv` prints at least 5 families with at least 10 relays each, and `bigbrotr relay probe` prints class `nip77` for the 5 marked relays, strfry and one other family among them
- [ ] `tools/profile --check` exits 0 and reads that `memory` (GB × 1024² KB) from `/work/staging/current`
- [ ] On the installed stack, `sh tests/acceptance/v0.2-run.sh start` writes `RUN_START` and, 65 min later, the check runs to its end (a failed pass value is a defect of another lane, recorded on #612)
