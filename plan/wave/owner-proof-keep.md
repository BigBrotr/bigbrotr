Title: Owner: lib.sh keeps the verdict of a long-proof check only when the committed judge files judged
Type: Task
Labels: needs-owner
Milestone: v0.3
Depends on: owner-proof-lib

**Goal.** A kept verdict (`docs/EXIT.md#early-proofs`, "Verdicts") names the commit of the judge files that ran: a check from a checkout with a changed judge file fails and keeps none.

**Context.** `git rev-parse HEAD` does not see a file that is changed and not committed: a check from a checkout with an edited script kept `judge <HEAD>`, and a later close accepted that verdict, though the committed script never judged the run (the review of PR #1965). `git status` leaves ignored files out (`oracle/__pycache__/`).

**Design.** In `lib.sh`:

```sh
judge_now() {  # HEAD, when the script and the judge paths are as HEAD has them: no change, staged or not, no new file
  [ -f "tests/acceptance/$ACC_NAME.sh" ] && jd=$(git status --porcelain --untracked-files=all -- "tests/acceptance/$ACC_NAME.sh" $J_PATHS) \
    && [ -z "$jd" ] && git rev-parse --verify --quiet 'HEAD^{commit}'
}
J_HEAD=$(judge_now) || J_HEAD=""  # at the source of lib.sh: the judge that runs; empty: no verdict is kept
proof_keep() {  # RUN OUT REC: the check passed: the output, then the header
  [ -n "$J_HEAD" ] && [ "$(judge_now)" = "$J_HEAD" ] || acc_fail "no verdict kept: a judge file differs from HEAD (git status), or HEAD moved"
  rm -f "$1/verdict.$ACC_NAME"; t=$(mktemp "$1/.v.XXXXXX") && cp "$2" "$t" && mv "$t" "$1/verdict.$ACC_NAME.out" \
    && t=$(mktemp "$1/.v.XXXXXX") && printf 'commit %s\njudge %s\nrecord %s\n' "$(sha)" "$J_HEAD" "$3" > "$t" \
    && mv "$t" "$1/verdict.$ACC_NAME" || acc_fail "cannot keep the verdict in $1"
}
```

The check fails, so a close on a dirty checkout cannot pass. An edit that comes and goes inside one check is not seen. Outside the checkout `judge_now` fails: a script that changes folder calls `proof_keep` in a subshell at the checkout.

**Acceptance**
- [ ] `tests/acceptance/run --self-test` passes with cases in a scratch checkout: `proof_keep` fails and leaves no header with `lib.sh` changed and not committed, the script changed and staged, a new file in `oracle/` (also with `status.showUntrackedFiles=no`), a changed `data/families.tsv`, a tree dirty only at the source of `lib.sh`, a tree dirty only at the end, and a moved HEAD
- [ ] The same self-test: it keeps the verdict, with `judge` the HEAD, on a clean tree, with only `oracle/__pycache__/` present, and with another script changed; it fails in a run folder it cannot write and from outside the checkout
- [ ] The same self-test: six `proof_keep` at once into one folder leave one whole header
