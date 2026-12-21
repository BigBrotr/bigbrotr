Title: A database where collect never ran starts with the clean-stop mark set, so an installation without collect closes its insert days
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store-schema, store, store-ops

**Goal.** `migrate` sets `collect_stop.clean = true` on a database where collect never ran, in a step after its files, so that an installation without collect closes its insert days and no replay of the files holds the collect key.

**Context.** `docs/spec/statistics.md#clean-stop`, `docs/spec/data.md#postgresql` ("Clean stop"), `#migrations` ("Search path only"), the `DECISIONS.md` row of this title. Today the mark starts false, so installation B of `docs/EXIT.md#v0.4` row 3 never closes a day. No numbered file holds the rule: `backup verify` runs every PostgreSQL file again on the live database (`ops/backup/verify.rs`) and would hold the collect key until its rollback; a collect that starts then exits 1. Six tests of three lanes fail with the new start value (measured on `dev` at 0fa3d16b), so the change is one PR: `migrate::collect_stop_once`; `clean_mark_follows_the_writer` (store); `doctor::day_closure`, `closure_as_census`, `open_days_checked`, `unclean_stop_named` (store-ops).

**Design.** In `crates/store/src/migrations/`, after the files of every run that applies, once `collect_stop` exists: one transaction tries the collect key (`pg_try_advisory_xact_lock`); with the key, the mark false, no `batch` row of collect and no `epoch_journal` row, it sets `clean = true` and writes a new `collect_fence` token. Out of scope: the closure rule (#1577, #1580).

**Acceptance**
- [ ] `migrate::collect_never_ran_sets_the_mark`: a new database has `clean = true` (`migrate::collect_stop_once` states it), and a second `migrate` writes no token; with a `batch` row of collect, an `epoch_journal` row, or a session on the collect lock, `migrate` keeps `false` and the token
- [ ] `doctor::open_days_checked` and `doctor::unclean_stop_named` take the collect lock once before their `batch` rows: `TempDb::writer` takes no lock and clears no mark (`writer_without_the_lock_keeps_the_mark` stays)
- [ ] `doctor::day_closure` (oracle: `docs/spec/statistics.md#day-job`), `doctor::closure_as_census` and `clean_mark_follows_the_writer` state the new start value: the mark is true before the first take; on a new database an `import:1` `batch` row of day *d*, its job `done`, closes *d* at *d* + 1; after a collect writer with no clean end, nothing closes
- [ ] `migrate::writer_before_the_mark_is_fenced` (fault injection): a writer takes the collect lock and loses its session before its first journal row; `migrate` runs; its next take exits fenced with no PostgreSQL request; a new writer's first take clears the mark, and its epoch sealed on *d* keeps *d* open until its `batch` row
- [ ] `migrate::replay_takes_no_lock`: every PostgreSQL file runs in a scratch schema inside one open transaction, as step 3 of `backup verify` runs them: before the rollback that session holds no advisory lock (`pg_locks`), and `collect_lock()` succeeds
