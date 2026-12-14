Title: tools/longrun reserves the v0.3 staging that the host-budget rule gives, 18 GB
Type: Task
Milestone: v0.2
Locks: process
Depends on: longrun-staging-reserve

**Goal.** `STAGING_KB` of `tools/longrun` is 18,874,368 KB, the staging reserve of the host-budget row for v0.3, set before the v0.3 staging (#staging-v03) installs at that size.

**Context.** `DECISIONS.md#code-and-process`, the host-budget row: `STAGING_KB` is the largest staging that the rule (`need_bytes` × 1.25, rounded up to a whole GB) gives up to the next settle, and it is set again in v0.2 for v0.3. v0.3 staging runs every relay of the registry: about 10.9 GB of need at 3 M events a day and 14.1 GB at 10 M (`docs/spec/deploy.md#sizing`), so `"14GB"` to `"18GB"`. The reserve takes the upper end: 18 × 1024² KB, as `tools/profile` reads `memory`. Without it, row 2 of `tools/profile --check` counts 9,437,184 KB for a staging of up to 18 GB and reports 9.4 GB too much free room. #longrun-staging-reserve sets the v0.1 value and the declaration rule; this issue changes only the value and its comment.

**Design.** `STAGING_KB = 18874368`; its comment names the row, the v0.3 range and `deploy.md#sizing`. On this host (90% of RAM 66,632,828 KB; one gate 285,075; engines 11,812,619; a worker build 2,138,980): row 2 with today's largest long run (32,000,000) is 62,972,062 KB (3,660,766 free); the largest declaration that `--check` takes is 35,660,766 KB; without the staging file 16 worker builds fit (ceiling 12). A v0.3 staging above `"18GB"` is a finding line on #679, not a change in this issue. Out of scope: `tools/profile` (the owner's), every `STACK_KB` value.

**Acceptance**
- [ ] `grep -cE '^STAGING_KB = 18874368( |$)' tools/longrun` prints 1
- [ ] `tools/longrun --self-test` exits 0
- [ ] `tools/profile --check --offline` exits 0; the PR body has its row "largest long run + gate + engines + STAGING_KB" (62,972,062 of 66,632,828 KB when `STACK_KB` is as today)
