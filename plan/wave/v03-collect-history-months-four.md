Title: History keeps at most 4 months open at once, 6 hot months with the current and the previous month
Type: Feature
Labels: critical
Milestone: v0.3
Lane: collect

**Goal.** A slow relay holds fewer others at a month boundary: history opens up to 4 months at once, not 2, and the chain, the parts and the dedupe map hold with 6 hot months.

**Context.** `docs/spec/collect.md#scheduler` rule 2 (at most 6 hot months: the current, the previous and at most 4 of history; at a month change 5 can hold windows and only the newest 4 get sessions) and the `DECISIONS.md` row "At most 4 months of history are open at once": with one walk per endpoint the history simulation of 2026-12-21 gives 25 to 43 days with 2 months and 20 to 33 with 4 (network size, 5 MB/s); a walk-alone rule gave no gain. `docs/spec/flow.md#epoch` ("Hot and cold months": each hot month adds parts to every epoch), `docs/spec/config.md` (row "Hot months"). Today `HISTORY_MONTHS = 2` in `crates/bigbrotr/src/collect/scheduler/plan.rs`. The owner's method of 2026-12-21: features first, the parts check with 6 hot months in the harden phase.

**Design.** `HISTORY_MONTHS = 4`; the tests of rule 2 state the new value. Hostile, race and restricted cases: one slow relay that keeps a month open (the other relays go on in the other three); a month change with 5 history months open (no session in the fifth); the open windows of the dedupe map at `memory = "6GB"` (the pool floor of `docs/spec/flow.md#permits`). Out of scope: a rule that lets a relay walk a month alone.

**Acceptance**
- [ ] `plan::history_months_four` (pure, a moving clock across a month change): at most 6 hot months at any step; with 5 history months open only the newest 4 get new sessions, and the fifth closes when its sessions end
- [ ] `plan::partition_windows` passes with the new value
- [ ] `history::four_months_open` (replay, real engines): a relay with history in 5 months below the previous month gets history `sessions` rows in the newest 4 at once, and in the fifth only after one of them closed

Harden-phase boxes: on #658 (build first, 2026-12-21).
