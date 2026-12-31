# Subject 1: the skeleton

The first path, whole, and with it all that the other subjects share. One author writes it in one go. Nothing else begins before it stands. Four pages:
- this one: what, settings, moved files, order, gate;
- `subject-1-writer.md`: how a row is written, removed and followed;
- `subject-1-shared.md`: each shared thing, its place, its one line;
- `subject-1-trials.md`: the trials of storing. Their forms are taken as true; each can change one module only.

## 1. What a person has when it is done

A person names twenty relays, starts one compose file and has an archive that fills itself. New events are readable within seconds, old ones come page by page. For each event the record says which relay had it and when. For each relay it says which time was really read. The program can be killed, or the power can go, at any moment: it goes on alone and never claims what it does not have. One page in the browser and the same sheet in the terminal show the events by day and kind. `status` says how it is going, in facts.

## 2. Promises

1. (promise) An event that a relay gave is in the record once, with each relay that gave it.
2. (promise) A sighting never names an event that is not stored. Time is never claimed as read when an event of it is missing. This holds after a stop at any step, a kill and a power cut.
3. (promise) After a kill nothing needs a person. What was cut is asked again.
4. (promise) What a removal rule names does not enter any more, by any way.
5. (promise) Live never waits for history or for a job.
6. (promise) An event with a wrong id or signature is not stored.
7. (promise) A follower of new events misses none. It can meet one twice after a kill.
8. (promise) A failed write of the disk ends the program with a clear text, and it does not start before a person looked.
9. (feature) "Events by day and kind", on a page and in the terminal, with the same numbers.
10. (feature) `status` as a list of facts: name, value, since, judgement, reason, repair.

## 3. The form

### 3.1 The writer

The whole form is in `subject-1-writer.md`: tables of both engines, the one door, the steps for live, history, census and import, the sync, the open number, the four forms of a stop, the rule of removals with its two holes, what followers read, what was refused. It is one module, `store/src/write/`.

### 3.2 What doctor says

| Fact | Red when |
|---|---|
| sightings whose event is missing | any |
| events with no sighting, of numbers that are gone | more than the sum of `written.unsure` |
| open numbers | never red; "look" when a number is older than 10 minutes, with its writer and what repairs it |
| a session that claims time with a cut second or a page with no end | any |
| rows below the floor that no exception names | any, after the removal is `clean` |
| disk | `disk_error` stands |

Ten minutes after a start that follows a hard stop, the batches around the stop are checked whole (N.16).

### 3.3 Settings, users, compose

- **One table of keys** in `core::keys`: name, type, default, limits, roles that read it, what it changes, one sentence. Parser, help, `config check` and the page take it from there. Here: `[collect] relays, since, kinds, default, content_max`, `[resources] memory`.
- `config env` writes one applied copy for all roles, `.env` and the users of ClickHouse. Each service carries the hash of the keys that it reads, so a change starts only these.
- **Users of ClickHouse:** `admin` (schema), `collect`, `census`, `jobs` (maintain, import, cleaning, backup), `reader`, `reader_public`. `collect` and `census`: SELECT and INSERT on the record, SELECT on `system.processes`, WRITE ON FILE and CREATE TEMPORARY TABLE for the proof; no right to delete. Limits of threads and memory for each user as in `migrations/limits.rs`. PostgreSQL: owner and `reader`.
- **One file for each engine** makes the tables. The fingerprint is a hash without comments and spaces. Another fingerprint: refused, with both words named. No ledger, no `migrate --plan`. (3.29)
- **PostgreSQL** (N.25): `synchronous_commit = off` for `told`, state rows and heartbeats. On for numbers, claims, rules.
- **Compose:** `clickhouse`, `postgres`, `migrate`, `collect`, `maintain`, `serve`, `reader`, on 127.0.0.1.
- **The question:** the frame of `3102-form` and `counted`, one count table, one question, no bridges. `maintain` counts closed days.

## 4. Moved and written again

