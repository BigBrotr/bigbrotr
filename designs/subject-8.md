# Subject 8: removing, taking out, bringing in

The rule of removals and its door are in `subject-1-writer.md`, part 8. Here: the commands, the cleaning, export and import. All in `crates/jobs/src/{clean,export,import}`.

## 1. What a person has when it is done

A person can keep the archive small: everything before a date goes, by hand or by itself, and the disk is free at once. A person who asks to be removed is removed, and stays away, also after an import or a restore. Collecting goes on meanwhile. The newest profile, follow list and relay list of each person survive the removal of old months, and so do the numbers. The whole archive, or some days of it, can be taken out as plain files that open in any tool, and brought into another installation. Files of events from other tools come in too.

## 2. Promises

1. (promise) What was removed does not come back: not from a relay, an import, a restore or a writer that was cut.
2. (promise) Live never stops for a removal.
3. (promise) A removal that is cut is finished by running it again. No step is refused on a full disk.
4. (promise) Nothing is removed that the person was not shown with its size, and did not confirm by typing its name. What goes by itself is announced 24 hours before.
5. (promise) The newest version of kinds 0, 3 and 10002 of each author stays when old months go.
6. (promise) The numbers of removed months stay, and an answer about them says "removed", never "not there".
7. (promise) After the removal of a person no table names the key, but the one list that keeps it away.
8. (promise) An export folder with a manifest is whole. No secret path of a relay is in it, unless a word asked for it.
9. (promise) An import checks each event like one from a relay, and stores nothing twice.
10. (feature) Export, all or some days, Parquet or JSONL. Import of both, while collect runs.

## 3. The form: removing

### 3.1 Commands

| Command | Rule | Notes |
|---|---|---|
| `prune --before 2025-03` | `floor` = first second of that month | whole months only. The floor only rises |
| `[collect] keep = "180d"` or `"2TB"` | `floor`, by itself | below |
| `prune --author <npub> [--until <day>]` | `author` | for good |
| `prune --event <id>` | `event` | for good |
| `prune --kind <n>` | `kind` | only when the newest `config_log` says skip, so the levels are the door. The row goes when it is clean |
| `prune --list`, `prune --undo <n>` | takes a rule back | what is gone stays gone until relays give it again |

Each shows a plan first: rows, bytes on the disk, months, what stays, how long the last one took. Then the word to type back: the month, the npub, the id. `--yes <word>` for a script.

**`keep`.** Once a day `maintain` looks at the oldest month. It goes when all of it is older than the period, or when the record is larger than the size. Never one of the three newest. It writes the floor with `holds_from` = now + 24 h and a fact "March 2025 goes tomorrow at 03:00, 197 GB", which also goes out as a message. When the file no longer asks for it before that time, the row is taken back. One month a day.

The table `removal` of subject 1 gets the word `kind`. History never asks below the floor: `since` is the larger of both.

### 3.2 Cleaning

One function `clean(rule)`, a list of pieces, lock `prune`. Each piece can run twice. A cut one begins again at the first piece: the rule says what must be gone.

| Piece | Floor | Author, event, kind |
|---|---|---|
| 1 | the rule stands; wait until no lower number is open; one text says for whom | the same |
| 2 | keep the numbers (3.3) | write `lacks` in `counted` (subject 5) |
| 3 | for each month, oldest first: `replacing = [m]`, wait again for lower numbers, read what survives | for each month: the keys of the events, 100,000 at a time |
| 4 | `transitions`, `samples`, `sightings`: replace the month by the survivors, or drop it | delete their rows, by key |
| 5 | `events`, `search`: the same; then `replacing = []` | delete, by key |
| 6 | `id_index`, `tags`, `by_time`, `by_author`, `by_arrival`: one delete below the floor, less the survivors | delete, by key |
| 7 | `counted.closed += m` | tables with a row for the author: delete it. A newest version went by its id: write the version before it into `current` |
| 8 | sync. Look again in every table for rows that the rule names. Some there: delete once more, look again. Still there: error, the rule stays | the same |
| 9 | `state = clean` | the same; months with marks are merged first (subject 2, 3.5) |

Who speaks for others goes first, so a cut leaves an event with no relay and never the other way round. The pieces 3 to 5 for one month are one stretch under the lock `backup`, so a copy never sees half of it.

