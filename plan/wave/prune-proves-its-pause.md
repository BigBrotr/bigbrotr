Title: A prune whose pause session ended never writes done, so collect never keeps a map that it loaded in the middle of a prune that ended done
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: store-ops
Depends on: prune-pauses-collect

**Goal.** A prune that lost the session of `prune_pause` (a PostgreSQL restart, a terminated backend) exits 1 with its row `running`; the next prune or start of maintain finishes it inside a new pause.

**Context.** The plan review of PR #1503 (head 877614c), must-fix 1; the `DECISIONS.md` row of the pause. Spec: docs/spec/collect.md#prune-pause (step 4), docs/spec/data.md#postgresql ("Prune pause"), docs/spec/data.md#prune-restart. Code: the pause and the step runner of #prune-pauses-collect in `crates/store/src/ops/prune.rs`.

**Design.** The pause is on a client of its own that is never opened again. After the delete of the end and before the row `done`, the step runner frees it with `pg_advisory_unlock` on that client. Only the answer true goes on to `done`. False or a session error returns an error of `store` that exists (exit 1), and the row stays `running` at step 3. `finish_running` takes the same path. No watcher and no check before a step: the unlock proves the session from its take on. Testkit: a form of `before` that awaits the caller's future once a named step is logged. Spec change: docs/spec/data.md#prune-restart (the end frees `prune_pause` before `done`). Out of scope: the session of the lock `prune` (PR #1493); collect (#collect-pauses-for-prune).

**Acceptance**
- [ ] `prune::pause_session_lost` (hostile): the test ends the backend of `prune_pause` (`pg_terminate_backend`) once step 2 is logged. A test writer then takes the collect lock and commits a copy of E (2024-11) that a new real `Map` and `dedupe::fallback` judge `Known`. The prune runs step 3 and the end, exits 1, and its row is `running`, never `done`; a second copy of E is a sighting with no body, and `doctor` exits 0 with the warning. The writer frees the lock: `finish_running` ends `done`, `sightings_without_event` is 0, a copy of E judged by a map loaded afterwards stores its body, and `doctor` exits 0.
- [ ] `prune::pause_lost_in_the_wait` (race): a holder keeps the collect lock; the backend of `prune_pause` ends during the wait; the holder frees the lock: the steps run, the prune exits 1, the row is `running`.
- [ ] `prune::finish_loses_its_pause` (fault injection): a `running` row at step 2; the backend of the pause of `finish_running` ends once step 3 is logged: it returns the error and the row stays `running`; the next `finish_running` ends `done`.
- [ ] Restricted: `pg_advisory_unlock` of the key from another session answers false; `pause_held` stays true and the prune ends `done`. No new grant.
