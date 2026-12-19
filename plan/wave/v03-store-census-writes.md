Title: The census writes its judgement only on the session of its lock, and a judgement never writes over a change that it did not judge
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, store-schema
Depends on: v03-store-census-doors

**Goal.** The census's judgement writes follow `docs/spec/census.md#registry-writes`: a census that lost its lock commits nothing, and no judgement overwrites a `relay block`.

**Context.** Reviews of plan PRs #1724 and #1730: `relay_state::apply` writes blind; collect's tick writes `refused_since` from an older read. `CensusLock`: PR #1724.

**Design.** Methods of `CensusLock`, each one transaction on its session:
- `judge(&[Judged])`, in relay id order: `relay_state::apply` with `AND state = $s AND health = $h` in its `UPDATE` (and `recheck_at` for a new `dormant`); 0 rows: `Stale`, no log row. `recheck(relay, at)`: `recheck_at` of a row still `dormant`.
- `refused_since(relay, Option<at>)`: its own statement; the column leaves `Tick` and `TICK`. `pause_403(host, at)`: 86,400 s on every row of the host, as `pause_host`. `end_403(host, at)`: ends that pause.

New SQL in `pg::rows`; no new `store::Error` variant. Out of scope: the entry of a URL (`validated`, `seed`, the URL lock: #v03-store-url-lock); the log copies (#v03-store-census-log-copies).

**Acceptance**
- [ ] `census_writes::lost_lock_commits_nothing`: after `pg_terminate_backend` of the lock's pid, `judge` and `refused_since` fail and every row stays; a backend killed between the statements of each transaction leaves the state before it
- [ ] `census_writes::block_wins`: the test's own block commits between the census's read and `judge`: `Stale`, the row stays `blocked`, and each `from_state` of the log is the state before its row
- [ ] `census_writes::refused_since_survives_the_tick`: collect ticks from a row read before the census's write keep `refused_since`; after `pause_403` then `end_403` no pause is in force, and a later `pause_host` pause stays
