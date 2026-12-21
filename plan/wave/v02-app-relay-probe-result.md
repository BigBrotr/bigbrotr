Title: relay probe prints each step and the relay id, asks step 4 with ids, writes its result into relay_status when no collect uses the relay, and counts its requests and refusals
Type: Feature
Milestone: v0.2
Lane: app

**Goal.** `bigbrotr relay probe <url>` prints the example of `docs/spec/collect.md#class`, measures the broad-filters flag, and writes the probe fields of a relay that no collect uses, so a probe by hand classes a relay for the next collect.

**Context.** `crates/bigbrotr/src/probe.rs` prints only the URL and class, asks step 4 with no id (`Vec::new()`, so `broad_filters_refused` is always `null`), writes no probe field, counts only its connections, and keeps only the first refusal (`note`). Spec: `docs/spec/collect.md#class` (the steps; the ids of step 4; "it writes the class only when collect is not using that relay"; the example), `docs/spec/collect.md#limits` (the CLI counts its requests). On `dev`: `Store::write_probe`, `Store::collect_locked`, `Store::newest_id`, `Store::held_elsewhere`, `Coordination::count_request`, `Coordination::count_refusal`, the step-4 pool of collect (`collect/scheduler/samples.rs`). #1433 and #1469 were closed as not planned. A URL outside the registry: #2168.

**Design.** Before the dial: the relay id and the ids of step 4, from the pool function of collect. After: one line per step sent, then the class line of the example; `--json` adds `relay`, `steps` and `was`. collect uses the relay when a process holds the collect lock and the file lists the relay or says `"discovered"`; then nothing is written and the text says so. Each request (`REQ`, `COUNT`, `NEG-OPEN`) is counted with `count_request`, each refusal with `count_refusal`. Hostile, race, restricted: a bad event for a step-4 id; collect takes the lock mid-probe; no grant on `relay_status` (exit 1).

**Acceptance**
- [ ] `relay_probe::steps_printed`: on replay relays of each class the text has `relay N`, one line per step sent and the class line of the example; `--json` holds the same steps and the stored class
- [ ] `relay_probe::broad_filters_flag`: an `EmptyAnswer` replay relay gives `broad_filters_refused: true`, once with a known id of the relay and once on a fresh database with ids held elsewhere; with no id to ask it is `null`
- [ ] `relay_probe::writes_without_collect`: with no collect, `relay_status` holds the printed class, `probed_at`, `page`, `auth_required` and the flag, `depth_limit` is NULL, and every other column keeps its value (the test's own SQL)
- [ ] `relay_probe::no_write_while_collect_uses`: while a test process holds the collect lock and the file lists the relay, the row does not change and the text says so; a relay outside the list is written
- [ ] `relay_probe::counts_requests_and_refusals`: `requests_day` grows by the requests of the replay log; two `rate-limited:` refusals add 2 to `refusals_day`

Harden-phase boxes: on #2116 (build first, 2026-12-21).
