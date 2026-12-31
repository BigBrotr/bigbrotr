# Subject 2, second part: backup and restore

Belongs to `subject-2.md`. All in `crates/jobs/src/{backup,restore}`.

## 1. What a person has when it is done

Each night the program copies what cannot be asked again to a folder on another disk or to S3. It reads each piece back once, so a copy that is there is good. When a machine dies, one command on a new machine brings the archive back, and collecting starts at once. A month that is damaged is named and left empty, and the relays are asked for it. After a restore nothing is claimed that is not there.

## 2. Promises

1. (promise) What a finished backup holds comes back, in empty engines, on another machine.
2. (promise) A damaged file is found before ClickHouse reads it, and is named. "Restored" is never said over damaged data.
3. (promise) After a restore no time is claimed as read whose events are not there.
4. (promise) What was removed stays away after a restore.
5. (promise) Two installations never touch each other's copies.
6. (promise) A backup does not make live late.
7. (promise) A backup that was cut leaves the last whole one as it is.
8. (feature) A folder or S3. A list. A check of all on demand. An older day by `--at`.

## 3. The form

### 3.1 Where it goes

`BIGBROTR_BACKUP_URL` is `file:///…` or `s3://…`. `config env` writes the access once into the configuration of ClickHouse (a named collection in `config.d`, mode 0600); no command sends it by SQL.

```
<target>/<installation>/pieces/<table>/<month>/<stamp>/          one BACKUP of ClickHouse, full or increment
<target>/<installation>/backups/<stamp>/postgres/<table>.copy.zst
<target>/<installation>/backups/<stamp>/manifest.json            written last: with it the backup exists
```

`<installation>` is the number that `migrate` made. So two installations never meet, and nobody is asked who owns the folder. A folder on the file system of the data is refused (`fsid`). A write that fails for lack of room ends the run with the size that was missing.

### 3.2 What is copied

| Copied | Not copied, made again |
|---|---|
| `events`, `sightings`, `transitions`, `retention`, `sessions`, `samples` | `id_index`, `tags`, `by_time`, `by_author`, `by_arrival`, `search` |
| `relays`, `hosts`, `relay_map`, `config_log`, `kind_lists`, `imports`, `void_time`, `kept_counts`, `headline_log` | all counts of subject 5, `session_span` |
| `rounds`, `checks`, `relay_state_log`, `docs`, `certs`, `ip_info`, `alias_tests`, `rank_runs`, `rank` | |
| all of PostgreSQL but `number`, `disk_error`, state rows of roles | those |

A new table says in the schema file "copied" or "made again" (a word in its comment). A test holds that each table has one.

### 3.3 One run

Lock `backup`, each night at the quiet hour, or `backup run`. The list of pieces keeps the place, so a cut run goes on.

1. **PostgreSQL**, one `REPEATABLE READ` transaction, `COPY` of each table in parts of 4 MiB, zstd.
2. **Claims**: `retention`, `transitions`, `sessions`, `void_time`, the small tables.
3. **Months**, `sightings` then `events` for each month. Before the first statement of a month: `from_n = lowest open number − 1`. It goes into the manifest.
   - *Which months:* the month of now each night. An older one when it has new parts and was quiet for a day, or when its last copy is 7 days old and it has changed.
   - *Full or increment:* `BACKUP TABLE … PARTITION … SETTINGS base_backup = <last piece>`. Full when there is no base, after 30 pieces in a chain, or when the chain is twice as large as the month.
4. **Read back.** Each file of each new piece is read once from the target and compared with size and checksum in the `.backup` file of ClickHouse. A wrong one: the piece is made again, full, once; then the run fails and names it.
5. **The removals again**: the table `removal`, a second time, last. So a rule that came during the run is in the backup.
6. **`manifest.json`**: stamp, version, fingerprints of both schema files, for each piece: table, month, path, base, `from_n`, files, bytes, entries (as `system.backups` says them); for PostgreSQL files: bytes, SHA-256.
7. **Old ones go:** a backup older than 35 days, then each piece that no manifest names, only below the own path. The newest whole backup never goes.

Order: who speaks for others is copied before them. So the copy can hold an event with no relay, and never a sighting or claim that points to nothing copied in this run.

**Speed.** `max_backup_bandwidth` for each statement: the larger of 20 MB/s and what ends the run in 6 hours. (Start value. Without a limit a backup made live 40 to 60 s late.) One statement at a time, workload `jobs`.

The lock `backup` is given back between two months. A cleaning and a merge of an old month take it too, so they wait for one month at most and never change it while it is copied.

### 3.4 Commands

