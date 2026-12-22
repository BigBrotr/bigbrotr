Title: relay check prints each step, asks step 4 with ids, writes its result when no collect uses the relay, and counts its requests and refusals
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #2424

**Goal.** `bigbrotr relay check <relay>` prints the example of `docs/spec/collect.md#class`, measures the broad-filters flag, and writes the class of a relay that no collect uses, so the next collect starts with it.

**Context.** `docs/spec/collect.md#class` (the steps, the ids of step 4, the example, what is written), `#limits` (the CLI counts its requests in the columns of the roles). `crates/bigbrotr/src/probe.rs` prints the URL and the class only, asks step 4 with no id (`Vec::new()`, so `broad_filters_refused` is always `null`), writes no field of `relay_status`, and counts its connections only. #2424 gives the new name and the header line with `relay <relay_id>`. On `dev`: `Store::write_probe`, `Store::collect_locked`, `Store::newest_id`, `Store::held_elsewhere`, `Coordination::count_request`, `Coordination::count_refusal`, and the pool of step 4 in collect (`collect/scheduler/samples.rs`).

**Design.** Before the dial: the relay row and the ids of step 4, from the one pool function that collect uses. After it: one line per step that was sent, then the line `class` with the class before ("was"). `bigbrotr.relay.probe/1` gains `steps`, `was` and `stored`. collect uses the relay when a process holds the collect lock and the file lists the relay or says `"discovered"`: then nothing is written and the text says so. A relay that the registry does not hold is checked and never written. Each `REQ`, `COUNT` and `NEG-OPEN` is counted with `count_request`, each refusal with `count_refusal`. Out of scope: the census checks and `--store` (v0.5); the hourly bound of an unknown URL (#2168).

**Acceptance**
- [ ] `relay_check::steps_printed`: on a replay relay of each class the text has one line for each step sent and the class line of the example; `--json` holds the same steps
- [ ] `relay_check::broad_filters_flag`: an `EmptyAnswer` replay relay gives `broad_filters_refused: true`, once with a known id of the relay and once on a fresh database with ids held elsewhere; with no id to ask it is `null`
- [ ] `relay_check::writes_without_collect`: `relay_status` then holds the printed class, `probed_at`, `page`, `auth_required` and the flag, `depth_limit` is NULL, and every other column keeps its value (the test's own SQL)
- [ ] `relay_check::no_write_while_collect_uses`: while another session holds the collect lock and the file lists the relay, the row does not change and the text says so; a relay outside the list is written
- [ ] `relay_check::counts_requests_and_refusals`: `requests_day` grows by the requests in the log of the replay relay; two `rate-limited:` answers add 2 to `refusals_day`

Harden-phase box: on #2116 (build first, 2026-12-21).
