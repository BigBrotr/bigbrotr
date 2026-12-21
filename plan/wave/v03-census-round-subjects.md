Title: census: each rounds row holds the number of relays whose open check the round ran, not 0
Type: Bug
Labels: correctness
Milestone: v0.3
Lane: census

**Goal.** `rounds.subjects` says how many relays a round checked, so a reader of the record can tell a round that checked 1,800 relays from one that checked none.

**Context.** `docs/spec/data.md#census-tables` now defines the column (the plan of 2026-12-21, List L): the relays whose `open` check the round ran; a host or an address check is no subject. The census writes 0 in every row (`crates/census/src/cycle.rs:108`, `RoundRow { subjects: 0, .. }`), so the record holds a wrong value in each round from v0.3 on. Readers: `crates/store/src/census_reads.rs` (`subjects`). Found by the review of #657 (https://github.com/BigBrotr/bigbrotr/issues/657#issuecomment-7910458174). #2170 (census gaps, in flight) does not hold it.

**Design.** The round counts the relays whose `open` row it writes, and `push_round` takes that count. A round slice with no fresh connection (only `live` evidence of collect) has 0. Hostile, race and restricted cases: a relay checked twice in one round (a retry) counts once; a round that the canary marks `unknown` stores the count of the relays it checked, 0 when it checked none; a round with no relay in scope writes 0 and no error.

**Acceptance**
- [ ] `census::round_subjects` (real engines, replay relays): a round over 5 relays and 2 hosts stores `subjects` 5, equal to the test's own count of distinct `relay` of its `open` rows in `checks` (by SQL)
- [ ] `census::round_subjects_unknown`: a round whose canary fails stores the count of the relays whose `open` rows it wrote (by SQL), and a retry of one relay inside a round counts it once
- [ ] `census::round_subjects_empty`: a round with no relay in scope and a slice with only `live` evidence each store 0, with no error