| Command | Does |
|---|---|
| `backup list` | stamps, sizes, last checked, what is missing |
| `backup run` | one run now |
| `backup verify [stamp]` | reads every file of the backup and compares; then `CHECK TABLE` for each part of the own record. Prints the parts that are bad. A read, no change |
| `restore <stamp> [--at <stamp>:<month>] [--dry-run]` | below |

`status` has three facts: age of the last whole backup, its size, the last run that failed and why. "Look" after 2 days, "act" after 7.
`doctor --full` runs the same `CHECK TABLE` (subject 9).

### 3.5 Restore

Only into empty engines. **One state**: a row `restoring` in PostgreSQL. While it stands no role starts, and a restore that was cut begins again: it drops what it made. (What it made is what the schema file names. Engines with a record and no such row are refused.)

1. **Read the manifest.** Same fingerprints, or exit 2 with the version that made it. Size: the backup and 1.1 times its largest month must fit, or exit 2 with both numbers. `--dry-run` ends here. The plan, then the name typed back.
2. **Tables**, the row `restoring`, PostgreSQL files (SHA-256 first).
3. **Small tables and claims first**, so a bad one ends the restore after minutes: these are needed whole. Then the months, newest first. For each piece of its chain: compare every file, then `RESTORE`, then `CHECK TABLE`. One changed byte ended the server in 18 of 48 tries, and `RESTORE` takes damaged data without a word: so the comparison is before it.
4. **A damaged month** stays empty and is named. `--at` takes this month from an older backup.
5. **Load each table anew** (`DETACH`, `ATTACH`). Without it the next delete can do nothing and say "done" (#3109).
6. **Say only what is there.** For each month a row `void_time(month, from_n, last number)`: claims that were made after the month was copied do not count. For an empty month `from_n = 0`. History then asks for these times by itself.
7. **`reconcile`** (subject 2, 3.9), then a new number of the installation. The old copies stay under the old number; the text says so. The first backup after it is full.
8. **Removals:** each rule goes back to `holds`, so its cleaning runs once more and takes out what an older piece brought back.
9. **To be made again:** the pieces for the locators, `id_index` first; all counts into `recount`; `kept_counts` as fills. The flag "index incomplete" stands until the locators are whole; a search then says "not complete" and never "not found".
10. **Publishing goes off** in the settings that come back, with a line that says why. Engine passwords are new ones.
11. The row `restoring` goes. Collect may start; 9 runs beside it.

The text at the end: what came back, which months are empty or older, what was removed after this backup and must be removed again, what is still being made.

An event that came back without a relay is asked again like any other and gets its relay. The sum goes into `written.unsure`.

### 3.6 Refused

- A proof of each piece every 30 days: 248 proofs, none failed, 1,765 lines. (The owner.)
- A forecast of the room at the target: the write says it.
- An owner file and `--take-over`: the number in the path, and a new number after a restore.
- Deleting events with no sighting after a restore: they are true events, and the void row asks for the rest.
- An older copy of a damaged month by itself: seen only with a byte changed by hand; `--at` does it.
- `RESTORE` into a side table to compare: twice the disk.

## 4. Moved and written again

**Moved:** `ops/backup/{target,files,piece,manifest,list}.rs` (S3 client, comparison of files, chain), the COPY part of `ops/backup/mod.rs`, `ops/restore.rs` as far as the plan and the load of a piece.
**Written again:** the run, the choice of months, restore from step 4.
**Left:** `ops/backup/{owner,proof,room,verify}.rs`, `ops/restore/lost.rs`, `pg/rows/{backup_proof,installation}.rs` as they are (the number stays, in two columns).

## 5. Faults that must stay impossible

#2732 "restored" over a changed byte · #2710 two installations on one target · #3109 a delete that does nothing after a restore · #2744 empty counts called complete · #2519, #2553 "not found" after a restore · #2571 a number of a ranking given twice · #2162 the last good backup deleted before the new one is whole · #3067 a failed request ends the program; a failed copy of PostgreSQL that nobody sees.

## 6. Order and proof

Wave 1, one contribution with the copy of staging. **Two readers** for restore; each writes first the table "what was copied when, what is claimed after".

Tests: the choice of months and chains as values; one engine pair of its own: backup, write on, backup, restore, with a stop after each statement of both; one byte changed in each kind of file; a removal between two runs; a clean of an author, then a restore. Story: backup and restore with new passwords.

**Done when** (wave 2): a backup of `next-live` restored on an empty host gives the same ten questions as before, `doctor --full` is good, and a script finds no claimed time without its events; live stays under its usual p95 while a backup runs.
