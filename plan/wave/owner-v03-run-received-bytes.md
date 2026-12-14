Title: Owner: the v0.3 run script scrapes the counter bb_net_received_bytes_total
Type: Task
Labels: needs-owner
Milestone: v0.3

**Goal.** `tests/acceptance/v0.3-run.sh` reads the history and audit bytes of collect from the counter that `docs/spec/flow.md#metrics` names, `bb_net_received_bytes_total{method}`.

**Context.** Plan PR #1299 renamed the counter `bb_net_bytes_received_total` to `bb_net_received_bytes_total`: by the name rule of `docs/spec/code.md#metrics` (`DECISIONS.md`, the row of metric names) a counter of bytes ends with its unit, then `_total`. No code registered the old name, and no open issue named it. The script names the old name on two lines. `metric()` matches the name exactly and prints `x` when no sample has it, so once collect registers the new name, the old name makes the history check of `docs/EXIT.md#v0.3` row 1 fail, never pass. The file is `PROTECTED` (`tools/profile`): the owner's.

**Design.** Two lines change, nothing else.
- Line 57, from `#   is left: the history and audit bytes of collect in it (counter bb_net_bytes_received_total, every method but`
  to `#   is left: the history and audit bytes of collect in it (counter bb_net_received_bytes_total, every method but`
- Line 129, from `history_bytes() { metric collect 9464 bb_net_bytes_received_total 'method="live'; }`
  to `history_bytes() { metric collect 9464 bb_net_received_bytes_total 'method="live'; }`

Steps: `sed -i 's/bb_net_bytes_received_total/bb_net_received_bytes_total/' tests/acceptance/v0.3-run.sh` on a branch from `origin/dev`, `bash -n tests/acceptance/v0.3-run.sh`, the PR, the merge by the owner.

**Acceptance**
- [ ] `git show origin/dev:tests/acceptance/v0.3-run.sh | grep -c bb_net_received_bytes_total` prints `2`, and `git grep bb_net_bytes_received origin/dev -- tests/acceptance` prints nothing
