Title: The session status 9 is no_credit and the probe problem is probe-limit, in the code, the schema file and the pinned logical hash
Type: Task
Labels: critical
Milestone: v0.2
Lane: core, net, collect, app, store, store-schema

**Goal.** The word "budget" means only the read limit of one request: a session that the governor stopped has the status `no_credit`, and a probe on a host or relay with no new connection left in the hour answers `probe-limit`.

**Context.** `docs/spec/README.md#vocabulary` (session status; budget), `docs/spec/collect.md#sessions` (the values with their stored numbers), `#class` (the problems of a probe), `docs/spec/api.md#errors`, `docs/spec/data.md#freeze` ("The settled DDL in code"), `DECISIONS.md` (the row of this rename). The specification has the new names everywhere but in two places that a gate test compares with the code: the `status` `Enum8` of `CREATE TABLE bigbrotr.sessions` in `docs/spec/data.md#sessions` (`schema::tables_match_data_md`, `session::status_matches_data_md`) and the row of the case table of `docs/spec/collect.md#sessions` (`session::covers_nothing_table`). The old names: `Status::Budget` and its name in `crates/core/src/session.rs`; the two `Enum8` of `migrations/clickhouse/0001_record.sql` (`sessions.status`, `bb.session.status`); `budget-spent` in `crates/bigbrotr/src/probe.rs`; the tests of `net`, `collect`, `store` and `app` that name them.

**Design.** One pull request: `Status::NoCredit` with the name `no_credit` and the number 9; the schema file edited in place, with `SCHEMA.md`; those two places of the specification, each with its `Spec change:` line; `probe-limit`; the pinned `LOGICAL_SHA256` of `crates/store/tests/schema/settled.rs`, which this plan decides: the name of value 9 is the only item that moves. A name in code or a test that says "a session ended with this status" follows it: `walk::no_credit_checks_the_walked_stretch`, `walk::no_credit_in_a_split_second`, `walk::no_credit_check_flooded`, `walk::page_past_reservation_ends_no_credit`, as `docs/spec/collect.md#req-walk` lists them. The other meanings of "budget" stay: the bandwidth and the connection budget, the request budget, `Answer::Budget`. No alias and no reader of the old name: no stage before v1.0 keeps data. Out of scope: the pages under `design/`.

**Acceptance**
- [ ] `session::status_matches_data_md`, `session::covers_nothing_table` and `schema::tables_match_data_md` pass with `no_credit` = 9 in the code, the schema file and the two places of the specification
- [ ] `schema::frozen_ddl_hash` passes with the new pinned logical value, and the PR body shows the one line of the logical text that changed
- [ ] `git grep -nE "Status::Budget|'budget' = 9|=> \"budget\"|budget-spent|ends_budget|is_budget|fn budget_check" -- crates migrations docs/spec` prints nothing, and no test writes the status name `budget` into `sessions` (the `Enum8` refuses it)
- [ ] The test of `crates/bigbrotr/tests/cli.rs` that asserts `/docs/problems#budget-spent` today passes with `probe-limit`: `bigbrotr relay probe` on a relay with no new connection left in the hour exits 1 with that problem type
