# Subject 5: Statistics

Its other pages: `subject-5-tables.md` (all tables), `subject-5-questions.md` (each question: sentence, definition, source, honesty, picture, page, cost) and `subject-5-columns.md` (each column of the record and what comes from it). GitHub: #3063, #3102.

## 1. What a person has when it is done

A person opens one of seven pages and reads what this archive knows of Nostr: what is published, who writes, what they talk about, the relays, where events are, what disappears, the zaps. Each number is one sentence, one picture and the day up to which it counts. Beside a number of keys stands how many of them did something and how many are known, so a flood of made keys does not look like people. Where the archive has not read enough, it says so beside the number. Each morning the numbers of the day before are there. The same numbers come over HTTP, in the terminal and by SQL.

## 2. Promises

| # | Promise | Kind |
|---|---|---|
| 1 | An event counts once: after a stop at any step, a second address of a relay, an import of the same rows, a removed month that comes again | promise |
| 2 | A reader sees the old number or the new one, never a part. Rows and the day of one answer belong together | promise |
| 3 | A number names its day, its source and its rule version; it can be given again for a citation | promise |
| 4 | What is not known is a word and never 0. What a removal took is named beside the number | promise |
| 5 | Numbers of a removed month stay, and nothing counts that month again | promise |
| 6 | "Did something" and "known" stand beside each number of keys. The page says by which rule and by which ranking | promise |
| 7 | The counts fit the smallest installation (3 GB), whatever a stranger writes. No statement uses the disk as memory | promise |
| 8 | A table that fails holds back no other. The day after, only what failed is counted again | promise |
| 9 | All questions of `subject-5-questions.md` | feature |
| 10 | A ranking of keys from seeds that the operator chooses | feature |
| 11 | `rebuild` counts a table or a month again while the old numbers stand | feature |

## 3. The form

### 3.1 The five parts

| Part | File | Does |
|---|---|---|
| Question | `core/questions/<name>.rs`, one file each | a value: sentence, columns, parameters, orders, picture, one statement that reads |
| Count | the same file, when the question has a table of its own; else `core/questions/counts.rs` | a value: table, columns, what counts once, from which read, the view that fills it |
| `counted` | `store/counted.rs` | says which rows count. The only door: a reader reads through `bb.<table>`, whose view asks `counted` |
| Runner | `jobs/count/run.rs` | asks what is next, sends it, writes `counted`. Uses `Pieces` (`store/pieces.rs`) for its marks |
| Cut | `jobs/count/cut.rs` | cuts work into pieces that fit |

A new table is one `Count` value. The names of tables, views and descriptions in SQL are made from it at each start (3.31). **Stop rule:** when three questions need a field of their own in `Question`, those three keep code of their own.
`Question`, `Column`, `Of`, `Takes`, `Order`, `Months`, `Picture` stay as on the branch `3102-form` (`trial/form2/src/lib.rs`, `column.rs`). The bridges A, B and C of `3102-count` do not come.

### 3.2 Which rows count

Each table of a count: `fill UInt64, day Date, <columns>, <numbers>`, `ENGINE = SummingMergeTree ORDER BY (<columns>, day, fill)`. `day` is the day of arrival up to which the row counts. A **fill** is one run over one day or one month. Its number is the time in ms with random low bits (`number()` of `counted.rs`), so a later fill has a larger number; it is always larger than the last one, also when the clock went back. The engine joins equal rows of one fill by itself. A table with a smallest or largest value (`first`, `last`) is an `AggregatingMergeTree`.

`counted`: `ReplacingMergeTree(at) ORDER BY table`

| Column | Meaning |
|---|---|
| `table`, `at` | |
| `day` | the last closed day that the table has whole |
| `fills Array(UInt64)` | the fills that count |
| `from Map(UInt32, UInt64)` | for a month that was counted again: the first fill that counts for it. Month 0: the whole table, for tables without a month |
| `map`, `rule` | version of the relay map; hash of statement and views |
| `total UInt64` | sum of the main number over all rows that count. The table gives less: a part was lost. (The number of rows says nothing, because the engine joins rows) |
| `closed Array(UInt32)` | removed months. They are never counted again |
| `lacks Map(UInt32, String)` | per month, what a removal took before the last count |

**A row counts when `fill IN fills AND fill >= from[month]`.** One insert of one row into `counted` changes what everybody sees. So a day, a month, a rebuild and a period that is replaced are the same act:

