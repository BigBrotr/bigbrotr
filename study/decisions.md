# The decisions, judged again (round 4, five points)

State: `dev` at b09c0d1881, 31 December 2026. By reading only: nothing was built, run or tried.

**Read whole:** `DECISIONS.md` (all rows), `ROADMAP.md`, `AGENTS.md`, `docs/LOOP.md`; every sentence with "the owner" or "the lead" in `docs/`, `AGENTS.md` and `.claude/agents/` (57 places); the issues 3098, 3102, 3063, 3066, 2655, 2947, 3068, 2640 with all comments; 2095; the five studies `databases.md`, `theme-a.md`, `theme-c.md`, `theme-g.md`, `lead-answers.md`. The item tables were read in a short form (name, need, cost, other way, gain).

**How to read the tables.** "l.11" is line 11 of `DECISIONS.md`. (O) = the reason given is the owner, (L) = the lead, (D) = a design or an agent. "2.4" is an item of `items-2.tsv`. **M** = measured, **C** = computed from measured numbers, **E** = estimate. "Sure" is about the direction, not about the last detail.

## The answer in short

1. **Most product decisions stand.** The base (two engines, one row for each sighting, months as partitions, two lanes, check of every copy, unknown is not zero) has measurements behind it. What must change is mostly the *second layer*: copies, proofs, pauses and exceptions around that base.
2. **Two decisions about the plan should change:** the rewrite in parts inside `dev`, and the release `0.1.0` before it. Their written reasons were true in December and are no longer.
3. **Four rules of the owner are too absolute as written:** every value is a key, no work waits for another, never a threshold, the best form whatever it costs. The need behind each is right. The designs already break the wording of all four.
4. **"Because the owner said so" is not a reason in any row.** I found no owner row that falls because of its author, and none that stands because of it.
5. **Three reasons are out of date** and are still cited: the 2,304 bodies for the journal of history (l.152), the 464 KiB for each connection (`collect.md`, `config.md`), "nobody could try it before its end" (LOOP).

---

# 1. Decisions that should change

## 1a. The plan and the way of working

The first two rows have a section of their own at the end (part 4).

