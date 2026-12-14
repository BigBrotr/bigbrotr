Title: bigbrotr status prints what collect does now from PostgreSQL alone, with --stages, --why credit|disk and status relay
Type: Task
Milestone: v0.2
Lane: app
Depends on: store-status-rows

Replaces: #555

**Goal.** `bigbrotr status` prints the v0.2 collect lines and `--json` prints `bigbrotr.status/1` from PostgreSQL alone: with ClickHouse down and after collect stops.

**Context.** #555 stopped: no PostgreSQL-only read, no row with ingest shares, lag or memory (#611). Now: `store::Coordination` (#store-status-rows); `stages.collect`, defined here, filled by #collect-stage-summary. Spec: `docs/spec/cli.md#status` (lines, variants, exit 0 with warnings), `docs/spec/flow.md#status` (stage summary, bottleneck rule), `docs/spec/api.md#res-status`, `#documents`. `tests/acceptance/v0.2-run.sh` reads the ingest shares (`docs/EXIT.md#v0.2` row 4). Thresholds: `Derived` (#549).

**Design.**
- `status/stages.rs`: `Collect`, the serde type of `stages.collect`: `at_ms` (collect's tick), `since_ms`, `relays` and `ingest` (the types of `core::doc::status`), `lag` (`admit_s`, `derived_s`, `live_p95_s`), `memory` (`MemoryUse`), the history line, the `--stages` rows of collect with each value the bottleneck rule reads.
- `status::build(&Rows, &Derived, now) -> StatusDoc`, pure over the `Coordination` reads. `roles.collect.state` and `heartbeat_age_s` come from `stages.collect.at_ms`, never from the row's time, which a job's tick renews: older than 30 s is `stale`; a row with no `stages.collect` gives no `roles.collect`. `chain_s` and the `chain` row: `epochs(30)`; `engine`, `wanted`: the row's columns; `disk.used_bytes`: `stages.store.record_bytes`; `days_to_history_stop` is `null` (v0.3).
- One renderer per variant, from one value built from the rows. `--why credit`: each governor input against its `flow.md#governor` value, or the cold quota; `status relay <url>`: the v0.2 lines of the flow.md example.

Out of scope: verdict, `setup`, other roles, backup, notify (#637); the v0.3 lines of `status relay`; alerts (#556); the `Idle:` part (#later-stages-idle).

**Acceptance**
- [ ] `status::document_matches_schema`: `status --json` on a `TempDb` with written `governor` and `relay_status` rows validates against `crates/core/schemas/status-1.json` and holds their ingest shares
- [ ] `status::works_without_clickhouse`: ClickHouse address at a closed port: `status` exits 0 and prints the last state
- [ ] `status::stale_collect`: a `governor` row 31 s old gives `"state": "stale"`; a row 1 s old with `at_ms` 31 s old gives `stale` and `heartbeat_age_s` 31; a row with no `stages.collect` gives no `roles.collect`
- [ ] `status::why_credit_names_the_input`: parts 412 and merges 0.94: `--why credit` marks those two inputs only; a cold total at its quota names the cold quota
- [ ] `status::bottleneck_rule`: one case per name of the rule of `flow.md#status`; two stages at their limit (the first in table order wins); history at 50% of `bandwidth`, work left, no stage at its limit: `sockets`; `none` only with no history work left
- [ ] `status::renders_from_document`: each variant's text rendered from a saved value equals the command's output on the same database
