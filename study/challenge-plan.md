# What is wrong with the plan, the guide and the tests

31 December 2026, by a reader who took no part. Read: plan.md, how-to-write.md, testing.md, decisions.md, final-conflicts.md, lead-answers.md, theme-a, theme-c, theme-g (sections 2 to 6), parts of theme-e and theme-f, final.tsv (names, verdicts and trials of all rows; whole rows where cited), LOOP, ROADMAP, AGENTS, EXIT, the open issues (heads, open boxes, last comments), the code lines that are cited. Nothing was built, run or asked of staging.
**M** = measured by the source that is named, **C** = computed here from such numbers, **J** = my judgement.

## The answer first

- **Branch: yes, `next` is right.** But not as the plan has it now: the gate cannot decide, the staging record does not come over, and nothing large runs the new code before the end.
- **Work form: lead, authors, readers, no coordinator.** With a state on disk, a way to merge that needs nobody, and two readers for what writes, removes or guards.
- **"Go" is not safe today.** Faults 1 to 7 must be repaired in the text first. That is text and set-up, not product code.

---

## 1. The faults, by weight

### F1. The gate cannot decide (plan.md, 3)

**a. It compares unlike things.** The old side runs over 30 statistics, census, audits and NIP-77. The new side has one statistic and pages of history. "CPU and bytes clearly lower" and "code clearly smaller" are then true whatever the new code is worth.

**b. Compared fairly, the study's own numbers promise almost no gain here.** In 10 h 20 min PostgreSQL wrote 103 GB, nearly all of it journals, and the record with its merges about 860 GB (M, #3066). So without journals the path writes about **11 % less** (103 of 963, C). The large waste, 250 GB of working tables and 151 GB of spills, is in the statistics and not in this path. For CPU, 56,000 of the 76,600 s that collect reads are "is this event there already?" (M, #2640), and that question stays (item 2.14). An honest gate fails on "clearly", a dishonest one always passes.

**c. One day is too short for a statistic.** A day is counted after its UTC end. The statistic of the model part, the arrival spread, waits 8 days (`waits_days: 8` in `questions/arrival_spread.rs` of `3102-count`).

**d. "No event missing without a reason" has no procedure.** Two collectors connect at different seconds, so many events will differ. Nobody can give reasons by hand.

**e. "Nobody is asked twice" is not true, and it costs live.** Old and new both ask the twenty relays. Staging loses their arrival times for a day, and these cannot be had again (`DECISIONS.md` l.14).

**f. A mixed result has no rule.**

**Put in, in place of the gate:**

> **The gate has two halves.**
> **1. Made relays** (`crates/replay`), the same script for both: live, history by pages, a relay that cuts, one that refuses, a stop after each step, a kill, a power cut. Old and new each run in an empty installation with the same relays. In the old one everything is off that the new one does not have; what cannot be off is taken out by table and by statement.
> **2. Twenty real relays for two nights.** They are relays that staging reads by history and not live, so no arrival time is lost. Old and new ask them one after the other, not at once.
>
> | Measured | By | Passes when |
> |---|---|---|
> | Right | The pairs (relay, event) of the script against the record; on real relays only pairs inside a time that the new one **claims** | 0 missing, 0 extra. The seconds that the new one claims are at least those of the old one |
> | Bytes for each stored event: `events`, `sightings`, `sessions`, locators, new and merged (`system.part_log`), and the log of PostgreSQL | The lead, one script, both sides | Record: at most 1.1 times the old one. PostgreSQL: at most a tenth of the old one |
> | CPU for each stored event, by statement (`system.query_log`) and by process | The same script | At most 1.1 times the old one |
> | Code: a list of files of the old side, written **before** the first line | `git ls-files` and one counter, without tests and comments | At most two thirds |
> | Clear | A reader who has not seen it gets six stops, and writes what is lost, what is asked again and who repairs it | Five of six right, from the code alone |
>
> The numbers are start values of the lead and stand before the path is begun.
>
> **A mixed result.** Something lost or falsely claimed: no pass; repair; the same cause a third time ends the trial. Right, but dearer: find the statement, take the fallback of its trial, measure once more. Right and as dear as before, but smaller and clear: **pass**. The gain in CPU and disk is asked again at the end of the statistics, where it must come. Right, but not smaller: no pass, back to the parts. Not understood: write it again and take a new reader; that alone does not send us back.
>
> The statistic of the first path is "events by day and kind". It counts the day after midnight, so the run holds two midnights.

