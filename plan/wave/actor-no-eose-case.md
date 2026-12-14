Title: The actor has its replay case for a live session that starts at the first event after 30 s with no EOSE
Type: Task
Labels: critical
Milestone: v0.1
Lane: net
Depends on: replay-no-eose

**Goal.** The row "No `EOSE` within 30 s, but events arrive" of the table of `docs/spec/collect.md#live` has its case against the replay server, like the other v0.1 rows of `actor::session_starts_at_eose`.

**Context.** This issue takes over #1124 (leftover of #504), which waited for a replay mode of lane `measure`. The actor already starts the live session at the first event after 30 s with no `EOSE`, with `"start":"first_event"` in the filter of the session, and takes an event of the first 30 s as a `req` copy of a session of its own (`crates/net/src/actor.rs`, `event`, `EOSE_WAIT`). No test reaches that code: no replay relay sent events without `EOSE`. The mode: `Hostile::NoEose` (#replay-no-eose). The tests of the actor run on the paused tokio clock (`crates/net/tests/actor.rs`), which the replay server shares.

**Design.** Cases of `actor::session_starts_at_eose` on a `NoEose` relay, with the clock moved by the test; each expected value comes from the table of collect.md and from the push list of the replay server, not from the actor. Out of scope: a change of the 30 s rule; the `req` visits of the last 48 h that the row "Events arrive before `EOSE`" asks for (v0.2, the scheduler).

**Acceptance**
- [ ] `actor::session_starts_at_eose` has the case: a replay relay that sends events and no `EOSE` for the live `REQ`; the events of the first 30 s are `req` copies of their own session, and the live session starts at the reception of the first event after 30 s, with `"start":"first_event"` in its filter
- [ ] The same test has the quiet case: no event in the first 30 s opens no session; the first event, 45 s after the `REQ`, starts the live session at its reception and is a `live` copy of it, and no `req` session exists
- [ ] In both cases a clean stop ends the live session `ok` with its start at that reception, and `Counters::eoses` of the relay is 0
