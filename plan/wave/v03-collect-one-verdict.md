Title: The unserved ids of a NIP-77 window get one verdict over all its sessions, also after a restart and beside a second relay
Type: Bug
Labels: correctness, critical
Milestone: v0.3
Lane: collect, net, measure
Depends on: #2270, #2556, #2555

**Goal.** However many sessions a NIP-77 window takes, with a restart or another relay in between, its unserved ids get one verdict; a relay that announces what it does not serve still ends `violation`.

**Context.** The rule and its numbers: `DECISIONS.md`, "An id that a relay announces by NIP-77 and does not serve by id". Today `Tally::end` (`crates/bigbrotr/src/collect/scheduler/unserved.rs`) counts against the need ids of its own session, and `spot` (`crates/net/src/actor/history/sync.rs`) ends `violation` at one sampled need id not served. After a restart the need list is the rest and every unserved id. Probes: `/work/scratch/review-2578/probes.patch` (8), `/work/scratch/unserved-probe/probe9.patch`.

**Design.** `Tally::end` takes the session's `remote_ids` in place of its `need`, less the need ids that the relay named twice; the row holds that number. The actor reports the sampled need ids not served and judges them no more. collect counts them, and below the rule gives the actor the other known need ids (no `restricted` kind), up to 500 a request, 3 attempts; they write no `samples` row (no random sample). The replay relay gets a mode that announces events it holds and does not serve them.

No new column; nothing kept between sessions. Out of scope: the finished pieces of a cut session (#2118); there the sums of this rule go over the pieces that the session covers.

**Acceptance**
- [ ] `neg::one_verdict_over_sessions`: 1,200 events served, 12 ids not: `ok`, `missing` 12, in one session, and cut in two with a restart between; each event comes once. With 13: `violation` both ways
- [ ] `neg::second_relay_brings_the_bodies`: the same 12; before the restart another relay serves them and the first relay begins to serve one: `ok`, `missing` 11, on the first relay a `req` sighting of the one and none of the 11
- [ ] `neg::made_up_ids_end_violation`: 40 made-up ids, room for 20: with 100 events already seen there `violation` by the 1%, with 5,000 by the half
- [ ] `unserved::rule_table`: 9 and 10 ids; exactly 1% and one more; a need list of only unserved ids; an id in two pieces; a cut session with half of its ids failed, and one more
- [ ] `neg::failed_sample_asks_the_rest`: 30 known need ids, 12 not served, a set of 2,000: `ok`, `missing` 12, 18 `req` sightings; 3,000 known, none served: `violation`, no id asked after the sample
- [ ] `collect.md`, `data.md#sessions`, `api.md` and `flow.md#metrics` state the rule, with `Spec change:` lines