| # | Decision, and who | Where | The need | Evidence | Better form | Sure |
|---|---|---|---|---|---|---|
| P1 | The rewrite goes part by part into `dev`, with bridges; "no one large branch" (L) | LOOP "How the old becomes the new"; ROADMAP parts and bridges | The new code must be tried early, and nothing may be lost | The two written reasons no longer hold: `dev` is closed but for grave faults since 31 Dec, and a branch that starts small runs from its first days. The model part: 3,960 lines more, 1,360 less, 160 of them the question, 303 for bridges (M, #3102). What weighs most (journals, pause, claims, `as_of`) crosses the parts | A line of its own that begins with a small whole product that runs, with a gate after the first piece. `dev` stands still. If the gate fails, back to the parts | that it should be tried: high; that it wins: medium |
| P2 | First release `0.1.0` of the old code, then the rewrite (O) | l.16, l.18; LOOP step 1; ROADMAP; #2095 | A safe point to go back to, and an installation that works meanwhile | Nobody else installs it. Staging runs `dev` already. EXIT.md says that every proof runs again after the rewrite. One box asks for mutation tests of all crates: 5,105 changes in one part, 2.5 to 4.8 h for 50, so 255 to 490 h (C, 8.8) | A tag on what staging runs. Repair only what loses or falsifies data, what a stranger can use, what stops staging. No proofs, no dashboard work, no release files | high |
| P3 | The rewrite ends when "a fresh reader finds nothing to make better", then "a second time and a third" (O/L) | l.18; LOOP; ROADMAP | Good code, not a first draft | A fresh reader always finds something: this study found 426 items in code that was read many times. An end that nobody can reach is no end | The part is done when its promises are shown from outside, its list of real faults is red without the repair, and one reader names no mechanism without a need. One whole pass at the end | high |
| P4 | "The product, its features and its numbers stay"; "no feature is lost" (O) | l.9; LOOP; ROADMAP | Nobody shall drop something useful in silence | 53 of 426 items are "go", with little used by anybody: `relay sync`, `refetch`, provenance off, undo of an import, scrub. #3063 already lets questions change | "No feature is lost in silence": a list with taken, left out (why), not yet | high |
| P5 | A value is a key unless there is a reason against it (O) | l.11 | The operator can fit it to the machine and to the taste | `config.md:19` says the opposite, so the two texts fight (9.2). The advanced group was never built, and nobody missed it. Each key is one more state that nobody tested | A key only for a purpose, a taste or a machine that the program cannot see. Else measured, computed, or a constant with its reason. Strike the advanced group | high |
| P6 | Performance work has no threshold (O) | l.12 | No work for a number that nobody feels | Good against false goals. But the designs all use bounds (page time, memory of a piece), and without one nobody knows when to stop | Keep "the largest waste first". Add: a promise to a person has a number, and work on it ends there | high |
| P7 | The best form now, whatever it costs; never a first solution (O) | l.279 | Nothing is built twice | On 30 and 31 December four "final" forms were replaced within a day: journal in files, the choice of a read by its price, one read for each table, 150 stories. Each fell at its first number, measured or computed | The best form is the smallest one that meets the need, and a dear or new one is tried before it is built. "What it costs to keep" counts | high |
| P8 | No kind of work waits for another; while there is work, something with a name is full (O) | l.10 | No relay and no job holds the rest back | True for relays among each other. As a general rule it is false: history at full speed made a read of 100 profiles take 18.8 s and a backup made live 40 s late (M). The code has 11 numbers and a table `statement_wait` to name who waits (2.21) | An order, not a ban: live, then a person who waits, then history, then jobs. The lower one gives way. An idle resource is fine | high |
| P9 | A row marked "(the owner)" may only be changed by the lead (D) | AGENTS, hard rules | Product choices are not changed by the way | It makes a name into a reason. The same rule covers wording and technique | Wait for the lead only when the change makes another product, gives up a promise to people, or cannot be undone. Each row names need and evidence | high |
| P10 | The conditions that `0.1.0` handed over are done with each part of the rewrite (L) | first comment of #3098 and the lists of the parts | Known faults are not forgotten | Many need two rare events at once, and many protect a form that goes (journal, pause, fence) | First strike those whose mechanism goes. Then keep one test for each *real* fault (list in `theme-c.md`: #1405, #1493, #1494, #1500, #1571, #3009, #3052, #3094) | high |
| P11 | Ceiling of 8,000 test seconds, which the owner sets again (O) | `code.md:1220` | The suite stays fast | It was never applied: 49,693 s on 31 Dec (M, 8.3) | Each part says what it takes and brings, and the sum may only fall during the rewrite | high |
| P12 | One lane of batches with our own merge train; hosted try by a service of the lead (L) | LOOP; `code.md:1198-1220` | Nothing red gets into `dev` | 2,278 lines, and about 5,000 more around it (8.1, 8.2, 8.5 to 8.7). In a line with one or two authors there is nothing to join | For the new line: CI on each change, merge when green. The train stays for `dev` until it ends. Merge queue of GitHub: try it once | medium |
| P13 | Which model repairs in which round (O) | l.308 | Costs | It says nothing about the product | Out of `DECISIONS.md`; into the notes of the coordinator | high |
| P14 | A test proves that the repository shows no trace of how it was built (D) | l.20 | A clean repository | 653 lines that search words (A.6). The rule itself is right | Keep the rule, drop the test; look once before a release. Keep its check of the PostgreSQL file | high |

## 1b. Storing, and going on after a stop

| # | Decision, and who | Where | The need | Evidence | Better form | Sure |
|---|---|---|---|---|---|---|
| S1 | A copy of each batch in PostgreSQL before it counts: `live_journal`, `epoch_journal` (D). #3066 first moved it into files, then dropped it | l.89, l.152 | After a stop nothing is claimed that is not there | 225 GB written in 44 h for a database of 183 MB; it saves about 6 events a stop (M/C). The reason in l.152 is out of date: of the 2,304 bodies 2,197 were of ephemeral kinds, which are not stored today (#1405), so about 75 are left | Three steps for every writer: events; after a disk sync, who had them; after the next sync, the claim (`theme-a.md`). Not "all, one sync, claim": that form lost rows in 4 of 38 power cuts. Rewrite the reason in any case | high for "no journal", medium for the three steps: trial T1 |
| S2 | A removal stops all of collect; pause, fence, clean-stop mark, chain token, one more lock for copies (D) | l.153 to 158 | A removed event does not come back half | The faults behind each were real (#1493, #1500, #1494). But no removal ever ran on staging (M), and the guards are thousands of lines | The removal becomes a rule that each writer reads when it takes its number: "nothing before March 2025". Then deleting is cleaning that can run twice. If the two tests of `theme-g.md` fail: months beside a running collect, removal by name stops it | medium: trial T2 |
| S3 | A session claims its time only at its end, after a check by ids (D) | l.163, 164; #2655 | No time is called complete when a relay cut its answer | 357 GB of 2,144 GB in two days belong to no claim, 17 % (M, #2640) | Claim each page and each piece when it is stored. A relay that failed a check is marked, not each stretch of time | high |
| S4 | Removal by six forms, among them by import, by "seen there", by mark, and storing poorer later (D) | l.59, 93, 96; #2643 | Free the disk; remove a person | No use is known. Forms 3.5, 3.6, 3.8 are about 1,500 lines, and undo of an import counts all statistics again (2 h 40, M) | Three forms: before a date, an author, an event (a kind when the file no longer collects it) | high |
| S5 | `refetch` makes poorer rows full again (D) | l.98 | A person changes the mind about what to store | About 1,400 lines in six areas (3.39). It exists only because of the poorer levels | A level holds for what comes next. Who wants the old ones imports them | medium |
| S6 | Provenance can be off (D) | l.49, 93 | Less disk | Saves 10 to 15 % and costs traffic. It is against the purpose: who has what *is* the product. Three readers alone say "go" (1.29, 2.15, 9.6); the word stands in about 100 files | Always on | high |
| S7 | Four levels: skip, meta, lean, full (D) | l.92, 93 | Large secret contents need no disk | True for `lean`: kinds 4 and 1059 are 58 % of the content (M). Nothing found for `meta` | skip, lean, full | medium |
| S8 | Hidden kinds stand in a partition of their own in five tables (D) | l.68 | A stranger does not learn from the size of a read that a person has private messages | Costs twice the parts, 15 ms and not 9 for an insert (M). The runner-up of the row was not tried in this form | `restricted` as the first word of the sort key: same protection, half the parts (`databases.md` 2.6) | medium: trial T6 |
| S9 | History slows down by a credit made from many signals (D) | l.175 | The database is not flooded | 49 of 52 halvings came from "a batch was slow", with at most 19 parts where 150 is calm (M). A credit at 0 throws away the page on its way | Two states: runs, or waits for a named cause (parts, disk). What was asked is still taken | high |
| S10 | Merging of old months: count of doubled rows, wait of up to 900 s for old parts (D) | l.71, 72 | Few parts; room on the disk | 39 doubled rows of 305,738, no event twice (M). The free disk already shows the old parts | Two rules: over 30 parts, or rows were removed | medium |
| S11 | A schema change by announcement, waiting for the roles, and a consent for heavy ones (D) | l.23, 24 | No role writes into a table that changes | Nobody can use it before `1.0.0`: until then a new schema is a new database (l.19) | Stop the roles, then start. The rest is written with the first real migration | high |
| S12 | The search index is a second text column in `events` (D) | l.48 | Find words | A bulk insert takes 58 % longer, a merge 885 MB of memory and not 65 (M) | A table of its own, only when search is on | medium: trial T9 |

## 1c. Collecting

| # | Decision, and who | Where | The need | Evidence | Better form | Sure |
|---|---|---|---|---|---|---|
| C1 | 464 KiB of memory are set aside for each connection (D, "estimate") | `collect.md:28`, `config.md:577`; l.190 divides the rest | Many connections must not kill the process | Measured: 37 to 50 KiB with TLS. In a restart with up to 3,146 sockets 8.7 MB in the kernel, 1,490 MB set aside (`lead-answers.md`). This costs the *first* wish of the owner: at 3 GB only 107 relays live, about 900 are possible (C, 9.13) | About 64 KiB each, and one shared pool with a bound for one connection | high |
| C2 | Ids that only other relays gave are asked, to catch a relay that hides (D) | l.163 | A relay that hides must be seen | 3.75 M asked, 1,953 served, on 76 relay-days of 62 relays: late events, not hiding (M) | 20 ids a day for each relay. Most of it goes | high |
| C3 | Ids listed and not served: 3 tries, a second comparison, other hosts, 1 % and at least 10 (O set the two numbers) | l.165; `collect.md:492` | One bad id must not stop the history of a relay | The need is true: a window stayed open for ever. The rest of the verdict guards the verdict (450 lines, 4 states, 1.14) | No sighting for an id that was not served, count it, go on. The numbers of the owner are then not needed | high |
| C4 | Audits of all months, in turn each week (D) | l.104; `collect.md#audit` | See what relays delete | Young months: 1,618 audits, 338,032 events gone. Older: 19 audits, none (M). The 19 are few | Weekly up to a month old; older ones seldom | medium |
| C5 | Each NIP-77 relay is compared again each hour, also where live reads it (D) | l.198 | Live may miss something | Live brings 96.5 % of the first copies, the rest 3.5 % (M, 401 relays) | Less often, not never. Look first at what live misses | medium: trial T5 |
| C6 | What live missed is asked twice: by the live socket, then by history (D) | l.169 | A short gap is closed at once | 47,415 such questions in 40 h, 951,611 events (M, 1.5), then history asks again. The rejected forms in the row are still wrong | One window, first in the queue of history | medium |
| C7 | An unfinished comparison is kept in memory for the next turn (D) | l.164 | A long comparison is not begun again | 22,909 of 23,444 stopped sessions cover nothing (M, 1.13) | Smaller pieces, each claimed when done | high |
| C8 | The connections in an hour are shared by all roles through PostgreSQL (D) | l.43, 189, 232 | One relay is not asked too often | One write for each connection, a read of all rows each 10 s (1.33). Two readers disagree: 5.39 would keep it | A fixed part for each role, which needs no talk. A command by hand takes from the part of the census | medium |

## 1d. Relays and the census

| # | Decision, and who | Where | The need | Evidence | Better form | Sure |
|---|---|---|---|---|---|---|
| R1 | A canary asks nine large relays to know if our own line works (D) | l.195, 215, 231 | Our own fault is never written as a fault of the relays | 530 rounds, never a fault (M). The need stays | The round is its own canary: if no relay answers, it does not count. A list with few relays asks a seed | high; the learned pace hangs on it: trial T7 |
| R2 | Each address of a host is tested for being a copy, again each 30 days; pairs `ws`/`wss` too (D) | l.199, 209, 210, 236 to 238 | One relay is counted once | 11 addresses ever changed their verdict (M). No counter-example of `ws` against `wss` is known (5.9) | One test for each endpoint (host and port), again when its answer changes. `ws` is a copy while `wss` is up; undo by hand | high |
| R3 | When an address turns out to be a copy, counts are moved by 16 rules (D, #3063), or all is counted again (#3102) | l.63, 64 | The numbers follow the map | First map: 11,263 addresses, 7 ever asked, five copies in all (M) | Mark the months with such copies as due; the normal count does the rest. Sightings keep the address that gave them | high |
| R4 | New relays are found by reading the record again (D) | l.213 | Know new relays | About 1,000 lines, and once most of the CPU of the census (M, #3023) | Collect hands over the addresses when the event is new. An import does the same | medium |
| R5 | Each document, certificate and name is asked four times a day; a check each 2 h beside a live socket (D) | l.211, 212 | Know what a relay says and whether it is up | A live socket already proves that it is up; documents change in weeks | Once a day; the certificate from the normal connection | medium |
| R6 | A round writes all its checks at once at its end (D) | `census.md`; 5.3 | A time without network leaves no false faults | The fact is held twice: in the round and in rows changed to "unknown" | Write each check when it ends; the round says only "trusted" or not | medium |
| R7 | Rules of 7 and 30 days, and a state for one kind of 403 (D) | l.227 | Refused is not down | The need is true | One time "refused since"; after 7 days one try a day | medium |

## 1e. Statistics, answers, pages

| # | Decision, and who | Where | The need | Evidence | Better form | Sure |
|---|---|---|---|---|---|---|
| A1 | Any past day of a statistic can be asked again exactly (`as_of`) (D) | l.114, 128 | A number can be cited | Refused by 9 questions of 19; it makes 19 tables add rows each day, 499 MB for one day with history (M, 4.14) | Each number says its day. An export is what one cites. Drop the parameter. The insert day stays where a count needs it | medium |
| A2 | A list is read in slices that grow by 16; the way of a read is chosen by asking the engine for its price (D; #2947 "Road") | l.112; #2947 | No read of the whole record for a page | The choice by price was over 4 times dearer than the best way in 352 of 1,000 filters (M). One price costs 277 to 332 ms on `events` (M) | Fixed rules by the form of the filter; read with a limit of rows; when it is reached, a short page with "go on from here" | high; the rules: trial T8 |
| A3 | Replication is counted in three tables, audits in tables with windows, deletions of a relay by a read of all events (D) | l.83, 104, 120 | The same answers | 3,662 CPU s for 1,076 rows (M, 4.35); removals of a month counted straight in 5 s (M) | One count of copies for each event; the other two straight from the checks | high |
| A4 | "Relays that leave out one author" and "no relay has it any more" (D) | l.120 | Show hidden censorship | 0 of 43,661 cells are audited (M). A false suspicion against l.13 "shows and does not judge" | Not now. Keep the audit rows; count later, also for the past | high |
| A5 | Zaps: each invoice is compared with all invoices ever (D) | l.126 | No payment counted twice | 0.15 % repeat (M) | Drop this one check, with a sentence. The other filters stay | high |
| A6 | The first and the last value of each headline, on a page of its own (D) | l.140 | See how a number grew | A small daily row is enough for "since last month" | Keep the row, drop the page | medium |
| A7 | Every session can be "exact or say why" for a rest that nobody counted: column `rest` (D) | conditions of #2655 | No silent gap | The column is empty in every question of the new frame | Drop it | medium |
| A8 | Terminal and page are written apart, with 356 stored screens (D) | l.273 | Both say the same | They contradict each other: "3 of 4 write relays" against "4 of 4" (M, 7.27) | One sheet of facts, drawn twice (#3068, already decided). Stored screens: normal state and limit | high |

## 1f. Running it: backup, settings, alerts, release

| # | Decision, and who | Where | The need | Evidence | Better form | Sure |
|---|---|---|---|---|---|---|
| O1 | Each piece of a backup is proven again and again, one restored each day (D) | l.105, 106 | A backup that nobody read is only a hope | 248 proofs, none failed (M); 1,765 lines | Compare with the checksums once after writing and always before a restore. For a person: the command `backup verify`, and a restore drill, which staging does | high |
| O2 | The record is counted whole each night; a daily list of parts; weekly check of signatures (D) | 3.22 to 3.24, 4.3 | Find damage | 34 minutes a day at the mean, 0 faults (M). It tests our code, not the installation | Into the tests and `doctor --full`. After a crash the check stays | high |
| O3 | One settings file for each role, with a hash (D) | l.270 | An edit does nothing until it is applied; only what changed starts again | Costs 700 lines and the class "the key is missing in this container" (9.15) | One applied copy for all roles. **Price:** each change starts all roles, so live reconnects | medium |
| O4 | 31 alerts (D) | l.266 | A person learns what needs a hand | 5 have ever fired (M). Never fired is not needless: disk full is rare | About 9 on which a person can act; the rest are lines in `status` | medium |
| O5 | An export explains itself: signature, evidence, statistics, SQL for DuckDB, equal byte for byte; an import reads foreign Parquet (D) | l.118, 134, 141, 142 | Data for a stranger; a way back in | No export was ever given away. About 1,900 of 2,540 lines (3.35), and 646 lines guard one fault of the engine (3.37) | Our own format, one page of text, one checksum for each file. From strangers: JSONL | medium |
| O6 | A list of parts (SBOM) by our own script; a job that checks all again (D) | l.261, 263 | A user can see what runs | No release has run. The statement of GitHub and the checksums give most of it | Later, with `1.0.0`, by the tool of GitHub if it does it | low |
| O7 | The threat table says that a test checks its rows (D) | l.265; `security.md:46` | A threat without a test is an opinion | The tests `threats::…` **do not exist** (I searched: only the text names them); five fuzz targets neither (tests-A) | Correct the text now: it promises what is not there. Then write the two or three targets that read bytes of strangers | high |

## 1g. Features that the owner should confirm

These are no technical questions. Each stands on a wish, costs code, and nobody uses it yet. My advice is in the last column.

| Feature | Where | Cost | Advice |
|---|---|---|---|
| Publishing NIP-66 reports, with tags of our own | l.219 to 222, 229, 233, 239 to 242, 244 | about 1,400 lines; 0 events sent (M) | later; first the small form that known readers read |
| Publishing the rank (NIP-85), a key for each view | l.245, 246 | about 980 lines; 0 events sent | later, with one key |
| Rank seen from any key | l.124, 125 | about 1,000 lines, and the graph in the memory of `serve` | go; that is EveryGraph |
| Write test on relays of others | l.216 to 218 | about 1,260 lines, 6,000 writes a day (C) | go; live shows who takes events |
| Cap of traffic in a month that also chooses live relays | l.15 | about 550 lines | history stops first (stands); the choice: later |
| NIP-77 server for a million ids | l.50 | about 100 MB of `serve` | keep, with 250,000 and 4 sessions |
| Private messages to their owner over the relay | l.258 | 250 to 330 lines | later; HTTP with a token gives them |
| Word search | l.48, 49 | 82 B an event | keep, off on small machines; see S12 |
| Login to relays (NIP-42) | l.185 | 460 lines | keep; 395 relays refused us in a day (M) |

---

# 2. What cannot be known without a trial

In the order of what hangs on them. One failed trial also changes the rows that name it.

| # | Question | How | What decides |
|---|---|---|---|
| T0 | Is a small whole product better than the parts? (P1) | Part 4 below | the gate there |
| T1 | No journal: is every cut healed? (S1) | A kill after each step, then the power-cut test with 38 cuts, for live, history and import; a sync that fails, one that hangs | no sighting without its event, ever; at a kill of live about 6 events without a relay |
| T2 | A removal as a rule (S2) | The two holes of `theme-g.md`: a cut batch that goes on after the removal; a new profile while its month is replaced | no removed row comes back in 100 tries, live never stops |
| T3 | How large is a batch of history? | The same 60 M events in batches of 30 and 60 s and by size, with and without the waiting room by month, at 3 and 24 GB. Two studies disagree: one says drop the room, the other shows 260 to 780 rows a month at 112 MB without it. Today time closes a batch, at 9.3 s (M) | bytes of merges for each new byte (3.7 now); live not later |
| T4 | Statistics: working table, or several counts in one read? #3063 rules the table out | One heavy day (621 M copies) and one small. Known: 1,360 CPU s with the table, 1,270 without, 8,800 alone. So the ban is not proven dear or cheap: it is a matter of 15 GB | CPU and bytes together; no spill at 3 GB. Rule after it: a working table only if it writes less than it saves to read |
| T5 | What does live miss? (C5) | The 3.5 %: by kind, age, relay, break of the socket | if most are old dates or breaks, once a day is enough |
| T6 | Hidden kinds in the sort key (S8) | Both forms, an hour of live, a visitor who asks for persons with and without such events | half the parts, the same rows read for both |
| T7 | The pace of a new line without canary (R1) | Simulation with the line that broke at 20 and at 5 connections a second | all 1,000 relays live, as fast as today (14 min) |
| T8 | Fixed rules for reads (A2) | The same 1,000 filters | under 5 % over 4 times the best way; none without an end |
| T9 | Search in a table of its own (S12) | Size, insert, merge memory in both forms | merges of `events` as without search |
| T10 | Is the read "do we have it?" too dear? | 8.4 % of the asked ids are there, 8 to 12 ms an id (M). So the question stays; its form is open: fewer parts, or a filter in memory for the 92 % that are new | CPU for each id, memory at 100 M and 10 G events |
| T11 | One sheet for page and terminal (#3068) | One hard page, for example a relay, before all | fewer lines for both together, and the terminal reads well |
| T12 | A start on a cold disk | Fold of 36 M rows took 9.6 s warm (M) | live is back within a minute |
| T13 | HDD "not supported" (O, l.27) | After T1: 3 GB, 63 relays, on an HDD | the reason was the many syncs; with one shared sync it may be gone. Until then the row stands |

---

# 3. Decisions that stand

## 3a. They stand, but the reason must be written again

| Decision | Written reason | True reason |
|---|---|---|
| The product shows and does not judge (O), l.13 | the owner | A record of what we saw cannot prove why a relay does something |
| What cannot be had again comes first (O), l.14 | the owner | The time at which a live event arrives happens once; history can be asked again |
| Everything may change until `1.0.0` (O), l.16 | the owner | No users. It is also the strongest reason for P1: compatibility is worth nothing now |
| Correct and cheap first, then fresh (O), P13 in `product.md:65` | the owner | Freshness costs the most small writes, and a person seldom needs it. The answer shows its day |
| `src` marks imported sightings, l.59 | a bad import can be removed | Someone else's "I saw it" is not our own observation. This stays also when the undo goes (S4) |
| `events` in months, no month is ever closed, l.65, l.69 | late data | A month is what one drops, copies and rewrites; and an event can come years late |
| Statistics with sync, l.90; kept counts of removed months, l.88, l.91 | nothing else can count them | True. With S2 the copy can later become "do not touch these months"; not before |
| No deduplication of inserts, l.103 | "does nothing on such a table" | Wrong as written: the engine has a setting for it, which is 0. We do not need it, because equal rows merge |
| At most about 10 dials a second for studies (O), l.309 | the owner | The line broke at 50 a second (M), and a study would write its own fault as that of the relays |
| Seed list from 48 h of staging (O), `census.md:98` | the owner | Fewer hours miss relays that sleep; it is one tool run |
| No script on public pages, l.34 | time zone, header | One less way in for hostile text, and the page works everywhere. One small script would be no sin; none is needed |
| Private messages apart, l.257 | the owner, two rows | A promise to people. The form changes (S8), the promise not |

## 3b. They stand as they are

**The record.** Two engines (l.56): 447 B an event, and the state of relays changed 8.3 M times in place. One row for each sighting, no "last seen" (l.58). Milliseconds (l.62). Small granules and the index by relay (l.60, 66, 67): each measured. No projections (l.61): the engine refuses them under 13 cores. Own tables for id, tag, time (l.109). The list by arrival for 35 days (l.110, 111).

**Writing.** At least once, equal rows merge (l.150). Two lanes (l.151): with one, live was 13 to 15 s late for hours. One sync for all inserts of a batch, and synced merges (l.89, first half): without the second, 6 and 7 of 22 power cuts lost rows. Open sessions are closed at a start. No deleting by collect (l.152, last sentence).

**Checking.** Every copy is checked, one door only (l.159 to 162). Unknown is not zero, one list of words (l.47, 131, 179). Kinds of which "not there" is never said (l.187). An id listed and not served proves nothing (l.165, last sentence). 20 random ids for each comparison (l.163): 55 failures of 3,249.

**Relays.** Dial guard (l.186). Address with path is the identity (l.208). Each relay goes through its history by itself (l.200). Page and pace come from the answers (l.167). A limit on each request (l.166). Profiles and lists older than `since` (l.78): else 8.7 to 38.5 % of the authors have none. More than half fail together: the round does not count. Refused is not down. Refused relays stay out of the seed list (l.234). Tor (l.224), without a canary of its own.

**Counting.** By day of arrival, in pieces cut by memory (l.69, 73, 75). One-time keys apart (l.82). Names that claim no more than was measured (l.79). Questions as one list of data and `counted` (#3102): 0 rows differ on 7.2 M events. Known authors beside all authors (#3063): a flood had 130,377 keys. No quality score (l.121). Rank by chosen seeds (l.123).

**Reading and running.** Private by default (l.36). Limits for each reader, held by the engine (l.184, 260). Newest first without a cap (l.48). One TOML file, no settings in the database (l.35). Rights in the configuration of ClickHouse (l.22). Three needs measured and the rest for the engines (l.190), but see C1. 24 hours of notice before a month is removed by itself (l.97), and the typed name before a removal: nothing can undo it. A database of another build is refused (l.19). One host (l.102). Compose only (l.37). No old names or formats (l.101).

**Tests and work.** At the cheapest place, on real engines, on filled databases (l.307): 1,013 of 1,401 tests took over 99 % of the time. The independent witness with no code of ours (l.17): it found two true faults of live (69 % and 16 % covered) that no test saw. `tests-8.md` found no run since 21 December (by titles only); it should run each week. One pull request holds one whole thing, one read, the reader repairs. Whole test programs only on GitHub: the machine is shared. An agent does not start workflows, reads no secrets, and a refused command ends there. Exact versions (l.281 to 306).

**Scope.** What is not in the product (l.28, ROADMAP line 5). No second repository without the owner (l.30). The pull request to NIP-66 is opened by the owner in person: it speaks in the owner's name.

---

# 4. The plan itself

## 4a. In parts inside `dev`, or a small whole product beside it?

**The need, without the solution.** (1) The new code runs early, on real relays. (2) No knowledge of real faults is lost. (3) Staging goes on and keeps its record. (4) The work can be stopped at any day with something that runs.

**What speaks for the parts.** `dev` always runs. Each part is compared with the old one on the same data; the model part did this well (0 rows differ). A part that goes wrong costs only that part. And 221 of the 426 items are "the same promise, simpler", which can be done in place.

**What speaks against them.**
1. *A part must keep what its old neighbours expect.* The simple form of storing takes away journal, pause, fence, clean-stop mark and token at once. These live in collect, store, census, import, removal and statistics, so in parts 4, 5, 6 and 8. Until the last one is done, both forms stand, or a bridge does.
2. *The bridges are not small.* Bridge B became two files. The new frame and its old twin stand together until part 3 ends.
3. *Order.* 1, 4, 5, 6 come one after the other, and 7, 8, 9 wait for them. The most useful repair for the owner (S3, C1) stands in the middle.
4. *It asks the wrong question.* In a part one asks "how do I write this simpler?". In an empty place one asks "do I need this?". The study shows that most gain is in the second question.

**What speaks against the other way.** This must be said as clearly:
1. A second system wants to be perfect and grows. The old one grew from 164,000 to 323,000 lines in a week, so speed of writing is not the danger; size is.
2. For some time it can do less than the old one.
3. Many forms of today came from real faults. Who does not know them makes them again.
4. Two collectors ask the same relays from the same address.

**The two written reasons.** "Nobody could try it before its end": true for a branch that rewrites all, false for one that starts small and runs. "Every repair would be made twice": true while `dev` moves, and it no longer does.

**Verdict: changes, by a trial with a gate.**

1. `dev` stands still, but for what loses data, opens a door, or stops staging. Its tag is the way back.
2. The new line begins with *one path from end to end*: twenty relays, live and history by pages, events, sightings and sessions in the final tables, one question, one page. It stops, is killed, and goes on.
3. **Good parts are moved, not written again:** check of events, address rules, dial guard, NIP-77 set, the tables and their codecs, the SQL that was measured, the frame of the model part, rank, Compose. The model part is not lost.
4. Two lists stand beside it from the first day: *features* (taken, left out and why, not yet) and *real faults* (each with the test that must be red without its repair).
5. **The gate, after this first path.** Old and new read the same relays for a day, a set that staging does not read in that time, so that no relay is asked twice as often. Compared: events that one has and the other not; CPU; bytes written; lines; and whether a reader who does not know it can explain a stop. If the new one loses events, or is not clearly smaller and cheaper, the work goes back to the parts, with what was learned.
6. Then it grows by subject. After each one it runs, and it does not grow while a fault of the list is open.
7. Staging moves over when the features marked "taken" are there. `events` and `sightings` should keep their columns and keys, so that the months can be attached and no relay is asked again. If S8 or a new number changes a table, this must be shown before.

**Sure:** high that the reasons for the parts are gone and that the trial is worth its price. Medium that it wins. The largest unknown is how long the way is from the first path to the features that the owner uses every day. I have no measurement for that.

**If the lead keeps the parts,** three things help all the same: take out first what nobody needs (the "go" items need no rewrite), do storing across all its writers in one piece and not in parts 4, 5, 6 and 8, and do S3 and C1 at once.

## 4b. Is `0.1.0` worth its work before the rewrite?

**The need.** A point to return to; an installation that works; the experience of one release.

**What is there.** Twelve issues are open in the milestone. #2095 asks for ten whole test runs, twenty stops, a load run, a day on the smallest machine, backup and restore, export and import, a clean host with SELinux, a reader of the whole, two machines, notes and public packages. #565 has twelve boxes on the files of a release. #2749 and #3097 finish pages that #3068 writes again. #3082 asks for five fuzz targets and mutants of every crate.

**Judged by the need.**
- The point to return to is a tag. It takes a minute.
- Staging runs `dev` now. "Installed" adds nothing for us, and nobody else may install it.
- The proofs count only for code that did not change (EXIT.md). All of this code changes.
- The practice of a release is worth something, but not now: its files change little, so it can be done with the first release of the new line.
- The written reason, "a rewrite of a thing that is not finished is done twice", works against it: finishing a page that is written again is what is done twice. Practice has moved already: both run side by side since 31 December, while l.18, LOOP and ROADMAP still say "one after the other".

**Verdict: changes.** Tag what staging runs. From the milestone keep:

| Keep, now | Why |
|---|---|
| Rank A of #3082, and what of rank B loses or falsifies data | the record of staging is the one thing that we want to keep |
| From #3038 what one relay or one visitor can really do to staging, first the 5 M events of one relay | it can stop staging |
| One backup of staging and its restore on an empty host | it protects that record during the change. It should be done in any case before the gate |
| Flaky tests, only while `dev` still takes repairs | |

| Leave | Where it goes |
|---|---|
| Dashboard, page speed (#2749, #3097) but for false numbers | the pages of the new line |
| Release files, public packages, installation of the owner (#565, #566, #927) | the first release of the new line |
| Ten runs, crash drill, load, smallest machine, export and import | EXIT.md, before `1.0.0` |
| Mutants of every crate, ceiling of test seconds | gone |
| Codec check before `0.1.0` (l.62) | with the freeze |

**Sure:** high. **What we lose:** a version number, and the feeling of having finished once. If the owner wants a release to show the work to others, that is a good reason of another kind; then it is the new small product that should be shown.

---

# 5. Where I do not follow the lead, the owner or another study

- **"All rows, one sync, then claim"** (the lead, 31 Dec): not this. It is the form that lost rows in 4 of 38 cuts. Three steps.
- **"A removal by name stops collect"** (the lead): only if T2 fails.
- **"No working tables"** (#3063, `databases.md`): not proven; T4.
- **"Drop the second question for known ids"** (`databases.md`): answered by staging, 8.4 % are there, so it stays.
- **"Drop the waiting room by month"** (`databases.md`, 2.13): not before T3; `theme-a.md` has the better numbers for a small machine.
- **"Nothing waits for another"** and **"every value a key"** (the owner): the need yes, the wording no.
- **Against my own first list:** I had the evidence of each alias verdict (5.10), the profiles that survive a removal (3.3) and the 24 hours of notice among the things to go. They stay: the first costs almost nothing once the proof is written before the verdict, the other two protect what cannot be had again.

# 6. What I did not do

- No trial and no look at staging. Every number is from an issue, a specification or a study in this folder.
- Not read: the code itself, most of `docs/spec/`, the issues that are not named at the top (#3055 and #3067 only through others), the boxes of #3082 beyond their first lines.
- The gains in lines are those of the readers. Many overlap; do not add them.
- `theme-c.md` and `lead-answers.md` came while I wrote. The studies of the other themes were not there yet.
