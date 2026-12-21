Title: Run: a full audit round and the completeness against the v0l dumps, on the record of the 7-day run as soon as it ends, pass EXIT v1.0 row 15
Type: Task
Milestone: v1.0
Locks: staging
Depends on: run-7d, #759

Replaces: #945

**Goal.** On the record of the 7-day run, as soon as that run ends, a full audit round over all NIP-77 relays ended in less than 7 days, less than 1% of the ids of the v0l JSONL dumps of those days is missing from the record, and `v1.0-audit.sh` passes (`docs/EXIT.md#v1.0` row 15).

**Context.** `docs/EXIT.md#v1.0` row 15 holds the pass values (the audit round under 7 days; completeness against the v0l dumps of the days of row 2, under 1%, start value; the `gone` rows and retention facts per sighting measured and written; reported: the size and the day-step time of `relay_removal_month`). `docs/spec/collect.md#audit` (its `Open:` line: without the v0l dumps the check uses the held-out oracle of `docs/spec/collect.md#sessions` on a larger relay sample). `docs/spec/statistics.md#relay-removal-month`. The harness `gates/v0l` (#759). The record: #run-7d, whose build has the audit code (#755, #744). `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the result counts at v1.0 while no file of its paths (build, stack, `gates/v0l/`) changed since the commit of the 7-day run and that run is the run of row 2 that counts (the same `RUN_START`, "Verdicts"); else it runs again on the record of a newer 7-day run. Lock `staging`: the record stays on the stack until this check ends (#staging-lock).

**Design.** After the 7-day run: read the audit sessions of the run (`sessions` with the audit method, from `RUN_START`) for the round's start and end over every `active` NIP-77 relay; `gates/v0l` with the dumps of each day of the run, counting ids missing from `events` (the kind and day filters of the dumps on both sides); the `transitions` and `retention` rows per sighting of the run; `relay_removal_month` size from `system.parts` and its day-step time from the job log. Judge with `COMMIT=<RUN_COMMIT of the 7-day run>`. Out of scope: fixes (a `correctness` issue each).

**Acceptance**
- [ ] `COMMIT=<RUN_COMMIT> sh tests/acceptance/v1.0-audit.sh` exits 0 and keeps its verdict: `docs/EXIT.md#v1.0` row 15 (Audit round)
- [ ] `gates/v0l` prints, per day of the run, the dump ids, the ids missing from the record and their share
- [ ] A comment whose first line is `Proof: v1.0 row 15: ok commit=<RUN_COMMIT> judge=<judge>` gives the round time, the missing share, the `gone` rows and retention facts per sighting, and the size and day-step time of `relay_removal_month`
