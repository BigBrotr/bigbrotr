# Subject 1: how a row is written, removed and followed

The form of the writer. It belongs to `subject-1.md` (what a person has, promises, moved files, order, gate) and to `subject-1-trials.md`. Every other subject that writes into the record (2, 3, 4, 8) uses this page and adds nothing to it.

**In short.** A batch takes a number in PostgreSQL. It writes the events, asks the disk, writes who had them, asks the disk, says what was read, and gives the number back. A number that is still there after a stop is finished by the next one who looks. What must not enter is a rule that is read when the number is taken.

## 1 Tables in PostgreSQL (the writer)

```sql
line    (one bool PRIMARY KEY CHECK (one), last bigint, closed int, rule bigint, synced timestamptz)
number  (n bigint PRIMARY KEY, writer text, ins int, events int, told bool DEFAULT false, at timestamptz)
written (writer text, ins int, batches bigint, events bigint, sightings bigint, first_n bigint, last_n bigint,
         w timestamptz, unsure bigint DEFAULT 0, PRIMARY KEY (writer, ins))
removal (n bigint PRIMARY KEY, what text CHECK (what IN ('floor','author','event','kind')), value bytea, until bigint,
         holds_from timestamptz, replacing int[] DEFAULT '{}', state text CHECK (state IN ('holds','clean')), at timestamptz)
cursor  (relay int PRIMARY KEY, pos bigint)             -- live: start of the oldest gap not yet answered, receive time in ms
disk_error (one bool PRIMARY KEY, boot uuid, at timestamptz, words text)
```

| Column | Meaning |
|---|---|
| `line.last` | highest number ever given. A new one is `max(now in ms, last + 1)` |
| `line.closed` | last closed insert day |
| `line.rule` | version of the removal rules: +1 at each change of a row of `removal` |
| `line.synced` | begin of the last sync B that a commit used. After a power cut: a broken part that is newer was never claimed (subject 2) |
| `number` | one row while a batch is open, and only then. `writer`: `live`, `history`, `census`, `import:<id>`, `clean` |
| `number.told` | the events of this batch and all their locators are readable |
| `written` | one row for a day and writer. `w`, of live: everything received up to `w` is on the disk (`live_to` of subject 3). `unsure`: events of cut batches, which may have no relay |
| `removal.until` | floor: a Unix second. Author: up to this `created_at`. Event: null |
| `removal.holds_from` | the rule counts from then (24 h of notice of `keep`) |

`host`, `relay`, the sequence `session_id` and `installation` stay as they are, without `discovered_from`.

`SELECT … FROM line FOR UPDATE` is the one short lock of all writers. No other lock is taken while it is held.

## 2 Tables in ClickHouse

- `events`: as today, without `lowered`, `search_text`, its index and the level `meta`. `ver = 65536 * level + (65535 - ins)`: the richer row wins, then the older day. Key `(kind, pubkey, created_at, id)`, a partition for each month.
- `sightings`: as today. `src` stays: 0 here, N for an import.
- `transitions`, `retention`: as today. Subject 3 writes them.
- `by_arrival`: as today, the column is called `n`. Partition: week of `n`, kept 35 days.
- `id_index`, `tags`, `by_author`: as today, but `restricted` is the first word of the sort key and there is no partition. `by_time` as today: its key starts with the kind. (`author_kind` and `author_relay` of subject 5 get the same form. T6 can bring the partition back: these lines of the schema file only.)
- `void_time(month, from_n, to_n, why, at)`, merges equal rows: what sessions with `number` in `(from_n, to_n]` claim of this month does not count. Written after a lost month and by a restore (subject 2). Empty here.
- `relay_map(relay, canonical)`: one small table, written whole and exchanged. Empty here. No row means "itself".
- `sessions`: engine and key as today. The JSON text `filter` goes. These columns come (subject 3 fills them all):

| Column | In place of |
|---|---|
| `purpose Enum8(live, recovery, history, present, audit, sync, lost, revisit, spot, deletion)` | the notes `present`, `audit`, `sync`, `lost`, `revisit`, `retry`, `listed` |
| `asked_from`, `asked_to UInt64` | `since`, `until`; half open; 0, 0 when the request had no end |
| `kinds LowCardinality(String)`: name of a row in `kind_lists` | `kept`, `skipped` |
| `short Array(Tuple(UInt64, UInt64, Enum8(second, cut, unclaimed)))`: holes in what is claimed | `saturated` |
| `listed_not_served UInt64` | `missing`, `unserved` |
| `number UInt64`: the batch that wrote the row | the insert day alone |

A session gives its row again when its window grows: same id, same `started`, later `ended`. The engine keeps the last.

