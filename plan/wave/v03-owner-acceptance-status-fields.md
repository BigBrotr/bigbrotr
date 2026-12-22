Title: Owner: the held-out scripts read the fields of bigbrotr.status/1 by their new names
Type: Task
Labels: needs-owner
Milestone: v0.3

**Goal.** The four scripts of `tests/acceptance/` that read `status --json` with `jq` read the names of the vocabulary.

**Context.** #v03-core-status-vocabulary renames fields of `bigbrotr.status/1` in place (`docs/spec/api.md#res-status`): `dedupe_hit_ratio`, `repeated_bodies_ratio` and `credit_ratio` end with `_share`, and `history_stop_bytes` is `history_guard_bytes`. On 2026-12-22 the scripts read them in `v0.2-run.sh` (lines 36, 77, 80 and 124 to 126), `v0.3-run.sh` (lines 41, 42, 47, 195, 197, 213, 322 and 332), `v1.0-run72h.sh` (line 114) and `v1.0-run7d.sh` (lines 63, 215, 217 and 368). Where a script reads a field with `// "null"` it does not stop on a missing name: it judges a missing value. `tests/acceptance/` is the owner's.

**Design.** One owner pull request, after the merge of that issue; until then these scripts fail or judge a missing value, and none runs in the build phase:

```
cd tests/acceptance
sed -i 's/\([^_a-z]\)dedupe_hit_ratio/\1dedupe_hit_share/g; s/\([^_a-z]\)repeated_bodies_ratio/\1repeated_bodies_share/g; s/\([^_a-z]\)credit_ratio/\1credit_share/g; s/history_stop_bytes/history_guard_bytes/g' v0.2-run.sh v0.3-run.sh v1.0-run72h.sh v1.0-run7d.sh
```

The pattern leaves a name that follows `_` or a letter as it is, because the metric `bb_store_governor_credit_ratio` keeps its name; these four scripts hold no metric with one of the words, and no other script takes the `sed`.

**Acceptance**
- [ ] `git grep -n -e "dedupe_hit_ratio" -e "repeated_bodies_ratio" -e "governor.credit_ratio" -e "history_stop_bytes" -- tests/acceptance/v0.2-run.sh tests/acceptance/v0.3-run.sh tests/acceptance/v1.0-run72h.sh tests/acceptance/v1.0-run7d.sh` finds nothing, and `sh -n` passes on each of the four
