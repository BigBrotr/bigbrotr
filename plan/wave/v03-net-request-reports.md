Title: The actor reports each request with its time, and a refused upgrade says whether it came at most 24 h after the relay's last success
Type: Feature
Labels: critical
Milestone: v0.3
Lane: net, collect, app

Replaces: #1764

**Goal.** Every request of an actor reaches collect as one report with its time, and `Report::Refused` carries `after_success`: true only for a refused upgrade at most 24 h after the success time of the relay.

**Context.** The net part of #1764, split by lane: #v03-collect-request-counts counts these reports through #v03-store-request-counts. Spec: `docs/spec/collect.md#limits` (the refusal measure: the success time is the newest of a new connection of this installation that the relay answered and an event on collect's live socket; a refused request on an open socket is not a refusal after a success). `actor::request` (`crates/net/src/actor.rs`) sends every request of the actor. `refusal()` and `dialled(Some(_))` overwrite `outcome` and `outcome_at`, so the success time is a value of its own (the plan review comment on #1764, notes 1 and 2). The plan writes these changes of lanes `collect` and `app`, so the issue names both (`docs/spec/code.md#compile-rule`): the new report joins the arms of `crates/bigbrotr/src/collect/admit.rs` and `collect/history/tests.rs` that take no action, the callers of `actor::spawn` pass no start value, and a new field of `Shared` takes its off value in the literals of collect and `crates/bigbrotr/src/probe.rs`.

**Design.** `actor::request` reports each request with its time. The actor keeps the success time of `collect.md#limits`; `actor::spawn` takes its start value (collect reads it from the relay's row). `Report::Refused` gets `after_success`, true only for a refused upgrade (`refused_dial`) at most 24 h after that time. Out of scope: the counts (#v03-store-request-counts, #v03-collect-request-counts), the census checks (#657), `relay probe` (#656).

**Acceptance**
- [ ] `actor::reports_each_request`: a replay run (live, REQ walk, NEG, fetch): the request reports of each relay equal its replay relay's `Counters::requests` in number, each with a time inside the run
- [ ] `actor::after_success_window` (injected clock): a 429 upgrade 23 h 59 min after the last answered upgrade has `after_success` true, one at 24 h 1 min false; a live `EVENT` moves the window; the start value of `spawn` counts as a success at its time
- [ ] `actor::failures_keep_the_success_time` (hostile): after an answered upgrade at T, a refused TCP connect, an HTTP 500 and a 429, each later, leave the success time at T; a `CLOSED rate-limited:` and a refused-class `NOTICE` on an answered socket have `after_success` false
