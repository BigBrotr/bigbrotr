Title: One status builder in the query core answers bigbrotr status and serve with ClickHouse down, and Query::config gives the configuration document without secrets
Type: Feature
Milestone: v0.6
Lane: serve, app
Depends on: #682, #637, #2139, #1993

**Goal.** `bigbrotr status --json` and `/v1/status` build `bigbrotr.status/1` with one function of the `query` crate from the PostgreSQL rows, also with ClickHouse down, and `Query::config` builds `bigbrotr.config/1`, so the two routes of #788 have their builders.

**Context.** `docs/spec/api.md#res-status` (the document, from PostgreSQL, "so it works with ClickHouse stopped"; `/v1/config`: the loaded file without secrets and the values derived at start), `#documents` (one Rust type per document, `cli_equals_http`), `docs/spec/code.md#workspace` (`Query::{status, config}`; serve cannot call the binary crate). The builder is `read` and `build` of `crates/bigbrotr/src/status/mod.rs` with `status/stages.rs`; `alerts`, `maintain/tick.rs` and `collect/stages.rs` call them, and `build` takes its limits from `config::Derived`. `Query::new` (PR #2224) asks ClickHouse for its schema target, so it fails with ClickHouse down, which `http::status_without_clickhouse` of #788 forbids. No issue named `Query::status` or `Query::config` (the review of PR #2224).

**Design.** `status::{read, build}` and `stages.rs` move to `crates/query/src/status/`; `build` takes one limits type of `query` that the binary fills from `Derived` (and hands to serve with #786). `bigbrotr::render` keeps the text; `alerts`, `maintain` and collect call the moved code. `Query::new` asks for the schema target at the first ClickHouse read. `Query::config` takes the normalized values of the loaded file and the derived values from the binary and returns `bigbrotr.config/1`, a type of `query`. Hostile, race and restricted cases: a key that names a secret file (its path, never its bytes); a role row written during the read (one snapshot, as today); a user without the grant on the ledger (`schema.postgres` `null`, as today). Out of scope: the hash and `applied` of each running role (the `config_run` rows, plan PR #2182), the routes (#788).

**Acceptance**
- [ ] `status::one_builder`: on the same PostgreSQL rows and limits, `bigbrotr status --json` and the function that serve calls give the same document byte for byte without `heartbeat_age_s`; `text_renders_from_document` for `status` passes; `crates/bigbrotr/src/status/` keeps only the command and the text
- [ ] `query::status_without_clickhouse`: with the ClickHouse address at a closed port, `Query::new` returns, the status function answers from PostgreSQL, and `Query::events` gives `503 store-unavailable`
- [ ] `query::config_document`: a file that sets every table gives `bigbrotr.config/1` with each key at its value or default and the derived values equal to `config::Derived` of the file; the document holds none of the bytes of the files of the secrets folder
- [ ] the tests of `crates/bigbrotr/src/alerts/` and of the collect stages pass unchanged on the moved builder
