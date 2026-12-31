# Subject 1: the trials of storing

Each trial asks one question and can change one module. The form in the pages is taken as true, so nobody waits. A trial is a small program in `trials/tN/` of the branch, thrown away when its result stands in one comment: numbers, verdict, what follows. Engines: ClickHouse 26.8 and PostgreSQL 18 from the compose file, with a database of its own. Staging is only read, and only where the lead says so.

| Trial | Module it can change | Starts | Runs beside |
|---|---|---|---|
| T1 + T12 | `store/write/complete.rs`, `disk.rs` | first day of the skeleton, by a second author | the skeleton |
| T2 | `store/write/rule.rs`, cleaning (subject 8) | when the skeleton stands | wave 1 |
| T3 | `store/write/room.rs` | when the skeleton stands | wave 1 |
| T10 | `store/write/known.rs` | first day (needs no new code) | the skeleton |
| T8, then T6 | `query/way.rs`; the lines `restricted` of the schema | first day (needs no new code) | the skeleton |
| T9 | `store/search.rs`, one table | first day | the skeleton |

## T1: three steps and no journal

**Question.** After any stop, is each sighting's event there, and is each claimed time whole?

**Set-up.** The writer (a small program with the steps of the page until the skeleton has it) and a script of made relays: 3 live at 40 events/s, 3 with history over 24 months, 10 % of the ids known, each event on 1 to 4 relays; one import file of 200,000 events. The script is the truth.

**Part 1: every stop.** A proxy stands before each engine. It can refuse a statement; let it through and drop the answer; hold it and let it go later. Points: each statement and each commit of steps 0 to 3, for live, history, census and import. For each point the four forms:
1. refused before it is done;
2. done, the answer lost;
3. held, the writer killed, the next writer started, the statement let go 5 s after its first batch;
4. `SIGSTOP` of the writer; another calls `complete` for its number; `SIGCONT`.

One pair of databases for all. After each stop: start again, let the script end, compare.

**Part 2: `KILL QUERY`.** 100 times: an insert of 400,000 rows into `events`, the client killed at a time by lot between 0 and the usual length, then step 1 of `complete`. Count the rows of this insert at once and after 60 s. Half of the runs on a disk held at 5 MB/s.

**Part 3: power.** `tests/load/power-cut`, the small virtual machine. 300 cuts: 150 on ext4, 150 on XFS; 100 each in live, history and import; the moment by lot. Two controls with 20 cuts each: one sync for all rows, and merges without sync. They must lose rows, else the test is blind.

**Part 4: a disk that fails.** One write error by `dm-error` under ClickHouse, once in step 1 and once in a merge. The program must end, and not start before the machine did.

**Part 5: cold start (T12).** A copy with 36 M session rows (staging has them; a filled table does it too). Drop the page cache, start. Measure the time to the first live socket and to all.

| Result that decides | Value |
|---|---|
| sighting whose event is missing, over all parts | 0 |
| claimed time with a missing pair (relay, event) | 0 |
| rows that grow after `KILL QUERY` answered | 0 of 100 |
| events with no relay after one more pass of the relays that still have them | 0 |
| events lost or with no relay at a kill of live | reported; about 6 are expected, over 50 is a fault |
| cold start: live is back | within 60 s |

**When it fails.**
- Late rows after `KILL QUERY`: each statement gets the name `<db>:<n>:<table>` and the next writer sends `SELECT 1` with the same id and `replace_running_query = 1`. No secret.
- A missing event or a false claim that no repair of the order cures: the keys of each **history** batch (kind, author, time, id, relay, method) stand in one PostgreSQL row beside `number` until step 3. `complete` then writes the sightings too. Live gets no copy.
- Cold start over 60 s: the last closed state of each relay goes into one PostgreSQL row for each relay, written at a clean stop and once an hour.

## T2: a removal is a rule

**Question.** Does a removed row ever come back, and does live go on?

**Set-up.** The skeleton, and a small cleaning: floor by dropping months, an author and an id by `DELETE`. Live at 40 events/s with 20 % of its events below the floor and 1 % by the removed author; history that writes the months in work.

**Hole 1, forced.** A batch of history is cut after `by_arrival`, after `events`, and in step 2. The rule comes (a) before the next start, (b) during `complete`, (c) after it. The held insert is let go at each moment: before the wait of the removal, during the delete, during the last look. 9 orders with 3 moments.

**Hole 2, forced.** A newer profile of an author, whose month is replaced, arrives: before the row `removal`; between the rule and `replacing`; between reading what survives and `REPLACE PARTITION`; after it, before `replacing` is empty. The same with a deletion request that names the profile, and with two profiles in one batch. 4 moments, 3 cases, live and history.

**Then** 100 runs by lot with kills of both sides. And one full month: 60 M events, how long the replace takes and how many rows wait.