**What survives a floor:** of each author the newest version of kinds 0, 3 and 10002 (largest `created_at`, then smallest id; not dated more than a day after its arrival); requests of kinds 5 and 62 that name such a version; their sightings and transitions. Newest over the whole record, not in the month. They are written into `<table>_next` and put in place by one `REPLACE PARTITION`. For the largest month this is a read of three kinds by key.

**Counting that rows are gone** is by a read of the rows, never by the word of the engine: after a restore a delete once did nothing and said "done" (#3109).

**A full disk.** The tables `<table>_next` and `kept_counts` have no limit of free space, and a replace writes nothing new. So no piece is refused while the engine refuses the record. What they need is small: at most three events for each author of the month, and some MB of numbers. This is why live stops at 13 GB and not at 0.

**No table names a person who is gone.** The schema marks each column that holds a key or an id of an event (its type says it). A test removes an author and searches all tables of both engines for the 32 bytes and their first 8. Left on purpose: the row in `removal`. Backups hold the person until they are 35 days old; the text says so.

### 3.3 The numbers of removed months

They stand where they are: `closed` keeps them from being counted again (subject 5, 3.2). For the day on which the count tables are lost or restored there is one copy in the record:

```sql
kept_counts (month UInt32, tbl LowCardinality(String), at UInt64, row String, whole UInt8)
ENGINE = MergeTree PARTITION BY month ORDER BY (tbl, at)
```

Piece 2 writes the rows that stand for this month, as text; the last row says `whole = 1`. For a table without a month (author by kind, for example) the statement of the count runs once over this month alone. The newest whole copy counts. A count of all takes these rows as its first fill. Measured in the old form: 15.6 MB for 12.3 MB of rows. "Came again" is not counted any more.

### 3.4 What readers say

One date answers for all months: below the floor the word is "removed here", with the day of the removal, for lists, presence and counts. For an id or an author in `removal` the same word, only to somebody who asks for exactly this one. A visitor without a token gets "not stored" for a removed author: that a person asked to go is nobody's business.

## 4. The form: taking out

```
export --to DIR [--format parquet|jsonl] [--days 2026-12-01..2026-12-31] [--after DIR/MANIFEST.json]
       [--kinds …] [--since …] [--until …] [--with-secret-paths]
```

```
README.md  MANIFEST.json
events/month=2026-09/part-0000.parquet      (or .jsonl.zst)     sightings/month=…   transitions/month=…
sessions/  retention/  samples/  relays/  hosts/  relay_map/  checks/  docs/  config_log/ …     one folder a table
counts/<table>/                                                  the rows that stand, as readers see them
```

- **The columns come from the engine.** One rule for each type builds the `SELECT` from `system.columns`: 32 and 64 bytes as hex, a word for an enum, all else as it is. The meaning is the comment of the column. So a new column cannot be forgotten.
- **`--days`** are days of arrival, closed ones only. `--after` continues from the last day of another folder. So no row falls between two folders, and none is in two.
- **Order:** `events` and `sightings` of a month are both sorted by `(created_at, id)`. An import then reads the two side by side. ClickHouse writes the Parquet, one file for each range of seconds, cut as in subject 5, at most 1 GiB.
- **JSONL:** `events` as lines of NIP-01, only at level full; how many were left out is printed. All else is Parquet.
- **The manifest** is written last: format number, version, installation name, days, filter, rows, columns with their meaning, removals and levels of the time, each file with bytes, rows and SHA-256.
- **README:** one page made from it: what it is, how to open it (three lines for DuckDB on the plain files), what it does not say, how to cite it.
- **Secret paths** become `/…` in every file, unless `--with-secret-paths`. The README says that a folder without them loses the numbers of those relays at an import.
- **A cut export** goes on with the same command: a file has its name only when it is whole. A removal that comes meanwhile ends the export with its name, before the manifest.

## 5. The form: bringing in

`import FILE|DIR|- [--source NAME]`. Two forms: a folder of our own export (same or last format number), or lines of events (plain, `.zst`, or from a pipe). Any other Parquet is refused in one sentence that names JSONL.

1. **Plan:** what the file or manifest says, checksums, room on the disk, kinds that the settings skip. Then the word to type back.
2. A number from the sequence of imports, a row in `imports`, lock `import`.
3. **Registry:** each address through `url`. New ones get a row in `relay` with state `dormant` and are checked in their turn: an import cannot stop the finding of relays. Lines without a relay get one pseudo relay for the source.
4. **Blocks:** 50,000 events or 64 MiB, whichever is first, **with all sightings of the same range of seconds**. So one block is whole by itself. Each goes through `Writer::write(import:<id>)`: three steps, a number of its own, the place in the file with step 3. The bytes come from the room of history. The import waits when `pause()` says so.
5. **Checks:** `parse` and `verify` for level full. Lean rows of our own folder cannot be verified: stored as the folder says, counted, shown. Levels of the settings hold; a richer row of a stored event wins in the merge. The rules of removals hold.
6. **Claims:** sessions, checks, transitions, retention of a folder come last, with `src` of the import where the table has it. They count only when their events came: a month with a missing or refused file gets a `void_time` row.
7. **After:** the months go into `recount`; addresses in the events go through `named`.

**After a stop** `complete` ends the open number, and the same command goes on at the place in the row of the job. The open block begins again.
**Bad lines** are counted by reason; the first 10 are shown, with their number and without their text.
**A richer row** changes the insert day of nothing: the older day wins.

## 6. Refused

- A month from the middle, a kind bound to a time, "only where it was seen", storing poorer, marked events poorer, undo of an import (1,500 lines, no use known).
- A pause of collect, steps with a proof of the lock, a room check before a delete.
- A signature of the folder, graph files, DuckDB views (the rules a second time, 367 lines). (The owner.)
- Asking stored events again for their text (1,400 lines). (The owner.)
- Foreign Parquet: 646 lines guarded one fault of the engine.

## 7. Moved and written again

**Moved, read again:** from `ops/prune.rs` the statement of what survives and the replace of a month; `ops/prune/{kept,statistics}.rs` as far as 3.3 needs them; `jobs/io/{text,time,place}.rs`, `export/{readme,rows}.rs` in part, `import/{dump,registry,report}.rs`; the plan and the typed name of the commands.
**Written again:** cleaning (from about 5,950 lines to about 900), `keep.rs`, `export/mod.rs`, `import/{mod,folder,manifest,admit}.rs`, `folder.rs`.
**Left:** `ops/prune/{author,import,keys,kinds,level,marked,past,present,provenance,room}.rs`, `export/{graph,removed,requests,cut,stats}.rs`, `import/{parquet,rejects,table}.rs`, `refetch.rs`.

## 8. Items

- Rule and floor: 3.1, 3.2, 3.3, 3.9, 3.10, 3.11
- By name: 3.7. Numbers: 3.4
- Gone: 3.5, 3.6, 3.8, 3.39
- Export: 2.46, 3.34, 3.35
- Import: 2.45, 3.36, 3.37, 3.38

## 9. Faults that must stay impossible

#1493, #1513 a known id without its body after a removal · #3052 seven ways in which a removed row came back · #3094 a full disk that cannot be freed · #3109 a delete that did nothing · #2178 rows of a relay's losses that stay · #2560 a manifest over a folder with half a month · #2604, #2598 a cut or poor import block · #2736 an import that stops the finding of relays · #2744 numbers of removed months lost. All rows: `faults-W1.tsv`.

## 10. Order of work

**Skeleton:** the rule and its door, no command. **Wave 1, one contribution:** all of this page, beside backup (same author). **Two readers** for the cleaning; one for export and import.
Tests: what survives, the plan of `keep`, as values; `kit::stops` over the list of cleaning, export and import, with live beside it; the two holes in each order (T2); the search for the bytes of a removed person; a floor on a disk image that is full; export, import into an empty installation, export again.

## 11. Done when (wave 2)

- On the copied month: a removal of the month and of one large author in the old and the new product leave the same rows of `events` and `sightings`, and the same survivors.
- T2 holds, or its fallback stands in one module.
- Two exports, before and after the round trip, are equal, less relay numbers and the first folder's `src`.
- Lines of cleaning, export and import: under half of the old ones.
- A reader names the need of each mechanism.
