# Theme (c): going on after a stop, over the whole product

31 December 2026. By reading only: dev b09c0d1881, DECISIONS.md, the issues, git log, items-*.tsv. Nothing was built or run.
**M** = measured (by whom is said), **C** = computed, **E** = my estimate. Lines are those of the items. Read `theme-a.md` first: its three steps (things, who had them, claims) are used here.

## The answer on one page

1. **After a stop there are only three questions**, and the product answers them in more than twenty ways:
   - *Can the work be done again with the same result?* Then do it again. This is nearly everything: import, removal, rebuild, index, backup, a day of statistics.
   - *Did somebody outside give us something that is not asked again?* Then nothing may be claimed before it is on the disk. This is collect.
   - *Do two engines have to agree?* Then one decides, and the other gets a copy that can be sent twice.
2. So three patterns are enough: **a list of pieces**, **an open number**, **a decision with a copy to send**. They must not become one: an attempt to do so is under "What broke".
3. **The open number does the work of five things of today:** fence, clean-stop mark, copies lock, pause of collect, wait for a stopped writer. Each of these was made after a real fault. The faults do not come back, because each one was "something may still be written, and nobody can see it". An open number makes it visible.
4. **16 locks become 7 and one short one** (E).
5. **What stays as it is:** the end of open sessions, the gap that is asked again, synced merges, order of a removal, restore, rebuild. They cost little or nothing while nothing happens, and what they prevent is false or lost data.
6. **Four things nobody has ever seen at work:** the daily list of parts, rows in doubt, the cleaning of torn parts in its long form, the announcement of a schema change. Not seen is not the same as not needed, so each is judged alone below.

## The table

