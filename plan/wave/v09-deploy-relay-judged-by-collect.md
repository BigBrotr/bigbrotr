Title: A second installation collects from the archive relay in the test Compose, and its collector finds no fault
Type: Task
Milestone: v0.9
Lane: deploy
Depends on: #859, v09-serve-relay-signals, v09-serve-relay-hints-protected

**Goal.** The archive relay passes the rules that BigBrotr's collector applies to every other relay: the strictest client we know judges our own server.

**Context.** `docs/spec/api.md#archive-relay` ("Exit tests of v0.9": `relay::judged_by_collect`), `docs/spec/collect.md#class` (the probe), `#spot-checks`. #859 puts a strfry service in the test Compose that syncs by NIP-77. collect sends no token: its upgrade carries only the `User-Agent` (`docs/spec/security.md#outbound`). Found by the review of the network side (2026-12-22, P13).

**Design.** The test Compose of #859 gains a second stack of the `test-dial` build (engines and one collect) whose `[collect] relays` holds only the archive relay of the first. The first stack runs in `public` mode, so the second reads it as an anonymous reader, and it serves a fixture record of at least 20,000 events in 3 months. The test waits until the second has no window left to ask (`relays.history_done`), then reads its engines. A client tool also reads the relay: `nak req`, `nak count`, and, on a second run of the first stack in `private` mode, `nak req --auth` with a key of the tokens file. Hostile, race and restricted cases: the fixture holds events stored `lean`, a deleted event and a protected event, which the second must not see and must not call missing; a second run on the same volumes downloads no body again. Out of scope: load, and many clients at once (the harden phase).

**Acceptance**
- [ ] `relay::judged_by_collect`: the second installation's probe gives class `nip77`, `page` 500 and no flag `broad filters refused`; no session of it ends `violation` or `inconsistent`; its `events` hold exactly the ids that a `REQ` to the first relay serves for the same windows
- [ ] `relay::second_run_downloads_nothing`: a second run on the same volumes writes `neg` sessions with 0 need ids and fetches no body
- [ ] `relay::nak_reads_it`: `nak req` with a `limit` and `nak count` on the public relay, and an authenticated `nak req` on the private one, return the events and the count of the fixture, by the test's own SQL on the first stack
