Title: Owner: lib.sh keeps the verdict of a long-proof check in a header file of its own, and refuses an old, damaged or foreign one
Type: Task
Labels: needs-owner
Milestone: v0.3
Depends on: owner-proof-paths

**Goal.** `tests/acceptance/lib.sh` keeps and reads the verdict of a check of a live stack (`docs/EXIT.md#early-proofs`, "Verdicts"), and fails closed.

**Context.** The output of rows 1, 2 and 17 holds `commit of the run: <sha>`; a reader judges with `COMMIT=<RUN_COMMIT>` from a newer checkout (the review of PR #1965). The scripts: #owner-proof-verdict.

**Design.** In `lib.sh`:

```sh
J_PATHS="tests/acceptance/lib.sh tests/acceptance/oracle tests/acceptance/data"
R7=/work/staging/run7d
proof_clear() { rm -f "${1:?}"/verdict.*; }  # RUN: the start mode, before RUN_START
proof_ok() {  # RUN NAME PATH...: the verdict of NAME counts for the commit under test: print its record
  pv="$1/verdict.$2" pn=$2; shift 2; ps=$(sha) || exit 1
  { read -r k1 pc && read -r k2 pj && read -r k3 pk; } 2> /dev/null < "$pv" || return 1
  [ "$k1 $k2 $k3" = "commit judge record" ] && [ -n "$pk" ] && [ -s "$pv.out" ] && proof_counts "$pc" "$ps" "$@" \
    && proof_counts "$pj" "$(git rev-parse HEAD)" "tests/acceptance/$pn.sh" $J_PATHS && echo "$pk"
}
proof_kept() {  # RUN REC PATH...: of record REC if set: print the output, exit 0
  kr=$1 kv=$2; shift 2; kk=$(proof_ok "$kr" "$ACC_NAME" "$@") || return 0
  [ -z "$kv" ] || [ "$kk" = "$kv" ] || return 0
  cat "$kr/verdict.$ACC_NAME.out"; exit 0
}
proof_keep() {  # RUN OUT REC: the check passed: the output, then the header
  rm -f "$1/verdict.$ACC_NAME"; t=$(mktemp "$1/.v.XXXXXX") && cp "$2" "$t" && mv "$t" "$1/verdict.$ACC_NAME.out" \
    && t=$(mktemp "$1/.v.XXXXXX") && printf 'commit %s\njudge %s\nrecord %s\n' "$(sha)" "$(git rev-parse HEAD)" "$3" > "$t" \
    && mv "$t" "$1/verdict.$ACC_NAME" || acc_fail "cannot keep the verdict in $1"
}
proof_7d() {  # the record of the 7-day run whose verdict counts
  proof_ok "$R7" v1.0-run7d $P_BUILD $P_STACK || acc_fail "no 7-day verdict counts for $(sha)"
}
```

The judge is checked against the checkout that judges now (HEAD; at a close, T or after it). No verdict reads `RUN_START`, which a new staging build removes.

**Acceptance**
- [ ] `tests/acceptance/run --self-test` passes with cases on commits of `dev`: accepted with no stack up and an output line `commit of the run: <sha>`; accepted for a reader with `COMMIT` older than the judge; refused after a change of a path of its row, of its script, of `data/families.tsv`; accepted with `RUN_START` removed; refused after `proof_clear`, for another REC, with no, an empty, an unknown or a cut judge line; `proof_7d` fails after a change of row 2's paths
