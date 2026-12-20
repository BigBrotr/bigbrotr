Title: The store test kit seeds closed insert days through the write chain with a test clock
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store

**Goal.** `testkit::seed_days` writes a file of signed events as sightings of given relays on given past insert days through `Writer::commit` as collect, with a test clock, then stops cleanly, and the example `seed_days` runs it against a stack, so that the crash drill, load test row 3 and the gate tests of v0.4 have closed insert days for the job per insert day.

**Context.** `docs/spec/code.md#closed-days` and the `DECISIONS.md` row "Closed insert days in a fast row": a day closes only after its UTC day has ended and every writer has a later batch or stopped (`docs/spec/statistics.md#day-job`; collect stopped means its clean stop, `#clean-stop`). The seal time of an epoch gives its `ins` (`crates/store/src/writer.rs`, `Epoch::seal`; `chain.rs` reads the injected clock). The test kit (`crates/store/src/testkit.rs`, feature `testkit`) has `Manual`, `epoch`, `seal` and `TempDb::writer`. `bigbrotr-replay` depends on `core` only and cannot drive the writer (`docs/spec/code.md#dependency-rules`), so the drill harness `tests/load/crash-drill` runs the example. Users: #v04-measure-crash-statistics, #v04-io-roundtrip-gate.

**Design.** `testkit::seed_days(store, events, relays, days)`: per day, epochs sealed by the clock inside that day, each event a body and one `live` sighting per relay, through the one write path, so `events`, `sightings`, the locators, `by_arrival` when it exists and the `batch` rows are as collect writes them; then the clean stop. `crates/store/examples/seed_days.rs` (`required-features = ["testkit"]`) reads the engine addresses, a file of signed events as `bigbrotr-replay generate` writes it (zstd JSON lines), the relay URLs and the days. Out of scope: running the jobs, the harnesses.

**Acceptance**
- [ ] `testkit::seed_days_rows`: two days of 1,000 events on 3 relays give each event once in `events` with the `ins` of its day, 3 sightings each, and `batch` rows of `collect` with those `ins`, by the test's own SQL
- [ ] `testkit::seed_days_close`: after the seed `store::ops::doctor::closed_days` holds both days by the clean stop, and still holds them after a new writer of collect commits an epoch of today
- [ ] `testkit::seed_days_differential`: the rows equal those of the same events committed by `TempDb::writer` at today's clock, but for `ins` and the epoch
- [ ] `cargo run -p bigbrotr-store --example seed_days --features testkit` against the engines of `compose.yaml` seeds two days and exits 0
