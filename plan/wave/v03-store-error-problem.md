Title: store::Error makes its own problem document and its whole exit code, so the binary matches no store variant
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, app, collect, store-ops

Replaces: #1117

**Goal.** `store::Error::problem()` beside `exit_code()` gives the problem document of each store error, and `exit_code()` its whole exit code, so the binary has one path to both and a new variant needs no arm outside lane `store`.

**Context.** #1117 and the runner-up of the `DECISIONS.md` row "The compile rule" (adopted by this plan PR): `ProblemDoc` is a type of `core` since #552, so the store can make it. Today `crates/bigbrotr/src/main.rs` holds `store_problem`, a `match` with no wildcard arm that took arms from 5 PRs of other lanes, and `store_exit` (a refused login or a missing grant: 2), with their text tests `clickhouse_refused`, `clickhouse_denied`, `postgres_refused` and `missing_grant`. 16 calls in 8 files use them, and collect exits with `exit_code()` alone (`crates/bigbrotr/src/collect/mod.rs`), so its refused login exits 1 where every command exits 2 (`docs/spec/cli.md#exit-codes`). `docs/spec/code.md#errors` states the rule this changes.

**Design.** The arms of `store_problem` and `store_exit` and their text tests move into `crates/store` as `Error::problem()` and `Error::exit_code()`; every caller calls the two methods, and `store_problem` and `store_exit` go. Every type, title, status and fix stays as it is, and so does each exit code that goes through `store_exit` today. A refused login or a missing grant gives 2 on every path that called `exit_code()` alone: collect, and the callers of `LookupError::exit_code` and `UserError::exit_code`, which return it for their `Store` and `Engine` cases. The two calls of lane `collect` (`collect/mod.rs`, `collect/health.rs`) and its new test are part of this issue, so it names lane `collect`. A test that calls `Error::exit_code()` on such an error changes too: `detached_read_denied_is_an_error` (`crates/store/tests/ops/doctor.rs`, lane `store-ops`) gets the `ACCESS_DENIED` of `system.detached_parts` as the user `census` and asserts 1; its value becomes 2, the code that `bigbrotr doctor` as such a user exits with today through `store_exit`, so the issue names lane `store-ops`. `Spec change: docs/spec/code.md#errors` names both methods. Out of scope: the census errors (#v03-census-error-problem), other crates.

**Acceptance**
- [ ] `errors::every_store_problem` (oracle: a table by hand from `docs/spec/cli.md#exit-codes`, `docs/spec/api.md#errors` and the arms of `store_problem` before this change): each variant of `store::Error`, with a refused ClickHouse login, a refused PostgreSQL login and a missing grant, gives its type, title, status, fix and exit code
- [ ] `collect::refused_login_exits_2` (restricted): collect started with a wrong ClickHouse password exits 2 with the problem `store-unavailable`, as `bigbrotr status` does
- [ ] `grep -rn "store_problem\|store_exit\|fn clickhouse_refused" crates/bigbrotr/src` prints nothing, and `missing_grant_names_the_grant_and_migrate` passes
