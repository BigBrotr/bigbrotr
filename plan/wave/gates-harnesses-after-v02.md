Title: The density and write-path harnesses run on the dev commit that holds every v0.2 merge
Type: Task
Milestone: v0.2
Lane: gates
Depends on: #599, #600, #601, #602, #605, #606, #607, #611, #1257

**Goal.** Both study harnesses run on `dev` with every v0.2 migration and the v0.2 writer, before the v0.2 close.

**Context.** This issue does the work of #1191 (the leftover of the second box of #603, "Hardening v0.2: gates"). #1191 had no `Depends on:` line, so `tools/next` gave it as READY while v0.2 had open issues. The `Depends on:` line here makes it wait for the last v0.2 merge: each "Hardening v0.2" issue of a lane with open v0.2 issues waits by its end terms for every other open v0.2 issue of its lane, also a leftover published later (`tools/next`, "end of stage"); #1257 changes `tools/longrun`, which the first box runs. Not waited for: the `Study:` issues (#524, #950, #955, #1311): a plan PR changes no code that a harness runs, and a code change that a study asks for is a new issue of a lane above. The Hardening issues of `gates` (#603) and `store-schema` (#609) are closed: a v0.2 issue of those lanes published after this file has no end term here, so the third box checks the milestone at the claim. The 3 h window of study #526 is #1319 (v0.3).

**Design.** Queue `tools/longrun density` on the commit; run `gates/write-path/run <option> --minutes 10` for each option, one at a time, on the same commit. A harness that fails on a v0.2 table, migration or writer change gets its fix in `gates/` in this PR, with a test that fails before it. An open v0.2 issue at the claim that is not in the third box: label this issue `blocked`, comment its number, end. The wait for the density log is `needs-time`. Out of scope: the studies' results, any change outside `gates/`.

**Acceptance**
- [ ] On the commit, `tools/longrun density` starts and its log has the line `rows N`
- [ ] On the same commit, `gates/write-path/run A`, `K` and `N` each print `chain_p95_ms N`, and none prints `NOT VALID`
- [ ] The PR names the commit and the output of `gh issue list --milestone v0.2 --state open` on the day of the runs: only #612, this issue, `Study:` and `later` issues
