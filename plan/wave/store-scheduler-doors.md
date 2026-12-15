Title: Store gives collect the registry, the probe fields, the wanted doors, the covered and refused windows and the bytes served of each relay
Type: Task
Labels: critical
Milestone: v0.2
Lane: store

**Goal.** collect's scheduler and `relay probe` read and write through `Store` every row the scheduler needs.

**Context.** The work of #1379, less the job doors (#store-sync-jobs), plus the refused sessions. `Store::postgres` is `pub(crate)`: collect cannot call `crates/store/src/pg/rows/` (as #1359). What #collect-scheduler-runs needs (`docs/spec/collect.md#relays`, `#class`, `#scheduler`, `#nip77`, `#sessions`):
- the registry, every 30 s;
- `relay_status`: `class`, `probed_at`, `page`, `depth_limit`, `auth_required`, `broad_filters_refused`; a probe result written, which clears `depth_limit`;
- `wanted`: the rows of a relay after a restart, the relays that announced given ids, one failed attempt (`rows::wanted::attempt`);
- ClickHouse, per relay: the written windows of its closed `req` and `neg` sessions (`plan::Relay.covered`); each of its history sessions that ended `refused_age`, `refused_auth` or `refused_size`, with `status`, `method`, `t_to`, `started` and `ended` (a refused row has `t_from = t_to`; the floor of #collect-scheduler-rules and the `refused` input of plan PR #1358); the `bytes` of its sessions that ended in the last 24 h (rule 3).

#app-relay-probe-writes needs to know whether a collect holds the collect lock (`Store::collect_lock`).

**Design.** `Store` methods in `crates/store/src/pg/mod.rs` on the row functions; a read module for the ClickHouse reads, each one statement on `sessions FINAL` as the user `collect`. Out of scope: the job doors (#store-sync-jobs); the callers.

**Acceptance**
- [ ] One call gives every relay of the registry with its id, URL, network and state; a test with a relay in each state
- [ ] Probe fields: one call reads them for given relays; one call writes them for one relay, clears `depth_limit` and keeps every other column (the whole row by SQL before and after), and a relay with no row gets the row of `Tick::new` with them; tests on the real PostgreSQL
- [ ] `wanted` as `Store` calls: the rows of a relay, the announcers of given ids, one failed attempt per key (a key at 3 leaves and is returned); two concurrent attempts on one key count 2
- [ ] `coverage::reads_sessions`: per relay, the written windows, the refused sessions and the bytes of the last 24 h equal a fold of the same rows in the test; with `open`, closed, empty-window and replaced rows (`FINAL`), a `live` session, and a session that ended 24 h and 1 s before the read
- [ ] One call tells whether a collect holds the collect lock: false with none, true while another connection holds `collect_lock`, false after that connection ends
