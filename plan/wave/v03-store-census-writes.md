Title: The census writes the registry only on the session of its lock, a judgement never writes over a change that it did not judge, and one URL gives one row
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, store-schema
Depends on: v03-store-census-doors

**Goal.** The census's PostgreSQL writes follow `docs/spec/census.md#registry-writes`: a census that lost its lock commits nothing, no judgement overwrites a `relay block`, and two writers of one new URL give one row.

**Context.** Reviews of plan PRs #1724 and #1730: `relay_state::apply` writes blind; collect's tick writes `refused_since` from an older read; writers by URL (`Store::relay_id` too) check, then insert. `CensusLock`: PR #1724.

**Design.** Methods of `CensusLock`, each one transaction on its session:
- `judge(&[Judged])`, in relay id order: `relay_state::apply` with `AND state = $s AND health = $h` in its `UPDATE` (and `recheck_at` for a new `dormant`); 0 rows: `Stale`, no log row. `recheck(relay, at)`: `recheck_at` of a row still `dormant`.
- `refused_since(relay, Option<at>)`: its own statement; the column leaves `Tick` and `TICK`. `pause_403(host, at)`: 86,400 s on every row of the host, as `pause_host`. `end_403(host, at)`: ends that pause.
- `validated(url, at, Validation)`: `Failed(candidate::Attempt)` writes the attempt; `Refused(until)`: `next_attempt_at` = until; `Passed`: the `waiting` row goes, the host if new, the relay (`active`, `unknown`, `norm_version` 1, discovery columns) and its `validated` log row come. With a relay of the URL: only the candidate goes. `seed(candidates, release)`: new URLs and the `job` row `discover:seed`, once per release.

The URL lock: every writer by URL (these, the user transitions, `Store::relay_id`) first takes `pg_advisory_xact_lock` on a hash of the canonical URL (two-key form). New SQL in `pg::rows`; no new `store::Error` variant. The log copies: #v03-store-census-log-copies.

**Acceptance**
- [ ] `census_writes::lost_lock_commits_nothing`: after `pg_terminate_backend` of the lock's pid, `judge`, `refused_since` and `validated` fail and every row stays; a backend killed between the statements of each transaction leaves the state before it
- [ ] `census_writes::block_wins`: the test's own block commits between the census's read and `judge`: `Stale`, the row stays `blocked`, and each `from_state` of the log is the state before its row
- [ ] `census_writes::refused_since_survives_the_tick`: collect ticks from a row read before the census's write keep `refused_since`; after `pause_403` then `end_403` no pause is in force, and a later `pause_host` pause stays
- [ ] `census_writes::candidate_enters_once`: `Passed` gives one relay with the candidate's discovery columns, no candidate, one `validated` log row; `Refused(until)` sets `next_attempt_at` = until; a pass of a URL that `Store::relay_id` made a relay meanwhile only deletes the candidate; a second `seed` of one release inserts nothing
- [ ] `census_writes::one_row_per_url`: a `seed` and a `Store::relay_id` of one new URL at once give one row
