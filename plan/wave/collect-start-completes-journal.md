Title: The start of collect writes the journaled sightings of a cut epoch before it closes the open sessions, so one crash leaves doctor at 0
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: collect
Depends on: store-epoch-journal

**Goal.** One crash of collect between the `events` and `sightings` steps of an epoch does not leave `doctor` at exit 3: the next start writes the sightings of every stored body of that epoch, with no step for a person.

**Context.** #1405 (finding 2 of the `Dogfood:` comment on #528): after one kill, `doctor --json` showed `events_without_sighting: 2304` across restarts, exit 3. The answer: the `DECISIONS.md` row "The epoch journal"; docs/spec/collect.md#start-stop-crash, step 3.0; docs/spec/data.md#writer-stopped; docs/spec/code.md#crash-drill. `repair` is in `crates/bigbrotr/src/collect/mod.rs`; `Writer::complete_journal` comes from #store-epoch-journal.

**Design.** `repair` calls `writer.complete_journal()` first, at every start, before the cursor check and the close of the open sessions, and logs one line per epoch (its number, the sightings written, the bodies not found). Its doc comment says "deletes no row of the record". When `complete_journal` returns the error of a refused replace (the engine could not stop an insert), collect logs its table, never the id, and exits 1 before the rest of the repair. Cases: a restart at once after a kill; a stop inside the completion (the journal row stays, the next start writes the same keys); a cut epoch whose relays serve nothing again. Out of scope: `doctor` before the next start (#doctor-epoch-cut).

**Acceptance**
- [ ] `start::cut_epoch_completed_at_start` on the engines of compose.yaml, twice: an epoch stopped after its `events` step and before its `sightings` step (the writer held, the process killed), and a process killed while its `events` INSERT still runs on the server; each time the next start of collect, then `doctor --json`: no invariant fails, every body of that epoch has a sighting with the journaled `relay` and `first_seen` (by SQL), the journal is empty, and a body planted with no sighting and no journal row still counts in `events_without_sighting`.
- [ ] `start::repair_stopped_midway_runs_again` also stops the start inside the completion: the next start writes the same sightings and empties the journal.
- [ ] The start log has one line per completed epoch with its number, the sightings written and the bodies not found (asserted in `start::cut_epoch_completed_at_start`).
- [ ] `start::replace_refused_stops_the_start`: the test reads the token and holds the true `events` chain id with a query of another user, so the replace is refused at once: collect exits 1, the journal row stays, none of its sightings is written (by SQL), and the log names `events` and no token; after that query ended, the next start completes the epoch.
