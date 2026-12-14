Title: bigbrotr status prints what collect does now from PostgreSQL alone, with --stages, --why credit|disk and status relay
Type: Task
Milestone: v0.2
Lane: app
Depends on: store-status-rows

Replaces: #555

**Goal.** `bigbrotr status` prints the collect lines of v0.2 and `--json` prints `bigbrotr.status/1`, both from PostgreSQL alone, so they work with ClickHouse down and after collect stops.

**Context.** #555 stopped: no read of PostgreSQL alone, no row with the ingest shares, lag or memory (finding on #611). Now: `store::Coordination` (#store-status-rows); `stages.collect`, defined here, filled by #collect-stage-summary. Spec: `docs/spec/cli.md#status` (the collect lines and variants; exit 0 with warnings), `docs/spec/flow.md#status` (stage summary, bottleneck rule, examples), `docs/spec/api.md#res-status`, `#documents`. `tests/acceptance/v0.2-run.sh` reads the two ingest shares (`docs/EXIT.md#v0.2` row 4). Thresholds: `Derived` (#549).

**Design.**
- `status/stages.rs`: `Collect`, the serde type of `stages.collect`: `since_ms`, `relays` and `ingest` (the types of `core::doc::status`), `lag` (`admit_s`, `derived_s`, `live_p95_s`), `memory` (`MemoryUse`), the history line, the `--stages` rows of collect (sockets, hosts, permits, admission, dedupe, writer).
- `status::build(&Rows, &Derived, now) -> StatusDoc` is pure over the `Coordination` reads. A `governor` row older than 3 ticks makes collect `stale`; a row with no `stages.collect` gives no `roles.collect`. `chain_s` and the `chain` row come from `epochs(30)`, `engine` and `wanted` from the row's columns, `disk.used_bytes` from `stages.store.record_bytes`; `days_to_history_stop` is `null` (no 7-day growth before v0.3).
- One renderer per variant takes one value built from the rows. `--why credit` names each governor input against its `flow.md#governor` value, or the cold quota; `status relay <url>`: the v0.2 lines of the flow.md example.

Out of scope: the verdict, `setup`, other roles, backup, notify (#637); the politeness and spot-check lines of `status relay` (v0.3); the alert list (#556); the `Idle:` part of the bottleneck line (#later-stages-idle).

**Acceptance**
- [ ] `status::document_matches_schema`: `status --json` on a `TempDb` with written `governor` and `relay_status` rows validates against `crates/core/schemas/status-1.json` and holds the ingest shares of those rows
- [ ] `status::works_without_clickhouse`: with the ClickHouse address pointed at a closed port, `status` exits 0 and prints the last state from PostgreSQL
- [ ] `status::stale_collect`: a `governor` row 31 s old gives `"state": "stale"`; a row with no `stages.collect` gives no `roles.collect`
- [ ] `status::why_credit_names_the_input`: rows with parts 412 and merges 0.94 make `--why credit` mark those two inputs and no other; a cold total at its quota names the cold quota
- [ ] `status::bottleneck_rule`: one case per stage of the rule of `flow.md#status`, two stages at their limit (the first in table order wins), and none (`none`)
- [ ] `status::renders_from_document`: every variant's text, rendered from a saved value, equals the command's output on the same database
