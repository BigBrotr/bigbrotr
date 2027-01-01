<a id="code"></a>
# Code, modules and tests

This file specifies how the repository is built: the roles and processes, the crates and their public interfaces, the dependency rules and their machine checks, errors, logs and metrics, the test strategy from a unit test to the load test, the acceptance checks, the gate and the CI tiers, code size, the dependency policy, the lanes, and the mechanisms that need an independent review. The flow control and the write chain are in [flow.md](flow.md); the data model in [data.md](data.md); Compose and resources in [deploy.md](deploy.md). The release train is in `ROADMAP.md`; what a release must show is in [docs/EXIT.md](../EXIT.md).

Two lessons shape this file. An earlier Rust design had 268,896 lines, 49.5% of them (133,170 lines) for one durability rule (measured); BigBrotr writes the same function with an at-least-once chain of a few hundred lines and records the code size crate by crate at each release close. The crawler of the test corpus held Rust objects across the FFI and reached 27 to 54 GB of resident memory (measured); no test had seen it, because no test ran under load with a memory limit. So the test plan has the load test and the crash drill at the top, not only unit tests, and every release is judged against a source of truth that the product does not write.

<a id="roles"></a>
## Roles and processes

One binary, `bigbrotr`, has four roles that run as separate processes, plus the one-time `migrate` command and the CLI. The word is "role": the same program in another job; a Compose "service" is the container.

