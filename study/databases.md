# How the product works with ClickHouse and PostgreSQL (round 3, theme h)

State: `dev` at b09c0d1881, 31 December 2026. Read only: no trial was made, and staging was not asked.

**How to read this.** "Measured" is a number of the specification, of an issue or of the brief. "Computed" is my arithmetic on such numbers. "Not known" is what only a trial can say. `[C1]`, `[P1]` are the pages at the end. The web pages of ClickHouse describe its newest version, so I read each default and each setting in the source of the branch 26.8 `[S…]`. Paths without a folder are in `docs/spec/`.

**Five words.** A *part* is one folder of sorted files. Each insert makes at least one for each month that it touches. A *merge* joins parts into a larger one, so it writes the same rows again. The *journal of PostgreSQL* (WAL) is the file where each change is written before the tables. A *spill* is memory that a statement puts on the disk because it has too little. A *granule* is the smallest piece that ClickHouse reads, 256 to 2,048 rows here.

## The result in short

1. The base is right: the record in ClickHouse, the state in PostgreSQL, the sort keys, months as partitions, large inserts made by us, equal rows that merge away. Most of part 1 must stay.
2. We work against the engines in one way, many times: **we write small and often what they want large and seldom, or once.** Small parts of history, rows in a PostgreSQL journal, working tables, spills.
3. Two points were in no item. The jobs can spill sooner than our own limit says, because of a default that we never set (2.4). The hidden kinds double the parts of five tables, although the sort key can probably do the same work (2.6).
4. PostgreSQL needs no tuning. Without the two journals of rows, nearly all that it writes is gone.

---

## 1. Where we work with the engines, and it is right

Do not undo these. Each line gives the reason.

| What we do | Why it is right | Items |
|---|---|---|
| **The record is in ClickHouse; places, jobs and locks are in PostgreSQL** | One is made for many rows that never change, the other for few rows that change often. `relay_status` had 8.3 M updates, 99 % of them in place (HOT): PostgreSQL then writes no new index entry and cleans the old row by itself [P2]. In ClickHouse each of them would be a part. | 2.22, 2.24 |
| **We collect rows and send one large insert; `async_insert = 0`** | The page says at least 1,000 rows, best 10,000 to 100,000, and about one insert a second [C1]. The queue of the server is for clients that cannot collect rows themselves [C2]. We can. **Take care:** since 26.2 the queue is on by default [S2]. The line that turns it off must stay, or a kill leaves rows that no query id covers (`data.md:1822`). | 2.2 |
| **One insert for all months, not one for each month** | A quarter less CPU (measured). The limit of 100 months for an insert is only a guard against a wrong partition key [S1], and ours is right. | 2.13 |
| **An equal row sent twice merges away; no answer waits for a merge** | The page says that merges come "at an unknown time" and that nobody may count on them [C3]. Our reads group or use `FINAL`. So a retry needs no memory of what was sent. This is what makes "no journal" possible (2.2). | 2.2, 2.14, 2.41 |
| **Partitions by month of `created_at`** | "You do not need a partition key more granular than by month" [C4]. Fewer than 100 to 1,000 values is best [C5]; we have about 91. A month is what we drop, rewrite and copy. By week or day, history would make 4 to 30 times more parts. | 2.24, 3.1, 3.12 |
| **`by_arrival` by week of arrival** | All new rows go into one partition, and 35 days are dropped as whole weeks. | 2.12 |
| **The sort keys and the small granules** | Each key serves one question, and the sizes were measured. A key in the right order is the first tool of this engine; every index comes after it [C6]. | 2.24, 2.33 |
| **`id_index`, `tags`, `by_time` are tables of their own** | See part 3, projections. | 2.33, 2.34 |
| **Three small indexes: `ins`, `created_at`, `relay_set`** | They work because their values stand together in a part. That is the condition that the page gives [C6]. `relay_set` costs 0.4 % of the disk; a second copy sorted by relay costs 46 %. | 2.24 |
| **Known events are asked by the pair (time, id)** | The time comes first in the key of `sightings`, so the engine opens few granules: 42 to 165 µs an id (measured). | 2.14 |
| **The engine chooses its merges; the limit of 150 GB stays** | A higher limit lets one merge hold a place for an hour. The source says of the selector that a study found its numbers "near optimal" [S3]. | 3.12 |
| **We join a month only when it is quiet and has too many parts** | The page says to avoid `OPTIMIZE FINAL` in most cases [C7]. Ours is a case where it pays: a lookup takes 45 ms at 447 parts and 3 to 5 ms at 1 to 30. Two rules are enough (3.12). | 3.12 |
| **One `syncfs` for all inserts of a batch** | With the engine's own way an insert into `events` makes 42 syncs, 89 ms each on a busy disk. The page says of it "significantly decreases performance of inserts" [S1]. | 2.6 |
| **ClickHouse syncs its own merges** (`min_rows_to_fsync_after_merge = 1`) | By default no merged part is synced, and its sources go after 480 s [S1]. The power-cut test lost confirmed rows that way. It costs 0.05 to 0.12 s for a live batch, 0.5 to 0.8 s with the smallest pool (measured). It works also when all our roles are down. Leave it. | 2.6 |
| **Whole results are put in place by the engine** (exchange, replace or attach of a partition) | A reader sees the old number or the new one, never half of it. | 4.6 |
| **`DELETE` marks rows, a later merge removes them; whole months are dropped** | This is the order that the page gives [C8]. | 3.1, 3.7 |
| **Three small tables are fed by views at the insert** (`collect_span`, `session_span`, `check_day`) | Few rows and simple sums: the case that views are for. After a crash they are made again in seconds. | 2.37 |
| **The engine refuses, not our code**: limits for each user, row rules, workloads | A wrong statement fails alone, and the writer keeps its memory. | 2.21, 3.33 |
| **`BACKUP` of the engine, only changed parts** | It copies a fixed state while inserts go on. | 3.13 |
| **Session locks of PostgreSQL for "only one writer"** | They end with the session, also after a kill, and leave no dead rows [P3]. A row in a table would need a clock and a rule for the dead owner. | 2.10 |
| **`own_events` in PostgreSQL** | Few rows, exact bytes, one state for each relay, changed often. | 2.32 |
| **Inserts of a dead process are stopped by the engine** (`replace_running_query`) | This is an engine feature used well: 34 to 60 ms, and no late row (measured). Only the names and the secret around it are too much (2.7). | 2.8 |