**Moved as they are** (read, without callers that are gone): `core/{event,verify,url,kinds,time,permit,sign,nip19,session}.rs`; `net/{addr,dial,ssl,stream,msg,walk,auth}.rs`, `net::proof` of #3127; `store/{client,engines,calendar,disk}.rs`, `store/sql/cell.rs`, `store/pg/lock.rs`, `store/migrations/{fingerprint,schema,limits,secret,access}.rs`; the caller thread of `store/disk_sync.rs` (without `Ended`, `Rows`, `doubt`); `store/locator.rs`; `store/lookup/{page,event}.rs` as far as the one page needs; `counted.rs` and `jobs/count.rs` of `3102-count` without bridges; `crates/replay`; `tests/load/power-cut`; `bigbrotr/deploy/clickhouse/*`, `release.yaml` as a base; the design system.

**Written again, by somebody who has read them:** `store/{writer,chain,coordination}.rs`, `writer/{live,lane,cold,import,census,copies,chain_id,stopped,samples,transitions}.rs`, `pg/rows/{open_epoch,batch,seen}.rs`, `dedupe/*`; `bigbrotr/collect/{admit,rows,stages,history,flow,mod}.rs` (now crate `collect`); `config/{mod,keys}.rs`; `status`; the parts of `store/ops/doctor.rs` above.

**Left:** `writer/doubt.rs`, `pg/rows/{epoch_journal,live_journal,collect_fence,collect_stop,repeats,richer,migration_announce,part_snapshot,invariant_day}.rs`, `collect/{refetch,removals}.rs`, `migrations/rewrite.rs`, provenance off everywhere.

## 5. Items

- Lanes and steps: 2.1, 2.2, 2.3, 2.4, 2.5, 2.10, 2.11, N.23, N.25
- Disk: 2.6, 2.7. Late rows: 2.8. Copies: 2.9
- Memory and known: 2.13, 2.14, 2.15, 2.16
- Tables: 2.12, 2.24, 2.25, 2.26, 2.33, 2.34, 2.35, 2.47, 2.52, 3.29, 3.30
- Rule of removals: 2.44

(2.25: the levels skip, lean, full; subject 2 finishes the choice by kind. 2.44: the rule and its check here; the cleaning is subject 8.)

## 6. Faults that must stay impossible

#1405, #2027 (events with no relay after a kill, doctor red for good) · #1494, #1912 (rows that land up to 47.5 s after a kill) · #1500, #1511, #1890 (a writer that lost its lock) · #1493, #1513, #3052 (a removed row comes back, or a known id without its body) · #2403 (a follower passes a row that comes later) · #1580, #1571 (a closed day gets a row) · #3104 (time asleep claimed as read) · #1310, #1601 (a claim that passes an earlier one) · #1406 (more than 100 months in one insert) · #2748, #2936 (live waits) · #2154 (a column that is always 0) · #1779 (a session half written) · #2604 (a cut import block without locators). All rows: `faults-W1.tsv`.

## 7. Order of work

**Skeleton, one contribution.** Schema of all tables of the writer page, `SHARED.md` with each thing in it, `store::write` whole (all lanes, `complete`, rules with their door), collect with live and pages, `maintain` (close a day, count, complete), the question, its page and sheet, `status`, doctor facts, settings, compose, test kit, the script of the made relays. It is run and killed once: the gate below.

Tests of the skeleton: pure (`rule`, `room`, `claim`, `verdict`); one list "a stop in each of the four forms after each step" for every lane, on one pair of databases; one story. **Two readers** who do not see each other for `store::write` and `core::claim`. Each writes the table "four forms of a stop" before reading the code.

**Wave 1.** Nothing of this subject. The trials run beside; T1 is started on the day of the skeleton, because all stands on it.

## 8. Done when: the gate, some hours, on the same day

One script of made relays for the old and the new product: live, pages, one relay that cuts, one that refuses, a stop after each step, a kill, a power cut. In the old one everything is off that the new one does not have; what cannot be off is taken out by table and by statement. The file list `gate/files.txt` is written before the code.

| Measured | Passes |
|---|---|
| pairs (relay, event) of the script against the record | 0 missing, 0 extra; at least as much time claimed as the old one |
| bytes for each stored event (`system.part_log`, `pg_stat_wal`, `pg_stat_io`) | record at most 1.1 times, PostgreSQL at most a tenth |
| CPU for each stored event | at most 1.1 times |
| lines of this path, no tests, no comments | at most two thirds |
| a new reader gets six stops and says what is lost and who repairs it | five of six |

Lost or falsely claimed: repair; the same cause a third time ends it. Right but dearer: the fallback of that module, measure again. Right, as dear, smaller and clear: pass. Then `next-live` starts, and nobody waits for it.