### F2. The way over for staging loses the record (plan.md, 5)

The plan attaches `events` and `sightings`, "so no relay is asked again". That is not true.

- What was read of a relay stands in **`sessions`**. Without it every window is open and every relay is asked again.
- `sightings.relay` is a number (`UInt32`, "registry id") that only the registry in PostgreSQL and `relays` explain. Without the same numbers each sighting names a wrong relay.
- What happens once and is not in the plan: `checks`, `rounds`, `relay_state_log`, `transitions`, `retention`, `samples`, `alias_tests`, `docs`, `certs`, `imports`, `relay_canon`, `config_log`, `kind_lists`, `headline_log`, `deletion_log`.
- "Attached" needs equal columns. `events` changes by rows that are already decided: the levels are three (2.25), and the search column leaves if T9 holds. `sessions` gets real columns (2.26).
- `sessions` of today also hold claims that are false (F6).

**Put in, in place of section 5, first paragraph:**

> **The record is copied, not attached.** One statement for each table and month (`INSERT … SELECT` into the new form), so any change of a column is allowed. `/data` has 5.4 TB free, and both stand side by side. The list of tables is made in the first path: each table of the old record is *copied*, *counted again* or *left out, with its reason*. The registry keeps its relay numbers. `sessions` go over only where the claim is true by the rule of #3127; the rest is asked again.
> **Tried early:** the copy of one month with its sessions runs right after the gate. The new installation then asks no relay for that month, and answers ten questions as the old one does.
> **The way back:** the old one starts again and asks for the gap. The arrival times of that week are then only in the new record, which is kept.

### F3. Nothing large and nothing real runs the new code before the end (plan.md, 4 and 5; testing.md, places 5 and 6)

Way C gives faults of size and of real relays to staging and the witness. Of 26 finds of staging 17 were size and 6 were relays (testing.md, 1). But staging runs the **old** product until section 5, and the old product stands still. So for the whole build these two places watch the wrong program. All walls of size come together, on the day of the change.

**Put in, after the gate:**

> **A second installation, `next-live`, runs from the day of the gate and never stops for long.** It takes each green state of `next` once a day. It has 200 relays that staging does not hold live, and one heavy month of staging copied in (F2), so nightly work meets real size. The witness listens beside it one hour each week and after each change of collect. The lead reads its status, memory, slowest statement and bytes for each byte kept each day. No subject is done before it has run there for two nights.

### F4. Five trials come too late, and three are not possible or not enough as written (plan.md, 2)

The first path is to be "in the final tables". T3, T6, T9, T10, T12 stand under "before that part", but they decide exactly this:

| Trial | Decides | When |
|---|---|---|
| T3, size of a batch of history, month buffers | the writer | before the path |
| T9, search in a table of its own | a column of `events` | before the path |
| T10, form of "is it there?" | the largest CPU cost, granule and parts of `id_index` and `sightings` | before the path |
| T6, hidden kinds in the key | `id_index`, `tags`, `by_author`; it waits for T8 (final-conflicts 8) | after T8, before the path |
| T12, start on a cold disk | whether what is known may live in memory only | with T1 |
| T4, one statistic | the frame of the statistics, not the path | may run beside the path |

