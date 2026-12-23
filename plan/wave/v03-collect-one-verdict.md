Title: A NIP-77 session covers the pieces that it finished, and the unserved ids of a window get one verdict over all its sessions
Type: Bug
Labels: correctness, critical
Milestone: v0.3
Lane: collect, net, measure
Depends on: #2270, #2556, #2555, #2135

**Goal.** However small the room, a NIP-77 window comes to its end, and its unserved ids get one verdict, also after a restart and beside a second relay; a relay that announces what it does not serve still ends `violation`.

**Context.** The rules and numbers: `DECISIONS.md`, "A NIP-77 session covers the pieces" and "An id that a relay announces by NIP-77". Today `Tallies::cut` makes a session cover nothing, `Tally::end` (`scheduler/unserved.rs`) counts against its need ids, and `spot` (`crates/net/src/actor/history/sync.rs`) ends `violation` at one sampled id. Probes: `/work/scratch/review-2578/probes.patch` (8), `/work/scratch/unserved-probe/probe9.patch`.

**Design.** collect answers `Report::Need`: the piece taken or not, and the room left; `pieces()` sizes by it. At its start a session gets the cut rows right above: their last length for the actor, their sums for the `Tally`. The actor reports what came of the sample; collect answers with more ids or the end. The metric counts a need check `failed` when the rule fails. The replay relay gets a mode that announces events it does not serve.

No new column. Out of scope: pieces of a session that the relay or network ended.

**Acceptance**
- [ ] `neg::cut_session_covers_its_pieces`: 5,000 ids, room 500, with and without `COUNT`, a restart between: each stretch starts right below the last, the final session is `ok`, each event comes once; with `COUNT` the relay names at most 7,500 ids. A second with 2,000 ids is covered; one with 3,000 goes by pages
- [ ] `neg::one_verdict_over_sessions`: 1,200 events served, 12 ids not: covered, `missing` 12 in all, in one session and cut with a restart between. With 13 the last session is a `violation` both ways
- [ ] `neg::second_relay_brings_the_bodies`: before the restart another relay serves the 12: same result, no sighting of them. Or the whole window: covered, with a sample that meets one of the 12 (`missing` 12 in all) and one that does not
- [ ] `neg::made_up_ids_end_violation`: one id in ten made up, room 500: `violation` once 100 are unserved
- [ ] `unserved::rule_table`: 9 and 10 ids, 99 and 100 in a cut session; 1% and one more; sums over cut rows, a gap ends them; an id in two pieces, one local in another; 9 and 10 failed of the 20; 50 and 51 of 5,020 asked, 10,000 known
- [ ] The rules in `collect.md`, `data.md` (also `#samples`), `flow.md`, `api.md`, `security.md` and `code.md` (`Advertise`, `AdvertisePopular`); `spot::need_sample_not_served_is_violation` becomes `spot::failed_need_sample_asks_on`