---

## 2. Where we work against the engines

In the order of what they cost.

### 2.1 History writes parts that are too small
Items 2.2, 2.13, 2.17. `flow.md#epoch`.

**Today.** On staging, in about 10 h: 32,135 parts of history in `events`, half of them under 7,787 rows. An insert touches 4 months. For 129 GB of new rows the merges wrote 477 GB: 3.7 bytes for each new one.

**Why.** A batch of history ends after 10 s, 112 MB or 875,000 rows. For old months a second waiting room (8,192 rows or 300 s) was built. The reason, few parts, is true. The result is too small.

**The engine's way.** Cost grows with the number of steps from the first part to the full month. The source says it: the total work is "proportional to data_size × log(data_size)" [S3]. A first part that is 13 times larger saves about 1.6 steps. Computed: 477 GB become about 270 GB. A second fact of the source: the selector wants 5 parts of equal size, but it goes down to 2 when the parts are an hour old or when there are 50 of them [S3]. An old month gets a small part now and then, so there the engine joins two and two. That is the most costly form, and it is ours.

**Proposal.** One batch of history, closed by its bytes (a share of the memory) or after some minutes, sorted by month and key. No second waiting room. Old rows that live brings (3.7 %) go into this batch.

**Gain.** About 200 GB less in 10 h (computed), about 500 lines (2.13), fewer parts for each lookup.
**Loss.** A kill loses some minutes of history, which are asked again. Live loses up to 900 old events (computed in 2.13); most stand on other relays.

**I tried to break it.**
- *Small machine:* 100 MB may be too much in a 3 GB installation. So the limit is a share of the memory, and there the parts stay smaller. It must work, not be equal.
- *Slow disk:* one insert is longer. Live has its own lane, but the disk is one. If live gets late, the batch must be written in two or three inserts, one after the other.
- *Places:* a relay's place moves only after the batch. So for some minutes more, "what we have" is older on the page. That is not false.
- *Known events:* an id that waits must count as known, or a second relay sends its body again. The waiting ids need room in memory. **This is the real price; measure it.**
- *10 G events:* the months are larger, so the saving for each new row stays the same and the total grows. Good.