| Role | Does | Writes | ClickHouse user | Release |
|---|---|---|---|---|
| `migrate` | applies the numbered migrations of both engines, then exits 0; refuses a schema newer than it knows | schemas, and in PostgreSQL the user `reader` | `admin` | v0.1 |
| `collect` | actor per relay, admission, dedupe, writer and chain, scheduler, governor; the only writer of the live record; NIP-66 signing and the delivery of every own event when enabled (v0.5) | | `collect` | v0.1 |
| `census` | the only executor of the relay life cycle: validation steps 1 to 3, the `open` + `read` check, health, the dormant re-check (v0.3); discovery, the alias test, every check, the write probe (v0.5) | its own tables of [census.md#storage](census.md#storage) (`rounds`, `checks`, `docs`, `certs`, `ip_info`, `alias_tests`, `relay_latest`, the `relays`, `hosts` and `relay_state_log` copies; its own 10 s epochs, same writer module); PostgreSQL `relay`, `candidate`, `host`, `endpoint`, `relay_state_log`, `job` | `census` | v0.3 (minimal loop); v0.5 (complete) |
| `serve` | HTTP API, web interface; later the archive relay; all on the query core | nothing | `reader` for token requests, `reader_public` for anonymous requests | v0.6 |
| `maintain` | compaction, backup, the alert rules with the notify URL and the heartbeat, scrub, the repair after an unclean stop (v0.3); jobs per insert day, rebuilds, coverage tables, `keep` (v0.4); `relay_health_day` in its day job (v0.5, lane `data`, [data.md#census-derived](data.md#census-derived)) | derived tables (SQL inside ClickHouse), backup files, the alert state | `admin` | v0.3 |
| CLI | short commands: status, doctor, relay management, reads, backup, restore, prune, import, keys | PostgreSQL registry (`relay add`, `block`; `relay alias` from v0.4); jobs | `reader` for reads; `admin` for restore, scrub, reconcile, prune, import | v0.1 |

Rules:

- One role per process, one process per container. Each role has its own memory limit; a panic in `serve` does not stop collection; `serve` restarts without touching the sockets. All the hot path (actors, admission, dedupe map, writer, chain, scheduler, governor) stays in `collect`, because the dedupe map and the byte permits cannot cross a process boundary without hiding the bottleneck the governor must see.
- The roles never call each other: no RPC, no internal port, no queue. They talk through PostgreSQL rows; the table below names the writers of each.
- One `collect` per database: `collect` takes a PostgreSQL advisory lock at start and exits with code 1 if another process holds it ([collect.md](collect.md)).
- One executor of relay state: only `census` writes `state` and `health`. `collect` reads the registry and keeps only its socket backoff; it never writes relay state. From v0.3 it writes the outcome of each new connection as a `checks` row through its writer, and the census judges those rows with its own by their time ([census.md#reading](census.md#reading)). The census role runs from v0.3, so no handover between two executors exists.
- The record of events and sightings has one writer module, `store::writer`: no other code inserts into the two tables. Its type `store::Writer` writes everything that comes from outside, and it accepts only `Admitted` ([The Admitted type](#admitted)). `collect` owns the live writer. A bulk import writes in the import job, through the type `ImportWriter` of the same module, only when the governor row shows headroom ([flow.md](flow.md)): a `full` body as `Admitted` too, a `lean` or `meta` row as the source states it ([data.md#import](data.md#import)). <a id="level-copy"></a>The one other insert of the module into `events` is the **level copy** (`crates/store/src/writer/level.rs`, v0.5), the insert of `prune --kinds <list> --to lean|meta` ([data.md#prune](data.md#prune)): for one partition, one `INSERT … SELECT` from `events` into `events` writes each stored row of kind K above the target level that has no copy at that level yet, with the same `ins`, stripped to that level as `store::Writer` strips a new row ([data.md#levels](data.md#levels)). It takes the kind, the level, the partition and the month of `--before` as typed values, never an event and never SQL text, so nothing from outside enters the record through it. The level of marked events is the same copy in a second form ([data.md#marked-level](data.md#marked-level)): the rows of the keys that one `prune_log` action wrote into `prune_keys`, at the lower of their level and the target, with `lowered = 1`; a copy by kind keeps `lowered` as it is stored, and only a lowered row counts as the copy of a lowered row. The prune calls it, as `admin`, after it has checked the room of the partition and proved its lock. The engine permissions enforce the rest: `census` has `INSERT` only on its own tables and the `relays`, `hosts` and `relay_state_log` copies, never on `events`, `sightings`, `sessions` or `transitions`; `collect` has `INSERT` on `checks` and never on `relay_state_log`; the reader users have none.
- The governor runs inside `collect` and writes a governor row to PostgreSQL every 10 s. `maintain` and the import read it before each heavy step and treat a row older than 30 s as "no headroom" ([flow.md](flow.md)).
- `maintain` runs `scrub --sample 100000` (start value) once a week, at the hour for heavy jobs, as one heavy step on the governor's go-ahead. ClickHouse checks its own checksums at each read and each merge, and `backup verify` checks ids and signatures of the backed-up rows, so the scrub adds only a row that our writer stored wrong; its result is the scrub line of the status page, and a wrong row raises `ScrubFailed` ([flow.md#alerts](flow.md#alerts)). A scrub of every row runs only by hand (`bigbrotr scrub`).
- `maintain` evaluates the alert rules every tick from the status rows of every role ([flow.md#alerts](flow.md#alerts)). One code path fills `bigbrotr status`, `/v1/status`, the status page and the notifications to the secret file `notify_url`; it writes the result to `alert_state`. `maintain` also sends the heartbeat to the secret file `heartbeat_url` every 5 minutes while the verdict is not `fail`, so a dead host is seen from outside by the absence of heartbeats.
- An internal error ends the process: `panic = "abort"` in the release build. Compose restarts the role, recovery is the designed one ([flow.md](flow.md)), and the alert fires. A process with a dead chain task and a live socket loop is worse than a restart.

| PostgreSQL row or table | Written by | Read by | For |
|---|---|---|---|
| `relay`, `candidate` | `census` (validation, life cycle); CLI `relay add` (a candidate), `block`, `alias <url> --of <url> \| --none` (v0.4: a user transition with reason `operator`, [data.md#canonical](data.md#canonical)) | `collect`, every 30 s | which relays exist and their state; a change takes effect without a restart |
| `alias_journal` | `census`, in the transaction of a verdict | `census`, at the end of each round | the rows of the alias tests until ClickHouse holds them ([census.md#alias-journal](census.md#alias-journal)) |
| `batch` | `collect`, in the epoch transaction | `collect` at start; status | the live watermark, never ahead of the data |
| `governor` | `collect`, every 10 s | `maintain`, import; `serve`, CLI `status` | engine headroom and the stage summary |
| `job`, `derived` | CLI, `maintain`, `census` (discovery positions) | `maintain`; `serve`; of a locator also `query`, `event` and `prune --id` (`store::locator`) | work to do and the checkpoint of each derived table; a locator whose state is not `ok` makes a miss answer "index incomplete" |
| `own_events`, `own_event_send` | `collect` (NIP-66), `maintain` (NIP-85, v0.10) | `collect` (delivery), `serve` (the relay interface, v0.9) | the events this installation signs, exact bytes, and their delivery; they survive a restart |
| `relay_status` | `collect`, at the 10 s tick for the relays whose values changed; `collect` and `census` for the pause after a refusal ([collect.md#backoff](collect.md#backoff)) | `serve`, CLI `status`, `collect`, `census` | the per-relay status and the shared refusal pause, also with ClickHouse down ([flow.md#status](flow.md#status)) |
| `statement_wait` | each role, every 10 s of a wait | `maintain`, every tick | the alert `ClickHouseBusy` ([flow.md#alerts](flow.md#alerts)) |
| `alert_state` | `maintain`, at each tick the rows that changed | `serve`, CLI `status` | firing and resolved alerts with their severity, the last delivery to `notify_url` and `heartbeat_url` ([flow.md#alerts](flow.md#alerts)) |
| `status_hour` | `maintain`, one row a UTC hour | `maintain`; `serve`, CLI `status` | the charts of the status page ([flow.md#hours](flow.md#hours)) and the growth of the last 7 days ([flow.md#growth](flow.md#growth)) |
| `session_id` sequence | blocks of 1,000 per process | `collect`, `census` | session ids never reused, also after a restore |

| Role | core | net | store | query | census | serve | jobs |
|---|---|---|---|---|---|---|---|
| collect | ● | ● | ● | | | | |
| census | ● | ● | ● | | ● | | |
| serve | ● | ● | | ● | | ● | |
| maintain | ● | | ● | | | | ● |
| migrate, CLI | ● | | ● | ● | | | ● |

What a surface does when something stops:

| Surface | If `collect` is stopped | If ClickHouse is down |
|---|---|---|
| CLI `status`, `doctor` | works, shows the stopped role | partial: "clickhouse unreachable", exit 1 |
| `bigbrotr.toml`, `config check` | works | works without engines |
| CLI reads, read-only SQL | works | down |
| Export | works | down; files already written stay readable |
| HTTP API, web (v0.6) | works, data frozen, `as_of` says how old | `503 store-unavailable` with `Retry-After`; the status page still works |
| Archive relay (v0.9) | works | `CLOSED` with `error:` |
| Alerts and notify | `RoleDown` fires and is sent | the alerts that read PostgreSQL rows still fire and are sent |
| NIP-66 publishing | independent | rounds wait: nothing is published without saved measurements |
| `/metrics`, `/readyz` | the `collect` ones disappear: alert `RoleDown` | `readyz` false |

<a id="maintain-jobs"></a>**The jobs of maintain.** The 10 s tick of `maintain` never waits for a job: at its end it starts at most one due job, in a task of its own, the first due one of this table that may run. The hour for heavy jobs is `[resources] quiet_hour`, 03:00 UTC by default ([config.md#quiet-hour](config.md#quiet-hour)).

| Job (its name in `next` of the status row) | Due | Heavy | Needs `bulk = may_start` to start |
|---|---|---|---|
| `relay_map`: the relay map ([data.md#canonical](data.md#canonical)) | daily | no | no |
| `keep`: the weeks of `by_arrival` and the months of `check_day` that ended before their windows go ([data.md#arrival-window](data.md#arrival-window), [data.md#check-day](data.md#check-day)); then the round that removes the announced month and announces the next one ([config.md#keep](config.md#keep)) | daily | no | no: it asks before it removes a month, but not under a disk guard, which only a removal ends |
| `statistics`: the ended days of the census in `relay_health_day` ([data.md#census-derived](data.md#census-derived)), then one pass of the day job of the statistics tables, with the invariant checks of its days ([statistics.md#day-job](statistics.md#day-job)) | from 00:15 UTC, every 5 min, while a table lacks a closed insert day, `relay_health_day` an ended day, or a headline of the newest day its row, though its tables are done ([statistics.md#headline-log](statistics.md#headline-log)) | yes | yes, or `days` with room for the run ([flow.md#days](flow.md#days)) |
| `rank` (v0.10): the ranking at the last insert day that its tables hold ([statistics.md#rank](statistics.md#rank)); only with `[rank] seeds` | from the hour for heavy jobs, every 5 min, while that day has no run of these seeds; from 00:15 UTC on when they have no run at all, when its keys are gone, or when the bound of the graph changed | yes | yes |
| `nip85` (v0.10): the assertions of the newest converged run ([nip85.md#signing](nip85.md#signing)); only with `[rank.publish]` on | from 00:15 UTC, every 5 min, while that run is not signed and the clock of the host is right | yes | yes |
| `locators`: the whole rebuild of one locator, the first due one of `ids`, `tags`, `by_time`, `by_author` and `by_arrival` ([statistics.md#rebuild](statistics.md#rebuild), "Locators") | at once, while the `state` of a locator in `derived` is not `ok`, or its `job` row `rebuild:<locator>` is `queued` or was left `running` | yes | yes |
| `rebuilds`: every statistics table that needs a rebuild, in one run ([statistics.md#rebuild](statistics.md#rebuild), "When a table is rebuilt") | from 00:15 UTC, every 5 min, while a table needs one and an insert day is closed | yes | yes |
| `monthly`: the due months of the month tables, and the tables of the month end ([statistics.md#monthly](statistics.md#monthly)) | daily; at once while a table has another due month | yes | yes |
| `compaction`: the rewrites on harm, one partition a run, and the part snapshot ([data.md#compaction](data.md#compaction)) | daily; again at the next tick while a partition is left | yes | no: it asks before each rewrite, and writes the snapshot also in a pause |
| `scrub`: a sample of 100,000 rows | weekly | yes | yes |
| `migration` (v0.10): the rewrite of one partition of a heavy migration, the lowest number first ([cli.md#migrate](cli.md#migrate)) | at once, while a `job` row `migrate:clickhouse/<migration>` is `queued` or was left `running`; a minute later while the parts that the last rewrite replaced are on disk | yes | yes |
| `text_index` (v0.9): the build of the text index of the search in the partitions that hold data, one at a time; after a minute of work it ends at the next partition, so another due job has its turn ([config.md#search](config.md#search)) | at once, while the text index is `building` | yes | no: it asks before each partition, and a minute later when it gets none; an hour later when the disk has no room for the partition (1.4 × its size, as a compaction), for the engine holds back such a build with no end |

- Daily: due at the hour for heavy jobs. A job that never ran, or that missed its day, is due at once; a run more than an hour later than the clock, made while the clock of the host was ahead, counts as none. A complete backup by hand after that hour is the backup of the day.
- Weekly: as daily, seven days after the last run.
- One heavy job runs at a time, and one other job beside it. A run holds the job lock `maintain:heavy` or `maintain:light`, so a second `maintain` on the database starts none beside it; it tries again a minute later.
- The last run of a job is in its `job` row `maintain:<job>`, so a restart, or a second `maintain`, repeats no job of that day. A run that was stopped writes no end there: the job is due again at once. Each start is counted beside the last end (`starts`), until a run ends, `maintain` stops clean, or nothing is left of the work, as after a `bigbrotr rebuild`: the count less one is how many times in a row `maintain` was killed in the job, and `DerivedLag` reads it ([flow.md#alerts](flow.md#alerts)).
- A run that fails, or that the disk or the governor cut short, is due again an hour after its end (start value); one that a late live cut short, a minute after it ([flow.md#jobs-wait](flow.md#jobs-wait)). The other jobs go on meanwhile, and so do the alerts.
- A go-ahead that ends does not stop a statement that runs. A job that asks for one before each step waits there (`locators`, before each month), or ends its run (`compaction`). At the history guard every job but `statistics` ends its run, for that one goes on there and needs the place ([flow.md#days](flow.md#days)): the job is due again an hour later, starts when `bulk` is `may_start`, and a rebuild begins again from its first step.
- Every heavy job gives way to a late live between two of its steps: past three times the target of the live lag, until it is back at the target ([flow.md#jobs-wait](flow.md#jobs-wait)).
- A due backup waits for the end of `statistics`, `rank`, `nip85`, `locators`, `rebuilds` or `monthly`, but not without a bound: these can run for minutes or hours, and wait in a run for the go-ahead, `statistics` under the collection guard until space is free. One hour after `quiet_hour`, at once beside one that stands still itself ([flow.md#jobs-wait](flow.md#jobs-wait)), and at once when there was no backup or the last run failed, it starts beside them and waits for its turn: each of the six takes a turn for one step (a month of a locator, a block of a statistics table, a part of the graph of the ranking, a whole signing), and the first that asks for the next turn gets it. So the backup goes between two steps, its statements never run beside theirs, and the job goes on where it was. A step that failed or that waits for the go-ahead holds no turn, and neither does the computation of the ranking, which sends no statement. The verify of the backup waits for the end of the job, as every other heavy job.
- No command is needed for a locator that lacks rows. `locators` rebuilds one locator a run; when the rebuild of one fails, the same run goes on with the next, and the job is due again an hour later. When a damaged part of the record ended it, `maintain` takes that part out at its next tick ([data.md#unclean-stop](data.md#unclean-stop)), and the job is due at once: with the part gone the next try gets further. While `bigbrotr rebuild` holds the lock of that locator, the job tries again a minute later, or an hour later after a failure in the same run. When the engine sets a part aside while a rebuild of that table runs, that rebuild ends with the state `rebuilding`, as its table lacks the rows of the part, and a miss answers "index incomplete" until the rebuild after it has ended (test `repair::a_miss_waits_for_the_queued_rebuild`).
- `statistics`, `rank`, `nip85` and `rebuilds` start only when a read finds work for them, so a check with none writes no `job` row and takes no turn of another job. The jobs of the statistics tables get K, the rows of one slice ([statistics.md#slices](statistics.md#slices)), from the ClickHouse share of the file of maintain.
- `keep` gets the time at which it was due, when a tick starts it less than an hour later: so the round of the next day finds the 24 h of the announcement over, whichever tick starts it.
- An announced `migrate` and a clean stop end the jobs and cancel their statements in the engine ([deploy.md#upgrade](deploy.md#upgrade), step 2). At a clean stop the status row says `stopped` before that cancel, which can take longer than the grace period of the container.

Decided in other files and only linked here: Compose shape and profiles, laptop engines, migrations as a one-time service, health checks, overlay profile names ([deploy.md](deploy.md)); epoch length, read indexes in the chain, the delivery guarantee, behaviour with ClickHouse down, SIGTERM drain ([flow.md](flow.md)).

<a id="workspace"></a>
## The workspace

One Cargo workspace, one binary, nine crates. Each crate is a compilation unit, a review area and the path of one to three work lanes. Each library crate exports its own group of clap subcommands; the binary joins them. Where one crate holds two lanes, one contract issue creates the shared entry point first ([Lanes](#lanes)), so no file is shared between two lanes.

| Crate | Responsibility | Public interface (sketch) | Lane | From | Lines: measured, else estimate |
|---|---|---|---|---|---|
| `core` | types that cross lanes; strict parse and verification of an event; per-kind policy; byte permits; canonical URLs; the refusal class; NIP-19 and coordinates; the relay life cycle rule; the documents that the CLI and HTTP share; signing and the NIP-85 key derivation; the graph, the ranking and the walks (`rank`, v0.10). No network, no disk, not async. | `Event`, `EventId`, `PubKey`, `Kind`, `RelayId(u32)`, `SessionId(u64)`, `RelayUrl`, `Window`, `Class`; `Received`; `parse`; `verify::{admit, stored, signature, Admitted, Reject}`; `session::{Status, UnknownStatus}`; `Method`; `Level`, `KindPolicy`; `kinds::{LINES, ENCRYPTED, RESTRICTED}`; `permit::{Pool, Permit, Credit}`; `url::canonical`; `refusal::{Refusal, Pause}`; `nip19::{decode, Input, Coordinate}`; `relay_state`; `doc::{StatusDoc, EventDoc, SightingsDoc, RelaysDoc, RelayDoc, …}`; `sign::{Signer, derive_service_key}`; `rank::{Graph::from_pairs, power, scale, walks}` | core | v0.1 | 3,674 (measured; old estimate 2,550) |
| `net` | everything that talks to a relay: dial guard, one actor per relay, the per-address table, message codec, live, REQ walk, NIP-77 client, validation steps 1 to 3, SOCKS5, AUTH, sending signed events, the `User-Agent` | `dial::Guard`; `addr::Table`; `actor::{spawn(relay, url, Limits, Pool, Sink) -> Handle, Handle, Report, SessionEnd, Sink}`; `msg::{RelayMsg, ClientMsg}`; `walk::Walk`; `neg::Client`; `neg::ServerSet`; `validate`; `publish(url, bytes, auth) -> Ack` (one retry after AUTH; `Ack` keeps both answers) | net | v0.1 | 7,472 (measured; old estimate 3,800) |
| `store` | ClickHouse and PostgreSQL for the record and its safety: migrations, the writer and the chain, the dedupe map and its fallback read, the governor, `doctor`, `scrub`, `reconcile`; the registry rows; backup with its manifest, `backup verify`, restore; `prune`; compaction; the repair after an unclean stop; the reader users and the `bb.*` views (migrations); the key reads behind `event` and `relay` (the `bb.*` lookup views); `bigbrotr sql`; the census writer; the test kit | `Store::connect`; `Coordination::connect` (PostgreSQL alone: the status rows); `StoreCmd`; `writer::{Writer, Epoch, Transition, SessionRow}`; `chain::run`; `dedupe::{Map, Seen, KnownId}`; `governor::{run, decide, Signals, State}`; `ops::{OpsCmd, backup, restore, compact, prune, doctor, scrub}` (lane store-ops); `migrations`, `schema`, `pg::rows` (lane store-schema); `lookup::{event, sightings, presence, relay, relays, checks, sessions, docs, relay_counts, address_counts}`; `locator::Look` and `Coordination::look` (whether a miss in a locator proves that the record lacks the event); `coverage` (what the scheduler of collect knows of `sessions`: `Coverage`, read once and then fed by the chain; and `denominators`); `census_reads` (the reads of the census and of `relay add`: | store, store-schema, store-ops | v0.1 | 16,194 (measured; old estimate 7,900) |
| `query` | the query core for the CLI, the API, the web and the relay: read paths, budgets, cursors, presence and denominators, the statistics questions mapped to their tables, the cut and `as_of`, the arrival walk, the resolver of the web box; the status document (from v0.6, one builder for `bigbrotr status` and `/v1/status`) and the configuration document; NIP-50 later | `Query::{meta, event, event_scan, events, count, sightings, coverage, relay, relays, checks, sessions, docs, relay_counts, author, stats, rank, status, config, resolve}` (`status` takes a `Coordination` and `config` the loaded values: neither needs a `Query`, so both answer with ClickHouse down); `Filter`, `Budget`, `Page`, `Cursor` | serve | v0.4 | 6,100 (old estimate 2,600) |
| `jobs` | what is counted from the record under the governor: the statistics of each insert day, rebuilds, the graph of the follows and its ranking, the assertions of NIP-85 | `stats` (SQL files); `graph` (the ranking run, v0.10); `nip85` (the own events of a run, v0.10) | data | v0.4 | 8,900 (old estimate 3,800) |
| `serve` | the read surfaces: HTTP with OpenAPI, web pages, access modes, tokens, the signed cookie, quotas; later the archive relay | `ServeCmd`; `http`; `web`; `access`; `relay` (with own events); `rank_from` (the walk graph of the run, at most 2 requests at once) | serve, web | v0.6 | 6,550 (old estimate 2,800), plus web 4,450 |
| `census` | the life cycle loop and validation (v0.3); discovery, the alias test, checks, write probe (v0.5); it calls `net::validate` for steps 1 to 3 | `CensusCmd`; `cycle::run`; `monitor::Check` | census | v0.3 | 6,300 (old estimate 2,700) |
| `replay` | fake relays on real sockets, with hostile modes and a served log, for tests and the load test; never in the binary or the image | `bigbrotr-replay` CLI with `loadtest`; `Server::spawn(Config) -> Handle`; `Hostile`; `ServedLog`; `Stall`, a proxy that holds a large request to an engine; `outage::Outage`, a proxy before a PostgreSQL that goes away | measure | v0.1 | 8,232 (measured; old estimate 400, a server alone) |
| `bigbrotr` | the binary and its library: CLI, `init`, reading of `bigbrotr.toml`, the text renderers of the documents, status (its builder moves to `query` at v0.6) and the alert rules, the `maintain` loop, keys; in `src/collect/` the `collect` role that joins net and store, the admission stage, the scheduler | `config::{Config, Derived}`; `init`; `render`; `status`; `alerts`; `maintain`; `key`; `collect::{run, admit, scheduler}`; `main.rs` | app and deploy; `src/collect/` in lane collect | v0.1 | 12,039 (measured; old estimate 4,200) |

A crate that exists has its product lines measured at `ab924532` (2026-12-19: after the cleanup #1672, before #1670 and #1671), as the v0.1 Close report counted them (#528): a code line is a non-blank line that does not start with `//`; product lines are the lines of each `.rs` file under `crates/<crate>/src/`, and of `build.rs`, up to the file's first `#[cfg(test)]` that opens an inline `mod … {`; test lines are the rest of those files, every `tests.rs`, every file under a `src/**/tests/` folder and every file under `crates/<crate>/tests/`; the fuzz projects, `gates/`, migrations and SQL are not counted. A crate not built yet has its old estimate × 2.34, the factor of [What each release adds in code](#per-release); the web pages keep the estimate of [web.md](web.md), since no web line is measured yet. The rows sum to about 67,250 lines without `replay` (never in the binary) and without the web; the product at v0.10 is about 76,950 lines of Rust, the last column of [What each release adds in code](#per-release), which also holds what later stages add to `core`, `net`, `store` and `bigbrotr` (about 9,700, not split by crate); uncertainty × 1.5 (estimate). Job SQL under `crates/jobs/sql/` (the analytics tables of v0.8 included) and migrations are not counted.

<a id="per-release"></a>
### What each release adds in code

| Release | Crates and modules added | Product lines added (measured, else estimate) | Product lines with the stage built (estimate) |
|---|---|---|---|
| v0.1 + v0.2 | `core` (parse, verify, levels, permits, URL rules, refusal class), `net` (dial, actor, live, REQ walk, NIP-77 client with `remote_ids`, per-address table), `store` (writer, chain, dedupe map, governor, doctor, scrub, reconcile), `bigbrotr` (CLI skeleton, config, status; `collect`, admission, scheduler with the spot checks, the `restricted` set and the live pause rule), `replay` | 26,705 (measured; old estimate 11,400) | 26,705 |
| v0.3 keep | `core::{nip19, relay_state, doc}` (the v0.3 documents); `net::validate`; `store::{ops::{backup, prune, compact}, lookup, sql, canon}`, the registry rows, the relay map (the identity map until aliases exist), the repair after an unclean stop, the locator rebuild, the reader user and the base views; `census` (the minimal loop with the canary); `bigbrotr::{init, render, alerts, maintain, key}` (`key`: the identity key file that `init` makes; `status` with the verdict and the setup gaps), collect's `checks` rows, the live-first socket rule, the commands `event`, `relay show` (with `--checks`), `relay list`, `sql`, `backup`, `backup verify`, `restore`, `prune --before` | 19,250 (12,674 merged; old estimate 5,700) | 45,950 |
| v0.4 read | `query` (all but search, with `as_of` and the coverage of each document); `jobs` (job per insert day, statistics and coverage tables with their failed windows, rebuilds, import, export, `keep`); the `by_arrival` locator; `core::doc` (the v0.4 documents); the commands `author`, `coverage`, `stats` (all but `delay`), `query`, `export`, `import`, `relay alias` | 12,300 (old estimate 5,250) | 58,250 |
| v0.6 surfaces | `serve` (HTTP, OpenAPI, access, tokens, cookie, quotas); the web pages (3,700 lines of Rust and templates, counted apart); the `reader_public` migration | 4,200 (old estimate 1,800) | 69,800 |
| v0.7 stable | no new module: the checks of the formats, and the reviews | 0 | 69,800 |
| v0.8 analytics | the five analytics questions in `query` and their documents; the monthly runner of the four month tables and the `absence_pairs` step in `jobs`; the check of deleted targets in `collect`; the tables themselves are job SQL (not counted); web pages counted apart (350) | 1,150 (old estimate 500) | 70,950 |
| v0.9 protocols | `net::neg::ServerSet` with its caps; `serve::relay` with own events in its answers; `query::search` with analyzer v1 | 2,350 (old estimate 1,000) | 73,300 |
| v0.10 graph | `core::rank` (the graph from node-number pairs, power iteration with fixed-order sums, the scale, the walks with SplitMix64: 1,050); `core::sign::derive_service_key` (HKDF on `sha2`: 200); `jobs::graph` (the run, the memory bound, `rank_runs` and `rank`: 600); `jobs::nip85` (tags, the change check, signing, deletions, the kind 0: 700); `serve` rank from one key (350); `query` rank, counts, follows gained and lost, reach and zaps documents (600); `key new nip85` (100); `follow_span`, `mutes`, `author_counts`, `zap_month` are job SQL (not counted); web counted apart (300) | 3,650 (old estimate 1,550) | 76,950 |

v0.3, the first stage that installs, has no query core, no HTTP server and no web code: its reads are the `bb.*` lookup views (`event`, `relay`) and SQL. That keeps the read surfaces out of the stage that builds the physical layout: 19,250 lines added (estimate). Job SQL is not counted, so the statistics tables that moved to v0.4 (`follows`, `relay_list`, `author_relay`) move no Rust line.

The v0.1 + v0.2 row is measured at `ab924532` by the method of [The workspace](#workspace): every product line without `replay` but the 12,674 that the merged PRs of v0.3 issues added (net); v0.2 counts as built, since 201 of the 219 code issues of v0.1 and v0.2 are closed and the open ones include the cleanups #1670 and #1671, which remove lines. A stage not built yet has its old estimate × 2.34: the measured v0.1 + v0.2 lines over their old estimate (26,705 / 11,400), the same modules on both sides. The median of product / old estimate over `core`, `net`, `store` and `bigbrotr` (2.0) is not the factor: an old crate row holds the work of v0.3 to v0.10 as well, while the tree holds part of v0.3, and 2.0 × 5,700 is below the 12,674 lines that v0.3 has merged already. v0.3 is in progress: its merged lines plus the factor on the share of its old estimate whose code issues are open (45 of 91; a code issue has a product lane and is no Hardening, Close, Study, owner or `later` issue). The v0.10 module numbers are the old ones × 2.34; the web pages keep their old estimates.

```text
Cargo.toml, Cargo.lock                            lock deps
rust-toolchain.toml, .cargo/                      the core (tools/profile): the owner's
crates/{core,net,store,query,serve,census,jobs,replay,bigbrotr}/
crates/{core,net}/fuzz/                           cargo-fuzz projects, outside the workspace
crates/<crate>/schemas/                           committed JSON Schemas of the documents whose type the crate defines
crates/jobs/sql/                                  job SQL, one file per table and step
crates/store/sql/, crates/query/sql/              the SQL of the denominators, of the outbox check and of the months of the coverage: reads for a document
migrations/clickhouse/, migrations/postgres/      lane store-schema; SCHEMA.md generated and committed
deploy/                                           Compose pieces per role; optional observe and proxy profiles; build-image (the image of a release from this source)
config/                                           example bigbrotr.toml, kinds.tsv, seeds.txt, cdn-ranges.txt, tracer-relays.txt
tests/load/, tests/acceptance/                    load test (run), crash drill (crash-drill), power-cut test (power-cut/run); the acceptance scripts, one for each question, and the oracles
gates/                                            studies that inform the layout before the v1.0 freeze (gates/density/run); the seed and CDN range builder (gates/seeds/); the project tool of the test corpus (gates/corpus/)
compose.yaml                                      the development engines of the tests and the gate
docs/                                             spec/, ARCHITECTURE.md, CODEMAP.md; guide/ (the user pages of the project site), blog/ (its posts, from the first one on)
tools/                                            gate, hooks/pre-push, longrun, status, merge-train, promote, next, profile, signs, publish-issues
```

<a id="corpus-tool"></a>
**The project tool of the test corpus.** `gates/corpus/` (lane `gates`) turns parts of the test corpus ([README.md#vocabulary](README.md#vocabulary)) into files of signed events, so that a test can run `import` at size, and it builds the fixtures that come from the test corpus (the families file of the acceptance tests, [../EXIT.md](../EXIT.md)). It is outside the binary, the image and the user documentation. A part of it is built when a test needs it.

```rust
// crates/bigbrotr/src/main.rs: parse, dispatch, map errors to exit codes
#[derive(clap::Parser)]
enum Cli {
    Collect(CollectArgs), Maintain(MaintainArgs),
    #[command(flatten)] Store(bigbrotr_store::StoreCmd),     // migrate, doctor, scrub, reconcile, backup, restore, prune, sql
    #[command(flatten)] Census(bigbrotr_census::CensusCmd),  // v0.3
    #[command(flatten)] Serve(bigbrotr_serve::ServeCmd),     // v0.6
    Init(InitArgs), Config(ConfigArgs), Status(StatusArgs), Event(EventArgs), Key(KeyArgs),
    Relay(RelayArgs),   // list, show (--checks, --sessions), add, block, probe; alias v0.4; check v0.5
}
```

A new lane touches the binary in one place (its flatten line) and Compose in one line.

<a id="dependency-rules"></a>
## Dependency rules

Seven rules. The test `crates/bigbrotr/tests/layers.rs` checks each one as the table after the list says, but for the part inside `jobs`, which the test of that crate checks. A rule that only a reviewer checks breaks sooner or later.

1. Edges go only downward: binary → roles → read → I/O → types. A crate may skip layers downward, never go up.
2. `net` and `store` never depend on each other. Only `bigbrotr::collect` joins them. A `net` test needs no database; a `store` test opens no socket.
3. `core` does no I/O and is not async: no tokio, no network, no files. Everything in it is tested with in-memory data and fuzzed.
4. Role crates (`census`, `serve`, `jobs`) do not depend on each other. They meet only through PostgreSQL rows.
5. Only the module `store::writer` inserts into `events` and `sightings`: `store::Writer`, and the level copy of `prune --to` and of the marked events ([Roles and processes](#roles)). The check is also in the engine permissions.
6. `replay` does not use the `net` codec: a bug on both sides of a connection would be invisible.
7. Only `store`, `query` and `jobs` depend on an engine client crate (`clickhouse`, `tokio-postgres`). The other crates use two doors: `Writer::commit(Epoch)` and `Query` (with `store::lookup` and `store::sql` for the v0.3 reads). `status` reads the coordination rows through `store::Coordination`, which connects to PostgreSQL alone, so it works with ClickHouse down ([flow.md#status](flow.md#status)). `jobs` sends its ClickHouse statements only through the bulk door, `Store::job_query` and, for the bytes of a file, `Store::job_insert`, never through a client of its own ([flow.md#jobs-limits](flow.md#jobs-limits)). Analytics SQL lives in files under `crates/jobs/sql/`, never inline in Rust. Three files are reads for a document and no work of a job, so each is sent with the limits of its request and no wait for the go-ahead: `denominators.sql` in `crates/store/sql/`, sent by `coverage::denominators`, and `outbox.sql` (one author) and `months.sql` (the words of a month) in `crates/query/sql/`. No Rust trait abstracts the engine: one implementation behind a trait costs and proves nothing. An engine change stays inside three crates, the migrations and the `bb.*` views.

| Rule | What the machine checks now | Test |
|---|---|---|
| 1, 2, 4, 6 | every edge between workspace crates is in the hand-written table `ALLOWED`; a crate without a row fails | `crate_edges_point_down` |
| 3 | `core` has no normal dependency on an I/O or async crate (`IO_CRATES`), and no code line under `crates/core/src` names `std::fs`, `std::net`, `std::process`, `tokio::`, `async fn`, `.await` or a socket or file type | `core_does_no_io` |
| 5 | no file under `crates/*/src` or `crates/*/sql`, other than `crates/store/src/writer.rs` or `crates/store/src/writer/`, holds `INSERT INTO events`, `INSERT INTO sightings` (with or without `bigbrotr.`, any spacing or case) or a `.insert(…("events"))` call of the `clickhouse` crate; the engine grants are the second check ([data.md](data.md)) | `only_the_writer_inserts_events_and_sightings` |
| 3, fuzzed | each public parser of `core` (a `pub fn` with a `&str` or `&[u8]` parameter that returns a `Result` or an `Option`) has a row in the hand-written table `FUZZED`, each row names a parser that exists, and its target under `crates/core/fuzz/fuzz_targets/` calls it in a code line ([Fuzzing](#fuzz)) | `core_parsers_are_fuzzed` |
| 7, engine part | only `store`, `query` and `jobs` depend on an engine client crate | `only_three_crates_know_the_engines` |
| 7, the bulk door | no code line under `crates/jobs/src` names `clickhouse::Client` or takes the client of a store (`Store::clickhouse`) | `jobs_only_through_the_door` (`crates/jobs/tests/layers.rs`) |
| 7, analytics SQL | no code line under `crates/jobs/src` holds the words `GROUP BY`, which only an SQL string has; the tests of `jobs` compute their expected rows with SQL of their own | `no_inline_group_by_in_jobs` (`crates/jobs/tests/layers.rs`) |
| 3 and 5, the scanners | a temporary tree with clean files passes, and the same tree with a planted `std::fs` in `core`, an `INSERT INTO sightings` in a `.sql` file, a `.insert::<Row>("bigbrotr.events")` call, a parser of `core` with no row in `FUZZED` and a target that names its parser only in a comment fails with exactly those findings | `scanners_find_planted_violations` |

A part with no machine check:

- Rule 7, "no Rust trait abstracts the engine": a design rule for review; no machine checks it.

The tests read `cargo metadata` and the source files, and compare them with hand-written tables, the source of truth, not the manifests and sources they check. A new crate, edge or writer file changes the tables under the `plan` lock.

```rust
// crates/bigbrotr/tests/layers.rs (abridged)
// Property: every crate has a row in ALLOWED and every edge between workspace crates is in it;
// only ENGINE_CRATES depend on an engine client. Rules 3 and 5: see the table above.
// Source of truth: these tables, not the manifests.
const ALLOWED: &[(&str, &[&str])] = &[
    ("bigbrotr-core",   &[]),
    ("bigbrotr-net",    &["bigbrotr-core"]),
    ("bigbrotr-pages",  &["bigbrotr-core"]),
    ("bigbrotr-store",  &["bigbrotr-core"]),
    ("bigbrotr-query",  &["bigbrotr-core", "bigbrotr-pages", "bigbrotr-store"]),
    ("bigbrotr-census", &["bigbrotr-core", "bigbrotr-net", "bigbrotr-store"]),
    ("bigbrotr-jobs",   &["bigbrotr-core", "bigbrotr-store"]),
    ("bigbrotr-serve",  &["bigbrotr-core", "bigbrotr-net", "bigbrotr-pages", "bigbrotr-query"]),
    ("bigbrotr-replay", &["bigbrotr-core"]),
    ("bigbrotr",        &["bigbrotr-core", "bigbrotr-net", "bigbrotr-store", "bigbrotr-query",
                          "bigbrotr-census", "bigbrotr-serve", "bigbrotr-jobs"]),
];
const ENGINE_CLIENTS: &[&str] = &["clickhouse", "tokio-postgres", "postgres", "sqlx", "klickhouse"];
const ENGINE_CRATES: &[&str] = &["bigbrotr-store", "bigbrotr-query", "bigbrotr-jobs"];

#[test]
fn crate_edges_point_down() {              // cargo metadata --format-version 1 --no-deps --offline
    for pkg in &packages() {
        let name = pkg["name"].as_str().unwrap();
        let allowed = ALLOWED.iter().find(|(n, _)| *n == name).map(|(_, a)| *a)
            .unwrap_or_else(|| panic!("{name}: a new crate needs a row in ALLOWED"));
        for dep in normal_deps(pkg).iter().filter(|d| d.starts_with("bigbrotr")) {   // dev-dependencies may use testkit or replay
            assert!(allowed.contains(&dep.as_str()), "{name} -> {dep} is not an allowed edge");
        }
    }
}

#[test]
fn only_three_crates_know_the_engines() {
    for pkg in &packages() {
        let name = pkg["name"].as_str().unwrap();
        for dep in normal_deps(pkg) {
            if ENGINE_CLIENTS.contains(&dep.as_str()) {
                assert!(ENGINE_CRATES.contains(&name), "{name} depends on the engine client {dep}");
            }
        }
    }
}
```

```text
$ cargo test -p bigbrotr --test layers
test crate_edges_point_down ... ok
test only_three_crates_know_the_engines ... FAILED
---- only_three_crates_know_the_engines stdout ----
bigbrotr-census depends on the engine client clickhouse
```

The tests run in the full gate. The message names the edge, not only the crate. `ALLOWED` already holds the crates of later releases, so a crate joins the workspace without a table change.

<a id="interfaces"></a>
## Interfaces between crates

Sketches of the signatures that cross a crate boundary: each crate has few doors, and the door between net and store goes through core. The configuration reaches the crates as typed structs (`Derived`), never as TOML.

```rust
// crates/core/src/lib.rs: no I/O, no async; everything here is fuzzed
pub struct EventId(pub [u8; 32]);
pub struct PubKey(pub [u8; 32]);
pub struct Kind(pub u16);
pub struct RelayId(pub u32);                 // never reused, also after a restore
pub struct SessionId(pub u64);
pub struct Event { pub id: EventId, pub pubkey: PubKey, pub created_at: u64, pub kind: Kind,
                   pub tags: Vec<Vec<String>>, pub content: String, pub sig: [u8; 64] }
pub enum Level { Full, Lean, Meta, Skip }    // storage level per kind; stored as meta = 10, lean = 20, full = 30; skip stores nothing
pub struct KindPolicy { /* kinds, ranges, the `encrypted` group, classes -> Level, plus the default */ }
impl KindPolicy { pub fn level(&self, k: Kind) -> Level; }
pub enum Kinds { Kept(Arc<[Kind]>), Skipped(Vec<RangeInclusive<u16>>) }  // what a request asks for
impl Kinds { pub fn history(p: &KindPolicy) -> Self; pub fn note(&self) -> String; pub fn skipped(&self) -> Vec<RangeInclusive<u16>>; }
pub enum Method { Live, Req, Neg, Import }
pub enum Access { Anon, Auth }               // store writes (Method, Auth) as the reserved live_auth, req_auth, neg_auth
pub enum Class { Nip77, Paged, Live }        // how history is asked from a relay (collect.md#class)
pub struct RelayUrl(String);                 // canonical form only: built by url::canonical
pub struct Window { pub t_from: u64, pub t_to: u64 }   // created_at range [t_from, t_to)
/// One message as a relay sent it, with the permit taken for its bytes (core, so verify needs no net type).
pub struct Received { pub relay: RelayId, pub session: SessionId, pub method: Method, pub access: Access,
                      pub raw: bytes::Bytes, pub recv_ms: i64, pub permit: permit::Permit }
pub mod permit {
    pub struct Pool;     // live and history, in bytes; no history grant while the cold total of history is at its quota
    pub struct Permit;   // held from socket read to acknowledged epoch; Drop returns the bytes
    pub struct Credit;   // set by the governor every 10 s
}
/// "The relay refused us": HTTP 401, 402, 403, 429 or 451 on the upgrade, 503 with Retry-After (without it: a failed round),
/// CLOSED rate-limited:, CLOSED blocked: to the live REQ or to the census read, a rate NOTICE.
/// One class for collect and census; it sets a per-host pause and never changes health.
pub mod refusal { pub enum Refusal { Http(u16), ClosedRateLimited, ClosedBlocked, Notice } pub struct Pause { pub until_ms: i64, pub wait_s: u32 } }  // wait_s: refused_wait
/// Every id form a person pastes: hex, note1, nevent1, npub1, nprofile1, naddr1, kind:pubkey:d.
pub mod nip19 { pub enum Input { Event(EventId), Author(PubKey), Address(Coordinate), Hex(EventId) } pub fn decode(s: &str) -> Result<Input, Bad>; }
/// What can be wrong with an installation, as one table, and what of it is news: what was read goes in, nothing is read here.
pub mod fault { pub const FAULTS: &[Fault]; impl Faults { pub fn after(&self, r: &Reading, now_ms: i64) -> (Faults, Vec<Change>); } }
/// The documents of docs/spec/api.md#documents: one Rust type per schema, serde and schemars.
/// The CLI renders text from them; serve writes them as JSON; neither adds a fact.
pub mod doc { pub struct RelayDoc { /* … */ } pub struct StatusDoc { /* … */ } /* one per schema */ }
```

```rust
// crates/net/src/actor.rs: net knows sockets and Nostr messages, never a database
/// What an actor sends to collect: copies, the NIP-77 lists, refusals, and the open and end of each session.
pub enum Report {
    Copy { copy: Admitted, permit: permit::Permit },   // the actor admits each copy (core::verify::admit): the 1% rule
                                  // needs the verdict (collect.md#verification); a copy that fails leaves only its count
                                  // in the session; `admit` borrows the `Received`, so its permit travels beside the copy
    Need { session: SessionId, ids: Vec<EventId> },          // NIP-77: the relay has them, we did not see them there;
                                                             // NIP-77 sends ids only, so no created_at comes with them
    Have { session: SessionId, ids: Vec<(EventId, u64)> },   // NIP-77: we saw them there, the relay no longer has them
    Refused { relay: RelayId, refusal: refusal::Refusal, retry_after_s: Option<u32> },
    Checkpoint { session: SessionId, stretch: Window, saturated: Vec<u64> },  // REQ walk at a spot check step: it
                                  // waits for Handle::check; the check leaves out the ids of the saturated seconds
    Samples { session: SessionId, window: Window, cut: bool, reply: oneshot::Sender<Samples> },  // NIP-77 with
                                  // Shared::samples, after its last
                                  // piece: it waits on `reply`, asks the ids by id, then ends with their result; a reply
                                  // dropped unanswered gives no ids (collect.md#spot-checks)
    Checked { session: SessionId, served: Vec<EventId>, not_served: Vec<EventId>, not_checkable: Vec<EventId> },
                                  // a spot check of Checkpoint or Samples is over: what came of each id asked, before
                                  // the session goes on or ends; none when no request of the check went out
    Dial(Box<Dial>),              // with Shared::evidence: each dial of the live or history socket; a revisit (no live
                                  // place) tried no connection and gives none (collect.md#backoff, the `open` row)
    Answered { relay: RelayId, asked_ms: i64, ms: Option<i64>, answer: FirstAnswer },  // with Shared::evidence: the
                                  // first answer of each live REQ, decided when its frame is read; `ms` from the REQ
                                  // on the monotonic clock (no step of the system clock changes it), None when
                                  // reading stopped in between (census.md#check-result); the 30 s of Silence
                                  // count only the time the socket was read; a socket that ends first gives none
    Delivered(Delivered),         // with Shared::evidence: what one socket part (live, history) received in one bucket;
                                  // each at the bucket end, live also at the end of its socket, history at the end of a
                                  // work item; two of one relay and bucket add up
    SessionOpen(SessionOpen),     // the row at open: relay, method, filter, started (collect.md#sessions)
                                  // `retries`: the refused history session whose window this one asks once more
                                  // after AUTH (collect.md#auth); None for every other session
    Asked { session: SessionId }, // the first request of a history session went out: its row at open goes
                                  // (collect.md#asked)
    SessionEnd(SessionEnd),       // relay, method, access, filter, written window, counts, status (collect.md#sessions);
                                  // a live session or recovery: the gap start its end leaves (collect.md#live)
}
pub type Sink = tokio::sync::mpsc::Sender<Report>;
/// The three samples of a NIP-77 session (collect.md#spot-checks): at most 20 need ids whose body is known, asked up to
/// 3 times; at most 20 have ids and 20 ids held elsewhere for each month of the session, asked once. The first request
/// takes 20 of each list.
pub struct Samples { pub need: Vec<EventId>, pub have: Vec<EventId>, pub elsewhere: Vec<EventId> }
/// collect's evidence for the census (collect.md#backoff; census.md#check-result): the `open`, `read` and `live` rows.
/// `at_ms` and `host_sockets` (`Table::host_sockets`) are read when the dial starts.
pub struct Dial { pub relay: RelayId, pub kind: addr::Kind, pub at_ms: i64, pub host_sockets: usize,
                  pub outcome: Result<Opened, Unopened> }
pub struct Opened { pub peer: SocketAddr, pub family: dial::Family, pub phases: dial::Phases }
pub struct Unopened { pub reason: dial::DialError, pub kept: dial::Kept, pub phases: dial::Phases }
pub enum FirstAnswer { Eose, Event, Closed(String), Auth, Silence }   // AUTH of any subscription; Silence: 30 s
/// Each EVENT (one above the message limit too), EOSE, OK, NEG-MSG and pong at its receive time; never NOTICE,
/// CLOSED or AUTH. `bucket_ms`: the 5-min UTC bucket.
pub struct Delivered { pub relay: RelayId, pub bucket_ms: i64, pub first_ms: i64, pub last_ms: i64,
                       pub events: u64, pub messages: u64 }
/// v0.2; at v0.1 `dial::Limits { max_event_size }` and the constants of the actor. `max_event_size` is what `admit`
/// takes; `dial` takes `message_max`. `invalid_permille`: an integer, so the boundary needs no float rounding
/// (0.01 as f32 is 0.0099999998, and an f32 count is not exact above 16,777,216 copies). `Limits::start(max_event_size)` gives the start values.
pub struct Limits { pub max_event_size: u32, pub live_per_s: u32, pub burst: u32, pub message_max: usize,
                    pub neg_message_max: usize, pub silent_s: u32, pub invalid_permille: u32 }
/// Where an actor takes each new session id: collect takes them from the sequence `session_id`, in blocks.
pub trait Ids: Send + Sync { fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>>; }
/// The dedupe map lookup that collect gives its actors: the fingerprint of the verified signature of a known id
/// (collect.md#verification, step 8); `None` gets the full check. It runs in the check of each copy on the verify pool: RAM only, never a wait.
pub type Fingerprints = Arc<dyn Fn(&EventId) -> Option<[u8; 8]> + Send + Sync>;
/// What the actors of a process share: what `dial` needs, the clock of the table, the session ids, and what `admit`
/// takes: the kind policy, fixed for the life of the process (config.md#reload), and the fingerprints (v0.2).
/// `evidence`: the actor reports `Dial`, `Answered` and `Delivered`
/// (from v0.3); `false`: none of them. The table offers a global pace of new connections over all its addresses
/// (`Table::pace(gap)`: each open at least `gap` after the one before; each role passes the gap of its part of
/// the pace, collect.md#learned-pace, and `Table::opens` counts them); a gap of zero, or a table that no caller paced,
/// has none. The opens that wait for it go in the order of `Table::order(relays)` (collect.md#turns). `auth`: the key that answers a challenge after a refused read (collect.md#auth); `None` sends no `AUTH`.
pub struct Shared<R: dial::Resolve> { pub guard: dial::Guard, pub resolver: Arc<R>, pub table: addr::Table,
                                      pub clock: Arc<dyn addr::Clock>, pub ids: Arc<dyn Ids>, pub limits: Limits,
                                      pub policy: Arc<KindPolicy>, pub fingerprints: Fingerprints,
                                      pub bandwidth: Option<Bandwidth>, pub samples: bool, pub evidence: bool,
                                      pub auth: Option<Arc<Signer>> }
/// One actor per relay: live REQ, then history (NIP-77 or a paged REQ walk) when the scheduler gives it a window.
/// Without a permit it stops reading its socket; a pause longer than the live pause limit ends the live session
/// at the instant reading stopped, and recovery asks the gap again ([collect.md#live](collect.md#live)).
/// NIP-77: the local ids of the window, sorted by (created_at, id); its bytes hold a history permit (flow.md#permits).
pub struct LocalSet(pub Vec<(u64, EventId)>);
/// The result of the probe (collect.md#class), kept by the actor in RAM; a walk lowers `page` to the cut that it measures.
pub struct Probe { pub class: Class, pub auth_required: bool, pub page: u32, pub frame_limit: u32 }
/// `gap_from_ms`: W after a restart; the first live subscription asks the gap from it (collect.md#live).
pub fn spawn(relay: RelayId, url: RelayUrl, gap_from_ms: Option<i64>, shared: Shared<R>, pool: permit::Pool,
             sink: Sink) -> Handle;                                    // `pool` from v0.2
/// Why collect stops an actor. The actor sets the status and the end of each live session; collect changes neither.
/// `Clean`: a clean stop or a migration announcement, the live session ends `ok` (collect.md#live). `Removed`: the relay
/// left the registry, the live session ends `interrupted` (collect.md#relays). With both, every open `req` or `neg`
/// session ends `interrupted`. A dropped `Handle` stops the actor as `Removed`.
pub enum Stop { Clean, Removed }
impl Handle {
    pub fn history(&self, w: Window, class: Class, session: SessionId, local: Option<LocalSet>); // from the scheduler,
                                                                            // with credit; `local` only for class Nip77
    pub fn check(&self, session: SessionId, ids: Vec<EventId>);            // answer to a Checkpoint: each id asked once
                                                                            // by id, permit from the session's reservation
    pub fn probe(&self, ids: Vec<EventId>) -> tokio::sync::oneshot::Receiver<Probe>; // steps 1 to 5; `ids` for step 4
    pub fn fetch(&self, ids: Vec<EventId>, session: SessionId);            // the bodies of a refetch, up to 500 per filter
    pub fn stop(&self, why: Stop);                                          // every open session ends at this instant,
                                                                            // the last one read
    pub fn live(&self, sub: LiveSub);                                       // the governor closes or opens the live
                                                                            // subscription (flow.md#governor)
    pub fn status(&self) -> actor::status::Status;                         // the newest snapshot of the relay: a clone;
                                                                            // day counters of an earlier UTC day read 0
    pub async fn join(self) -> actor::status::Status;                      // the actor ended: its last snapshot
}
```

```rust
// The module store::writer (crates/store/src/writer.rs and writer/): the only code that writes events and sightings
pub struct Epoch { /* rows built only through the methods below; constructors private to store */ }
impl Epoch {
    pub fn push(&mut self, a: Admitted, seen: Seen);                         // a body (when new) at the level of its kind, and its sighting
    pub fn push_stored(&mut self, a: Admitted, ins: u16);                    // a richer body of a stored id with the stored `ins`
                                                                              // (known read; refetch, import), and its sighting
    pub fn push_announced(&mut self, id: dedupe::KnownId, relay: RelayId, access: Access, recv_ms: i64);  // a `neg` sighting,
                                                                              // `neg_auth` after AUTH; `recv_ms` is its `first_seen`
    pub fn push_transition(&mut self, t: Transition);                         // `gone` or `back` (v0.5); `commit` refuses the epoch
                                                                              // without the `ok` final row of its session
    pub fn push_retention(&mut self, r: Retention);                           // the horizon of an audit session, the same rule (v0.5)
    pub fn push_session(&mut self, s: SessionRow);                            // the open row or the final row; a final row that
                                                                              // covers nothing gets `t_from = t_to`
}
impl Writer {
    /// relays -> (events, by_arrival, transitions in parallel) -> (sightings, retention, ids, tags, by_time, by_author in parallel)
    /// -> sessions, each step acknowledged before the next; then one PostgreSQL transaction. Err means nothing was acknowledged: the same epoch can be sent again.
    /// The epoch is borrowed, so a retry sends the same rows without a copy of them.
    pub async fn commit(&mut self, epoch: &Epoch) -> Result<Ack, Error>;
    pub fn cold(&self) -> tokio::sync::watch::Receiver<ColdBytes>;          // of its lane, per relay and in total (flow.md#cold-quota)
}
pub mod dedupe {
    pub enum Seen { New, Known { sig8: Option<[u8; 8]> }, Unsure }  // New: the record holds no body of it (collect.md#known-read);
                                                              // Unsure: a live miss, for which the chain asks the record;
                                                              // sig8 None: loaded from the record, full check first
    pub struct KnownId(/* private */);                        // only the map builds it: the body is stored or in this epoch
}
```

`push_announced` takes a `KnownId`, which only the dedupe map and a read of the record build, for an id whose body is stored or in an open epoch. So a `neg` sighting without a verified body cannot be written: "no sighting before its body" holds by type, like `Admitted`. It takes the access of the session and the receive time of the announcement, not the session id: the sighting row holds its method (`neg` or `neg_auth`) and its `first_seen`, no session, and the writer keeps no session state that would give them.

```rust
// crates/bigbrotr/src/collect/mod.rs: the only point where net and store meet
pub async fn run(cfg: &Derived, store: Store) -> Result<(), Error> {
    let _lock = store.collect_lock().await?;                    // pg_try_advisory_lock; exit 1 when taken
    let pool = permit::Pool::new(cfg.collect.live_bytes, cfg.collect.history_bytes);
    let (tx, rx) = mpsc::channel(cfg.collect.queue);            // bounded; the permits bound the bytes
    let actors = scheduler::start(&store, &cfg.collect, cfg.net.limits(), pool.clone(), tx);  // registry every 30 s, windows, credit
    let governor = Governor::new(/* … */);
    tokio::spawn(store::governor::run(&store, governor, clock));     // every 10 s
    let (rows, items) = store::chain::queues(&writers);         // one queue for each lane: live, bulk
    admit::stage(rx, rows, &cfg.collect.kinds, store.dedupe(), actors);  // filters, dedupe, the open pieces (each copy is Admitted)
    store::chain::run(items, writers, acks, closed).await       // the epochs of each lane in order; `closed`: their ended sessions, to the scheduler
}
```

A sketch, not the signatures: the governor says whether history goes ([flow.md#governor](flow.md#governor)). Each lane seals by a fixed length ([flow.md#epoch-length](flow.md#epoch-length)). The byte permit travels with the copy from the socket to the acknowledged epoch. It is the flow-control mechanism, which is why `Permit` is in `core` ([flow.md](flow.md)).

The read doors. At v0.3 the commands `event`, `relay show` and `relay list` call `store::lookup`, which runs the `bb.*` lookup views as `reader` and fills a `core::doc` type; `bigbrotr sql` calls `store::sql::run`. From v0.4 `query::Query` calls the same `store::lookup` functions for those reads (`event`, `event_scan`, `relay`, `relays`, `checks`, `sessions`) and gives them the limits of the request, which the lookup sends with each statement ([api.md#budget](api.md#budget)); it adds the other read paths, budgets and cursors. The CLI commands then call `Query`. A read is written once.

<a id="admitted"></a>
### The Admitted type

`store::Writer` accepts only `Admitted`, and only `core::verify::admit` can build it. The compiler enforces the rule:

```rust
// crates/core/src/verify.rs
pub struct Admitted { event: Event, raw_len: u32, relay: RelayId, session: SessionId, method: Method, access: Access, recv_ms: i64,
                       check: Check, fingerprint: [u8; 8], level: Level, extra_keys: u32 }  // private fields
pub enum Check { Full, Fingerprint }          // full Schnorr check, or the 8-byte fingerprint of a verified signature
impl Admitted { pub fn event(&self) -> &Event; pub fn relay(&self) -> RelayId; pub fn method(&self) -> Method;
                pub fn fingerprint(&self) -> [u8; 8]; pub fn level(&self) -> Level;
                pub fn extra_keys(&self) -> u32; /* getters only; extra_keys: the unknown keys dropped, each counted as `extra_key` */ }
/// Shape (steps 1 to 4), then a kind at `skip` is `Reject::Skipped` (counted before the other checks, so as
/// unverified), then the canonical size against `max_event_size`, id recomputed (always, also for copies), then: an id
/// for which `fingerprint` returns the fingerprint of this signature is accepted; any other gets a full Schnorr check.
/// The level of the kind is applied after the checks.
pub fn admit(r: &Received, policy: &KindPolicy, max_event_size: u32,
             fingerprint: impl Fn(&EventId) -> Option<[u8; 8]>) -> Result<Admitted, Reject>;
```

The closure is the dedupe map lookup: `core` stays without I/O, and an id the map does not know, or knows without a fingerprint, gets the full check.

- `Admitted` has no public constructor, no `Default`, no `Deserialize`, and no `From<Event>`.
- `Reject` carries the reason from the closed list of [collect.md#verification](collect.md#verification) (`too_large`, `bad_json`, `duplicate_key`, `missing_field`, `bad_field`, `bad_id`, `bad_sig`), plus `Skipped`, which is counted but is not an error. A rejected message leaves no row, only a counter per relay and reason. `out_of_filter` is decided by the admission stage of `bigbrotr::collect`, which knows the session filter.
- BigBrotr verifies with `sha2` and `secp256k1` directly. It uses no verification cache of any library: a cache in a Nostr library passed forged events (RUSTSEC-2026-0224).
- A stored row is checked again by `core` too, with no `Admitted`: `verify::stored(&Event) -> Result<(), Reject>` computes the id again from the fields and runs the full Schnorr check (`BadId` or `BadSig`); `verify::signature(&EventId, &PubKey, &[u8; 64]) -> Result<(), Reject>` runs the Schnorr check of `sig` on a stored id, for a `lean` row, which has no content and so no id to compute again (`BadSig`). `admit` runs the same two steps, so the workspace has one call of the Schnorr check: no crate but `core` verifies with `secp256k1` (`replay` depends on it too, only to sign its fixture events). Their callers: `scrub`, which checks stored rows with both ([cli.md#short-commands](cli.md#short-commands)), and the relay validation of `net::validate`, which checks each `EVENT` of its answer with `verify::stored` and keeps no row of it ([census.md#validation](census.md#validation), step 3); the load-test feed of `replay` also drops a corpus event that `verify::stored` refuses.
- A differential test compares `admit` with the verification of the `nostr` crate, a dev-dependency only, on generated events and pathological cases (JSON escapes, U+2028, large numbers in `created_at`, empty tags, non-normalized Unicode, kind 65,536 and `created_at` −1 refused). The two must agree on every input.
- `admit::size_is_canonical`: the same event sent compact, with extra whitespace and with `\uXXXX` escapes gets one size and one verdict; an event of exactly `max_event_size` canonical bytes passes, and one byte more is `too_large`.

<a id="codemap"></a>
## Where each capability lives

One capability is one module with its name. The table becomes `docs/CODEMAP.md` with the real paths, written by hand, and a test checks that each path exists.

| Capability | Module | Role | Release |
|---|---|---|---|
| Actors, live, REQ walk, NIP-77 client | `net::{actor, live, walk, neg}`, `bigbrotr::collect` | collect | v0.1 live; v0.2 history (paged REQ and NIP-77); v0.3 every relay of the registry, live first under the memory share |
| collect's evidence for the census: one `checks` row per new connection (`collect-v1`) | `bigbrotr::collect`, `store::writer` | collect | v0.3 |
| Dial guard, `User-Agent` | `net::dial` | collect, census | v0.1; `User-Agent` v0.3 |
| Per-address limits, the CDN exemption from the shipped `config/cdn-ranges.txt` | `net::addr` | collect, census | v0.2; the range file v0.3 |
| Refusal class and the shared pause | `core::refusal`, `store::pg` (`relay_status`) | collect, census | v0.2 |
| Class probe: the five steps, the class and the flags of a relay | `net::probe`; `bigbrotr::probe` (`relay check`: every check of the census by `census::by_hand`, the shared budget, the step-4 ids, the write to `relay_status`) | collect, CLI | v0.2 |
| Admission: verification, levels, the `encrypted` group | `core::verify`, `core::KindPolicy`; `net::actor` (runs `core::verify::admit` on each copy); `bigbrotr::collect::admit` (filters, dedupe and the open pieces on the admitted copies) | collect | v0.1; levels v0.2 |
| Dedupe map | `store::dedupe` | collect | v0.2 |
| Write chain, epochs | `store::{writer, chain, pg}` | collect | v0.1; `by_arrival` in the `events` step and the number of an epoch v0.4 |
| Byte permits, governor, per-relay limits | `core::permit`, `store::governor`, `net::actor` | collect | v0.2 |
| Scheduler: windows, fairness, spot checks, the `restricted` set, revisits, audit | `bigbrotr::collect::scheduler` | collect | v0.2; audit v0.5 |
| migrate, doctor, scrub, reconcile | `store::migrations` (migrate), `store::ops` (doctor, scrub, reconcile) | CLI, migrate | v0.1 to v0.2 |
| URL rules, relay identity | `core::url` | collect, CLI, census | v0.1 rules; frozen at `1.0.0` |
| Relay map (`relay_canon`, the `canon` dictionary, the version in the cut), `relay alias` | `store::canon`, `migrations/` | maintain, CLI | v0.3 (the map, identity until aliases exist); v0.4 (`relay alias`, `RelayMapCycle`) |
| Relay registry, candidate validation steps 1 to 3 ([census.md#validation](census.md#validation)) | `net::validate` (the attempt), `store::pg` (the rows), `census::cycle` | census, CLI `relay add` | v0.3 |
| Relay state and health rule (life cycle) | `core::relay_state`, `census::cycle` | census only | v0.3 |
| Backup with its manifest, `backup verify`, restore | `store::ops::backup` | maintain, CLI | v0.3 |
| Compaction, the repair after an unclean stop | `store::ops::compact`, `bigbrotr::maintain` | maintain | v0.3 |
| Status, alert rules, notify URL, heartbeat | `bigbrotr::{status, alerts, maintain}`, `*/metrics.rs`, `deploy/observe/` (optional) | all; maintain evaluates | v0.2 status; v0.3 verdict, setup gaps, alerts |
| Read-only SQL (users, views) | `migrations/`, `store::sql` | ClickHouse, CLI | v0.3 (`reader`); v0.6 (`reader_public`) |
| NIP-19 inputs and coordinates | `core::nip19` | CLI, serve | v0.3 |
| Documents and their text; the committed schemas | `core::doc`, `bigbrotr::render`; `crates/<crate>/schemas/` | CLI, serve | v0.1 (`doctor/1`); v0.3 |
| Key reads of `event` and `relay`, the checks page of a relay | `store::lookup` (over the `bb.*` lookup views) | CLI; `query` from v0.4 | v0.3 |
| Query core: read paths, budgets, presence, denominators, statistics questions, cut, arrival walk, resolver | `query` | CLI, serve | v0.4 |
| Jobs per insert day, coverage tables, rebuilds | `jobs::stats`, `crates/jobs/sql/` | maintain | v0.4 first set; v0.5 second set and removals |
| The bytes of an export; its files, and the lines of an import | `query::export`; `bigbrotr::{export, import}` | CLI | v0.4 |
| Test data from the test corpus: parts of it as files of signed events, the fixtures ([the project tool](#corpus-tool)) | `gates/corpus/` (outside the binary and the image) | tests | when a test needs it |
| Seed list and CDN ranges (`config/seeds.txt`, `config/cdn-ranges.txt`) | `gates/seeds/` (outside the binary: measures the staging instance, fetches the ranges that CDN providers publish) | the project, a refresh PR before each release | v0.3 |
| Discovery, the alias test, checks, write probe | `census::{discover, alias, monitor, probe}` | census | v0.5 |
| Keys, NIP-66 and own events | `core::{sign, nip66}`, `bigbrotr::key`, `collect::publish` | collect, CLI, `init` | v0.3 (the identity key file that `init` makes); v0.5 (signing, the `key` commands, NIP-66) |
| Tor, AUTH | `net::{socks, auth}` | collect, census | v0.5 |
| HTTP API, web, access modes | `serve::{http, web, access}` | serve | v0.6 |
| Archive relay, NIP-50 | `serve::relay`, `net::{msg, neg::ServerSet}`, `query::search` | serve | v0.9 |
| Graph, ranking, NIP-85 | `core::rank`, `jobs::{graph, nip85}`, `serve::rank_from` | maintain, serve | v0.10 |

<a id="errors"></a>
## Errors

Almost everything that goes wrong comes from outside, and it must never become a crash. Three classes, three behaviours:

| Class | Examples | Behaviour | Where it shows |
|---|---|---|---|
| Caused by the relay | wrong signature, `CLOSED`, timeout, message over the limit, broken JSON, a refusal | never an `Err` to the caller: a session state, a gap marker, a counter, a pause | `bigbrotr relay show`, `bb_collect_admitted_total{result="bad_sig"}` |
| Engine, transient | network, timeout, too many parts, ClickHouse down | the epoch is not acknowledged; retry with growing wait; history waits; sockets stop reading | alerts `LiveLagHigh`, `LiveStopped`, `InsertRejected` |
| Fatal | unknown key in the TOML, migration fingerprint changed, invariant broken | log, exit with code 1 (2 for usage, configuration or schema); Compose restarts; the alert fires | `RoleDown`, `doctor` |

```rust
// crates/net/src/error.rs: one hand-written enum per library crate; std only
#[derive(Debug)]
pub enum Error {
    Dial { relay: RelayId, source: std::io::Error },
    Tls { relay: RelayId, reason: TlsReason },
    Closed { relay: RelayId },
}
impl std::fmt::Display for Error { /* relay as a number, never its URL or any byte it sent */ }
impl std::error::Error for Error { fn source(&self) -> Option<&(dyn std::error::Error + 'static)> { /* … */ } }
// a bad signature is not here: it is data about the relay, not a failure of the program
```

- One enum per library crate, explicit variants, no macros, no `thiserror`, no `anyhow`, no `Other(String)`. A caller must tell "retry" from "stop".
- `main` maps errors to exit codes: 0 ok, 1 runtime or engine error, 2 usage, configuration, schema or a request that can never succeed (a too-broad filter), 3 a check found a problem, 4 not found ([cli.md#exit-codes](cli.md#exit-codes)).
- The exit code and the problem document of an error are two methods beside its enum (`store::Error::exit_code`, `store::Error::problem`, the same for `census::Error`), each a `match` with no wildcard arm: a new variant gets its arms in its own crate, and the binary matches no variant to say what went wrong.

<a id="logs"></a>
## Logs

- JSON lines on stderr; compact text on a terminal. A JSON line starts with `ts`, `level` and `msg`, in this order, then `target`, the fields in the order of the event and those of the spans: a person reads the lines in `docker compose logs`, the only place where the lines of a role show under Compose. `level` is in lower case (`error`, `warn`, `info`, `debug`). Spans: `epoch{id}`, `session{id, relay_id, method}`, `job{id}`, `request{id}`.
- Quiet by default. At `info` a role logs its start and its stop, each change of its state (a guard reached, a pause, a wait), each job with its result, the decision of the governor when it changes (`live`, `neg`, `bulk`, `disk`), and one line a minute that counts what the relays did: the sessions started, ended by status, and the live ones interrupted by cause. A minute in which no session started or ended has no such line, and the stop writes the one of the minute that it cuts. What one relay does (a session that starts, ends or is interrupted, a socket that closes) is `debug`: it is the normal life of the network, not a warning ([deploy.md#troubleshooting](deploy.md#troubleshooting)). `warn` is for what a person may act on. Why: on staging collect with 200 relays wrote 44,243 lines in 22 hours, 42% of them the governor line of each 10 s and 24% `live session interrupted` at `warn` (measured, 2026-12-22); at 1,800 relays the bounded log files (5 × 50 MB, [deploy.md#compose-yaml](deploy.md#compose-yaml)) would hold hours, and a real warning would be one line among thousands.
- Logs are for people. No log text is an interface: a script reads `status --json`, `/metrics` and the post to `notify_url`.
- Tests: `logs::line_starts_with_ts_level_msg` (each JSON line of a role and of a command has the three keys first, in order, and a lower-case level), `logs::governor_line_on_change` (60 ticks with one change of `bulk` give two lines at `info`).
- No Nostr bytes in logs: no content, no tags, no relay URL, no NIP-11 field, no `NOTICE` or `CLOSED` text. A relay is its `RelayId`; an event is its id prefix only in debug level. The log helpers accept `RelayId`, ids and counts, not strings from relays. Why: the bytes come from strangers; a log line can carry control characters, terminal escapes, secrets or illegal content.
- The test `logs_hold_no_relay_bytes` runs `collect`, as loud as it goes, against two replay relays with marker strings in the content and the tags of a thousand events, some of them forged, in their URLs, their NIP-11 documents, a `NOTICE` and a `CLOSED`; then one of them goes away. It fails if a marker appears, if a line at `info` names a relay, if the lines grow with the events, or if the counts of the lines of each minute are not those of the rows of `readings` ([security.md](security.md#logs)).
- The HTTP request log has method, route template (never the raw path or the query string: a token in `/login?token=` and the text of the web box are never logged), status, duration, rows read, request id. The client address is logged only at debug level.
- Issues and commits follow the same rule: refer to strangers' data by id or count.

<a id="metrics"></a>
## Metrics

- `prometheus-client` with an explicit registry passed to each crate. No global state; parallel tests do not mix metrics.
- Each crate has its own `metrics.rs` and registers its families itself: no central file that two lanes touch. The prefix of a name is the part of the product that the metric measures, in a word of `status`, never the name of a crate that is no such word: `bb_collect_` (live lag, spot checks, relays without live), `bb_store_` (the chain, the governor, the engine), `bb_net_` (sockets, requests, refusals), `bb_permits_` (the byte permits), `bb_census_` (relays, rounds, the clock), `bb_serve_` (the live tail of the archive relay), `bb_jobs_` (the jobs of maintain: their lag, the alerts, the notify and heartbeat requests, the backups). Every name has one of these prefixes, or is `bb_build` or `bb_verdict`, which are of the whole installation. Why: a name is an interface of dashboards and rules, and a person cannot guess the crate that holds the code, which a move of a file would change. Three metrics say what `status` says, so a Prometheus user needs no rules file for it: the info family `bb_build` with the labels `version` and `commit` (a scrape shows it as `bb_build_info`; the family name itself ends with no kept suffix; the commit is empty in a release, whose version names it), `bb_verdict{state}` (the verdict that `status` gives at each tick of maintain: 1 for the state of now, 0 for the three others; only maintain has the series), and the one alert metric, `bb_jobs_alerts_firing{alert}` (1 while the rule fires), which the generated rules file reads too; `bb_jobs_backup_last_success_timestamp_seconds` is the time of the last good backup. The name rule is the Prometheus naming practice ([naming](https://prometheus.io/docs/practices/naming/)): a metric of a measured quantity, of any type, ends with its base unit: `_seconds` for a duration, `_timestamp_seconds` for the time of an event (Unix seconds), `_bytes`, or `_ratio` for a share from 0 to 1. The time since an event is exported as the time of the event, not as an age ([instrumentation](https://prometheus.io/docs/practices/instrumentation/), "Timestamps, not time since"): an age stops at its last value when its updater hangs and reads 0 after a restart. A lag, the age of the oldest item that waits, is a duration: it is 0 when no item waits, which a timestamp cannot say. A metric of a count (`bb_net_sockets`, `bb_store_wanted_ids`, `bb_store_parts_max`) or of a state 0 or 1 (`bb_census_canary_ok`) has no unit suffix: a counted thing is not a unit, and the name may end with it (`_sockets`, `_rows`). Its HELP line says what it counts, or what 1 means. A counter then ends with `_total`, after its unit if it has one (`bb_net_read_pause_seconds_total`); the client adds it to the registered name. No family name ends with `_total`, `_count`, `_sum`, `_bucket`, `_gcount`, `_gsum`, `_created` or `_info`: OpenMetrics keeps them for the samples of the metric types.
- No per-relay label: with 20,000 relays that is 20,000 series per metric. Per-relay facts are in the status rows and in SQL.
- The metrics reference is generated, never committed: `bigbrotr schema metrics` writes it from the HELP lines, one row per registered metric, also a family with no series yet, with the label names of the family in a column of their own (`Labels`), not inside the help sentence. A scrape leaves out a family with no series (prometheus-client from 0.24.1, as the Go client). A family whose label values come with a measurement has a series only for the values of the last one: `bb_store_parts_max{table}` has one series per table with active parts at the last governor tick, so `/metrics` lists it neither before the first tick nor while no partition has active parts. Each row of the tables of [flow.md#metrics](flow.md#metrics) names one metric with its type (`counter`, `gauge`, `histogram`, `info`) and its unit (`seconds`, `timestamp_seconds`, `bytes`, `ratio`, or `count` or `state` for none). The gate checks what a test can read: that the reference builds, that it has a row for every registered metric, that each has a HELP line, that no family name ends with a kept suffix, that each row of the tables obeys the name rule by its type and unit, and that a row names each registered metric by its exact name, with the type of the registration. What a test cannot read is whether the unit of a row is true: the review of the PR that writes the row checks it, one word per row. A metric that the tables do not name gets its row first: from a PR whose issue cites flow.md#metrics. Any other PR that registers it is a plan change: the implementer opens it as a draft with the line `Spec conflict: docs/spec/flow.md#metrics: <name> has no row`. The release build publishes the reference to the documentation site.
- `/metrics`, `/healthz` and `/readyz` (v0.2 for collect, v0.3 for the other roles) listen on a separate port of each role, on the internal network only. `bigbrotr health <role>` exists from v0.1 ([cli.md#short-commands](cli.md#short-commands)); the Compose health checks that call it are v0.3 ([deploy.md#monitoring](deploy.md#monitoring)). The metric list and the alert rules are in [flow.md](flow.md). Prometheus and the `observe` profile are optional, for graphs; the alerts do not depend on them ([Roles and processes](#roles)).

```rust
// crates/store/src/metrics.rs
pub struct StoreMetrics { pub chain_seconds: Histogram, pub parts_max: Family<TableLabel, Gauge>,
                          pub history_goes: Gauge, pub inserts_rejected_total: Counter }
pub fn register(r: &mut Registry) -> StoreMetrics {
    let r = r.sub_registry_with_prefix("bb_store");
    /* one register() per crate; bigbrotr::status and /metrics read the same registry */
}
```

<a id="migrations"></a>
## SQL and migrations

```text
migrations/
  clickhouse/0001_record.sql   -- the ClickHouse tables; until the tag 1.0.0 a change edits it in place (data.md#fold)
  clickhouse/statistics.sql    -- the tables that maintain counts again; a change edits it in place and empties the changed table alone (data.md#statistics-file)
  clickhouse/views.sql         -- the views and the dictionary; a change edits it in place and keeps every row (data.md#views-file)
  clickhouse/access.sql        -- the users, their rights and limits, which ClickHouse runs at each start; edited in place (data.md#access-file)
  postgres/0001_record.sql     -- the whole PostgreSQL schema; until the tag 1.0.0 a change edits it in place
  <engine>/NNNN_<name>.sql     -- only from the tag 1.0.0: a change is a new file with the next free number (data.md#migrations); forward only
  SCHEMA.md                    -- generated by bigbrotr schema docs and committed (one of the three committed generated kinds)
crates/store/src/migrations/   -- include_str! of a static list; a test checks the list equals the directory
crates/jobs/sql/*.sql          -- job SQL next to the crate that runs it
crates/<crate>/schemas/*.json  -- JSON Schema of each document that has one, committed (the second kind): api.md#documents
```

- One file per engine, `0001_record.sql`, holds the tables. Until the tag `1.0.0` a schema change edits it in place, with every consumer, and adds no other file and no statement for an earlier state (no `ALTER TABLE`, no `DROP`, no `RENAME`); a database with other tables is refused and made new ([data.md#fold](data.md#fold)). `statistics.sql` holds the tables of ClickHouse that maintain can count again, and `migrate` makes one that changed new ([data.md#statistics-file](data.md#statistics-file)). `views.sql` holds the views, and `migrate` runs it again on a database that has another one ([data.md#views-file](data.md#views-file)). `access.sql` holds the users, their rights and their limits, and ClickHouse runs it itself at each start ([data.md#access-file](data.md#access-file)). So a change of the statistics empties no table of the record, and a view, a right, a limit or a comment none at all. From that tag a file is never edited after it is merged, and each change is a new file with the next free number, named by what it holds ([data.md#migrations](data.md#migrations)). COMMENT is the only schema text, and every column of a record table names its codec, `CODEC(LZ4)` for the default ([data.md#codec-rule](data.md#codec-rule)).
- Migrations live at the root, visible to SQL users, in the lane `store-schema`. The binary embeds them, so an installer needs no source.
- Each file declares `online` or `heavy` ([data.md#migrations](data.md#migrations)); the test `rewriting_alter_is_declared_heavy` checks that an `ALTER` that rewrites data is in the rewrite of a heavy file: after every file the database has no row in `system.mutations`, where ClickHouse records every statement that rewrites parts, also on an empty table ([deploy.md](deploy.md)).
- Tests on the migrations: `list_equals_directory`, `every_column_names_a_codec`, `schema_md_is_fresh`, `rewriting_alter_is_declared_heavy`; `schema::no_trail` (one file of tables per engine, `statistics.sql`, `views.sql` and `access.sql`, with no statement for an earlier state, and only files added after the tag `1.0.0` beside them; every version mark 1 in the paths of the product, no word of the list in a name of the product, no allowed dead code but in the files that the section names, and from the tag `1.0.0` no unused table, [README.md#no-trail](README.md#no-trail)); `access::a_start_ends_with_the_rights_of_the_file` ([data.md#access-file](data.md#access-file)).
- Two tests hold what a row means: `schema::src_rows_stay_apart` (rows with `src` 0 and N on one key stay apart after `OPTIMIZE FINAL`, `min(first_seen)` is kept per `src`, one `DELETE … WHERE src = N` removes only N) and `schema::canon_map_equals_merged` (on a fixture, the pair count from address rows through `dictGetOrDefault` equals the count from the merged rows).
- The JSON Schema of each document: [api.md#documents](api.md#documents).
- The `bb.*` views have tests on real engines ([api.md](api.md#sql-views)).
- No SQL file of a job names a limit: every job statement runs with the limits of the jobs ([statistics.md#limits](statistics.md#limits)). No job `INSERT` has a deduplication token ([statistics.md#sum-once](statistics.md#sum-once)).

<a id="tests"></a>
## Test strategy

Each level finds a class of errors that the level below cannot see: a unit test does not see a missing fsync; a load test does not see an edge case of the REQ walk; no test written from the product's own output sees that the product drops copies.

| Level | Finds | Where | Engines | When | Blocks |
|---|---|---|---|---|---|
| Unit, property | edge cases of pure logic: paging, canonical URLs, levels, shares, guard ranges, NIP-19 | `#[cfg(test)]` | none | full gate | the merge |
| Differential | verification that differs from the reference library | `crates/core/tests/differential.rs` | none; `nostr` as reference | full gate | the merge |
| Vectors | a verdict of the verification chain that differs from the list of the fixture | `crates/core/tests/vectors.rs`, reading `tests/acceptance/data/events.jsonl` | none | full gate | the merge |
| Fuzz | panic, loop or memory growth on hostile bytes | `crates/{core,net}/fuzz` | none | every Sunday, 25 min per target | opens an issue |
| Integration | chain order, idempotency, invariants, migrations, user permissions, views, budgets, access modes, presence words, documents and their text | `crates/*/tests/*.rs` | real ClickHouse 26.8 and PostgreSQL 18 | full gate, CI | the merge |
| Replay | actor behaviour with slow, huge, lying, refusing relays | `replay::Server::spawn` | real sockets on loopback | full gate, CI | the merge |
| Real relay | a wrong idea of a relay that `net` and `replay` share | `crates/bigbrotr/tests/collect/real.rs` ([a relay that we did not write](#real-relay)) | strfry, and real ClickHouse 26.8 and PostgreSQL 18 | full gate, CI | the merge |
| Conformance | surfaces that answer one question differently: CLI and HTTP documents (v0.6), relay and HTTP (v0.9) | `bigbrotr/tests/serve/conformance.rs`, `serve/tests/relay/conformance.rs` | real engines | full gate, from v0.6 | the merge |
| Load test L | a bottleneck hidden by a queue; memory growth; reads that slow the writer; a copy that the replay server served and the record lacks | `tests/load/run` (`tools/longrun` job `loadtest`) | the Compose stack | longrun | the release |
| Crash drill | an epoch acknowledged but not on disk; a locator or statistics row lost with it | `tests/load/crash-drill` (job `crash`) | stack that loses the page cache | longrun, 20 cycles | the release |
| Power-cut test | a sync that does not cover every row of an epoch; a file system on which it does not hold; a cut that keeps ClickHouse from its start | `tests/load/power-cut/run` | a scratch virtual machine | by hand, about 2 h with no `/dev/kvm` | a change of the sync, of a pinned ClickHouse or of the file systems |
| Engine tests | full-density month, many months, target disks | `gates/density/run` (jobs `density`, `multimonth`); load test rows on the target disk class | a test engine | longrun | the v1.0 tag; before it, a study result informs the layout and blocks nothing |
| Soak | slow defects: memory growth, refusals, drift | staging, the newest green build of `dev` ([The soak on staging](#staging)) | the staging stack and real relays | all the time | nothing: it opens issues |
| Oracle | the record misses what real relays served; a history session claims coverage it does not have | `tests/acceptance/` (scripts with an independent client, no product code) | the running stack and real relays | release close | the tag |
| Acceptance | the product does not do what the release promises | `tests/acceptance/` | the running stack | release close | the tag |

Rules for every test:

- A test names its property and its independent source of truth. An expected value copied from the code's output repeats the code.
- No sleep and no clock assertion in gate tests; waits are on events.
- <a id="one-clock"></a>One clock. Every "now" of the product that goes into a row, an answer, a statement or a decision by date is `core::clock::now`, and a statement gets it as a value: the time of an engine is read only to hold it against that engine's own start, parts and errors, and by the views, which answer the SQL of a person (`expired`). Three places hold our time against one that an engine wrote, and are not exact when a test tells the time: the spills of the jobs, the memory errors of the text index, and the announcement of a `migrate`. So a test can tell every role of an installation the time: `BB_TEST_CLOCK` names a file with `at <Unix ms>` (the time stands) or `behind <ms>` (it runs, so far behind the host). Only a build with the Cargo feature `test-clock` of `core` reads it, and only the test builds of `bigbrotr` have that feature. A wait, a deadline and the time that a work took count on the monotonic clock, which nothing moves. Whether the machine slept is asked of the host in every build (`clock::host_ms`): no told jump is a sleep.
- No engine mocks. Tests use the engines of `compose.yaml` (ClickHouse 26.8 and PostgreSQL 18 on 127.0.0.1, reached through `BB_TEST_CLICKHOUSE` and `BB_TEST_POSTGRES`), started once, each test that writes with its own `t_<unix>_<random>` database, the questions on the filled ones ([AGENTS.md](../../AGENTS.md), "Tests"; not built yet, #3098); a test that ends removes those that killed tests left, once they are 30 minutes old. The rules that keep parallel tests apart: [Isolation on the shared engines](#isolation). A test starts an engine of its own only by [An engine of a test's own](#own-engine).

<a id="integration"></a>
### Integration with real engines

`store` has a `testkit` feature with `TempDb`: a database in both engines, migrated, with [users of its own](#users-of-a-pair) that have the permissions of the real ones. Other crates use it as a dev-dependency. A test that reads and writes PostgreSQL alone takes `TempDb::postgres_only`: the same PostgreSQL database, and no ClickHouse one, since the ClickHouse file and the users of the pair are nearly all the time of a pair; a request to ClickHouse there is refused at once (code 81, the database `<name>_is_postgres_only`). An engine error is caused for real, for example by revoking `INSERT` on one table from the writer user.

<a id="isolation"></a>**Isolation on the shared engines.** Every worktree, every full gate and every test process uses the one engine pair of `compose.yaml` at the same time (a test of the gate or a case-5 measurement starts another engine only by [An engine of a test's own](#own-engine); staging and the jobs of `tools/longrun` run the engines of their own Compose files), and users and roles are global in both engines. So:

- Users, settings profiles and row policies belong to the whole server, so each pair has [its own](#users-of-a-pair), and no test waits for another one or changes its rights. What all pairs share is the CPU resource, the workloads and the profile `bb_jobs`, by the names of `access.sql`: a pair makes one that is missing or has another definition, and sends no statement for one that the server holds like this, because a replaced workload and the reads in flight wait for each other (0.3 to 9 s, measured on 26.8.73.10). Two branches that give one workload two definitions set it in turn on the shared pair while both run tests; hosted CI does not see it. One that an edit removes stays on the shared pair until the owner removes it. PostgreSQL has one role, `bigbrotr`, which the image creates ([deploy.md#secrets](deploy.md#secrets)): the schema file creates no PostgreSQL role.
- `migrate` and `TempDb` connect as the admin user of the engine URL: `bigbrotr` in `compose.yaml`, `admin` of `users.d` in an installation (v0.3). The users of a test take the password of that URL, a development value.
- No checkout recreates the shared engines: every start is `docker compose up -d --wait --no-recreate clickhouse postgres`, as `tools/gate` runs it. A change of a service in `compose.yaml` is applied once, by the issue that makes it, with `docker compose up -d --wait --force-recreate <service>`: a plain `up` does not see a new content of an inline `configs` entry and keeps the container with the old one (measured with Compose 5.8.1). After `clickhouse`, `s3` is made again too ([deploy.md#test-s3](deploy.md#test-s3)). `compose.yaml` defines the policies `record` and `derived` of [data.md#conventions](data.md#conventions) on its one disk, in an inline `configs` entry that binds no path of a checkout. The `text_log` of the shared ClickHouse has the lines of Information and above, whatever a session asks for: the level is one for the whole server, and `send_logs_level` sends lines only to a client of the native protocol (measured on 26.8.73). So a test that reads Debug or Trace lines has a server of its own ([An engine of a test's own](#own-engine)).
- A checkout older than that entry still names the plain `up`, and one run of it there recreates ClickHouse without the policies: DDL then fails with code 478, and once a stored table names a policy the server does not start (measured on 26.8.59.11: exit 222). The repair, by any agent that meets either, after `git fetch`, from any folder of any checkout: `git show origin/dev:compose.yaml | docker compose -f - up -d --wait clickhouse`. It recreates the engine from the file of `dev`, empty: the data is in memory, so every test that runs on it fails and is run again (a plain `up` from a current checkout then recreates nothing). `TempDb` prints this command when the engine lacks the policy `record`.
- Grants name the database under test (`t_<unix>_<random>`, `bigbrotr` in an installation), never `*.*` or every database.
- <a id="users-of-a-pair"></a>The users of a test are of its own database. No engine of a test has the file that `config env` writes: `TempDb` runs the statements of `access.sql` for one user after the other, with its own database, with [names of its number](#test-numbers) for the user and its profiles, and with the limits of a machine of 16 GB for ClickHouse and 8 cores. A pair has `collect` and `census` from the start, also before a test migrates it (`TempDb::unmigrated`), and `reader` and `reader_public` when a test first asks for them. So a test proves the rights that the file gives on one database and the `system` tables, and nothing that another database left on a shared user. `clickhouse_as("collect")` and `store_as("collect")` log in as that user; SQL and URLs written by hand take its name from `TempDb::user`. The reason is also the cost of a user that holds the grants on every test database: at each `GRANT` the engine computes the rights of each live session of that user again, from all its grants, and writes them all to its log. Measured on a server of its own (26.8.59.11), one `GRANT` with 20 live sessions: 4.5 ms and 71 KiB of log at 0 test databases, 27 ms and 905 KiB at 50, 270 ms and 9,283 KiB at 550. With users of the pair a `GRANT` takes under 1 ms, whatever the number of databases.
- <a id="test-numbers"></a>The ClickHouse users and settings profiles of a test have names that come back, `t_u<number>_collect` and so on. `TempDb::own("<what>")` gives such a name for one that a test makes by hand; no name of a user holds the name of a database. The reason: ClickHouse keeps about 0.45 MB for each user name that ever ran a statement, until it stops, also after `DROP USER` (measured on 26.8: 187 MiB at rest, 631 MiB after 1,000 names, 659 MiB after the same 1,000 again). Each `TempDb` with a ClickHouse database holds the lowest free number for its life: an advisory lock on a connection of its own to the database of `BB_TEST_POSTGRES`, which every test shares, so a killed test gives its number back too. A number whose users still run a statement is not free: that statement would count in the query slots of the next test. The pair drops what has its number when it takes it, so no grant of an earlier test stays, and again before it lets it go. A read of `system.query_log` or `system.processes` by the name of a user names the database too: the log holds the statements that earlier tests ran under that name.
- `Drop` of a `TempDb` removes the users and the settings profiles of its number, and everything whose name starts with the name of its database, in both engines: the pair, its companion `<database>_verify`, and the grants on them; never a shared user or a role. A test that needs the CPU slots of a smaller host makes a workload `<database>_slots` under `all`, gives it to its own reader, and drops it itself before its assertions; a workload that a killed test leaves holds no slot. A test killed before its `Drop` leaves them, so each `Drop` then removes leftovers, under a PostgreSQL advisory lock that one process holds at a time: the users and the profiles of at most 4 numbers that no test holds, whatever their age, and at most 4 pairs, the names that are, whole, `t_<unix>_<hex>` with the suffix of a companion or with none, and older than 30 minutes, and the grants on such a database, also when it is gone. A pair whose PostgreSQL database has a client is at work and stays, and so does one with a running query in ClickHouse or a part or a SELECT of the last 30 minutes, or a running merge, there (a harness of `gates/` has no PostgreSQL side); a `TempDb` on a PostgreSQL server of its own cannot see that, so it does not do this step, and it removes only its names and its users in ClickHouse: its PostgreSQL goes with that server. No failure of this step fails a test. With nothing left it reads only what the `Drop` reads anyway.
- A test reads as the reader of its own test, `TempDb::reader()`, never as the one `reader`: the user `t_u<number>_reader`, made by the statements of `access.sql` that make `reader` with its name in their place, so it has the grants, profiles and login of `reader` in that database. The engine counts the 16 query slots of `reader` ([api.md#sql-limits](api.md#sql-limits)) by user over the whole server, so on the shared engines every test that read as `reader` took from them, and a query, also one that the grants refuse, failed with code 202 (#1928, #1937: 2 of 4 runs at once). `TempDb::reader_public()` is the same for `reader_public`, with its 8 slots. A test that reads at once and counts the rows of each read takes more readers, `TempDb::reader_beside(n)`: the log tells their statements apart by the user. Two programs have a name in their code, `bigbrotr sql` the one of `reader` and the role `serve` the one of `reader_public`: only their tests use these users. `TempDb::real_user("reader")` makes the user where the server has none, with the profiles of the whole server, and gives it its rights on the test database until the `Drop`.
- A test pool holds at most 2 connections per engine, and the pair one more of PostgreSQL for [its number](#test-numbers); `TempDb` itself opens more to ClickHouse for a moment, 8 when `without_fsync` changes the tables of its pair (the server takes 1,000 queries at once from all tests). `cargo test` runs at most 4 test threads in a worktree (`RUST_TEST_THREADS=4`, the agents' environment), and a full gate runs at most 8 tests at a time (`tools/gate`, the test runner). The PostgreSQL of `compose.yaml` takes 500 connections and 2 GB: 12 worktrees × 4 threads × 3 connections is 144, and each full gate 8 × 3 = 24, which leaves room.
- <a id="test-groups"></a>In a gate (the full gate, and each share of hosted CI) each test runs in a process of its own, beside the tests of every other test binary (the test runner). A test shares no memory with another test, and a step that a test binary did once for all of its tests (a `OnceCell`, a `Once`) runs once per test, in several processes at the same time. Tests that must not run beside each other are in a test group of `.config/nextest.toml`, each with its reason and what was measured in that file. Two groups today.
  - `server-global`, one test at a time: the tests that take a table off the shared ClickHouse server and put it back (`DETACH TABLE`, `ATTACH TABLE`): `doctor::detached_record_part`, `doctor::break_a_part_waits_for_a_detached_parts_read` and `repair::broken_derived_part` of the ops tests. The server holds a detached table, not its database: an `ATTACH` fails with code 57 while a query of any database still holds the table, and a read of `system.detached_parts` holds every MergeTree table of the server (#1858). The test waits for those reads itself (`DETACH TABLE ... SYNC`); the group adds that no two of these tests run at the same time.
  - `own-engines`, three tests at a time, started first: the deploy tests (`crates/bigbrotr/tests/deploy/`, the whole test binary). A test of them starts a Compose project with engine servers, a container of an engine image or an image build ([An engine of a test's own](#own-engine), case 2). The harness gives the services the cores of the test process (`cpuset`), so on a host that keeps cores for another stack ([deploy.md](deploy.md), "Cores") a run under `taskset` stays off them with its containers too. The test shares no server with another test, and it shares the cores and the memory of the host with every test, and it waits for its servers with a time limit. Measured on hosted runners (4 cores, 2026-12-20), `cli::restore_sets_each_user_from_its_file` and `install::install_failure_keeps_the_old_stack`: 168 s and 87 s at 8 tests at a time with no group, 58 s and 24 s two at a time, 65 s and 28 s one at a time. Three since 2026-12-25, when the group had 2,166 test seconds: two at a time its share was the last of every run (1,146 to 1,195 s in three runs); three at a time, with the weights taken again, it took 940 s and the last share 1,061 s (run 51726160374). The group took 2,496 test seconds then: some of its tests are slower, and the group ends sooner.
  - No group for the tests of a backup target (the modules `backup`, `list`, `restore` and `verify` of the ops tests). `BACKUP` and `RESTORE` run on the server, and these tests keep apart by name: a folder of the target and the rows of `system.backups` by the test database, the same test values in the one named collection `bb_backup`, a collection of its own for a test with other keys. Their one measured clash was the start of the service `s3` ([deploy.md#test-s3](deploy.md#test-s3)): two `docker compose up` of one missing service at the same time fail with a container name conflict (measured: 7 of 8, in each of 3 rounds; with the service up, 8 of 8 end 0). The gate starts `s3` with the engines, before its tests. Until 2026-12-20 a group `s3-start` ran these 48 tests one at a time for that start: 2,147 s of the 2,371 s of a full gate on a busy development host, and 345 to 484 s in a hosted share, where the whole ops test binary took 129 s under `cargo test`. Beside each other they are slower each (1,125 s of test time at 8 at a time against 341 to 479 s one at a time, hosted), but no longer the floor of their share.
  - No reason for a group: a statement that names only objects of the test's own database (`SYSTEM STOP MERGES <table>`, `SYSTEM RELOAD DICTIONARY <database>.canon`, `ALTER TABLE ... DETACH PART`, `KILL QUERY` and `KILL MUTATION` by the test's own query id or database, `pg_terminate_backend` of a backend of its own database, a user, profile or named collection with a name of its own); `SYSTEM FLUSH LOGS`, which changes nothing that another test reads.
  - A group is the floor of the gate that runs it: the seconds of its tests divided by its places. A test that fails beside other tests for another reason (load, a short timeout, a name that two tests share) is a defect of the test or of the product, not a case for a group: a group would hide it, and the one retry of the gate names it (flaky tests). A new test that changes state of the whole server joins `server-global` in its PR, with its reason in the file.

<a id="own-engine"></a>**An engine of a test's own.** A test starts an engine of its own (a container or a Compose project) only for a property that the shared pair cannot have without a change for every other client. The relay strfry is no engine: each test of it starts its own ([a relay that we did not write](#real-relay)). The cases:

1. The users and the rights that a server starts with ([data.md#access-file](data.md#access-file)): `access::a_start_ends_with_the_rights_of_the_file`, cases on one server that starts again and again with another file, after a kill and with damaged files.
2. A container or a service as Docker or Compose runs it: its configuration, health check, limits, OOM kills, start and stop. The tests of `crates/bigbrotr/tests/deploy/`, the tests of the load-test harness that run a container (`crates/replay/tests/loadtest.rs`), the tests of `crates/bigbrotr/tests/collect/memory.rs`, which run collect in a container under the memory limit of its share, with the PostgreSQL image and no engine in it ([flow.md#history-memory](flow.md#history-memory)), the self-tests of `gates/wait-healthy` and `gates/engine-data.sh`, which the full gate and `checks` run (`rest` of `tools/gate`), `repair::a_stop_of_clickhouse_alone_loses_nothing`, which kills its server and stops it ([data.md#unclean-stop](data.md#unclean-stop)).
3. A server setting or a memory limit of a target installation, with the settings that `config env` gives the engine and its part of the default keys. The shared PostgreSQL has 2 GB, and a lower limit there would hold every test.
4. A measurement of test seconds that a box compares (a baseline and a result): both sides run on one engine pair of its own, one after the other, with no other client. On the shared pair the other clients set the time of each DDL and access statement: a GRANT took 1 to 24 ms after 18 h with no new test database, and 107 to 919 ms while 22 to 170 were made in 2 min (#1586, PR #1806). A measurement is not a test of the gate, so no `Drop` removes its pair: the agent that starts it removes it when the measurement ends, and before its own run ends.

Load, speed, a flaky result or a clash with another test is never a reason for a test of the gate to start an engine of its own: on the shared pair each one is a defect of the test or of the product ([test groups](#test-groups)). The rules for each container and Compose project that such a test or measurement starts:

- Properties that need the same server, or on the shared pair the same fixture, are the cases of one test (`bigbrotr_replay::cases::Cases`): each case prints its name, a failed one does not stop those after it, and the test fails with the name of each failed one. A case that leaves the server changed comes last, or it has a server of its own.
- A service that runs an engine server (ClickHouse, PostgreSQL) runs the image that `compose.yaml` names for it.
- The name of a Compose project, or of a container that outlives one foreground command (`docker run -d`), starts with `t_<unix>_`, the unix seconds of its start, as the name of a test database does.
- A container that runs the server of an engine image (its default command) runs under a memory limit from its start: the `mem_limit` of the Compose file it runs, or, for a container of the image alone, at most the `mem_limit` of its service in `compose.yaml`. A lower limit of a target (case 3) is set on the running container (`docker update`), with memory and swap as the target's Compose file gives them, and read back from its cgroup (`memory.max`).
- It publishes no port, or a port on 127.0.0.1 that Docker chooses, or, to make a start fail, a port that the test holds open itself. It never takes a fixed port or one that another program can take first, so never a port of the shared pair or of staging. A Compose project of `compose.yaml` that needs ports sets them with `ports: !override [...]`: Compose adds the ports of an override file to the fixed ports of `compose.yaml`.
- The test changes only its own containers: it updates, restarts or stops no shared engine and nothing of staging.
- It is removed with its volumes when the test ends, also when the test fails (`Drop`: `docker rm -f -v <name>`, or `docker compose -p <name> down -v`). With no `-v`, each container of an image that declares a `VOLUME` (both engine images do) leaves an anonymous volume. A container that the test removes before it ends leaves no volume either: it is removed with `-v` (`docker rm -f -v`, `docker compose rm -s -f -v`), or each `VOLUME` path of its image holds a tmpfs or a named volume that the test removes itself. The `down -v` at the end does not reach the volume of a container that is already gone. A service that Compose makes again (a recreate) holds a tmpfs or a named volume at each `VOLUME` path: the recreate gives the anonymous volume to the new container as a volume by name, and then neither `docker compose rm -s -f -v` nor `down -v` removes it (measured with Docker 29.10.1 and Compose 5.8.1, #2173).
- An agent runs at most one engine pair of its own at a time outside a test (a case-5 measurement, or the stack of an issue that changes `compose.yaml` or the engine config), names its project as above, and removes it before its run ends.

The tests of case 2 that do not meet these rules yet, each with a finding line that gives its fix:

- `install_switch_ends_the_run` (`crates/bigbrotr/tests/deploy/install.rs`): it removes its project with no `Drop` and no `-v` (#602);
- the self-test of `gates/wait-healthy`: its four `postgres:18` containers (`docker run -d`) are named `bbwh_<unix>_<random>_<case>`, not `t_<unix>_`, so a kill of the gate leaves them where a sweep by that name does not look (#661).

A test that a kill ends before its `Drop` leaves its containers, volumes and builder, and nothing removes them yet: a later test removes only the databases, the users and the grants (#612). A new test of this kind outside the files of case 2 adds its name to its case above in its PR; when none of the four cases is its reason, the case is wrong and changes there. So an issue that asks for a test on an engine of its own cites this section (#1969 and #1940 did not, and each PR waited for a plan PR only to add the name).

```rust
// crates/store/tests/chain_3.rs, shortened
// Property: a commit refused at any step of the chain acknowledges nothing: no sighting without its event.
// The same epoch again leaves the record of a run with no fault. A step is a case, with an epoch of its own events
// and relays on one pair.
// Source of truth: a twin pair that ran the same epochs with no fault, and the invariant queries of data.md#write-chain.
#[tokio::test]
async fn failure_at_each_step_acknowledges_nothing() {
    let (db, twin) = tokio::join!(TempDb::without_fsync(), TempDb::without_fsync());
    let (mut w, mut whole) = (db.writer().await, twin.writer().await);
    let mut t = Cases::default();                   // its drop fails with every wrong case, not with the first
    for (n, step) in (1..).zip(CHAIN_STEPS) {
        t.case(step);                               // the output names the case
        let epoch = epoch_of(n);                    // 40 events, 3 copies each, new to both pairs
        whole.commit(&epoch).await.unwrap();
        refuse(&db, step).await;                    // the right to insert is revoked: a real refusal
        t.ok(w.commit(&epoch).await.is_err(), "the commit passed");
        t.eq(sightings_without_event(&db).await, 0);
        allow(&db, step).await;
        w.commit(&epoch).await.unwrap();            // the same epoch again
        t.eq(added(&db, n).await, added(&twin, n).await);
    }
}
```

<a id="confounding-cases"></a>
### Statistics that a name can mislead: their direct-query tests

Each statistic below has a test that compares the table with a direct query on a fixture, and the fixture holds the case that its name must survive ([statistics.md#rules](statistics.md#rules), rule 11). The tests of the other statistics are in [statistics.md#claim-tests](statistics.md#claim-tests).

| Statistic | Test | Confounding case in the fixture |
|---|---|---|
| arrival spread across relays | `arrival_spread_equals_direct` | a live arrival after the 7-day horizon; a `req` sighting; an alias address; an import pseudo relay; a step run twice |
| answers to id checks, two rates | `id_checks_equals_direct`, `id_checks_rates_never_pooled` | a paged relay with only `known` samples (no "announced" rate, not 0); `not_checkable` answers; a `deleted_target` row that the rates leave out |
| deletion compliance on relays that received the request | `deletion_compliance_equals_direct` | a relay that held the target and never had the request; a relay that served the target to the check; a `gone` row, then an `ok` audit with no row; a `gone` row, then a sighting; a horizon; a gift wrap for an author who vanished (not told) |
| no audited holder still has it | `no_holder_left_equals_direct` | an event `back` on one holder; an event that one holder gave again with no `back`; a holder never audited; a copy gone below a horizon; a superseded version |
| author-selective absence | `selective_absence_equals_direct` | an author whose client writes to one declared relay only; 20 events on 4 days; a superseded and a deleted event; a session that ended before the event was first seen; a relay that states `payment_required`; a horizon on a relay that gave the event and on one that never did; a `gone` row on an audited relay; a `gone` row there, then a sighting |
| relay reach, availability and latency apart | `relay_reach_equals_direct` | a census gap; a refusal pause; a round with status `unknown`; a `limited` round (a live socket while fresh dials fail); a Tor relay; collect's evidence of an outage the census did not see |
| receipt amounts, unverified | `zap_month_equals_direct`, `zap_amount_vectors` | one invoice in two receipts; a request whose `p` or `amount` differs; a receipt with no `P`; a testnet invoice; a `p` amount that does not end in 0; a self-zap; a receipt signed by the receiver; an invoice above 1,000,000 sats; the receipts of one invoice in two months, in both orders of the insert days; a request that is no JSON; an anonymous zap; a receipt that a prune took |
| rank from the seeds' point of view | `rank_equals_reference`, `rank_at_past_cut`, `rank_no_output_without_convergence` | a dangling node; a cycle; two seeds; a node with no list; an empty winner; a version first stored after the cut; a version dated after the cut; a run whose stop has fewer passes than its graph needs (none needs 256) |
| follows gained and lost | `follow_span_equals_direct` | three versions of one author with an unfollow and an empty winner; a version stored after its `created_at`; two versions at one `created_at`; a version at `meta`; a future version |
| counts beside the rank | `author_counts_equals_direct` | a mention by `e`; a reaction with two `p` tags; a self-reaction; two reports of one author against one key; a gift wrap |

<a id="unit"></a>
### Unit and property

Pure logic lives in modules without I/O so it can be tested in depth. Example: the backward REQ walk is a pure state machine with three named properties.

```rust
// crates/net/src/walk.rs
// Property: over [from, to) a walk returns every event of the relay, or names its second in a `saturated` gap;
// it never loops. Source of truth: generated relay content served by FakeRelay with the NIP-01 rules.
proptest! {
    #[test]
    fn boundary_second_not_lost(events in relay_content(0..3_000, 0..86_400, 0..700), page in 1usize..=500) {
        let relay = FakeRelay::new(&events, page);
        let got = drive(Walk::new(0, 86_400, page), &relay, MAX_REQUESTS);   // panics past the cap
        for e in &events { prop_assert!(got.has(e.id) || got.saturated(e.created_at), "lost {:?}", e); }
        prop_assert!(got.saturated_seconds().all(|s| events.per_second(s) >= page));
    }
}
```

256 generated cases per property (the proptest default). A failing case is shrunk and saved in `proptest-regressions/`, which is committed.

No test compares the text of a command with a stored copy. A test of a renderer states a behaviour: what holds for every text stands in [cli.md#reference-screens](cli.md#reference-screens).

**`core::rank` (v0.10)** is one pure module: it takes node-number pairs and the seed numbers, and returns scores, the scale and walk counts; the job and serve do every read and write ([statistics.md#rank](statistics.md#rank)). It lives in `core` because both `jobs` and `serve` use it and role crates do not depend on each other ([Dependency rules](#dependency-rules)). Its tests, with no fuzz target (it parses no outside bytes):

- `rank::equals_dense_reference`: on generated graphs of up to 200 nodes with dangling nodes, cycles and 1 to 5 seeds, every score is within 10⁻¹² of a dense matrix computation written apart in the test (the solve of (I − αM′) r = (1 − α) s, M′ with the dangling columns sent to the seeds), with the iteration stopped at an L1 change below 10⁻¹⁴; and with the stop of a run (10⁻⁸) the pass count is the one of a dense iteration written apart in the test, and every score is within 10⁻¹² of its score. The two are apart because a stop at 10⁻⁸ leaves a score up to 5.7 × 10⁻⁸ from the solve ([statistics.md#rank](statistics.md#rank)).
- `rank::stops_on_convergence`: the pass count is the first at which the L1 change is below 10⁻⁸; a run that ends at its limit of passes returns "not converged" and no scores. The stop is a parameter of `power`, and the test reaches the limit with another one (a change below 0 in 256 passes, or 117 passes on a cycle of two nodes): no graph runs 256 passes at 10⁻⁸ ([statistics.md#rank](statistics.md#rank)).
- `rank::threads_same_bytes`: 1, 2 and 8 threads give equal score bytes on a graph of 1 M random edges.
- `rank::dangling_mass_to_seeds`: the scores sum to 1 within 10⁻¹² on every generated graph, and a graph whose only out-edges point to a dangling node equals the hand-computed answer.
- `rank::scale_values`: the worked values of [statistics.md#rank](statistics.md#rank) (0, 5, 16, 35, 55, 74, 100).
- `rank::walk_vectors`: SplitMix64 from seed 0 gives `e220a8397b1dcdaf`, `6e789e6aa1b965f4`, `06c45d188009454f`; from seed 1234567 gives 6457827717110365317, 3203168211198807973, 9817491932198370423; the walk seed of source `3bf0c63f…aefa459d` and run 412 is 1948377002774608401, with walk 0 and walk 1 starting at `e1cda20fee3ba5f5` and `b73019c62a8baf33` (computed with the Rust implementation of the rule).
- `rank::walks_threads_same_counts` and `rank::walks_match_power`: on a graph of 1,000 nodes, the walk scores from one source are within 3 standard errors of the power iteration from that source.

About 450 product lines (estimate).

<a id="fuzz"></a>
### Fuzzing

Every parser of outside bytes has a fuzz target. The targets run every Sunday in hosted CI, 25 minutes each, and by hand on a branch. A crash opens an issue with the minimized input, which becomes a unit test. The cargo-fuzz projects are outside the workspace (`crates/<crate>/fuzz`) and build with the nightly toolchain only in that job.

The `fuzz` job of `ci.yml` is one job per target found under `crates/*/fuzz/fuzz_targets/`, each with its own timeout, so one slow target never stops the others; with no target it runs nothing. Each job keeps its corpus directory (`crates/<crate>/fuzz/corpus/<target>`) between runs: it reads the newest artifact of its target that a run on `dev` left and leaves its own for 30 days, also after a crash. (A cache would be gone: GitHub removes one that nothing read for 7 days.) An issue that adds a fuzz target adds only the target and the check of rule 3 "fuzzed" ([Dependency rules](#dependency-rules)); it never edits `ci.yml`, so it needs no owner merge.

| Target | Crate | Property | Release |
|---|---|---|---|
| `event_parse` | core | no panic; if `parse` accepts, the canonical serialization recomputes the same id; duplicate keys refused | v0.1 |
| `relay_msg` | net | no panic; no allocation over the message limit | v0.1 |
| `url_canonical` | core | `canonical(canonical(u)) == canonical(u)`, also for an address typed without its scheme; no userinfo accepted; no special address accepted; `hide_path` leaves no byte of the path | v0.1 |
| `neg_msg` | net | a malformed NIP-77 message closes the session with an error, never a loop | v0.2 |
| `site_docs` | net | no panic; the address of a page of the documentation is that of the site with the start of the version up to its second dot | v0.10 |
| `nip19` | core | no panic; decode then encode gives the input; a coordinate with any `d` value round-trips | v0.3 |
| `time_value` | core | no panic at any request time; the first instant of a value is never after its last one; a span keeps its number and its unit, a day and a month their text | v0.3 |
| `link_text` | core | no panic; the path of a document (`links.self`) is no longer than a request may be, has only the characters of a URL, and reads back as the names and the values that it was written with | v0.10 |
| `software_name` | core | no panic; the name of a stated software is a part of its text, blank only for a blank one; a text that is no URL is its own name; the name of a name is itself | v0.10 |
| `relay_document` | core | no panic; a field of a document that is named as unread gives no value, and one that is read has its form; what is stored has no NUL, is the same as itself, is short in the history, and is read back, also from inside 62 more lists | v0.5 |
| `near_name` | core | no panic; the name that a mistyped word is answered with is one of the names that were offered, and a word that is one of them has itself; the level of a word is the one with that name | v0.10 |
| `declared_text` | core | no panic; a name out of any profile is one line of at most 64 characters and the mark of a cut, with a word in it, and a profile with that name gives the same one | v0.10 |
| `slug_text` | core | no panic; a name or a filter in the name of a file has only `a-z0-9-`, never two `-` together or one at an end, and is no longer than its limit | v0.10 |
| `said_text` | core | no panic; the words of a relay as they are kept are at most 200 characters, with no URL, no IP address and no secret of the path of a relay, whatever it wrote | v0.1 |
| `filter_json` | query | no panic; every accepted JSON filter becomes a `Filter` inside the limits | v0.4 |
| `cursor` | query | no panic; a forged cursor never changes the filter | v0.4 |
| `nip11_doc` | census | a huge or strange NIP-11 document does not grow memory over the limit | v0.5 |
| `http_filter` | serve | no panic; every accepted query string and POST body becomes a `Filter` inside the limits; every relay path splits as [api.md#relay-path](api.md#relay-path) says | v0.6 |
| `relay_client_msg` | serve | no panic on `REQ`, `COUNT`, `NEG-OPEN`, `AUTH` frames from a client | v0.9 |

<a id="replay"></a>
### The replay server and hostile relays

`replay` serves an archive as if it were a network of relays: paged REQ, NIP-77, live at a chosen rate, through real WebSocket sockets on loopback. It runs in process in a test (`Server::spawn`, on 127.0.0.1; `Server::spawn_on(ip, config)` puts every listener on another loopback address, for a test whose guard holds the engines of the gate, which are on 127.0.0.1: the guard refuses an engine address on every port, [census.md#dial-guard](census.md#dial-guard)) and as a separate image for the load test (`bigbrotr-replay`). It has its own minimal encoding (about 300 lines), using only `core` types, so a framing bug in `net` becomes a red test. It writes a served log, one line per copy it sent (`relay`, `id`, `method`, time), which the load test compares with the record ([Load test L](#load-test)).

```rust
// crates/bigbrotr/tests/hostile.rs: hostile relays among 40 normal ones
let net = replay::Server::spawn(replay::Config {
    corpus: fixtures::synthetic(20_000),                // generated, signed events: hosted CI has no corpus
    relays: 40,
    rate: Rate::live(10.0),
    hostile: vec![ Hostile::Flood { months: 242, per_s: 5_000 }, Hostile::Huge { bytes: 64 << 20 },
                   Hostile::BadSigs { per_s: 10_000 }, Hostile::ForgedCopy, Hostile::Slow { bytes_per_s: 1 },
                   Hostile::SameSecond { events: 600 }, Hostile::Advertise { ids: 1_000_000, serve: false },
                   Hostile::Malformed, Hostile::NoPong,
                   Hostile::Refuse(Refusal::Upgrade { status: 429, retry_after_s: Some(120), headers: vec![] }),
                   Hostile::DropWhenUnread { buffer: 16_384 }, Hostile::EmptyAnswer, Hostile::HideFromSet { broad_req: true } ],
}).await;
```

Relay `relays + j` plays `hostile[j]`, after the normal relays. `Refuse` takes one answer of the refused class (`Refusal`): `Upgrade` (an HTTP status with or without `Retry-After`, and headers of the set that the `open` row keeps: `Server`, `cf-mitigated`, `Via`), `RateLimited` (`CLOSED rate-limited:` above a count of requests a minute), `RateLimitedIds` (`CLOSED rate-limited:` to each `REQ` whose filters all have `ids`, with or without the wait in milliseconds of NIP-01; every other request served) or `Notice` (a rate `NOTICE`, no other answer). `HideFromSet { broad_req }` hides its events from the NIP-77 set only, or with `broad_req` from broad `REQ` answers too; `AuthIds { hide }` with `hide` hides the same events from its NIP-77 set and broad `REQ` answers; `DepthLimit { days }` counts the days back from its newest event.

`LimitConn { per_address, over }` answers a connection past the limit with `Over::Http503` or `Over::Drop`. `BrokenAaaa` is set at spawn; `Handle::broken_aaaa(relay)` gives the host name, the IPv6 address and the IPv4 address of the fixed table. The handle changes the network at run time: `set_hostile(relay, mode)` (a socket opened before keeps its mode), `stop_backend(relay)` (every request, an upgrade or a NIP-11 GET, gets 503, the open sockets close), and `cut_all()` and `restore_all()` (every relay refuses TCP, then serves again: the egress loss of `cycle::outage_drill`).

| Hostile relay | What it does | Expected behaviour | Release |
|---|---|---|---|
| `Flood` | 242 months of history at 5,000 events/s | per-relay limit (live 500/s, burst 5,000) and history credit: it does not starve the others; cold parts bounded per epoch | v0.2 |
| `Huge` | one 64 MiB message | over the message limit (`max_event_size` + 1 KiB; 2 MiB in NIP-77): read and dropped, never held; a message-limit gap of its session, on `ws` and `wss`; the socket stays for an `EVENT` (a live session ends there and the next starts on the same socket), and ends for a message that is no `EVENT` ([config.md#event-size](config.md#event-size)); memory does not rise | v0.2 |
| `OversizedTwoForms` | before each `REQ` answer, one validly signed event one byte over the start value of `max_event_size`, twice: compact, then with `\uXXXX` escapes in `content` (both fit the message limit) | one `too_large:<kind>` count per copy in the session row, under its own kind, and one `too_large` count per copy in `bb_collect_admitted_total`; no copy leaves a row: the size is the canonical size, never the bytes as received ([collect.md#verification](collect.md#verification), step 5; `collect::admit::too_large_per_kind`) | v0.2 |
| `BadSigs` | 10,000 wrong signatures per second | above 1% invalid: disconnect, wait from 15 min; a counter, never a sighting | v0.2 |
| `ForgedCopy` | serves a known id with a different, invalid signature | the fingerprint differs, the full check fails, no sighting | v0.2 |
| `Slow` | 1 byte per second | 30 s of silence inside a request: gap marker; the permit returns to the pool | v0.2 |
| `SameSecond` | 600 events with one `created_at` | a full page inside one second: saturated gap, then split by kind | v0.2 |
| `AdvertisePopular` | announces popular ids it does not hold | the random sample of announced ids is not served: `violation`, no `neg` sighting for them | v0.2 |
| `Advertise` | announces 1 M ids by NIP-77 and serves none | none comes in 3 attempts: the first session ends `interrupted`, the next one `violation`; each asks the ids of one piece; no session ends `ok` | v0.2 |
| `Withhold` | holds given events in its NIP-77 set and serves none of them, broad or by `ids`; another relay can serve them | they count in `missing` of each session that asked them, whoever brings their bodies: covered at 1% of the relay's set; above, `interrupted` and then `violation`, unless a relay of another host does not serve them either (`neg::made_up_ids_end_violation`, `neg::unserved_by_two_hosts_is_no_violation`) | v0.2 |
| `HideFromSet` | leaves events out of its NIP-77 set, and with `broad_req` out of broad `REQ` answers too, and still serves them by `ids` | the spot checks (the `have` sample, and the ids held elsewhere for events this installation holds only from other relays) ask them by id; a served one makes the session `inconsistent`, which covers nothing ([collect.md#spot-checks](collect.md#spot-checks)) | v0.2 |
| `EmptyAnswer` | answers every filter with an immediate `EOSE` (an empty NIP-77 set, a `COUNT` of 0), and pushes its live events | the relay keeps its live subscription, and a pushed event is stored | v0.2 |
| `Refuse` | HTTP 401, 402, 403 (with or without `cf-mitigated: challenge`), 429 or 451, or 503 with `Retry-After`, on the upgrade; `CLOSED rate-limited:`; a rate `NOTICE`; and 503 without `Retry-After` | the refusal class: a per-host pause of at least `Retry-After`, shared with census; health unchanged; no retry after 2 s; a 503 without `Retry-After` is a failed connection, not `refused`; the `open` row keeps the headers | v0.2; the kept headers v0.3 |
| `LimitConn` | an nginx-like proxy: at most 2 connections per client address, the third answered with HTTP 503 without `Retry-After`; or new connections dropped while the open ones are served | rounds with a socket that delivers are `limited`: health unchanged, never `down` or `dormant`, collect keeps its sockets (`cycle::live_socket_limits`) | v0.3 |
| `BrokenAaaa` | the fixed-table resolver of the guard tests gives an AAAA address on which nothing listens and an A address that serves | the dial falls back to IPv4 (RFC 8305); the relay is `up`; the `open` row records `tcp_v6 = port-closed` (`dial::both_families`) | v0.3 |
| `WriteAuth` | reads open; every `EVENT` answered `auth-required:`; NIP-11 `auth_required: true` | the 30166 carries no `R auth` value (`nip66::r_auth_write_only`) | v0.5 |
| `KindAllowList` | accepts kind 1 and answers kind 30078 with `blocked:` | the probe's refusal sets no `R writes` (`nip66::r_writes_kind_refusal`) | v0.5 |
| `DropWhenUnread` | keeps 16,384 events per subscriber and skips the rest when the client does not read | a live pause longer than the limit ends the live session at the pause (`interrupted`) and recovery asks the gap by `req`; the record has every served event | v0.2 |
| `Malformed` | duplicate keys, missing fields, wrong types, unknown extra keys | each case rejected with its reason and counted; an extra key is dropped and counted | v0.2 |
| `NoPong` | stops answering pings on a live socket | two missed answers close it; coverage stops at the last answer | v0.2 |
| `NoEose` | answers a `REQ` with its stored events and never sends `EOSE`; the subscription gets live events from the `REQ` on | events in the first 30 s are `req` copies of a session of their own; the live session starts at the first event received after 30 s, with `"start":"first_event"` in its filter (`actor::session_starts_at_eose`, [collect.md#live](collect.md#live)) | v0.1 |
| `NoEoseOf` | `NoEose` for the subscriptions whose id starts with a given text; a normal relay for every other request | with the id of a recovery: the live session is open at once ([collect.md#live](collect.md#live)) | v0.2 |
| `IgnoreUntil` | answers a `REQ` with `until` with events above `until` | the probe's history step fails: the relay is not class `paged` ([collect.md#class](collect.md#class), `probe::classify`) | v0.2 |
| `DepthLimit` | serves the last 30 days; answers older windows with an immediate `EOSE` and still serves old ids by `ids` | the recent windows stay `ok`, the class stays `paged`, a depth limit is written (`spot::depth_limit_keeps_class`, [collect.md#spot-checks](collect.md#spot-checks)) | v0.2 |
| `PageCap` | ends the answer to each `REQ` filter without `ids` at N events, newest first, with or without `limit`, as strfry ends one at 500; its NIP-77 set and a filter with `ids` are not cut | a live recovery that reaches the cap gets the newest N events; history asks the recovery window again and its session covers it `ok` (`scheduler::gap_above_page_asked_again`, [collect.md#recovery-windows](collect.md#recovery-windows)) | v0.2 |
| `CloseAfter` | gives a connection at most N events by `ids`, then closes it in place of the next one, with no `EOSE` | the session asks the ids left on the next connection and counts no attempt for them; a NIP-77 window that needs more bodies than one hour of connections gives still comes to its end (`neg::closed_socket_keeps_the_window`, [collect.md#nip77](collect.md#nip77)) | v0.3 |
| `RefuseOld` | answers each `REQ` whose filter has no `ids` and an `until` below a given time with `CLOSED restricted:`, and serves every other request as a normal relay | the session of that window ends `refused_auth` and covers nothing; history asks the relay nothing at or below the window until the next probe: one request for it, not one at each step of the plan (`scheduler::refused_window_asked_once`, [collect.md#history-asks](collect.md#history-asks)) | v0.2 |
| `AuthIds` | answers each `REQ` whose filters all have `ids` with `CLOSED auth-required:`, sends no `AUTH` challenge, and serves every other request as a normal relay of its class; optionally leaves the events of `HideFromSet` out of its NIP-77 set and broad answers | the ids that the spot checks ask count as not checkable, never as served or not served, and a NIP-77 need id so answered is not asked again (`spot::auth_refusal_not_checkable`, [collect.md#spot-checks](collect.md#spot-checks)) | v0.2 |
| `RefuseOpen` | answers each `REQ` that has a filter with no kind, author, id or tag with `CLOSED blocked:`, and a `NEG-OPEN` with such a filter with `NEG-ERR blocked:`, and serves every other request as a normal relay | the `read` row is `ok`: the census asks with kinds (`checks::read_asks_with_kinds`, [census.md#checks](census.md#read-filter)); history asks with the known kinds after one refused request of the probe (`history::open_filter_refused_asks_with_kinds`, [collect.md#class](collect.md#class)) | v0.5 |
| `AuthRead` | sends an `AUTH` challenge on each connection and answers each `REQ` of a connection that did not authenticate with `CLOSED auth-required:`; after AUTH with any key, and for every other request, a normal relay of its class | the `read` row of the census: `fail` `auth-required` with `auth_challenge` 1, and the relay stays `up` ([census.md#checks](census.md#checks)) | v0.3 |
| `AuthReadOwn` | `AuthRead` for a `NEG-OPEN` too (`NEG-ERR auth-required:`); after AUTH the restricted kinds go to a party of the event alone, as with `AuthorOnly` | no session behind AUTH samples or misses a restricted id (`spot::restricted_never_sampled`, [collect.md#restricted](collect.md#restricted)) | v0.5 |
| `CatchAll` | answers on any path of one host with the same events; optionally a NIP-11 document only at `/`, whose `created_at_lower_limit` changes on each request | the alias test makes the paths aliases (step 2 decides nothing, `alias::volatile_nip11`); per-host cap on candidates | v0.5 |
| `TwoPorts` | one relay served on two listeners (two loopback ports) with the same events and access answers; a variant serves two relays with other events, one per listener; a variant sends an `AUTH` challenge on the second listener only | the pair test, with the first socket as the `ws` side and the second as the `wss` side (replay has no TLS): alias for one relay, separate for two relays and for the `AUTH` challenge on one side (`alias::pair_same_server`) | v0.5 |
| `AuthorOnly` | serves kinds 78 and 30078 only to their authenticated author (NIP-78), and kinds 4 and 1059 only to a party | the write probe reads back on a connection authenticated with the probe key: `stored` and `retained` `ok`, never `missing` (`probe::read_back_authenticated`); collect samples none of these kinds and claims no absence for them ([collect.md#restricted](collect.md#restricted)) | v0.2 (the restricted kinds, `spot::restricted_never_sampled`); v0.5 (the write probe read-back) |
| `NoReadChallenge` | lists 42 in the `supported_nips` of its NIP-11 document and sends no `AUTH` challenge on a connection that only reads; three forms: it takes an `EVENT` without AUTH and serves it; it takes an `EVENT` without AUTH and answers every read of it with an empty `EOSE`; it takes an `EVENT` only after AUTH, with the challenge sent only with the refused `EVENT`, and answers every read of it with an empty `EOSE` | the read-back of the write probe is anonymous and is judged by the write alone, at most 2 s after the relay's first answer: `ok`; `fail` `missing`; `skip` `not-applicable` (`probe::read_back_authenticated`, [census.md#write-probe](census.md#write-probe)) | v0.5 |
| `RefuseWrites` | reads open; every `EVENT` answered `OK false` with one text, a parameter | three equal fixed answers give one write a week, every other answer keeps the write of each day (`probe::limits`, `probe::fixed_refusal_weekly`, `probe::other_answers_keep_the_day`) | v0.5 |
| `LateRead` | takes an `EVENT` with `OK true` and serves it only after the test calls `Handle::index` | `stored` `missing`, then `retained` `ok`: "stored, readable late" (`probe::read_back_late`, [census.md#write-probe](census.md#write-probe)) | v0.5 |
| `Rebind` | a host name that resolves to a public, then a private address (answers from the fixed table resolver of the guard tests, [census.md#dial-guard](census.md#dial-guard)); a NIP-11 redirect to a private address (served by replay) | the guard connects only to the pinned public address; the redirect is refused ([security.md](security.md#dial-guard)) | v0.1 guard, v0.5 NIP-11 |

<a id="replay-paths"></a>**Relays on one listener.** `Server::spawn_with_paths` puts relays on one listener of `127.0.0.1`, each at its own path; a path of no relay gets HTTP 404. From v0.5 an entry can also be a relay for its path and every path below it (`/relay` and `/relay/<anything>`), and one relay per listener can be the default, which takes every path of no other relay. The match order is the exact path, then the longest path with a relay below it, then the default. So one listener can be a host that is catch-all only below a parent path (`alias::parent_path`), or the haven form: `/inbox` is one relay with its own NIP-11 document, and every other path, `/inbox/x` included, reaches the default relay (`alias::document_rule_replay`).

The gate and hosted CI run a small version (a few seconds) on generated, signed events (`fixtures::synthetic`), because hosted CI has no copy of the test corpus. Months of the test corpus (`fixtures::month`) are used only by the load test and the `tools/longrun` jobs on the development VM. The numbers are measured in load test row 5.

<a id="replay-serve"></a>**A file of events as relays.** `bigbrotr-replay serve --events <file.jsonl> [--relays N] [--listen <addr:port>] [--served-log <file>]` serves the signed NIP-01 events of a file (one event per line) as N relays (default 1) at `ws://<listen>/r0` to `/r<N-1>`, each with every event of the file, for paged `REQ`, NIP-77, `COUNT` and live. A line with no valid event ends it with exit 2 and its number, and no relay starts. Tests: `serve::events_file`, `serve::bad_line`. A script runs it as a container on the Compose network of the installation it feeds (`docker run --network <project>_default ghcr.io/bigbrotr/bigbrotr-replay:dev-<sha> serve …`), so it can give an installation events that the script made and signed itself (`tests/acceptance/import.sh`).

The dial guard blocks loopback and private addresses, so a test binary reaches the replay server only when built with the Cargo feature `test-dial`. The feature lets the guard allow loopback and the Compose test network, nothing else. It is never in a release build, and it changes nothing else: a `test-dial` build differs from a release build only in the allow list of the guard, and in two variables that only such a build reads: `BB_TEST_HOSTS` (`name=ip,…`: the addresses of its test relays, for each command that dials) and `BB_TEST_TICK` (whole seconds: the tick of collect and of maintain, 10 s without it, so a process test does not wait 10 s for each pause). Every test that talks to the replay server uses it, the load test included. A script that installs a `test-dial` build takes the CI artefact `candidate-test-dial` (The gate and the CI tiers); the release workflow never builds it, so no release image has it. The release build job of hosted CI builds without it and checks that the release binary refuses a host name that resolves to 127.0.0.1 with `blocked-address` (a literal loopback URL is already refused by URL rule R10 before any dial; details in [collect.md](collect.md#dial-guard)). The full gate builds no release binary, so it cannot run this check.

The NIP-77 client (`net::neg`) and the replay server use the same `negentropy` crate, so a test against the replay server cannot see an interoperability bug. That proof comes from real relays: strfry in the gate (below), and `tests/acceptance/history.sh`.

<a id="real-relay"></a>**A relay that we did not write.** The gate also collects from strfry, the software of 8,229 of the 16,268 relay URLs of the test corpus that name theirs. It is the service `strfry` of `compose.yaml`: version 1.1.3, pinned by digest, with its own defaults. The tests are the module `real` of the collect tests, and `common::strfry` starts and drives the relay for any process test:

- Each test has a strfry of its own, not a shared one as the service `s3`: collect reads all that a relay holds, so the events of one test would be in the record of another. It is a Compose project `t_<unix>_<random>` with a memory limit, and it follows the rules of [an engine of a test's own](#own-engine). Its database is in the container and goes with it. The `Drop` of the test removes it, and also a strfry that a killed test left more than 30 minutes ago.
- It is on the network of the host and listens on 127.0.0.1, at a port that the kernel chooses; the test reads it from `netstat` in the container. The host network is for the other direction: `strfry sync` reaches a relay that a test serves on 127.0.0.1. A fixed port is not safe: strfry opens it with `SO_REUSEPORT`, so two of them on one port both start and share the connections.
- collect dials it through a TCP proxy on 127.0.0.2, as it dials a replay relay there: the guard refuses the address of the engines. The proxy changes no byte.
- strfry gives the truth: `strfry upload` publishes the events as a client on its socket, and `strfry scan` lists what it keeps.
- The image comes from `ghcr.io` when the first of these tests starts its relay (76 MB compressed), and no step of the gate pulls it before. Not from Docker Hub, which refused pulls of the hosted runners (403, 2026-12-24).

Two names of one strfry, one with each class in the registry, give NIP-77 and paged history of the same events. What strfry showed: it keeps the reconciliation of its whole database ready, and for a filter with no more than `since` and `until` it uses that one and refuses no size; `maxSyncEvents` (1,000,000) holds for a filter with kinds.

<a id="real-client"></a>**Clients that we did not write** read the [archive relay](api.md#archive-relay), in the module `relay` of the serve tests of `bigbrotr`: `strfry sync --dir down` takes the events by NIP-77 (`strfry_syncs_from_archive_relay`), and nak, a command-line client, sends `REQ`, `COUNT` and an `AUTH` (`nak_reads_it`). nak is the service `nak` of `compose.yaml`, which each call runs as a container of its own on the network of the host. The project has no image of nak, so the service is built from its release binary, version 0.23.0, pinned by its SHA-256. The strictest client is our own collect, as a second installation (`judged_by_collect`).

<a id="load-test"></a>
### Load test L

The load test answers two questions: does a queue between two stages hide a bottleneck, and does any copy get lost under pressure? Its setup and units are in [flow.md](flow.md#load-test): real sockets, real engines, the binary built with `test-dial`, the replay server serving the test corpus as relays, steps at 1, 10, 50 and 100 × live, memory judged on cgroup `memory.current` and on `oom_kill` = 0 as [the report](#load-report) counts it. The rows and their pass values are in [docs/EXIT.md#load-test](../EXIT.md#load-test). This section holds the harness and the tests that sit next to the rows.

Harness: `cargo run --release -p bigbrotr-replay -- loadtest --compose <file> --corpus <dir> <flags>` against a Compose stack; `tests/load/run <flags>` is the `tools/longrun` entry that runs it on the development host with the same flags and prints `rows_passed <n>`, and `tests/load/crash-drill --cycles 20` prints `acked_epochs_checked <n>`. `BB_CORPUS` names the copy of the test corpus that both read: with none they end with exit 2. The product binary has no test code. The copy rates of the rows (23.08 and 35 copies per event) are upper bounds: with aliases merged the test corpus has 9.69 sightings per event (measured).

<a id="load-flags"></a>**Flags**, one per test of the table below: `--rows <list>` (load test rows, default `0-5`; row 0 runs after every step and in rows 3 to 7 whatever the list; the steps run for a list that holds row 0, 1 or 2, and a list of other rows only runs no step); `--memory <size>` and `--relays <answer>` (the `bigbrotr.toml` of the stack; default `24GB` and the 2,000 replay relays); `--scale [--minutes N]` (5,000 relays, 2,500 of them answering, 1 × live; one step of N minutes, default 20; the whole test of v1.0 lengthens it); `--read-load [--through-serve]`; `--public-load`; `--quick` (10 minutes on a synthetic corpus generated on the spot). `gates/density/run` (job `density`) takes `--rows N` (the sightings of the month, default 10 G), `--max-hours H` (default 11: a step that does not fit in the time left is skipped and the report says `partial`) and `--db NAME` (the scratch database, default `density`); `gates/multimonth/run` (job `multimonth`) runs with no flags; `--quick` (2 months at 1/1,000 density), `--self-test` (`--quick`, then the checks of the harness) and `--sync-rows N` (the sightings of the history sync, default one month) are for its checks. Both write the same report with their rows.

<a id="load-rows"></a>**Rows 4 and 5 in a run.** The replay server plays 2,000 relays: 1,984 fed relays, which serve the test corpus live and hold nothing, and after them the 16 hostile relays of load test row 5 ([flow.md](flow.md#load-test)), one per mode, on a loopback address of their own. Each hostile relay holds a generated corpus of three blocks (from 20 h ago, the probe's ids held elsewhere of the last 24 h; from 60 days ago, deeper than the 30 days of `DepthLimit`; and of 2023) and 100 events of kinds 4 and 1059 that `p`-tag no key of the installation; the harness feeds every one of them to 10 fed relays, so the installation holds each id from another relay. `DepthLimit`, `IgnoreUntil` and the rate-limited host are `paged` relays, the others NIP-77 relays. A run does row 3 first when its `--rows` holds 3, on a stack of its own ([Row 3 in a run](#load-row3)), then row 7 when it holds 7, on a stack of its own too ([Row 7 in a run](#load-row7)), then the steps, then row 4, then row 6 ([Row 6 in a run](#load-row6)), then row 5, the last row (the idle pools are read after it). Up to row 5 the hostile relays are stopped, and `dormant` in the registry from the instant the stack is up (collect stops their actors at its next read of the registry), so the fed relays alone carry the steps and row 4. Row 4: 1 × live for 3 min, ClickHouse stopped for 60 s, 4 min more. Row 5 starts the hostile relays and makes them `active`: collect reads the registry every 30 s and gives each a new actor that starts from the probe ([collect.md#relays](collect.md#relays)), so every hostile relay is new to the one collect process of the run, with no failure wait from the rows before. Row 5: at 1 × live for the minutes of a step; the slow-reader relay, once it has a live subscription, gets a burst of 40,000 events of the last 100 s, past the live burst of the token bucket and its 16,384-event buffer; then the harness stops the hostile relays and feeds 1 × live for the same minutes, the baseline of the others' live p95. The stop and the start of ClickHouse in row 4 are the one function of the harness that stops and starts a container; a start it made is no memory error of row 2 only when the container ran with the start before it until the stop and had no OOM kill. Row 0 runs during rows 4 and 5 (`during` 4 and 5); during row 5 its `missing` leaves out the hostile relays, whose announced ids and false signatures no sighting may answer: row 5 judges them by its own clauses. With `--rows` that has no 5, the hostile relays stay stopped for the whole run.

<a id="load-row3"></a>**Row 3 in a run.** Row 3 runs first, on a stack of its own: its collect gets its own idle reading (the row `idle`, `during` 3) and goes `down` after it; the steps, row 4 and row 5 run on a new `up`. Why: row 1 judges collect at 1 × live with no history load, and a history session that closed `ok` on an empty window is never asked again ([collect.md#history-asks](collect.md#history-asks)), so history walked in the steps could not be walked in row 3. The 1,984 fed relays hold history ([History on disk](#history-store)): the fed relay of rank r (the order of the export's ranking: by sightings on the events of the files that the export reads, then by name) is a NIP-77 relay for an even r and a `paged` relay for an odd r, so history goes both ways; the 16 hostile relays stay stopped and `dormant`. The fed relays push the newest events of the history export at 1 × live, as in the steps, and the store holds the other events of the export: a pair comes live or from history, never both, and no relay holds an event before it pushes it. **Capacity.** collect starts at 18 requests a minute with a host (`net::addr::REQUESTS_PER_MINUTE`), and each relay has a host name of its own (`r<i>.replay.test`, `stack::relay_url`); it holds at most 12 history and audit sockets on one address ([collect.md#limits](collect.md#limits)), and the relays sit 32 to an address. A first `REQ` page and a request by ids carry at most 500 events; the rounds of a NIP-77 session after its `NEG-OPEN` take no request. So the layout gives, before the pages and the paces grow, min(relays, 12 × addresses) × 18 / 60 × 500 × the mean JSON of the store, plus the NIP-77 id bytes of the store over 3,300 s: with 1,984 relays on 62 addresses, 744 × 0.3 × 500 × 1,167 B = 130 MB/s, plus about 2.6 MB/s. The harness computes it before `up` and refuses a layout below 1.05 × the `bandwidth` (21 MB/s at 20 MB/s). The row starts at the first history request that a fed relay receives (a `COUNT`, a `NEG-OPEN`, or a `REQ` with `since` or `until` and a `limit` above 0) and lasts 3,600 s. Its measures: `live_p95_s` and `parts_max` as in the steps; `collector_memory_last_first` as in the scale test; `history_mb_s` is the rise of `bb_net_received_bytes_total` of every method but `live` from 300 s to 3,600 s of the row, over those 3,300 s, in MB/s of 10^6 B; `inserts_delayed` and `inserts_rejected` are the rise of `DelayedInserts` and `RejectedInserts` of ClickHouse `system.events` over the hour. At the end of the hour the fed relays refuse each new history request (`CLOSED` or `NEG-ERR`, `blocked:`) and still answer the `NEG-MSG` rounds of an open reconciliation and each fetch by `ids`, so the sessions in flight end: history never runs dry, and the served log would grow while row 0 reads it. Row 0 `during` 3 runs after the hour, once collect acknowledged an epoch past it: the copies of the served log as in the steps (its `live` and `req` lines: an id that a NIP-77 session announced is no copy, and a session that did not end `ok` leaves its window and the ids of its open piece to a later session, [collect.md#nip77](collect.md#nip77); the copy of step 3 of the probe, a `REQ` with `until` and `limit` 1 and nothing else, is a measurement of [collect.md#class](collect.md#class) that hands no copy to collect (`crates/net/src/actor/history/probe.rs`), so the relays log it as `probe`), and each `ok` history session of a fed relay against every event that its relay holds in the session's window, read from the store, but an id that a `neg` session counted unserved. With `--quick`, row 3 lasts 4 minutes on generated events (`created_at` over the 90 days before the live ones), and its settle time is the same part of the row as 300 s of the hour, 20 s, so the row has every measure. Open (`load.sh small`): with `--relays seeds:20` the 20 relays sit on one address, so 12 × 0.3 × 500 × 1,167 B = 2.1 MB/s (3.5 MB/s with 20 addresses) plus the NIP-77 ids of the store, below the 4.5 MB/s that the row reads at a `bandwidth` of 5 MB/s: the capacity check refuses that layout, and the same per-host budget bounds collect on 20 real seed relays.

<a id="history-store"></a>**History on disk.** One hour of history at 20 MB/s is 72 GB on the sockets, and a `tools/longrun` job runs in a scope of 8,000,000 KiB, of which the unsent live copies take up to 2.6 GB. So the relays of row 3 answer history from files, not from RAM. Each run builds the store in its `work` folder from its history export (DuckDB, the rows sorted by `created_at`, then `id`; `--quick`: the generated events in that order). DuckDB writes the history unsorted with a part number (whole hours, oldest first, a new part at each 1 GiB of lines, a quarter of its 4 GB), then sorts one part at a time into a file of its own; the build reads the parts in their order. One sort of the whole history ran out of the 4 GB (#1963): DuckDB 2.0 does not sort more of these lines than its memory. The run writes each file to disk (`sync_all`) before `up`, so its 30 GB do not reach the disk of the engines during the row, and removes it with that folder. At its start a run removes the `work` folders of earlier runs whose process is gone (the pid in `work/pid`): a killed run leaves about 50 GB, the export and the DuckDB spill with the store. The store holds the newest events of the export (but the live ones) until the least bytes that collect can take from them reach twice the length of the row at the `bandwidth` of the stack (2 h, or 8 min with `--quick`): each pair (relay, event) of a NIP-77 relay counts 64 B (one id in an `IdList`), each pair of a `paged` relay its JSON, and each event that no `paged` relay holds its JSON once (its body). So the hour cannot drain it at any split between NIP-77 and paged history. A line that `feed::read_line` skips is not held, and the lines of one id are one event on the union of their relays; a line before the line above it in that order stops the build. The files have records of fixed width, read with `read_at` of the standard library (the workspace forbids `unsafe`, so no `mmap`): `events.jsonl` (the JSON of each event as a frame carries it, `Event::to_json`, one line each in that order), `events.bin` (per event its offset, `created_at` and `id`), `pairs.bin` (per relay its pairs as `created_at`, `id`, event number, in that order), `relays.bin` (the number of events and the bytes of `events.jsonl`, then the first pair of each relay and the number of pairs) and `ids.bin` (`id` and event number, sorted by id). In RAM: the starts of `relays.bin` (8 B per relay) and nothing per event; the build holds 32 KiB per relay and the ids of 1/256 of the events at a time. A relay with a store answers `REQ`, `COUNT`, `NEG-OPEN` and `NEG-MSG` from it by the rules of the relay that holds its events in RAM: a filter reads the pairs of its window newest first, and in one second the lowest `id` first (the order of `newest_first`), and stops at its `limit`; an `ids` filter looks each id up in `ids.bin` and serves it when the relay holds it. A NEG set is the run of `pairs.bin` of its window behind the `NegentropyStorageBase` trait of the `negentropy` crate, read at each use: 0 B per item in RAM. A `NEG-OPEN` filter with more than `since` and `until` (collect sends only those) matches each event of its window and holds its set in RAM, as the relay with its events in RAM does. `Store::open` checks the length of each file against `relays.bin`; a read that fails inside `find_lower_bound`, which returns no `Result`, is kept and turns the answer into `NEG-ERR`. Any other read that fails answers `NEG-ERR` or `CLOSED`, never a part of the events. The reads run off the lock of the relay, so a cold read never holds a live push. A relay with a store answers `EVENT` with `blocked:` and its store never changes. `setup.history` of the report holds `events`, `pairs` and `least_bytes`. Measured (#1372 study): one corpus file of 2,616,019 events has 1,167 B of JSON per event and 17.9 pairs per exported event on its 2,000 top relays, and DuckDB exports it sorted in 31 s on 4 threads; from the page cache a random 44 B record reads in 0.72 µs (`pread`) and the items of a full NEG session (1,000,000 × 44 B) in 10.9 ms. At 20 MB/s that is about 13 to 18 M events and 27 to 33 GB of files, and about 50 to 65 GB in `work` while the export and its sort run (estimates).

<a id="load-row6"></a>**Row 6 in a run.** Row 6 runs on the stack of the steps, after row 4: the fed relays feed 1% above 10 × live (10.1 ×), because the row judges the writer rate that it measures, `live_x`, at least 10, and a feed of exactly 10 × measured 9.999 with collect keeping up (the edges of the window); after half the minutes of a step, so that the rebuild reads months that hold the events of the row, the harness starts `bigbrotr rebuild ids` ([cli.md#rebuild](cli.md#rebuild)) in a container of the image of collect with the admin URL of ClickHouse (the service `migrate`, `docker compose run --name <project>-rebuild`). The feed goes on to the end of the step, and on until the rebuild ends, at most two steps in all; a rebuild still running then is removed (`docker rm -f`), so it writes nothing into the rows after it. The window of the row runs from the start of the rebuild to its end, or to the end of the feed. Its measures: `live_p95_s` as in the steps, of the live copies first seen in the window; `live_x`, the events first seen in the window (`uniqExact(id)` of `sightings FINAL`, `src = 0`) a second, over 1 × live: the setup of the row; `rebuild_covered`, 1 when the rebuild ended with exit 0 inside the feed, so the window holds all of it, else 0. Row 0 `during` 6 runs after the feed, as in the steps.

<a id="load-row7"></a>**Row 7 in a run.** Row 7 runs on a stack of its own, after row 3 and before the steps, with ClickHouse data on an 8 GiB volume: the file `volume.img` (8 GiB, sparse) in the folder of the row in the run's `work` folder, so it goes with that folder at the end of the run and with the folder of a dead run (`remove_dead_work`). `tests/load/row7.yaml` gives ClickHouse `privileged` and an entry point that makes an ext4 file system in the file at the first start (`mkfs.ext4 -m 0`: no blocks kept for root, so the free disk of ClickHouse is that of the file system) and mounts it on a free loop device on `/var/lib/clickhouse` in the mount namespace of the container: no mount of the host changes, and the kernel frees the device when the container ends. Without `privileged` the start fails with its line, and the harness stops with it. The `bigbrotr.toml` of the stack adds `disk_free_min = "3GB"`, a written size, because the 10 GB floor of `"auto"` is above the volume: the history guard is at 5 GB of free disk, the collection guard at 4 GB, the engine refusal at 3 GB, of about 8.3 GB that the file system leaves free; and `since` = the first day of the month two months before the run, so `prune --before` that month passes its check of `since` ([config.md#prune](config.md#prune)). maintain writes the engine refusal from `disk_free_min` ([flow.md#disk](flow.md#disk)); its jobs are not in this build, so after `up` the harness writes `min_free_disk_bytes_to_perform_insert` = 3 GB on each table of the policy `record`, as maintain will. The row: the harness waits until every fed relay holds a live subscription (at most 600 s), then feeds two streams at once. The fill: events of 96 KiB of random characters of the base64 alphabet, which compress little, 200 a second, with `created_at` in the 3 months before the month of `since`, each on one fed relay but relay 0; live copies of old events are kept ([config.md#time-window](config.md#time-window)). The flood: relay 0 alone gets 450 new events a second, below its live token bucket of 500 ([collect.md#live](collect.md#live)); past the history guard it is read as every other relay ([flow.md#give-up-order](flow.md#give-up-order)). Relay 0 holds each event that it gets and answers a `REQ` or a NIP-77 session for the past with it, as a relay of the network does (the other fed relays hold nothing, as in the steps): a copy that a guard or the pause limit leaves unread in its socket comes back only by the recovery of the gap or by history ([collect.md#live](collect.md#live)), and row 0 judges that. Its store keeps the newest event first, and a new event goes in at the front in constant time, so 450 a second for the whole row cost no more than the first ones. Each second the harness reads the free disk of the volume (`free_space` of the disk `default` in `system.disks`), the `at` and `credit` of the PostgreSQL row `governor`, and which relays hold a live subscription on the replay side; `metrics.parquet` keeps the readings as the series `row7_free_bytes`, `row7_live_open` and `row7_credit`. A guard starts at the first reading under its value and ends at the first reading above its value plus 1/15 of `disk_free_min`, as in [flow.md#disk](flow.md#disk). The fill stops when the collection guard has held for 50 s (2 ticks, then 3 more), or after 1,800 s. Then `bigbrotr prune --before <that month> --confirm=<that month>` in a container of `migrate`, which drops the months of the fill; then the flood alone until the replay relays hold as many live subscriptions as at the last reading before the history guard (at most 300 s); then up to 120 s for the recovery of each gap; then row 0 `during` 7, once, of the copies of relay 0 from the start of the fill. Why relay 0 alone: the fill is older than the window of any recovery (`since` = the start of the gap less 120 s, [collect.md#live](collect.md#live)), and the events of a closed live id answer nothing, so a copy of the fill that a guard closes unread in a socket comes back by no path of collect (255,643 of them in a run whose chain was slow, 54 in one whose chain was not), and the prune drops its months; every relay is still in `gaps_not_req`. Its measures: `volume_bytes`, the size of the block device under `/var/lib/clickhouse` in the container (`blockdev --getsize64`): the setup of the row; `history_guard_reached` and `collection_guard_reached`; `credit_zero_ticks`, the governor ticks after the start of the history guard up to and with the first tick read that shows `credit` 0, counted from the times of the ticks (`at`), not from the readings: a reading that the engines do not answer leaves a tick unread, so each tick read counts the most ticks that fit since the tick read before it, or since the start of the guard, at least 9.99 s apart (the governor ticks every 10 s, later only after a tick that took longer; tokio fires a tick up to 5 ms late, and `at` is read in whole ms); so the count is never too low, and exact for a governor on time whose last tick before the guard was read; it is too high when a gap leaves room for more ticks 9.99 s apart than the governor wrote in it: each tick read that is after the start of the guard counts one for each whole 9.99 s since the later of the tick read before it and 9.989 s before that start (with no tick read before it, since 9.989 s before that start), and at least 1, so 2 from 19.98 s after that time and 3 from 29.97 s, also with every reading present (a late governor, as after a tick that took 20 s or 30 s), late ticks that no reading saw count as many as fit, and with the last tick before the guard unread the count runs from the start of the guard, one too many, also on time, when that tick came less than 10 ms times the ticks up to the next tick read before the start; with no tick that shows credit 0 the row has no count of ticks to credit 0, so it writes no `credit_zero_ticks` and does not pass (`report.md` says `credit 0 never`): a count of the ticks read would be a lower bound, which passes "at most 2" when the governor wrote fewer than 2 ticks after the guard started, as a governor that stops writing its row does; `live_lost_at_history`, how many fewer relays than at the last reading before the history guard held a live subscription at every reading from 2 ticks (20 s) after its start to the collection guard; `live_held_at_guard`, the most relays that held a live subscription at one reading from 2 ticks (20 s) after the start of the collection guard to its end; `inserts_rejected`, the `INSERT` queries into the record database that ended with the exception 243 (`NOT_ENOUGH_SPACE`) or 252 (`TOO_MANY_PARTS`) in `system.query_log` after `SYSTEM FLUSH LOGS`, not `RejectedInserts`, which a refusal for free disk leaves unchanged (measured on ClickHouse 26.8.59); `prune_freed_bytes`, the bytes on disk of the active parts of `events` and `sightings` of the months before the month of the prune (`system.parts`) before it, less after it, and 0 when the prune did not end with exit 0: the free disk is no measure of it, because it also grows when ClickHouse removes the parts that merges replaced, 8 min after the merge (`old_parts_lifetime`; a prune that removed nothing showed 2.26 GB so); `resume_s`, from the end of the prune to the first reading with as many live subscriptions as before the history guard, and with none the seconds to the last reading; `gaps_not_req`, the live sessions that ended `interrupted` from the start of the fill to the end of the prune with no recovery: a `req` session of the relay that started at or after the end of the live session, with no `limit`, whose `since` and `until` hold that end ([collect.md#live](collect.md#live), "Recovery after a gap"). Free disk that never falls under the history guard leaves the row `not run` with the lowest free disk read. `setup.row7` of the report holds `volume_bytes`, `disk_free_min`, `history_guard_bytes`, `collection_guard_bytes`, the first reading under each guard (`history_guard_ms`, `collection_guard_ms`), `credit_zero_tick_ms`, `live_before` and the line of the prune; `report.md` has a line for the row with the time and the free disk of each guard, credit 0, the live subscriptions before, lost and held, the rejected inserts, the prune, the bytes freed and the resume. The small machine (`--machine`) does not apply to the stack of row 7, whose disk is its own volume.

<a id="load-report"></a>**The report.** Each run writes one JSON document, `report.json` (its `flags` say which test it is), beside `report.md`, the text for people rendered from it, and `metrics.parquet`, in the folder `<git common directory>/loadtest/<UTC time>/` (`crash-drill/<UTC time>/` for the drill; `git rev-parse --git-common-dir`). That folder is shared by every worktree of the clone, so a report outlives the checkout of a `tools/longrun` job, and an acceptance script finds it from any checkout. The harness judges each measure with the values of `crates/replay/src/loadtest/pass.rs`, which a test holds equal to [docs/EXIT.md#load-test](../EXIT.md#load-test); `load.sh` reads that verdict and asks what it leaves out. The density job writes its report in `/work/scratch/density/<UTC time>/` instead, beside its run log and the keys it read, on the scratch disk that holds its engine; it writes no `metrics.parquet`: its time series are in `report.json`. The multimonth job writes no `metrics.parquet` either (its time series are in `report.json`). Its harness writes the report into `/work/scratch/multimonth/<UTC time>/`, beside its run log, its series and the keys it read. `load.sh` takes the newest report of the row and reads neither `flags` nor `partial`. So only the test of the row copies `report.json` and `report.md` into `loadtest/<UTC time>/`: a run with no flag whose report is not `partial`. A run with a flag (`--quick`, `--self-test`, `--sync-rows`) and a `partial` run leave nothing there.

```json
{ "format": "loadtest/1", "commit": "4e1a9c2d0b7f61e5a3c8d92b40f6e1a7c3b5d809", "build": "dev-4e1a9c2",
  "flags": "--rows 1-5", "started_ms": 1801796400000, "ended_ms": 1801801200000,
  "setup": { "memory": "24GB", "relays": 2000, "live_sockets": 2000, "connections": 3600, "bandwidth_bytes_s": 20000000 },
  "measures": [ { "row": "0", "step": 10, "name": "missing", "value": 0 },
                { "row": "0", "step": 10, "name": "skipped", "value": 0 },
                { "row": "1", "step": 10, "name": "live_p95_s", "value": 2.6 },
                { "row": "density", "name": "read_ms", "path": "tags", "parts": 30, "value": 21.4 } ],
  "oom_kill": { "collect": 0, "clickhouse": 0 } }
```

`commit` is the full commit of the build under test, so the report records which code a proof ran on. `oom_kill` holds, per container, the OOM kills of the run, no kill counted twice: the larger of two counts, each of which counts a kill at most once. The first is the `oom` events of the container on the Docker event stream, which the harness follows from `started_ms` to `ended_ms`; a follower that ends before `ended_ms` fails the run with its reason. The second is a sum over the starts of the container (one per raw `State.StartedAt`): per start, the larger, never the sum, of the largest `oom_kill` of the cgroup `memory.events` of that start and 1 when no step of the harness ended that start. The harness samples each container each second and once more at `ended_ms`: the `oom_kill` of its cgroup first, then its `State.StartedAt` and `State.Status`. A step stops and starts a container only through one function of the harness, which records the `State.StartedAt` of each start it makes (row 4 stops ClickHouse). No step ended a start when the next start is not one of those, or when it is the last start and at the sample of `ended_ms` its `State.Status` is not `running` or its cgroup cannot be read; such an end counts as a kill. When that cgroup read fails and the state read after it names a `running` start that no sample before named, the read was of the gap before that start: the harness reads the cgroup once more, after the state, and only this second read decides for the new start. Why (measured on Docker 29.10.1, #1368 and PR #1369): after an OOM kill of the main process and a start by the restart policy, the cgroup of the new start reads `oom_kill 0`, and Docker sets `RestartCount` to 0 on a stop and start. The cgroup of the killed start reads `oom_kill 1` for a short time and then is gone until the next start, so one kill can show in both marks of its start, and their sum would count it twice; it also shows on the stream, so the sum of the two counts would. The sample of `ended_ms` reads the cgroup because the other marks come late: the `oom` event reached the stream 0.4 to 4.7 s after the kill, and 4.6 s after it Docker still answered `running` with the old `StartedAt`; so a kill in the last seconds of the run shows in no other mark. The cgroup is read first: when it reads 0 after a kill, Docker has begun the next start, and the state read after it is `restarting` or has the new `StartedAt`. The second read: a state read waits while Docker ends and starts the container, so after a failed cgroup read it can answer `running` with the new `StartedAt` (16 of 16 kills measured). The start before already counts that kill as its end, and a count of the new start for that failed read would count the kill twice. Docker reports a start `running` only after its cgroup exists (the second read gave `oom_kill 0` each time), so a second read that fails is a kill of the new start. A failed read with a start that a sample before named needs no second read: the cgroup of that start was there and is gone. The stream is followed, not read at the end: the daemon keeps only its last 256 events. A run on staging makes no start and does not follow it ([docs/EXIT.md#run](../EXIT.md#run)); the harness does, because it makes starts: a kill of a child process after the last cgroup sample before a stop that the harness makes shows only on the stream. `containers` holds, per service of the stack, the container `Id` and the raw `State.StartedAt` at the start and at the end of the run, and at the end `State.Status` and `State.OOMKilled`. `corpus_skipped` counts the corpus lines not fed, by reason (`unread`, `too_large`, `invalid`, `ephemeral`, `no_relay`): collect records no sighting for them, so row 0 does not wait for one. The measure `skipped` of row 0 counts, per step, the copies that the replay relays did not send. The relays of the load test hold at most 2.6 GB of unsent copies over all their connections, so the memory of the harness stays bounded when collect reads less than a step feeds; with no room left a relay skips the copy, as nostr-rs-relay does for a subscriber that does not read ([flow.md](flow.md), "Stopping is safe"). A skipped copy has no line in the served log, so row 0 does not judge it: it is not `missing`, and the record does not hold it. `report.md` has the count in its step table and on the line of row 0. The bytes are shared, so a busy relay holds what the others leave: at 100 × live they hold 13.4 s of the copies of all 2,000 relays (measured on the corpus export of a full run: 16.73 copies an event, 1,000 B a copy), more than the copies of a live pause at its limit of 10 s ([collect.md#live](collect.md#live)). A relay skips only when collect is further behind than these bytes over all its sockets; then every relay skips. `setup` holds the shape of the stack: `memory` and `relays` as in its `bigbrotr.toml`, `live_sockets`, `connections`, and `bandwidth_bytes_s` (the `bandwidth` of that file in bytes per second, which row 3's history range is read against). A measure has `row`, `name` and `value`, and `step` (the × live step) or `during` (the row it ran in) where the table says so; a time is p95 or p99 as its name says; `value` is a number, or text for a stage name or a container id. The measures, by `row`:

| `row` | Measures |
|---|---|
| `0` | `missing`, `extra`; once per `step` and once `during` each of rows 3 to 7. `skipped` (the copies that the replay relays did not send, which neither count covers); once per `step` |
| `1` | at `step` 1: `collector_cores`, `clickhouse_cores` (p95 of 10 s samples); at `step` 10: `live_p95_s`, `chain_epoch_max` (the largest chain time over the epoch, a ratio), `parts_max`, `read_pauses` |
| `2` | `events_per_s`, `sightings_per_s`, `memory_errors`, `gives_way` (the stage, text) |
| `3` | `live_p95_s`, `collector_memory_last_first` (mean of the last 10 min over the first 10 min), `history_mb_s`, `parts_max`, `inserts_delayed`, `inserts_rejected`, each over the hour of the row ([Row 3 in a run](#load-row3)) |
| `4` | `sessions_not_ended_at_stop`, `resume_s`, `epochs_lost` ([below](#load-rows-measures)) |
| `5` | the clauses of load test row 5 in their order: `others_live_p95_change` (a ratio), `others_lag_s`, `sightings_false_sig`, `sightings_unserved`, `broad_filter_ok_sessions`, `leave_out_not_inconsistent` and `hide_not_inconsistent` (sessions of those two relays not `inconsistent`), `slow_reader_not_ended`, `slow_reader_missing`, `refuse_429_before_120s`, `rate_limited_over_limit`, `flood_pause_ends_max_hour`, `flood_live_closed` (1 or 0), `restricted_samples`, `restricted_absences`, `ignore_until_paged` (1 or 0), `depth_limit_paged` (1 or 0), `depth_limit_written` (1 or 0) ([below](#load-rows-measures)) |
| `6` | `live_x` (the writer rate over live, the setup of the row), `live_p95_s`, `rebuild_covered` (1 when the rebuild of the locator ran through the whole window of the p95: it ended with exit 0 inside the feed, else 0) ([Row 6 in a run](#load-row6)) |
| `7` | `volume_bytes` (the size of the ClickHouse data volume, the setup of the row), `history_guard_reached` and `collection_guard_reached` (1 when free disk fell under that guard during the row, else 0), `credit_zero_ticks`, `live_lost_at_history`, `live_held_at_guard`, `inserts_rejected`, `prune_freed_bytes`, `resume_s`, `gaps_not_req` ([Row 7 in a run](#load-row7)) |
| `idle` | `pool_bytes` per `pool` (`live`, `history`, `message`) and `during` (the last row on the stack of the steps; 3 on the stack of row 3, 7 on the stack of row 7): `bb_permits_bytes{pool}` of the `/metrics` of collect at the idle point of [flow.md#idle-pools](flow.md#idle-pools), once per run and once more on the stack of row 3, before the harness stops that collect; `collect_container` (text: the `Id`) and `collect_started_ms` (`State.StartedAt` in Unix ms) of the collect container (`docker inspect`), each per `at`: `start` (read after `up`, before the first step or row) and `idle` (read with the scrape). Every start of a process gives a new `StartedAt` (measured, Docker 29.10.1: a restart by the restart policy, `docker restart`, a stop and a start), and a recreated container a new `Id`. Not `RestartCount`: Docker sets it back to 0 at a `docker restart` and at a stop and a start (measured). The harness writes the four values as it reads them and compares nothing: `load.sh` requires them equal. The harness starts collect once per stack and never restarts it; a run of rows 0 to 5 has two stacks: row 3 first on its own ([Row 3 in a run](#load-row3)), then one for the steps, row 4 and row 5. Each of the two has its own reading of every value of this row, before its `down`, and then every value of the row carries `during` (3, then the last row of the run). A row that needs another stack (row 7: the 8 GiB volume) gets its own `up` inside its run, and its own reading of every value of this row before its `down`, with `during` 7: `start` is read after that `up`. No collect container at a reading, a scrape without the family or without one of the pools is a harness error, never 0 |
| `small` | with `--memory 3GB`: `collector_memory_last_previous` (mean of the last 10 min over the 10 min before) |
| `scale` | `relays`, `answering_relays`, `live_sockets` (the most relays of `relay_status` with socket `connected` at one reading, every 10 s), `live_sockets_min` (the fewest in the second half of the step), `revisit_relays` (socket `revisit`, at the reading of the most), `minutes`, `collector_cores`, `clickhouse_cores`, `collector_memory_first_bytes` and `collector_memory_last_bytes` (the mean of the first and of the last 10 min, or of each half of a shorter step), `collector_memory_last_first`; from the connection log of the replay relays (one line, in Unix µs, when a connection opens, first asks a live subscription and closes), per address: `address_live_max`, `address_other_max`, `address_opens_max` (in any second) and `address_breaches` (the counts over 32 live sockets, 16 other sockets or 4 opens; on the addresses of the relays that never answer only the opens). The server logs an event late by a different amount each time: from the client's `connect` or drop to the log line, p50 0.12 ms and at most 5.9 ms on loopback (9,600 connections at 320 opens/s beside 2,000 open sockets, host load 54 on 28 cores, measured, PR #1660). So the check takes a slack of 10 ms: a close counts 10 ms early but never before its own open, and an opens window is 990 ms |
| `read` | `point_clients`, `scan_clients`, `fed_sightings_per_s`, `fed_events_per_s`, `chain_p50_s` (the largest of the three phases; absent when a phase has no epoch, so the row is not run), `point_p99_ms` (`bb.event_by_id`, `bb.presence_of`, the `bb.relay` row) and `relays_of_event_p99_ms` (`bb.sightings_of`), each over the reads of phases 2 and 3, `writer_sightings_per_s` and `writer_events_per_s` (written while the scans run); per `phase` (1 writer alone, 2 with the lookups, 3 with the scans too): `phase_sightings_per_s`, `phase_events_per_s`, `phase_epochs` (the epochs of collect sealed in the phase: commit time less chain time), `phase_chain_p50_s` (absent with no epoch), `phase_point_p99_ms`, `phase_relays_of_event_p99_ms`, `phase_scan_p99_ms`, `phase_reads`, `phase_refused` (asks that `reader` refused at its 16 queries, asked again: their wait is in the latency) and `phase_failed` (counted at the 600,000 ms time limit of `reader`) |
| `public` | `anon_addresses`, `addresses_at_limit` (of the `anon_addresses`, those that got at least one 429), `addresses_one_48`, `writer_live_x`, `token_requests_per_s`, `operator_event_requests`, `operator_sql_requests`, `over_budget_requests`, `over_budget_other_status` (over-budget requests answered with any status other than 422, 429 or 503, 200 included), `over_budget_slower` (answered after their budget), `live_p95_s`, `read_pauses`, `operator_point_p99_ms`, `operator_503_busy` |
| `density` | `sightings_month`, `events_month`, `sightings_per_event`, `relay_share` (the share of the sightings on the relays of rank 1 to `top` of the test corpus bucket, `top` 1, 10, 100, 1000, per `source`: `bucket`, `profile`, `month`), `fill_s`, `fill_sightings`, `fill_events`, `chain_epoch_max`, `chain_p50_ms`, `chain_p99_ms` and `parts_max` (per `step` 1 and 10), `merge_quiet_s`, `parts_after_merge` (per `table`), `compaction_need_bytes` and `free_bytes` (the free disk before and at its low point during the `OPTIMIZE FINAL` of `events`; with `table` `sightings` for the second one), `read_ms` (p99) and `read_p50_ms` (per `path` of the `plan` names, `parts` 1, 10, 30, 100 and `mode` `cold` or `warm`), `optimize_final_s` (per `table`: the one `OPTIMIZE FINAL` of a full-density `events` partition, then the one of `sightings`; present when it ran), `import_orders` (a list of the orders run: `oldest-first`, `newest-first`), `import_unequal` (orders whose rows differ from the month written), `scan_peak_bytes` (per `view`: `bb.event`, `bb.sighting`), `scan_rows` (per `view`: the rows the scan returned; absent when it failed), `day_pass_s`, `rebuild_s` |
| `multimonth` | `months`, `backlog_cleared_s` (from the end of the sync until every month partition of `events` and `sightings` is back to its part count before the sync, in the time the engine ran: the merges of the engine, then the forced merge of each month, `OPTIMIZE TABLE ... PARTITION ... FINAL` one partition at a time, as the engine does once a month is 30 days quiet and maintain does on harm, [data.md#compaction](data.md#compaction); absent and `partial` when not within 48 h), `merge_quiet_s` (to the end of the last merge of the engine), `parts_above_before_merge` (the parts above the count before, then), `month_merge_s` (the forced merges), `peak_disk_need_bytes` (the largest bytes of the folders of the database during the sync and the backlog, less the bytes of its active parts at the end), `largest_partition_bytes` (per `table` and `partition`, at the end), `read_ms` (p99) and `read_p50_ms` (per `path` `event_by_id`, `sightings_of`, `presence_of`, `address`, `by_author`, `tags`, `by_time` and `relay_sightings`, warm and cold reads together, during the sync and the backlog; the first three through their `bb.*` views, the other five with the SQL of their rows of [api.md#read-paths](api.md#read-paths) on the tables; a read that fails counts at the time limit of the `reader` profile, 600,000 ms), `read_by_mode_ms` (p99) and `read_by_mode_p50_ms` (per `path` and `mode` `cold` or `warm`), `reads`, `reads_failed` and `reads_paused` (per `path` and `mode`; a read during a pause of the engines is not measured), `chain_epoch_max`, `chain_p50_ms`, `chain_p99_ms` (steps 2 to 5 of [flow.md#epoch](flow.md#epoch): events, then sightings and the four locators, then sessions, then the PostgreSQL `batch` row), `epochs_paused` (epochs not measured: the engine was paused), `optimize_hot_s` (the one `OPTIMIZE TABLE events PARTITION ... FINAL` of the month with the most sync rows, started when half of the sync rows are written, while the sync writes into that month), `optimize_chain_p95_ms` (the chain p95 of the sync epochs that ran while it ran) and `before_chain_p95_ms` (the same over as many sync epochs just before its start), `rewrites_over_replaced` (the `OPTIMIZE` statements of the backlog that started while a part that the rewrite before it replaced was still on disk: an inactive part of that table and partition in `system.parts` whose `remove_time` is at or before the end of that rewrite, the rule of [data.md#replaced-parts](data.md#replaced-parts); the backlog waits for them as maintain does, so this is 0), `sync_rows`, `sync_s`, `fill_s`, `free_bytes_low`, `events`, `sightings`, `restricted_events`, `profile_skipped` (corpus rows that are no Nostr event) |

<a id="load-rows-measures"></a>**The measures of rows 4 and 5.** Row 4: `sessions_not_ended_at_stop` judges the live sessions that started before the stop and did not end before it. Reading resumed at R: collect adds each pause of a live socket to `bb_net_read_pause_seconds_total` when the socket is read again, and R is the last 1 s sample of the first run of rises of that counter after the start of ClickHouse, each rise less than 10 s after the one before; a later pause of any socket is not of the stop. A session still `open`, or with `ended` later than R − 10 s, counts: the pause that ends a session lasts more than the 10 s of the pause limit ([collect.md#live](collect.md#live), rule 1). When none does, the sessions together claim the sum of R − `ended` (1 s more each, for the two reads of one clock), at least the seconds their sockets were not read; when that sum is below the rise of the counter over that run, each of them counts. With no such sample reading never stopped, against the row, and each live session that ran up to the start counts. With no live session of the stop the measure is left out. `resume_s` runs from the start command to the commit of the first `batch` row after it. `epochs_lost` counts the epochs acknowledged in the row before the stop whose sightings, each in the first epoch whose W covers its `first_seen`, are fewer when read after the start than when read just before the stop. Row 5: `others_live_p95_change` is the live p95 of the fed relays with the hostile relays over that of the baseline without them, less 1; `others_lag_s` is the live p99 of the fed relays with the hostile relays. The two inconsistency counts are the closed history sessions (`neg`; for the relay that hides from broad `REQ` answers too, `req` and `neg`) whose asked window holds a hidden event and whose status is not `inconsistent`. `slow_reader_not_ended` counts the live sessions of the slow-reader relay whose window holds an instant at which the relay dropped a live event; `slow_reader_missing` the events of its burst with no sighting on it, plus the pairs it served (live or in a history answer) with no sighting on it: row 0 for that relay. `refuse_429_before_120s` counts the upgrades less than 120 s after the one before, with no measure when collect never dialled the host; `rate_limited_over_limit` the refused requests after the first, with no measure when the host refused none. `restricted_samples` counts the `REQ` filters, on any relay of the run, whose `ids` name an event of kind 4 or 1059, plus the `samples` rows of those kinds; `restricted_absences` the history sessions of the restricted relay that end `inconsistent` or `violation`, plus those `samples` rows that are `not_served`. `ignore_until_paged` is 1 also when the relay was not probed: an unprobed class passes nothing. A clause with nothing to judge (no closed session that asked a hidden event, no dropped event, no live copy in a phase, no dial of the 429 host, no refusal of the rate-limited host) has no measure, so the row is `not run` with a note in `report.md`, never passed.

The density report adds `partial` (true when a step did not fit in `--max-hours` or failed), `partial_reasons` (one line per step cut) and `series`: `fill` (per block: rows, time, parts per table), `epochs` (per chain epoch: `step`, the INSERT times, `chain_ms`, parts per table, merges running), `merge` (every 10 s until quiet: parts, merges, free disk), `optimize` (free disk every second of each `OPTIMIZE FINAL`), `reads` (every timed read: `parts`, `path`, `mode`, `ms`).

The crash drill writes `crash-drill/1`: `format` (`crash-drill/1`), `commit`, `build`, `flags` (as in the load test report), `cycles` (one object per cycle: `cycle`, `load_s` (the seconds of load), `acked_epochs`, `present_epochs`, `judged_rows` (the live rows of the windows judged before the drop: of each relay those received before its `pinned` time at the kill, all of a relay with none), `lost_unsynced_bytes`, `cold_bytes_max` (the largest `bb_store_cold_bytes` of collect, read every 10 s during the load; `null` when no read gave one), `pinned_relays` (the relays whose cursor had a `pinned` time at the kill), `locator_gaps` (the acknowledged events that lack a row in one of the four locators, read after the next start of `collect`), `by_arrival_gaps`, `statistics_differences`, `invariants`) and `statistics_tables` (the tables compared with their rebuild, `author_kind` and `current` among them). A field that a later stage adds is `null` before it.

**The test corpus values of the reads.** The rows that judge reads "within 2 × the test corpus values" use the single-client p99 of [api.md#read-paths](api.md#read-paths), or the upper end of its measured range: `ids` 10.3 ms, `address` 36 ms, `by_author` 7 ms, `tags` 17.6 ms, `by_time` 3 ms, `relay_sightings` 13.5 ms. A path with no measured value there is reported and not judged.

Completeness (row 0), at every step: after the step the harness compares the served log of the replay server with `sightings FINAL` (methods `live` and `req`) by its own SQL, not through `doctor`; and for every `ok` history session it requires every event the replay server served in that session's window. A copy that a replay relay skipped is not in the served log; the report counts it ([the report](#load-report)). Its pass value is row 0 of [docs/EXIT.md#load-test](../EXIT.md#load-test).

Tests next to the rows. Their pass values are in [docs/EXIT.md](../EXIT.md).

| Test | Condition | Script | `tools/longrun` job |
|---|---|---|---|
| Load test rows 0 to 7 | [flow.md#load-test](flow.md#load-test): steps of 20 min on the replay server, row 3 for 1 h | `load.sh` | `loadtest`, `loadtest-v03` (rows 6 and 7) |
| Scale | 5,000 registered relays and 2,500 live sockets on the replay server, 1 × live, the computed `connections`; one step of 20 min | `load.sh scale` | `scale` |
| Smallest supported memory | load test rows 0, 1, 3, 4, 7 at `memory = "3GB"`, `--relays seeds:20`, units scaled ([config.md#init-tests](config.md#init-tests)) | `load.sh small` | none |
| Read load | the harness feeds the writer at 300 k sightings/s and 20 k events/s, the peak need of a history sync (measured, engine probe): collect of the test-dial build, fed by the replay relays with 15 copies of each event, because `replay` depends on `core` only ([dependency rules](#dependency-rules)) and cannot drive `store::Writer`; three phases of 20 min (`--quick`: 5) on one stack, the writer alone, then with 128 clients of the `bb.*` lookup views as `reader` (the reads of `event` and `relay show`), then with those and 32 clients of heavy SQL scans as `reader` | `load.sh`; the point reads through `serve`: `load.sh serve` | `readload` |
| Public load | `public` mode: anonymous reads from 1,000 sites, each at its limits, plus 10,000 addresses of one IPv6 /48, writer at 10 × live; during the load, one token request per second and `bigbrotr event` and `bigbrotr sql` from the operator | `load.sh public` | none |
| Full-density month | one month at 10 G sightings written and read on the engines; one `OPTIMIZE FINAL` of a full-density `events` partition; lookups at 1, 10, 30 and 100 parts; the month through export and import in several orders | `load.sh density` | `density` |
| Many months | 6 months at full density, then a simulated history sync that inserts into all 6 at once, with one `OPTIMIZE FINAL` of a month that the sync writes into; about 4.2 TB on `/work`, up to 4.8 TB at the peak of the history sync, and about 3 days of run (estimates: 597 GB per merged month at 9.69 sightings per event with every kind `full`, from the bytes per row of the full-density month, #523; the peak adds one `OPTIMIZE` of a month and the parts in flight) | `load.sh multimonth` | `multimonth` |
| Target disks | rows 0 to 4, the disk stall test of the engine probe and event-by-id p95 truly cold, on two mirrored SATA SSDs | `disks.sh` | none: the owner's host |

Reference measurements on the development disk: at 300 k sightings/s and 20 k events/s the chain took 0.59 s at p50 and 1.03 s at p95 (measured); point reads kept the writer at full rate up to 128 clients (measured); one large burst of writes stalled the host disk for 8 minutes (measured).

`tools/longrun` has one timeout per job (`density` 12 h, `multimonth` 96 h, `scale` 12 h, `loadtest` 12 h, `crash` 12 h; start values) and a stack size per job, so a multi-day run is not killed at the limit of a short one. <a id="longrun-idle"></a>The jobs of its set `IDLE` (`mutants`, `session-bytes`: the result holds no time, rate or memory value, and no step has a time limit against a live relay) run their own processes in the idle IO class, `nice -n 19 ionice -c 3`, so they read and write only while no other process waits for the disk. Every other job keeps the default IO class: the idle class would change the numbers that it measures. The class counts only where the scheduler of the disk honours it (`bfq`, `mq-deadline`); with the scheduler `none`, which `/work` of the development host has on 2026-12-21, it changes nothing.

The engines of `density`, `multimonth` and `write-path` write their data and the text log of the server to a folder of the run under `$BB_SCRATCH` (default `/work/scratch`), never to a Docker volume: the volumes of the development host are on `/data`, beside staging. `gates/engine-data.sh` makes the folder and removes it when the run ends, also after a failure or a signal; what a run left that was killed at once, the next run of the same job names and removes. Before anything starts, a run reads the free space of that disk and refuses to start under its start value: 5 TB for `multimonth`, 1.14 TB for `density` at 10 G sightings (110 bytes per sighting and 40 GB for the profile), 100 GB for `write-path`; `DATA_FREE_GB` sets another number. The harness writes 9.69 sightings per event, so a month of 10 G sightings has 1.03 G events: 465 GB of `events` and 52 GB of `sightings` merged (the bytes per row of [data.md#partitions](data.md#partitions)), and 498 GB more while `OPTIMIZE FINAL` writes `events` again (estimates).

A change of the write path or a new background job passes row 3 again with that job active: the harness seeds two closed days and keeps the rebuilds of their tables due through the hour ([closed days](#closed-days)). A red row does not block work in progress: it opens a `correctness` issue that goes ahead of the others, and it blocks the release tag.

```text
$ cat .git/loadtest/2027-02-02T0210Z/report.md        # the report of the last tools/longrun job loadtest
load test L · bigbrotr dev-4e1a9c2 · replay 5,000 relays · 2027-02-02 02:10Z
test   check                                          pass value   measured
row 0  10× live: served copies missing from record    0            0         ✓
row 1  10× live: live p95                             ≤ 5 s        2.6 s     ✓
row 4  clickhouse stopped 60 s: resume                < 30 s       11 s      ✓
scale  2,500 live sockets: collector memory last/first ≤ 1.1       1.03      ✓
read   128 point readers: writer chain p50            < 2 s        1.15 s    ✓
oom_kill 0 · first saturated stage: store (chain 61 % of the epoch at 100×)
```

<a id="crash-drill"></a>
### The crash drill

The chain promises that an acknowledged epoch is on disk. `kill -9` does not prove it, because the page cache survives the process. The drill mounts the ClickHouse data on LazyFS, which drops unsynced writes, and runs 20 cycles at 10 × live. LazyFS is no file system on which one call covers an epoch, so ClickHouse syncs each insert there; [the power-cut test](#power-cut) is that of the one call. The writer logs epoch ids and row counts outside the store. After each cycle the drill checks (pass values: [docs/EXIT.md#release](../EXIT.md#release)):

- Every acknowledged epoch is present, and `doctor`, read after the next start of collect with `epoch_journal` empty, shows 0 in every invariant (so its `epoch-cut` exception cannot pass a cycle without step 3.0 of the start). The cycle runs with cold months: the cold buffers hold bytes during its load. An epoch is present when it holds, for each relay, the rows received before that relay's `pinned` time at the kill (every row of a relay with none). Why: a cold row waits up to 300 s in RAM, and the epoch transaction keeps the relay's `pinned` at its oldest unwritten cold row ([flow.md#epoch](flow.md#epoch), "Hot and cold months"); a row at or after `pinned` can be in the page cache inside the window of an acknowledged epoch and still be dropped with no acknowledged epoch lost, and the start asks the relay again from `pinned`.
- Every acknowledged event has its row in `ids`, `by_time` and `by_author`, and one in `tags` for each of its single-letter tags: 0 locator gaps.
- With the job per insert day active, every statistics table equals a rebuild from the record (the rows of a step are synced before they go in place ([statistics.md#settle](statistics.md#settle)), and `derived_state` is written with `fsync_after_insert` and `fsync_part_directory`, so a checkpoint is never newer than its rows); `author_kind` and `current`, which maintain rebuilds when a kill cut their step ([statistics.md#sum-once](statistics.md#sum-once)), equal their rebuild; `by_arrival` has a row for every acknowledged body row. <a id="closed-days"></a>The statistics hold closed insert days only, and a day closes only after its UTC day has ended ([statistics.md#day-job](statistics.md#day-job)), so a drill of about an hour has no closed day of its own. So before its first cycle the drill seeds the two insert days before the day it starts: the example `seed_days` of the store test kit writes events that `bigbrotr-replay generate` makes, as sightings of the drill's replay relays, through `Writer::commit` as collect, each epoch sealed by a test clock on one of the two days, so its rows and its `batch` rows carry that `ins`; the first epoch of the drill's collect closes the second day. The drill then starts maintain, waits until the job has done both days (each `derived` row of a statistics table has `done_ins` of the second day), and only then starts its first cycle. After each kill it writes a boot id of its own into the checkpoint of the job row `repair`, so the next check of maintain sees a host restart and runs the repair in every cycle ([data.md#unclean-stop](data.md#unclean-stop)). Each cycle object also gives `statistics_rows`, the rows of the compared statistics tables at the check, read with `FINAL`: above 0 in each cycle, it shows that the comparison held rows (the issue that builds these checks adds it to the list of `crash-drill/1` above, with the code that writes it). Load test row 3 with the statistics jobs active needs their statements inside the measured hour, and two small seeded days take the job seconds. So the harness seeds the same two days, and through the hour it keeps a rebuild of every statistics table due: it queues the job row `rebuild:<table>` of each table again when the last one has ended. A rebuild reads the record of every closed day and writes its table again with the statements and insert settings of the day job, while the history load of the hour writes the record. So a job that slows the chain or fills the merge pool fails the row. The jobs do not fill the hour: maintain starts a due job only at its 10 s tick, the harness queues again only after the last rebuild has ended, and a job waits while `bulk` is not `may_start`. So the rule reads the statements alone, and it bounds the gaps between them. A job statement is a row of `system.query_log` with `query_kind` `Insert` and `type` `QueryFinish` or `ExceptionWhileProcessing`, whose `tables` holds a statistics table, its `_next` table or a working table of the day pass (measured on ClickHouse 26.8.59.11: the row of an `INSERT ... SELECT` holds its target and its sources in `tables`). A statistics table is a table of the sets of [statistics.md](statistics.md#v03); no locator is one, so an insert of collect into `by_arrival`, which the same migration adds, is no job statement. The rule names no user: maintain is the only writer of these tables ([statistics.md#day-job](statistics.md#day-job)), and the ClickHouse user of maintain differs by stack (`bigbrotr`, the admin user of `tests/load/compose.yaml`; `admin` in an installation). Its interval starts at `query_start_time_microseconds` and lasts `query_duration_ms`. The report of row 3 gives `stats_job_s`, the seconds of the hour inside the union of these intervals (a second in which two statements run counts once), and `stats_gap_max_s`, the longest time of the hour outside the union. The run counts as a run with the jobs active only inside the two bounds of [docs/EXIT.md#release](../EXIT.md#release): `stats_job_s` has a least value, so that the statements take a real part of the hour, and `stats_gap_max_s` a greatest value, so that they are spread over all of it. Idle jobs give 0 and 3,600, and jobs that run in one part of the hour only fail the second bound. Both bounds are estimates (start values) until a load run with the jobs measures them: one cycle is the rebuild of every table, seconds each on two small days, then up to 10 s to the next tick, and a pause of `bulk` makes a gap longer. A bound that working jobs miss moves there and in `load.sh`, with the measured numbers behind it. The report gives no wait time: no query log records a wait for the go-ahead, and the rule needs none.

Each cycle checks every epoch acknowledged since the first cycle, so a later loss of an earlier epoch is found too: its `acked_epochs` counts them, and the summary line names those of the last cycle.

The column "lost unsynced" proves that the drill really threw data away; `crash_drill::detects_a_lost_epoch` proves that it can fail. Fallback if LazyFS cannot run on the test machine: a hard power-off of a scratch VM.

```text
crash drill · bigbrotr dev-91c07ab · 20 cycles at 10× live · lazyfs on /var/lib/clickhouse
cycle  load      acked epochs  lost unsynced  cold held  pinned  present after restart  locators   statistics  invariants
1      3 min 12  96            2.1 MB ✓       48.0 MB ✓  12      96 / 96 ✓              0 gaps ✓   = rebuild ✓ 0 ✓
…
✓ 20 of 20 cycles · 2,914 acknowledged epochs · 0 lost · 240 pinned relays at the kills · 0 locator gaps · 0 statistics differences · 0 invariant violations
```

A cycle passes with cold bytes held (`cold_bytes_max` above 0), and the drill with pinned relays at the kills above 0 over its cycles. The text is a rendering of the drill's `crash-drill/1` document ([Load test L](#load-report)), which `crash.sh` reads.

<a id="power-cut"></a>
### The power-cut test

[`syncfs` in place of a sync of each insert](flow.md#one-sync) holds only if the file system and the kernel keep what they say when the power goes. LazyFS cannot show that: it takes the place of the file system. So `tests/load/power-cut/run` starts a scratch virtual machine (QEMU in a container, no root on the host, no privilege) with a kernel of its own, and in it the ClickHouse of `compose.yaml` on ext4 and on XFS over `dm-log-writes`. That device keeps each write with its data, in the order in which it became durable: what no flush covered is not there. ClickHouse takes epochs, each with 200 events in 4 months, one of them in 160 months, by the inserts of the chain in its order and the tables of the schema file; the caller of `syncfs` runs as a role does: another user, no capability, the folder mounted read-only. The log gets a mark at each acknowledgement. A cut is the disk made again from the log up to one point: at each mark, and at points between them. A fresh ClickHouse starts on it, every row of every acknowledged epoch has to be there, in the record, in the locators and in the tables of the views, and `CHECK TABLE` has to pass.

| Form | What it is |
|---|---|
| `history` | one `syncfs` after the bodies of an epoch and their arrivals, and one before its acknowledgement. Each cut is asked for the order too: no sighting and no session of any epoch stands without its bodies |
| `once` | the second one alone: a control. A cut in the middle of it must keep a session and take its bodies |
| `live` | the epoch whole in PostgreSQL on the same disk, its inserts with no sync, and one `syncfs` beside them now and then, which frees the journal: live. After the cut each epoch of the journal is sent again |
| `each` | ClickHouse syncs each insert into the record and into the locators. Only those are judged: `maintain` computes the tables of the views again after a start of the host ([data.md#unclean-stop](data.md#unclean-stop)) |
| `none` | no sync at all: a control. It must lose rows, else the cut cuts nothing |
| `replace` | `history`, and half of the rows of each partition go by `REPLACE PARTITION`, as in a prune |
| `merges` | `history`, and after a row of merges no `syncfs` at all until ClickHouse has removed the parts that they replaced, after 8 s in place of 480: as with no role running. Only ClickHouse syncs a merged part |
| `merges-bare` | the same with `min_rows_to_fsync_after_merge = 0`: the control of `merges`. It must lose rows |
| `exchange` | a new table goes in place by `EXCHANGE TABLES`, ClickHouse writes its definition again (a change of a setting to the value that it has), and PostgreSQL, on a file system of its own, says that it is there. The old table must not come back |
| `exchange-bare` | the same with no second write of the definition: a control. The old table must come back |

`errors` shows what the design of a failed call rests on: a write that fails is told once to each folder that was open before it, never to one that was opened later, and the call waits for a disk that hangs (`dm-flakey`, a suspended device).

Measured on 28 December 2026 with ClickHouse 26.8.73 and Linux 6.12, each form in a run of its own, by the scripts from which this test was made; cuts, and in how many of them a row of an acknowledged epoch was gone:

| Form | ext4 | XFS |
|---|---|---|
| `once`, asked for the acknowledged rows alone | 52, 0 | 52, 0 |
| `live` | 42, 0 (in 36 before the journal was sent again) | 42, 0 (36) |
| `replace` | 35, 0 | 35, 0 |
| `merges` | 28, 0 | 28, 0 |
| `merges-bare` | 4, 4 | 4, 2 |
| `none` | 13, 11 | 13, 13 |
| `each`, before ClickHouse synced its merges | 22, 9: the locators and the tables of the views | 22, 6 |

`tests/load/power-cut/run` itself, with the schema file as it is now and 10 epochs for each form, 8 for the last two (28 December, the first two rows and the last two 29 December):

| Form | ext4 | XFS |
|---|---|---|
| `history` | 38, 0 | 38, 0 |
| `once` | 38, 4 | 38, 4 |
| `live` | 30, 0 (24 before the journal was sent again) | 30, 0 (20) |
| `merges` | 22, 0 | 22, 0 |
| `merges-bare` | 22, 7 | 22, 6 |
| `exchange` | 16, 0 | 16, 0 |
| `exchange-bare` | 16, 9 | 16, 8 |

`exchange-bare` is what `migrate` would do for the table `kinds` with no second write: nothing that ClickHouse syncs follows its exchange. A statistics table has the insert into `derived_state` after it, which ClickHouse syncs before PostgreSQL says `ok`. On one disk that insert takes the exchange along: the same step with it and with no second write brought the old table back in 0 of 28 cuts, and in 17 of 28 with the disk `derived` on a file system of its own. With the second write it holds there too (28 cuts, 0).

In the 8 cuts that `once` lost, the acknowledged rows were all there. The session of the epoch of 160 months was on the disk and 60 to 170 of its 200 bodies were not, so nobody would ask for them again.

<a id="acceptance"></a>
### Acceptance checks

[docs/EXIT.md](../EXIT.md) asks what only a run on a real installation shows, and is the one home of the pass values. Each question has one script, `tests/acceptance/<name>.sh`. A script reads only the `--json` outputs of the product, its own SQL and the log of an independent client. The gate does not run it. The path is protected, so nobody makes a release green by changing the check. The same script is the simplest proof that a new install works.

`lib.sh` holds what the scripts share: the installation of a candidate from the artefacts of CI, side by side with staging, and the checks of a run (`oom_kill`, restarts, rejected inserts, the live oracle). A script names the tools that it needs and fails with one line that names a missing one. Tools that the development host lacks are installed there; none is part of the image.

The oracles. A check that reads only what the product writes cannot see what the product never wrote. So the record is judged against an independent source, `tests/acceptance/oracle/oracle.py`: a client with no BigBrotr code (Python standard library only: its own WebSocket client, NIP-01 id and BIP-340 signature check).

- Live: the oracle opens two sockets to each of the first 5 relays of `config/tracer-relays.txt`, each socket with its own live subscription, and logs `(relay, socket, id, receive time)`. A pair `(relay, id)` is judged only when both sockets of that relay got the event and the two receive times are at most 2 s apart; the time of the pair is the earlier receive time. The receive time of a socket is the first time that socket logged the id as a live event (after the `EOSE` of its subscription, over all its reconnects); later copies do not count. A pair that one socket did not get, or got more than 2 s after the other, is "relay diverged": it is not judged, so it is not missing, not found later, and not part of the covered share. "Relay diverged" is its own count; it has no pass value and does not fail the row. With no judged pair, the check cannot judge and fails. Why two sockets: a relay may serve a different set of events on each connection, or send one late on one of them ([census.md](census.md#write-probe), "Why a second connection"), so one socket cannot tell a collect miss from a relay that diverged. Measured on the 65-minute run of build e097943 (#528): 669 of the 721 missing pairs came from `wss://relay.ditto.pub`, which did not send them on collect's socket while collect read it, or sent them while collect reconnected and reached the oracle 5 to 15 s late; in the same hour collect got 1,462 live events of that relay that the oracle never logged. The other 52 were the defect of #588. After the run, the oracle reads `sightings`, `sessions` and `relays` with its own SQL. A judged pair inside a live session of that relay counts as found only by a sighting with method `live` (or `live_auth`), because the first-seen time is the one fact that a later `req` cannot fetch again; a judged pair found only by another method is its own count, "found later by req", with pass value 0; the covered share is the share of the judged pairs.
- History: for 20 real relays of at least 5 software families, a paged `REQ` walk of a random sub-window of at most 1 h inside one `ok` `req` session over a closed window: every id it returns is in the record of that relay. A sub-window of a covered window is covered too, and a walk of 1 h at most keeps the oracle from taking hours on the address it shares with the record it judges.
- NIP-77: on at least 5 real NIP-77 relays (strfry and at least one other implementation), a walk of a random sub-window of at most 1 h of one `ok` `neg` session, run within 15 minutes after the session ended (sessions picked by `ended`, newest first; a session with `missing` above 100 is not taken): every id of the walk is in the record of that relay or in the `unserved` of the session ([collect.md#nip77](collect.md#nip77)); every id of the record that the walk does not return is on the session's `have` side, or is an older version of a replaceable or addressable event, or is named by a kind 5 that the relay serves, or has expired (NIP-01 lets a relay drop old versions). Bytes: the session column `bytes` over `remote_ids`, summed over all `ok` `neg` sessions with at least 10,000 remote ids: what the relay sent, so its `NEG-MSG`s, its `COUNT` answers and the events of the spot checks (at most 20, and 40 for each month of the session), and not the bodies asked by id ([data.md#session-bytes](data.md#session-bytes)), at most the start value of [docs/EXIT.md#release](../EXIT.md#release). The study "NIP-77 share" measured 64.0 B per id on a first sync of 735 relays ([collect.md#nip77](collect.md#nip77)).

Software families. The scripts take the family of a relay from the fixture `tests/acceptance/data/families.tsv` (relay URL and family, from the newest NIP-11 `software` of that relay in the test corpus, built by [the project tool](#corpus-tool)); a relay that is not in it is `unknown` and counts toward no family.

Runs on staging. `run.sh start LENGTH` writes `RUN_START` (Unix ms) and the commit (the label `org.opencontainers.image.revision` of the image that collect runs, Artefacts) into the run folder; `run.sh check LENGTH` counts only what was written since then, through its own SQL, so a record left on the same volumes by an earlier run counts for nothing. The invariants come from the `bigbrotr.doctor/1` document ([cli.md#doctor](cli.md#doctor)). One length differs from another only in what needs time ([docs/EXIT.md#run](../EXIT.md#run)). A merge never stops a run: it ends on its build. If a run fails, the fix merges and the run starts again from zero.

<a id="staging"></a>
### The soak on staging

The staging instance ([deploy.md#staging](deploy.md#staging)) runs the newest green build of `dev` all the time, with every relay of the registry. A new green build replaces the old one.

The lead reads the soak each day (`status`, `doctor`, the alerts, the oracle results) and opens one issue per defect, with the label `correctness`. So slow defects (memory growth, refusals, drift) show while the code is young, and nobody waits for them.

The soak gates nothing: no merge and no tag waits for it. Its measures (the refusal measure, the dedupe window sizes, the session bytes per day, the share `f`) are reports; the 7-day run sets the start values from them. The runs of [docs/EXIT.md#run](../EXIT.md#run) use the same stack, one at a time: the build of the run replaces the soak for its time, and the soak goes on after it.

<a id="mutants"></a>
### Mutation tests

No coverage threshold. Before `1.0.0` each line of a critical path gets one mutation result: `cargo mutants` runs as entries of the `tools/longrun` job `mutants`, never as one run over a moving `dev`. A surviving mutant is a result, not a failure: `cargo mutants` exits 2, and `tools/longrun` records the entry as done and posts its `MISSED` lines in one comment on the issue that `--issue` names, #3082 (its result, below): each line is a test to write, not a percentage to raise. A mutant whose tests run past its timeout (exit 3) is a result too, with its `TIMEOUT` line (the result of an entry, below); a baseline that fails (exit 4) is a failure.

```text
$ cargo mutants -p bigbrotr-store -f crates/store/src/ops/prune.rs --in-diff stage.diff -j 2 --shard 0/2 --sharding round-robin --cargo-test-arg=--lib --cargo-test-arg=--test=ops
MISSED crates/store/src/ops/prune.rs:42:17: replace < with == in Month::parse
48 mutants tested in 41m 12s: 1 missed, 43 caught, 4 unviable
```

**An entry.** `tools/longrun add mutants <commit> [--base <commit>] --issue N <file>...` queues the entries of these files at `<commit>`. It refuses a `<commit>` that `git merge-base --is-ancestor <commit> origin/dev` does not accept (the job runs the `compose.yaml` and the build scripts of that commit), and each `<file>` that is not a file at `<commit>` (a directory, a glob, a missing path). It puts each file in its test set (the table below; a set is of one crate, because a test binary name belongs to one crate), lists the mutants of each set at `<commit>` (`cargo mutants --list`; with `--base`, `--in-diff` of `git diff <base> <commit>`), and queues ⌈n / n_max⌉ entries for a set of n mutants, `--shard K/N --sharding round-robin` with K from 0 to N − 1: each holds at least one mutant, and a set with no mutant queues nothing. So nobody types a shard, a glob or a test set. One `add` queues its sets in the order of their first file in the command. Entries run one at a time, in the order they were queued, and a job of another name, due or queued, runs before the next entry, so a job of the load test waits at most for the entry that runs. Each entry runs in a checkout of its commit, on engines of its own (the `compose.yaml` of that commit as the Compose project `bigbrotr-mutants`, on ports of their own, removed with their volumes at the end; never the shared engines, which every gate and worktree loads), with `-j 2` and no `--timeout`: `cargo mutants` then runs the baseline with no limit and gives each mutant 5 times the baseline test time T, and the 12 h of the job end a hang of the baseline (a `failed` entry, below). The tests are the unit tests of the crate and the test binaries of the set only. A narrower test set can turn a caught mutant into a survivor, never a survivor into a caught one: a survivor of such an entry is a test that the mechanism's own tests lack.

**The result of an entry.** An entry leaves the queue only at its result line, so a dead runner loses nothing: the next start runs it again. Each entry posts one comment on the issue of `--issue N` (#3082): its state, the commit, the files, the shard, the counts (tested, caught, missed, timeout, unviable) and its `MISSED` and `TIMEOUT` lines. A comment over the 65,536 characters of a GitHub comment goes out as several, cut at line ends; an entry whose comment cannot be posted is `failed`. The states:

- `ok`: exit 0, 2 or 3.
- `timeout`: the 12 h of the job ended an entry of 2 or more mutants after its baseline and at least one of its mutants ended (the outcome of each, with its time, is in `mutants.out/outcomes.json`). It is queued again as its two halves, the round-robin shards K and K + N of 2N, each with at least one mutant.
- `failed`: any other exit, a baseline that fails included; an entry that the 12 h ended before its baseline ended, or before one of its mutants ended (a hang of the engines, the build or a test, or a baseline so slow that no mutant fits: each half would meet it again); an entry of one mutant that the 12 h ended. It opens or comments on the issue `longrun/mutants failed`, which names the entry to queue again after the fix.

So a split ends: each half is smaller, an entry of one mutant is never split, and an entry that tested nothing is never split. The tool never queues a shard of no mutants. The base of a file moves only when each mutant of its set is in an `ok` entry (the first entry or a half of it).

A `TIMEOUT` line is a mutant whose tests ran past 5 × T: a hang, or a survivor slowed by a load spike (on this host T of one test binary has varied over 5 times: `census_epoch` 96 s and 778 s). Its entry is `ok` and its mutant does not run again, so it needs an answer like a `MISSED` line.

**The size of an entry.** n_max = ⌊2 × (36,000 − T) / (b + T)⌋, with T one run of the test set (the baseline), b the build of one mutant and 2 the jobs at once: an entry ends in 10 h of the 12 h of the job when each of its mutants runs its whole test set once. It is not a worst case: a hang runs 5 × T, and a load spike makes T longer; such an entry can reach the 12 h, and the `timeout` state above splits it. Measured on the development host on 2026-12-18 (load 41 to 50, the `/work` disk 99.7 % busy, PR #1734; builds from the v0.1 mutants run of #528):

| Test set | Files | T | b | n_max |
|---|---|---|---|---|
| `core`, every test | every file of `core` | 15 s | 11 s | 2,768 |
| `net`, every test (`bandwidth` 128 s) | every file of `net` | 180 s | 43 s | 321 |
| `store`, writer and chain: `census_epoch`, `chain_1` to `chain_5`, `collect_lock` | `writer.rs`, `writer/`, `chain.rs`, `chain/` | 1,204 s | 73 s | 54 |
| `store`, operations: `ops` | `ops/` | 822 s | 73 s | 78 |
| `store`, migrate: `migrate`, `schema` | `migrations/` | at most 464 s | 73 s | 132 |
| `store`, the rest: every test binary but `census_epoch`, `chain_1` to `chain_5`, `migrate`, `ops` and `schema` | every other file of `store` | at most 696 s | 73 s | 91 |

Every test of `store` takes 2,519 s (n_max 25). `chain_5` came later: 26 s of the 1,204 s are the sum of its first six tests on 2026-12-24 (load 55, engines with their data in memory). The tests of `store` wait on the `/work` disk: on a hosted runner `chain` (before its split into `chain_1` to `chain_4`) took 74 s and `ops` 101 s. A new measure of T (engines with their data in memory, `--test-tool nextest`, faster tests) changes only the last column.

**The scope.** The critical paths are the files of the critical crates `core`, `net`, `store` and `query`, but the two files below. A file stays when it holds a mechanism of [Mechanisms that need an independent review](#critical), or when a check of [docs/EXIT.md](../EXIT.md) is judged by what it writes. Four groups stay by the second rule only:

- `doctor` (`crates/store/src/ops/doctor.rs` and `ops/doctor/`, 248 mutants): its exit 0 judges the install, the restore and the upgrade.
- `crates/store/src/migrations/schema.rs` (109): it writes the text of `migrations/clickhouse/SCHEMA.md`, which the gate holds to the views of `views.sql`.
- `crates/core/src/metrics.rs`, `crates/net/src/metrics.rs`, `crates/store/src/metrics.rs` (8): the registration of the metric families and their labels; the check of a run counts connections from a metric.

An entry takes the lines of its files changed since the base (`--base`); the base of a file is the commit of its last ok entries (the commit in their comments), and the first commit when it had none. Before `1.0.0` the entries are queued on the head of `dev`: `--base`, and the files in the critical paths that `git diff --name-only <base> <commit>` names. Left out (mutants at `ab924532`, 129 of 5,234), with no mechanism of that list and no check to judge:

- `crates/store/src/ops/progress.rs` (66): the progress bar on stderr.
- `crates/store/src/testkit.rs` (63): the test kit (the feature `testkit`), not product code.

The first round has no base: 5,105 mutants at `ab924532`.

<a id="quality"></a>
## Code quality rules

| Rule | Check | Why |
|---|---|---|
| No `unsafe` | `unsafe_code = "forbid"` | cryptography is in `secp256k1` and `sha2`; nothing else needs it |
| No warnings | clippy `-D warnings` in T0 | a warning ignored today is a bug tomorrow |
| One way for each result | review | two ways drift apart |
| No dead code, no useless option, no layer with one user | clippy; the cargo lint `unused_dependencies = "deny"` of the root `Cargo.toml`; the simplify sweep | each option is one more state to test |
| A comment says why, never what | review | the code says what |
| No Nostr bytes in logs, issues, commits | log helpers take ids; the log test | the bytes come from strangers |
| Exact dependency versions, one list | `[workspace.dependencies]` with `=x.y.z`; `cargo audit` | see [Dependency policy](#dependencies) |
| Code size recorded | product and test lines per crate at a release against the estimate | see [Code size](#code-size) |
| PR size | one whole piece; no line limit; a fresh reader reads every PR ([LOOP.md](../LOOP.md)) | a mechanism split over PRs is read in pieces that each look right |
| No unreviewed commit | a commit after the last "Review:" comment of a PR gets a review of the diff since that comment before the merge train takes it; a plan PR with a commit after its last review gets the plan review again; the one escalation rule is written in `DECISIONS.md` and read by `tools/merge-train` | a fix for a red gate or a conflict is where logic changes under pressure |

- MSRV is the pinned toolchain (1.100.1, edition 2024), also written in `rust-version`. It rises only by the owner, in its own commit: `rust-toolchain.toml` is a core file (`tools/profile`). One compiler to test. Those who build with a distribution's Rust install rustup.
- Lints: the default set with `-D warnings` plus the restrictive lints of the root `Cargo.toml`, each with its product risk beside it, and `clippy.toml` (`unwrap`, `expect` and `panic` allowed in tests). `print_stdout` is allowed only in `crates/bigbrotr/src/cli`, the one output type. Not `clippy::pedantic`.
- Every `Cargo.toml` carries the SPDX licence field `MIT OR Apache-2.0` (through `license.workspace = true`).

<a id="dependencies"></a>
## Dependency policy

Each dependency is other people's code in the hot path, and a shared lockfile is the first collision point between parallel branches.

- Exact versions (`=x.y.z`) in one `[workspace.dependencies]` list. A new dependency needs a row in `DECISIONS.md` and the `deps` lock. A crate of the workspace that starts to use a dependency already in that list changes its own `Cargo.toml` and the `dependencies` lines of its `[[package]]` entry in `Cargo.lock`, which Cargo writes: that needs the `deps` lock too, as every change of `Cargo.lock` (`ROADMAP.md`, the lock table; the `DECISIONS.md` row of `core::verify`), but no `DECISIONS.md` row, because the tree gains no crate. Updates happen in the periodic sweep, or at once in a dedicated issue for a security advisory.
- The set for v0.1 and v0.2: `tokio`, `tokio-tungstenite` (rustls), `tokio-rustls` (no default features; a normal dependency of `net` only: `dial` does the TLS handshake of a `wss` dial itself, so the message limit sits between TLS and tungstenite and `tls_ms` is timed apart; `tokio-tungstenite` already builds the crate, so the tree gains no crate), `futures-util` (no default features, the features `sink` and `std`; a normal dependency of `net`, and of `serve` for the archive relay: `StreamExt::next` and `SinkExt::send` are the only read and write of a `WebSocketStream`, and `tokio-tungstenite` already builds the crate with these features, so the tree gains no crate), `rustls`, `webpki-roots` (the trust roots, compiled in: the static musl binary has no dependable system store, and every host gets the same result, [collect.md#dial-guard](collect.md#dial-guard)), `idna` (URL rule R4: an IDN host becomes punycode by UTS #46, which the standard library does not do, [census.md#url-rules](census.md#url-rules)), `socket2`, `hickory-resolver`, `serde`, `serde_json`, `sha2`, `secp256k1` (schnorr), `negentropy`, `clickhouse`, `tokio-postgres`, `toml`, `clap` (derive), `tracing`, `tracing-subscriber`, `bytes`, `hex`, `rand`, `blake3`, `prometheus-client`, `schemars` (the JSON Schema of each document, generated from its Rust type, [cli.md#json-contract](cli.md#json-contract)). Dev: `proptest`, `nostr` (no default features; the reference of the tests only: the differential test of `admit`, `nip19`, `sign` and `scrub`; never a normal dependency). No `nostr-sdk`: its 0.45.7 relay pool delivers through broadcast rings that drop messages under load, which is why the actor is BigBrotr's own.
- <a id="admission"></a>**Admission rules.** A crate joins only if it passes all four: **maintained** (a release in the last 12 months, start value); **small** (few crates added to the tree, counted with `cargo tree -e normal,build` over the current set; a smaller crate wins unless it costs our code more); **no network at build** (no build script that downloads; a C library is built from vendored source, as `ring` already is); **licence** that lets the binary ship as `MIT OR Apache-2.0` (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0). Its `DECISIONS.md` row exists before the issue that adds it can be claimed. A crate that pulls `thiserror` in transitively is allowed: the rule below is about our code (`tokio-tungstenite` already pulls it in).
- Additions planned with their release, each with its row in `DECISIONS.md` (checked by the four rules on 2026-12-10; the crates added to the tree are measured over the v0.2 set):

| Need | Crate | Release | Crates added (measured) | Licence |
|---|---|---|---|---|
| HTTP client of notify and the heartbeat | `hyper` (client, http1), `hyper-util`, `hyper-rustls` (webpki roots) | v0.3 | 13 | MIT; Apache-2.0 OR ISC OR MIT |
| Shell completions | `clap_complete` | v0.3 | 1 | MIT OR Apache-2.0 |
| Free space of a folder, the mount that a path is on and the uid of the process, for `config check` and `config env`; `syncfs`, for [the one sync](flow.md#one-sync) | `rustix` (no default features: `fs`, `process`, `std`) | v0.3 | 3 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| Object-store client of backup | `rusty-s3` (signs requests; the bytes go through the `hyper` client) | v0.3 | about 12 over `hyper` | BSD-2-Clause |
| Compression of the backup files | `zstd` (vendored libzstd) | v0.3 | 3 | BSD-3-Clause |
| `gzip` of an answer, for a client that reads no `zstd` | `flate2` (no default features: rust_backend) | v0.10 | 5 | MIT OR Apache-2.0 |
| Unicode normalization (NFKC) of the search analyzer | `icu_normalizer` | v0.9 | 0: `idna` already pulls it in | Unicode-3.0 |
| Character classes of the search analyzer | `regex` (no default features: std, unicode-age, unicode-gencat, unicode-script) | v0.9 | 3 in the binary, 0 in the lock file | MIT OR Apache-2.0 |
| X.509 parser of the census (`ssl` check, `certs`) | `x509-cert` | v0.5 | 7 | Apache-2.0 OR MIT |
| MMDB reader of the census | `maxminddb` | v0.5 | 3 | ISC |
| HTTP server stack of serve | `axum` (no default features: http1, tokio, matched-path), on the `hyper` of notify | v0.6 | 7 over `hyper` | MIT |
| OpenAPI generator | `utoipa` | v0.6 | 2 | MIT OR Apache-2.0 |
| SOCKS5 client of collect and the census (overlay networks) | `tokio-socks` | v0.5 | 3 | MIT |
| Regular expressions of the test `schema::no_trail` (a dev-dependency of `store`) | `regex` with the features `perf` and `unicode` | v0.2 | 3 (`memchr` and `regex-syntax` are in the tree) | MIT OR Apache-2.0 |

  The session cookie MAC uses keyed BLAKE3, already in the set.
- No `thiserror`, no `anyhow`, no metrics facade, no ORM, no MCP crate (agents use the official ClickHouse MCP server, [api.md#mcp](api.md#mcp)).
- `cargo audit` runs on every push to `dev` (T2) and every night (T3). An advisory opens an issue at once. Two advisories (RUSTSEC-2026-0224, RUSTSEC-2026-0232) were verification caches in Nostr crates.
- From v0.7 each release ships an SBOM of the dependencies and a signed build attestation ([deploy.md](deploy.md#signed-releases)).

<a id="code-size"></a>
## Code size

Code size is a record. At a release a comment on its issue gives the product Rust lines per crate (tests and generated files excluded) against the estimate of [The workspace](#workspace) and [What each release adds in code](#per-release). A crate above 1.5 × its estimate becomes a simplification target with a written reason. Beside them, the comment gives the test lines per crate (the crate's `tests/` directories and `#[cfg(test)]` modules); a crate whose test lines are above 3 × its product lines (start value) becomes a target of the `Tests:` sweep, with the reason written (tests that repeat one property, tests of trivial code). No test is removed for the number alone. The total estimate is the last column of [What each release adds in code](#per-release): about 76,950 lines of product Rust up to v0.10, `replay` and web templates excluded, × 1.5 uncertainty (estimate), the sum of the crate rows of [The workspace](#workspace) and of what later stages add to the crates built so far; about 45,950 with v0.3 built (estimate). The first measurement is the v0.1 close; the rows of the crates that exist are their counts at `ab924532`.

<a id="lanes"></a>
## Lanes

A lane is a set of paths. Lanes do not share files, and a lane takes at most its `lane_cap` of `tools/project.json` in workers at a time ([DECISIONS.md](../../DECISIONS.md#code-and-process), lane capacity). In a lane of cap 2 or more a defect (the label `correctness`) has one place above the cap, and the diff of an open PR of another lane does not hold the lane for it. A bundle holds one place in each lane of its first issue, and of each other issue in it; in the phase `build` an issue of the same large feature brings its lanes in, each with room. In a lane a `correctness` issue goes before any other issue: the next free place of the lane takes the oldest one, with its bundle; the place above the cap takes it alone. While it waits only for that place or for a lock, it stops no other lane ([DECISIONS.md](../../DECISIONS.md#code-and-process), fixes first). <a id="reporter-lane"></a>A reporter issue (`flaky: <test>`, `ci/tests failed`, `longrun/<job> failed`) has the `Lane:` line that its reporter wrote, and the label `critical` for a critical lane: the one lane of the files of its failing tests, or of the path that the job needs, as `tools/next --lane` names it (the file of a test: the root file of its test binary, then the module files that the test path names). With two lanes, no lane or no test (`ci/checks failed`), it has no line, and its lane is the lane of the path its fix touches. A shared interface has one owner lane. Files outside every lane change only under a lock. The process around lanes is in `AGENTS.md` and `docs/LOOP.md`.

| Lane | Paths | Owns | From |
|---|---|---|---|
| gates | `gates/` | studies and their results; the project tools `gates/seeds/`, `gates/corpus/` | v0.1 |
| measure | `crates/replay/`, `tests/load/` | replay server, load test report | v0.1 |
| core | `crates/core/` | the event, `Admitted`, URL rules, permits, the documents | v0.1 |
| net | `crates/net/` | dial guard, actor, codec, REQ walk, NIP-77 client and server set | v0.1 |
| store | `crates/store/` | the writer and chain, dedupe, governor, lookups, `sql`, the relay map, the census writer, `StoreCmd`, the test kit | v0.1 |
| store-schema | `migrations/`, `deploy/clickhouse/`, `crates/store/src/migrations/`, `crates/store/src/pg/rows/`, `crates/store/tests/schema/`, `crates/store/tests/migrate.rs` | the migrations (tables, users, `bb.*` views), the ledger and `migrate`, the settled-DDL tests, `SCHEMA.md`, the coordination row functions | v0.1 |
| store-ops | `crates/store/src/ops/`, `crates/store/tests/ops/` | compaction, the repair, `doctor`, `scrub` (`OpsCmd`) | v0.1 |
| app | `crates/bigbrotr/` | the CLI, the configuration file, `init`, render, status, alerts, `maintain`, keys | v0.1 |
| deploy | `crates/bigbrotr/src/deploy/`, `crates/bigbrotr/tests/deploy/`, `config/`, `compose.yaml`, `Dockerfile`, `deploy/collect.yaml`, `deploy/maintain.yaml`, `deploy/observe/`, `deploy/proxy/`, `deploy/staging/`, `tests/upgrade/` | Compose, the image, `config env`, the shipped lists (`config/`), staging, the test builds of a push run | v0.1 |
| collect | `crates/bigbrotr/src/collect/`, `crates/bigbrotr/tests/collect.rs`, `crates/bigbrotr/tests/collect/` | the scheduler, admission, the collect wiring | v0.1 |
| census | `crates/census/`, `deploy/census.yaml` | relay state, checks, NIP-66 format | v0.3 |
| data | `crates/jobs/` | job SQL, the day job, rebuilds, the graph job | v0.4 |
| data-io | `crates/query/src/export.rs`, `crates/bigbrotr/src/{export,import}*` | `export`, `import` | v0.4 |
| serve | `crates/query/`, `crates/serve/`, `deploy/serve.yaml` | the query core; the API, `openapi.json`, access, the archive relay | v0.4 |
| web | `crates/pages/`, `crates/serve/src/place/`, `crates/serve/src/web/` | the pages, their HTML and their text | v0.6 |

| Lock | Paths | Why |
|---|---|---|
| plan | `ROADMAP.md`, `DECISIONS.md`, `docs/ARCHITECTURE.md`, `docs/EXIT.md`, `docs/spec/`, `plan/` | the plan changes with a decision row; a piece deletes its chapters of `docs/spec/` with none ([AGENTS.md](../../AGENTS.md)) |
| deps | `Cargo.toml`, `Cargo.lock` | the lockfile is the classic collision point; `rust-toolchain.toml` and `.cargo/` are core files, the owner's |
| ci | `.github/workflows/` | decides what green means; the CI issue holds every `ci.yml` change of a wave |
| process | `tools/next`, `tools/status`, `tools/longrun`, `tools/publish-issues`, `tools/signs`, `.github/ISSUE_TEMPLATE/`, `.github/pull_request_template.md`, `.github/ruleset-dev.json`, `.github/ruleset-main.json` | the process files outside the core: the run changes them, one PR at a time |
| docs | `README.md`, `AGENTS.md`, `docs/LOOP.md`, `docs/CODEMAP.md`, `docs/guide/` | hand-written references and the user pages, outside the lanes; a lock path is a prefix, so `docs/` would also take `docs/spec/` |

The `collect` lane exists from v0.1, because the v0.1 tracer builds the `collect` role in its paths; the longest path wins, so a file under `crates/bigbrotr/src/collect/` is never lane `app`, a file under `crates/store/src/ops/` is lane `store-ops` and a file under `crates/serve/src/web/` is lane `web`. The paths of a sub-lane are its source folder, its tests, and the committed schema of each document whose type it defines. A path is a folder or one file, never a pattern, and `crates/store/schemas/` holds files of `store` and of `store-ops`, so each schema file of `store-ops` is listed by name. The process tests of the `collect` role are `crates/bigbrotr/tests/collect.rs`, or the folder `crates/bigbrotr/tests/collect/` when they are several modules; `crates/bigbrotr/tests/common/` stays in lane `app`, whose tests use it too. `crates/store/tests/migrate.rs` holds the tests of `migrate`, so it is a path of `store-schema`. A PR that gives a sub-lane a document, or a test file outside its folders, adds the path. A lane that carries more than about 80 agent hours in one phase is split by paths into sub-lanes. Each shared entry point of two sub-lanes is created by one contract issue before the sub-lane starts: `StoreCmd` with an empty `OpsCmd` (store, store-ops, store-schema), the clap tree with `config env` (app, deploy), the router with an empty web router (serve, web). A later issue that must change a shared file names both lanes on its `Lane:` line. `docs/CODEMAP.md` is under the `docs` lock in this table and in the locks of `ROADMAP.md` ([ROADMAP.md](../../ROADMAP.md#locks)), which `tools/next` reads.

**A lane orders the work and bounds no change.** A pull request changes what the best form of its issues needs, in any lane, with every caller, test and text that follows, the sections of `docs/spec/` that it makes untrue and the `Cargo.lock` of a harness under `gates/` too. Any other file under a lock changes only under its lock.

<a id="critical"></a>
## Mechanisms that need an independent review

A PR that touches one of these gets the `critical` label in any lane, and a reviewer who did not write the code reviews it. Beyond that, each mechanism gets one review against this specification by a reviewer who did not build it.

<a id="review-rule"></a>**The review.** When its piece is done, a reader who did not build the mechanism reads it against this section and the sections it cites, and writes a comment on #944: `Record review: <mechanism>: no must-fix` (or `must-fix`), `Head: <commit>`, `Paths: <path> …`. The newest comment of a mechanism holds for a release while it says `no must-fix` and each of its paths exists at its commit (`git cat-file -e <Head>:<path>` exits 0; a wrong path would show no difference) and `git diff --stat <Head>..<tag> -- <Paths>` prints nothing; else the mechanism is read again ([docs/EXIT.md#days](../EXIT.md#days)).

The record path:

- The write chain, the watermark and the epoch transaction (`chain`).
- Verification: `admit`, the `Admitted` type, the signature fingerprint, the reject reasons (`verification`).
- The dedupe map and "no sighting before its body" (`dedupe`).
- URL rules and the relay identity (`url-identity`).
- Backup and `backup verify` (`backup`); restore, `reconcile` and the identity sequences after a restore (`restore`).

The rest:

- REQ walk rules, sessions, spot checks and coverage claims (`walk`).
- NIP-77 client and server, the sample proof, transitions (`nip77`).
- Byte permits, the governor, the refusal class (`permits`).
- The alias test (`alias`).
- `scrub`, compaction and the exact `bb.*` views (`views`).
- The job per insert day, its replay rules, the coverage tables (`day-job`).
- Every parser of bytes from a relay or a reader (`parsers`).
- The dial guard (`dial-guard`).
- Access modes, tokens, the signed cookie, trusted proxies, the two reader users, the request budget and the quotas (`access`).
- Output escaping in the templates (`escaping`).
- Key loading and signing with the identity key and the probe key; the NIP-85 key derivation (`keys`).
- A migration; the release and signing workflow (`release`).
