Title: Owner: the held-out scripts judge each long proof by the paths of its row, with no final build
Type: Task
Labels: needs-owner
Milestone: v0.3

**Goal.** Each script of a long proof accepts a run or report of an older commit by the check of `docs/EXIT.md#early-proofs` with the paths of its row, and no script asks for the final build (the owner, 2026-12-20).

**Context.** Today the scripts judge a run or report by `ACC_BUILD_PATHS` or `ACC_RECORD_PATHS` of `tests/acceptance/lib.sh`, with no test folder left out: `run_commit`, `report()` (its pick), `newest()` and `same_code()` of `v1.0-freeze.sh`; `v1.0-run7d.sh` asks for the final build (`IMAGE_PATHS`), `v1.0-import.sh` for the commit under test. Stricter than the rule, never looser. `build` is what the `Dockerfile` copies (`config/` too: `crates/bigbrotr/build.rs`, `crates/net/build.rs`). Milestone v0.3: the first staging run (#run-72h) is judged in v0.3. The verdicts: #owner-proof-lib.

**Design.** Add to `lib.sh`:

```sh
P_BUILD="Cargo.toml Cargo.lock crates :(exclude)crates/replay migrations config"
P_STACK="compose.yaml Dockerfile rust-toolchain.toml deploy"
P_LOAD="crates/replay tests/load"
P_SCHEMA="migrations crates/store/src/migrations"
proof_same() {  # A B PATH...: no file of PATH changed from A to B, test folders of crates left out; a git error is a change
  a=$1 b=$2; shift 2
  d=$(git diff --name-only "$a" "$b" -- "$@" ':(exclude,glob)crates/*/tests/**' ':(exclude,glob)crates/*/benches/**' \
    ':(exclude,glob)crates/*/fuzz/**' ':(exclude,glob)crates/*/proptest-regressions/**') || return 1
  [ -z "$d" ]
}
proof_counts() {  # C T PATH...: the proof of C counts for T (docs/EXIT.md#early-proofs)
  echo "$1" | grep -qxE '[0-9a-f]{40}' && git merge-base --is-ancestor "$1" "$2" 2> /dev/null && proof_same "$@"
}
run_proof() {  # RUN PATH...: RUN_COMMIT of RUN counts for the commit under test
  r=$1; shift; s=$(sha) || exit 1; rc=$(cat "$r/RUN_COMMIT" 2> /dev/null) || rc=""
  proof_counts "$rc" "$s" "$@" || acc_fail "RUN_COMMIT '$rc' does not count for $s (docs/EXIT.md#early-proofs): the proof runs again"
}
```

`report()` picks by `proof_counts` with `$PROOF_PATHS` when a script sets it, else `ACC_BUILD_PATHS` (the stage scripts). In each script of `docs/EXIT.md#early-proofs`, the paths of its row (`$P_BUILD $P_STACK`, and so on): `run_commit` → `run_proof`; `PROOF_PATHS` before `report`; in `v1.0-freeze.sh` `newest()` and `same_code()` by `proof_counts` with the paths of the row they pick for; in `v1.0-run7d.sh` delete `IMAGE_PATHS` and its check.

**Acceptance**
- [ ] `grep -l -e IMAGE_PATHS -e ACC_BUILD_PATHS -e run_commit tests/acceptance/v1.0-*.sh tests/acceptance/v0.10-nip85-change.sh` prints nothing, and each script names the sets of its row
- [ ] `tests/acceptance/run --self-test` passes with cases of `proof_counts` on commits of `dev`: a commit of test folders only counts as none; a change of `crates/bigbrotr/Cargo.toml`, of `config/` or of the source counts; a commit that is not an ancestor, or not 40 hex digits, never counts; `proof_same` from an unknown commit is a change
