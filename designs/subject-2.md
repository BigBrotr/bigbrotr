# Subject 2: storing whole

Three pages. This one: disk, brake, levels, users, old months, search, presence, healing. `subject-2-backup.md`: backup and restore. `subject-2-staging.md`: how the record of staging moves over. All build on `subject-1-writer.md` and add no second way to write.

## 1. What a person has when it is done

The archive runs for years on one machine and nobody looks after it. When the disk gets full it stops in good order and says so before. When the database is busy, the past waits and the present does not. Old months stay quick to read. A person chooses for each kind if its text is kept, and can switch the search in the text on and off. After a power cut the program says what is gone, by month and size, and asks the relays for it again.

## 2. Promises

1. (promise) The disk never gets so full that ClickHouse stops. Live stores longest.
2. (promise) A full disk can always be freed by removing old months.
3. (promise) A busy database slows down history only.
4. (promise) A reader or a job never takes the machine from live.
5. (promise) After a power cut the numbers are right again without a command, and a lost piece of the record is named and asked again.
6. (promise) "Not there" is said of an event at a relay only with a proof and its day.
7. (promise) An event is found within 5 ms by its key in any month that had a day of rest.
8. (feature) Three levels for each kind: skip, lean (no text), full.
9. (feature) Search in the text, on or off at any time.

## 3. The form

### 3.1 The disk: three steps

One function `disk::step(free, d) -> All | LiveOnly | Nothing`. `d` is found by the program (9.2: no key): the larger of 10 GB and 1.2 times the largest month (a merge needs its size once more). A value under 10 GB is refused.

| Free space | What stops | Goes on at |
|---|---|---|
| under 5/3 of d | history, counts of all, merges of old months, import | 1/15 above the line |
| under 4/3 of d | live too | 1/15 above |
| under 10 GiB | ClickHouse refuses inserts into the tables of the record | above it |

The last line is one setting in the schema file, `min_free_disk_bytes_to_perform_insert = 10737418240`, on the tables of the record. Nothing changes it later. `kept_counts` (subject 8) and the small log tables do not have it. So a removal writes its rule in PostgreSQL, copies the counts, drops the month: no step of it is refused. The `DROP` carries `max_partition_size_to_drop = 0` and `max_table_size_to_drop = 0`: the limit of the engine is 50 GB, a full month has 197 GB.
`status` warns at twice d, with the days that are left at the pace of the last 7 days.

### 3.2 The brake: two states

`store::disk::pause() -> Run | Waits(cause)`, worked out by collect each 10 s and kept in one value. Two causes:

| Cause | Stops history | Goes on |
|---|---|---|
| parts of the record: the most active parts in one partition | over 300 | under 150 |
| disk | the first line above | |

Live is never braked by parts: at 81 events a second it makes one part in 2 s, and the engine refuses at 3,000. No credit, no halving, no signal "a batch was slow", no wait of jobs for live. A busy processor is no cause: the users have limits (3.3). A pause ends no session: the answer on its way is stored and the next question waits.

### 3.3 Who gets the machine

Order: live, a person who waits, history, jobs.

- **Workloads of ClickHouse**, one for each, set by the class of the statement in `ch::Client`: priority 0, 1, 2, 3. An insert of live has a thread of its own always (`max_insert_threads = 1`, and one place of the client that no other class takes).
- **Users and limits** from one table in `store/users.rs` (`migrations/limits.rs`): memory and threads for each user, rows and seconds for the two readers.
- **In the process** one number of places for each user, and one repeat with `wait` (`ch::Client`).

Fallback, when workloads do not hold live under two scans at once (measured without them: the writer fell from 300,000 to 200,000 rows a second): `max_threads` of jobs and history at a quarter of the cores each. The author measures this once, in wave 2.

### 3.4 Levels

`skip` stores nothing. `lean` stores the event without its content, with `content_len`. `full` stores all. The key `[collect.kinds]` gives a kind or a run of kinds a level, `default` gives the rest. Defaults as today (kinds 4 and 1059 lean; ephemeral skip): they are 58 % of the content.
A level holds for what comes next. A start of collect writes one row into `config_log` when the levels or `since` changed. A richer body of an event that is stored comes in only by an import: the row with the higher level wins in the merge. `init` says it at the choice.

### 3.5 Old months

One job in the list of pieces, lock `upkeep`, one partition at a time:

1. Which: a partition of `events`, `sightings`, `transitions` with more than 30 active parts, or with rows that a removal marked. No new part for 24 h. The worst first; months with marks before all.
2. Room: free space less the size of the partition stays above 5/3 of d. Else it is a fact: "March 2026 waits for 197 GB".
3. `OPTIMIZE TABLE … PARTITION … FINAL`.

From the engine alone: smaller merges, and one merge of a partition after 30 days of rest up to 150 GiB (`min_age_to_force_merge_seconds`). Locators and counts have no month and are left to the engine; after a removal `ALTER TABLE … APPLY DELETED MASK` is sent for each.
Why 30: a lookup takes 45 ms at 447 parts and 3 to 5 ms at 1 to 30. Equal rows that wait for a merge change no answer; readers use `FINAL`. Nobody counts doubles (39 in 305,738 rows).

### 3.6 Search

A table of its own, there only while search is on:

```sql
search (kind UInt16, pubkey FixedString(32), created_at UInt64, id FixedString(32), text String,
        INDEX words text TYPE text(…as today…)) ENGINE = ReplacingMergeTree
PARTITION BY month ORDER BY (kind, pubkey, created_at, id)
```

