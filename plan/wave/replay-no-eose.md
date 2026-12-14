Title: A replay relay in the mode NoEose sends events and never EOSE
Type: Task
Milestone: v0.1
Lane: measure

**Goal.** A replay relay can answer a `REQ` with events and no `EOSE`, so that the row "No `EOSE` within 30 s, but events arrive" of `docs/spec/collect.md#live` has a relay to test against.

**Context.** The finding of #1124 on #605. In `crates/replay/src/lib.rs` a subscription gets live events only after its `EOSE`: the relay sends the stored events that match, then `EOSE`, then registers the subscription under the same lock. No mode withholds `EOSE` while it sends events. The row of the mode: `docs/spec/code.md#replay`, `NoEose`. #actor-no-eose-case waits for it.

**Design.** `Hostile::NoEose`: a `REQ` gets the stored events that match its filters, with their `limit`, then no `EOSE`; the subscription is registered at the `REQ`, so each live event that matches (`Handle::publish`, `Rate::live`) goes to it. `Counters::eoses` does not rise. `CLOSE` ends the subscription as in every mode. `COUNT` and `NEG-*` are as on a normal relay. The mode is set at spawn or by `set_hostile`, which changes the sockets opened after it. Out of scope: the case of the actor (#actor-no-eose-case); a relay that sends `EOSE` late.

**Acceptance**
- [ ] `no_eose_sends_stored_then_live`: a `REQ` with `limit` 2 on a relay with 3 stored events gets the 2 newest and no `EOSE`; 3 events published after it arrive once each, in order; `Counters::eoses` is 0 and `Counters::reqs` has the `REQ`
- [ ] `no_eose_limit_zero_gets_live_only`: a `REQ` with `limit` 0 gets no stored event and each published event; after `CLOSE` a published event does not arrive
- [ ] `no_eose_in_the_served_log`: the served log has one line per copy sent, the stored ones with method `req` and the published ones with method `live`
