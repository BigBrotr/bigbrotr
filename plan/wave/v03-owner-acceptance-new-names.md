Title: Owner: the held-out scripts call status history, status collect, rebuild, migrate --dry-run and backup list
Type: Task
Labels: needs-owner
Milestone: v0.3

**Goal.** The scripts of `tests/acceptance/` call each command by its one name.

**Context.** `DECISIONS.md`, "One name for one thing on the command line": no old name stays as a second one, so a script that calls one fails. On 2026-12-22 the scripts hold `status --why credit` (`v0.2-run.sh`, `v0.3-run.sh`, `v1.0-run72h.sh`, `v1.0-run7d.sh`), `status --stages` (`v0.3-run.sh`), `maintain rebuild` (`v0.4-roundtrip.sh`, `v0.5-census.sh`), `restore --list` (`v0.3-restore.sh`, `v1.0-restore.sh`) and `migrate --plan` (`v0.3-upgrade.sh`, `v1.0-upgrade.sh`). `v0.1-ci.sh`, `v0.1-collect.sh` and `v0.6-docs.sh` compare the whole output of `--version`; since #2380 they take a `+` and the commit, not the target that #v03-app-small-differences adds. `tests/acceptance/` is the owner's.

**Design.** One owner pull request per rename, after the merge of the issue that removes the old name; until then these scripts fail, and none runs in the build phase:

```
cd tests/acceptance
sed -i 's/status --why credit/status history/g; s/status --stages/status collect/g' v0.2-run.sh v0.3-run.sh v1.0-run72h.sh v1.0-run7d.sh
sed -i 's/maintain rebuild/rebuild/g' v0.4-roundtrip.sh v0.5-census.sh
sed -i 's/migrate --plan/migrate --dry-run/g' v0.3-upgrade.sh v1.0-upgrade.sh
sed -i 's/restore --list/backup list/g' v0.3-restore.sh v1.0-restore.sh
```

Each `sed` follows the issue that removes the old name: the first line with #v03-app-status-parts, the second with #v03-app-rebuild-command, the third with #v03-store-schema-migrate-dry-run, the fourth with #v03-store-ops-operator-flags; read each changed line once, because `restore --list --from <url>` becomes `backup list --from <url>`. With #v03-app-small-differences, each of the three version checks reads `--version` through `cut -d" " -f1,2`, so it compares the name and the version alone, with the commit when there is one.

**Acceptance**
- [ ] `git grep -n -e "--why" -e "--stages" -e "maintain rebuild" -e "restore --list" -e "migrate --plan" -- tests/acceptance` finds nothing, and `sh -n` passes on each changed script
- [ ] The version check of the three scripts passes on `bigbrotr 0.1.0+8ecf994 · x86_64-linux-musl` and refuses the same line with version 0.2.0
