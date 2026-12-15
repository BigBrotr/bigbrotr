Title: The replay server plays a relay that refuses every read below a time with CLOSED restricted:
Type: Task
Milestone: v0.2
Lane: measure

**Goal.** `Hostile::RefuseOld { before }` makes a replay relay answer each `REQ` for a time below `before` with `CLOSED restricted:`, so a test of collect gets a `refused_auth` history session with no race.

**Context.** `docs/spec/code.md`, the table of hostile relays (the row `RefuseOld`). Today only `Handle::closed` sends `CLOSED` with a chosen text, and only to the subscriptions that are open at the call (`crates/replay/src/lib.rs`): a history `REQ` is answered and closed at once, so a test cannot refuse it without a race. About 2 to 5% of relays declare AUTH (`docs/spec/collect.md#auth`). Read by #collect-history-stops and #collect-stage-summary.

**Design.** In the `REQ` path of `crates/replay/src/lib.rs`, before the stored answer: a filter with no `ids` and an `until` below `before` gets `CLOSED` with the text `restricted: old events are for members` and no `EVENT` and no `EOSE`; the subscription does not stay open. A `REQ` with several filters is refused when one of them is such a filter. Every other request is served as a normal relay serves it: a filter with `ids`, a filter with no `until` (live), an `until` at or above `before`, `COUNT` and `NEG-OPEN` by the class of the relay. The refused `REQ` counts in `Counters::reqs` and `Counters::requests`, as every request that parsed. The mode is set at spawn or by `Handle::set_hostile`. Out of scope: an `AUTH` challenge and a read after NIP-42 (v0.5, `AuthorOnly`); a refusal of `COUNT` or `NEG-OPEN`.

**Acceptance**
- [ ] `hostile::refuse_old_closes_restricted`: over a real socket, a `REQ` with `until` = `before` − 1 gets one `CLOSED` whose text starts with `restricted:`, no `EVENT` and no `EOSE`; a live event published after it does not arrive on that subscription; `Counters::reqs` holds the request
- [ ] `hostile::refuse_old_serves_the_rest`: a `REQ` with `until` = `before`, a `REQ` with no `until`, and a `REQ` by `ids` of events older than `before` get the frames that a normal relay with the same corpus sends for the same request
- [ ] `hostile::refuse_old_any_filter`: a `REQ` with two filters, one of them with `until` below `before`, is refused; a filter with `until` 0, with `until` and `ids`, and with a `since` above its `until` each get the answer of the rule above, and the connection stays open for the next request
