Title: The inserts of collect's chain that have no deadline carry a query id that ends in a secret token, and the writer stops the ones that an earlier process left running
Type: Task
Labels: critical, correctness
Milestone: v0.2
Lane: store-schema, store

**Goal.** A start of collect can stop every insert that a killed collect left running, one store function says whether one runs, and no other ClickHouse user can hold or read a chain query id.

**Context.** The reviews of PR #1454: the server goes on with an INSERT after its client dies; `reader` can hold a public id and stop every epoch and every start (code 216). The `DECISIONS.md` row "The stop rule of the writer of collect". Spec: docs/spec/data.md#writer-stopped, docs/spec/data.md#postgresql (`chain_token`), docs/spec/security.md#hostile-reader. Code: `crates/store/src/writer.rs`.

**Design.** Migrations: `chain_token` with its one row (PostgreSQL); `GRANT SELECT(query_id) ON system.processes TO collect` (ClickHouse). `Writer::open` reads the token. An insert with no deadline (`relays`, `events`, `sightings`, `sessions`) carries the id `chain:<database>:<table>:<token>`; `Writer::locator` and the census epoch (`writer/census.rs`) send none. `Writer::stop_earlier_inserts()` sends `SELECT 1` with each chain id and `replace_running_query = 1` (60 s). Code 216 becomes an error that names the table and holds no engine text: the token enters no log. `store::chain_inserts_running()` counts the queries of `system.processes` whose id starts with `chain:<database>:` and ends with `:<token>`; no other code builds or matches a chain id. Cases: `reader` holds the public start of an id (hostile); a live retry beside its own earlier insert (race: code 216, the epoch again); a user with no grant (restricted). Out of scope: the journal (#store-epoch-journal), `doctor` (#doctor-epoch-cut).

**Acceptance**
- [ ] `chain::earlier_insert_cancelled_at_start`: a large `events` INSERT with the chain id, its client dropped while it runs: `chain_inserts_running` is 1 before `stop_earlier_inserts` and 0 when it returns; `admin` reads the same in `system.processes`.
- [ ] `chain::skipped_locator_runs_beside_next_epoch`: the `id_index` insert of epoch n passes its deadline and still runs on the server when epoch n + 1 sends its own: the first `Writer::commit` of n + 1 returns `Ok`, and `marked_day` holds the day of n.
- [ ] `chain::foreign_query_holds_no_chain_id`: while `reader` runs a query with the id `chain:<database>:events`, `Writer::commit` and `stop_earlier_inserts` return `Ok` and `chain_inserts_running` is 0; `reader` gets code 497 on `system.processes` and `system.query_log`.
- [ ] `chain::replace_refused_names_the_table`: the test reads the token and holds the true `events` id with a query of another user: the error of `stop_earlier_inserts` names `events`, and its text does not hold the token.
- [ ] `migrate`: `chain_token` has one row, and a second run keeps its token; as `collect`, `SELECT query_id FROM system.processes` answers and `SELECT user` is code 497; as `census`, `chain_inserts_running` returns the engine's `ACCESS_DENIED` error.
