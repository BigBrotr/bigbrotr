Title: Store gives collect the registry, the probe fields, the wanted doors, the covered and refused windows and the bytes served of each relay
Type: Task
Labels: critical
Milestone: v0.2
Lane: store

**Goal.** The scheduler and `relay probe` read and write through `Store` every row the scheduler needs.

**Context.** #1379 less the job doors (#store-sync-jobs), plus the refused sessions, for #collect-scheduler-runs (`docs/spec/collect.md#relays`, `#class`, `#nip77`, `#sessions`):
- the registry;
- `relay_status`: the probe fields and `depth_limit`, read and written;
- `wanted`: the rows of a relay, the announcers of given ids, one failed attempt per id on every key of it (#collect-scheduler-rules);
- ClickHouse, per relay: the written windows of its closed `req` and `neg` sessions; its history sessions that ended `refused_age`, `refused_auth` or `refused_size`, with `status`, `method`, `t_to`, `started`, `ended` (the `refused` input of plan PR #1358); the `bytes` of its sessions that ended in 24 h;
- whether a collect holds `Store::collect_lock` (#app-relay-probe-writes).

The refused read leaves out a live recovery (no history session): its `req` row can end `refused_auth` (`net/src/actor.rs`, `closed`); only its `t_to`, `until` + 1, above its `started` second, marks it.

**Design.** `Store` methods in `crates/store/src/pg/mod.rs`, new SQL inline, as `relay_id` (`pg/rows/` is lane `store-schema`). The failed attempt, one transaction: `rows::wanted::attempt` on every key of the ids, then an inline delete by id of each id that left: a key added meanwhile leaves too. ClickHouse: one statement each on `sessions FINAL`, as the user `collect`.

**Acceptance**
- [ ] One call gives every relay of the registry with its id, URL, network and state, a relay in each state
- [ ] Probe fields: one call reads them for given relays; one writes them for one relay, clears `depth_limit` and keeps every other column (the row by SQL before and after); a relay with no row gets the row of `Tick::new` with them
- [ ] `wanted`: the rows of a relay, the announcers of given ids, one failed attempt per id: each key counts it; at 3 every key of the id leaves, also one added after the first attempt, and the id is returned; two concurrent attempts count 2
- [ ] `coverage::reads_sessions`: per relay, the written windows, the refused sessions and the bytes of the last 24 h equal the test's fold of the same rows; with `open`, empty-window and replaced rows, a `live` session, a `refused_auth` recovery `req` row, and one that ended 24 h and 1 s before the read
- [ ] Whether a collect holds the collect lock: false with none, true while another connection holds it, false after it ends
