Title: A NIP-77 session covers the pieces that it finished, and the unserved ids of a window get one verdict over all its sessions
Type: Bug
Labels: correctness, critical
Milestone: v0.3
Lane: collect, net, store, measure, web, core
Depends on: #2270, #2556, #2555, #2135

**Goal.** However small the room, a NIP-77 window comes to its end, and its unserved ids get one verdict; a relay that announces what it does not serve still ends `violation`.

**Context.** Rules: `DECISIONS.md`, "A NIP-77 session covers the pieces" and "An id that a relay announces by NIP-77". Probes: `/work/scratch/review-2578/probes.patch`, `/work/scratch/unserved-probe/probe9.patch`.

**Design.** collect answers `Report::Need`: piece taken or not, and the room left; `pieces()` sizes by it. The cut is never read from the status: the session ends `ok` with its stretch, and only `Tally::end` makes that `no_credit`. The cut rows above come from `sessions` and from ends not acknowledged yet (`held_back`). The actor reports the sample; collect answers with more ids or the end. A `neg` `no_credit` keeps its window in the writer (`SessionRecord`), the chart (`form`) and load-test row 0 (`exempt`, `judged`). The replay relay gets a mode: events announced and not served.

Out of scope: pieces of a session that the relay ended.

**Acceptance**
- [ ] `neg::cut_session_covers_its_pieces`: 5,000 ids, room 500, with and without `COUNT`, a restart between: each stretch starts right below the last, the final session is `ok`, each event comes once; with `COUNT` at most 7,500 ids named. A second with 2,000 ids is covered, one with 3,000 paged. A cut session whose bodies stop at credit 0, a host pause or a clean stop covers nothing; its stretch is asked again
- [ ] `neg::one_verdict_over_sessions`: 1,200 events served, 12 ids not: covered, `missing` 12 in all: in one session, cut with a restart between, and cut while the row above waits for a cold row. With 13 the last session is a `violation` each time
- [ ] `neg::second_relay_brings_the_bodies`: before the restart another relay serves the 12: same result, no sighting of them. Or the whole window: covered, whether the sample meets one or not
- [ ] `neg::made_up_ids_end_violation`: one id in ten made up, room 500: `violation` once 100 are unserved
- [ ] `unserved::rule_table`: 9 and 10 ids, 99 and 100 in a cut session; 1% and one more; sums over cut rows, a gap ends them; an id in two pieces, one local in another; 9 and 10 failed of the 20; 50 and 51 of 5,020 asked, 10,000 known
- [ ] The rules in `collect.md`, `data.md`, `flow.md`, `api.md`, `security.md`, `code.md` (`Advertise`, `AdvertisePopular`); the new rule in `spot::need_sample_not_served_is_violation` (now `spot::failed_need_sample_asks_on`), `row0_unserved_needs_an_ok_session`, "all or nothing" (`web/chart.rs`)
