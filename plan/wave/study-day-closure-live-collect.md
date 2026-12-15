Title: Study: when a collect that lives without its lock session counts as stopped for the day closure
Type: Task
Milestone: v0.3

**Goal.** One `DECISIONS.md` row says what keeps insert day d open while a collect process lives and no session holds its lock: the day closure of #621 takes a free lock as a stopped writer.

**Context.** Found beside PR #1454. Since #1431 the lock of a live collect is free from the end of its PostgreSQL session until the next request of the writer, which takes it again (docs/spec/collect.md#role; `Connection::open` in `crates/store/src/pg/mod.rs`). docs/spec/statistics.md#day-job closes day d when the lock is free. The sequence, read in the code and not reproduced: PostgreSQL is down across midnight; collect holds an epoch that it sealed on day d and has not acknowledged; PostgreSQL returns; `maintain` reads the lock before the retry of the writer takes it; no insert with a chain id runs and no `epoch_journal` row exists (an epoch with no body, or a journal write that failed); day d closes; the retry then writes rows with `ins = d`. The `invariant_day` rows of d and, from v0.4, its statistics miss them. The journal rule and the chain ids (docs/spec/data.md#writer-stopped) do not cover this state. `doctor` at v0.2 is not harmed: a journal row covers the bodies, and its next run is right.

**Design.** Read the code first: the retry wait of the writer after a PostgreSQL error, the `ins` of an epoch that is sent again, and what of an epoch can be in ClickHouse with no journal row. Measure on the engines of compose.yaml: the time from the return of PostgreSQL to the lock taken again (20 runs). Options:
- A: nothing: a stated limit with the measured window.
- B: a fence. The closure writes a closed-day mark in the PostgreSQL transaction in which it finds the lock free; a writer that takes the lock again reads the mark and exits 1 when its epoch has `ins` at or below it.
- C: a free lock closes day d only after a clean stop, which leaves a sign in PostgreSQL; after an unclean stop, d waits for the next start.

**Acceptance**
- [ ] A comment of at most one page (the options table with the measured window) and a draft PR "Plan decision: a live collect without its lock and the day closure" with the `DECISIONS.md` row and, for B or C, the issue file of its lane with `Depends on: #621`.
