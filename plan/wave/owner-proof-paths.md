Title: Owner: the held-out scripts judge each long proof by the paths of its row, and the seed window is 48 hours
Type: Task
Labels: needs-owner
Milestone: v1.0

**Goal.** Each script of a long proof accepts an early run by the check of `docs/EXIT.md#early-proofs` with the paths of its row, no script asks for the final build, and `v1.0-seeds.sh` reads a 48-hour window (the owner, 2026-12-20).

**Context.** Today the scripts judge a run or report by `ACC_BUILD_PATHS` or `ACC_RECORD_PATHS` of `tests/acceptance/lib.sh`, with no test folder and no fold left out; `v1.0-run7d.sh` asks for the final build (`IMAGE_PATHS`), `v1.0-import.sh` for the commit under test, and `v1.0-seeds.sh` for 2,592,000 s. Stricter than the rule, so no early run counts; never looser. Tested on `dev`: the functions below gave 9 of 9 expected answers (a test-only commit, a source commit, a stand-in fold commit, an older migration change, no fold).

**Design.** Add to `lib.sh`:

```sh
P_RECORD="crates/core crates/net crates/store crates/bigbrotr/src/collect migrations Cargo.toml Cargo.lock"
P_ROLES="crates/bigbrotr/src crates/census crates/jobs"
P_STACK="compose.yaml Dockerfile rust-toolchain.toml deploy"
P_LOAD="crates/replay tests/load"
P_SCHEMA="migrations crates/store/src/migrations"
FOLD_MARK=crates/store/tests/schema/chain-dump.txt
proof_same() {  # A B PATH...: no file of PATH changed from A to B, test folders of crates left out
  a=$1 b=$2; shift 2
  [ -z "$(git diff --name-only "$a" "$b" -- "$@" ':(exclude,glob)crates/*/tests/**' ':(exclude,glob)crates/*/benches/**' \
    ':(exclude,glob)crates/*/fuzz/**' ':(exclude,glob)crates/*/proptest-regressions/**')" ]
}
proof_counts() {  # C T PATH...: the proof of C counts for T (docs/EXIT.md#early-proofs)
  c=$1 t=$2; shift 2
  git merge-base --is-ancestor "$c" "$t" 2> /dev/null || return 1
  f=$(git log --diff-filter=A --format=%H "$t" -- "$FOLD_MARK" | tail -n 1)
  if [ -n "$f" ] && ! git merge-base --is-ancestor "$f" "$c"; then
    proof_same "$c" "$f^" "$@" && proof_same "$f" "$t" "$@"
  else proof_same "$c" "$t" "$@"; fi
}
run_proof() {  # RUN PATH...: RUN_COMMIT of RUN counts for the commit under test
  r=$1; shift; s=$(sha) || exit 1; rc=$(cat "$r/RUN_COMMIT" 2> /dev/null) || rc=""
  proof_counts "$rc" "$s" "$@" || acc_fail "RUN_COMMIT '$rc' does not count for $s (docs/EXIT.md#early-proofs): the proof runs again"
}
```

In each script, the row's paths from the table of `docs/EXIT.md#early-proofs`: `run_commit` → `run_proof` (run72h, run7d, estimate, audit, seeds, smallmem, nip85-change, import); the `ACC_BUILD_PATHS` diff → `proof_counts` (report pick of scale, density, multimonth, restore, disks); in `v1.0-run7d.sh` delete `IMAGE_PATHS` and its check; in `v1.0-freeze.sh` `proof_counts "$c" "$ref" migrations`; in `v1.0-seeds.sh` 172800 and "48 hours" for 2592000 and "30 days", plus `proof_counts "$(git log -1 --format=%H "$s" -- config/seeds.txt)" "$s" gates/seeds`.

**Acceptance**
- [ ] `grep -l -e IMAGE_PATHS -e 2592000 -e run_commit tests/acceptance/v1.0-*.sh tests/acceptance/v0.10-nip85-change.sh` prints nothing, and each of these scripts calls `run_proof` or `proof_counts` with the paths of its row