**Not known.** Which limit closes the batches today. The numbers give one insert each 4 to 5 s, not each 10 s. Look at this first: a larger limit of time alone may change nothing.

**A smaller second step.** `min_parts_to_merge_at_once` lets the engine wait until it has, say, 8 parts [S1, S3]. We use it for working tables (50, merges halved). It costs lookups: up to 7 parts more at each size. Try it only after the large batch. The source says "expert level".

### 2.2 The rows of each batch are first written into PostgreSQL
Items 2.3, 2.4, 2.5, 2.9.

**Today.** `live_journal` holds whole live batches, `epoch_journal` the keys of history. PostgreSQL wrote about 225 GB in 44 h for a database of 183 MB. 65 GB of it are rows of these two tables. Such rows are wider than 2 kB, so they go to a side table [P4], and all of it goes into the WAL too. So the two journals explain at least 130 GB, probably nearly all (computed).

**Why.** Between the bodies and the sightings a kill can leave an event with no sighting. After a power cut, rows that we confirmed could be gone. Live does not wait for the disk, so its rows need a second home.

**Is it still true?** The danger is real. The protection costs more than what it saves: a stop loses about 6 live events with no copy elsewhere (#3066), and the owner said that two seconds are no tragedy.

**The engine's way.** An insert into one partition is there whole or not at all; one into several months is so for each month [C9]. Equal rows merge. So the order is enough: take a number, write the rows, sync the disk, confirm. At the start, finish the number that is open.

**Proposal.** That of #3066: no journal. The start reads the events of the open number in `by_arrival` and writes what is missing. After a power cut it also removes sightings whose event is gone.

**Gain.** Nearly all writes of PostgreSQL; about 1,900 lines (2.3, 2.4, 2.5, 2.9); no copy of large bodies in 256 MB of memory.
**Loss.** Live is confirmed after the sync. Normally that is 1 to 2 s, once 37 s was seen. The sightings of the cut batch are gone; their relays are asked again from the last confirmed place.

**I tried to break it, and this must be in the design:**
- *`by_arrival` can be lost too.* It is written before `events`, but before the sync nothing has an order on the disk. A power cut can keep a body and lose its `by_arrival` row. Then the start does not find it by the number. So after a new boot the start must look in `events` by the last insert days, not only by the number. After a kill alone, the pages are still in memory and the number is enough.
- *Taking the number must wait for the disk of PostgreSQL.* If that commit is lost, rows with a number stand in ClickHouse and nobody knows that it is open.
- *A disk that hangs:* live batches wait in memory. Today the journal takes 512 MB, about ten minutes. Without it, live must stop reading at a limit, and ask the gap later.
- *A failed `syncfs` tells its error once.* Then the process must end, and the next start must write the rows again or leave them unconfirmed. Today this is "rows in doubt". A small form of it stays.
- *10 G events:* the start reads one number or some days, not the record. Good.

### 2.3 The list of ids of a relay is asked in the most costly way
Items 2.14, 2.33. `crates/store/src/dedupe/known.rs`, `known_ids`, `within`, `is_short`.

**Today.** A relay sends a list of ids. First we ask `sightings` by the seconds of the piece: 42 to 186 ms. What was not found is asked again in `id_index` by the id alone. On staging this second step takes about 49,000 CPU seconds a day, more than half a core all the time.

**Why.** The comment says: "a relay can list an event in a piece of other seconds, and one that we have would else be asked again in each session". True, but nobody counted how often.

**Why it is against the engine.** This engine has no exact index for one row; the key only says in which granule a row could be. So "not there" costs one granule in every part, as much as "there". And nearly all ids of the second step are new. A Bloom filter does not help: with 300 ids in one question nearly every granule passes (measured).

**Proposal.** Drop the second step. Ask the relay for the bodies that the seconds did not show. If such a body is known, its own `created_at` shows it at once by the cheap pair, and its row merges.

**Gain.** Up to 49,000 CPU seconds a day.
**Loss.** Some bodies come over the network twice.

**I tried to break it.**
- *A relay that always lists wrong seconds* would send the same bodies in every session, for ever. This breaks the simple form. So count the late finds for each relay; above a small share, that relay keeps the second step. This is one number in memory, and no table.
- *A slow or paid line:* if 1 % of the new ids are in fact known, history brings about 1 % more bodies. At the speed of staging (over 500 M ids a day, computed from its new events) that is some GB a day. So a few percent are fine, ten are not.
- *An event with a wrong `created_at`:* the id covers the time, so a body with another time has another id.
- *10 G events:* today's step gets worse with each part; the proposal does not change.

**First count.** The log of queries on staging has, for each such statement, how many ids were asked and how many rows came back. If more than about 3 % are found (start value), leave the step as it is.

### 2.4 The statistics use the disk as memory
Items 4.2, 4.4, 4.5, 4.30. `statistics.md#working-new`, `#spills`; `migrations/clickhouse/access.sql:26`.

**Today.** Working tables wrote about 250 GB in 10 h and spills 151 GB. 142 GB of the spills came from `relay_list_stats`. In two days 84 of 208 of its statements were refused for memory.

**Why.** Five tables were filled once so that about 20 counts need not read the record. True against 20 single reads (8,800 CPU s). No longer true against several counts in one statement: 1,270 CPU s, with working tables 1,360 (#3063).

**`relay_list_stats`.** On staging it held all authors at once (#3063). #3123 now cuts it by author. On made rows the largest statement then took 137 MB. So most of the 142 GB may be gone already; nobody has looked since.

**New: a default works against our own limit.** The profile `bb_jobs` says: spill when a statement passes a sixth of the ClickHouse memory. But since 25.1 ClickHouse has a second rule, on by default: spill at half of the memory that is *free at that moment*, and the smaller of the two counts [S2, S4]. "Free" is looked at for the statement, the user and the whole server. So on a server that is nearly full a small statement spills early. The page adds that a hash join in the same statement makes it worse: each thread writes each block "as a separate small file" [C10]. Since 26.5 joins have the same rule [S2]. We set none of the three `max_bytes_ratio_before_external_…`. That these defaults caused part of the 151 GB is **not proven**.

**The engine's way.** Three tools, in this order:
1. Read in the order of the key: `optimize_aggregation_in_order` holds one author at a time and no table of all [C10]. `write_relay_span` is sorted by author, and the statement groups by author first.
2. Cut by the group key and add the parts.
3. Refuse. A statement that does not fit fails (code 241), and our rule that halves the piece takes over. **A spill hides the fault from that rule**, as `statistics.md:85` says itself.

**Proposal.** Several counts in one statement, straight from the record; no working tables (4.2). In `bb_jobs` set the three ratios to 0 and the spill limit of `GROUP BY` to 0. Keep the spill of a sort, with a cap on its bytes.

**Gain.** About 100 GB of working tables (4.2) and most of the spills in 10 h, 51 GB of disk, about 500 lines.
**Loss.** A statement that fails reads its piece again: at worst about twice the CPU for that piece.

**I tried to break it.**
- *A count whose groups cannot be cut*, for example "distinct authors of a month": halves of the days do not add up. These must be cut by author. `active_authors` does not do so yet (#3063). So: first the cut, then the ban. In the other order the ban stops tables.
- *3 GB machine:* a piece is about 475 MB at most. One author with a huge list must fit; the tests of #3026 hold this case. Keep them.
- *Slow disk:* no spill is better there, not worse.
- *A kill:* a piece is made again. The insert that goes on after a kill goes into a table that nobody uses (see 2.7).

### 2.5 Live makes very small parts
Items 2.1, 2.2, 2.33 to 2.35.

**Today.** Each 2 s a batch of live makes parts of about 140 rows, in about ten tables. The time is that of the parts and not of the rows: a batch of 10 rows costs almost as much as one of 100,000 (measured).

**Why.** An event must be visible within some seconds. This is a real need: our own relay and the page of new events.

**The engine's way** would be one insert a second or fewer [C1]. We are at one for each table each 2 s.

**Proposal: leave the 2 s as it is.** 20,505 small parts in 10 h are few, and they are cheap: live brings about 3 GB of new events a day (7 M × 447 bytes, computed), against 129 GB of history in 10 h. The cost is syncs, not bytes. Do three things that cost nothing: old rows go to the batch of history (2.1), no double parts (2.6), one table less when `by_author` goes (2.34).

**What broke when I tried 5 or 10 s:** 10 s gave live 0.57 s instead of 0.16 to 0.19 s for each batch, and events that are 5 times older. For nothing that a person sees.

### 2.6 The hidden kinds double the parts of five tables
Items 2.35, 6.36. `data.md:1107`, `api.md#restricted-cost`; `0001_record.sql:187, 201, 227`, `statistics.sql:180, 306`. **This way was in no item.**

**Today.** `PARTITION BY restricted` puts private messages apart. The price is two parts for an insert with both kinds: 9 and 15 ms, 6.3 and 8.8 ms of CPU (measured on `id_index`).

**Why.** "In one partition the rows of a read would tell such a reader that an id is stored, or how many hidden events a person has." True for the keys of today, which hold the kind late or not at all: a count read 1,007,616 rows and not 8,192 for a person with a million hidden events (measured).

**Was the third way looked at?** The text compares "one partition, key as today" with "two partitions". It says itself that where the key starts with the kind, "the policy closes a range of the key", and no cut is needed. It does not speak of `restricted` as the first column of the key.

**The engine's way.** Partitions are for managing data, not for access. Of client names the page says: do not partition by them, make them "the first column in the ORDER BY expression" [C4]. This is the same case.

**Proposal.** No partition; `ORDER BY (restricted, id8, …)`. All public rows of a part stand before all hidden ones. A visitor's read jumps over the hidden range; a read with the right asks two ranges, as today.

**Gain.** Up to half of the parts of five tables, some milliseconds for each insert, fewer syncs of merges. The question to the owner in 2.35 (give the protection up or not) may go away. It is a small gain in time and a clean one in form.
**Loss.** One granule in each part holds public and hidden rows, at the border.

**I tried to break it.**
- *The border granule.* Hidden rows stand behind the public ones, so they move no granule before the border, and no `_part_offset` of a public row. Only a read of the very last public rows of a part can see a granule that is full and not short. It tells that hidden rows exist, not whose. The text already accepts more than this for `by_arrival`. But the test `public::hidden_rows_move_no_granule` may turn red there; then the owner must accept this one granule, or the partition stays.
- *`FINAL`:* the text says that `FINAL` without `restricted` in the key reads the hidden rows too. Here it is in the key.
- *A change of the list of hidden kinds* is a new table and a rebuild, in both forms.
- *A rebuild test* names partition 1 (`rebuild::locator_equals_events`) and must be written again.

### 2.7 Names and a secret for each insert, to stop a dead process
Item 2.8; `data.md`, "The writer of collect has stopped".

**Today.** ClickHouse goes on with an insert when its sender died: rows landed up to 47.5 s later. So each table and lane has a named insert, with a secret in the name, and a start replaces each by its name.

**Why.** The danger is measured and real. `KILL QUERY` was refused, because `collect` had no right to read the list of running queries (code 497).

**The engine's way.** `KILL QUERY WHERE user = … SYNC` ends all queries of one user and waits [C11]. The engine knows the owner of each query, so no name and no secret is needed.

**Proposal.** Give `collect` the right to read `system.processes`. At the start, after the lock: end the queries of its own user, then go on. The same for the census. The jobs need their own user for this; today they run as `admin`, together with the operator.

**Gain.** About 280 lines, one table, one step of a restore.
**Loss.** One more right: `collect` could see the text of other queries.

**I tried to break it.**
- *A command that runs as the same user* (`doctor` runs as `collect`) would be ended by a start. Its reads fail with a clear error, or they get another user.
- *The kill that cannot stop an insert:* today the start ends with an error after 60 s. Keep this.
- *A request that the server has not listed yet* is not covered, today also not.
- *Is a killed insert really without late rows?* Measured for the replace, **not for `KILL QUERY`**. That is the trial.

### 2.8 Every small commit of PostgreSQL waits for the disk
Items 2.11, 2.22, 2.39. `synchronous_commit` is set nowhere.

**Today.** The state rows each 10 s, the heart beats and the confirmation of a batch each wait for a sync of the WAL: 0.01 to 0.2 s.

**The engine's way.** `SET LOCAL synchronous_commit = off` for one transaction. After a crash "the last few transactions" can be missing, at most three times `wal_writer_delay`. The order is kept and nothing is damaged [P1].

**Proposal.** Off for the state rows, the heart beats and the confirmation of a batch. If a confirmation is lost, the place is a little older and some seconds are asked again. **On** for taking a number, for jobs, removals, relay decisions, `own_events`, and everything after which we do something outside: the page warns about just that [P1].

**Gain.** Small: fewer syncs on the disk that live uses. It saves **no bytes**. Do it after 2.2; before that the journals hide it.

**I tried to break it.** A lost confirmation leaves the number open, so the start repairs a batch that is whole. It must find nothing to do and add nothing. With two databases of two times (a power cut takes the last 0.6 s of PostgreSQL and other seconds of ClickHouse) the record is newer than the places, never the other way. That is the safe side.

**Leave the other WAL settings alone.** `max_wal_size`, `checkpoint_timeout`, `wal_compression` can save whole-page copies after a checkpoint [P5, P6]. Without the journals there is almost nothing left to save.

### 2.9 The same fact is kept in both engines
Items 2.30, 2.31, 2.38, 3.26.

**Today.** `relays`, `hosts`, `relay_state_log`, `alias_journal` are written in PostgreSQL and copied. Marks (`copied`) and a command (`reconcile`) keep the two equal.

**Why.** No transaction covers both engines. A join in ClickHouse needs the addresses there. True.

**Proposal.** One home for each fact. What only grows (state changes, proofs of an alias) goes to ClickHouse alone, once, at the end of the census batch; PostgreSQL keeps only the state of now. The small lists `relays` and `hosts` are copied whole when they changed. They have some thousand rows, so a whole copy needs no marks and repairs itself.

**I tried to break it.** A kill between the two writes: the census writes ClickHouse first, then the state; the same change can then stand twice. Every reader already takes the newest row. A new relay needs its row before the first sighting: the copy comes before the batch, as now.

**Not this way:** letting ClickHouse read PostgreSQL directly [C12]. See part 3.

### 2.10 The text index sits on the table that we write most
Item 3.28; #3098.

**Today.** The index on `events.search_text` costs 58 % more time for a bulk insert, and a merge takes 885 MB of memory and not 65 (measured).

**The engine's way.** An index lives in the part of its table and is made again by each merge. All bodies pay for a search that is optional.

**Proposal.** As 3.28 says: a small table with the key and the text, only when search is on. Then turning it off is one `DROP TABLE`. It saves most on a small machine. Size and insert are not measured.

### 2.11 Two small ones: settings and not code

- **Backup without a limit of speed** (3.13). `max_backup_bandwidth` is 0, which means no limit [S1, C13]. Only our tests use it. Give it a share of the disk speed. Lost: a longer backup. It can break when the backup is not done before the next one is due; then it must say so.
- **The governor does in part what the engine does** (2.17). ClickHouse slows inserts by itself from 1,000 parts in one partition [S1], and one batch after the other slows history by itself. But the engine would also slow *live*. So a brake for history alone is needed. Two states are enough (2.17); the credit is not. After 2.1 it is needed even less.

### 2.12 Keys in memory at 10 G events: look at it, do nothing yet

ClickHouse keeps the key of each granule in memory. At 10 G events that is about 1.6 GB for `events` and 1.6 GB for `sightings` (computed). A server has it. A machine of 3 GB has not, but it will not hold 10 G events either. The engine has a cache for it: `use_primary_key_cache`, off by default, "useful for very large tables" [S1]. Its default size is 5 GB, so set `primary_index_cache_size` too. The loss is a slower first read. Keep it as an answer for a middle machine with a large archive.

---

## 3. Good features that are not for us

| Feature | What is attractive | Why not here |
|---|---|---|
| **Async inserts** | The server collects small inserts | We collect them ourselves, better: we know what belongs together. The rows would leave the reach of a query id. From 26.10 on, by the page, also `INSERT … SELECT` can take this way, and a killed one may still write [C14]. **At the upgrade: set `async_insert = 0` for the jobs too.** Today only the writer, the import and the ranking say it. |
| **`Buffer` tables** | Memory before the table | "If the server is restarted abnormally, the data in the buffer is lost" [C15], and we would not know which. The page itself advises against it. |
| **Projections in place of `id_index`, `by_time`** | One insert, always equal to the table; since 25.5 they can hold only a pointer [C16] | 26.8 refuses them on machines with fewer than 13 merge threads (measured). `DELETE` does not work with them by default [C8]; on a table that merges equal rows the default is to refuse them too [S2]. A pointer goes to a row of the same part, so a lookup by id would open all parts of all 91 months; `id_index` has 15. |
| **Bloom filter on ids** | Made for "a needle in a haystack" [C6] | It tests each granule against all ids of the question. With 300 ids nearly each one passes (measured). |
| **Deduplication of inserts by the engine** | A retry is dropped | It exists for our tables too: `non_replicated_deduplication_window`, 0 by default [S1]. **So `DECISIONS.md:103` ("does nothing on a table that is not replicated") is right only while that setting is 0; correct the sentence.** We do not need it: equal rows merge. It needs the same rows in the same order [C1], and after a kill we do not have them. It could help one day for `checks`, which keeps equal rows. |
| **Views that fill the locators from `events`** | One insert and not six; less work in the client | The parts and bytes are the same. If one view fails, it is open which tables have the rows [C17]. The views run one after the other by default, so live gets slower. `by_arrival` needs the number of the batch, which `events` does not have. |
| **A `Null` table with views for the counts of the day** | One read feeds many counts | Each block is counted alone [C17], so many partial rows are written and merged: a working table again. One statement with several counts does it in memory. |
| **Views that refresh by a clock** | The engine runs the statistics | A refresh makes the whole result [C17]. It cannot be cut, does not wait for live, and does not say which day is done. |
| **Transactions of ClickHouse** | Bodies and sightings together | "Experimental"; needs Keeper [C9]. |
| **Replicated tables, Keeper** | The usual advice for a large installation | One more service on a laptop, for one server. |
| **Age limits (`TTL`) for `by_arrival`** | The engine drops old rows | Its work is done in merges, at a time that we do not choose [C18]. We must note the last dropped day first (`DECISIONS.md:110`). Dropping a week is one line. |
| **Light updates (`UPDATE` with patches)** | Raise a stored body without a new row | Beta; needs two more columns in each table; reads with patches lose the small indexes [C19]. We change few rows, and a newer row wins by itself. |
| **Block number as the order of arrival** | No number of our own | After a prune and a start ClickHouse gives old numbers again (`flow.md#doubt`, measured). |
| **Quotas of ClickHouse for visitors** | Limits without code | They can count by address [C20], but all visitors come through `serve`, as one user. |
| **Parts in one file (`Packed`)** | Far fewer files to sync for small parts | New in 26.7 and "experimental" [S5]; an older version cannot read them; the part stays in memory until it is written [C21]. With `syncfs` we do not pay for each file at an insert. **Look again before 1.0.0:** it could cut the 11 to 14 syncs of each merge on slow disks. |
| **Day or week partitions** | Smaller rewrites | History goes over all months, so 4 to 30 times more parts. |
| **`UNLOGGED` tables for the journals** | No WAL, so half of the bytes | Emptied after a crash [P7], just when a journal is needed. For a kill of `collect` alone they would work. As a last help for 0.1.0, not as a design. |
| **`LISTEN/NOTIFY`** | No asking each 10 s | A few reads each 10 s cost nothing, and a lost message needs the asking anyway. |
| **ClickHouse reads PostgreSQL** (table function, dictionary) | No copies of `relays` | ClickHouse needs a password of PostgreSQL [C12]; a stop of PostgreSQL stops the reads; a backup of ClickHouse alone would no longer say which relay a number is. |

---

## 4. The trials, in order

All on test engines with memory limits of 3 GB and 24 GB, with real rows. For each: bytes from `system.part_log`, the largest memory, live beside it.

| # | Question | How | It wins if |
|---|---|---|---|
| 1 | **Do we need the second question for listed ids?** (2.3) | First count on staging from the log: ids asked, rows found. Then a replay of real lists with and without the step: CPU, bodies fetched twice. | At most about 3 % found, and the extra bodies cost less than the CPU. |
| 2 | **How large must a batch of history be?** (2.1) | The same 60 M real events over about 90 months in batches of 30, 100, 300 MB; no waiting room. Say which limit closes them. Kill in the middle. | Merge bytes for each new byte go from 3.7 to about 2; live p95 not worse; memory in its share. |
| 3 | **No journal: is every cut repaired?** (2.2) | A kill after each statement, then a power cut at each of them (the test exists), once with `by_arrival` lost and the body there. A `syncfs` that fails, and one that hangs. | After the start: no sighting without event, no event without sighting, no place ahead of the rows. |
| 4 | **Jobs without spill and without working tables** (2.4) | A day of 600 M copies. (a) As now, with the log of the server at `trace`: there it says "Adjusting spill threshold" and the bytes; (b) the three ratios 0; (c) no spill at all. The server filled to 90 %. | No bytes in the temporary folder, every table done at 3 GB, CPU at most 1.2 times. |
| 5 | **Relay lists in the order of the key** (2.4) | `relay_list_stats` and `relay_declared` with `optimize_aggregation_in_order` over the join and `FINAL`; 1 M and 10 M authors. | Memory does not grow with the authors. |
| 6 | **Hidden kinds in the key** (2.6) | The three locators in both forms; live batches for an hour; rows read by a visitor for persons with and without hidden events. | Half the parts, the same rows read for both persons, also at the border granule. |
| 7 | **`KILL QUERY` for the own user** (2.7) | An insert of 400,000 rows, client killed, then the kill; count for 60 s. 100 times, with a slow disk. | No row after the answer. |
| 8 | **The engine waits for more parts** (2.1) | After trial 2, the same rows with `min_parts_to_merge_at_once` 0, 5, 10; lookups measured during it. | 20 % fewer merge bytes, lookups at most 1 ms slower. |
| 9 | **Search in its own table** (2.10) | Insert, merges, size and search in both forms, at 3 GB. | Merges of `events` as without search; total size at most 5 % more. |
| 10 | **Commits that do not wait** (2.8) | After trial 3: state rows and confirmations without the wait; slow disk (1.5 MB/s), then a crash of PostgreSQL in each phase. | Live p95 better by 10 % or more; else leave it. |

The first two and number 4 give most. Number 1 needs only a look at a log before any code.

## 5. What I did not do

- No trial. All gains are computed or from an item.
- Not read: the rest of `data.md` on removal and export, the import, most statements of the statistics (only `relay_list_stats` whole).
- What part of the spills comes from the defaults (2.4), and which limit closes a batch of history (2.1), is not known.
- The items 6.21 to 6.45 I know by name and verdict only.

## Pages

Read on 31 December 2026.

ClickHouse, documentation (`https://clickhouse.com/docs/…`):
- [C1] `best-practices/selecting-an-insert-strategy`
- [C2] `concepts/features/operations/insert/asyncinserts`
- [C3] `reference/engines/table-engines/mergetree-family/replacingmergetree`
- [C4] `engines/table-engines/mergetree-family/custom-partitioning-key`
- [C5] `best-practices/choosing-a-partitioning-key`
- [C6] `best-practices/use-data-skipping-indices-where-appropriate`
- [C7] `best-practices/avoid-optimize-final`
- [C8] `sql-reference/statements/delete`
- [C9] `guides/developer/transactional`
- [C10] `reference/statements/select/group-by` (in external memory; by the sorting key)
- [C11] `sql-reference/statements/kill`
- [C12] `sql-reference/table-functions/postgresql`
- [C13] `operations/backup/overview`
- [C14] `concepts/features/operations/insert/async-insert-select`
- [C15] `engines/table-engines/special/buffer`
- [C16] `concepts/features/projections`, `sql-reference/statements/alter/projection`
- [C17] `sql-reference/statements/create/view`, `materialized-view/incremental-materialized-view`, `materialized-view/refreshable-materialized-view`
- [C18] `engines/table-engines/mergetree-family/mergetree` (TTL)
- [C19] `reference/statements/update`
- [C20] `operations/quotas`
- [C21] `resources/support-center/knowledge-base/data-management/understanding-part-types-and-storage-formats`

ClickHouse, source of the branch 26.8 (`https://github.com/ClickHouse/ClickHouse/blob/26.8/…`), with the text of each setting:
- [S1] `src/Storages/MergeTree/MergeTreeSettings.cpp`, `src/Core/Settings.cpp`, `src/Core/ServerSettings.cpp`
- [S2] `src/Core/SettingsChangesHistory.cpp` (which version changed a default)
- [S3] `src/Storages/MergeTree/Compaction/MergeSelectors/SimpleMergeSelector.h` and `.cpp`
- [S4] `src/Common/MemoryTrackerUtils.cpp`, `getMaxBytesBeforeExternalProcessing`
- [S5] `CHANGELOG.md`, release 26.7

PostgreSQL 18 (`https://www.postgresql.org/docs/18/….html`):
- [P1] `wal-async-commit` · [P2] `storage-hot` · [P3] `explicit-locking` · [P4] `storage-toast` · [P5] `wal-configuration` · [P6] `runtime-config-wal` · [P7] `sql-createtable`
