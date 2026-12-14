Title: store reads the status rows with PostgreSQL alone, and the governor row carries the stage summary that collect gives
Type: Task
Labels: critical
Milestone: v0.2
Lane: store, store-schema

**Goal.** `store::Coordination` connects to PostgreSQL alone and reads the `governor` row, every `relay_status` row and the newest epochs of collect, and the `stages` of the `governor` row hold the part that collect gives at each tick.

**Context.** Finding of #555 on #611, true on `dev` ff16c55: `Store::connect` runs `SELECT 1` on ClickHouse first (`crates/store/src/lib.rs`); the row functions take a `tokio_postgres` client that `crates/bigbrotr` cannot name (`docs/spec/code.md#dependency-rules`, rule 7); `relay_status` reads one relay only; `Governor::tick` writes `stages` as `{"transfer": …}` only. Spec: `docs/spec/flow.md#status` (the three parts of `stages`), `DECISIONS.md` row "The status rows". Two lanes, one PR: `list` without a caller is dead code.

**Design.**
- `pg/mod.rs`: `pub struct Coordination`, `Coordination::connect(postgres_url)`; reads `governor()`, `relay_statuses()` (each row with its URL, one statement), `relay_status(url)`, `epochs(n)` (the newest `n` `batch` rows of writer `collect`, highest epoch first), `marked_days()`.
- `pg::rows::relay_status::list`: `read` and `list` share one column list and one decoder.
- `Governor::new` takes `collect: watch::Receiver<serde_json::Value>`. The tick writes `stages = {"transfer", "store": {"record_bytes", "volume_bytes"}, "collect"}`: `record_bytes` from the partitions it reads. With a dropped sender (a job's tick) or no value yet (`null`) the upsert keeps the old `collect` part in one statement, no read first: `COALESCE(EXCLUDED.stages->'collect', governor.stages->'collect')`. On `dev` only store tests call `Governor::new`; #591 adds the collect caller.
- `writer::Ack.locators_ms`: the slower of the `id_index` and `tags` steps of the epoch, for `lag.derived_s`.

Out of scope: the shape of `collect` (#app-status-collect); the code that fills it (#collect-stage-summary).

**Acceptance**
- [ ] `coordination::reads_equal_store` (differential): on a `TempDb` with written rows, `Coordination::connect`, which takes no ClickHouse URL, gives each read equal to the same read through `Store`, and `w_ms` unchanged
- [ ] `relay_status::list_equals_read` (differential): 50 relays with each tick column set, null and changed give `list` rows equal to `read` of each id, each once
- [ ] `coordination::epochs_newest_first`: after a restart writes a `batch` row with `w` 0 above an earlier epoch, `epochs(2)` gives the higher epoch first and `w_ms` the highest `w`
- [ ] `governor::row_carries_collect_part`: a value sent on `collect` is `stages.collect` of the next row by SQL; a tick before the first value (`null`) and a tick after its sender drops keep it; `stages.store.record_bytes` equals `sum(bytes_on_disk)` of the active parts by SQL; `stages.transfer` keeps the month across a restart
- [ ] `writer::ack_locator_time`: `locators_ms` of each acknowledged epoch is at most `chain_ms`, and an epoch whose locator is skipped past its deadline has `locators_ms` at least that deadline