| Place (items) | Lines | Reason found, with source | Still true? | Verdict |
|---|---|---|---|---|
| Journals of collect (2.3, 2.4) | 1,663 | 2,304 events with no relay after one kill (#1405) | about 75 of them, theme (a) | **go** |
| Rows in doubt (2.5) | 138 | A failed write is told once (#2959) | only for claimed rows | **go** |
| Names of inserts (2.8) | 341 | Rows landed up to 47.5 s after a kill (M, #1494) | yes, for a removal and the end of a day | **simpler** |
| Lock for copies (2.9) | 202 | Seven faults of one class (#3052) | yes | **joined** in the number |
| One collect, fence (2.10) | 663 with the close | Writer took its lock back 4.84 s later (M, #1500, #1511) | yes | one lock **leave**, fence **joined** |
| Close of open sessions (2.10, 1.31) | 219 (1.31) | Else a session claims time after the crash | yes | **leave** |
| Clean-stop mark (2.11) | in 2.10 | A free lock is no stopped writer; a late batch makes a closed day wrong for ever (#1571) | yes | **joined**: an open number keeps the day open |
| Collect stops for a removal (1.30, 3.10) | 418, 240 | A known id got a sighting and no event (M, #1493) | yes; stopping live for up to 300 s is not needed for it | **joined**; live keeps its sockets |
| A cut removal goes on (3.9) | 700 | No month half removed; one real fault: full disk (#3094) | yes | **simpler**, order stays |
| Question for the gap (1.5) | 118 | History comes too late for what was just missed | yes; but 47,415 windows in 40 h are asked twice (M) | **simpler**: one window, first in the queue |
| Honest live time (1.6) | 388 | "Read" over seconds with no reading is false | yes | **simpler** |
| Part piece of NIP-77 (1.13) | 280 | A long comparison should not begin again | 22,909 of 23,444 sessions cover nothing (M) | **simpler**, theme (a) |
| Pace kept over a restart (1.34) | 393 | A restart must not ask a relay too fast | yes: after some restarts live stood 43 min (M, #2655) | **leave** what the relay tells us; the rest starts again |
| Jobs and their progress, locks (2.39) | 2325 | A long job must not begin again | yes | table **leave**, functions and locks **simpler** |
| Import goes on (2.45, 3.36) | see (a) | Days of work | yes | **joined**: list of blocks |
| Alias journal (2.31) | 74 | A verdict must have its proof (#3009) | by order: proof first | **go** |
| Own events, delivery (2.32, 5.32) | 1175, 416 | A missed report | not worth it for an hourly report | **simpler** |
| Verify of the backup (3.18) | 1765 | A backup that nobody read is a hope | yes | **leave** the read, **simpler** the cycle |
| Restore (3.19, 3.20) | 1150, 549 | Needed once in years, then it must work | yes | **leave** the core |
| Daily list of parts (3.23) | 141 | A part that vanishes with no error | never seen; 40 kills broke none (M) | **go** |
| After a power cut (3.25) | 643 | Torn parts are set aside; tables were built again in 5 of 12 and 4 of 12 cuts (M) | yes: seen in the test, so "never seen" is not exact | **simpler** |
| Reconcile (3.26) | 342 | Engines of two ages after a restore: numbers clash | yes | function **leave**, command **go** |
| Rebuild (3.27, 4.8) | 1677, 1272 | A new form or a broken part must not cost the record | yes | idea **leave**; one runner with the count |
| Search index (3.28, 4.18) | 532, 177 | One statement of hours with no progress | yes | theme (h) decides the form; then a list of months |
| Schema versions, announcement (3.29) | 1756 | A role must not write into a table that changes | nobody can use it before 1.0.0 | versions **leave**; announcement and wait **not before 1.0.0** |
| Progress and stop of commands (3.45) | 1641 | A cut command left statements running for hours | yes | the stop **leave**, rest **simpler** |
| One job at a time, checkpoint (4.7) | 202 | Two runs fill one table and give false numbers | yes | one lock, one checkpoint |
| Sum tables: mark `failed` (4.4 to 4.6) | see (a) | A sum written twice is false | yes | **joined** in `counted` |
| Nightly look for halves (4.3) | 90 | A half event is unseen | 0 found in 1.39 G rows (M) | **go**, doctor asks |
| Months done, work goes on (4.2, 4.9, 4.11, 4.13) | see items | Removed months cannot be counted again | yes | **leave** the rule; runner of #3063 |
| Backup beside a long job (4.17) | 190 | No backup for days on a large installation (seen on staging) | yes | **leave** |
| Rounds of the census (5.3) | 1448 + 360 | A stop must leave a gap and no false fault | yes | **joined**: the round is the claim |
| Alert goes again (9.27) | 764 | A message that is lost at the moment of the fault | yes | **simpler**: newest state, no order |

## The three patterns

### P1. A list of pieces
**What it is.** The work is cut into pieces of some seconds. Each piece can be done twice with the same result. After each piece a mark says "done". After a stop: go on at the first piece with no mark.
**For whom.** Import (block), removal (month or 10,000 keys), rebuild (month), search index (month), compaction (partition), backup (partition), export (file), verify (piece), statistics (range).
**Why it is enough.** A kill costs one piece. Nobody has to find out what was half done.
**Two forms of the mark.** If a piece done twice gives the same *rows*, the mark can stand in PostgreSQL. If the piece *adds* (a count), the mark must be the name of the rows: `counted` in ClickHouse, beside them. That is the design of #3102, and I found nothing against it.
**Cost.** Each piece ends with a sync before its mark. So a piece is not smaller than some seconds.

### P2. An open number
**What it is.** Whoever writes events, or writes stored rows again, first takes a number in PostgreSQL. It goes when all is on the disk. As long as it is there, everybody can see that something may still come.
**Who reads it**

| Today | With the number |
|---|---|
| fence: a writer that came back must end | its last step deletes its own number; if that is gone, the writer ends |
| clean-stop mark: may the day be closed? | no number of that day is open, and no new number gets a day that is closed |
| copies lock: does a copy still run? | the copy has a number |
| pause: has collect stopped? | the removal waits for the lower numbers alone; the next numbers already know of it |
| writer stopped: does an insert still run in ClickHouse? | only `complete(n)` asks this, for one dead number |

**The rule of a removal, in simple words.** "Whoever began before me may finish. Whoever begins after me knows what I remove." Live goes on at once. Only rows inside the removed months wait or are left out. This is the design of #3066, without its files: with the three steps nothing has to be kept in a folder.

### P3. A decision with a copy to send
**What it is.** PostgreSQL decides (a relay is blocked, an address is a copy). The row has the mark "not yet copied". A tick sends it to ClickHouse and takes the mark away. Sent twice, the two rows merge.
**For whom.** State of relays, relay list, settings, own events.
**Not for** the proof of an alias: there the proof goes first and the decision after it.

## Locks

| Today | After | Why |
|---|---|---|
| collect; live; bulk | **collect** | the two lanes are one process; the number is the fence |
| census; discover | **census** and a short lock inside a transaction | `relay discover` runs beside it only now and then |
| import:n | **import:n** | two imports side by side stay |
| day_pass; day_job; rebuild:table; compact; health | **upkeep** | one heavy job at a time; it is free between two pieces |
| prune | **prune** | a removal must get in when the disk is full |
| prune_pause; prune_waits; copies | - | numbers |
| backup | **backup** | it runs for an hour beside a count (4.17), so not under upkeep |
| schema | **schema** | |
| epoch_number | short lock in one transaction | numbers must not be taken in a wrong order |

Item 2.39 says "about 6". I come to 7, since backup and prune must be able to run beside upkeep.

## Kill, slow disk, hostile relay, small machine, 10 billion events

| Danger | P1 | P2 | P3 |
|---|---|---|---|
| Kill | one piece again | events of one batch, theme (a) | row goes again |
| Slow disk | pieces take longer; a mark waits for its sync | numbers stay open longer; a removal waits longer | nothing |
| Hostile relay | it can make a piece large: the size is looked at before the start | it can hold a session open, not a number: a number lives for one batch | nothing |
| Small machine | smaller pieces, the same marks | a few rows in PostgreSQL | nothing |
| 10 billion events | a month can be too large: cut by range of ids too (#3063 has the rule) | no archive is read at a start | nothing |

## What stays, and why it earns its place

- **End of open sessions at a start.** Some lines. Without it a crash says "we were reading" until the next row. False data for ever.
- **The gap is asked again, with a margin of 180 s.** It is what makes P2 free of a journal. A larger margin costs a few known copies.
- **Order of a removal: first what points, then the event.** A stop in the middle leaves an event with nobody beside it, never the other way round.
- **Synced merges.** Without them 7 of 22 and 6 of 22 power cuts lost rows (M); with them none.
- **Restore.** Rare, and all depends on it. About half of its lines are states that follow from the proofs of the backup; that is for part 8.
- **Rebuild.** It is the answer to every loss of a table that can be computed, and lets us change a table with no new record. That makes three other repairs short.
- **The stop of running statements when a command ends.** A person who presses Ctrl-C believes that it has ended.
- **What a relay told us about its pace.** Lost at each restart it would bring refusals back.

## What goes or gets short, with what we lose

- **Daily list of parts (3.23).** It finds a part that is gone with no error. We lose exactly this. ClickHouse has its own list of the parts of a table only while it runs, so a folder that is deleted by hand between two starts is not told. Backups and the read of doctor find a missing month, not a missing small part. I would let it go: the case is a hand in the folder. If the owner says no, 141 lines are its price.
- **After a power cut (3.25).** Keep: read what ClickHouse set aside; a table that can be computed is built again; for the record say which month and how much. Drop: the numbers of blocks per table that tell a torn part of an unfinished batch from a loss. **We lose** the certainty "this torn part was nothing". After a cut a message would say "one part of December was not readable; it held at most the last seconds", also when nothing is missing. And a rebuild runs more often: today it ran in 5 of 12 cuts of the test (M). On a large installation a rebuild takes hours. **So the test "is the part newer than the last sync" must stay in one line** (number of the block against the one number noted at the last sync), or this change costs more than it saves. The estimate in the item (350 lines) is then too high; I say 250 (E).
- **Nightly look (4.3).** 1.39 G rows read for nothing. Doctor asks it when a person wants to know.
- **Announcement of a schema change (3.29).** The need is true after 1.0.0. Before it, each role reads it at each tick for nobody. It is written when the first migration is, in the form that this migration needs.
- **Delivery with retries (5.32).** For the hourly report the next one is the retry. For the ranking a mark "sent up to here" for each target.
- **Command `reconcile`.** Start and restore call the function. What a person could do with the command, a restart does.

## What I tried to break, and what broke

1. **One pattern for all.** I tried to make collect a list of pieces ("window asked: done"). It fails for live: nobody can give the last two seconds again in full. I tried to make a removal an open number only. It fails too: it lasts for hours, and a day would stay open that long. So a removal is a list of pieces *and* has a number at its beginning. Three patterns are the least that I found.
2. **A removal that is a list of pieces and a full disk.** If upkeep has one lock and a rebuild holds it for a day, the removal that would free the disk waits for the job that fills it. Broke. Repair: the lock is free between two pieces, the piece is short, and the removal asks first. A single statement that cannot be cut still holds it. Today's text knows this case (data.md, prune beside the day job), so the test for it stays.
3. **The number as fence, with a process that sleeps.** Collect sleeps for 40 s (a laptop is closed). Another process completes its number and removes a month. Collect wakes and sends the insert that it had ready. A sighting with no event. **The hole stays**, as today. The last piece of a removal deletes the rows of its months a second time, which leaves only a sleep longer than the removal. On one machine ClickHouse sleeps too, so it is rare, but on two hosts it can happen.
4. **A number whose writer never comes back.** An import is cut and never run again: its number would hold the day open and every removal back. Today the same is solved by maintain. It must stay: *a number whose lock is free for 30 s is completed by maintain, or by the removal that waits.* Without a running maintain nothing completes it, and `status` has to say so.
5. **"Do it again" for an export and a backup.** The record changes meanwhile, so the second half does not fit the first. For the backup this is allowed already (each part of the table is a piece of its own, and restore reconciles). An event with no sighting heals itself; a sighting with no event does not. The backup has the right order already: sessions, sightings, events (deploy.md, "Order across tables"), and the new form needs it to stay. One thing goes with it: a restore removes the events that this order leaves without a sighting. They may stay, for the next copy gives them their relay. For an export the cut by insert day holds, as only closed days go out.
6. **A backup while a number is open.** Today it waits until the journal is empty, and is refused when collect is stopped. With no journal the reason goes: what is missing in the backup was not claimed, as sessions are copied first. For the cursors in PostgreSQL the restore must take the older of the two claims, which reconcile does at a start; I did not follow each cursor.
7. **"PostgreSQL decides" after a restore of only one engine.** The copy in ClickHouse is newer than the decision. That is why reconcile stays.
8. **The count for doctor.** A kill between `complete(n)` and the note of its count would make doctor red. Both are one transaction in PostgreSQL. Holds.
9. **40 kills in a row.** Each leaves about 6 events with no relay. A machine that is killed each hour for a year leaves about 50,000 (C) of some billion. No repair is worth it.

## Order of work, so that nothing is open in between
1. The tries of theme (a). If they fail, P2 keeps a journal and most of this file is void but for P1 and the locks.
2. Numbers for every writer, and `complete(n)`.
3. The removal by the rule of numbers; only then fence, mark, pause and copies lock go, each with the test of the fault that made it.
4. The locks, last. They cost little while they stand.

**Each fault that made one of these things keeps one test**, in the new form: #1405, #1493, #1494, #1500, #1571, #3009, #3052, #3094. That is the way to see that a short form is not just a forgetful one.

## Size (E)
| | Today | After |
|---|---|---|
| Journals, doubt, names, copies, fence, mark, pause (collect and prune side) | about 3,900 | about 700 |
| A removal that goes on | 700 | about 250 |
| Jobs and locks | 2,325 | about 1,700 |
| After a power cut, list of parts, nightly look | 874 | about 400 |
| Announcement of a schema change | about 900 | 0 before 1.0.0 |

The first line overlaps with the sum in `theme-a.md`. Do not add the two.

## Not looked at
The inside of restore and verify line by line, the upgrade in area 9, and how long a `DELETE` waits behind a merge (open in #3066, 6.4). The last one decides how long a removal takes with P2 and has to be measured.
