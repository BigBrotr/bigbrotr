Title: Study: how a live gap above the relay's page is asked again
Type: Task
Milestone: v0.2
Depends on: #1258

**Goal.** One `DECISIONS.md` row says how collect asks again the part of a live gap that the recovery did not get because the relay's answer stopped at its page, before the v0.2 close settles the meaning of `sessions`.

**Context.** `docs/spec/collect.md#live` ("The session of a recovery", "Limits at v0.1", its `Open:` line): the recovery is one `REQ` with no `limit`; strfry ends an answer at 500 events, and the rest of the gap is `unknown`. From v0.3 the 48 h revisits (`#scheduler`) walk a gap younger than 48 h; an older gap has no request. The real data: the recovery sessions (`method = 'req'`, `t_from = t_to`) of the staging runs (#1258), with `found` and the asked window in `filter`.

**Design.** Measure on the staging record, read only: recoveries per relay and day, the share whose `found` reaches the relay's page, and the span and age of those gaps. Depth: `scale` medium. Options:
- A: nothing more; the history walk of the relay reaches the span when its `created_at` window comes.
- B: a recovery whose answer reaches the page continues as a paged walk of its window (`docs/spec/collect.md#req-walk`), with its spot checks, and its row claims what it walked.
- C: collect queues the asked window as a history window of the scheduler.

Out of scope: the kept start of a gap at a stop (#collect-gap-start-kept).

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: how a live gap above the relay's page is asked again" with the `DECISIONS.md` row
