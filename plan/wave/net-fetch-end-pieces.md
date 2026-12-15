Title: A body fetch ends with the ids it asked and did not get apart from the ids it never asked, and a NIP-77 session reports each piece with its bounds and COUNT
Type: Task
Labels: critical
Milestone: v0.2
Lane: net, collect

**Goal.** `Handle::fetch` ends with one report of the unanswered ids, asked apart from never asked, and a NIP-77 session reports each piece with its bounds, `COUNT`, need and have.

**Context.** The work of #1377; on `dev` 94fac5a:
- `crates/net/src/actor/history.rs`, `fetch`: only `Report::Copy`, no end; a body not served, a refused request, a lost socket and a `stop` look the same.
- `ask` returns `Answer::Paused` before it sends (`history.rs:455-457`): counted as an attempt, it costs a sole announcer under a host pause its `wanted` row, unasked.
- `sync.rs`, `pieces`: the `COUNT` and the cut stay inside the actor.

**Design.** `Report::Fetched { session, relay, missed, unsent, refused }` ends each fetch. `missed`: ids of a sent request that no admitted copy answered (`EOSE`, a `CLOSED` other than `rate-limited:`, silence, a lost socket). `unsent`: ids of a request never sent (host pause, failed dial) or refused (`docs/spec/collect.md#backoff`). `refused`: a refusal or the pause stopped it, not a failed dial. No `Fetched` after a `stop`. `Report::Piece { session, window, count, need, have }` per reconciled piece; `count` is `None` without a `COUNT`. Two lanes (`docs/spec/code.md#compile-rule`): `collect/admit.rs` matches `Report` with no wildcard, so both variants join its arm of `Need` and `Have`. Out of scope: their use.

**Acceptance**
- [ ] `fetch::reports_missed`: a replay relay serves 1 of 3 asked ids: the 2 others are in `missed`, none in `unsent`; oracle: its served list
- [ ] `fetch::hostile_answers_split`: a request that the host pause stops reports all 3 in `unsent`, and the replay's request log has no `REQ`; a `CLOSED rate-limited:` gives `unsent`, both with `refused`; a failed dial gives `unsent` without it; a socket lost after the first `EVENT` gives the 2 unanswered in `missed`; a copy with a bad signature or of an id not asked answers nothing; 1,200 ids whose second chunk is refused for rate give chunks 2 and 3 in `unsent`, no id in both lists
- [ ] `fetch::stop_reports_nothing`: a `stop` while the request is open: no `Fetched`
- [ ] `sync::reports_pieces`: a window that `COUNT` cuts into 3 gives 3 `Piece` reports, newest first; each `count`, `need` and `have` equals the test's own count in its bounds
- [ ] `sync::pieces_tile_window`: a proptest over windows and refusal points of a replay relay without `COUNT` that answers `NEG-ERR blocked`: the `Piece` reports of an `ok` session have `count` `None` and tile the window with no gap or overlap