- **T8 has nothing to compare with.** The 1,000 filters were measured for two *new* forms, both with a limit of rows. "Not measured: the same filters on the build that runs" (#2947, 10:45), because it asks for a token. `decisions.md` A2 gives the number 352 to today's form; that is a mistake. Without today's numbers "if it fails, keep the estimate" cannot be judged. **Put in:** *"T8 measures today's build too; the lead makes the token first."*
- **T1 with 38 cuts is too thin.** No loss in 38 cuts only says "under 8 %" (95 %, C). **Put in:** *"300 cuts on two file systems: under 1 %."* The tool is there (`tests/load/power-cut`), and its form `history` is already close to the three steps. The kill after each step for **live**, with three batches on their way, needs a small writer first; the table must say so.
- **T2** says "in 100 tries": that is "under 3 %". The two holes are orders and not chances. **Put in:** *"Each order of the two holes is forced by a stop at a named step; no try by chance."*
- T14 and T15 are in no other document. T15 needs a changed collect (small buffers, large for few), so it is a trial with code.

### F5. The order hides needs (plan.md, 4)

| Hidden need | Evidence | Repair |
|---|---|---|
| **A removal as a rule** is subject 6, but the writer reads it when it takes its number | theme-g, 3: the check is in the transaction of the number | The rule and its check are in the first path. Subject 6 only cleans |
| **Settings, engine users, compose** are subject 7, but each subject must run | 106 keys, the users in the configuration (#3114) | The table of keys, one applied file, the users and `compose.yaml` are in the first path. Each subject brings its keys as plain values. Subject 7 is the talk with the person: `init`, `config check`, upgrade, alerts |
| **The relay map**: each count is by canonical relay | `live_arrival(map = …)` in the model part; aliases move counts (4.10) | The table and its reading are in the first path, with an empty map. Subject 2 fills it |
| Statistics of **relays** (census, reach) need the checks of subject 2; what disappears needs the audits of subject 1 | 4.34, 4.35, 4.42 | Subject 3 begins with what is published and who writes; relays after 2; what disappears after 1 |
| **The rank** has no subject. Lists put known keys first | #3063, rule 3; 4.40 | Into subject 3, second place |
| **Collecting "all relays"** needs the list that subject 2 makes, and both spend the same connections | 1.33, 2.38 | The fixed parts (census 10, live 30, history 20 an hour) are written before both. Collect uses the seed list until 2 is done |
| **"Removed" is not "absent"**: asking and pages must say it | theme-g, 4 | The answer has the word from the start; the rule of the first path gives it |
| **Backup** is subject 6, but `next-live` holds arrival times from day one | l.14 | Backup and restore come right after the gate |
| **Storing beyond the path** has no subject at all: disk guard, brake, levels, merging of old months, search index | 38 rows of final.tsv have the part "storing" | A subject of its own, see below |
| Who may read (restricted kinds, tokens) | subject 4, but one page is served in the path | The path serves on 127.0.0.1 only |

**Put in, in place of the table:**

> | # | Subject | Needs | Beside |
> |---|---|---|---|
> | 0 | Ground: branch rules, CI, texts, guards, test kit, the lists, trials | - | |
> | 1 | The first path, with keys, users, compose, the relay map, the rule of removals. Gate | 0 | |
> | 2 | Storing whole: disk guard, brake, levels, old months, search; backup and restore; the copy of one month of staging | 1 | 3, 4 |
> | 3 | Collecting whole | 1; the parts of the connections | 2, 4 |
> | 4 | Relays | 1; the parts of the connections | 2, 3 |
> | 5 | Statistics: published, who writes, rank; then relays (4); then what disappears (3) | 1 | 6 |
> | 6 | Asking | 1; the rank for its default order | 5 |
> | 7 | Pages and terminal, one subject after the other | 5 and 6 for each page | 8 |
> | 8 | Cleaning after a removal, export, import | 2, 5 | 7 |
> | 9 | The person who installs: `init`, `config check`, upgrade, alerts, guide | 7, 8 | |
>
> At most three subjects are open at once. Each row of final.tsv gets the number of its subject before "go".

### F6. The model part is not on `dev`, and three open pull requests are forgotten

- The brief and the guide speak of a finished model part on `dev`. It is **not there**: no `questions/` folder and no `counted.rs` in b09c0d1881. It is the branch `3102-count` (39 commits, 173 files, +8,058 −2,871), in its *first* form. The form that was decided is a trial in `3102-form`, under `trial/`. No pull request is open.
- Reusable on `next`: the files of its table, about 3,160 lines (C). The 303 lines of bridges fall away there. That is a real gain of the branch, and the plan does not name it.
- **#3127 is a fault of the record**: on `dev` a set that the relay cut "passes as whole", 16 of 54 relays measured, and the month counts as covered. It is a draft, 101 commits, 121 files. `final.tsv` 1.9 even names it as its first step. If it stays out, staging goes on writing false claims, and F2 carries them over.
- #3126 repairs a false table (#3107). #3131 is the first story of the test world.

**Put in, as section 0:**

> **Before the tag.** #3127 is read and goes into `dev`, and staging runs it: it is the one open repair of what we claim. #3126, #3131 and `3102-count` do not go into `dev`; their pull requests are closed with one line that names the subject that takes them. Moved into `next`: from #3127 `net::proof` with its test; from `3102-count` the frame of a count and of a question, in the form of `3102-form`, without bridges; from #3131 the relays and the clock. Then the tag, on the commit that staging runs after that.
> **Moved, read again:** event check, address rules, dial guard, NIP-77 set, the pages of a request (`net/src/walk.rs`), PageRank, tables and codecs, the statements of the statistics, `crates/replay`, design system. **Written again:** the writer, relay and session, census rounds, every surface, removal, settings. A subject adds to this list before its first line.

### F7. On `next` nothing runs, nobody may merge, and the guards are gone

- `ci.yml` runs on a push to `dev` only. The night job of GitHub runs on the default branch only. So "CI on each push to `next`" and the whole night list of testing.md do not exist.
- An agent that starts in the repository may not run `gh pr merge`, `gh workflow run` or `git tag` (`.claude/settings.json`). "Green means merge" then waits for the lead each time.
- An agent that starts in `/work/src` has none of these guards, since the kit loads only from its start folder (workspace `CLAUDE.md`). Item 8.9 says that the guards stay.
- "It starts nearly empty": the settings call `.claude/hooks/protect-tests.py` with `onFailure: block`. Without that file every command is refused.
- "Closes #N" closes an issue only on a merge into the default branch.
- `dev` stands still, but its night job goes on and opens issues for flaky tests.

**Put in, as the first work of the lead:**

> 1. A branch rule for `next`: pull request, one required check, squash; auto-merge is on. The author asks for auto-merge when the reader has said yes, and GitHub merges when it is green. The deny list allows only `gh pr merge --auto` into `next`.
> 2. A short `ci.yml` for `next`, on push and pull request. The night run is started by the service of the lead that starts the tries today. The night run of `dev` keeps only the known advisories.
> 3. `.claude/`, its hook, `AGENTS.md` and the text of the work are in the **first commit** of `next`. All authors start in a clone of `next`.
> 4. The lead closes issues by hand, with the link of the merge.

### F8. The best oracle is thrown away (plan.md; testing.md, 4)

LOOP says today: the new tests run first against the old code. #3102 did better: old and new count on the same 7,241,502 events, 0 rows differ. testing.md gives up the comparison of statistics with a second statement, and the plan does not say that old and new are compared on the same record. But the old product is the only thing that knows all the rules that nobody wrote down, and it is there only now.

**Put in, into section 4:**

> **Before a subject is done, old and new answer on the same record.** Statistics: the old and the new count of the same two days and one month, row by row. Asking: the same 1,000 filters, `REQ`, `COUNT` and pages. Relays: the same checks give the same verdicts. Collecting: the same made relays give the same claims. Each difference is a repair, or one line that says why the new one is right. This is a proof done once, by a script that is thrown away, and no test that stays.

### F9. The stop kit and its trial miss the dearest class (testing.md, 3 and 4)

- "A stop is a refused statement or a dropped connection." The faults that made fence, token, mark and pause were another kind: **the statement goes on after its writer is dead** and lands 6.7 to 47.5 s later (#1454, #1494), or a writer comes back (#1500). This decides T1, T2 and `complete(n)`.
- The trial of five faults (T14) tests none of these. Its five were chosen by the author of way C, which is what testing.md holds against way B.
- testing.md wants the plain model "written by somebody who did not write the rule" (#3121: green tests, four faults that three readers found). plan.md says "one author … from the first line to the last test". Both cannot hold.

**Put in, testing.md:**

> **A stop has four forms:** refused before it is done; done, but the answer is lost; **done later, after the next start** (the kit holds the statement and lets it go); the writer sleeps and comes back. Each list of steps runs with all four.
> **The trial takes twelve faults,** two of each kind of part 1, drawn by lot from the 131 by somebody else. #1494 is always one of them.
> **The reader writes the model of a rule**, or its table of cases, before reading the code of the rule.

### F10. Rule 1 of the guide decides wrongly for promises, and "nobody uses it" is true of all

Rule 1: who needs it, what is lost, how often. "No answer, no code." There are no users. So "how often" has no answer for most features, or the author invents one. See the three cases in part 2. **Put in, at the end of rule 1:**

> Three kinds of need, and each has its own proof. **A promise** (nothing false is said, what is private stays private, what was removed stays away, a backup comes back) needs no frequency: ask only for its cheapest form. **A fault** needs how often, and what it costs when it comes: a restore once in years is worth much. **A feature** needs one sentence that a stranger says after using it, or its place in the seven subjects (#3063), since we have no users to count. The verdict of `final.tsv` stands; an author who finds a reason against it asks the lead.

### F11. The two lists do not exist

"Two lists stand beside the work from the first day." The first is final.tsv, but its parts are not the subjects of the plan. The second, *real faults*, is a line in N.28 with eight numbers "and the later ones". The faults stand in #3038 (40 open boxes), #3082 (12, and long lists in comments), #2655 (31), #3063 (41), #3068 (35), #3066 (16), #3098 (16), #2947 (22), and in branches. One fresh author will not find them. **Put in:**

> **Before "go": `faults.tsv`,** one line for each: number, what a person saw, kind (part 1 of testing.md), subject, place of its test, or "its mechanism is gone: how the new form excludes it". It takes the 131 of testing.md and every open box of the issues above. A box that names a mechanism that goes is struck there, not forgotten.

### F12. One reader is too few for what writes and what guards

Readers found 68 of 131 faults, and 32 of 40 of order (testing.md, 1). It says itself: "saving reads would be a bad trade." The plan has one reader for each subject, and a subject is far more than one pull request. Who repairs also changed (LOOP: the reader; plan: the author), with no reason. **Put in, section 7:**

> A subject goes in as several pull requests, each a thing that runs. Each has one reader. **Two readers, who do not see each other's notes,** for: the writer, claims, removal, restore, the copy of staging, access, bytes of strangers. The reader repairs what is small, with a test; a repair in one of these places is read by the other reader. A wrong form goes back to the author.

### F13. testing.md and final.tsv were never brought together

final-conflicts.md says it: testing.md was not there yet.

| Point | testing.md | final.tsv | Take |
|---|---|---|---|
| Mutants | each week, the crate that changed most | 8.8: by hand, one file of core. 2.5 to 4.8 h for 50 (decisions P2) | final.tsv |
| States | six records | 8.17: three or four | the states of a table of questions × states; a cell that cannot differ stays empty |
| Shared data | place 2: events written in each test, a database each | guide 11: "many cases share one filled database" | testing.md; guide: *"Questions share a filled database. What writes has its own, and many cases in it."* |
| Stories | 5 at each push | AGENTS: about ten | 5, all ten at night |
| Seconds | about 7,000, "no goal" | decisions P11: the sum may only fall | each pull request says its seconds |

### F14. Open choices at which an author stops

Decide these before "go"; where a row says "owner = yes" in final.tsv, "go" must mean yes to the form that is written there. There are 15 such rows: 1.9, 3.18, 3.35, 4.14, 4.36, 4.41, 5.28, 5.29, 5.33, 6.23, 6.37, 7.36, 8.9, 9.2, 9.44. **Put in:** *"'Go' takes the form of final.tsv for these 15."*

- The designs of storing (#3066) and session (#2655) still build on files as journal. The study made that void, and no new page exists. Census, upkeep and settings have none ("not written yet", #2640).
- Which 13 questions and seven subjects: the list "all that the record can tell" is the first step of #3063 and is not begun.
- Crate cut: #2640 has ten crates. The plan does not say whether it holds.
- "The model part fixes the style of all others" (LOOP): the plan has no model any more. The first path must take that place: *"The first path is the model; no other subject begins before the lead would show it."*

### F15. Smaller faults

- **"The old code is gone" at the end, and staging moves before:** repairs of the last weeks go to `next` alone. Say so.
- **"0.1.0 is the first release"**: #2095 names proofs that the plan drops without a word (ten runs, SELinux, arm64, smallest machine). See the table of issues.
- **Sentences of dev become false:** LOOP, ROADMAP, AGENTS and `DECISIONS.md` l.16 and l.18 still say "0.1.0 first". One small pull request, else each new session follows them.

---

## 2. The guide, rule by rule

"Shown" = the file and line show what the rule says; I opened each.

| Rule | True | Example | Helps a fresh author | Fault and repair |
|---|---|---|---|---|
| 1 Need first | in part | `marked.rs` has 422 lines, not 434 | no, for promises and features | F10 |
| 2 Worth what it saves | yes | shown (`open_epoch.rs:244`) | yes | It tells half. `live_journal` came because live waited 16 to 36 s for the disk (#2936). Who only drops it brings that back. Add: *"It also let live go on before the disk was sure. The three steps must keep that."* |
| 3 Who speaks goes after | yes | shown by the drill | yes | Not tried yet for live (T1). Say so. Say too that a count follows another way (rule 5) |
| 4 Make it impossible | too wide | prune lines shown; "two equal rows merge" is **false for `checks`, `relay_state_log`, `rounds`**: plain `MergeTree`, and `disk_sync.rs` says itself that a row "is there twice" there | yes, but it teaches T2 as a fact | *"… in every table that merges equal rows. Three census tables do not today; in the new form they do."* and *"This is trial T2; until it holds, ask the lead."* |
| 5 Twice needs no memory | yes | numbers in the issues | yes | none |
| 6 What the engines like | yes | `estimate.rs:128` shown | yes | "277 to 332 ms" is for `events`; 2 to 8 ms in the small indexes (theme-e). Add it, else one takes every estimate for dear |
| 7 A limit where it is used up | yes | `limit.rs:53` shown | yes | none |
| 8 Say it once | yes | shown: `event.html:10` counts `served`, `event.rs:117` `served + announced` | yes, the best example | none |
| 9 Never more than seen | yes | wrong words: "97 % only signed a relay list". 3,438,287 of 3,655,103 also signed a profile (#3063) | yes | *"97 % signed a relay list, nearly all of these a profile too; 0.6 % wrote a note."* |
| 10 One fact, once | yes | shown (`serve/src/web/status.rs:199`, `:209`) | yes | none |
| 11 Test from outside | yes | shown by #1227 and #2127 | yes | F13, row 3 |
| 12 Measure, then stop | yes | not on `dev`, though the head of the page says so. The form was decided at 08:31, the price on two days came at 10:16, and the page went from 38 to 56 ms | in part | Another good example: the two syncs, 0 of 38. Or say "the model part, branch `3102-count`" |

**Contradictions.** Rule 11 with testing.md place 2 (F13). Rule 1 with rule 2: "how often" against "what happens once may have a copy"; F10 repairs it. The first line, "if a point does not decide yours, use the first one", sends every hard case to the weakest rule. **Put in:** *"… ask the lead, in one line."*

**Three hard cases, by the guide alone**

| Case | The guide says | final.tsv says | Right? |
|---|---|---|---|
| 2.35 and 6.36, hidden kinds stand apart | Rule 1: nobody has ever seen a stranger use it (theme-g). Rule 2: twice the parts, 15 ms and not 9. So: leave it out | The promise stays, another form | **No.** It would drop a promise to people |
| 7.24, comparison of two to four relays | Rule 1: who needs it and how often: no user, no answer. "No code" | Stays, simpler: the clearest page for the stranger | **No** |
| 4.2, working copies of the day | Rule 6: written to be deleted, needs a number. 1,360 against 1,270 CPU s, and 15 GB (M). Rule 12: try it at 3 GB first | Goes, T4 | **Yes** |

With the text of F10 all three come out right.

---

## 3. The tests: way C

**It is the right choice**, better than A and B. Its places fit where the faults were. What would slip through, worst first:

| Class | Real fault | Why it slips | Repair |
|---|---|---|---|
| A write that lands late | #1494, #1500 | F9: no such stop | four forms of a stop |
| Size | #2270 (16 restarts in 22 h), #2252 | only on staging, which runs the old code | F3 |
| A relay does the unexpected | #2628 | the same | F3 |
| A fault between two tables of the statistics | #2744 | its case is planted, its brothers are not | F8, and each question in "restored" and "half built" |
| A rare combination in a count | the kind that `…_equals_direct` looks for | given up on purpose | F8: once, on real rows |
| Wiring | #2154 | five stories see only what they ask | after each story one general look: no column of a final row is 0 or empty in all rows |

**Over-built:** the weekly mutants; "random tests with 50 times more rounds" before a random test has found anything there; a second real relay program at night, before subject 3 needs it. **Not over-built:** seven places. Three of them are watchers that exist.

---

## 4. Is a new branch better than the parts in `dev`?

**The strongest case for the parts**
1. **Most of the gain needs no rewrite.** 53 of 426 items are "go", 221 are "same promise, simpler" (decisions.md). Taking the first out of `dev` takes days, and staging gains at once.
2. **The bridges were cheap.** The model part needed 303 lines of them.
3. **The way was tried and it worked:** 0 rows differ, the old suite stood below it, staging would run it next day.
4. **An empty place loses its only large installation** (F3), 6,117 tests as a net, and everything that nobody wrote down.
5. **Size is not cured by a new place.** The old product grew from 164,000 to 323,000 lines in a week, by the same agents with the same rules.
6. A part can be stopped any day. A branch at 60 % is worth nothing to the owner.

**Against it**
1. The change that matters most, storing with no journal, pause and fence, cuts through collect, census, import, removal and statistics at once, parts 4, 5, 6 and 8. In `dev` both forms would stand until the last one.
2. A part asks "how is this simpler?". The study shows that the gain is in "is it needed?".
3. The two written reasons against a branch are gone: `dev` no longer moves, and the branch runs from its first path.
4. Nobody uses the product, so for some time it may do less.
5. The new names, tables and tests need no bridge and no "until part 7".

**Judgement: the branch, medium sure.** Points 3 and 4 of the other side are its real price, and F3 and F8 pay most of it. Point 6 stays. So this must be in the text:

> **The branch can be stopped.** After each subject the lead writes one line: what the owner would lose by moving today. If two subjects in a row do not shorten that list, or the code of `next` passes half of the old one before the statistics are done, the lead stops new work and says so to the owner.

---

## 5. The work form

| | A. Old coordinator goes on | B. New coordinator | C. Lead, authors, readers |
|---|---|---|---|
| **For** | Knows all that happened; keeps `dev`, its queue and its train; opens again by itself (`tools/tick`) | Fresh; the lead stays free to measure and decide; can hold many authors | Shortest way from question to answer; no queue where at most three write; the one who judges reads the code |
| **Against** | Trained on parts, bridges, lanes, trains, all void on `next`; its rules live in a long history that is summed up again and again; it would steer by habit | Knows neither the old faults nor the reasons; one more place where detail is lost; needs the text of the work first, which does not exist | The lead is the only one who knows: when its session ends, all stops. It also measures, reads staging, tries and decides |
| **What breaks first** | It makes `next` into `dev` | It decides what it does not understand, or asks the lead anyway | Answers come late when more than three authors ask |

**Advice: C, also after the gate, with four conditions.**

> 1. **The state is on disk, not in a head.** One comment in #2640, written anew at each change: subjects, author and session of each, open questions, next step. Whoever opens it can go on.
> 2. **The lead's session is opened again by a service** when it ends, as `tools/tick --supervise` does for the coordinator. Authors that a limit cut go on with their own history.
> 3. **At most three authors at once.** With a fourth, or when an author has waited over an hour twice in one day, a coordinator is made: a **new** one, from the state on disk.
> 4. **The old coordinator ends its work on `dev`** (#3127, the tag) and then stops. It is kept, not deleted: it can be asked about an old fault.

What breaks in "one author, one subject": collecting, statistics and pages are too large for one context. The subject has one *owner*, who may hand a bounded piece to a second author with its promise in writing. An author who ends leaves the page of the subject and the two lists, so a new one can go on.

---

## 6. Every open issue, and where it goes

52 are open. Subjects are those of the table in F5. "Struck" = closed with one sentence that says why.

### Milestone `0.1.0` (it becomes the first release of the new product)

| Issue | Goes to |
|---|---|
| #565 release files, two machines | 9; list of parts later (O6) |
| #566 public image | owner, at the release |
| #927 the owner's installation | owner, after the release; depends on #922, so it is `1.0.0` |
| #2095 the release | written anew at the end. Its boxes: backup and restore on an empty host **before the gate**; crash drill in 1 and 2; smallest machine in T15 and 3; clean host, SELinux, alert in 9; ten whole runs struck |
| #2749 dashboard, 153 open boxes | false numbers to `faults.tsv`; the rest is read once against the seven subjects, then closed into 7 |
| #3038 strangers | the 5 M events of one relay (B2, B3): **now on `dev`**, since it kills collect. The fairness of groups to 3, the queue of candidates to 4, the shapes (N.27) to the test kit in 0 |
| #3082 known faults | rank A: **now on `dev`**, each checked first. B and C to `faults.tsv`. Mutants struck. Five fuzz targets: with the door that they read, 4 and 6 |
| #3097 page speed | 6 and 7: a promise with a number |
| #3107 large kinds left out | 5 and 7, from #3126; one line in `faults.tsv` |
| #3134 flaky, a kill in a piece | first show that no cut session says `ok`. If it does, it is a fault of the record: `dev`. Else struck |
| #3135 flaky, scrub | struck: scrub goes (3.24) |
| #3138 open session says 0 | 7, first story; `faults.tsv` |

### Milestone `The rewrite`

| Issue | Goes to |
|---|---|
| #2640 the whole | stays: the plan, the state, the register. Its bridges are struck |
| #2655 collector | 3. Its design is written anew without files |
| #2751 promises, rows 16 and 21 | 16 (memory for each service) to 1 and 9; 21 (jobs give way to live) to 2 |
| #2752 texts | each subject its chapter; the end |
| #2899 crates | 0: the cut of the crates is decided there; then closed |
| #2947 reads | T8, T10, then 6 |
| #3023 efficiency, 83 open boxes | read once: what is gone is struck, the rest to its subject. The measures become the daily read of `next-live` |
| #3055 made-up paths | 4 |
| #3063 statistics | 5; its first step, the list of all that the record can tell, before 5 begins |
| #3064 documents and settings | keys to 1, documents to 6, the talk with the person to 9 |
| #3066 storing and removing | T1, T2, T3, then 1; cleaning to 8 |
| #3067 export, import, doctor, backup | backup and restore to 2; doctor to 2 and 7; export and import to 8 |
| #3068 pages | 7; one page and its sheet in 1 (T11) |
| #3098 tests | 0 (kit, states, trial T14); its conditions to `faults.tsv` |
| #3099 repository | each subject; the last look at the end |
| #3102 model | its frame to 1, in the form of `3102-form`; then closed |

### Milestone `1.0.0`

| Issue | Goes to |
|---|---|
| #592 hostile relays | 3 brings the behaviours; closed with it |
| #922 freeze | stays |
| #944 two reviews | stays; its list of mechanisms is written anew |
| #1769 load test | stays; its short form after 3 on `next-live` |
| #2007 round trip | 8, as one story |
| #2009 crash drill | 2 (short form, T1), the 20 cycles stay in `1.0.0` |
| #2085 target disks | owner; stays |
| #2094 upgrade with 24 h | stays; after 9 |
| #2845 7 days and 72 hours | stays; "staging on 0.1.0" is the new product |
| #2926 design system | its first step with 7, the rest stays |

### No milestone

| Issue | Goes to |
|---|---|
| #3140, #3142 flaky, statistics | struck when the night run of `dev` ends. First read whether #3140 hides a wrong cut: then `faults.tsv` |
| #1673 live part as a state model | closed into 3 |
| #1926 idle history socket keeps a place | 3, one line |
| #1271 engine addresses of the dial guard | 3, one line |
| #1578 a repaired day keeps its old value | struck if the daily count goes (3.22) |
| #2184 `migrate --dry-run` | with the first real migration, after `1.0.0` |
| #2599 which window comes next | 7, with "how far the past is" (N.14) |
| #1039, #1187, #2302, #2303, #2486, #2711 | stay "later" |

**What falls through today:** the plan names none of the 52. The heaviest losses would be #3127 with #2655, B2 and B3 of #3038, rank A of #3082, row 21 of #2751, and the backup of staging, which decisions.md wants "before the gate" and plan.md does only at the change.

---

## 7. What I did not check

- No trial, no build, no staging. Which commit staging runs, and what hosted CI would take for `next`, I do not know.
- Which lines of rank A in #3082 are still open.
- The branches beyond their names, sizes and the files cited; the review state of #3127.
- databases.md and theme-b, theme-d whole; the comments of #2749, #3023 and #2095 one by one.
- The limits in the gate (1.1, a tenth, two thirds) are my start values, not measured.
