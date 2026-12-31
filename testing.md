# How the rewritten product should be tested

State: `dev` at b09c0d1881, 31 December 2026. Nothing was built or run for this page.
**M** = measured, **C** = computed from measured numbers, **J** = my judgement by reading, **E** = estimate.
Lines are those of today.

## The answer first

1. The faults of this product stand **between two steps, between two states, in wiring, and in size**. In my sample, 9 of 131 were first shown by one of our tests. Readers of the code found 68, staging 26 (J).
2. The seconds go into **doing too much for one question**. The largest group runs the whole statistics job to look at one table. Starting the engines costs less than a second.
3. My choice: each promise is tested at the cheapest place where it can break. Four places run at each push. Staging, the independent witness and the reader of a change are named parts of testing, with a rhythm.
4. The test world of #3098 has the right places. I would make its databases much smaller, keep few stories, and add what it leaves out: size, real relays, and a witness that has none of our code.
5. Expected: about 7,000 test-seconds for each push in place of 49,692 (C and E, range 5,000 to 12,000). This is a result of the form and no goal.

---

## 1. What faults did it have, and what found them

### The sample

I took the 1,500 newest closed issues. 306 have the label `correctness`.
- **127 of the 306 (42 %) are faults of our tests and test tools, not of the product**: 84 are named "flaky", 43 are others (M, by title).
- Of the product faults I took 131, from #1152 to #3138. I read the title and the first part of each, and searched the text for how it was found. I did not read all comments. For about 25 the finder is not said in clear words, and I inferred it.

### Kind and finder (J, one kind and one finder for each issue)

| Kind of fault | Reader | Staging | A person who uses it | While building | A red or new test | Load test | Witness | Test world | All |
|---|---|---|---|---|---|---|---|---|---|
| Order: a kill, a race, two steps in the wrong order | 32 | 0 | 3 | 0 | 2 | 3 | 0 | 0 | **40** |
| Size: memory, time or parts grow with real volume | 6 | 17 | 2 | 0 | 0 | 0 | 1 | 0 | **26** |
| A wrong number or word: zero for unknown, a claim that is not covered | 11 | 2 | 5 | 1 | 0 | 0 | 0 | 1 | **20** |
| The engine or the system does something we did not expect | 3 | 0 | 4 | 2 | 6 | 1 | 0 | 0 | **16** |
| A relay does something we did not expect | 5 | 6 | 0 | 3 | 0 | 0 | 2 | 0 | **16** |
| Wiring: built, tested, and joined to nothing | 11 | 1 | 0 | 1 | 0 | 0 | 0 | 0 | **13** |
| **All** | **68** | **26** | **14** | **7** | **8** | **4** | **3** | **1** | **131** |

Examples:
- **Order.** #1405: a kill between events and sightings; `doctor` was red for good. #2744: after a restore the day job wrote into empty tables and called them complete.
- **Size.** #2270: collect was started again 16 times in 22 hours. #2252, #2253: a read 100 times slower on a real record.
- **Wrong word.** #2519: "not found" for a stored event while the index was rebuilt. #3138: an open session says "found 0".
- **Engine.** #1406: old events in more than 100 months stopped the chain of every relay. #3109: the first change after a restore does nothing and reports success.
- **Relay.** #2628: Ditto serves an old version by id and does not list it, so its history did not move.
- **Wiring.** #2154: every session row said `pages: 0` and `remote_ids: 0`. The actor counted both, and nobody wrote them.

### Where each one could have been caught cheapest (J)

| Place | Faults |
|---|---|
| A pure function, with no engine | 22 |
| The program on one side of a socket, a false relay on the other | 18 |
| One real engine statement on a small database | 58 |
| The whole program, or two roles joined | 15 |
| Only real volume or real relays | 18 |

### What this says, and what it does not

