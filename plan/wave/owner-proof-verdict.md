Title: Owner: a long-proof check that reads a live stack keeps its verdict for a later close, and the seed check reads 48 hours
Type: Task
Labels: needs-owner
Milestone: v0.3
Depends on: owner-proof-paths

**Goal.** A long proof judged on its commit C counts at a later close with its stack gone, by its kept verdict (`docs/EXIT.md#early-proofs`, "Verdicts"); `v1.0-seeds.sh` reads 48 hours (the owner, 2026-12-20).

**Context.** The checks of v1.0 rows 1 to 4, 9 to 12, 15, 17 and 18 read live containers and engines (`no_oom`, their SQL), which the next run or a new staging build takes away (`docs/spec/deploy.md#staging`). Rows 5 to 8 read reports that stay.

**Design.** In `lib.sh`:

```sh
proof_kept() {  # RUN PATH...: a kept verdict that counts: print it, exit 0
  v="$1/verdict.$ACC_NAME"; shift; s=$(sha) || exit 1; [ -s "$v" ] || return 0
  c=$(sed -n 's/^commit //p' "$v"); j=$(sed -n 's/^judge //p' "$v")
  proof_counts "$c" "$s" "$@" && proof_same "$j" "$s" "tests/acceptance/$ACC_NAME.sh" tests/acceptance/lib.sh \
    tests/acceptance/oracle || return 0
  cat "$v"; exit 0
}
proof_keep() {  # RUN OUT RECORD: the check passed: keep it
  { echo "commit $(sha)"; echo "judge $(git rev-parse HEAD)"; echo "record $3"; cat "$2"; } > "$1/verdict.$ACC_NAME"
}
```

Each of these scripts: `proof_kept` with the paths of its row first; its output to a file; `proof_keep` at its end, RECORD the `RUN_START` of the record it read. Rows 4, 9, 10, 15 and 18 accept a kept verdict only when its RECORD equals that of the kept verdict of `v1.0-run7d.sh` that counts. `v1.0-seeds.sh`: mode `window` at the refresh, the criteria over the 48-hour window of the header (172,800 s), its verdict in `/work/staging/seeds/`; mode `days` after the 7-day run, its verdict in that run folder; its check reads both verdicts for the list under test and judges its dates and ranges each time.

**Acceptance**
- [ ] `tests/acceptance/run --self-test` passes with cases on a fake run folder and commits of `dev`: a kept verdict of an older commit is accepted with no staging stack up; it is refused after a change of one path of its row, after a change of its script, and for rows 4, 9, 10, 15 and 18 when the verdict of row 2 that counts has another RECORD
- [ ] Each script of rows 1 to 4, 9 to 12, 15, 17 and 18 calls `proof_kept` and `proof_keep`; `grep -l 2592000 tests/acceptance/v1.0-*.sh` prints nothing