| Act | Rows | `counted` |
|---|---|---|
| a new day | fill F over the day | `fills += F`, `day = d` |
| month M again | fill F over M, up to `day` | `fills += F`, `from[M] = F` |
| the whole table again | one fill for each month, newest first | as above, each month when it is done |
| a fold of `author_relay` and `author_counts`, once a month | fill F = the sum of the daily fills of the month, read from the table itself | the daily fills go out, F comes in, in the same row |
| a table that has only "now" (cohorts, named relays, known keys) | fill F over all | `from[0] = F` |

No table is exchanged and no month is copied that did not change. Rows that do not count are deleted once a week by one light delete. A stop leaves only such rows.

### 3.3 What is next

One pure function: `next(counted, months to count again, closed day, now) -> Day(d) | Month(tables, M) | All(table) | Nothing`. Order: missing days, then months to count again (newest first), then monthly tables, then tables of "now".

**One list of months to count again**, in PostgreSQL: `recount(table, month, reason, asked_at)`, key (table, month). Everybody who changes the past writes there and nowhere else:

| Who | Writes |
|---|---|
| import, richer rows | the months of its rows, for all tables that read tags or bodies or relays |
| a new relay map (first step of the night, subject 4) | the months in which a moved address has rows. An address that was never asked writes nothing. Tables without a month: all, at most once in 7 days |
| a changed `rule` | all months of the table |
| the table sums to less than `counted.total` (a lost part, a restore) | all months |
| the command `rebuild` | what the person named. It checks schema and rights first |
| the runner itself | a month whose history is finished or stood still for 7 days, once; for the monthly tables. Again when 10 % of its copies are new, or after 90 days with any change |

A removal (subject 8) writes `closed` for a month, and `lacks` for a kind or a key. It asks for no count.
A closed month is taken out of every request and out of the read of a new day, so an event of it that comes again counts nowhere. **A rebuild therefore cannot lose the numbers of a removed month.**

### 3.4 One read of a day for many counts

A read gives one row for each thing that counts once. It goes into a table with `ENGINE = Null`, which stores nothing. Each count has one materialized view on that table, which writes into its own table.

| Read, its `Null` table | One row is | Counts on it |
|---|---|---|
| `in_event` | an event new on this day: kind, author, month, size, level, tags, facts of a receipt | `kind_day`, `author_day`, `author_kind`, `facet_month` (size, hour, note), `author_counts`, `zap_month`, `zap_signer_month` |
| `in_copy` | an event with a new relay on this day: kind, author, month, relays new, number of relays before | `relay_day`, `relay_kind_month`, `author_relay`, `replication`, `restricted_served` |
| `in_value` | a value or cited event, and one author, with "known" | `facet_month` (hashtag, client, bridge, host, report), `cited_day` |
| `in_arrival` | an event that came live 8 days ago, with its relays and times | `arrival` |
| `in_check` | a check or audit of a relay: event month, relay, claim, outcome, cause | `gone_month`, `id_checks`, `obeyed_month` |
| `in_author` | an author in a period: events, bits, kinds | `active_authors`, `known_authors`, `author_volume_month`, `author_cohort` |

Start from what is measured: `in_copy` is the statement `five-history` of `/work/scratch/staging-3-new-day.sql` without its last `arrayJoin`; `in_event` takes its expressions for tags and receipts from `day_bodies.sql`.
A count can be tested alone: insert 3 to 30 rows into the `Null` table and read the result.
Tables with a statement of their own: `overlap`, `holder_month` (a month, in two steps), `named_relays`, `follow`, `coverage_month`, the census, the ranking.
**All of this stands in one module, `jobs/count/reads.rs`.** Trial T4 can only change that module.

### 3.5 The cut

A piece is a range of the thing that counts once, given by two numbers.

| Read | First number | Second |
|---|---|---|
| event, copy, arrival, check | second of the event | its id |
| author in a period | first 8 bytes of the key | none |
| value and author | `sipHash64(value)` | author |
| author and relay | author | relay |