`t_from, t_to` is what the session proves. `asked_*` is what it asked. **One rule for "this time was read"**: `core::claim::reads(session, voids, kind, created_at)`, and one view `bb.read_time` with the same rule in SQL. Nobody else compares these columns. What a page proves comes from `net::proof` (#3127): an answer proves the time above its oldest event; an answer with no end proves nothing.

Table settings: `fsync_after_insert = 0`, `fsync_part_directory = 0`, `min_rows_to_fsync_after_merge = 1`. Merges are synced: without that 7 of 22 power cuts lost rows. Two equal rows merge into one in every table here, so a row may be written twice. Every reader reads `FINAL` or groups.

## 3 The one door

```
store::write::Batch { events, sightings, transitions, claims }
Writer::write(lane, batch)      // live, history, census, import, clean: nobody else inserts into the record
```

One module, `store/src/write/`: `number.rs` (take, tell, end), `rule.rs` (the rules), `steps.rs` (the order), `complete.rs`, `disk.rs` (shared sync), `room.rs` (month buffers), `known.rs`. T1, T3 and T10 can change `complete.rs`, `room.rs` and `known.rs` and nothing outside.

## 4 The steps of a write

| Step | What | A row here speaks for |
|---|---|---|
| 0 take | One transaction on `line`: is my rule version still the current one? If not, nothing is taken: filter again. Else insert `number` with `ins = max(today UTC, closed + 1)` | |
| 1 things | `by_arrival`, then `events`, then `id_index`, `tags`, `by_time`, `by_author` side by side. Then `told = true` (commit without wait) | nothing |
| sync A | a sync call that began after the last answer of step 1 | |
| 2 who had them | `sightings`, `transitions` | step 1 |
| sync B | a sync call that began after step 2 | |
| 3 claims | first `retention` and `sessions` (ClickHouse), then one PostgreSQL transaction: `w`, cursors, checkpoint, `written`, and **delete the own number**. No row deleted: somebody ended this number. The writer ends | steps 1 and 2 |

- `by_arrival` goes first and alone. So after a kill the arrival list names every event of a cut batch.
- A sighting whose event is still on its way, in either lane, waits for the sync of that event. One map of ids on their way serves both lanes.
- The session row is not synced by itself. If a power cut takes it, the time is asked again. That is not false.
- `w` and the cursors are never ahead of sync B.
- Bodies leave the memory after step 1. Sightings are about 100 B each.
- The confirmation of a batch has a fixed limit of 60 s for a PostgreSQL commit, and none for a slow disk: a sync took up to 37 s on staging. A call that lasts 60 s is a fact in `status`.

**Live.** A batch each 2 s, or at 16 MB or 125,000 rows. It does not wait for its own end: step 1 of batch k runs beside step 2 of k−1 and step 3 of k−2. At most 8 batches or the memory of live are open; then the sockets are no longer read. Old events that live brings (their month is not this or the last one) go into the buffers of history. The live session does not claim them.

**History.** One buffer for each month of `created_at`. One rule (T3): memory full, the largest month goes; a month that waited 300 s goes. Memory: seven eighths of the bound of the writer; one batch takes at most 112 MB. One batch can hold several months, at most 100 (limit of the engine for one insert). A page counts its rows that are not covered yet. Covered means: past sync B. The session row, with the larger window, goes with the batch that brings this count to zero, or with the next batch when nothing of the page was new.

**Census** (subject 4). Documents and certificates are things. Checks and proofs of an alias are step 2. The row of the round, and a verdict in PostgreSQL, are step 3. The number of the round comes from PostgreSQL. A sleeping census loses only a round.

**Import** (subject 8). One block is one batch with a number of its own. The place in the file is written in the transaction of step 3. After a stop the open block begins again.

## 5 Is it known?

Two questions, in this order. **Copies with their time**: read `sightings` by `(created_at, id)` for the stretch of the page. **Ids alone** (NIP-77): first the window of `sightings` that was asked, then `id_index` for the rest (8.4 % are found there; T10). A stored event with no sighting counts as new: it comes again with its body, merges with the first row and gets its relay. A map in memory answers for what is on its way and for the last 48 h. Below a floor it does not answer; the record is asked.

## 6 The sync

One thread calls `syncfs` on `/disk` for all waiting callers of the process. A call covers what was answered before it began. While callers wait, calls follow each other. Nobody waits: one call after at most 10 s.

**The proof, at a start.** `init` makes `$BIGBROTR_DATA/clickhouse/user_files`, and compose mounts it read-only as `/disk`. It takes the place of the empty folder `disk/`. The role writes 16 random bytes with `INSERT INTO FUNCTION file('disk-proof')` (truncate on insert) and reads them in `/disk`. The file system is ext4 or XFS, the kernel 5.8 or newer. Then one call covers all. If not: `fsync_after_insert = 1` on every table, and the calls are empty. Fallback: the proof of today (`disk_sync.rs::prove`).

**A failed call.** Linux tells a failed write once. After it, rows that are readable can be missing on the disk. So: write the boot id of the kernel into `disk_error`, print "the disk did not take a write, look at `dmesg`", exit 1. (When PostgreSQL is on the same disk and fails too, it stops by itself and starts from its log.) Each writer makes one call before its first read, so it also hears an error that nobody heard. While `disk_error.boot` is the running kernel, no writer starts: "restart the machine after you looked at the disk". After a restart the engine shows only what the disk has. No row is written again.

## 7 The end of a dead number: `complete(n)`

One function for collect, census, import and cleaning.

1. `KILL QUERY WHERE user = … AND query_id LIKE '<db>:<n>:%' SYNC`, then wait until `system.processes` has none, at most 60 s; then error and exit. The query id is `<db>:<n>:<table>:<try>`. It holds no secret.
2. Read the keys of `n` in `by_arrival`. Read these events, leave out what a rule names, write the four locators.
3. One sync call.
4. One transaction: `written.unsure += events found`, delete `n`.

**Who calls it.** The next start of the same role, beside its work: live does not wait for step 2. `maintain`, when the lock of the role is free for 30 s. A removal that waits. The database user ends only queries of its own user; `jobs` has the right `KILL QUERY` for all.

A repeat inside a living process does the same as step 1 for its one query, then sends the rows again with the next `<try>`.

**The four forms of a stop:**

| The stop | At step 1 | At step 2 | At step 3 |
|---|---|---|---|
| refused before it is done | nothing there, or arrival rows with no event: a reader always ends at `events` | events with no relay | claimed nothing |
| done, answer lost | the same after `complete` | sightings true | session row true, number open: `complete` ends it |
| done later, after the next start | step 1 of `complete` ends it or waits for it | the same | the same |
| the writer sleeps and comes back | its number is gone: it ends at step 3. Rows landed late are true, but see 8 | the same | the transaction finds no number and writes nothing |

**What a start does.** Take the lock of the role (PostgreSQL session lock; one collect). Look at `disk_error`. Prove the disk. One sync call. Read the rules. Close each open session: live with `ended = w`, history with nothing claimed. Set the start of the gap: `min(cursor.pos, w − 180 s)`. Open the sockets. `complete` of old numbers runs beside. After a power cut events can be missing for which arrival rows are there, and one locator can lack an event until it comes again (about 6 events of live).

## 8 The rule of removals

**The door.** `rule::lets(row) -> Pass | Refuse | Wait`, a pure function over the rows of `removal`. It is asked for each row before the pack, and the version is compared in step 0. So a rule that came between is never missed. An event by id or author: refuse the event, its sightings, its transitions. Below the floor: refuse, but

- kinds 0, 3 and 10002 pass when no newer version of the same author is stored. This is read from `events` by key, not from the map;
- kinds 5 and 62 pass when they name such a stored version;
- a sighting passes only when its event is stored or passes in the same batch.

**A removal** (subject 8 has the commands): write the row and raise `line.rule` with number n. Wait until no number below n is open; dead ones are completed; the text says for whom it waits. Then clean. Cleaning can run twice.

**Hole 1: a cut batch that goes on after the removal.** There is no copy to send again. Late inserts belong to an open number, and the removal waits for `complete`. `complete` applies the rules. Left: a process that sleeps longer than the whole removal. The last act of a removal deletes once more and looks that nothing is there.

**Hole 2: a new profile while its month is replaced.** The months in work stand in `removal.replacing`, which is a change of the rules. From then on the door answers `Wait` for kinds 0, 3, 5, 62, 10002 of these months: the row stays in its buffer. The removal waits again for lower numbers, reads what survives, replaces the month, empties `replacing`. The rows then pass. Live never stops. These rows are no reason to hold a session of live open: it does not claim them.

## 9 What followers read

`end = (lowest n in number with told = false) − 1`, or `line.last`. Read it first, then `by_arrival` with `n <= end`. Behind a told number there is no late row. Who counts for good waits for the closed day: day d closes, under the lock of `line`, when no open number has `ins <= d` and d is over. A count reads `events FINAL WHERE ins = d`, so an event that was written twice counts once, on its first day.

## 10 Refused

- One sync for all rows: lost rows in 4 of 38 power cuts; two syncs in none.
- Copies of batches in PostgreSQL: 225 GB in 44 h to save about 6 events a stop.
- A fence token, a clean-stop mark, a pause, a lock for copies: the number does all four.
- `cursor.pinned`: live does not claim old events.
- "Forget what was removed" in the map: four places remember; the door is one.
- Late rows by `replace_running_query`: only as fallback of T1.