- **The sample hides what tests catch.** A fault that a test stops before the merge gets no issue. So "9 of 131" does not say that tests are worth 7 %. It says what passed them.
- What tests stop can be seen in part in the red hosted runs. I looked at 28 (29 to 31 December). In 23 of them a test is named, 87 names in all, without two mass reds (281 and 28 tests). I read the messages of 8. Many are a changed text, column list or error word. Some are a real change of behaviour: windows of history, a lost lock, marks of a prune.
- **The tests looked where the author looked.** The 58 "one statement" faults needed no large test. They needed the *state* nobody thought of: a rebuild half done, a restore, month 101.
- **Size and real relays need staging.** 17 of its 26 finds are size. No test of thousands of rows shows them.
- **The witness is the cheapest strong check we have.** It has no code of ours. It found live covered at 69 % (#1227) and at 16 % (#2127). It has not run since 21 December.
- **A reader is a test.** Readers found 32 of 40 faults of order. Saving reads to have more tests would be a bad trade.

---

## 2. Where the seconds go

Hosted run 52935335569, all green: 6,117 tests, **49,692 test-seconds**, 8.1 s for a test (M). Eight tests run at once on each of 8 machines.

- 2,554 tests take less than 1 s and together 264 s: half a percent.
- 414 tests take more than 30 s and together half of all.
- On 20 December it was about 1,600 tests with 6,000 to 7,000 s. **The count grew 4 times, the seconds of one test 2 times.** The ceiling of 8,000 s in `code.md` was never applied.

### By what the tests do

I grouped by file. 6,101 tests with 48,484 s could be matched. "Pair" is one ClickHouse and one PostgreSQL database. About 3,260 tests make one.

| Group | Tests | Seconds | Without the pair (C) | Main cause (J) |
|---|---|---|---|---|
| Statistics job (`jobs/tests/stats`, `maintain/jobs`, `rebuild`) | 448 | 13,407 | 12,500 | the whole job for a question about one table |
| Reads (query, web, http, relay door) | 925 | 10,012 | 8,500 | the same record made again for each test |
| Store | 1,309 | 8,576 | 6,400 | real statements; too many rows; many cases |
| Roles (collect, census, status) | 1,024 | 7,068 | 5,600 | the product waits for its own clock |
| Export and import | 159 | 4,077 | 3,800 | whole exports to test one option |
| Containers | 129 | 2,899 | 2,899 | installs and starts; 24 s each |
| net, core, replay | 1,135 | 933 | 933 | processor work of code that is not optimized |
| Other | 972 | 1,511 | 1,050 | |

### By cause

| Cause | Seconds | How known |
|---|---|---|
| **Starting the engines** | about 0.7 s for each machine | M. They start beside the build |
| **Making databases** | about 6,800 (14 %) | C: 3,260 pairs × 2.1 s, the 10th percentile of a whole test with a pair. On the quiet development machine a pair takes 0.54 to 0.73 s (M) |
| **Work nobody asked about: the whole statistics job** | most of 12,500 (25 %) | A test with one run and a few events takes at least 11.3 s (10th percentile of 50 tests), so one run costs about 9 s (C) |
| **The same again** | several thousand | Seen: `conformance.rs` makes one record of 2,000 events 12 times, 519 s; `arrival.rs:182` and `:202` make the same 15,000 rows twice, 153 s. The total was not measured |
| **Waiting for product time** | 30 % of the 200 slowest tests on 22 December (1,473 of 4,930 s) | M then. Not measured again |
| **Processor in unoptimized code** | 12 % of the same 200 (583 s) | M then |
| **Own containers** | 2,900 (6 %) | M |
| **Sleeping in the test** | almost none | The product under the test sleeps, not the test |
| **Building** | about 2 minutes on each of 8 machines, 16 to 17 machine-minutes for each run | M. Each machine compiles the same |

What I could not measure: the share of filling and of asking inside a read test. The query log of the development engine is emptied, and I may start nothing.

---

## 3. Three ways

The same facts for all: GitHub free gives 20 jobs at once, with 4 cores each. One development machine has 16 cores. Staging has real relays and the most events.

### Way A: keep the form, clean it

- **What is tested where:** as today. Each test makes its own small database.
- **Who makes the data:** each test.
- **Changes:** one table in place of the whole job; cases in one database; a clock that the test moves; sizes just over the limit; doubles go.
- **Kill, time, hostile relay:** as today: revoke a right or kill a child; mostly real time; `replay` with its bad behaviours.
- **A red test:** easy to read. The data stands in the test.
- **Seconds:** 15,000 to 20,000 (E). The study of 22 December found about half of its slowest 200 could go.
- **For:** no new tool. Each step is small and safe.
- **Against:** it was tried five times (#1586, #1670, #2456, #2458, #2891), and each time the seconds came back. It repairs seconds and not aim: the states nobody thought of stay untested.

### Way B: the test world of #3098, as designed

- **What is tested where:** decisions as pure functions; questions on filled databases, one for each state; writing and removing on a small database, stopped at each step; about ten stories of the whole program.
- **Who makes the data:** the script of a world: relays, people, 40 days. It also says what is true.
- **Kill, time, hostile relay:** a stop at each step; the clock of the world; false relays with a script.
- **A red test:** good for a decision. Harder for a question: one must know the world.
- **Seconds:** a fill takes 88 to 117 s and a story 110 to 363 s on the development machine (M). The hosted seconds are not measured. I expect 10,000 to 15,000 (E).
- **For:** databases by *state* are the right answer to #2519 and #2744. Truth comes from the script and not from a second SQL. It has already found a real fault, #3138.
- **Against:**
  - The script that knows the truth grows until it is a second product, with faults of its own.
  - Forty days of data serve few questions. Most need three events.
  - One world for all is a common place: one new relay in it changes the answers of many tests.
  - Its nine planted faults were chosen by its author.
  - It has no answer for size and real relays: 18 of 131 faults.

### Way C: each promise at its cheapest place, and three watchers outside

The places of B, with small data written by hand, and with the parts that B leaves out.

| Place | What it proves | Data | When |
|---|---|---|---|
| **1. Decision** | what to ask, when, in what order, what an answer proves | values in memory; random orders and stops | each push |
| **2. One statement** | one table, one count, one removal, on the real engine | 3 to 30 events written in the test, with the expected rows beside them | each push |
| **3. States** | every question in every state: fresh, normal, rebuilding, restored, pruned, every row twice | one small record for each state, made once, read only | each push |
| **4. Joined** | the parts are joined; a kill after each step; install, upgrade, restore | the real program, a false relay | 5 stories at each push, all at night |
| **5. Staging** | size, time, memory, real relays | the real network | always |
| **6. Witness** | what we say is stored is stored, and nothing is missing | its own socket, no code of ours | one hour each week, and after each change of collect |
| **7. Reader** | order, races, wiring | the change | each change |

- **How tests share data.** Place 3 alone shares. The databases are made once before the tests, and each test gets a user that can only read. So no test can disturb another. nextest has setup scripts for this, still marked experimental (read in its documentation today). If they fail, `tools/gate` can make them. All tests of place 3 go to one or two machines, so the record is not made on every machine.
- **A kill.** The steps of a write, a removal or a restore are a list. One test kit runs the list, stops after step 1, 2, 3 …, starts again, and asks the same promises each time. A stop is a refused statement or a dropped connection. Once for each program it is a real `kill -9` of a child. A power cut stays in the drill at night.
- **Time.** A decision takes `now` as a value. A program gets a clock that the test moves. A real wait is allowed only in place 4.
- **A hostile relay.** Three levels: bytes into the parser (place 1, also fuzz); the list of bad behaviours against the connection on a paused clock (place 1); two or three behaviours at once against the real program (place 4). Each new behaviour seen on staging becomes one entry of the list. At night a second real relay program joins `strfry`.
- **A red test.** It prints the promise, the few events, what was expected and what came. In place 3 it prints the state and the question. A random test prints its shortest failing case and its seed.

**Expected seconds for each push** (C and E):

| Part | How computed | Test-seconds |
|---|---|---|
| Decisions | today 2,554 fast tests take 264 s; some hundred more, with random rounds | 500 |
| One statement | about 500 tests × 3.8 s, the median of a test with a pair (M) | 1,900 |
| Size just over a limit | about 40 × 40 s: memory of a removal, a restore, a large list | 1,600 |
| A stop after each step | about 40 lists × 8 stops × 1 s, and 40 pairs | 400 |
| States: making | 6 small records × about 60 s, on two machines | 700 |
| States: asking | about 900 questions and pages × 1 s; a fast question takes 0.5 s, a busy one 3.7 s (M, development machine) | 900 |
| Joined | 5 stories × 200 s | 1,000 |
| **All** | | **about 7,000** |

The counts 500, 40, 900 and 5 are my estimate. If all are twice too low, it is about 12,000. On 4 machines 7,000 s are about 3.6 minutes of tests and 2.5 minutes of build and start: about 25 machine-minutes for each push, where today it is about 125 (C).

**At night:** all stories and containers (about 3,000 test-seconds), random tests with 50 times more rounds, fuzz, the power-cut drill, the second relay program. **Each week:** arm64, the witness on staging, mutants of the crate that changed most.

- **For:** it puts tests where the 131 faults were. The states and the stops are lists, so a missing one can be seen.
- **Against:** seven places to know. Expected rows written by hand cost thought. A shared record that changes makes many tests red at once. Staging and the witness find a fault *after* the merge.

---

## 4. My choice: way C

**Why**
- Way A treats the seconds. Five sweeps show that they come back, because the form invites them: when `rig.run(D)` is the easy call, everybody runs the whole job.
- Way B has the right places and too much data. What I take from it: places by kind of question, databases by state, truth that is not a second SQL, planted faults.
- 40 of 131 faults need no engine, and 58 need one statement in the right state. That is where most new tests go.
- What only staging can show, no hosted test should try to show.

**What it changes in #3098**
1. The filled databases hold a few hundred to 2,000 events and 3 days, not 40 days. The 40 days stay as one story at night.
2. The truth of a small record is written by hand beside the events. A plain model is used only for random cases. It is written by somebody who did not write the rule: #3121 had green tests and four faults that three readers found.
3. A table of the statistics can run alone. `month(…)` in `rig.rs` does it for monthly tables. The day tables need the same door.
4. The witness gets a rhythm and an owner. Today it is a file that nobody runs.
5. #3131 lands when #3138 is repaired, as place 4. Its first story is red and right.

**What it gives up**
- The comparison of every statistic with a second SQL on random data. Hand-written cases replace it, so a rare combination can pass.
- The proof of each filter at each door. The rule is proved once, and each door has one test that it is joined.
- The whole statistics job is run by a few tests only. A fault between two of its tables is seen later, by a story at night or by staging.
- Faults of size are seen on staging, hours or days after the merge. That is so today too.
- Many tests that hold texts and lists. A wrong word may live for some days.

**What stays as it is:** the tests of `net` on values and a paused clock; the comparison with the crate `nostr`; the packet capture; the kill of a real child; and one test for each real fault of the past, moved to its cheapest place.

**The trial, one hour, before any part is written in this form**

Write the expected result down first.

1. **One table alone (15 min).** Take the 9 events of `cited.rs:253`. Run the shared first pass and the table `cited` alone, and compare with the 11 s of today. *Wrong if* it needs more than about 50 lines of preparation, or saves less than half.
2. **Five real faults put back (35 min).** Each is a few lines in a copy of the tree, with one small test at the place named here:

   | Fault | How to put it back | Must be red in |
   |---|---|---|
   | #1310 | the final row may pass an earlier one | decision |
   | #1406 | take away the setting for more than 100 months | one statement |
   | #2519 | a read does not look at `rebuilding` | states |
   | #2744 | leave the state `ok` after a restore | states |
   | #2154 | write 0 for `pages` | joined |

   *Wrong if* fewer than four are red where the table says. *Also wrong if* two or more can only be seen by the whole program.
3. **One shared record (10 min).** Fill 2,000 events once and ask 20 questions at the same time as a user that can only read. *Wrong if* the fill takes more than 60 s, or if one question changes the answer of another.

If (1) fails, the statistics must be built so that a table can run alone. That is a demand on the rewrite, and it is good to know it first. If (2) fails, way B is better, and the stories must carry more.

---

## 5. Eight rules for a writer of a test

Seconds are those of the hosted run.

1. **Say the promise in one sentence. Then take the cheapest place where it can break.**
   - Good: `crates/net/tests/walk.rs:868`: events outside the filter are counted. Values only, 0.0 s.
   - Bad: `crates/serve/tests/web/analytics.rs:1524`: a database, a filled record and a server to see one row of cells, 21 s.

2. **Run only what the promise is about.**
   - Good: `month(…)` in `crates/jobs/tests/stats/rig.rs`: one month of one table.
   - Bad: `crates/bigbrotr/src/maintain/jobs/tests.rs:3296`: four nights of all statistics to see that one month goes each day, 164 s. `crates/jobs/tests/io/export.rs:1372`: whole exports to see that a printed command can be read, 28 s.

3. **The truth comes from outside the code: by hand, from another program, or from a plain loop. Never from a second SQL with the same idea.**
   - Good: `crates/core/tests/verify.rs:446` compares with the crate `nostr`. `crates/jobs/tests/stats/cited.rs:253` has 9 events and rows written by hand (but it runs the whole job: rule 2).
   - Bad: the tests named `…_equals_direct` in `crates/jobs/tests/stats/`: a wrong idea stands in both statements.

4. **Name the states, and test the promise in each: empty, half done, rebuilding, restored, removed, every row twice.**
   - Good: `crates/query/tests/incomplete.rs:203`: a rebuild is really killed after its first month, for each index, and every read is asked then. 24 s. It came after #2519.
   - Bad: `crates/store/tests/lookup/main.rs:174`: the test sets the mark "not whole" itself and asks one door. At least six other tests ask the same state at other doors, so nobody sees which door and which state is missing.

5. **Stop after every step, and start again. One database for all stops.**
   - Good: `crates/store/tests/chain_3.rs:242`: each step is refused in turn, on one pair of databases and a twin with no fault, 19 s. `crates/jobs/tests/io/export.rs:720`: a real kill of a child, 26 s.
   - Bad: `crates/store/tests/census_epoch.rs:286`: the same idea with a new pair for each step, 46 s.

6. **Never wait for time. Give the time, or wait for the fact.**
   - Good: `crates/census/tests/validate.rs:1652`: its own clock; 60 connections a minute are proved in 4 s.
   - Bad: `crates/bigbrotr/tests/status.rs:1015`: more than 60 real seconds for a rule of 30 s, 106 s. `crates/bigbrotr/tests/collect/relays.rs:30`: four real waits, 152 s.

7. **Data as small as the fault allows. For a limit: just over it. The same record is made once.**
   - Good: `crates/net/tests/walk.rs:74`: small random walks around one border second, 1.9 s.
   - Bad: `crates/jobs/tests/stats/run.rs:319`: 120,000 events through the whole job twice, 196 s. `crates/query/tests/arrival.rs:182` and `:202`: the same 15,000 rows made twice, 153 s. `crates/replay/tests/generate.rs:118`: a million events to test a tool of the tests, 64 s.

8. **See it red once, for the reason it names. If the form changes and the promise does not, the test must stay green.**
   - Good: `crates/bigbrotr/tests/deploy/security_run.rs:160`: it listens to the network from outside, and found #2702. It is dear (139 s) and worth it, at night.
   - Bad: `crates/query/src/cursor/tests.rs:111`: it holds the sentence "it is not base64url without padding" five times. The words "it is" went away, and the test was red in run 52835727860. Nothing was broken. One check of the kind of the error is enough.

A test over 10 s says in one line why it cannot be shorter. That is a question to the writer and no limit.

---

## What is not known

- The hosted seconds of a small shared record and of a story.
- How many faults the tests stopped before a merge. No issue records it.
- Whether each kind and finder in part 1 is right. One reader judged from the first part of each issue.
- The number of tests that place 2 needs. It follows from the tables that the rewrite keeps.
- Whether one table of a day can run alone in the code of today. I saw the door for months only.
- I read about 65 test bodies of 6,117, more of the slow ones than of the fast ones.

---

# Corrections of the lead after the challenge (these win over the text above)

- **A stop has four forms:** refused before it is done; done, but the answer is lost; done later, after the next start (the kit holds the statement and lets it go); the writer sleeps and comes back. Each list of steps runs with all four.
- **The trial takes twelve faults,** two of each kind of part 1, drawn by lot by somebody else. #1494 is always one of them.
- **States:** a table of questions and states; a cell that cannot differ stays empty.
- **The comparison with a second statement is not lost:** before a subject is done, old and new answer once on the same real record (plan.md, 5).
- After each story one general look: no column of a final row is 0 or empty in all rows (#2154).
- Mutants: by hand, on one file of core when it is finished. Random tests get more rounds at night only after they found something. The second relay program comes with the collecting.
- Size and real relays are watched on `next-live`, from the gate on, not on the staging of the old product.
- Each pull request says the seconds that it adds or takes.
