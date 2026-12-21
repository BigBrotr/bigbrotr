Title: Owner: the held-out scripts judge each long proof by the paths of its row, with no final build
Type: Task
Labels: needs-owner
Milestone: v0.3

**Goal.** Each script of a long proof accepts a run or report of an older commit by the check of `docs/EXIT.md#early-proofs` with the paths of its row, and none asks for the final build.

**Context.** The scripts judge by `ACC_BUILD_PATHS` or `ACC_RECORD_PATHS` of `tests/acceptance/lib.sh`, test folders included, and `v1.0-run7d.sh` asks for the final build (`IMAGE_PATHS`). In one `git diff` the exclude of build hid `crates/replay/` from load (the review of PR #1965).

**Design.** In `lib.sh`:

```sh
proof_set() {  # WORD T: the paths of the set, or a path of T
  case $1 in
    build) echo "Cargo.toml Cargo.lock crates :(exclude)crates/replay migrations config" ;;
    stack) echo "compose.yaml Dockerfile rust-toolchain.toml deploy" ;;
    load) echo "crates/replay tests/load" ;;
    schema) echo "migrations crates/store/src/migrations" ;;
    "") return 1 ;;
    *) git cat-file -e "$2:${1%/}" 2> /dev/null && echo "$1" ;;
  esac
}
proof_same() {  # A B WORD...: one git diff per WORD prints nothing
  pa=$1 pb=$2; shift 2; [ $# -gt 0 ] || return 1
  for pw in "$@"; do
    pl=$(proof_set "$pw" "$pb") && pd=$(git diff --name-only "$pa" "$pb" -- $pl ':(exclude,glob)crates/*/tests/**' \
      ':(exclude,glob)crates/*/benches/**' ':(exclude,glob)crates/*/fuzz/**' ':(exclude,glob)crates/*/proptest-regressions/**') \
      && [ -z "$pd" ] || return 1
  done
}
proof_counts() {  # C T WORD...
  echo "$1" | grep -qxE '[0-9a-f]{40}' && git merge-base --is-ancestor "$1" "$2" 2> /dev/null && proof_same "$@"
}
```

A git error, no word, and a word that is no set or path of T are a change. New: `run_proof RUN WORD...`, `proof_counts` from `RUN_COMMIT` to the commit under test, else fail; `run_commit` stays for the stage runs. `report()` picks by `proof_counts` with the words of `$PROOF_SETS` when a script sets it; else as today. Each script of `docs/EXIT.md#early-proofs` uses the words of its row, also `newest()` and `same_code()`; `v1.0-run7d.sh` loses `IMAGE_PATHS`.

**Acceptance**
- [ ] `grep -l -e IMAGE_PATHS -e ACC_BUILD_PATHS -e run_commit tests/acceptance/v1.0-*.sh tests/acceptance/v0.10-nip85-change.sh` prints nothing, and each script names the words of its row
- [ ] `tests/acceptance/run --self-test` passes with cases of `proof_counts` on commits of `dev`: test folders only count as none; `crates/bigbrotr/Cargo.toml`, `config/` and the source count; no ancestor and a short commit never count; an unknown commit, no word, `buid` and `"build stack"` are a change; the caller's `a`, `b`, `d`, `w` keep their values
- [ ] The same self-test, from `1ecb9686^` to `1ecb9686` (`crates/replay/src/`): a change for `build stack load`, `load build stack` and `build stack crates/replay`; none for `build stack`
