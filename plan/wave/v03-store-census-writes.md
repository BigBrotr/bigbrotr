Title: The census writes the registry only on the session of its lock, and a judgement never writes over a change that it did not judge
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, store-schema
Depends on: v03-store-census-doors

**Goal.** Each PostgreSQL write of the census (#v03-census-validation, #v03-census-judge, #v03-census-refusals) follows `docs/spec/census.md#registry-writes`: a census that lost its lock commits nothing, and no judgement overwrites a `relay block`.

**Context.** Plan PR #1724, review ("The open risk"): `relay_state::apply` and `candidate::*` take a `GenericClient`; `apply` writes blind, losing a block made between the census's read and write; collect's tick writes `refused_since` from an older read. `CensusLock`: PR #1724.

**Design.** Methods of `CensusLock`, each one transaction on its session:
- `judge(&[Judged]) -> Vec<Judgement>`: per change, lock the `relay` row (`FOR UPDATE`); if it still holds the judged-from state and health, `relay_state::apply` (with `recheck_at` for a new `dormant`), else `Stale`. `recheck(relay, at)`: `recheck_at` of a row still `dormant`.
- `refused_since(relay, Option<at>)`: its own statement; the column leaves `Tick` and `TICK`. `pause_403(host, at)`: 86,400 s on every row of the host, as `pause_host` writes. `end_403(host, at)`: ends that pause.
- `validated(url, at, Validation)`: `Failed(candidate::Attempt)` writes the attempt; `Passed` deletes the `waiting` row, inserts the host if new, the relay (`active`, `unknown`, `norm_version` 1, discovery columns) and the `validated` log row; no `waiting` row, or `Refused`: nothing. `seed(candidates, release)`: new URLs and the `job` row `discover:seed`, once per release.

Each returns the rows that the census epoch copies; `copy_missing(since)`, at each census start: the `relay_state_log` rows that ClickHouse lacks. New SQL goes into `pg::rows`. No new `store::Error` variant. Out of scope: reads, user transitions, the rules.

**Acceptance**
- [ ] `census_writes::lost_lock_commits_nothing`: after `pg_terminate_backend` of the lock's pid, `judge`, `refused_since` and `validated` fail and every row stays; a backend killed between the statements of each transaction leaves the state before it; after a stop between a commit and its epoch, `copy_missing` gives ClickHouse each row once
- [ ] `census_writes::block_wins`: the test's own block holds the row lock while `judge` waits (seen in `pg_locks`); after its commit `judge` gives `Stale`, the row stays `blocked`, and each `from_state` of the log is the state before its row
- [ ] `census_writes::refused_since_survives_the_tick`: collect ticks from a row read before the census's write keep `refused_since`; after `pause_403` then `end_403` no pause is in force, and a later `pause_host` pause stays
- [ ] `census_writes::candidate_enters_once`: `Passed` gives one relay with the candidate's discovery columns, no candidate, one `validated` log row and copies equal to the PostgreSQL rows; two passes of one URL at once give one relay; a second `seed` of one release inserts nothing, a new one only new URLs
