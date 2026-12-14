Title: tools/longrun reserves the staging that the host-budget rule gives up to the v0.2 close, and says how a job declares its memory
Type: Task
Milestone: v0.1
Locks: process

**Goal.** `STAGING_KB` of `tools/longrun` is 9,437,184 KB, the staging reserve of the host-budget row up to the v0.2 close, and the docstring says how a job declares the memory it needs.

**Context.** `DECISIONS.md#code-and-process`, the host-budget row: the staging size of a stage is `need_bytes` of `config check` for its relay set × 1.25, rounded up to a whole GB (v0.1 `"8GB"`, v0.2 about `"9GB"`); `STAGING_KB` is the largest staging up to the next settle; a job declares `MEM_KB` + its `STACK_KB`, at most what the host has free beside one gate, the engines and `STAGING_KB`. Today `STAGING_KB` is 6,000,000 KB: the limits of staging at `"8GB"` sum to 7,081,544,784 B (6,915,571 KB: ClickHouse 3,628,560,138, collect and migrate 1,638,704,578 each, PostgreSQL 175,575,490), so the box "the memory limits sum to at most `STAGING_KB`" of #512 (PR #1228) fails. `tools/profile` reads `STAGING_KB` as its fallback without the staging file and in row 2 of `--check`; it does not change.

**Design.** `STAGING_KB = 9437184` (`"9GB"` as `tools/profile` reads `memory`: 9 × 1024² KB); its comment names the row and says that #longrun-staging-v03 sets it again for v0.3. The "Memory:" part of the docstring: a job declares the memory it needs; the limits of its own check (its check SQL, the engines of a study) may rise when that check needs them, with `STACK_KB` in step; the product limits of a path that the job measures do not (`docs/spec/config.md#shares`). The comment of `STACK_KB` says the same. Out of scope: `tools/profile` (the owner's), `gates/*/compose.yaml`, every `STACK_KB` value (#1242 keeps write-path at 15,500,000 KB).

**Acceptance**
- [ ] `grep -cE '^STAGING_KB = 9437184( |$)' tools/longrun` prints 1
- [ ] `tools/longrun --self-test` exits 0
- [ ] `tools/profile --check --offline` exits 0; the PR body has its row "largest long run + gate + engines + STAGING_KB" (53,534,878 of 66,632,828 KB when `STACK_KB` is as today)
- [ ] `grep -c 'declares the memory it needs' tools/longrun` and `grep -c 'product limits' tools/longrun` each print at least 1: the docstring names the declaration, the limits that may rise and the product limits that never do
