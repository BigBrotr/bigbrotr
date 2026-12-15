Title: Store gives collect the registry, the probe fields, the wanted doors, the covered and refused windows and the bytes served of each relay
Type: Task
Labels: critical
Milestone: v0.2
Lane: store

**Goal.** The scheduler and `relay probe` read and write through `Store` every row the scheduler needs.

**Context.** #1379 less the job doors (#store-sync-jobs), plus the refused sessions. `Store::postgres` is `pub(crate)`. What #collect-scheduler-runs needs (`docs/spec/collect.md#relays`, `#class`, `#nip77`, `#sessions`):
- the registry;
- `relay_status`: the probe fields and `depth_limit`; a probe result written;
- `wanted`: the rows of a relay after a restart, the relays that announced given ids, one failed attempt per id, on every key of it (#collect-scheduler-rules: else a sole announcer never reaches 3);
- ClickHouse, per relay: the written windows of its closed `req` and `neg` sessions; each history session that ended `refused_age`, `refused_auth` or `refused_size`, with `status`, `method`, `t_to`, `started` and `ended` (a refused row has `t_from = t_to`; the `refused` input of plan PR #1358); the `bytes` of its sessions that ended in 24 h.

#app-relay-probe-writes: whether a collect holds `Store::collect_lock`.

**Design.** `Store` methods in `crates/store/src/pg/mod.rs`, new SQL inline there as in `relay_id` (`pg/rows/` is lane `store-schema`). The failed attempt, one transaction: `rows::wanted::attempt` on every key of the ids, then `rows::wanted::delete_in` on the other keys of each id that left. A read module: one statement each on `sessions FINAL` as the user `collect`. Out of scope: the callers.

**Acceptance**
- [ ] One call gives every relay of the registry with its id, URL, network and state, a relay in each state
- [ ] Probe fields: one call reads them for given relays; one call writes them for one relay, clears `depth_limit` and keeps every other column (the whole row by SQL before and after); a relay with no row gets the row of `Tick::new` with them
- [ ] `wanted` as `Store` calls: the rows of a relay, the announcers of given ids, one failed attempt per id: each key counts it; at 3 every key of the id leaves, also one added after the first attempt, and the id is returned; two concurrent attempts count 2
- [ ] `coverage::reads_sessions`: per relay, the written windows, the refused sessions and the bytes of the last 24 h equal a fold of the same rows in the test; with `open`, empty-window and replaced rows, a `live` session, and one that ended 24 h and 1 s before the read
- [ ] Whether a collect holds the collect lock: false with none, true while another connection holds it, false after that connection ends