- Size: at most `K = memory of one statement / 400 B` rows, known before it is sent. The memory is the share of the jobs, 454 MiB on the smallest installation.
- Refused for memory (code 241, and 734): run the smallest piece once. If that is refused too, the table fails with the plain error. Else halve and go on. A piece that did not get smaller ends the tries.
- A ranked choice keeps in each piece its first 1,000 values by all keys and its first 1,000 by known keys. A last small statement keeps the first 1,000 of each over all pieces. What is left out goes into the row of the empty value, so sums stay whole.
- A middle value is kept as a step, because steps add up.
- `sipHash64` and not `cityHash64`: with the second one a stranger makes many values of one hash in seconds (#3063).
- Settings of the user of the jobs: `max_bytes_before_external_group_by = 0`; the three `max_bytes_ratio_before_external_*` = 0. A sort may spill up to 1 GB. **They are set in the same contribution as the cut, never before it.**

### 3.6 The tables

All tables with their columns: `subject-5-tables.md`.

**`follow`.** A new list is compared with the newest one before it, once, in the night in which it arrives. Lists that are older than the stored one change nothing but `first`. Gained and lost begin with the installation; the page says so. If the comparison takes over 10 minutes of CPU on a heavy day, the fallback is: gained and lost are worked out for one author when the page asks.
**`session_span`.** A view on `sessions` fills it: key (relay, month, kinds, session, day); `from` keeps the smallest, `to` the largest, `short` the holes. So a session that grows stays one row for each day, whatever its pages. A count of closed days takes only rows up to its day, and leaves out a relay while `relay_mark` is open. The rule is that of `core::claim::reads`. Fallback, if a month takes over 100 ms: `coverage_month` alone answers, and the list of one relay is read from its own rows.

### 3.7 Known keys

After the ranking, one statement over `author_day` writes the set `known`: with seeds, keys above the floor of the run; without seeds, keys with `did` on two earlier dates (in October 3,574,471 of 3.59 M new keys had one date only, M). An author writes the date, so a program can pass this rule with three events. It stops floods as they are, not one that aims at us. Seeds do. `in_value` and `in_author` look into this set. Cost for 100 M rows: 1.7 s, 36 MiB (measured for ranked keys). The page says which rule it is, and that it is no proof of a person.

### 3.8 The night

One lock, `upkeep`, one worker, one entry in the table of jobs: "is there a piece to count". It is free between two pieces, so a prune or a stop waits for one piece at most. The checkpoint is `counted` itself plus the range that is done, in the row of the job. The seven locks: `collect`, `census`, `import`, `upkeep`, `prune`, `backup`, `schema`, and one short one for the registry of relays. A backup runs beside a count. No job is stopped for live; the thread limit of the jobs' user protects live. Counts live in `jobs/src/count`, the ranking in `jobs/src/rank`.
A day is closed when no open number has it (subject 1).
At the end: `coverage_month`, `known`, `headline_log`.

### 3.9 What was refused

| Refused | Why |
|---|---|
| Each table reads the record alone | 8,800 CPU s for a day against 1,270 (M) |
| Working tables | 250 GB written in 10 hours (M); same CPU |
| Copying untouched months under a new number | `from` says the same in one row |
| `EXCHANGE TABLES`, `REPLACE PARTITION` | not one act over several tables; a power cut counted a month twice (#3063, 16) |
| One runner for a day and one for a month | with `from` they are the same act |
| Distinct keys of a hashtag over a month | the set is as large as a stranger makes it |
| Repeated text, language of a note, a score for a relay | see the column list |

### 3.10 Trial T4, beside the writing

*Who:* the author of this subject, on the copy of 30 December of staging (621 M copies) on an engine of its own on `/data`, and on one small day. *When:* as soon as `reads.rs` exists; nobody waits.
1. Run `in_event` and `in_copy` with all their views at 454 MiB, 2 threads. Note CPU, largest memory, pieces, bytes in the temporary folder.
2. The same with the server filled to 90 % of its memory.
3. `in_value` for hashtags and cited events: each piece reads the tags of the day again. Note pieces and CPU.
4. `named_relays` in the order of the key (`optimize_aggregation_in_order`).

*It holds when* nothing is written to the temporary folder, every table is done, and all counts of the heavy day take at most 1.2 times 2,700 CPU s.
*Fallback, for the one read that fails:* its table gets `ENGINE = MergeTree` in place of `Null` with only the columns that its counts read, is filled once and emptied after. It may stay only when it writes less than it saves to read.

## 4. Moved, written again, left

**Moved as it is** (read once, renamed where the table is renamed): `core/src/rank.rs`; `jobs/src/graph.rs`; `jobs/sql/rank*.sql`; from `3102-form` the files of `trial/form2/src`; from `3102-count` `store/src/counted.rs` (its table changes to 3.2), `core/questions/live_arrival.rs`; the expressions of `day_bodies.sql` (tags, receipts), `day_pairs.sql` (first sighting of a pair), `holder_month.sql`, `holder_month_rank.sql`, `holder_groups.sql`, `overlap*.sql`, `author_volume_month.sql`, `author_cohort.sql`, `write_relay_span*.sql`, `list_versions.sql`, `relay_census_day.sql`, `relay_reach.sql` (both over the view `checks_trusted` of subject 4), `deletion*.sql` except the vanish rows; codecs and settings of `statistics.sql`; the definitions in `docs/spec/statistics.md`, each into its `how`; the test data written by hand in `jobs/tests/stats/{cited,zaps,overlap,holder_month,delays,rank}.rs`.
**Written again:** runner, cut, list of months, reads and views.
**Left:** `jobs/src/stats/{day,monthly,run,rebuild}`, `stats/{richer,failed,health,deletion_log}.rs`; all `day_*`, `month_*`, `moved_*`, `absence_*`, `author_dist*`, `relay_list_stats*`, `coverage_*`, `seen_only_here`, `no_holder_left`, `deletion_compliance`, `zap_invoice` SQL; `jobs/tests/stats/{rebuild,moved,run,day_job,harm,coverage}.rs`. In all 9,822 lines with their comments, and 49 of 166 SQL files (counted).

## 5. Items

| Ids | Group |
|---|---|
| 4.1, 4.2, 4.5, 4.6, 4.7, 4.8, 4.13, 4.16, 3.27 | one runner, `counted`, no working tables |
| 4.4, N.24 | one cut, no spill |
| 4.9, 4.10, 4.11 | list of months; removed months stay |
| 4.17, 2.39 | locks and jobs |
| 2.53, 3.31, 4.44 | tables and their words made from one list |
| 2.37, 4.31, 4.32, N.22 | time that was read |
| 4.19, 4.20, 4.21, 4.22, 4.23, 4.33 | events, relays, copies, arrival |
| 4.24, 4.25, 4.26, N.1, N.2 | authors, did something, known |
| 4.27, 4.28, 4.29, 4.30 | newest versions, deletions, lists |
| 4.34, 4.35, 4.36, 4.42 | what relays keep, census |
| 4.37, 4.38, 4.39 | topics, answered most, zaps |
| 4.40, 9.44 | ranking |
| 4.43 | headline |

## 6. Faults that must stay impossible

| Fault | Excluded by |
|---|---|
| A month counted twice after a power cut (#3063, 16) | rows count when a fill is named |
| After a restore empty tables were called complete (#2744) | the table sums to less than `counted.total`: all months again. Test in the state "restored" |
| A table stopped for good because one statement did not fit (#3123, 41 to 45) | the cut by what counts once; one test with a hostile input for each read |
| One day more in the rows than in the text (20) | fills and day come from one row, read in the statement of the rows |
| A failed table began from nothing each hour (49) | each month is named when it is done |
| Refusal with code 734, or a code without text (#2603, #2569) | one function reads the code |
| A day without the rows of a stopped collect (#1580, #1497, #1577) | the open number |
| 0 or false for what was not stored (#2598) | columns can be null, and `Known` |
| The first number of delay was of events sent again years later | only live months |

All of them: `faults-W3.tsv`.

## 7. Order of work

Two contributions, one reader each. It is written against the tables of subject 1; until they are there, against `theme-a.md`.

1. **The whole frame and pages 1, 2, 3 and 7 of the list:** `counted`, runner, cut, list of months, `in_event`, `in_value`, `in_author`, known keys, ranking, their tables and questions. *Proof:* each count against rows written by hand; each stop in its four forms at each step of the runner once; every question in the states fresh, normal, counting again, restored, pruned, each row twice; the hostile inputs at 454 MiB.
2. **Relays, spread, what disappears:** `in_copy`, `in_arrival`, `in_check`, `overlap`, `holder_month`, `session_span`, `coverage_month`, census tables. Written against the forms of subjects 3 and 4. *Proof:* the same.

T4 and the four candidates of the list run beside them.

## 8. Done when

- Each question of the list gives an answer, or its word, on the filled test record and on `next-live`.
- Once, when all is there: the old product and the new one count the same copied month of staging and one heavy day. For `events`, `copies`, `overlap`, `zaps`, `few`, relays per day and coverage the rows are equal. Where they differ, one line says why: "did something", pairs under 10, repeated invoices, lag against all events.
- For each headline somebody tried to move it with 1,000 new keys, one importer and one relay that sends rubbish. It did not move, or it says why.
- The ten largest rows of each question were looked at.
- Bytes written by the statistics in a day are at most twice what stays of them. Old: 400 of 1,450 GB were temporary.
- After a story no column is 0 or empty in all rows.
