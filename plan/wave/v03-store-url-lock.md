Title: One URL has one row: each writer takes the lock of its URL before it reads, a candidate enters the registry once, and a listed URL takes the place of its candidate
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, store-schema
Depends on: v03-store-census-doors

**Goal.** A URL has one row, in `relay` or `candidate`, in each order of its writers, and a census that lost its lock enters no candidate (`docs/spec/census.md#registry-writes`).

**Context.** The review of plan PR #1730: writers by URL check, then insert; `Store::relay_id` never reads `candidate`, so a seed of X, then a listed X, leaves two rows. Its `postgres_run` shares one `&Client` among tasks (`pg::Shared`): no transaction may use it. `CensusLock`: PR #1724.

**Design.** The URL lock: `pg_advisory_xact_lock` on a hash of the canonical URL (two-key form), in a statement of its own before the first read: a statement that locks and reads has a snapshot older than its lock. Only `seed` holds two at once; a second such writer could deadlock with it.

Methods of `CensusLock`, each one transaction on its session:
- `validated(url, at, Validation)`: `Failed(candidate::Attempt)` writes the attempt; `Refused(until)`: `next_attempt_at` = until; `Passed`: the `waiting` row goes, the host if new, the relay (`active`, `unknown`, `norm_version` 1, discovery columns) and its `validated` log row come; with no `waiting` row, nothing.
- `seed(candidates, release)`, once per release: new URLs, 1,000 a transaction (the lock table holds 6,400 locks by default), the `job` row `discover:seed` in the last.

`Store::relay_id`: one transaction on `pg_tx`, as `fetch_failed`: the lock; then the relay's id, or the host if new and the relay; a candidate of the URL, `expired` too, goes and gives the relay its discovery columns, as `relay_block`.

New SQL in `pg::rows`; no new `store::Error` variant. Out of scope: #v03-store-user-transitions.

**Acceptance**
- [ ] `url_lock::candidate_enters_once`: `Passed` gives one relay with the candidate's discovery columns, no candidate, one `validated` log row; `Refused(until)` sets `next_attempt_at` = until; a pass of a URL whose candidate `Store::relay_id` took meanwhile writes nothing; a second `seed` of one release inserts nothing
- [ ] `url_lock::one_row_per_url`: a `seed` and a `Store::relay_id` of one new URL give one row in each of three runs: at once, the `seed` first, the `relay_id` first; the `seed` first leaves the relay, with the candidate's discovery columns
- [ ] `url_lock::seed_in_parts`: a `seed` of 2,500 URLs killed after its first transaction, then run again on a new lock, gives each URL once and one `job` row
- [ ] `url_lock::lost_lock_and_kills`: after `pg_terminate_backend` of the lock's pid, `validated` and `seed` fail and every row stays; a backend killed between the statements of `validated` or of `relay_id` leaves the state before it
