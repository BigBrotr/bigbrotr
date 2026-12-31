# Theme (b): what is known, what is not, since when

Read at `b09c0d1881`, 31 December. Nothing was built and nothing ran on an engine. A number has its source beside it. "Estimate" is a reader's or mine. "Model" is a small Python script of mine with made data: it shows that a thing can happen, never how often. Lines are those of the items: code, no tests.

## The answer in short

1. **The rule stays whole:** unknown is never zero, and "absent" needs a proof with a time. The work is to write it once, not to make it weaker.
2. **"Which time of this relay was read" is worked out in seven places, by two rules that can disagree** about the same month (section 3.1). One table, filled when a session is stored, can take the place of the night job, of its guard and of one rule. It exists already for the last days (`session_span`). About 800 lines (estimate). It needs one trial.
3. **"I read this" is said too late.** What was read is claimed only after a check, and a walk that is cut before it loses all: 357 of 2,144 GB in two days (#2640). Finish #3127, then claim each page when it is stored, and test the relay once a day, not each stretch of time.
4. **Presence of an event stays**, with its four words, its two times and its horizons. It looks too long, but each part came from a fault that was seen. Only its copies go.
5. **For a person:** one sentence with two numbers, one list "left out, and why", and few words for a missing number.

## The table

"Join" says with what. "Reader" is the verdict of the item; where mine differs, section 3 or 4 says why.

| Place (item) | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| **Which time was read** | | | | | |
| 2.26 `sessions`, and the state built from it | 1,744 | Nobody could tell "not there" from "not asked". "A table of absences cannot store a return" (DECISIONS) | true | simpler | **leave** the rows, **join** the readers |
| 2.26 notes in the JSON text `filter`, read back by 83 places in 16 files (grep) | in 2.26 | A new note needs no new column | no longer: ten kinds of session are known (#2655) | simpler | **simpler**: real columns |
| 2.37 `session_span` | 132 with two others | A count read 7,535 rows and 30 ms; from `sessions` 248,993 rows and 132 ms (data.md#session-span) | true | keep | **join**: this is the form to keep, for all days |
| 4.31 `coverage_span`, `coverage_month` | 498 | A count by month must not read all sessions | excluded once the table above has all days | simpler | **join** with it |
| 4.32 a relay that does not fit is left out | 233 | 514 of 953 statements refused in a day (cost.out); three faults of one kind (#3048) | true today; nothing to guard once a row is one relay and one month | go | **go**, after the join, not before |
| 2.26, 6.15 the rule "90 % of the time": `window.rs`, `covered_window.sql`, `denominators.sql` | about 620 | A free time, a month, and an older day each got a form | true need, one form is enough | simpler | **join** |
| 6.15 `weighted_share` | in 1,055 | "A month whose three largest relays are not covered has a fine relay ratio and has lost most of its events" (statistics.md#coverage) | true, but a count of a free time does not have it, so it warns on one page only | simpler | **other form**: name the largest relays that were not read |
| 2.58 `bb.derived_state`, `month_relays`, `month_coverage`, `bb.coverage` | 184 | For people who write SQL | `derived_state`: only tests and texts name the view | simpler | `derived_state` **goes**, the rest **join** |
| **When it may be said** | | | | | |
| 1.9 nothing claimed before a check by ids | 1,130 | A relay that hides events must not count as read. 1 of 12 measured leaves events out (#3127) | true of the relay, not of each stretch | other way | **other way** (3.2) |
| 1.13 an unfinished piece is kept | 280 | NIP-77 lists of a cut session would be asked again | goes when each piece claims | other way | **join** with 1.9 |
| 1.15 ids that only others gave | 335 | The only test that finds events a relay never showed | true; 3.74 M ids asked, 1,953 served, 62 of 1,739 relays (#2640) | other way | **join** with 1.9: once a day |
| 1.14 ids listed and not served | 573 | "Announced is not served": a list alone proves no copy | true | simpler | **simpler**: the word stays, the excuses by a second host go into the test of the relay |
| 1.5 the gap after live drops | 118 | Events of the gap are missing | true | other way | **join**: a gap is a stretch that nobody claimed |
| 1.6 honest time of live | 388 | Nine ways to claim time that nobody read: a sleep, a dead socket, a cut frame (#3121) | true, all seen in code or runs | simpler | **leave** the nine cases as tests; **simpler** code |
| 1.24, 1.25 hourly and daily comparison | 503 | Live misses events | true but small: 3.5 % of first copies (#2640, 401 relays) | simpler, other way | **less often**, once it is known which events live misses |
| 1.17 restricted kinds | 8 | Relays hide them from strangers; strfry hides 4 and 1059 by default | true | keep | **leave** |
| **Has this relay this event** | | | | | |
| 6.18, 2.27 presence: four words, five reasons, two times | 649 + 1,398 | "Five lists of the same exceptions had drifted apart" (DECISIONS); two times since #3006 | true | keep, simpler | **leave** the rule, **join** its copies (3.3) |
| 2.27 horizon, and horizon of one kind (`retention`) | in 2.27 | One row per event "makes gone the normal end of most sightings"; relays drop notes and keep profiles (data.md#transitions) | true | simpler | **leave** |
| 1.26 audit | 812 | Without it the record says "it had it" for ever | true: 338,032 events gone found in months under 30 days old (#2640) | ask | **leave** for young months, **less often** for old ones (3.4) |
| 2.28 `samples` | 867 | A proof that can be read again | true for deletions; the other reasons end in one page | simpler | **simpler**, falls with 1.9 |
| 1.16, 4.35 is a deleted event really gone | 535 + 464 | A relay can hide it from lists and still serve it | true; price wrong: 3,662 CPU s for 1,076 rows (cost.out, 30 Dec) | other way | **other way**: a small job each day |
| 4.34 removals of a relay and `id_checks` | 315 | How much a relay removes, by cause | true; 319,163 changes counted in 5 s from the rows (#3063) | simpler | **simpler** |
| 4.36 gone everywhere; authors left out | 708 | Questions of worth to research | true, but cannot be answered now, nor by waiting alone (3.4) | ask | **out for now**, the rows stay; owner decides |
| 6.21 relays after a deletion | 376 | A list for one event | the event page says it with presence | go | **go** |
| 2.56 `gone_month` | in 165 | A view for SQL | no page reads it | simpler | **go** |
| **Of an event** | | | | | |
| 6.17 marks: deleted, vanished, expired, replaced | 748 | A deleted note must not look normal | true; written three times | simpler | **join** in one function; requests of today read beside |
| **Of our own view** | | | | | |
| 5.3 rounds of 5 minutes | 1,448 + 360 | A time without network counted as failures of relays | true; the fact is held twice | other way | **join**: the round row alone says "trusted or not" |
| 5.4 canary | 768 | The old product had 70,203 rows "network unreachable" counted against relays (5.4) | true; 530 rounds, never a fault (#2640) | other way | **other way**, with a correction (section 5); #2640 asks for a simulation first |
| 5.6 guard; 5.16 one sentence of state | 14 + 174 | "Refused" is not "down" | true | keep | **leave** |
| 4.3 daily check "event without a sighting" | 90 | A fault of the writer would stay hidden | tests and `doctor --full` do it: 2 days, 0 faults, 34 min a day (#2640) | – | **move** to `doctor --full` |
| **Beside an answer** | | | | | |
| 6.16, 4.12 what is left out; failed counts | 712 + 349 | "A page that showed 0 … would read as a measurement" (DECISIONS) | true | simpler | **join** in one list |
| 7.8 13 words for a missing number | 965 | The same | true; 91 calls, 27 without the list (#3068) | simpler | **simpler** (3.5) |
| 7.26 coverage page | 1,478 | What is still missing | true | simpler | **simpler**: a cell for each month |
| 7.47 counts add up | 627 | Two numbers on one page that differ look like a fault | true | simpler | **simpler** |
| 2.52 `config_log`, `kind_lists` | in 244 | What was asked on that day; without it an old zero cannot be read | true | keep | **leave** |

Months removed by us (3.4, 4.9) and people's newest versions (3.3) are in `theme-g.md`; I found nothing against it there.

## 1. Who uses each proof in the end

A proof is worth what its last reader is worth.

| Proof | Ends in | So |
|---|---|---|
| Time read of a relay | the plan of history, the number beside each count, "absent" of one event | the most important fact of this theme |
| Time a proof was made (`started`, `lists_ms`) | "absent", removals, authors left out | cannot be thrown away when windows are joined |
| `transitions`, `retention` | event page, relay page ("keeps the last N days"), removals | earns its place |
| `compared` of an audit | the share of removals | earns its place: without it 40 gone says nothing |
| `samples` of deleted events | the answer "still serves deleted events" | the only proof of it |
| `samples` of ids held elsewhere | one page of checks; whether a stretch counts | far too many for that use |
| ids missing at a walk (`missing_known`) | the choice whether a walk counts | **no page shows it** |
| `statuses` in `coverage_month` | an example of SQL in the help | **no page and no plan reads it** |
| `bb.derived_state`, `bb.gone_month` | tests and texts | **nobody** |

## 2. Why the present forms are as they are

Each of these was seen, so what replaces them must still exclude it.

- **An event that came during a session read as absent**, and one that expired while an audit ran read as an unexplained loss, "the one cause that is shown as a loss" (#3006). Hence two times in a row.
- **An event that came back stayed absent**, because a comparison writes no new sighting (#755). Hence `back`.
- **A replaced profile looked like a lie:** 72 of 72 ids that three relays served were old versions (#2628). 15 of 16 failed walks were events that came late (collect.md, 23 December). Hence no kinds with versions, and only events older than an hour.
- **One relay stopped the coverage of all**, as it took only lists with 1,085 runs of kinds (#3048).
- **A month counted twice** when two sessions covered the same window (#3048, found by reading; 0 of 719,753 rows on staging).
- **A sleep of the computer counted as time read** (#3121).

## 3. The proposals

### 3.1 One table of the time that was read

**What it is.** When a session ends, the engine itself adds its window to a small table, by a view at insert. `session_span` does this today, but counts use it only for the days that the night job has not closed. The night job then builds `coverage_span` and `coverage_month` from the sessions once more.

**What I propose.** Keep only the first, with another key: relay, month of the events, name of the list of kinds. Each entry is `(from, to, insert day)`. A session over three months gives three entries. The same window twice is there once. One rule reads it, for a month and for any other time.

**Two faults that go with it.**

- *Two rules.* For a month, a kind counts as skipped if any session of the month skipped it, also when a later one asked for it (statistics.md: "too few relays covered, never too many"). For a free time it counts as skipped only where no session asked for it. So November asked as a month and November asked by dates can give two numbers of relays. In my model the month always said less, never more. How often on staging: not measured.
- *Half and half.* A relay read half by pages and half by NIP-77 is "not covered" today, by rule. Both are full answers for their part. Joined, it is covered. How often: not measured.

**Cost and gain.** Gone: the night step (12 CPU s on a good day, 782 on 30 December, cost.out), the guard for large relays, one of two rules, most of four views. About 800 lines (estimate: 420 of 498, 233, 150 of the rules). More: one table with more rows than `coverage_span`; `coverage_month` has 719,753 on staging and 3.6 MB for 818,903 in a trial (statistics.md), so the same order. The list of kinds is a name and not 2,000 runs in each row.

**Lost.** Nothing that a page shows. Windows that failed are read from the sessions of the one relay that is looked at.

**When it is hard.**

| Case | What happens |
|---|---|
| Kill between the session and the view | the insert is sent again; a window twice is there once |
| Slow disk | one small write with each session, as today |
| Hostile relay that cuts always | about 300 connections a day (statistics.md), so about 9,000 entries of 20 bytes in a month: 180 KB |
| 10 billion events | does not grow with events, only with relays, months and sessions |
| Small machine | rebuilt month by month: 6.6 M sessions in 8 s and 38 MB (data.md, for today's form) |

**Trial first:** a read of the whole time over 700,000 rows against 32 ms of CPU today. If it is over about 100 ms, `serve` keeps the result in memory, as it does today.

### 3.2 Claim what was read at once, test the relay

**Today.** Before "I read this time" is written, the relay is asked for ids that it should have shown. In a long walk that happens after 100 pages. Relay 883 was asked for one window 97 times, about 68 pages and 26 MB each time, and nothing was ever claimed (`2655m/walks-table.md`).

**Proposal.**

1. Each stored page claims the time above its oldest event, by the pure rule of PR #3127. The claim goes in the same write as the events, at most one row for each write of collect.
2. Once a day each relay is asked for 20 ids that others hold and that lie in time it claims. Honest and quiet: nothing is written but the date.
3. If the relay serves one, the hour of that event is asked again as a list. If the event is in the list now, it came late: the relay is honest, and the new answer counts. If the relay serves it and still does not list it, it hides events. Then it gets a dated mark: "from this day back to the last good test, its silence is no proof". Coverage and presence read the mark.

**Gain.** In 40 hours 249 GB of page walks claimed nothing (`walks2.staging.out`). #3127 alone already saves most of the walks that the relay broke off after whole pages (147 GB) or at a large message (16 GB). It leaves those that our own brake on history (its credit) stopped after whole pages: 6,428 walks, 83 GB. A claim with each page saves these too, and then the check at each stop, which #3127 adds, is not needed. About 98 % of the questions for ids go. Code: about 1,000 of 1,745 lines of 1.9, 1.13 and 1.15 (estimate, unsure).

**A number that I read in another way than the lead.** 1,953 ids were served, by 62 relays, on 76 days of a relay (#2640). The lead concludes: single late events. But that is 26 ids for each such day, so they come in groups. A relay that received a batch late looks like that, and so does a relay that hides. The samples cannot tell which. Step 3 can, and that is why it is there.

**Lost, and it must be said.** Up to a day, "absent" can be shown for a relay that began to hide events. And small lies are found later:

| The relay hides | found in 1 day | 7 days | 30 days |
|---|---:|---:|---:|
| 15 % | 96 % | 100 % | 100 % |
| 5 % | 64 % | 99.9 % | 100 % |
| 1 % | 18 % | 76 % | 99.8 % |

(Calculated; it holds if hidden events are spread evenly.) I think it is right. Relays that leave events out do exist, but it is a habit of the relay, not of one stretch of time. And the wording is honest if the page says "it did not give it when asked on 30 December" and not "it does not have it".

**Order.** #3127 first. Without its rules a page claim is false for relays that cut inside one second or leave events out.

### 3.3 Presence: one rule, its copies go

The view `event_presence` has 226 lines. I looked for a shorter rule and found none that keeps the faults of section 2 out. What can go are the other writings of "a removal holds now": in the list for NIP-77 (`dedupe/relay.rs`, 622 lines), in the check of deletions, in the month tables.

- **The list for NIP-77 may be simpler, but not careless.** The item says that a mistake costs 64 bytes. That is true for an id too few. It is false for a removed id left in: section 5. So: all copies, less those whose last row is `gone`, less those below a horizon, **also that of one kind**.
- The causes of a removal stay in two forms, by decision: by key is needed for one event (DECISIONS), and a test compares them.

### 3.4 Audits and the questions on top

- **Young months: leave.** 1,618 audits found 338,032 events gone. This is the only source for "how long does a relay keep events".
- **Old months: once a month in place of once a week.** The lead's direction is "seldom", from 19 audits with none gone. The direction is fine, the number is thin: with 19 audits up to 15 % of them could still find something (95 %, calculated). So less often, not never. Nothing false follows: each answer has the day of its proof.
- **The horizon by asking for the oldest event (item 1.26): no.** A relay that drops notes and keeps profiles has a very old oldest event. That is why the horizon of one kind exists.
- **Gone everywhere, authors left out (4.36).** 0 of 43,661 cells have an audit. Waiting will not repair it: a relay without NIP-77 has no audit (#755), and one such holder makes an event unknown. So take the pages out, keep the rows, and tell the owner the true price: a way to audit relays by pages.

### 3.5 What a person reads beside a number

- **One sentence:** "1,294 of 1,482 relays read for this time. Not read: relay.a, relay.b, relay.c." The three names are the largest by events. It says what `weighted_share` tried to say, and a person can act on it.
- **One list "left out":** what, which, why. It takes kinds not stored, tags not stored, private kinds, days without sightings, counts that failed.
- **A value carries its reason.** In code a number is `known` or `why not`, so no page can forget it. This is the real gain; the number of words is second.
- **Five groups for a visitor:** not yet; not kept here; private; ask for less; not known. The 13 exact words may stay in the API: they are some 30 lines.

## 4. What stays, and why it earns its place

- **`sessions` as the only truth.** Every other table of this theme can be made again from it, in seconds.
- **Unknown is not zero.** With a new installation most old months are not read. Without this, every chart of the first weeks is false.
- **Four words for an event.** "Announced" looks like a detail; without it a relay that lists ids and serves none counts as a holder.
- **Horizons.** Without them a relay that keeps 30 days writes a row for nearly each event it ever had: 43 to 47 bytes each (#3006).
- **Restricted kinds are never "absent".** Eight lines protect from a false statement about private messages.
- **"Refuses us" is not "down".** Same cost, same reason.
- **`config_log` and the names of kind lists.** A few rows; they alone say what an old zero means.

## 5. What I tried to break, and what broke

| Attack on my own proposal | Result |
|---|---|
| Windows joined in random order, one step twice | **holds**: 12,000 made cells, all equal to the sessions (model) |
| Use the joined windows for "absent" too, with their newest time | **broke**: false "absent" in 2,464 of 20,000 made cases. An old window takes the time of a new one. So one event, removals and authors left out must read `sessions`; the joined table is for coverage only |
| Coverage is fresh, the count is of last night | **broke**: a relay read this morning would count as covered beside a number that lacks its events. Repair: each entry has its insert day, and a count of closed days takes only entries up to its day |
| A session over 84 months in a table cut by month | **broke** as a design: 84 small parts for one insert. Repair: month in the order, no partitions |
| An answer "as of" an older day | holds: the insert day is there. If the owner drops older days, the column stays for the row above |
| Two addresses turn out to be one relay | holds: rows keep the address, the map is applied at the read |
| A month that we removed | broke in the first form: windows still said "read". Repair as decided on #2640: the reader takes removed months out |
| Restore that lost a month | the lost month must be taken out before the table is filled, as today (data.md#lost-month) |
| Drop the check before a claim, today, without #3127 | **broke**: relays that cut a set of ids (16 of 54, #3127) would count as read whole: one gave 999 of 472,154 |
| Kill after a page is stored and before its claim | holds only if both are in one write; else the page is asked again, never claimed wrongly |
| One served id, or some, are enough to mark a relay | **broke**, twice. One late event would mark an honest relay. My first repair, "two or more, then 100 more", broke too: the ids come in groups of 26 a day, so a late batch passes it. Repair: ask the hour again as a list (3.2, step 3) |
| A relay hides 1 % | found late, see 3.2. Not repaired; accepted and said |
| A relay hides one author only | **hardly found** by 20 ids at random; today hardly either, as the check takes the ids with the most copies |
| Leave removed ids in the list for NIP-77 | **broke**: `gone` rows again at each audit (3,144 in place of 301) and never a `back`, so an event that returned stays absent for ever (model) |
| "Any relay that answers proves our network" (items 5.3, 5.4) | **broke** by thought: open live sockets can go on while names or new connections fail; then all new checks fail and count against the relays. Repair: count only new connections, of relays that were well in the last round. With under 10 of them ask some seeds |
| Drop `weighted_share` | broke: the three largest relays missing would not show. Repair: name them (3.5) |

**Attacks on the lead's and the readers' directions.** "Old months seldom": right, but its measurement is too small to say "never". "For the NIP-77 list a mistake costs 64 bytes": wrong for removed ids. "Join first, then the guard goes": right, and only in that order. "Nearly all of the held-elsewhere questions go": right in number, but its reason, "single late events", does not follow from the numbers (3.2). The test itself must stay, as no other finds a relay that never shows an event.

## 6. Order, and what is not known

1. #3127, which saves the most, then the claim of each page for the rest.
2. Real columns in `sessions`. All readers get shorter, and the rest needs it.
3. The trial of 3.1 on an engine; if it holds, table, one rule, then the guard goes.
4. The daily test of the relay; then the checks of each stretch go.
5. One list "left out" and one type for a value with its reason, with the pages.

**For the owner:** 4.36 out for now or not; one day in which a new liar is believed (3.2); old months once a month.

**Not known, each can be read on staging:** how often the two rules differ; how many relays are read half and half; how many bytes audits take by age; whether the 62 relays that served such ids got them late or hide them; which events live misses. Of the code I read the tests of this theme by name only, and `history.rs`, `relay.rs`, `collection.rs` and the coverage of `query` in part.
