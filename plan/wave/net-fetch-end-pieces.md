Title: A body fetch ends with the ids it did not get, and a NIP-77 session reports each piece with its bounds and COUNT
Type: Task
Labels: critical
Milestone: v0.2
Lane: net, collect

**Goal.** `Handle::fetch` ends with one report of the asked ids that no admitted copy answered, and a NIP-77 session reports each piece of its window with its bounds, its `COUNT` and its need and have counts: collect counts each failed fetch attempt, and `relay sync --dry-run` prints its plan.

**Context.** The work of #1377 (2 boxes, lane net only); checked on `dev` 94fac5a:
- `crates/net/src/actor/history.rs`, `fetch`: only `Report::Copy` of the served ids, and no end; a body not served, a refused request, a lost socket and a `stop` look the same to collect. `docs/spec/collect.md#nip77`: an id leaves `wanted` after 3 failed attempts.
- `crates/net/src/actor/history/sync.rs`, `pieces`: the `COUNT` and the cut stay inside the actor; the dry run of `docs/spec/collect.md#nip77` prints them.

**Design.** Two new `Report` variants. `Fetched { session, relay, missed }` ends each fetch: the asked ids that no admitted copy answered, the ids of chunks never sent included; none after a `stop`, which is no attempt. `Piece { session, window, count, need, have }` per reconciled piece; `count` is `None` without a `COUNT`. Two lanes by the compile rule (`docs/spec/code.md#compile-rule`): `crates/bigbrotr/src/collect/admit.rs` matches `Report` with no wildcard arm; both variants join its arm that ignores `Need` and `Have`. Out of scope: their use (#collect-scheduler-runs, #app-relay-sync).

**Acceptance**
- [ ] `fetch::reports_missed`: a fetch of 3 ids of which a replay relay serves 1 reports the 2 others; oracle: the served list of the replay relay
- [ ] `fetch::hostile_answers_missed`: a first request refused by the host pause reports all 3; a socket lost after the first `EVENT` reports the 2 unanswered; a copy with a bad signature and a copy of an id not asked answer nothing; a fetch of 1,200 ids whose second chunk is refused reports chunks 2 and 3
- [ ] `fetch::stop_reports_nothing`: a fetch stopped by `stop` while its request is open sends no `Fetched`
- [ ] `sync::reports_pieces`: a window that `COUNT` cuts into 3 gives 3 `Piece` reports, newest first; each `count`, `need` and `have` equals the test's own count of the replay set in its bounds and of the `Need` and `Have` ids there
- [ ] `sync::pieces_tile_window`: a proptest over windows and refusal points of a replay relay without `COUNT` that answers `NEG-ERR blocked` until it halves: the `Piece` reports of an `ok` session have `count` `None` and tile the asked window with no gap or overlap
