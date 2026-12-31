# Theme (a): storing, over the whole product

31 December 2026. By reading only: dev b09c0d1881, DECISIONS.md, the issues, git log, items-*.tsv. Nothing was built or run.
**M** = measured (by whom is said), **C** = computed from measured numbers, **E** = my estimate. Lines are those of the items: code without tests.

## The answer on one page

1. **Storing has one real rule, and history keeps it already:** *a row that speaks for another row goes out only when the other one is on the disk.* An event speaks for nothing. A sighting speaks for its event ("this id is stored"). A session, a cursor, a checkpoint and a round speak for all of their rows.
2. **If live keeps that rule too, no writer needs a copy beside the record.** The two journals, the rows in doubt, the second insert of a cut epoch and most of the work with query ids go. The order comes from the memory of the process and not from a list in PostgreSQL.
3. **The measured reason of the journal of history has shrunk.** DECISIONS says "2,304 bodies, 2,272 never served again". #1405 says that 2,197 of them were of ephemeral kinds, which are not stored today. About 75 events in one kill are left, and nobody brought DECISIONS up to date.
4. **What stays, stays for a reason that is still true:** two lanes, one sync for all, synced merges, buffers by month, numbers, the read "do we have it", close of open sessions, the limits of memory. That is the larger part of the storing code.
5. **Gain:** about 2,000 lines of code (E) and 103 GB of the 1,280 GB that were written in 10 h 20 min, 8% (M, #3066). **Price:** after a kill about 6 events of live have no known relay or are gone (C), a few hundred old ones too if they wait with history, and an event shows "no relay yet" for some seconds.
6. **It must be tried before code:** five tries at the end. Two of my own earlier forms broke, see "What broke".

## The table

| Place (items) | Lines | Reason found, with source | Still true? | Verdict |
|---|---|---|---|---|
| Two lanes, live 2 s and history 10 s (2.1) | 487 | Live was 1% of the rows and waited for the other 99%: 13 to 15 s late for hours (#2748, #2803) | yes | **leave** |
| Batches with one confirmation (2.2) | 1784 | A crash must leave no claim without rows (DECISIONS, flow.md#epoch) | yes | **simpler**: three steps for all writers |
| Journal of live, whole rows (2.3) | 634 | 42.5 syncs an insert at 89 ms, live 16 to 36 s late; a commit of PostgreSQL waits once (#2936, #2959) | the wait yes; the copy no: it protects about 160 events that are asked again | **go** |
| Journal of history, keys (2.4) | 1029 | 2,304 bodies with no sighting after one kill, doctor red for ever (#1405) | about 75 of 2,304 | **go** |
| Rows in doubt (2.5) | 138 | Linux tells a failed write once (M, #2959) | true, but only claimed rows need it | **go**, by the form |
| One `syncfs` for all (2.6) | 315 | One call in place of about 100 waits; 1 to 2 s, up to 37 s (M) | yes | **leave** |
| Second way to sync, proof of the disk (2.7) | 340 | A wrong folder would be silent loss (flow.md) | yes, the proof is too long | **simpler** |
| Named inserts and the token (2.8) | 341 | Rows landed 6.7, 19 and 47.5 s after a kill (#1454, #1494, #1834) | only beside a removal and the end of a day | **simpler** |
| Lock for copies (2.9) | 202 | Seven faults of one class: a copy lands after a removal (#3052) | true while anybody writes stored rows again | **simpler**: the open number says it |
| One collect, fence, close of open sessions (2.10) | 663 | A writer took its lock back 4.84 s later (#1500, #1511) | yes; the number can be the fence | close of sessions **leave**, rest **simpler** |
| Numbers and `batch` (2.11) | 677 | With two writers a follower skips a late epoch (#2403, #2499) | the number yes; a row an epoch for ever no: 2 GB a year (E) | number **leave**, `batch` **simpler** |
| Arrival table (2.12) | 58 | A follower needs an order that never changes | yes, and it helps the repair | **leave** |
| Buffers by month (2.13) | 661 | 242 months: a part for each month of each epoch (#1663, #1310, #1682) | yes | idea **leave**, rules **simpler** |
| "Do we have it?" (2.14, 1.19) | 1137 + 280 | 9.69 copies an event (M). Bloom index, projection, ranges in memory each refused with a measurement | yes | **leave**; largest CPU cost, needs its own study |
| Limits of memory (2.16, 1.41) | see items | A hostile relay must not fill the memory | yes | **leave**; a hold of seconds must not close sessions |
| Governor, credit (2.17, 1.32) | 1062, 526 | A full disk or too many parts stops the engine | yes; 49 of 52 halvings had at most 19 parts (M) | **simpler**: the wrong signal goes |
| Jobs wait for live (2.18) | 137 | Live never waits for upkeep | not shown: the one measurement made it worse (jobs 2.7 times longer, live late for 1,730 s and not 690) | **measure**, else go |
| Record and locators (2.24, 2.33, 2.34) | see items | One table for each way to look something up | yes, theme (h) | **leave** here |
| "Index incomplete" (2.36) | 228 | One late insert of 239 events read 70 M rows and made every search incomplete (#3037) | yes, for a rebuild | **leave** |
| Compaction, repeats (2.41, 3.12) | 116, 586 | Repeats cost room | weak: 9,590,106 rows for 9,590,106 ids (M) | **simpler**: what the engine does by itself |
| Poorer copies (3.5, 3.6) | 340, 434 | Less room at a lower level | yes, a feature | **leave**; they take a number |
| Import (2.45, 3.36 to 3.38) | 1215, 3929, 646, 206 | A block must not half count | yes | the feature stays, its writer is **joined** |
| Census record (2.30, 5.3) | 3831, 1448 + 360 | A time without network must not count as faults of relays | yes | **joined**: same three steps |
| Alias proof and journal (2.31, 5.10) | 860, 79 + 74 | A verdict must have its evidence (#3009) | the evidence yes; the order can give it | journal **go** |
| Own events (2.32, 5.32) | 1175, 416 | A target that misses one report | true, not worth it for a report made again each hour | **simpler** |
| NIP-77, its part piece, walks (1.11 to 1.13, 1.8) | 2264, 317, 280, 2129 | Two ways of relays to give history | yes; for a parked piece 22,909 of 23,444 sessions cover nothing (M) | **leave**; the parked piece goes with the hold of seconds |
| Check before a claim (1.9) | 1130 | Some relays cut their answer in silence (eff/finds.md) | yes, at too high a price: 249 GB in 40 h claimed nothing (#3127) | **simpler**: a check that fails is remembered |
| Statistics: working copies, days, months, rebuild (4.1, 4.2, 4.4 to 4.6, 4.8, 4.13) | 1544, 592, 789, 173, 373, 1272, 1403 | A killed fill wrote 360 of 400 rows into an emptied table (statistics.md) | yes: a count cannot be written twice | **another way**, already designed: `counted` (#3063, #3102) |

## Why each has its form, and what is left of the reason

### The two journals
**What they are.** Before collect writes a batch into ClickHouse it writes the same batch, or its keys, into PostgreSQL. After a crash the next start reads this copy and finishes the batch.

**The journal of history.** One kill left 2,304 events with no relay beside them; "2,272 were never served again", so `doctor` was red for ever. The numbers in #1405: 2,197 ephemeral, 65 addressable, 32 regular, 10 replaceable.
- *Ephemeral:* the default is `skip` now. Excluded by another part.
- *Regular (32):* the window was not claimed, so it is asked again. Excluded by another part.
- *Replaced versions (75):* a relay throws the old version away. Still true. The event is stored, true and readable; only "who gave it" is missing.
- *"doctor stays red for ever":* true, but this is a fault of the check. See "What doctor says".

**The journal of live.** Its true reason is the wait: live must not stand behind a disk that needs 1 to 37 s. Nobody measured that it must also *keep* the rows. Live gives 81 new events a second (M), so about 160 are in the air. The relays are asked again for that time. About 3.7% have an old date and are not found so: 6 events a stop (C).

**Cost of both:** 65 GB of rows in 44 h, about 225 GB written by PostgreSQL for a database of 183 MB (M).

### One sync, and why history makes two calls
The power-cut test with one call lost data in **4 of 38** cuts: the session was on the disk and 160 to 170 of 200 bodies were not. With two calls: 0 of 38 (M). A sync keeps no order. This is the most important measurement of the theme: it proves the rule at the top. A form with one call for live and "repair after a power cut" gives the measured fault back and then needs a repair for it. See "What broke", 2.

### Buffers by month
A piece of a table holds one month. History brings 86 months at once. Without buffers each batch makes a file for each month. That is still true. The idea "one large batch in place of the buffers" fails on the small machine: with 112 to 168 MB and 86 months a batch gives 260 to 780 rows a month (C, 2.5 KB an event). Today the median part has 1,989 rows (M).

### Two lanes
One group for all was the state before #2748, and it failed. "Write when a time has passed or enough is there" is good for each lane. It is no reason to join them.

## The proposal: one way to store, for every writer

**What it is, for a person who does not know the code.** Think of a librarian. First the books go on the shelf. When the shelf is sure, the cards that name the books are filed. When the cards are sure, the line "this delivery is complete" goes into the diary. If the lights go out, a missing card or line only means that the delivery is asked for again. Never does a card point to a book that is not there.

| Step | What is written | When |
|---|---|---|
| 0 | in PostgreSQL: an open number with writer, insert day, count of events | before anything |
| 1. things | arrivals, events, their locators; documents of the census | at once, readable at once |
| then | the number is *told*: followers may read up to it | after the answer of the inserts |
| sync | the one shared call; it covers both lanes | live does not stop for it: it goes on with the next batch |
| 2. who had them | sightings, deletion evidence, checks | when a good call covers step 1 |
| sync | the next shared call | |
| 3. claims | sessions, cursor, checkpoint of an import, round; the number goes | when a good call covers step 2 |

Live does not wait: while batch 5 writes its events, the sightings of batch 4 and the claims of batch 3 go out beside it. The number of calls stays as it is. Where ClickHouse syncs each insert itself, the wait is over at once: the same code, no second form.

**After a kill**
- *Events with no sighting.* The question "do we have it?" reads the sightings, so such an id counts as new. When it comes again it is written again with its relay, and the two equal rows merge. The record heals itself; no list is needed. The insert day stays the first one, because the merge keeps the lower day.
- *Not asked again:* old versions, and old events that came live. They stay stored, with no relay named.
- *Locators.* For an open number of a dead writer `complete(n)` runs: wait until no query of n runs, write the four locators of the events that the arrival table lists under n, sync, delete the number. One function for collect, census and import, and it runs in the background, so live starts at once.

**After a power cut**
- The same. An arrival row can be missing too: then the event is stored and one of its locators may not know it, until it comes again. For live about 6 events a cut (C). They are not found by a tag, for example. I would accept this and say it in the guide.
- No sighting can name an event that is not there. No scan of a day, no repair, no right to delete for collect.

**After a failed sync.** The batch is still in memory, so it is written again. If the process ends first, nothing was claimed. So `doubt.rs` has no case left.

**What doctor says.** DECISIONS refuses a doctor that looks away, and rightly. The open number holds the count of its events. When a cut batch is completed, that count is added to "may have no relay". Doctor is red only above it. A real fault of the writer still shows. The nightly look for such events (4.3: 1.39 G rows read, 0 found, both M) then has no work of its own: doctor asks for it.

### What each danger does to it

| Danger | Result |
|---|---|
| Kill after each step | after 0: nothing. After 1: events with no relay, asked again. After 2: relays known, time not claimed, asked again. After 3: complete |
| Slow disk, 37 s a call | events readable at once; relays and claims late by one or two calls. Memory: rows of about 100 B, at 11,000 a second 1.1 MB a second (C from 41 M an hour). The bodies wait as today |
| Hostile relay | gives an event once and never again: the event stays with no relay after a kill. No new door |
| Small machine | gains most: a PostgreSQL with 256 MB died of whole bodies (M, #3066) |
| 10 billion events | nothing reads the archive at a start or after a cut |
| Long import never run again | its number stays open; maintain completes it when its lock is free |

### What we lose, plainly
1. After a kill about 6 events of live with no relay or gone (C).
2. Old events that came live and wait with history: up to about 900 at a wait of 5 minutes, 180 at one minute (C, 3 a second). The wait of these rows alone can be shorter.
3. An event has no relay on its page for 2 to 4 s, longer on a slow disk. The page must say "just arrived", not "no relay has it".
4. After a kill a follower can meet an event twice, under two numbers.
5. An installation that keeps an ephemeral kind (default: `skip`) loses about 2 s of it at a kill. Nobody can give these again. A person who needs each of them needs the journal; I found nobody who does.
6. The answer "live is covered up to" is later by one or two calls. After a restart the gap is asked from a little further back.

### What it would take away (E)
| Part | Today | After |
|---|---|---|
| Journals of live and history | 1,663 | 0 |
| Doubt, copies of rows sent again, second insert of a cut batch | about 500 | 0 |
| Names of queries, token, replace, code 216 | 341 | about 80 |
| `complete(n)`, open number, count for doctor | - | about 250 |
| **Sum** | about 2,500 | about 330 |

The tests of the journals and of doubt go too. #3066 counted 236 tests and 3,450 s for its own, larger list; how many go by this form is not counted.

## The other places

- **Rows a month (2.13).** Keep the buffers. Replace "hot", "early", "2 a second" and the two quotas by one rule: *when the memory is full, the largest month goes; a month that waited too long goes.* Risk: a relay sends one event for each of 242 months; then 242 small parts go out after the longest wait. The limit of 2 parts a second must be shown not to be needed before it goes.
- **More bytes in merges.** An event is written about five times (M: 35 GB new, 142 by merges). Larger first files save perhaps one of these rounds (E). The order in which history asks could do more: relays that are read at the same months fill the same buffer. Not measured.
- **Proof of the disk (2.7).** Up to 1,000 reads and 20 s. Try: write a small file through ClickHouse and look for it in the folder. If ClickHouse has no way to do that without a new right, the proof stays.
- **Limit of the commit.** A fixed 5 s confirmed nothing on a slow disk (#1908). A fixed 60 s is one line. It loses the early sign of a hanging PostgreSQL, which the health check has anyway.
- **`batch`.** One row a day and writer in place of one an epoch. About 15 places in the store read it (status, doctor, backup, reconcile, the end of a day), so it goes with them, not before.
- **Census.** The rows of 5 minutes are things, the round is the claim. The number of the round comes from PostgreSQL, so the special query ids of the census go (#1912: they are there only because the number is read from the last stored round).
- **Alias verdict.** Proof first into ClickHouse, then the sync, then the verdict in PostgreSQL. After a kill between them there is a proof with no verdict: harmless, the test is made again. Item 5.10 says "keep only the last test". That loses the history of a verdict; both are possible, and the order works for either.
- **Import.** It uses the same three steps and begins its block again from the file. Today the keys of each open block stand in the table `open_body`, for its locators alone; the arrival table names them under the open number, so `open_body` goes.
- **Governor.** Leave the guards of disk, parts and memory. The signal "a batch was slow" goes: 49 of 52 halvings came from it with no danger.
- **Statistics.** They must not use this way. An event is true as soon as it is there, and twice the same is still one. A count is not: half of it is a false number. There the name comes last: rows get a run number and one row in `counted` names the runs that count. The same thought, another mechanism. **Two ways are right here.**

## What I tried to break, and what broke

1. **My first idea: the arrival table names the events of a cut batch, so a copy of relay and method in it gives each event its sighting back.** It holds at a kill and fails at a power cut: the arrival rows can be the ones that are lost. It also cost 1 to 4 B an event. **Dropped:** the sighting need not be repaired, because an id with no sighting is asked again.
2. **The lead's form: write events and sightings together, one sync, then claim; after a power cut delete the sightings with no event.** It broke in three ways. (a) It is the form that lost in 4 of 38 cuts. (b) To find those sightings, the rows of the whole insert day are read and compared: a merge can have joined the cut batch with older rows, so "the last parts" is not enough. (c) collect has no right to delete, and a copy that comes between the look and the delete leaves the fault again. The three steps need none of this.
3. **"No journal, and the known read stays as it is."** At first this looked broken, since #2655 says "who removes the journal must make the month of a cut epoch loose". I followed it: a month is loose so that a stored event with no sighting is not written *again*. Written again costs a merge and is what gives it its relay. So the loose rule is not needed for a cut batch. It stays for `provenance = off` and for events that a prune kept, where no sighting will ever come.
4. **Two relays, two lanes.** Live has event X, not yet synced; history gets "I have X" from another relay, by id only. The sighting of history must wait for the call that covers X. One rule does it: *a sighting goes when its body is covered*, with one map of ids in the air for both lanes. If live hangs, only these few sightings of history wait. Live never waits for history: it has the body in its hand and writes it too.
5. **A follower would be late by two calls** if a number is hidden until it goes. Broke my first text. Repair: *told* and *gone* are two moments. The price is one more small write in PostgreSQL for each batch.
6. **Midnight.** A sighting of 23:59:59 is written after midnight. It keeps the insert day of its number, and the open number keeps the day open. Holds.
7. **A writer that sleeps for 40 s and wakes.** Its number was completed by another, a removal ran, and now its sightings land: a sighting with no event. **This hole stays.** It is in today's form too (data.md#census-ids names it as a limit). The last step of a removal, which deletes by month again, makes it small.
8. **An import writes X, collect sees X as stored, the power goes.** Today a special rule forbids this. Here it cannot happen: the sightings of the import come after its sync, and with provenance `off` the own sync of collect covers the whole disk before it claims.
9. **Old events of live together with live.** Broke: about 3 a second over many months make about 5 parts of events and 5 of sightings each 2 s (C), more than all of history now (1.4 a second). "A few more small files" is wrong. They stay with history.

## To try before any code
1. A kill after each step with real engines, and the power-cut test, 38 cuts: no sighting without its event. If one is found, the form is wrong.
2. A real stop on staging: how many events have no relay after one hour. I expect about 6, and some hundred old ones.
3. Live beside a disk that is stopped for 40 s: events readable, memory, how late the relays are.
4. The buffers with one rule against today's rules: rows a part, over 86 and 242 months, at 112 MB.
5. Bytes written for each byte kept, one hour each, before and after.

## Not looked at
The features of the engines (theme h), the pages, the inside of the known read and of the NIP-77 session. I did not check in code each reader of `batch`, nor what the walk by arrival does with an arrival row whose event is missing. The second has to be read before the first try.