- **On:** collect starts again (it reads the key) and writes `text` for the kinds of the search in step 1, beside the locators. `complete(n)` writes it too. The list of months fills the rest, newest first: one `INSERT … SELECT` for each month, repeatable, as equal rows merge.
- **Off:** `DROP TABLE search`. **Other kinds:** off, then on.
- **A reader** asks `search` for keys, then the events by key. It names the months that are not filled yet: "complete back to May 2024".
- A merge of `search` took 885 MB, one of `events` without the index 65 MB. So only `search` keeps the setting of today, `text_index_max_memory_usage_before_flush = 256 MiB`. T9 measures the largest merge at 3 GB.

T9 can bring the column back: `store/search.rs` alone.

### 3.7 Does this relay have this event?

One pure function, `core::presence::of(first, last_proof, sessions, retention, voids) -> Has | Had | NotThere | Unknown(reason)`, and one view `bb.presence` with the same text of SQL. Two times go with each word: when it was last seen or asked, and when the proof ended.

| Word | When |
|---|---|
| Has | a sighting, and no later `gone` and no horizon above it |
| Had | a sighting, then `gone`, or a horizon above it (`retention`), also a horizon of one kind. A later `back` or sighting makes it Has |
| NotThere | no sighting, and a session read this time and kind (`claim::reads`), and the relay is not marked as hiding (subject 3) |
| Unknown | anything else, with its reason: not asked, refused, cut, private kind, replaced version, below the floor, month lost |

The set for a comparison is made from the same function: **all copies of the relay, less those gone, less those below a horizon**, in `store/local_set.rs` (moved from `dedupe/relay.rs`). So an id that comes back is found.

### 3.8 After a power cut

At its start `maintain` compares the boot id of the kernel with the last one that it wrote. Another one, or a ClickHouse that did not stop cleanly: read `system.detached_parts` with the reasons `broken…`.

| What was set aside | What happens |
|---|---|
| a part of a count | the months go into `recount` (subject 5) |
| a part of a locator | the locator is filled again for this range, from `events` |
| a part of the record, written after `line.synced` | nothing: no claim was made for it. One line in the log |
| a part of the record that is older | a fact, red: table, month, rows, bytes. One row `void_time(month, 0, last number)`. The months are counted again. History asks for the month. "restore --at" can bring more |

The part stays in `detached/` until a person removes it. `maintain` writes the void row, so nobody claims in the meantime.

### 3.9 Places in PostgreSQL from the record: `reconcile`

One function, called by the start of `maintain` and by restore. It only raises: `line.last` to the largest `n` in `by_arrival` and `number` in `sessions`; `line.closed` to the largest `ins`; the sequences of sessions, imports and rankings; the registry from `relays` and `hosts` where a number is missing. No command.

### 3.10 Refused

- A brake with credit and halving: 49 of 52 stops came from "a batch was slow" with at most 19 parts.
- Jobs that wait for live: jobs took 2.7 times longer and live was late for 1,730 s and not 690.
- A level "meta": saves about 130 B an event; no use found.
- Storing events poorer or richer later: 763 and 1,400 lines, never used.
- A daily count of the whole record: 1.39 G rows read, 0 found.
- The engine limit moved by `maintain` with `auto`: it had to be taken off before a removal (#3094).

## 4. Moved and written again

**Moved, read again:** `store/disk.rs` (`d` and its sizes), `migrations/limits.rs`, `dedupe/relay.rs` as `local_set.rs`, `coverage/{causes,window,versions}.rs` as far as presence needs them, `ops/{reconcile,bulk}.rs`, the measured text of the search index and `search.sql` parts of `ops/text_index.rs`, `config_log.rs`, `kind_lists.rs`.
**Written again:** `store/governor.rs` (1,498 lines to about 150), `ops/{compact,repair}.rs`, `ops/text_index.rs`, `ops/rebuild.rs` for locators, `coverage.rs`.
**Left:** `ops/scrub.rs`, `ops/prune/level.rs`, `writer/level.rs`, `pg/rows/{part_snapshot,repeats,richer,invariant_day}.rs`, `transfer.rs` goes to subject 3.

## 5. Items

- Disk and brake: 2.17, 2.18, 2.20
- Who gets the machine: 2.21
- Old months: 2.41, 3.12
- Search: 3.28, 4.18
- Presence: 2.27
- Healing: 3.25, 3.26
- Backup (its page): 3.13, 3.14, 3.15, 3.16, 3.17, 3.18, 3.19, 3.20
- Given to subject 3: 2.19 (monthly traffic), 2.28 (rows of checks and deletions)

## 6. Faults that must stay impossible

#3094 a full disk that cannot be freed · #2213 status and program with two limits · #1936, #1773 a refused insert that nobody sees · #2519 "not found" while a locator is filled · #3006 a proof with the wrong time · #2628, #2633 an old version called absent · #2027, #1941 a check that needs more memory than there is. All rows: `faults-W1.tsv`.

## 7. Order of work

**Skeleton:** disk steps and `pause`, users, levels, empty `void_time`. **Wave 1, one contribution:** this page. A second one: backup, restore and the way over of staging. **Two readers** for restore and for the copy of staging; one for the rest. Tests: `step`, `pause`, `presence` as values; an engine of its own for merges, search on and off with a stop at each statement, a part set aside by hand; one story, the full disk.

## 8. Done when (wave 2)

- On the copied month: 1,000 pairs (event, relay) by lot, `presence` as in the old product; each difference is a repair or has its line.
- 200 searches give the same events.
- A disk image that fills: history, live, engine stop in this order; a removal frees it; all go on alone.
- Live on `next-live` while a month is merged and two counts run: p95 as without them (1.2 s was measured alone).
- A reader names the need of each mechanism.
