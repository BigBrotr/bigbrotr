# Theme (g): removing

Read at `b09c0d1881`, 31 December. Nothing was built, run or measured by me. A number has its source beside it. "Estimate" is a reader's or mine. "Not known" means that no source has it.

## The answer in short

1. **Removing is about 5,950 lines in the store alone, comments included** (`prune.rs` 2,578 without its tests, `prune/*.rs` 3,371; counted), and more in `keep`, collect, statistics and the answers. Issue #2640 says that no removal was ever run on the large installation. Question 5 of `ask-3.md` can confirm it in one read; do that before any decision below.
2. **Most of the length has one cause.** A removal is a one-time act, and collect does not know of it. So everything that collect holds in memory can bring a removed row back, and each way back got its own guard: a pause, a fence, a proof of the pause, a proof of the lock before each statement, a last delete, a copy lock.
3. **Proposal: a removal becomes a rule that every writer obeys**, for example "no event before 2025-03" or "no event of this author up to T". The rule is written first. Whoever writes to the record checks it at the last moment before a write. Deleting is then only cleaning, and it can be cut and run again at any point.
4. With that, live never stops for a removal, and about 3,000 to 3,500 lines can go (estimate, sum below). **It is not proven.** Two of the six holes that I found in it need a test on the engines before anybody builds it (section 5).
5. What must stay: the question before a removal, removal by author and by id, "removed" as an answer that differs from "absent", the newest profile of each person, and the kept counts of removed months.

## 1. Every place that removes, hides or marks