| Result that decides | Value |
|---|---|
| rows of `events`, `sightings`, `transitions` or a locator that the rule names, 10 minutes after the end | 0 |
| newest kind 0, 3, 10002 of each author, against the script | all there |
| longest time between two confirmations of live | under 10 s, or as without a removal |
| rows that wait while the largest month is replaced | under 64 MB |

**When it fails.** Hole 2 alone: rows of these kinds for all months wait while any month is replaced. Hole 1, or live stands: whole months go beside a running collect; a removal by author or id stops collect by its lock, cleans, and starts it.

## T3: how large is a batch of history

**Question.** Does one rule for the month buffers write as few parts as the rules of today?

**Runs.** Take the arrival order of 6 M new events over 86 months from `by_arrival` and `events`, and send it at 11,000 rows a second. Once more with 242 months and one event in most of them. Collect at 3 GB and at 24 GB in all.

| Form | |
|---|---|
| A | today: hot and cold months, 8,192 rows, 300 s, 2 parts a second |
| B | the page: memory full, the largest goes; a month goes after 300 s |
| C | B with 60 s, and with 900 s |
| D | no buffers, a batch at 30 s or 112 MB |

Measure from `system.part_log`: parts written each minute, rows a part, bytes merged for each new byte (staging: 35 GB new and 142 GB by merges in 10 h), CPU, memory of collect; and the p95 of live.

**Decides.** B stands when parts a minute and merged bytes are at most 1.1 times A at both sizes, and live is not later. Between B and C: the fewest merged bytes with live as in A. **Fails:** the rules of A in `room.rs`.

## T10: is it there already?

**Question.** What is the cheapest answer for the ids of a page (with their time) and of a comparison (id alone)?

**Data.** The month of staging that is copied, 374 M events or the largest there is; 200 comparisons of real relays with their need lists; 2,000 pages of 500 events. 8.4 % of the ids alone are in the record, at 8 to 12 ms and 0.55 s of CPU for 80 ids.

| Form | Ids alone |
|---|---|
| A (today) | window of `sightings`, then `id_index`, then `sightings` |
| B | window of `sightings`, then `id_index` alone, sorted, 5,000 ids in one read, `max_threads = 1` |
| C | window only. The rest is asked of the relay with its body, and judged by its time when it comes |
| D | as B, behind a filter in memory: 10 bits an id, read from `id_index` at the start |

Measure CPU for 1,000 ids, wall time, bytes read, bytes that the relay sends twice (C), memory at 100 M and at 10 billion ids (D: 125 MB and 12.5 GB, so D can only win below a size, which then stands in the code). Warm and with a cold cache; while the month is written with 200 parts.

**Decides.** The least CPU for each new event, when network bytes grow at most 5 %. Two within 20 %: the one with less code. **Fails** (none better than A by 20 %): A.

## T8, then T6: fixed ways to find rows

The forms are written in subject 6. Here is the run.

**Data.** The 1,000 filters of 38 shapes of #2947 on the record of 458 M events. For each filter the best way is known by trying all ways: rows read, CPU, time.

**Forms.** Today's build (estimate); fixed rules by shape, each condition tested in its own index; the same with a second try by a limit of rows where two ways are open (20,000 rows, then 2 M).

First find out why "the limit is the price" read over 4 times the best way in 317 to 352 of 1,000: does the engine refuse by the rows that it *could* read, also when it would stop early? Ten filters with `EXPLAIN ESTIMATE` beside the rows of `query_log` answer it.

**Decides.** Under 5 % of the filters over 4 times the best way, none without an end, no shape whose median is over twice that of today. Report by shape. The worst of today: authors + kinds + limit; `#p` + `#t` (median 0.8 s, longest 14.7 s). **Fails:** the estimate without its small rules. At the same time: with `author_kind` for "a person, no kind", is `by_author` still needed? Under 7 ms without it: it goes.

**T6 after it.** `id_index`, `tags`, `by_author` in both forms, filled with one month. Read 1,000 authors, half of whom have hidden events, as a stranger. The rows and bytes of `query_log` must have the same distribution for both halves (at most one granule apart). Insert time and parts for an hour of live. **Decides:** half the parts and nothing told: the key. Else the partition of today.

## T9: search in a table of its own

**Data.** One month with 60 M events, the kinds of the search by default, on 3 GB for ClickHouse.

| Form | |
|---|---|
| A | today: column and text index in `events` |
| B | `search(kind, pubkey, created_at, id, text)`, same key and months as `events`, the index on `text`, written in step 1 beside the locators |

Measure: insert of 57,700 rows (A: 58 % longer than without); memory of the largest merge of `events` (A: 885 MB, without 65 MB); bytes on the disk of both; 100 searches, one word, two words, a word and an author, with the event read after.

**Decides.** B stands when `events` merges as without search, the disk grows by at most 5 % in all, and the median search is at most 1.5 times A. **Fails:** A, with its merge guard.

## Who reads the results

The lead, for each trial, in one line: stands or falls back. T1 is read by the two readers of the writer too.
