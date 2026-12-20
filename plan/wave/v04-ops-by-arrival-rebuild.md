Title: maintain rebuild by_arrival gives each row the last epoch of its insert day
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-ops
Depends on: v04-store-by-arrival-step, #1831

**Goal.** The locator rebuild of `store::ops::rebuild` knows `by_arrival` and keys each row with the last epoch of its insert day, so that `maintain rebuild by_arrival` restores the arrival walk after a loss.

**Context.** `docs/spec/data.md#locators` (`by_arrival`: a rebuild keys each row with the last epoch of its insert day), `docs/spec/statistics.md#rebuild` ("Locators": steps 1, 3, 4 and 7 on the table after a `TRUNCATE`, one month at a time, no `ins` limit), `docs/spec/cli.md#rebuild`. `ops::rebuild::locator(name)` gives the names that `maintain rebuild <locator>` takes (#1831 wires it in the binary, so a new name needs no app change). The chain step: #v04-store-by-arrival-step. `by_arrival` is synced and inside the acknowledgement, so the repair after an unclean stop marks no day of it (`docs/spec/data.md#unclean-stop`: "the locators other than `by_arrival` are not synced").

**Design.** `by_arrival` in the locator list of `ops::rebuild`: per `created_at` month, one `INSERT ... SELECT` from `events` that takes for each row the newest epoch of the `batch` rows with its `ins`, read from PostgreSQL once per run. The job lock `rebuild:by_arrival`, the governor between months. Out of scope: the repair marks, the arrival walk (#685).

**Acceptance**
- [ ] `locator::by_arrival_rebuild_epochs`: after 3 insert days of collect, `TRUNCATE by_arrival` and `maintain rebuild by_arrival`, each row has the last epoch of its insert day, and the ids equal those of `events` (the test's own SQL)
- [ ] `locator::by_arrival_rebuild_restart` (fault injection): a rebuild killed after its first month, then run again, gives the same rows as one clean rebuild
- [ ] `maintain rebuild by_arrival` prints one progress line per month and the last line of `docs/spec/cli.md#rebuild`, and a second runner while the job lock is held exits non-zero and changes nothing