"Lines" are those of the items. "Reader" is the verdict of the person who read that area. "Mine" is this theme. A number after DECISIONS is the line of that file.

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 3.1 `prune --before` | 838 | A disk fills; only whole months give space at once (flow.md, "Freeing space") | true | simpler | **join**: it moves the floor |
| 3.2 `keep` | 701 | The same, with no person. 24 h of notice, because "a typing error must never delete data" (DECISIONS 96, 97) | true | simpler | **join**: it moves the floor by itself; the notice stays |
| 3.3 newest profile, follow list, relay list stay | 386 | With 180 days of history 8.7% of authors had no profile, 13.3% no follow list, 38.5% no relay list (DECISIONS 78, measured) | true | ask | **leave** (section 4) |
| 3.4 counts of a removed month | 505 | "Nothing else can count them again." Copying the tables was refused, because their merges rewrite them each day (DECISIONS 88, 90, 91) | first half true; second half would no longer hold with a floor | other way | **leave now**, simpler later |
| 4.9 the same counts in the statistics | 355 | The same, and the `readded` columns: events that come again after the removal | `readded` has no work when nothing comes again | simpler | **join** with the floor |
| 3.5 `--provenance`, `--kinds --to` | 340 | A smaller record that keeps the events (DECISIONS 92 to 94) | true, but no use is known | go | **go** |
| 3.6 `--marked` | 434 | Deleted or expired events stored poorer, only by command (#2643, #2451) | true, not worth it: saves space on few events | go | **go** |
| 3.7 kind, author, id | 1,124 | A person asks to be removed; a wrong kind was stored | true for author and id | simpler | **simpler**: author and id stay |
| 3.8 undo one import | 753 | "No import can be undone" (#720, #2059) | true, not worth it: a restore, or a new installation, does it | go | **go** |
| 3.9 a cut removal goes on | 700 | A kill between two steps left months half removed; proofs of the lock (`lock_session_lost`) | true for today's steps, excluded by the rule | simpler | **join** |
| 3.10, 1.30 live stops during a removal | 240 + 418 | A copy of a removed id was written as a sighting with no body; `doctor` exit 3 (#1493, #1513, measured) | the fault is real; the pause is not the only cure | other way | **join** |
| 3.11 room before a rewrite | 286 | A rewrite needs the size of a month free | true only for the forms that rewrite | other way | goes with 3.5, 3.6, 3.8 |
| 3.12 compaction; 2.41 doubles | 586 + 116 | Exact counts, and the space of deleted rows returns only at a merge. A full month: 197 GB, 1,985 s (measured) | true | simpler | **simpler**, as the reader says |
| 2.9 copy locks | 202 | A statement that writes stored rows again goes on after its client died | true today; excluded if such statements also obey the rule | go | goes, but only with the rule |
| 2.44 keep removed | 282 | A removed author must not return with the next relay | true | simpler | **the core of the proposal** |
| 1.16, 4.35 is a deleted event gone from each relay | 535 + 464 | A question of the observatory. 3,662 CPU s on 30 December for 1,076 rows (measured) | true; the price is wrong | other way | other theme (b); count it another way |
| 1.26 audit | 812 | What a relay lost or deleted | true | ask | theme (b) |
| 4.28 deletion requests | 545 | A number of the observatory | true | other way | theme (a); not a removal |
| 1.28, 3.39, 4.11 refetch | 346 + 776 + 148 | Events stored poorer get full again | exists only because of the poorer levels | ask / go / simpler | **go** if the levels shrink |
| 2.25, 9.5 four levels | 701 + 1,636 | Kinds 4 and 1059 are 8.8% of the events and 58% of the compressed content (DECISIONS 94, measured) | true for `lean`; no measure found for `meta` | ask / simpler | **simpler**: full, lean, skip |
| 1.29, 2.15, 9.6 provenance off | 0 + 117 + 97 | A smaller record | true, against the purpose: "who holds what" is the product | go | **go** |
| 2.35, 6.36 hidden kinds stand apart | 0 + 140 | The size of a read would tell a stranger that a hidden event exists (DECISIONS 68) | true in theory, never shown in use | ask | **ask the owner** (section 4) |
| 6.16 what an answer leaves out | 712 | An answer never claims more than it saw | true | simpler | simpler, with one word for "removed" |
| 6.17 marks: deleted, vanished, expired, replaced | 748 | A reader must see that an author asked for deletion | true; the rule is written three times | simpler | **join** the three |
| 2.27 presence | 1,398 | "Does this relay have it" | true | simpler | theme (b) |
| 9.38 question before a removal | 438 | A person types the name back | true | keep | **leave** |

## 2. Why the present form is as it is

These were real faults, so each must stay excluded by whatever replaces them.

- **A body that never comes back.** collect keeps a map "this id is known". After a removal the map still says "known". The next copy was stored as "seen at relay X", with no event. Shown with the real map (#1493).
- **Rows that were judged before the removal and land after it.** An old row waits up to 300 s in memory; a NIP-77 session holds rows; an answer is on its way. For these cases "let the map forget" was refused in `collect.md#prune-pause`. That refusal is right.
- **A dead writer that still writes.** Rows landed 6.7 to 47.5 s after a kill (measured).
- **A writer that lost its lock and looks stopped** for 0.1 to 5 s (plan PR #1503, measured). The fence came from this.
- **A full disk that could not be freed**, because the removal had to write its own log first (#3094, repaired in #3105).
- **One gap is still open and stated in the text:** an insert that passed its check some milliseconds before the end.

## 3. The proposal: a rule, then cleaning

**What it is.** One table in PostgreSQL with a few rows, for example:

    floor        2025-03
    author       <key>   up to 1798700000
    event        <id>

**How it works.**

1. The removal writes its rule and takes a number from the same line of numbers as every epoch. An epoch is one write of collect; each takes its number in one PostgreSQL transaction, under one lock. That exists today (`open_epoch.rs`).
2. From then on, each writer checks the rule in the transaction that gives it its number. A row that the rule names is not written, whatever the map or the waiting row says. Live, history and import use the same check.
3. The removal waits until no write with a lower number is open. That list also exists today. A killed writer stays on it until it has provably stopped.
4. Then it drops the months or deletes the rows. If it is cut, it runs again from the start, because the rule says what must be gone.

**Why this works where "forget" failed.** "Forget" tried to repair what collect remembers, and there are four places that remember. The rule does not care what collect remembers: it stands at the only door through which a row can go. For authors and ids the door is built already (`policy.rs`, `Removed`); today it is read only when collect starts.

| | Today | With the rule |
|---|---|---|
| Live during a removal | stops, up to minutes; seconds of arrival time are lost | goes on |
| A kill in the middle | logged steps, each with its restart | run it again |
| The gap of milliseconds | open, stated | closed: the number is open until the write is confirmed |
| Full disk | took a special repair | the rule is in PostgreSQL; dropping needs no room. If both databases share the disk, one small row is still needed |
| 10 billion events | dropping a month costs the same at any size | the same |
| Old copies after a removal | relays send them again; at most 256,000 rows a day, 3.7% of live (item 2.13; #3066 counts there all rows older than one hour, so those of a removed month are fewer) | refused at the door |

**Lines that can go** (sum of the readers' estimates, not counted by me): before 450, keep 350, restart 500, pause 240 + 300, copy locks 200, room 250, kinds and authors 300, compaction 250: about 2,840. The forms that go by themselves (3.5, 3.6, 3.8): about 1,500. Together about 4,300, and overlaps are likely. The rule and its tests cost perhaps 300 to 500 new lines. I would promise 3,000 to 3,500, not more.

**What we lose.** An event of a removed month that comes again is not stored and not counted as "came again". A single month cannot be removed from the middle; only everything before a date. Undo of an import, the poorer forms and `--provenance` are gone.

**The lead's direction** was: old months go beside a running collect; a removal by name stops collect. The first half holds. The second half is not needed once the rule is read at each write: author and id use the same door, and stopping would keep the pause, the fence and their tests alive for the rarest case. If the rule is *not* built, the lead's form is the better one of the two that remain.

## 4. What stays, and why it earns its place

- **The question before a removal (9.38, 438 lines).** It is the only step here that nothing can undo. A plan with sizes, then the name typed back, is cheap against a lost archive.
- **24 hours of notice for `keep`.** Same reason: a wrong digit in a file. The reader of 3.2 would drop it; I would not. With the rule it is small: the floor has a date from which it holds.
- **Removal by author and by id.** People will ask, and may have a right to it. Kept away for good, also through an import or a restore.
- **"Removed" is not "absent".** If a removed month read as "the relay does not have it", the product would state something false. The floor makes this simpler: one date answers it for all months.
- **The newest profile, follow list and relay list (3.3).** Without them "who is this person" has no answer for 8.7% to 38.5% of the authors. I tested the simpler form "drop the month and ask the relays again": it costs a walk over all relays after each removal, and it loses every profile that no relay serves any more. So the 386 lines stay.
- **Counts of removed months (3.4).** They cannot be made again. Today a copy goes into the record: 15.6 MB for 12.3 MB of rows; one table, `author_day`, takes 206 MB for 78 months. That is cheap. A later form: with a floor, nothing changes below it, so the statistics of those months could be backed up as they stand. But only 9 of the 28 tables are cut by month today (counted in `statistics.sql`), so this is a change of 19 tables. Not now.
- **Hidden kinds apart (2.35, 6.36).** It costs few lines, but doubles the parts of five tables. The fault is that a stranger could learn from the size of a read that a hidden event exists. Nobody has shown it on this product. It is a promise to people, not a technical matter, so it is the owner's. My advice: keep it while private messages are stored at all.

## 5. What I tried to break, and what broke

| Attack | Result |
|---|---|
| A row waits 300 s in memory, the month is removed, then the row is written | holds: the door is at the write |
| collect is killed, its insert lands 47 s later | holds: its number is open, the removal waits |
| **Live packs its rows before it asks for the number** (`take_whole` stores the packed epoch in the same transaction) | **broke.** A check inside the transaction comes too late. Repair: the transaction names the version of the rule that was used; if it is not the current one, nothing is written, and the lane filters and tries again |
| **collect dies with an epoch in its journal. The next start sends it again under a new, higher number** (`take_again`) | **broke.** The old rows pass the wait. Repair: the start filters the journal by the rule too. For live this looks harmless, because a row that lands twice has one key and merges (flow.md#one-sync). The journal of history is checked by a digest, and I did not follow that path to its end. **Needs a test on the engines first** |
| **A new version of an old profile arrives below the floor, between reading the month and replacing it** | **broke.** The new version is lost. Repair: rows of these three kinds below the floor wait while a month is replaced. They are rare, but how long a month takes is **not known**. **Needs a test** |
| The map says "known" for a removed profile below the floor | broke in the same way. Repair: below the floor, ask the record and not the map |
| A person wants the months back | broke: the rule refuses them. Repair: a command takes the rule back, and collect starts again with an empty map |
| A kind is removed while the file still collects it | today's refusal must stay: first `skip` in the file, then remove |
| Import writes a block of a million rows | holds: the removal waits for that block. How long: not measured |
| History has an open write | holds: the removal waits for it. With a hung ClickHouse it waits on, and must say so |
| A stranger sends endless old events | holds, and better than today: they are refused before a write |
| Smallest machine | holds: one small row to read at each write. The check of the authors and ids is in memory today already |
| Power cut after the rule, before the delete | holds: the next run cleans |

Six things broke. Four have a plain repair. Two (the journal after a crash, and the profile during the replace) decide whether the proposal is right.

## 6. Order that I recommend

1. Run question 5 of `ask-3.md`: was any removal ever used, and how long did it hold collect?
2. Take away what stands alone: `--provenance`, `--to`, `--marked`, undo of an import, provenance off. This needs no new design.
3. Write the two tests of section 5 against a small trial of the rule.
4. If both hold: build the rule, then remove the pause, the fence's use by removals, the steps and the copy locks in one change. If one fails: take the lead's form and keep the pause for removals by name.
