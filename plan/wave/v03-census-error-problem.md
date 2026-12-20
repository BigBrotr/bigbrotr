Title: census::Error makes its own problem document and exit code, so the binary matches no census variant
Type: Feature
Milestone: v0.3
Lane: census, app
Depends on: v03-store-error-problem

Replaces: #1117

**Goal.** `census::Error::problem()` and `census::Error::exit_code()` give the problem document and the exit code of each census error, so `crates/bigbrotr/src/census.rs` matches no census variant and a new one needs no arm outside lane `census`.

**Context.** #1117, whose trigger was "the first `Error` of `census` or `jobs`": `crates/census/src/lib.rs` has `Error` (`ChainEnded`, `LockLost`, `Store`) since #563. `ended_with` in `crates/bigbrotr/src/census.rs` maps the three by hand: `census-lock-lost` (503, fix `docker compose ps census`), `internal` for `ChainEnded` (`Failure::internal`, `crates/bigbrotr/src/cli/fail.rs`), and the store's problem for `Store`. The store part, which this one builds on: #v03-store-error-problem. `docs/spec/census.md#life-cycle` names the lock loss; `docs/spec/code.md#errors` the rule.

**Design.** `census::Error::problem()` and `exit_code()` beside the enum: `Store(e)` gives `e.problem()` and `e.exit_code()`; `LockLost` and `ChainEnded` give the problems and exit codes that `ended_with` gives today. `ended_with` goes; each caller calls the two methods. Out of scope: new census errors.

**Acceptance**
- [ ] `errors::every_census_problem` (oracle: a table by hand of what `ended_with` printed before this change): each variant gives its type, title, status, fix and exit code, `Store` that of its store error
- [ ] `cycle::lock_lost_problem` (restricted): a census whose lock session ends by `pg_terminate_backend` ends with `Error::LockLost`, whose problem is `census-lock-lost` and exit code 1
- [ ] `grep -n "fn ended_with" crates/bigbrotr/src/census.rs` prints nothing
