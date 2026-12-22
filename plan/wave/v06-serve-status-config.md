Title: One status builder in the query core answers bigbrotr status and serve with ClickHouse down, and Query::config gives the configuration document without secrets
Type: Feature
Labels: critical
Milestone: v0.6
Lane: serve, app, collect
Depends on: #682, #637, #2139, #1993

**Goal.** `bigbrotr status --json` and `/v1/status` build `bigbrotr.status/1` with one function of the `query` crate from the PostgreSQL rows, also with ClickHouse down, and `Query::config` builds `bigbrotr.config/1`, so the two routes of #788 have their builders.

**Context.** `docs/spec/api.md#res-status` (from PostgreSQL, "so it works with ClickHouse stopped"; `/v1/config`: the loaded file without secrets and the values derived at start), `docs/spec/code.md#workspace` (`Query::{status, config}` need no `Query`; serve cannot call the binary crate). A `Query` holds a `Store`, and `Store::open` fails with ClickHouse down (`crates/store/src/lib.rs`, `SELECT 1`), so the builder takes a `Coordination`. It is `read` and `build` of `crates/bigbrotr/src/status/mod.rs` with `status/stages.rs`; `alerts`, `maintain/tick.rs` and, for the stage types, `collect/stages.rs` and `collect/flow/tests/stages.rs` import them (lane `collect`: imports only). `build` takes its limits from `config::Derived`.

**Design.** `read`, `build` and `stages.rs` move to `crates/query/src/status/`; `Query::status(&mut Coordination, &Limits, now)` is an associated function; the binary fills `Limits` from `Derived` (and hands it to serve with #786). The text stays in the binary. `Query::config` takes the normalized values of the loaded file and the derived values and returns `bigbrotr.config/1`, a type of `query`. Hostile, race and restricted cases: a key that names a secret file (its path, never its bytes); a role row written during the read (one snapshot, as today); a user without the grant on the ledger (`schema.postgres` `null`, as today). Out of scope: the hash and `applied` of each running role (`config_run`, plan PR #2182), the routes (#788).

**Acceptance**
- [ ] `status::one_builder`: on the same PostgreSQL rows and limits, `bigbrotr status --json` and `Query::status` give the same document byte for byte without `heartbeat_age_s`; `text_renders_from_document` for `status` passes; no second builder is left in `crates/bigbrotr/`
- [ ] `query::status_without_clickhouse`: `Query::status` answers from a `Coordination` alone, with no `Store` and no ClickHouse address in the test
- [ ] `query::config_document`: a file that sets every table gives `bigbrotr.config/1` with each key at its value or default and the derived values equal to `config::Derived` of the file; the document holds none of the bytes of the files of the secrets folder
- [ ] the tests of `crates/bigbrotr/src/alerts/` and of the collect stages pass with the same assertions: only their imports and the type of the limits argument change
