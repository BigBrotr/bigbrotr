<a id="code"></a>
# Code, modules and tests

This file specifies how the repository is built: the roles and processes, the crates and their public interfaces, the dependency rules and their machine checks, errors, logs and metrics, the test strategy from a unit test to the load test, the tests and exit checks of each release, the gate and the CI tiers, code size, the dependency policy, the lanes, and the mechanisms that need an independent review. The flow control and the write chain are in [flow.md](flow.md); the data model in [data.md](data.md); Compose and resources in [deploy.md](deploy.md). The release train is in `ROADMAP.md`; the exit table of each release is in [docs/EXIT.md](../EXIT.md).

Two lessons shape this file. An earlier Rust design had 268,896 lines, 49.5% of them (133,170 lines) for one durability rule (measured); BigBrotr writes the same function with an at-least-once chain of a few hundred lines and records the code size crate by crate at each release close. The crawler of the test corpus held Rust objects across the FFI and reached 27 to 54 GB of resident memory (measured); no test had seen it, because no test ran under load with a memory limit. So the test plan has the load test and the crash drill at the top, not only unit tests, and every release is judged against a source of truth that the product does not write.

Release: v0.1 to v0.10, as in [What each release adds in code](#per-release).

<a id="roles"></a>
## Roles and processes

One binary, `bigbrotr`, has four roles that run as separate processes, plus the one-time `migrate` command and the CLI. The word is "role": the same program in another job; a Compose "service" is the container.

| Role | Does | Writes | ClickHouse user | Release |
|---|---|---|---|---|
| `migrate` | applies the numbered migrations of both engines, then exits 0; refuses a schema newer than it knows | schemas, users, grants | `admin` | v0.1 |
| `collect` | actor per relay, admission, dedupe, writer and chain, scheduler, governor; the only writer of the live record | `events`, `sightings`, `sessions`, `relays`, `transitions` (v0.5, from audit sessions), chain lookup tables (`id_index`, `tags`, `by_time`, `by_author`, `by_arrival` from v0.4); `checks` rows of its new connections (`method = collect-v1`, v0.3, [collect.md#backoff](collect.md#backoff)); PostgreSQL `batch`, `cursor`, `wanted`, `marked_day`, `governor`, `relay_status` | `collect` | v0.1 |
| `census` | the only executor of the relay life cycle: validation steps 1 to 3, the `open` + `read` check, health, the dormant re-check (v0.3); discovery, the alias test, every check, the write probe, NIP-66 signing and the delivery of every own event when enabled (v0.5) | its own tables of [census.md#storage](census.md#storage) (`rounds`, `checks`, `docs`, `certs`, `ip_info`, `alias_tests`, `relay_latest`, the `relays`, `hosts` and `relay_state_log` copies; its own 10 s epochs, same writer module); PostgreSQL `relay`, `candidate`, `host`, `endpoint`, `relay_state_log`, `job`, `own_events`, `own_event_send` | `census` | v0.3 (minimal loop); v0.5 (complete) |
| `serve` | HTTP API, web interface; later the archive relay; all on the query core | nothing | `reader` for token requests, `reader_public` for anonymous requests | v0.6 |
| `maintain` | compaction, backup, the alert rules with the notify URL and the heartbeat, scrub, the repair after an unclean stop (v0.3); jobs per insert day, rebuilds, coverage tables, `keep` (v0.4); `relay_health_day` in its day job (v0.5, lane `data`, [data.md#census-derived](data.md#census-derived)) | derived tables (SQL inside ClickHouse), backup files, the alert state | `admin` | v0.3 |
| CLI | short commands: status, doctor, relay management, reads, backup, restore, prune, import, keys | PostgreSQL registry (`relay add`, `block`; `relay alias` from v0.4); jobs | `reader` for reads; `admin` for restore, scrub, reconcile, prune, import | v0.1 |

Rules:

- One role per process, one process per container. Each role has its own memory limit; a panic in `serve` does not stop collection; `serve` restarts without touching the sockets. All the hot path (actors, admission, dedupe map, writer, chain, scheduler, governor) stays in `collect`, because the dedupe map and the byte permits cannot cross a process boundary without hiding the bottleneck the governor must see.
- The roles never call each other: no RPC, no internal port, no queue. They talk through PostgreSQL rows; the table below names the writers of each.
- One `collect` per database: `collect` takes a PostgreSQL advisory lock at start and exits with code 1 if another process holds it ([collect.md](collect.md)).
- One executor of relay state: only `census` writes `state` and `health`. `collect` reads the registry and keeps only its socket backoff; it never writes relay state. From v0.3 it writes the outcome of each new connection as a `checks` row through its writer, and the census judges those rows with its own by their time ([census.md#reading](census.md#reading)). The census role runs from v0.3, so no handover between two executors exists.
- The record of events and sightings has one writer type, `store::Writer`, and it accepts only `Admitted` ([The Admitted type](#admitted)). `collect` owns the live writer. A bulk import runs the same writer in the import job, only when the governor row shows headroom, with fsync off and one sync at the end ([flow.md](flow.md)). The engine permissions enforce the rest: `census` has `INSERT` only on its own tables and the `relays`, `hosts` and `relay_state_log` copies, never on `events`, `sightings`, `sessions` or `transitions`; `collect` has `INSERT` on `checks` and never on `relay_state_log`; the reader users have none.
- The governor runs inside `collect` and writes a governor row to PostgreSQL every 10 s. `maintain` and the import read it before each heavy step and treat a row older than 30 s as "no headroom" ([flow.md](flow.md)).
- `maintain` runs `scrub --sample 100000` (start value) once a day, at the hour for heavy jobs, as one heavy step on the governor's go-ahead; its result is the scrub line of the status page, and a wrong row raises `ScrubFailed` ([flow.md#alerts](flow.md#alerts)). A scrub of every row runs only by hand (`bigbrotr scrub`).
- `maintain` evaluates the alert rules every tick from the status rows of every role ([flow.md#alerts](flow.md#alerts)). One code path fills `bigbrotr status`, `/v1/status`, the status page and the notifications to the secret file `notify_url`; it writes the result to `alert_state`. `maintain` also sends the heartbeat to the secret file `heartbeat_url` every 5 minutes while the verdict is not `fail`, so a dead host is seen from outside by the absence of heartbeats.
- An internal error ends the process: `panic = "abort"` in the release build. Compose restarts the role, recovery is the designed one ([flow.md](flow.md)), and the alert fires. A process with a dead chain task and a live socket loop is worse than a restart.

| PostgreSQL row or table | Written by | Read by | For |
|---|---|---|---|
| `relay`, `candidate` | `census` (validation, life cycle); CLI `relay add` (a candidate), `block`, `alias <url> --of <url> \| --none` (v0.4: a user transition with reason `operator`, [data.md#canonical](data.md#canonical)) | `collect`, every 30 s | which relays exist and their state; a change takes effect without a restart |
| `batch`, `cursor` | `collect`, in the epoch transaction | `collect` at start; status; `reconcile` | live watermark and history progress, never ahead of the data |
| `wanted` | `collect` | `collect`; the governor | ids announced by NIP-77 without a body |
| `governor` | `collect`, every 10 s | `maintain`, import; `serve`, CLI `status` | engine headroom and the stage summary |
| `marked_day` | `collect` (a skipped locator insert); `maintain` (the repair after an unclean stop) | `maintain`; `query` (open marks) | insert days to rebuild; a marked day makes a miss answer "index incomplete" |
| `job`, `derived` | CLI, `maintain`, `census` (discovery positions) | `maintain`; `serve` | work to do and the checkpoint of each derived table |
| `own_events`, `own_event_send` | `census` (NIP-66), `maintain` (NIP-85, v0.10) | `census` (delivery), `serve` (the relay interface, v0.9) | the events this installation signs, exact bytes, and their delivery; they survive a restart |
| `relay_status` | `collect`, at the 10 s tick for the relays whose values changed; `collect` and `census` for the pause after a refusal ([collect.md#backoff](collect.md#backoff)) | `serve`, CLI `status`, `collect`, `census` | the per-relay status and the shared refusal pause, also with ClickHouse down ([flow.md#status](flow.md#status)) |
| `alert_state` | `maintain`, every tick | `serve`, CLI `status` | firing and resolved alerts with their severity, the last delivery to `notify_url` and `heartbeat_url` ([flow.md#alerts](flow.md#alerts)) |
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

Decided in other files and only linked here: Compose shape and profiles, laptop engines, migrations as a one-time service, health checks, overlay profile names ([deploy.md](deploy.md)); epoch length, read indexes in the chain, the delivery guarantee, behaviour with ClickHouse down, SIGTERM drain ([flow.md](flow.md)).

Release: v0.1 (collect, migrate, CLI); v0.3 (maintain, the minimal census); v0.5 (the complete census); v0.6 (serve).

<a id="workspace"></a>
## The workspace

One Cargo workspace, one binary, nine crates. Each crate is a compilation unit, a review area and the path of one to three work lanes. Each library crate exports its own group of clap subcommands; the binary joins them. Where one crate holds two lanes, one contract issue creates the shared entry point first ([Lanes](#lanes)), so no file is shared between two lanes.

| Crate | Responsibility | Public interface (sketch) | Lane | From | Lines: measured, else estimate |
|---|---|---|---|---|---|
| `core` | types that cross lanes; strict parse and verification of an event; per-kind policy; byte permits; canonical URLs; the refusal class; NIP-19 and coordinates; the relay life cycle rule; the documents that the CLI and HTTP share; signing and the NIP-85 key derivation; the graph, the ranking and the walks (`rank`, v0.10). No network, no disk, not async. | `Event`, `EventId`, `PubKey`, `Kind`, `RelayId(u32)`, `SessionId(u64)`, `RelayUrl`, `Window`, `Class`; `Received`; `parse`; `verify::{admit, stored, signature, Admitted, Reject}`; `session::{Status, UnknownStatus}`; `Method`; `Level`, `KindPolicy`; `permit::{Pool, Permit, Credit}`; `url::canonical`; `refusal::{Refusal, Pause}`; `nip19::{decode, Input, Coordinate}`; `relay_state`; `doc::{StatusDoc, EventDoc, SightingsDoc, RelaysDoc, RelayDoc, …}`; `sign::{Signer, derive_service_key}`; `rank::{Graph::from_pairs, power, scale, walks}` | core | v0.1 | 3,674 (measured; old estimate 2,550) |
| `net` | everything that talks to a relay: dial guard, one actor per relay, the per-address table, message codec, live, REQ walk, NIP-77 client, validation steps 1 to 3, SOCKS5, AUTH, sending signed events, the `User-Agent` | `dial::Guard`; `addr::Table`; `actor::{spawn(relay, url, Limits, Pool, Sink) -> Handle, Handle, Report, SessionEnd, Sink}`; `msg::{RelayMsg, ClientMsg}`; `walk::Walk`; `neg::Client`; `neg::ServerSet`; `validate`; `publish(url, bytes) -> Ack` | net | v0.1 | 7,472 (measured; old estimate 3,800) |
| `store` | ClickHouse and PostgreSQL for the record and its safety: migrations, the writer and the chain, the dedupe map and its fallback read, the governor, `doctor`, `scrub`, `reconcile`; the registry rows; backup with its manifest, `backup verify`, restore; `prune`; compaction; the repair after an unclean stop; the reader users and the `bb.*` views (migrations); the key reads behind `event` and `relay` (the `bb.*` lookup views); `bigbrotr sql`; the census writer; the test kit | `Store::connect`; `Coordination::connect` (PostgreSQL alone: the status rows); `StoreCmd`; `writer::{Writer, Epoch, Transition, SessionRow, CursorMove}`; `chain::run`; `dedupe::{Map, Seen, KnownId}`; `governor::{run, decide, Signals, State}`; `ops::{OpsCmd, backup, restore, compact, prune, doctor, scrub}` (lane store-ops); `migrations`, `schema`, `pg::rows` (lane store-schema); `lookup::{event, sightings, presence, relay, relays, sessions, address_counts}`; `census_reads` (the reads of the census and of `relay add`: `Store::{census_relays, state_log_heads, due_candidates, census_rows, rounds, canary_counts}`), `Coordination::{host, url_host, count_url, pause_url}` (the connection budget of a host, and of a URL with no relay row); `sql::run(statement, format)`; `pg::{collect_lock, relay_id, relay_host, relays_to_collect, commit_epoch, cursor, wanted, marked_day, job, own_events, governor, relay_status, alerts}`; `canon` (the relay map, its dictionary and `relay alias`); feature `testkit` (`TempDb`) | store, store-schema, store-ops | v0.1 | 16,194 (measured; old estimate 7,900) |
| `query` | the query core for the CLI, the API, the web and the relay: read paths, budgets, cursors, presence and denominators, the statistics questions mapped to their tables, the cut and `as_of`, the arrival walk, the resolver of the web box; NIP-50 later | `Query::{meta, event, events, count, sightings, coverage, relay, relays, checks, sessions, author, stats, rank, status, config, resolve}`; `Filter`, `Budget`, `Page`, `Cursor` | serve | v0.4 | 6,100 (old estimate 2,600) |
| `serve` | the read surfaces: HTTP with OpenAPI, web pages, access modes, tokens, the signed cookie, quotas; later the archive relay | `ServeCmd`; `http`; `web`; `access`; `relay` (with own events); `rank_from` (the walk graph of the run, at most 2 requests at once) | serve, web | v0.6 | 6,550 (old estimate 2,800), plus web 4,450 |
| `census` | the life cycle loop and validation (v0.3); discovery, the alias test (validation step 4), checks, write probe, NIP-66 build and the delivery of own events (v0.5); it calls `net::validate` for steps 1 to 3 | `CensusCmd`; `cycle::run`; `monitor::Check`; `nip66::build`; `own::deliver` | census | v0.3 | 6,300 (old estimate 2,700) |
| `jobs` | heavy and periodic work on derived data under the governor: jobs per insert day and their replay rules, rebuilds, the coverage and removal tables, import, export, `keep`, `refetch`, graph | `JobsCmd`; `stats` (SQL files); `io::{IoCmd, import, export, keep, refetch}`; `graph` (the ranking run, v0.10); `nip85` (the own events of a run, v0.10) | data, data-io | v0.4 | 8,900 (old estimate 3,800) |
| `replay` | fake relays on real sockets, with hostile modes and a served log, for tests and the load test; never in the binary or the image | `bigbrotr-replay` CLI with `loadtest`; `Server::spawn(Config) -> Handle`; `Hostile`; `ServedLog` | measure | v0.1 | 8,232 (measured; old estimate 400, a server alone) |
| `bigbrotr` | the binary and its library: CLI, `init`, reading of `bigbrotr.toml`, the text renderers of the documents, status and the alert rules, the `maintain` loop, keys; in `src/collect/` the `collect` role that joins net and store, the admission stage, the scheduler | `config::{Config, Derived}`; `init`; `render`; `status`; `alerts`; `maintain`; `key`; `collect::{run, admit, scheduler}`; `main.rs` | app and deploy; `src/collect/` in lane collect | v0.1 | 12,039 (measured; old estimate 4,200) |

A crate that exists has its product lines measured at `ab924532` (2026-12-19: after the cleanup #1672, before #1670 and #1671), as the v0.1 Close report counted them (#528): a code line is a non-blank line that does not start with `//`; product lines are the lines of each `.rs` file under `crates/<crate>/src/`, and of `build.rs`, up to the file's first `#[cfg(test)]` that opens an inline `mod … {`; test lines are the rest of those files, every `tests.rs`, every file under a `src/**/tests/` folder and every file under `crates/<crate>/tests/`; the fuzz projects, `gates/`, migrations and SQL are not counted. A crate not built yet has its old estimate × 2.34, the factor of [What each release adds in code](#per-release); the web pages keep the estimate of [web.md](web.md), since no web line is measured yet. The rows sum to about 67,250 lines without `replay` (never in the binary) and without the web; the product at v0.10 is about 76,950 lines of Rust, the last column of [What each release adds in code](#per-release), which also holds what later stages add to `core`, `net`, `store` and `bigbrotr` (about 9,700, not split by crate); uncertainty × 1.5 (estimate). Job SQL under `crates/jobs/sql/` (the analytics tables of v0.8 included) and migrations are not counted.

Release: v0.1 (core, net, store, replay, bigbrotr); v0.3 (census); v0.4 (query, jobs); v0.6 (serve).

<a id="per-release"></a>
### What each release adds in code

| Release | Crates and modules added | Product lines added (measured, else estimate) | Product lines at the close (estimate) |
|---|---|---|---|
| v0.1 + v0.2 | `core` (parse, verify, levels, permits, URL rules, refusal class), `net` (dial, actor, live, REQ walk, NIP-77 client with `remote_ids`, per-address table), `store` (writer, chain, dedupe map, governor, doctor, scrub, reconcile), `bigbrotr` (CLI skeleton, config, status; `collect`, admission, scheduler with the spot checks, the `restricted` set and the live pause rule), `replay` | 26,705 (measured; old estimate 11,400) | 26,705 |
| v0.3 keep | `core::{nip19, relay_state, doc}` (the v0.3 documents); `net::validate`; `store::{ops::{backup, prune, compact}, lookup, sql, canon}`, the registry rows, the relay map (the identity map until aliases exist), the repair after an unclean stop, the locator rebuild, the reader user and the base views; `census` (the minimal loop with the canary); `bigbrotr::{init, render, alerts, maintain, key}` (`key`: the identity key file that `init` makes; `status` with the verdict and the setup gaps), collect's `checks` rows, the live-first socket rule, the commands `event`, `relay show` (with `--checks`), `relay list`, `sql`, `backup`, `backup verify`, `restore`, `prune --before` | 19,250 (12,674 merged; old estimate 5,700) | 45,950 |
| v0.4 read | `query` (all but search, with `as_of` and the coverage of each document); `jobs` (job per insert day, statistics and coverage tables with their failed windows, rebuilds, import, export, `keep`); the `by_arrival` locator; `core::doc` (the v0.4 documents); the commands `author`, `coverage`, `stats` (all but `delay`), `query`, `export`, `import`, `relay alias` | 12,300 (old estimate 5,250) | 58,250 |
| v0.5 observatory | `census` (discovery, alias test, every check, write probe, NIP-66, own events and their delivery); `net::{socks, auth}`; `core::sign`; `jobs::io::refetch`, the removal causes, the second statistics set (`delay_first`, `relay_lag`, `relay_removal_month`); `store::ops::prune` (by kind, author, id, provenance); the commands `key`, `relay check`, `stats delay`, `refetch`, the monitor-only installation | 7,350 (old estimate 3,150) | 65,600 |
| v0.6 surfaces | `serve` (HTTP, OpenAPI, access, tokens, cookie, quotas); the web pages (3,700 lines of Rust and templates, counted apart); the `reader_public` migration | 4,200 (old estimate 1,800) | 69,800 |
| v0.7 stable | no new module: v0.7 settles the formats and reviews | 0 | 69,800 |
| v0.8 analytics | the five analytics questions in `query` and their documents; the monthly runner of the four month tables and the `absence_pairs` step in `jobs`; the check of deleted targets in `collect`; the tables themselves are job SQL (not counted); web pages counted apart (350) | 1,150 (old estimate 500) | 70,950 |
| v0.9 protocols | `net::neg::ServerSet` with its caps; `serve::relay` with own events in its answers; `query::search` with analyzer v1 | 2,350 (old estimate 1,000) | 73,300 |
| v0.10 graph | `core::rank` (the graph from node-number pairs, power iteration with fixed-order sums, the scale, the walks with SplitMix64: 1,050); `core::sign::derive_service_key` (HKDF on `sha2`: 200); `jobs::graph` (the run, the memory bound, `rank_runs` and `rank`: 600); `jobs::nip85` (tags, the change check, signing, deletions, the kind 0: 700); `serve` rank from one key (350); `query` rank, counts, follows gained and lost, reach and zaps documents (600); `key new nip85` (100); `follow_span`, `mutes`, `author_counts`, `relay_reach`, `zap_month` are job SQL (not counted); web counted apart (300) | 3,650 (old estimate 1,550) | 76,950 |

v0.3, the first stage that installs, has no query core, no HTTP server and no web code: its reads are the `bb.*` lookup views (`event`, `relay`) and SQL. That keeps the read surfaces out of the stage that settles the physical layout: 19,250 lines added (estimate). Job SQL is not counted, so the statistics tables that moved to v0.4 (`follows`, `relay_list`, `author_relay`) move no Rust line.

The v0.1 + v0.2 row is measured at `ab924532` by the method of [The workspace](#workspace): every product line without `replay` but the 12,674 that the merged PRs of v0.3 issues added (net); v0.2 counts as built, since 201 of the 219 code issues of v0.1 and v0.2 are closed and the open ones include the cleanups #1670 and #1671, which remove lines. A stage not built yet has its old estimate × 2.34: the measured v0.1 + v0.2 lines over their old estimate (26,705 / 11,400), the same modules on both sides. The median of product / old estimate over `core`, `net`, `store` and `bigbrotr` (2.0) is not the factor: an old crate row holds the work of v0.3 to v0.10 as well, while the tree holds part of v0.3, and 2.0 × 5,700 is below the 12,674 lines that v0.3 has merged already. v0.3 is in progress: its merged lines plus the factor on the share of its old estimate whose code issues are open (45 of 91; a code issue has a product lane and is no Hardening, Close, Study, owner or `later` issue). The v0.10 module numbers are the old ones × 2.34; the web pages keep their old estimates.

```text
Cargo.toml, Cargo.lock                            lock deps
rust-toolchain.toml, .cargo/                      the core (tools/profile): the owner's
crates/{core,net,store,query,serve,census,jobs,replay,bigbrotr}/
crates/{core,net}/fuzz/                           cargo-fuzz projects, outside the workspace
crates/<crate>/schemas/                           committed JSON Schemas of the settled documents whose type the crate defines
crates/jobs/sql/                                  job SQL, one file per table and step
migrations/clickhouse/, migrations/postgres/      lane store-schema; SCHEMA.md generated and committed
deploy/                                           Compose pieces per role; optional observe and proxy profiles
config/                                           example bigbrotr.toml, seeds.txt, cdn-ranges.txt, tracer-relays.txt
tests/load/, tests/acceptance/                    load test (run), crash drill (crash-drill); held-out release checks, the oracles, run vX.Y
gates/                                            studies that inform the layout before the v1.0 freeze (gates/density/run); the seed and CDN range builder (gates/seeds/); the project tool of the test corpus (gates/corpus/)
compose.yaml                                      the development engines of the tests and the gate
docs/                                             spec/, ARCHITECTURE.md, CODEMAP.md; guide/ (the user pages of the documentation site)
tools/                                            gate, hooks/pre-push, longrun, status, merge-train, promote, next, tick, profile, signs, publish-issues
```

<a id="corpus-tool"></a>
**The project tool of the test corpus.** `gates/corpus/` (lane `gates`) turns parts of the test corpus ([README.md#vocabulary](README.md#vocabulary)) into the product's own export format, so that a test can run `import export` at size, and it builds the fixtures that come from the test corpus (the families file of the acceptance tests, [../EXIT.md](../EXIT.md)). It is outside the binary, the image and the user documentation. It is no stage deliverable and has no exit row of its own: a part of it is built when a test needs it.

```rust
// crates/bigbrotr/src/main.rs: parse, dispatch, map errors to exit codes
#[derive(clap::Parser)]
enum Cli {
    Collect(CollectArgs), Maintain(MaintainArgs),
    #[command(flatten)] Store(bigbrotr_store::StoreCmd),     // migrate, doctor, scrub, reconcile, backup, restore, prune, sql
    #[command(flatten)] Census(bigbrotr_census::CensusCmd),  // v0.3
    #[command(flatten)] Jobs(bigbrotr_jobs::JobsCmd),        // v0.4: export, import, keep; v0.5: refetch
    #[command(flatten)] Serve(bigbrotr_serve::ServeCmd),     // v0.6
    Init(InitArgs), Config(ConfigArgs), Status(StatusArgs), Event(EventArgs), Key(KeyArgs),
    Relay(RelayArgs),   // list, show (--checks, --sessions), add, block, probe; alias v0.4; check v0.5
}
```

A new lane touches the binary in one place (its flatten line) and Compose in one line.

Release: v0.1 (core, net, store, replay, bigbrotr); v0.3 (census); v0.4 (query, jobs); v0.6 (serve).

<a id="dependency-rules"></a>
## Dependency rules

Seven rules. The test `crates/bigbrotr/tests/layers.rs` checks each one as the table after the list says; a part that has no check yet says which issue adds it. A rule that only a reviewer checks breaks sooner or later.

1. Edges go only downward: binary → roles → read → I/O → types. A crate may skip layers downward, never go up.
2. `net` and `store` never depend on each other. Only `bigbrotr::collect` joins them. A `net` test needs no database; a `store` test opens no socket.
3. `core` does no I/O and is not async: no tokio, no network, no files. Everything in it is tested with in-memory data and fuzzed.
4. Role crates (`census`, `serve`, `jobs`) do not depend on each other. They meet only through PostgreSQL rows.
5. Only `store::Writer` writes `events` and `sightings` ([Roles and processes](#roles)). The check is also in the engine permissions.
6. `replay` does not use the `net` codec: a bug on both sides of a connection would be invisible.
7. Only `store`, `query` and `jobs` depend on an engine client crate (`clickhouse`, `tokio-postgres`). The other crates use two doors: `Writer::commit(Epoch)` and `Query` (with `store::lookup` and `store::sql` for the v0.3 reads). `status` reads the coordination rows through `store::Coordination`, which connects to PostgreSQL alone, so it works with ClickHouse down ([flow.md#status](flow.md#status)). Analytics SQL lives in files under `crates/jobs/sql/`, never inline in Rust. No Rust trait abstracts the engine: one implementation behind a trait costs and proves nothing. An engine change stays inside three crates, the migrations and the `bb.*` views.

| Rule | What the machine checks now | Test |
|---|---|---|
| 1, 2, 4, 6 | every edge between workspace crates is in the hand-written table `ALLOWED`; a crate without a row fails | `crate_edges_point_down` |
| 3 | `core` has no normal dependency on an I/O or async crate (`IO_CRATES`), and no code line under `crates/core/src` names `std::fs`, `std::net`, `std::process`, `tokio::`, `async fn`, `.await` or a socket or file type | `core_does_no_io` |
| 5 | no file under `crates/*/src` or `crates/*/sql`, other than `crates/store/src/writer.rs` or `crates/store/src/writer/`, holds `INSERT INTO events`, `INSERT INTO sightings` (with or without `bigbrotr.`, any spacing or case) or a `.insert(…("events"))` call of the `clickhouse` crate; the engine grants are the second check ([data.md](data.md)) | `only_the_writer_inserts_events_and_sightings` |
| 3, fuzzed | each public parser of `core` (a `pub fn` with a `&str` or `&[u8]` parameter that returns a `Result` or an `Option`) has a row in the hand-written table `FUZZED`, each row names a parser that exists, and its target under `crates/core/fuzz/fuzz_targets/` calls it in a code line ([Fuzzing](#fuzz)) | `core_parsers_are_fuzzed` |
| 7, engine part | only `store`, `query` and `jobs` depend on an engine client crate | `only_three_crates_know_the_engines` |
| 3 and 5, the scanners | a temporary tree with clean files passes, and the same tree with a planted `std::fs` in `core`, an `INSERT INTO sightings` in a `.sql` file, a `.insert::<Row>("bigbrotr.events")` call, a parser of `core` with no row in `FUZZED` and a target that names its parser only in a comment fails with exactly those findings | `scanners_find_planted_violations` |

Parts with no machine check yet:

- Rule 7, "analytics SQL lives in `crates/jobs/sql/`, never inline": the issue that creates `crates/jobs` (v0.4) adds a test that fails on a SQL `SELECT … GROUP BY` string literal in a `.rs` file of `jobs`.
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
    ("bigbrotr-store",  &["bigbrotr-core"]),
    ("bigbrotr-query",  &["bigbrotr-core", "bigbrotr-store"]),
    ("bigbrotr-census", &["bigbrotr-core", "bigbrotr-net", "bigbrotr-store"]),
    ("bigbrotr-jobs",   &["bigbrotr-core", "bigbrotr-store"]),
    ("bigbrotr-serve",  &["bigbrotr-core", "bigbrotr-net", "bigbrotr-query"]),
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

Release: v0.1 (rules 1 to 7 hold from the first commit; the checks as in the table).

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
pub enum Method { Live, Req, Neg, Import }
pub enum Access { Anon, Auth }               // store writes (Method, Auth) as the reserved live_auth, req_auth, neg_auth
pub enum Class { Nip77, Paged, Live }        // how history is asked from a relay (collect.md#class)
pub struct RelayUrl(String);                 // canonical form only: built by url::canonical
pub struct Window { pub t_from: u64, pub t_to: u64 }   // created_at range [t_from, t_to)
/// One message as a relay sent it, with the permit taken for its bytes (core, so verify needs no net type).
pub struct Received { pub relay: RelayId, pub session: SessionId, pub method: Method, pub raw: bytes::Bytes,
                      pub recv_ms: i64, pub permit: permit::Permit }
pub mod permit {
    pub struct Pool;     // live reserve + history credit, in bytes; no history grant while the cold total is at its quota
    pub struct Permit;   // held from socket read to acknowledged epoch; Drop returns the bytes
    pub struct Credit;   // set by the governor every 10 s
}
/// "The relay refused us": HTTP 429 or 403 on the upgrade, 503 with Retry-After (without it: a failed round),
/// CLOSED rate-limited:, a rate NOTICE.
/// One class for collect and census; it sets a per-host pause and never changes health.
pub mod refusal { pub enum Refusal { Http(u16), ClosedRateLimited, Notice } pub struct Pause { pub until_ms: i64, pub wait_s: u32 } }  // wait_s: refused_wait
/// Every id form a person pastes: hex, note1, nevent1, npub1, nprofile1, naddr1, kind:pubkey:d.
pub mod nip19 { pub enum Input { Event(EventId), Author(PubKey), Address(Coordinate), Hex(EventId) } pub fn decode(s: &str) -> Result<Input, Bad>; }
/// The documents of docs/spec/api.md#documents: one Rust type per schema, serde and schemars.
/// The CLI renders text from them; serve writes them as JSON; neither adds a fact.
pub mod doc { pub struct EventDoc { /* … */ } pub struct StatusDoc { /* … */ } /* one per schema */ }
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
    Samples { session: SessionId, reply: oneshot::Sender<Samples> },  // NIP-77 with Shared::samples, after its last
                                  // piece: it waits on `reply`, asks the ids by id, then ends with their result; a reply
                                  // dropped unanswered gives no ids (collect.md#spot-checks)
    Dial(Box<Dial>),              // with Shared::evidence: each dial of the live or history socket; a revisit (no live
                                  // place) tried no connection and gives none (collect.md#backoff, the `open` row)
    Answered { relay: RelayId, asked_ms: i64, ms: Option<i64>, answer: FirstAnswer },  // with Shared::evidence: the
                                  // first answer of each live REQ, decided when its frame is read; `ms` from the REQ
                                  // on the monotonic clock (no step of the system clock changes it), None when
                                  // reading stopped in between (census.md#check-result); the 30 s of Silence
                                  // count only the time the socket was read; a socket that ends first gives none
    Delivered(Delivered),         // with Shared::evidence: what one socket part (live, history) received in one bucket;
                                  // live at the bucket end, history at its next message or the end of its work item,
                                  // each at the end of its socket or of the actor; two of one relay and bucket add up
    SessionOpen(SessionOpen),     // the row at open: relay, method, filter, started (collect.md#sessions)
    SessionEnd(SessionEnd),       // relay, method, access, filter, written window, counts, status (collect.md#sessions);
                                  // a live session or recovery: the gap start its end leaves (collect.md#live)
}
pub type Sink = tokio::sync::mpsc::Sender<Report>;
/// The three samples of a NIP-77 session, at most 20 ids each (collect.md#spot-checks): need ids whose body is known,
/// asked up to 3 times; have ids and ids held elsewhere, asked once. The actor asks the first 20 of each list.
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
/// (collect.md#verification, step 8); `None` gets the full check. It runs on the actor's task once per copy: RAM only.
pub type Fingerprints = Arc<dyn Fn(&EventId) -> Option<[u8; 8]> + Send + Sync>;
/// What the actors of a process share: what `dial` needs, the clock of the table, the session ids, and what `admit`
/// takes: the kind policy, fixed for the life of the process (config.md#reload), and the fingerprints (v0.2).
/// `samples`: each NIP-77 session asks for its samples (`Report::Samples`); `false` asks none, as with
/// `provenance = "off"` (collect.md#nip77). `evidence`: the actor reports `Dial`, `Answered` and `Delivered`
/// (from v0.3); `false`: none of them. The table offers a global pace of new connections over all its addresses
/// (`Table::pace(gap)`: each open at least `gap` after the one before; each role passes the gap of its part of
/// `[resources] new_connections_per_second`, config.md#resources); a gap of zero, or a table that no caller paced,
/// has none.
pub struct Shared<R: dial::Resolve> { pub guard: dial::Guard, pub resolver: Arc<R>, pub table: addr::Table,
                                      pub clock: Arc<dyn addr::Clock>, pub ids: Arc<dyn Ids>, pub limits: Limits,
                                      pub policy: Arc<KindPolicy>, pub fingerprints: Fingerprints,
                                      pub bandwidth: Option<Bandwidth>, pub samples: bool, pub evidence: bool }
/// One actor per relay: live REQ, then history (NIP-77 or a paged REQ walk) when the scheduler gives it a window.
/// Without a permit it stops reading its socket; a pause longer than the live pause limit ends the live session
/// at the instant reading stopped, and recovery asks the gap again ([collect.md#live](collect.md#live)).
/// NIP-77: the local ids of the window, sorted by (created_at, id); its bytes hold a history permit (flow.md#permits).
pub struct LocalSet(pub Vec<(u64, EventId)>);
/// The result of the probe (collect.md#class), kept by the actor in RAM; `page` follows each walk's measured page.
pub struct Probe { pub class: Class, pub auth_required: bool, pub page: u32, pub frame_limit: u32,
                   pub broad_filters_refused: bool }
/// `gap_from_ms`: W after a restart, from v0.2 the live cursor `pos`; the first live subscription asks the gap from it (collect.md#live).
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
    pub fn fetch(&self, ids: Vec<EventId>, session: SessionId);            // body fetch by id, up to 500 per filter
    pub fn stop(&self, why: Stop);                                          // every open session ends at this instant,
                                                                            // the last one read
    pub async fn join(self);                                                // the actor ended
}
```

```rust
// crates/store/src/writer.rs: the only code that writes events and sightings
pub struct Epoch { /* rows built only through the methods below; constructors private to store */ }
impl Epoch {
    pub fn push(&mut self, a: Admitted, seen: Seen);                         // a body (when new) at the level of its kind, and its sighting
    pub fn push_stored(&mut self, a: Admitted, ins: u16);                    // a richer body of a stored id with the stored `ins`
                                                                              // (fallback read; refetch, import), and its sighting
    pub fn push_announced(&mut self, id: dedupe::KnownId, relay: RelayId, access: Access, recv_ms: i64);  // a `neg` sighting,
                                                                              // `neg_auth` after AUTH; `recv_ms` is its `first_seen`
    pub fn push_transition(&mut self, t: Transition);                         // `gone` or `back`, from an `ok` audit session (v0.5)
    pub fn push_session(&mut self, s: SessionRow);                            // the open row or the final row; a final row that
                                                                              // covers nothing gets `t_from = t_to`
    pub fn push_cursor(&mut self, c: CursorMove);                             // `pos`, `pinned`, wanted rows deleted
}
pub struct CursorMove { pub relay: RelayId, pub stream: Stream, pub pos: Change, pub pinned: Change,
                        pub wanted: Vec<EventId> }   // Change::Keep keeps the stored value; only a live `pos` is cleared
pub enum Change { Keep, Set(i64), Clear }           // a change of one column of a cursor (collect.md#live)
impl Writer {
    /// relays -> events -> (sightings, transitions, id_index, tags, by_time, by_author in parallel)
    /// -> sessions, each step acknowledged before the next; then the cursors in one PostgreSQL transaction. Err means nothing was acknowledged: the same epoch can be sent again.
    /// The epoch is borrowed, so a retry sends the same rows without a copy of them.
    pub async fn commit(&mut self, epoch: &Epoch) -> Result<Ack, Error>;
    pub fn cold(&self) -> tokio::sync::watch::Receiver<ColdBytes>;          // per relay and in total (flow.md#cold-quota)
}
pub mod dedupe {
    pub enum Seen { New, Known { sig8: Option<[u8; 8]> }, Unsure }  // Unsure: goes to the batched fallback read;
                                                              // sig8 None: loaded from the record, full check first
    pub struct KnownId(/* private */);                        // only the map builds it: the body is stored or in this epoch
}
```

`push_announced` takes a `KnownId`, which only the dedupe map builds for an id whose body is stored or in an open epoch. So a `neg` sighting without a verified body cannot be written: "no sighting before its body" holds by type, like `Admitted`. It takes the access of the session and the receive time of the announcement, not the session id: the sighting row holds its method (`neg` or `neg_auth`) and its `first_seen`, no session, and the writer keeps no session state that would give them.

```rust
// crates/bigbrotr/src/collect/mod.rs: the only point where net and store meet
pub async fn run(cfg: &Derived, store: Store) -> Result<(), Error> {
    let _lock = store.collect_lock().await?;                    // pg_try_advisory_lock; exit 1 when taken
    let pool = permit::Pool::new(cfg.collect.live_bytes, cfg.collect.history_bytes);
    let (tx, rx) = mpsc::channel(cfg.collect.queue);            // bounded; the permits bound the bytes
    let actors = scheduler::start(&store, &cfg.collect, cfg.net.limits(), pool.clone(), tx);  // registry every 30 s, windows, credit
    tokio::spawn(store::governor::run(store.clone(), pool.credit()));                       // every 10 s
    let epochs = admit::stage(rx, &cfg.collect.kinds, store.dedupe(), actors);  // filters, dedupe, wanted (each copy is Admitted)
    store::chain::run(epochs, store).await                      // epochs of 2 s (a constant), in order
}
```

The byte permit travels with the copy from the socket to the acknowledged epoch. It is the flow-control mechanism, which is why `Permit` is in `core` ([flow.md](flow.md)).

The read doors. At v0.3 the commands `event`, `relay show` and `relay list` call `store::lookup`, which runs the `bb.*` lookup views as `reader` and fills a `core::doc` type; `bigbrotr sql` calls `store::sql::run`. From v0.4 `query::Query` calls the same `store::lookup` functions for those reads and adds the other read paths, budgets and cursors; the CLI commands then call `Query`. A read is written once.

Release: v0.1 (core, net, store doors); v0.3 (the read doors through `store::lookup`); v0.4 (the query core).

<a id="admitted"></a>
### The Admitted type

The writer accepts only `Admitted`, and only `core::verify::admit` can build it. The compiler enforces the rule:

```rust
// crates/core/src/verify.rs
pub struct Admitted { event: Event, raw_len: u32, relay: RelayId, session: SessionId, method: Method, recv_ms: i64,
                       check: Check, fingerprint: [u8; 8], level: Level }  // private fields
pub enum Check { Full, Fingerprint }          // full Schnorr check, or the 8-byte fingerprint of a verified signature
impl Admitted { pub fn event(&self) -> &Event; pub fn relay(&self) -> RelayId; pub fn method(&self) -> Method;
                pub fn fingerprint(&self) -> [u8; 8]; pub fn level(&self) -> Level; /* getters only */ }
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

Release: v0.1.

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
| Admission: verification, levels, the `encrypted` group | `core::verify`, `core::KindPolicy`; `net::actor` (runs `core::verify::admit` on each copy); `bigbrotr::collect::admit` (filters, dedupe, wanted on the admitted copies) | collect | v0.1; levels v0.2 |
| Dedupe map, wanted | `store::{dedupe, pg}` | collect | v0.2 |
| Write chain, epochs, cursors | `store::{writer, chain, pg}` | collect | v0.1; `by_arrival` in the `events` step v0.4 |
| Byte permits, governor, per-relay limits | `core::permit`, `store::governor`, `net::actor` | collect | v0.2 |
| Scheduler: windows, fairness, spot checks, the `restricted` set, revisits, audit | `bigbrotr::collect::scheduler` | collect | v0.2; audit v0.5 |
| migrate, doctor, scrub, reconcile | `store::migrations` (migrate), `store::ops` (doctor, scrub, reconcile) | CLI, migrate | v0.1 to v0.2 |
| URL rules, relay identity | `core::url` | collect, CLI, census | v0.1 rules; settled at the v0.2 close; frozen at v1.0 |
| Relay map (`relay_canon`, the `canon` dictionary, the version in the cut), `relay alias` | `store::canon`, `migrations/` | maintain, CLI | v0.3 (the map, identity until aliases exist); v0.4 (`relay alias`, `RelayMapCycle`) |
| Relay registry, candidate validation steps 1 to 3 ([census.md#validation](census.md#validation)) | `net::validate` (the attempt), `store::pg` (the rows), `census::cycle` | census, CLI `relay add` | v0.3 |
| Relay state and health rule (life cycle) | `core::relay_state`, `census::cycle` | census only | v0.3 |
| Backup with its manifest, `backup verify`, restore | `store::ops::backup` | maintain, CLI | v0.3 |
| Compaction, the repair after an unclean stop | `store::ops::compact`, `bigbrotr::maintain` | maintain | v0.3 |
| `prune` | `store::ops::prune` | CLI | v0.3 (`--before`); v0.5 (kind, author, id, provenance) |
| Status, alert rules, notify URL, heartbeat | `bigbrotr::{status, alerts, maintain}`, `*/metrics.rs`, `deploy/observe/` (optional) | all; maintain evaluates | v0.2 status; v0.3 verdict, setup gaps, alerts |
| Read-only SQL (users, views) | `migrations/`, `store::sql` | ClickHouse, CLI | v0.3 (`reader`); v0.6 (`reader_public`) |
| NIP-19 inputs and coordinates | `core::nip19` | CLI, serve | v0.3 |
| Documents and their text; the committed schemas of the settled documents | `core::doc`, `bigbrotr::render`; `crates/<crate>/schemas/` | CLI, serve | v0.1 (`doctor/1`); v0.3 |
| Key reads of `event` and `relay`, the checks page of a relay | `store::lookup` (over the `bb.*` lookup views) | CLI; `query` from v0.4 | v0.3 |
| Query core: read paths, budgets, presence, denominators, statistics questions, cut, arrival walk, resolver | `query` | CLI, serve | v0.4 |
| Jobs per insert day, coverage tables, rebuilds | `jobs::stats`, `crates/jobs/sql/` | maintain | v0.4 first set; v0.5 second set and removals |
| Import, export, `keep` | `jobs::io::{import, export, keep}` | CLI, maintain | v0.4 |
| Test data from the test corpus: parts of it as an export folder, the fixtures ([the project tool](#corpus-tool)) | `gates/corpus/` (outside the binary and the image) | tests | when a test needs it |
| Seed list and CDN ranges (`config/seeds.txt`, `config/cdn-ranges.txt`) | `gates/seeds/` (outside the binary: measures the staging instance, fetches the ranges that CDN providers publish) | the project, a refresh PR before each release | v0.3 |
| `refetch` | `jobs::io::refetch` | CLI, maintain | v0.5 |
| Discovery, the alias test, checks, write probe | `census::{discover, alias, monitor, probe}` | census | v0.5 |
| Keys, NIP-66 and own events | `core::sign`, `bigbrotr::key`, `census::{nip66, own}` | census, CLI, `init` | v0.3 (the identity key file that `init` makes); v0.5 (signing, the `key` commands, NIP-66) |
| Tor, AUTH | `net::{socks, auth}` | collect, census | v0.5 |
| HTTP API, web, access modes | `serve::{http, web, access}` | serve | v0.6 |
| Archive relay, NIP-50 | `serve::relay`, `net::{msg, neg::ServerSet}`, `query::search` | serve | v0.9 |
| Graph, ranking, NIP-85 | `core::rank`, `jobs::{graph, nip85}`, `serve::rank_from` | maintain, serve | v0.10 |

Release: as in the table.

<a id="errors"></a>
## Errors

Almost everything that goes wrong comes from outside, and it must never become a crash. Three classes, three behaviours:

| Class | Examples | Behaviour | Where it shows |
|---|---|---|---|
| Caused by the relay | wrong signature, `CLOSED`, timeout, message over the limit, broken JSON, a refusal | never an `Err` to the caller: a session state, a gap marker, a counter, a pause | `bigbrotr relay show`, `bb_bigbrotr_admitted_total{result="bad_sig"}` |
| Engine, transient | network, timeout, too many parts, ClickHouse down | the epoch is not acknowledged; retry with growing wait; the governor lowers the credit; sockets stop reading | alerts `LiveLagHigh`, `InsertRejected` |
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
- The exit code of an error is a method beside its enum (`store::Error::exit_code`). The problem document of a store error is made by `store_problem` in `crates/bigbrotr/src/main.rs` (lane `app`), a `match` with no wildcard arm: the PR that adds a variant to `store::Error` adds its arm there ([the compile rule](#compile-rule)).

Release: v0.1.

<a id="logs"></a>
## Logs

- JSON lines on stderr; compact text on a terminal. Spans: `epoch{id}`, `session{id, relay, method}`, `job{id}`, `request{id}`.
- No Nostr bytes in logs: no content, no tags, no relay URL, no NIP-11 field, no `NOTICE` or `CLOSED` text. A relay is its `RelayId`; an event is its id prefix only in debug level. The log helpers accept `RelayId`, ids and counts, not strings from relays. Why: the bytes come from strangers; a log line can carry control characters, terminal escapes, secrets or illegal content.
- The test `logs_hold_no_relay_bytes` runs the replay server with marker strings in content, tags, URLs, NIP-11 documents, `NOTICE` and `CLOSED` reasons, captures the logs of `collect` and `census`, and fails if any marker appears ([security.md](security.md#logs)).
- The HTTP request log has method, route template (never the raw path or the query string: a token in `/login?token=` and the text of the web box are never logged), status, duration, rows read, request id. The client address is logged only at debug level.
- Issues and commits follow the same rule: refer to strangers' data by id or count.

Release: v0.1.

<a id="metrics"></a>
## Metrics

- `prometheus-client` with an explicit registry passed to each crate. No global state; parallel tests do not mix metrics.
- Each crate has its own `metrics.rs` and registers with the prefix `bb_<crate>_`: no central file that two lanes touch. The name rule is the Prometheus naming practice ([naming](https://prometheus.io/docs/practices/naming/)): a metric of a measured quantity, of any type, ends with its base unit: `_seconds` for a duration, `_timestamp_seconds` for the time of an event (Unix seconds), `_bytes`, or `_ratio` for a share from 0 to 1. The time since an event is exported as the time of the event, not as an age ([instrumentation](https://prometheus.io/docs/practices/instrumentation/), "Timestamps, not time since"): an age stops at its last value when its updater hangs and reads 0 after a restart. A lag, the age of the oldest item that waits, is a duration: it is 0 when no item waits, which a timestamp cannot say. A metric of a count (`bb_net_sockets`, `bb_store_wanted_rows`, `bb_store_parts_max`) or of a state 0 or 1 (`bb_census_canary_ok`) has no unit suffix: a counted thing is not a unit, and the name may end with it (`_sockets`, `_rows`). Its HELP line says what it counts, or what 1 means. A counter then ends with `_total`, after its unit if it has one (`bb_net_read_pause_seconds_total`); the client adds it to the registered name. No family name ends with `_total`, `_count`, `_sum`, `_bucket`, `_gcount`, `_gsum`, `_created` or `_info`: OpenMetrics keeps them for the samples of the metric types.
- No per-relay label: with 20,000 relays that is 20,000 series per metric. Per-relay facts are in the status rows and in SQL.
- The metrics reference is generated, never committed: `bigbrotr schema metrics` writes it from the HELP lines, one row per registered metric, also a family with no series yet. A scrape leaves out a family with no series (prometheus-client from 0.24.1, as the Go client). A PR of another lane that registers a family with a label repairs the reference in lane `app` ([the reference of a metric family](#metric-reference)). A family whose label values come with a measurement has a series only for the values of the last one: `bb_store_parts_max{table}` has one series per table with active parts at the last governor tick, so `/metrics` lists it neither before the first tick nor while no partition has active parts. Each row of the tables of [flow.md#metrics](flow.md#metrics) names one metric with its type (`counter`, `gauge`, `histogram`) and its unit (`seconds`, `timestamp_seconds`, `bytes`, `ratio`, or `count` or `state` for none). The gate checks what a test can read: that the reference builds, that it has a row for every registered metric, that each has a HELP line, that no family name ends with a kept suffix, that each row of the tables obeys the name rule by its type and unit, and that a row names each registered metric by its exact name, with the type of the registration. What a test cannot read is whether the unit of a row is true: the review of the PR that writes the row checks it, one word per row. A metric that the tables do not name gets its row first: from the planner, or from a PR whose issue cites flow.md#metrics, with a `Spec change:` line ([Code quality rules](#quality)). Any other PR that registers it is a plan change: the implementer opens it as a draft with the line `Spec conflict: docs/spec/flow.md#metrics: <name> has no row`. The release build publishes the reference to the documentation site.
- `/metrics`, `/healthz` and `/readyz` (v0.2 for collect, v0.3 for the other roles) listen on a separate port of each role, on the internal network only. `bigbrotr health <role>` exists from v0.1 ([cli.md#short-commands](cli.md#short-commands)); the Compose health checks that call it are v0.3 ([deploy.md#monitoring](deploy.md#monitoring)). The metric list and the alert rules are in [flow.md](flow.md). Prometheus and the `observe` profile are optional, for graphs; the alerts do not depend on them ([Roles and processes](#roles)).

```rust
// crates/store/src/metrics.rs
pub struct StoreMetrics { pub chain_seconds: Histogram, pub parts_max: Family<TableLabel, Gauge>,
                          pub governor_credit_ratio: Gauge<f64, AtomicU64>, pub inserts_rejected_total: Counter }
pub fn register(r: &mut Registry) -> StoreMetrics {
    let r = r.sub_registry_with_prefix("bb_store");
    /* one register() per crate; bigbrotr::status and /metrics read the same registry */
}
```

Release: v0.2 (the endpoints of collect); v0.3 (the endpoints of the other roles).

<a id="migrations"></a>
## SQL and migrations

```text
migrations/
  clickhouse/0001_record.sql   -- the v0.1 tables: events, sightings, sessions, relays, config_log, id_index, tags; the whole schema from the v0.10 close
  clickhouse/NNNN_<name>.sql   -- each later file takes the next free number when it merges (data.md#migrations); forward only; folded at the v0.10 close
  postgres/0001_record.sql     -- the v0.1 tables: host, relay, cursor, batch, job, session_id; the whole schema from the v0.10 close
  postgres/NNNN_<name>.sql     -- v0.2 adds wanted, governor, relay_status, marked_day in a new file; and so on; folded at the v0.10 close
  SCHEMA.md                    -- generated by bigbrotr schema docs and committed (one of the two committed generated kinds)
crates/store/src/migrations/   -- include_str! of a static list; a test checks the list equals the directory
crates/jobs/sql/*.sql          -- job SQL next to the crate that runs it
crates/<crate>/schemas/*.json  -- JSON Schema of each settled document, committed (the other kind); additive changes only, or a plan pull request before v1.0
```

- Until the v0.10 close the first migration of each engine holds only the v0.1 tables; each later schema change is a new file with the next free number, named by what it holds ([data.md#migrations](data.md#migrations)); a release may add several (the `transitions` table at v0.5, with its first measured rows; the reader user and the base views at v0.3; `reader_public` at v0.6). A file is never edited after it is merged. The v0.10 close folds the files into one `0001_record.sql` per engine, with no `ALTER` and no `DROP`, and deletes the others ([data.md#fold](data.md#fold)); files added after the v0.10 tag come after it. COMMENT is the only schema text, and every column of a record table names its codec, `CODEC(LZ4)` for the default ([data.md#codec-rule](data.md#codec-rule)).
- Migrations live at the root, visible to SQL users, in the lane `store-schema`. The binary embeds them, so an installer needs no source.
- Each file declares `online` or `heavy` ([data.md#migrations](data.md#migrations)); the test `rewriting_alter_is_declared_heavy` checks that an `ALTER` that rewrites data is in the rewrite of a heavy file: after the whole chain the database has no row in `system.mutations`, where ClickHouse records every statement that rewrites parts, also on an empty table ([deploy.md](deploy.md)).
- Tests on the migrations: `list_equals_directory`, `every_column_names_a_codec`, `schema_md_is_fresh`, `rewriting_alter_is_declared_heavy`; from the v0.10 close `schema::fold_equals_chain` (the folded file builds the schema of the chain, [data.md#fold](data.md#fold)) and `schema::no_trail` (the folded file of each engine and only files added after the v0.10 tag, every version mark 1, no word of the list, no unused table, [README.md#no-trail](README.md#no-trail)).
- The settled DDL in code ([data.md#freeze](data.md#freeze), rows of [docs/EXIT.md#v0.2](../EXIT.md#v0.2)): `schema::tables_match_data_md` compares the migrated tables with the DDL of `data.md`; `schema::frozen_ddl_hash` holds three pinned SHA-256 values over the settled DDL items: one pinned at the v0.2 close (logical items), one at the v0.3 close (physical items), one at the v0.5 close (the census tables, `transitions` and `retention`). So a pull request that changes a settled item in both the migrations and `data.md` still fails; only the plan pull request that decides the change updates the pinned value. An additive change (a new column with a default, a new value at the end of an `Enum8`, a new table) leaves the values as they are. The items freeze at v1.0. Two store tests gate the logical settle without a later stage: `schema::src_rows_stay_apart` (rows with `src` 0 and N on one key stay apart after `OPTIMIZE FINAL`, `min(first_seen)` is kept per `src`, one `DELETE … WHERE src = N` removes only N) and `schema::canon_map_equals_merged` (on a fixture, the pair count from address rows through `dictGetOrDefault` equals the count from the merged rows).
- Settled documents. The JSON Schema of each settled `--json` document is committed in the crate that defines its type, `crates/<crate>/schemas/<name>-<major>.json` (for example `crates/store/schemas/doctor-1.json`), and changes only by adding keys ([api.md#documents](api.md#documents)). The gate generates every schema and fails when a generated schema removes a key of the committed one or changes its type (`schemas::frozen_documents_are_additive`). A document is settled from the release whose held-out script reads it (`bigbrotr.doctor/1` from v0.1, every document from v0.7) and frozen at v1.0. Before v1.0 a change that removes or retypes a key is a plan pull request that updates the committed schema and every consumer; from v1.0 only keys are added.
- The `bb.*` views have tests on real engines and on their DuckDB form over an export ([api.md](api.md#sql-views)).
- The job SQL pins the insert block size settings, so a job inserts in the same blocks on every run ([statistics.md](statistics.md)). A rebuild of a table uses a new rebuild number in its insert deduplication tokens: ClickHouse remembers tokens after `TRUNCATE` and `DROP PARTITION` (measured).

Release: v0.1 (migrations, `doctor-1.json`); v0.2 (the tests of the settled DDL; the logical hash pinned at the close); v0.3 (the physical hash pinned at the close); v0.10 (the fold, `schema::fold_equals_chain`, `schema::no_trail`); v1.0 (both frozen).

<a id="tests"></a>
## Test strategy

Each level finds a class of errors that the level below cannot see: a unit test does not see a missing fsync; a load test does not see an edge case of the REQ walk; no test written from the product's own output sees that the product drops copies.

| Level | Finds | Where | Engines | When | Blocks |
|---|---|---|---|---|---|
| Unit, property | edge cases of pure logic: paging, canonical URLs, levels, shares, guard ranges, NIP-19 | `#[cfg(test)]` | none | full gate | the merge |
| Differential | verification that differs from the reference library | `crates/core/tests/differential.rs` | none; `nostr` as reference | full gate | the merge |
| Vectors | a verdict of the verification chain that differs from the held-out list | `crates/core/tests/vectors.rs`, reading `tests/acceptance/data/v0.1-events.jsonl` | none | full gate, and the v0.1 acceptance check | the merge |
| Fuzz | panic, loop or memory growth on hostile bytes | `crates/{core,net}/fuzz` | none | every night, 25 min per target | opens an issue |
| Integration | chain order, idempotency, invariants, migrations, user permissions, views, budgets, access modes, presence words, documents and their text | `crates/*/tests/*.rs` | real ClickHouse 26.8 and PostgreSQL 18 | full gate, CI | the merge |
| Replay | actor behaviour with slow, huge, lying, refusing relays | `replay::Server::spawn` | real sockets on loopback | full gate, CI | the merge |
| Conformance | surfaces that answer one question differently: CLI and HTTP documents (v0.6), relay and HTTP (v0.9) | `serve/tests/conformance.rs` | real engines | full gate, from v0.6 | the merge |
| Load test L | a bottleneck hidden by a queue; memory growth; reads that slow the writer; a copy that the replay server served and the record lacks | `tests/load/run` (`tools/longrun` job `loadtest`) | the Compose stack | longrun | the release |
| Crash drill | an epoch acknowledged but not on disk; a locator or statistics row lost with it | `tests/load/crash-drill` (job `crash`) | stack that loses the page cache | longrun, 20 cycles | the release |
| Engine tests | full-density month, many months, target disks | `gates/density/run` (jobs `density`, `multimonth`); load test rows on the target disk class | a test engine | longrun | the v1.0 tag; before it, a study result informs the layout and blocks nothing |
| Soak | slow defects: memory growth, refusals, drift | staging, the newest green build of `dev` ([The soak on staging](#staging)) | the staging stack and real relays | all the time | nothing: it opens issues |
| Oracle | the record misses what real relays served; a history session claims coverage it does not have | `tests/acceptance/` (held-out scripts with an independent client, no product code) | the running stack and real relays | release close | the tag |
| Acceptance | the product does not do what the release promises | `tests/acceptance/` | the running stack | release close | the tag |

Rules for every test:

- A test names its property and its independent source of truth. An expected value copied from the code's output repeats the code.
- No sleep and no clock assertion in gate tests. Time is injected (a fake clock in `core`); waits are on events.
- No engine mocks. Tests use the engines of `compose.yaml` (ClickHouse 26.8 and PostgreSQL 18 on 127.0.0.1, reached through `BB_TEST_CLICKHOUSE` and `BB_TEST_POSTGRES`), started once, each test with its own `t_<unix>_<random>` database; the full gate drops those older than 24 h. The rules that keep parallel tests apart: [Isolation on the shared engines](#isolation). A test starts an engine of its own only by [An engine of a test's own](#own-engine).

Release: v0.1.

<a id="integration"></a>
### Integration with real engines

`store` has a `testkit` feature with `TempDb`: a database in both engines, migrated, with the real users and permissions. Other crates use it as a dev-dependency. An engine error is caused for real, for example by revoking `INSERT` on one table from the writer user.

<a id="isolation"></a>**Isolation on the shared engines.** Every worktree, every full gate and every test process uses the one engine pair of `compose.yaml` at the same time (a test of the gate or a case-4 measurement starts another engine only by [An engine of a test's own](#own-engine); staging and the jobs of `tools/longrun` run the engines of their own Compose files), and users and roles are global in both engines. So:

- A migration creates each ClickHouse user and role only when it is missing (`CREATE USER IF NOT EXISTS`, `CREATE ROLE IF NOT EXISTS`), so two tests that migrate at once both pass. A migration never drops or alters a user that another database uses, with three exceptions that set the same values at every run: the profile `bb_reader` (`NNNN_reader`); the password of `reader`, which `NNNN_reader` sets to the password of the engine URL with `ALTER USER reader IDENTIFIED ...` alone, so a `reader` that the engine already has takes it (the user step of `migrate` then sets the one of the secret file in the same form, [deploy.md#secrets](deploy.md#secrets)); and the profile `bb_reader_modes` with the profile list of an existing `reader` (`NNNN_reader_modes`, [api.md#overflow](api.md#overflow)). Only `NNNN_reader_modes` sets the profile list of an existing `reader`: `NNNN_reader` names `bb_reader` only in the `CREATE USER IF NOT EXISTS` that makes a missing one. No other file runs `ALTER USER reader ... SETTINGS` (the password statement with `SETTINGS` is one), `CREATE USER OR REPLACE reader` or a drop and create of `reader`: each removes `bb_reader_modes`. The password statement alone keeps both profiles (measured: with it in `NNNN_reader`, 0 of 162,533 probes were wrong in 9,668 runs and no login failed; with `SETTINGS PROFILE bb_reader` added to it, 16,225 of 51,951 probes ran with `'break'`). A file never adds settings to a profile that another file sets whole: each run of that other file removes them, also while a test of another database reads through them (measured, [api.md#overflow](api.md#overflow)). PostgreSQL has one role, `bigbrotr`, which the image creates ([deploy.md#secrets](deploy.md#secrets)): a migration creates no PostgreSQL role.
- `migrate` and `TempDb` connect as the admin user of the engine URL: `bigbrotr` in `compose.yaml`, `admin` of `users.d` in an installation (v0.3). Until `init` writes the secret files (v0.3), an SQL user that a migration creates takes the password of that URL, a development value.
- No checkout recreates the shared engines: every start is `docker compose up -d --wait --no-recreate clickhouse postgres`, as `tools/gate` runs it. A change of a service in `compose.yaml` is applied once, with a plain `up` of that service, by the issue that makes it. `compose.yaml` defines the policies `record` and `derived` of [data.md#conventions](data.md#conventions) on its one disk, in an inline `configs` entry that binds no path of a checkout.
- A checkout older than that entry still names the plain `up`, and one run of it there recreates ClickHouse without the policies: DDL then fails with code 478, and once a stored table names a policy the server does not start (measured on 26.8.59.11: exit 222). The repair, by any agent that meets either, after `git fetch`, from any folder of any checkout: `git show origin/dev:compose.yaml | docker compose -f - up -d --wait clickhouse`. It recreates the engine from the file of `dev` and keeps the data (measured: 3 s; a plain `up` from a current checkout then recreates nothing). `TempDb` prints this command when the engine lacks the policy `record`.
- Grants name the database under test (`t_<unix>_<random>`, `bigbrotr` in an installation), never `*.*` or every database.
- `TempDb` drops only its own database, on `Drop`; it never removes a user or a role but the reader of a test. The full gate drops old test databases the same way.
- A test reads as the reader of its own test, `TempDb::reader()`, never as the one `reader`: the user `<database>_reader`, made by the statements of the ClickHouse migrations that make `reader` with its name in their place, so it has the grants, profiles and login of `reader` in that database. Only a migrated pair has one: the profiles it takes are made by the migrations, for the whole server. The engine counts the 16 query slots of `reader` ([api.md#sql-limits](api.md#sql-limits)) by user over the whole server, so on the shared engines every test that read as `reader` took from them, and a query, also one that the grants refuse, failed with code 202 (#1928, #1937: 2 of 4 runs at once). `Drop` removes that user before the database; a test killed before its `Drop` leaves it, and the next reader made removes each `t_<unix>_<random>_reader` whose database is gone. Only the tests of `reader` itself use `reader`.
- A test pool holds at most 2 connections per engine. `cargo test` runs at most 4 test threads in a worktree (`RUST_TEST_THREADS=4`, the agents' environment), and a full gate runs at most 8 tests at a time (`tools/gate`, [the test runner](#test-runner)). The PostgreSQL of `compose.yaml` takes 500 connections and 2 GB: 12 worktrees × 4 threads × 2 connections is 96, and each full gate 8 × 2 = 16, which leaves room.
- <a id="test-groups"></a>In a gate (the full gate, and each share of hosted CI) each test runs in a process of its own, beside the tests of every other test binary ([the test runner](#test-runner)). A test shares no memory with another test, and a step that a test binary did once for all of its tests (a `OnceCell`, a `Once`) runs once per test, in several processes at the same time. Tests that must not run beside each other are in a test group of `.config/nextest.toml`, each with its reason and what was measured in that file. Two groups today.
  - `server-global`, one test at a time: the tests that take a table off the shared ClickHouse server and put it back (`DETACH TABLE`, `ATTACH TABLE`): `doctor::detached_record_part`, `doctor::break_a_part_waits_for_a_detached_parts_read` and `repair::broken_derived_part` of the ops tests. The server holds a detached table, not its database: an `ATTACH` fails with code 57 while a query of any database still holds the table, and a read of `system.detached_parts` holds every MergeTree table of the server (#1858). The test waits for those reads itself (`DETACH TABLE ... SYNC`); the group adds that no two of these tests run at the same time.
  - `own-engines`, two tests at a time, started first: the deploy tests (`crates/bigbrotr/tests/deploy/`, the whole test binary). A test of it starts a Compose project with engine servers, a container of an engine image or an image build ([An engine of a test's own](#own-engine), case 2): it shares no server with another test, and it shares the cores and the memory of the host with every test, and it waits for its servers with a time limit. Measured on hosted runners (4 cores, 2026-12-20), `cli::restore_sets_each_user_from_its_file` and `install::install_failure_keeps_the_old_stack`: 168 s and 87 s at 8 tests at a time with no group, 58 s and 24 s two at a time, 65 s and 28 s one at a time. Two at a time, not one: `postgres::tcp_answers_right_after_up_wait` starts 120 PostgreSQL servers and takes 137 to 262 s there, and one at a time every other test of the group waits behind it.
  - No group for the tests of a backup target (the modules `backup`, `list`, `restore` and `verify` of the ops tests). `BACKUP` and `RESTORE` run on the server, and these tests keep apart by name: a folder of the target and the rows of `system.backups` by the test database, the same test values in the one named collection `bb_backup`, a collection of its own for a test with other keys. Their one measured clash was the start of the service `s3` ([deploy.md#test-s3](deploy.md#test-s3)): two `docker compose up` of one missing service at the same time fail with a container name conflict (measured: 7 of 8, in each of 3 rounds; with the service up, 8 of 8 end 0). The gate starts `s3` with the engines, before its tests. Until 2026-12-20 a group `s3-start` ran these 48 tests one at a time for that start: 2,147 s of the 2,371 s of a full gate on a busy development host, and 345 to 484 s in a hosted share, where the whole ops test binary took 129 s under `cargo test`. Beside each other they are slower each (1,125 s of test time at 8 at a time against 341 to 479 s one at a time, hosted), but no longer the floor of their share.
  - No reason for a group: a statement that names only objects of the test's own database (`SYSTEM STOP MERGES <table>`, `SYSTEM RELOAD DICTIONARY <database>.canon`, `ALTER TABLE ... DETACH PART`, `KILL QUERY` and `KILL MUTATION` by the test's own query id or database, `pg_terminate_backend` of a backend of its own database, a user, profile or named collection with a name of its own); `SYSTEM FLUSH LOGS`, which changes nothing that another test reads.
  - A group is the floor of the gate that runs it: the seconds of its tests, one after the other. A test that fails beside other tests for another reason (load, a short timeout, a name that two tests share) is a defect of the test or of the product, not a case for a group: a group would hide it, and the one retry of the gate names it ([flaky tests](#flaky)). A new test that changes state of the whole server joins `server-global` in its PR, with its reason in the file.

<a id="own-engine"></a>**An engine of a test's own.** A test starts an engine of its own (a container or a Compose project) only for a property that the shared pair cannot have without a change for every other client. The cases:

1. A global object of a fresh server: `schema::fold_equals_chain` (v0.10, [data.md#fold](data.md#fold)).
2. A container or a service as Docker or Compose runs it: its configuration, health check, limits, OOM kills, start and stop. The tests of `crates/bigbrotr/tests/deploy/`, the tests of the load-test harness that run a container (`crates/replay/tests/loadtest.rs`), and the self-test of `gates/wait-healthy`, which the full gate and `checks` run (`rest` of `tools/gate`).
3. A server setting or a memory limit of a target installation: `chain::wanted_delete_inside_the_staging_share`, with the `mem_limit` and `shared_buffers` of the PostgreSQL of `deploy/staging/compose.override.yaml` ([flow.md#epoch](flow.md#epoch), step 5). The kernel killed the epoch delete on staging at 71,776 to 79,108 kB of anonymous memory (#1782). The shared PostgreSQL has 2 GB, and a lower limit there would hold every test.
4. A measurement of test seconds that a box compares (a baseline and a result): both sides run on one engine pair of its own, one after the other, with no other client. On the shared pair the other clients set the time of each DDL and access statement: a GRANT took 1 to 24 ms after 18 h with no new test database, and 107 to 919 ms while 22 to 170 were made in 2 min (#1586, PR #1806). A measurement is not a test of the gate, so no `Drop` removes its pair: the agent that starts it removes it when the measurement ends, and before its own run ends.

Load, speed, a flaky result or a clash with another test is never a reason for a test of the gate to start an engine of its own: on the shared pair each one is a defect of the test or of the product ([test groups](#test-groups)). The rules for each container and Compose project that such a test or measurement starts:

- A service that runs an engine server (ClickHouse, PostgreSQL) runs the image that `compose.yaml` names for it.
- The name of a Compose project, or of a container that outlives one foreground command (`docker run -d`), starts with `t_<unix>_`, the unix seconds of its start, as the name of a test database does. The one exception is the BuildKit builder that `deploy/staging/install` starts for the project of a test (`docker buildx create --name <project>`): buildx names its container `buildx_buildkit_<project>0` and its named volume `buildx_buildkit_<project>0_state`, and `docker buildx rm --force <project>` removes both.
- A container that runs the server of an engine image (its default command) runs under a memory limit from its start: the `mem_limit` of the Compose file it runs, or, for a container of the image alone, at most the `mem_limit` of its service in `compose.yaml`. A lower limit of a target (case 3) is set on the running container (`docker update`), with memory and swap as the target's Compose file gives them, and read back from its cgroup (`memory.max`).
- It publishes no port, or a port on 127.0.0.1 that Docker chooses, or, to make a start fail, a port that the test holds open itself. It never takes a fixed port or one that another program can take first, so never a port of the shared pair or of staging. A Compose project of `compose.yaml` that needs ports sets them with `ports: !override [...]`: Compose adds the ports of an override file to the fixed ports of `compose.yaml`.
- The test changes only its own containers: it updates, restarts or stops no shared engine and nothing of staging.
- It is removed with its volumes when the test ends, also when the test fails (`Drop`: `docker rm -f -v <name>`, or `docker compose -p <name> down -v`). With no `-v`, each container of an image that declares a `VOLUME` (both engine images do) leaves an anonymous volume. A container that the test removes before it ends leaves no volume either: it is removed with `-v` (`docker rm -f -v`, `docker compose rm -s -f -v`), or each `VOLUME` path of its image holds a tmpfs or a named volume that the test removes itself, or Compose makes it again (a recreate), which gives its anonymous volume to the new container. The `down -v` at the end does not reach the volume of a container that is already gone.
- An agent runs at most one engine pair of its own at a time outside a test (a case-4 measurement, or the stack of an issue that changes `compose.yaml` or the engine config), names its project as above, and removes it before its run ends.

The tests of case 2 that do not meet these rules yet, each with a finding line that gives its fix:

- the tests of `crates/replay/tests/loadtest.rs` that remove their containers with `docker rm -f` and no `-v` (#605);
- `every_start_of_a_service_changes_its_reading` in that file: it removes `collect` with `docker compose rm -s -f` and no `-v`, so the anonymous volume of that container stays after `down -v` (#605);
- `readload::clients_are_reader` in that file: a ClickHouse server with no memory limit, on a port that `free_port` picks, not Docker (#605);
- `install_switch_ends_the_run` (`crates/bigbrotr/tests/deploy/install.rs`): it removes its project with no `Drop` and no `-v` (#602);
- the self-test of `gates/wait-healthy`: its four `postgres:18` containers (`docker run -d`) are named `bbwh_<unix>_<random>_<case>`, not `t_<unix>_`, so a kill of the gate leaves them where a sweep by that name does not look (#661).

A test that a kill ends before its `Drop` leaves its containers, volumes and builder, and nothing removes them yet: the full gate drops only the test databases (#612). A new test of this kind outside the files of case 2 adds its name to this list in its PR, with a `Spec change:` line when its issue cites this section; else the PR is a `Spec conflict:` on this section.

```rust
// crates/store/tests/chain.rs
// Property: no sighting without its event, no cursor beyond acknowledged data, when the chain fails
// between two inserts; a retry of the same epoch is harmless.
// Source of truth: the invariant queries of `doctor`, written from the rules in data.md, not from Writer.
#[tokio::test]
async fn chain_stops_between_inserts() {
    let db = TempDb::new().await;
    let mut w = db.writer().await;
    let epoch = fixtures::epoch(1, 500, 10);        // 500 events, 10 copies each
    db.revoke_insert("sessions").await;             // events and sightings land, sessions fails
    assert!(w.commit(epoch.clone()).await.is_err());
    assert_eq!(db.invariant("sightings_without_event").await, 0);
    assert_eq!(db.invariant("cursors_beyond_acknowledged").await, 0);
    db.grant_insert("sessions").await;
    w.commit(epoch).await.unwrap();                 // the same epoch again
    assert_eq!(db.count_exact("events").await, 500);
    assert_eq!(db.count_exact("sightings").await, 500 * 10);
}
```

Integration tests with fixed names: `chain_order_events_first`, `epoch_retry_is_idempotent`, `cursor_moves_only_after_ack`, `lean_row_replaced_by_full`, `session_gap_on_failed_epoch`, `known_id_writes_sighting_only`, `unsure_falls_back_to_one_batched_read`, `map_evicts_after_window`, `reader_cannot_write`, `census_cannot_insert_events`, `collect_never_writes_relay_state` (v0.3), `backup_verify_restores_counts` (v0.3), `text_renders_from_document` (v0.3), `presence_words_match_bb_presence` (v0.3), `reader_limits_never_break` (v0.3, [api.md#overflow](api.md#overflow)), `budget_refuses_before_running` (v0.4), `count_is_exact_after_replay` (v0.4), `stats_as_of_after_rebuild` (v0.4), `coverage_tables_equal_sessions` (v0.4), `relay_map_undo` (v0.4, the undo test of [data.md#canonical](data.md#canonical), through `bigbrotr relay alias <url> --none`), `stats_replay_rules` (v0.4, the replay rules r1 to r8 of [statistics.md#replay](statistics.md#replay)), `arrival_walk_survives_locator_skip` (v0.4, [api.md#arrival](api.md#arrival)), `removal_table_equals_audit_rows` (v0.5: `relay_removal_month` equals `transitions`, `retention` and `sessions.compared` counted directly, one pass per window), the tests of the claims (v0.4 and v0.5: `write_relay_span_equals_versions`, `authors_exclude_gift_wrap_keys`, `seen_only_here_equals_direct`, `overlap_groups_two_way`, `replication_month_equals_direct`, `outbox_share_direct`, `deletion_targets_same_author`, `removal_causes_equal_direct`, `relay_lag_declared_only`, `delay_first_late_classes`; each table equals its direct query on a fixture with the case that would make its name false, [statistics.md#claim-tests](statistics.md#claim-tests)), `relay_path_vs_subresource` (v0.6), `public_hides_secret_paths` (v0.6), `public_budget_enforced_by_engine` (v0.6), `public_reads_scan_views` (v0.6, both in [api.md#sql-limits](api.md#sql-limits)), `cli_equals_http` (v0.6), `web_states_matrix` (v0.6, lane `web`: each page rendered on each installation shape of `crates/serve/src/web/shapes.toml`, one file that lists the shapes: default, provenance off, provenance off then on, every kind `lean`, every kind `meta`, one kind `skip`, monitor only, a relay list of 3 relays, census off, empty, imported; v0.10 adds "seeds set" and "NIP-85 on"; the test checks the words of [web.md#states](web.md#states) on the page, in the API document and in the CLI text of the same block), `stats_words_v08` (v0.8).

Tests that other files of this specification define, by release. The owner file holds the property; this list is where an implementer finds every name:

| Release | Test | Defined in |
|---|---|---|
| v0.2 | `schema::tables_match_data_md`, `schema::frozen_ddl_hash`, `schema::src_rows_stay_apart`, `schema::canon_map_equals_merged` | [SQL and migrations](#migrations), [data.md#freeze](data.md#freeze) |
| v0.2 | `spot::absent_elsewhere_served_is_inconsistent`, `spot::restricted_never_sampled` (anonymous sessions; the authenticated case joins it at v0.5), `probe::broad_filters_refused` (also on a fresh database, with ids held elsewhere) | [collect.md#spot-checks](collect.md#spot-checks), [collect.md#class](collect.md#class) |
| v0.3 | `presence::restricted_is_unknown` | [collect.md#restricted](collect.md#restricted) |
| v0.2 | the chain: `chain::announced_needs_known_id`, `chain::cursor_moves_in_one_transaction`, `chain::cold_quota_and_pinned`, `chain::cold_total_holds_history`, `chain::cold_flush_and_session_order`, `chain::locator_skip_marks_day`, `chain::epoch_length_follows_governor`, `chain::cursor_move_to_null`, `chain::held_moves_keep_order`, `chain::moves_never_go_back` | [flow.md#epoch](flow.md#epoch), [data.md#write-chain](data.md#write-chain) |
| v0.3 | the chain: `chain::failure_at_each_step_acknowledges_nothing` (also `census_epoch::`, the census writer), `chain::samples_with_final_row`, `chain::locators_cover_every_body`, `chain::repeats_counted`, `chain::provenance_off_writes_no_sightings`, `chain::no_sighting_before_its_body` (proptest, 200 random epochs with injected failures) | [flow.md#epoch](flow.md#epoch), [data.md#write-chain](data.md#write-chain), [data.md#samples](data.md#samples) |
| v0.4 | `chain::by_arrival_never_skipped` | [flow.md#epoch](flow.md#epoch) |
| v0.5 | `chain::retry_is_idempotent` (`transitions` and `retention` written twice), `chain::late_richer_row_counted` | [data.md#transitions](data.md#transitions), [statistics.md#level-raise](statistics.md#level-raise) |
| v0.2 | `live::no_thrash_above_bucket` | [collect.md#live](collect.md#live) |
| v0.2 | `governor::sole_source_closes_first` | [flow.md#governor](flow.md#governor) |
| v0.3 | `relays::live_first_under_memory` | [collect.md#relays](collect.md#relays), [config.md](config.md) |
| v0.3 | `evidence::collect_rows_are_checks` | [collect.md#backoff](collect.md#backoff) |
| v0.3 | `governor::prune_under_history_guard`, `disk::auto_value` | [flow.md#disk](flow.md#disk) |
| v0.3 | `alerts::every_rule_has_fix_and_anchor` | [flow.md#alerts](flow.md#alerts) |
| v0.3 | `prune::restart_after_crash` (`--before`; `--import` from v0.4, `--kind` from v0.5) | [data.md#prune-restart](data.md#prune-restart) |
| v0.4 | `month_replace_leaves_no_old_row` | [statistics.md#month-replace](statistics.md#month-replace) |
| v0.4 | `month_kept_after_source_removed` | [statistics.md#month-kept](statistics.md#month-kept) |
| v0.3 | `backup_expiry_keeps_bases` | [deploy.md#backup](deploy.md#backup) |
| v0.3 | `init::golden_files` (every flag combination byte-identical to its golden copy, with the machine facts and the clock fixed; the lines for kinds 5 and 62 with their comment when `--kinds` holds a replaceable or addressable kind and with `--store meta`; `--provenance off` the one file with a warning by design), `init::refuses_below_smallest_memory` (3.4 GB available: exit 2, no file; `--force` writes the default file) | [config.md#init-tests](config.md#init-tests) |
| v0.3 | the outage drill with `collect` running (no relay changes health) | [census.md#exit-tests](census.md#exit-tests), [docs/EXIT.md#v0.3](../EXIT.md#v0.3) row 9 |
| v0.2 | `spot::depth_limit_keeps_class` | [collect.md#spot-checks](collect.md#spot-checks) |
| v0.2 | `probe::until_ignored_is_not_paged`, `probe::page_from_short_page` | [collect.md#class](collect.md#class) |
| v0.2 | `neg::remote_ids` | [collect.md#nip77](collect.md#nip77) |
| v0.3 | `retry::blocked_403_drops_actor` | [collect.md#backoff](collect.md#backoff) |
| v0.3 | `host::cli_in_budget` | [collect.md#limits](collect.md#limits) |
| v0.3 | `start::announcement_pauses_and_resumes` | [collect.md#start-stop-crash](collect.md#start-stop-crash) |
| v0.3 | `alerts::setup_gaps_do_not_set_verdict` | [flow.md#alerts](flow.md#alerts) |
| v0.3 | `cycle::one_executor`, `cycle::refused_never_judges`, `cycle::refusing_live_answers`, `cycle::live_socket_limits` (replay mode `LimitConn`), `cycle::blocked_403_daily` (with `cf-mitigated`), `dial::both_families` (replay mode `BrokenAaaa`), `cycle::state_log_outcomes`, `cycle::address_counts`, `cycle::health_needs_answer`, `cycle::collect_rows_by_time`, `cycle::outage_drill` | [census.md#exit-tests](census.md#exit-tests) |
| v0.3 | `backup_after_killed_piece`, `backup_lock_single_writer` | [deploy.md#backup](deploy.md#backup) |
| v0.3 | `upgrade_during_backup` | [deploy.md#upgrade](deploy.md#upgrade) |
| v0.3 | `canon_loader_local_only` | [security.md#secrets](security.md#secrets) |
| v0.1 | `retry::ladder` | [collect.md#backoff](collect.md#backoff) |
| v0.1 | `live::keepalive`, `live::recovery_from_gap` | [collect.md#live](collect.md#live) |
| v0.2 | `probe::classify` | [collect.md#class](collect.md#class) |
| v0.2 | `retry::refused_never_changes_health`, `retry::retry_after_honoured`, `retry::notice_words`, `retry::violation_ladder` | [collect.md#backoff](collect.md#backoff) |
| v0.2 | `live::pause_ends_session`, `live::guard_closes_subscriptions` | [collect.md#live](collect.md#live) |
| v0.2 | `walk::boundary_second_not_lost`, `walk::saturated_second`, `walk::no_infinite_loop`, `walk::short_page_is_not_end`, `walk::out_of_filter_counted`, `walk::one_request_in_flight`, `walk::host_ceiling`, `walk::refused_ends_at_point_reached`, `walk::absence_spot_check` | [collect.md#req-walk](collect.md#req-walk) |
| v0.2 | `neg::local_set_own_sightings_only`, `neg::window_cut_by_count`, `neg::need_sample`, `neg::have_sample`, `neg::wanted_survives_crash`, `neg::unserved_id_covers_window` | [collect.md#nip77](collect.md#nip77) |
| v0.2 | `spot::need_sample_not_served_is_violation`, `spot::have_sample_served_is_inconsistent`, `spot::walk_missing_known_id_served_is_inconsistent`, `spot::walk_missing_known_id_gone_is_ok`, `spot::auth_refusal_not_checkable`, `spot::three_in_a_row_move_down` | [collect.md#spot-checks](collect.md#spot-checks) |
| v0.2 | `plan::recovery_window_asked`, `scheduler::gap_above_page_asked_again`, `scheduler::recovery_window_keeps_cursor` | [collect.md#recovery-windows](collect.md#recovery-windows) |
| v0.2 | `dedupe::stored_without_sighting_is_known` | [collect.md#dedupe-map](collect.md#dedupe-map) |
| v0.3 | `collect::copy_after_prune_stores_its_body`, `collect::cold_rows_go_before_the_drop`, `collect::neg_session_open_across_the_pause`, `collect::start_waits_for_the_pause`, `collect::lost_lock_session_during_a_prune`, `prune::pauses_collect`, `prune::waits_for_a_killed_insert`, `prune::fences_a_writer_without_its_session`, `prune::give_up_writes_no_row`, `prune::pause_session_lost`, `prune::pause_lost_in_the_wait`, `prune::finish_loses_its_pause`, `collect_lock::new_fence_stops_the_writer`, `collect_lock::fence_or_lock_is_seen` | [collect.md#prune-pause](collect.md#prune-pause) |
| v0.2 | `session::written_window_is_read_window`, `session::pause_never_covered`, `session::nothing_covered_by_failed_check` | [collect.md#sessions](collect.md#sessions) |
| v0.2 | `addr::table_matches_spec` | [collect.md#limits](collect.md#limits) |
| v0.2 | `start::repair_after_unclean_stop`, `start::cut_epoch_completed_at_start`, `start::replace_refused_stops_the_start` | [collect.md#start-stop-crash](collect.md#start-stop-crash) |
| v0.2 | `chain::journal_row_until_acknowledged`, `chain::complete_journal_writes_stored_bodies_only`, `chain::epoch_number_above_journal`, `chain::completion_waits_for_a_running_insert`, `chain::earlier_insert_cancelled_at_start`, `chain::skipped_locator_runs_beside_next_epoch`, `chain::foreign_query_holds_no_chain_id`, `chain::replace_refused_names_the_table` | [flow.md#epoch](flow.md#epoch), [data.md#writer-stopped](data.md#writer-stopped) |
| v0.2 | `doctor::journaled_cut_epoch_is_no_fault`, `doctor::waits_for_a_running_chain_insert`, `doctor::foreign_query_is_no_chain_insert`, `doctor::no_processes_read_is_an_error` | [cli.md#doctor](cli.md#doctor) |
| v0.3 | `doctor::journal_keeps_day_open` | [statistics.md#day-job](statistics.md#day-job) |
| v0.3 | `relays::live_budget_order`, `relays::no_rotation` | [collect.md#relays](collect.md#relays) |
| v0.3 | `net::user_agent_on_every_request` | [collect.md#user-agent](collect.md#user-agent) |
| v0.3 | `retry::pause_shared_by_roles` | [collect.md#backoff](collect.md#backoff) |
| v0.3 | `addr::cdn_exempt`, `host::budget_enforced`, `host::refused_wins` | [collect.md#limits](collect.md#limits) |
| v0.4 | `chain::by_arrival_never_skipped`, `arrival_walk_survives_locator_skip` | [flow.md#epoch](flow.md#epoch), [data.md#locators](data.md#locators) |
| v0.4 | `relay_map_undo` | [data.md#canonical](data.md#canonical) |
| v0.4 | `write_relay_span_equals_versions`, `authors_exclude_gift_wrap_keys`, `seen_only_here_equals_direct`, `overlap_groups_two_way`, `replication_month_equals_direct`, `outbox_share_direct`, `deletion_targets_same_author` | [statistics.md#claim-tests](statistics.md#claim-tests) |
| v0.3 | `prune_keeps_statistics` (with `prune --before`; one `keep` round from v0.4, `prune --kind` from v0.5) | [config.md#prune](config.md#prune) |
| v0.4 | `keep_removes_whole_months` | [config.md#keep](config.md#keep), [config.md#prune](config.md#prune), [docs/EXIT.md#v0.4](../EXIT.md#v0.4) row 11 |
| v0.4 | `cycle::operator_alias`, `cycle::operator_alias_pair` | [census.md#exit-tests](census.md#exit-tests) |
| v0.5 | `audit::walk_gone_rows` | [collect.md#audit](collect.md#audit) |
| v0.5 | `spot::restricted_never_sampled` in an authenticated session | [collect.md#spot-checks](collect.md#spot-checks) |
| v0.5 | `removal_causes_equal_direct`, `removal_table_equals_audit_rows`, `relay_lag_declared_only`, `delay_first_late_classes`, `replication_month_equals_direct` (`held_at_last_audit`) | [statistics.md#claim-tests](statistics.md#claim-tests) |
| v0.5 | `probe::read_back_authenticated` (replay modes `AuthorOnly` and `NoReadChallenge`), `alias::volatile_nip11` (`CatchAll`), `alias::pair_rules`, `alias::pair_same_server` (`TwoPorts`), `nip66::r_auth_write_only` (`WriteAuth`), `nip66::r_writes_kind_refusal` (`KindAllowList`), `nip66::cdn_no_location`, `nip66::rtt_median_vantage` | [census.md#exit-tests](census.md#exit-tests) |
| v0.6 | `private_requires_token`, `gateway_address_is_not_trusted`, `xff_ignored_from_edge_gateway` | [security.md#public-mode](security.md#public-mode) |
| v0.3 | `samples::one_row_per_asked_id`, `samples::written_with_final_row`, `samples::no_row_without_request`, `samples::restricted_never_written` | [data.md#samples](data.md#samples) |
| v0.3 | `spot::samples_rows_match_outcomes`, `spot::missing_known_counts_all` | [collect.md#spot-checks](collect.md#spot-checks) |
| v0.8 | `spot::deleted_target_after_request` | [collect.md#spot-checks](collect.md#spot-checks) |
| v0.8 | `arrival_spread_equals_direct`, `id_checks_equals_direct`, `id_checks_rates_never_pooled`, `deletion_compliance_equals_direct`, `no_holder_left_equals_direct`, `selective_absence_equals_direct` | [statistics.md#v08](statistics.md#v08), [Confounding cases](#confounding-cases) |
| v0.9 | `search::analyzer_v1_vectors` | [api.md#search](api.md#search) |
| v0.9 | `config::search_cost`, `search::memory_stop` | [config.md#search-cost](config.md#search-cost), [config.md#search-guard](config.md#search-guard) |
| v0.5 | `own_events::one_per_address`, `own_events::retry_same_bytes`, `own_events::send_gives_up_event_stays`, `own_events::expired_removed` | [nip66.md#own-events](nip66.md#own-events) |
| v0.9 | `own_events::served_equals_pushed`, `own_events_not_writable` | [api.md#archive-relay](api.md#archive-relay) |
| v0.10 | `follow_span_equals_direct`, `author_counts_equals_direct`, `relay_reach_equals_direct`, `zap_amount_vectors`, `zap_month_equals_direct`, `rank_equals_reference`, `rank_at_past_cut`, `rank::threads_same_bytes`, `rank_no_output_without_convergence`, `rank_over_bound_does_not_run`, `rank::walk_vectors`, `rank::walks_threads_same_counts` | [statistics.md#v010](statistics.md#v010) |
| v0.10 | `nip85::derivation_vectors`, `nip85::event_vector`, `nip85::changed_only`, `nip85::leave_floor_deletes`, `nip85::served_equals_pushed`, `nip85::floor_set_complete`, `nip85::no_event_below_floor`, `nip85::off_signs_nothing`, `nip85::key_separation`, `nip85::seed_change_new_key` | [nip85.md#tests](nip85.md#tests) |

Release: v0.1; the named tests from the release written next to each.

<a id="confounding-cases"></a>
### Statistics of v0.8 and v0.10: their direct-query tests

Each statistic of v0.8 and v0.10 has a test that compares the table with a direct query on a fixture, and the fixture holds the case that its name must survive ([statistics.md#rules](statistics.md#rules), rule 11). The tests of the statistics of v0.4 and v0.5 are in [statistics.md#claim-tests](statistics.md#claim-tests). The exit row of its stage runs the test ([docs/EXIT.md](../EXIT.md)).

| Statistic | Test | Confounding case in the fixture | Exit row |
|---|---|---|---|
| arrival spread across relays | `arrival_spread_equals_direct` | a live arrival after the 7-day horizon; a `req` sighting; an alias address; an import pseudo relay; a step run twice | v0.8 row 3 |
| answers to id checks, two rates | `id_checks_equals_direct`, `id_checks_rates_never_pooled` | a paged relay with only `known` samples (no "announced" rate, not 0); `not_checkable` answers; a `deleted_target` row that the rates leave out | v0.8 row 3 |
| deletion compliance on relays that received the request | `deletion_compliance_equals_direct` | a relay that held the target and never had the request; a relay that served the target to the check; a `gone` row; a horizon; a kind 1059 target (unknown) | v0.8 row 3 |
| no audited holder still has it | `no_holder_left_equals_direct` | an event `back` on one holder; a holder never audited; a copy gone below a horizon; a superseded version | v0.8 row 3 |
| author-selective absence | `selective_absence_equals_direct` | an author whose client writes to one declared relay only; 20 events on one day; a superseded and a deleted event; a session that ended before the event was first seen; a relay that states `payment_required`; a horizon; a `gone` row on an audited relay | v0.8 row 3 |
| relay reach, availability and latency apart | `relay_reach_equals_direct` | a census gap; a refusal pause; a round with status `unknown`; a `limited` round (a live socket while fresh dials fail); a Tor relay; collect's evidence of an outage the census did not see | v0.10 row 6 |
| receipt amounts, unverified | `zap_month_equals_direct`, `zap_amount_vectors` | one invoice in two receipts; a request whose `p` or `amount` differs; a receipt with no `P`; a testnet invoice; a `p` amount that does not end in 0; a self-zap; a receipt signed by the receiver; an invoice above 1,000,000 sats | v0.10 row 6 |
| rank from the seeds' point of view | `rank_equals_reference`, `rank_at_past_cut`, `rank_no_output_without_convergence` | a dangling node; a cycle; two seeds; a node with no list; an empty winner; a version first stored after the cut; a run that does not converge in 256 passes | v0.10 row 3 |
| follows gained and lost | `follow_span_equals_direct` | three versions of one author with an unfollow and an empty winner; a version stored after its `created_at`; two versions at one `created_at`; a version at `meta`; a future version | v0.10 row 3 |
| counts beside the rank | `author_counts_equals_direct` | a mention by `e`; a reaction with two `p` tags; a self-reaction; two reports of one author against one key; a gift wrap | v0.10 row 6 |

Release: v0.8; v0.10.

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

**`core::rank` (v0.10)** is one pure module: it takes node-number pairs and the seed numbers, and returns scores, the scale and walk counts; the job and serve do every read and write ([statistics.md#rank](statistics.md#rank)). It lives in `core` because both `jobs` and `serve` use it and role crates do not depend on each other ([Dependency rules](#dependency-rules)). Its tests, with no fuzz target (it parses no outside bytes):

- `rank::equals_dense_reference`: on generated graphs of up to 200 nodes with dangling nodes, cycles and 1 to 5 seeds, every score is within 10⁻¹² of a dense matrix computation written apart in the test (the solve of (I − αM′) r = (1 − α) s, M′ with the dangling columns sent to the seeds).
- `rank::stops_on_convergence`: the pass count is the first at which the L1 change is below 10⁻⁸; a graph built not to converge in 256 passes returns "not converged" and no scores.
- `rank::threads_same_bytes`: 1, 2 and 8 threads give equal score bytes on a graph of 1 M random edges.
- `rank::dangling_mass_to_seeds`: the scores sum to 1 within 10⁻¹² on every generated graph, and a graph whose only out-edges point to a dangling node equals the hand-computed answer.
- `rank::scale_values`: the worked values of [statistics.md#rank](statistics.md#rank) (0, 5, 16, 35, 55, 74, 100).
- `rank::walk_vectors`: SplitMix64 from seed 0 gives `e220a8397b1dcdaf`, `6e789e6aa1b965f4`, `06c45d188009454f`; from seed 1234567 gives 6457827717110365317, 3203168211198807973, 9817491932198370423; the walk seed of source `3bf0c63f…aefa459d` and run 412 is 1948377002774608401, with walk 0 and walk 1 starting at `e1cda20fee3ba5f5` and `b73019c62a8baf33` (computed with the Rust implementation of the rule).
- `rank::walks_threads_same_counts` and `rank::walks_match_power`: on a graph of 1,000 nodes, the walk scores from one source are within 3 standard errors of the power iteration from that source.

About 450 product lines (estimate).

Release: v0.1; `core::rank` v0.10.

<a id="fuzz"></a>
### Fuzzing

Every parser of outside bytes has a fuzz target. The targets run every night in hosted CI, 25 minutes each. A crash opens an issue with the minimized input, which becomes a unit test. The cargo-fuzz projects are outside the workspace (`crates/<crate>/fuzz`) and build with the nightly toolchain only in that job.

The `fuzz` job of `ci.yml` is one job per target found under `crates/*/fuzz/fuzz_targets/`, each with its own timeout, so one slow target never stops the others; with no target it runs nothing. Each job keeps its corpus directory (`crates/<crate>/fuzz/corpus/<target>`) between runs: it restores the newest cache of its target and saves its own, also after a crash (`actions/cache`, key per target and run, restore by prefix). An issue that adds a fuzz target adds only the target and the check of rule 3 "fuzzed" ([Dependency rules](#dependency-rules)); it never edits `ci.yml`, so it needs no owner merge.

| Target | Crate | Property | Release |
|---|---|---|---|
| `event_parse` | core | no panic; if `parse` accepts, the canonical serialization recomputes the same id; duplicate keys refused | v0.1 |
| `relay_msg` | net | no panic; no allocation over the message limit | v0.1 |
| `url_canonical` | core | `canonical(canonical(u)) == canonical(u)`; no userinfo accepted; no special address accepted | v0.1 |
| `neg_msg` | net | a malformed NIP-77 message closes the session with an error, never a loop | v0.2 |
| `nip19` | core | no panic; decode then encode gives the input; a coordinate with any `d` value round-trips | v0.3 |
| `filter_json` | query | no panic; every accepted JSON filter becomes a `Filter` inside the limits | v0.4 |
| `cursor` | query | no panic; a forged cursor never changes the filter | v0.4 |
| `nip11_doc` | census | a huge or strange NIP-11 document does not grow memory over the limit | v0.5 |
| `http_filter` | serve | no panic; every accepted query string and POST body becomes a `Filter` inside the limits; every relay path splits as [api.md#relay-path](api.md#relay-path) says | v0.6 |
| `relay_client_msg` | serve | no panic on `REQ`, `COUNT`, `NEG-OPEN`, `AUTH` frames from a client | v0.9 |

Release: v0.1 and as in the table.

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

`LimitConn { per_address, over }` answers a connection past the limit with `Over::Http503` or `Over::Drop`. `BrokenAaaa` is set at spawn; `Handle::broken_aaaa(relay)` gives the host name, the IPv6 address and the IPv4 address of the fixed table. The handle changes the network at run time: `set_hostile(relay, mode)` (a socket opened before keeps its mode), `stop_backend(relay)` (every upgrade gets 503, the open sockets close), and `cut_all()` and `restore_all()` (every relay refuses TCP, then serves again: the egress loss of `cycle::outage_drill`).

| Hostile relay | What it does | Expected behaviour | Release |
|---|---|---|---|
| `Flood` | 242 months of history at 5,000 events/s | per-relay limit (live 500/s, burst 5,000) and history credit: it does not starve the others; cold parts bounded per epoch | v0.2 |
| `Huge` | one 64 MiB message | over the message limit (`max_event_size` + 1 KiB; 2 MiB in NIP-77): read and dropped, never held; a message-limit gap of its session, on `ws` and `wss`; the socket stays for an `EVENT` (a live session ends there and the next starts on the same socket), and ends for a message that is no `EVENT` ([config.md#event-size](config.md#event-size)); memory does not rise | v0.2 |
| `BadSigs` | 10,000 wrong signatures per second | above 1% invalid: disconnect, wait from 15 min; a counter, never a sighting | v0.2 |
| `ForgedCopy` | serves a known id with a different, invalid signature | the fingerprint differs, the full check fails, no sighting | v0.2 |
| `Slow` | 1 byte per second | 30 s of silence inside a request: gap marker; the permit returns to the pool | v0.2 |
| `SameSecond` | 600 events with one `created_at` | a full page inside one second: saturated gap, then split by kind | v0.2 |
| `AdvertisePopular` | announces popular ids it does not hold | the random sample of announced ids is not served: `violation`, no `neg` sighting for them | v0.2 |
| `Advertise` | announces 1 M ids by NIP-77 and serves none | the 20 random announced ids are not served: session marked `violation`; at 1 M wanted it loses its NIP-77 credit; the session never ends `ok` | v0.2 |
| `HideFromSet` | leaves events out of its NIP-77 set, and with `broad_req` out of broad `REQ` answers too, and still serves them by `ids` | the spot checks (the `have` sample, and the ids held elsewhere for events this installation holds only from other relays) ask them by id; a served one makes the session `inconsistent`, which covers nothing ([collect.md#spot-checks](collect.md#spot-checks)) | v0.2 |
| `EmptyAnswer` | answers every broad filter with an immediate `EOSE` (an empty NIP-77 set, a `COUNT` of 0) and serves known ids by `ids` | the spot check finds the known ids missing from the walk: status `inconsistent`, which covers nothing; the probe marks "broad filters refused", also on a fresh database where this installation knows no id of that relay (the probe then asks ids held elsewhere) | v0.2 |
| `Refuse` | HTTP 429 or 403 (with or without `cf-mitigated: challenge`), or 503 with `Retry-After`, on the upgrade; `CLOSED rate-limited:`; a rate `NOTICE`; and 503 without `Retry-After` | the refusal class: a per-host pause of at least `Retry-After`, shared with census; health unchanged; no retry after 2 s; a 503 without `Retry-After` is a failed connection, not `refused`; the `open` row keeps the headers | v0.2; the kept headers v0.3 |
| `LimitConn` | an nginx-like proxy: at most 2 connections per client address, the third answered with HTTP 503 without `Retry-After`; or new connections dropped while the open ones are served | rounds with a socket that delivers are `limited`: health unchanged, never `down` or `dormant`, collect keeps its sockets (`cycle::live_socket_limits`) | v0.3 |
| `BrokenAaaa` | the fixed-table resolver of the guard tests gives an AAAA address on which nothing listens and an A address that serves | the dial falls back to IPv4 (RFC 8305); the relay is `up`; the `open` row records `tcp_v6 = port-closed` (`dial::both_families`) | v0.3 |
| `WriteAuth` | reads open; every `EVENT` answered `auth-required:`; NIP-11 `auth_required: true` | the 30166 carries no `R auth` value (`nip66::r_auth_write_only`) | v0.5 |
| `KindAllowList` | accepts kind 1 and answers kind 30078 with `blocked:` | the probe's refusal sets no `R writes` (`nip66::r_writes_kind_refusal`) | v0.5 |
| `DropWhenUnread` | keeps 16,384 events per subscriber and skips the rest when the client does not read | a live pause longer than the limit ends the live session at the pause (`interrupted`) and recovery asks the gap by `req`; the record has every served event | v0.2 |
| `Malformed` | duplicate keys, missing fields, wrong types, unknown extra keys | each case rejected with its reason and counted; an extra key is dropped and counted | v0.2 |
| `NoPong` | stops answering pings on a live socket | two missed answers close it; coverage stops at the last answer | v0.2 |
| `NoEose` | answers a `REQ` with its stored events and never sends `EOSE`; the subscription gets live events from the `REQ` on | events in the first 30 s are `req` copies of a session of their own; the live session starts at the first event received after 30 s, with `"start":"first_event"` in its filter (`actor::session_starts_at_eose`, [collect.md#live](collect.md#live)) | v0.1 |
| `IgnoreUntil` | answers a `REQ` with `until` with events above `until` | the probe's history step fails: the relay is not class `paged` ([collect.md#class](collect.md#class), `probe::classify`) | v0.2 |
| `DepthLimit` | serves the last 30 days; answers older windows with an immediate `EOSE` and still serves old ids by `ids` | the recent windows stay `ok`, the class stays `paged`, a depth limit is written (`spot::depth_limit_keeps_class`, [collect.md#spot-checks](collect.md#spot-checks)) | v0.2 |
| `PageCap` | ends the answer to each `REQ` filter without `ids` at N events, newest first, with or without `limit`, as strfry ends one at 500; its NIP-77 set and a filter with `ids` are not cut | a live recovery that reaches the cap gets the newest N events; history asks the recovery window again and its session covers it `ok` (`scheduler::gap_above_page_asked_again`, [collect.md#recovery-windows](collect.md#recovery-windows)) | v0.2 |
| `RefuseOld` | answers each `REQ` whose filter has no `ids` and an `until` below a given time with `CLOSED restricted:`, and serves every other request as a normal relay | the session of that window ends `refused_auth` and covers nothing; history asks the relay nothing at or below the window until the next probe: one request for it, not one at each step of the plan (`scheduler::refused_window_asked_once`, [collect.md#history-asks](collect.md#history-asks)) | v0.2 |
| `AuthIds` | answers each `REQ` whose filters all have `ids` with `CLOSED auth-required:`, sends no `AUTH` challenge, and serves every other request as a normal relay of its class; optionally leaves the events of `HideFromSet` out of its NIP-77 set and broad answers | the ids that the spot checks ask count as not checkable, never as served or not served, and a NIP-77 need id so answered is not asked again (`spot::auth_refusal_not_checkable`, [collect.md#spot-checks](collect.md#spot-checks)) | v0.2 |
| `CatchAll` | answers on any path of one host with the same events; optionally a NIP-11 document only at `/`, whose `created_at_lower_limit` changes on each request | the alias test makes the paths aliases (step 2 decides nothing, `alias::volatile_nip11`); per-host cap on candidates | v0.5 |
| `TwoPorts` | one relay served on two listeners (two loopback ports) with the same events and access answers; a variant serves two relays with other events, one per listener; a variant sends an `AUTH` challenge on the second listener only | the pair test, with the first socket as the `ws` side and the second as the `wss` side (replay has no TLS): alias for one relay, separate for two relays and for the `AUTH` challenge on one side (`alias::pair_same_server`) | v0.5 |
| `AuthorOnly` | serves kinds 78 and 30078 only to their authenticated author (NIP-78), and kinds 4 and 1059 only to a party | the write probe reads back on a connection authenticated with the probe key: `stored` and `retained` `ok`, never `missing` (`probe::read_back_authenticated`); collect samples none of these kinds and claims no absence for them ([collect.md#restricted](collect.md#restricted)) | v0.2 (the restricted kinds, `spot::restricted_never_sampled`); v0.5 (the write probe read-back) |
| `NoReadChallenge` | lists 42 in the `supported_nips` of its NIP-11 document and sends no `AUTH` challenge on a connection that only reads; three forms: it takes an `EVENT` without AUTH and serves it; it takes an `EVENT` without AUTH and answers every read of it with an empty `EOSE`; it takes an `EVENT` only after AUTH, with the challenge sent only with the refused `EVENT`, and answers every read of it with an empty `EOSE` | the read-back of the write probe is anonymous and is judged by the write alone, at most 2 s after the relay's first answer: `ok`; `fail` `missing`; `skip` `not-applicable` (`probe::read_back_authenticated`, [census.md#write-probe](census.md#write-probe)) | v0.5 |
| `Rebind` | a host name that resolves to a public, then a private address (answers from the fixed table resolver of the guard tests, [census.md#dial-guard](census.md#dial-guard)); a NIP-11 redirect to a private address (served by replay) | the guard connects only to the pinned public address; the redirect is refused ([security.md](security.md#dial-guard)) | v0.1 guard, v0.5 NIP-11 |

<a id="replay-paths"></a>**Relays on one listener.** `Server::spawn_with_paths` puts relays on one listener of `127.0.0.1`, each at its own path; a path of no relay gets HTTP 404. From v0.5 an entry can also be a relay for its path and every path below it (`/relay` and `/relay/<anything>`), and one relay per listener can be the default, which takes every path of no other relay. The match order is the exact path, then the longest path with a relay below it, then the default. So one listener can be a host that is catch-all only below a parent path (`alias::parent_path`), or the haven form: `/inbox` is one relay with its own NIP-11 document, and every other path, `/inbox/x` included, reaches the default relay (`alias::document_rule_replay`).

The gate and hosted CI run a small version (a few seconds) on generated, signed events (`fixtures::synthetic`), because hosted CI has no copy of the test corpus. Months of the test corpus (`fixtures::month`) are used only by the load test and the `tools/longrun` jobs on the development VM. The numbers are measured in load test row 5.

<a id="replay-serve"></a>**A file of events as relays.** `bigbrotr-replay serve --events <file.jsonl> [--relays N] [--listen <addr:port>]` serves the signed NIP-01 events of a file (one event per line) as N relays (default 1) at `ws://<listen>/r0` to `/r<N-1>`, each with every event of the file, for paged `REQ`, NIP-77, `COUNT` and live, with the served log. A held-out script runs it as a container on the Compose network of the installation it feeds (`docker run --network <project>_default ghcr.io/bigbrotr/bigbrotr-replay:dev-<sha> serve …`), so it can give an installation events that the script made and signed itself ([EXIT v0.4](../EXIT.md#v0.4) row 3).

The dial guard blocks loopback and private addresses, so a test binary reaches the replay server only when built with the Cargo feature `test-dial`. The feature lets the guard allow loopback and the Compose test network, nothing else. It is never in a release build, and it changes nothing else: a `test-dial` build differs from a release build only in the allow list of the guard. Every test that talks to the replay server uses it, the load test included. A held-out script that installs a `test-dial` build takes the CI artefact `candidate-test-dial` ([The gate and the CI tiers](#ci)); the release workflow never builds it, so no release image has it. The release build job of hosted CI builds without it and checks that the release binary refuses a host name that resolves to 127.0.0.1 with `blocked-address` (a literal loopback URL is already refused by URL rule R10 before any dial; details in [collect.md](collect.md#dial-guard)). The full gate builds no release binary, so it cannot run this check.

The NIP-77 client (`net::neg`) and the replay server use the same `negentropy` crate, so a gate test cannot see an interoperability bug. That proof comes from real relays: the held-out NIP-77 check of v0.2 ([Tests and exit checks by release](#release-tests)).

Release: v0.1 server (paged REQ and live); v0.2 NIP-77 serving (with the `negentropy` crate, for set reconciliation only) and the served log; hostile modes as in the table.

<a id="load-test"></a>
### Load test L

The load test answers two questions: does a queue between two stages hide a bottleneck, and does any copy get lost under pressure? Its setup and units are in [flow.md](flow.md#load-test): real sockets, real engines, the binary built with `test-dial`, the replay server serving the test corpus as relays, steps at 1, 10, 50 and 100 × live, memory judged on cgroup `memory.current` and on `oom_kill` = 0 as [the report](#load-report) counts it. The rows and their pass values are in [docs/EXIT.md#load-test](../EXIT.md#load-test): rows 0 to 5 are v0.2 exit rows, rows 6 (`id_index` rebuild) and 7 (`prune --before` under the collection guard) are v0.3 exit rows, because the locator rebuild and `prune --before` are v0.3 mechanisms. This section holds the harness and the tests that sit next to the rows.

Harness: `cargo run --release -p bigbrotr-replay -- loadtest --compose <file> --corpus <dir> <flags>` against a Compose stack; `tests/load/run <flags>` is the `tools/longrun` entry that runs it on the development host with the same flags and prints `rows_passed <n>`, and `tests/load/crash-drill --cycles 20` prints `acked_epochs_checked <n>`. The product binary has no test code. The copy rates of the rows (23.08 and 35 copies per event) are upper bounds: with aliases merged the test corpus has 9.69 sightings per event (measured).

<a id="load-flags"></a>**Flags**, one per test of the table below: `--rows <list>` (load test rows, default `0-5`; row 0 runs after every step and in rows 3 to 7 whatever the list); `--memory <size>` and `--relays <answer>` (the `bigbrotr.toml` of the stack; default `24GB` and the 2,000 replay relays); `--scale [--minutes N]` (5,000 relays, 2,500 of them answering, 1 × live; one step of N minutes, default 20; the whole test of v1.0 lengthens it); `--read-load [--through-serve]`; `--public-load`; `--quick` (10 minutes on a synthetic corpus generated on the spot). `gates/density/run` (job `density`) takes `--rows N` (the sightings of the month, default 10 G), `--max-hours H` (default 11: a step that does not fit in the time left is skipped and the report says `partial`) and `--db NAME` (the scratch database, default `density`); `gates/multimonth/run` (job `multimonth`) runs with no flags; `--quick` (2 months at 1/1,000 density), `--self-test` (`--quick`, then the checks of the harness) and `--sync-rows N` (the sightings of the history sync, default one month) are for its checks. Both write the same report with their rows.

<a id="load-rows"></a>**Rows 4 and 5 in a run.** The replay server plays 2,000 relays: 1,984 fed relays, which serve the test corpus live and hold nothing, and after them the 16 hostile relays of load test row 5 ([flow.md](flow.md#load-test)), one per mode, on a loopback address of their own. Each hostile relay holds a generated corpus of three blocks (from 20 h ago, the probe's ids held elsewhere of the last 24 h; from 60 days ago, deeper than the 30 days of `DepthLimit`; and of 2023) and 100 events of kinds 4 and 1059 that `p`-tag no key of the installation; the harness feeds every one of them to 10 fed relays, so the installation holds each id from another relay. `DepthLimit`, `IgnoreUntil` and the rate-limited host are `paged` relays, the others NIP-77 relays. A run does row 3 first when its `--rows` holds 3, on a stack of its own ([Row 3 in a run](#load-row3)), then the steps, then row 4, then row 5, the last row (the idle pools are read after it). Up to row 5 the hostile relays are stopped, and `dormant` in the registry from the instant the stack is up (collect stops their actors at its next read of the registry), so the fed relays alone carry the steps and row 4. Row 4: 1 × live for 3 min, ClickHouse stopped for 60 s, 4 min more. Row 5 starts the hostile relays and makes them `active`: collect reads the registry every 30 s and gives each a new actor that starts from the probe ([collect.md#relays](collect.md#relays)), so every hostile relay is new to the one collect process of the run, with no failure wait from the rows before. Row 5: at 1 × live for the minutes of a step; the slow-reader relay, once it has a live subscription, gets a burst of 40,000 events of the last 100 s, past the live burst of the token bucket and its 16,384-event buffer; then the harness stops the hostile relays and feeds 1 × live for the same minutes, the baseline of the others' live p95. The stop and the start of ClickHouse in row 4 are the one function of the harness that stops and starts a container; a start it made is no memory error of row 2 only when the container ran with the start before it until the stop and had no OOM kill. Row 0 runs during rows 4 and 5 (`during` 4 and 5); during row 5 its `missing` leaves out the hostile relays, whose announced ids and false signatures no sighting may answer: row 5 judges them by its own clauses. With `--rows` that has no 5, the hostile relays stay stopped for the whole run.

<a id="load-row3"></a>**Row 3 in a run.** Row 3 runs first, on a stack of its own: its collect gets its own idle reading (the row `idle`, `during` 3) and goes `down` after it; the steps, row 4 and row 5 run on a new `up`. Why: row 1 judges collect at 1 × live with no history load, and a history session that closed `ok` on an empty window is never asked again ([collect.md#history-asks](collect.md#history-asks)), so history walked in the steps could not be walked in row 3. The 1,984 fed relays hold history ([History on disk](#history-store)): the fed relay of rank r (the order of the export's ranking: by sightings on the events of the files that the export reads, then by name) is a NIP-77 relay for an even r and a `paged` relay for an odd r, so history goes both ways; the 16 hostile relays stay stopped and `dormant`. The fed relays push the newest events of the history export at 1 × live, as in the steps, and the store holds the other events of the export: a pair comes live or from history, never both, and no relay holds an event before it pushes it. **Capacity.** collect asks at most 18 requests a minute of a host (`net::addr::REQUESTS_PER_MINUTE`), and each relay has a host name of its own (`r<i>.replay.test`, `stack::relay_url`); it holds at most 12 history, audit and body fetch sockets on one address ([collect.md#limits](collect.md#limits)), and the relays sit 32 to an address. A `REQ` page and a body fetch carry at most 500 events; the rounds of a NIP-77 session after its `NEG-OPEN` take no request. So the layout gives at most min(relays, 12 × addresses) × 18 / 60 × 500 × the mean JSON of the store, plus the NIP-77 id bytes of the store over 3,300 s: with 1,984 relays on 62 addresses, 744 × 0.3 × 500 × 1,167 B = 130 MB/s, plus about 2.6 MB/s. The harness computes it before `up` and refuses a layout below 1.05 × the `bandwidth` (21 MB/s at 20 MB/s). The row starts at the first history request that a fed relay receives (a `COUNT`, a `NEG-OPEN`, or a `REQ` with `since` or `until` and a `limit` above 0) and lasts 3,600 s. Its measures: `live_p95_s` and `parts_max` as in the steps; `credit_spread` from `bb_store_governor_credit_ratio` of the 10 s tick; `collector_memory_last_first` as in the scale test; `history_mb_s` is the rise of `bb_net_received_bytes_total` of every method but `live` from 300 s to 3,600 s of the row, over those 3,300 s, in MB/s of 10^6 B (the first 300 s are the settle time of [flow.md#credit-settles](flow.md#credit-settles)); `inserts_delayed` and `inserts_rejected` are the rise of `DelayedInserts` and `RejectedInserts` of ClickHouse `system.events` over the hour. At the end of the hour the fed relays refuse each new history request (`CLOSED` or `NEG-ERR`, `blocked:`) and still answer the `NEG-MSG` rounds of an open reconciliation and each fetch by `ids`, so the sessions in flight end: history never runs dry, and the served log would grow while row 0 reads it. Row 0 `during` 3 runs after the hour, once collect acknowledged an epoch past it: the copies of the served log as in the steps (its `live` and `req` lines: an id that a NIP-77 session announced is no copy, and a session that did not end `ok` leaves its window and its `wanted` ids to a later session, [collect.md#nip77](collect.md#nip77); the copy of step 3 of the probe, a `REQ` with `until` and `limit` 1 and nothing else, is a measurement of [collect.md#class](collect.md#class) that hands no copy to collect (`crates/net/src/actor/history/probe.rs`), so the relays log it as `probe`), and each `ok` history session of a fed relay against every event that its relay holds in the session's window, read from the store, but an id that a `neg` session counted unserved. With `--quick`, row 3 lasts 4 minutes on generated events (`created_at` over the 90 days before the live ones), and its settle time is the same part of the row as 300 s of the hour, 20 s, so the row has every measure. Open (v0.3 row 14, [../EXIT.md#v0.3](../EXIT.md#v0.3)): with `--relays seeds:20` the 20 relays sit on one address, so 12 × 0.3 × 500 × 1,167 B = 2.1 MB/s (3.5 MB/s with 20 addresses) plus the NIP-77 ids of the store, below the 4.5 MB/s that the row reads at a `bandwidth` of 5 MB/s: the capacity check refuses that layout, and the same per-host budget bounds collect on 20 real seed relays.

<a id="history-store"></a>**History on disk.** One hour of history at 20 MB/s is 72 GB on the sockets, and a `tools/longrun` job runs in a scope of 8,000,000 KiB, of which the unsent live copies take up to 2.6 GB. So the relays of row 3 answer history from files, not from RAM. Each run builds the store in its `work` folder from its history export (DuckDB, the rows sorted by `created_at`, then `id`; `--quick`: the generated events in that order), writes each file to disk (`sync_all`) before `up`, so its 30 GB do not reach the disk of the engines during the row, and removes it with that folder. At its start a run removes the `work` folders of earlier runs whose process is gone (the pid in `work/pid`): a killed run leaves about 50 GB, the export and the DuckDB spill with the store. The store holds the newest events of the export (but the live ones) until the least bytes that collect can take from them reach twice the length of the row at the `bandwidth` of the stack (2 h, or 8 min with `--quick`): each pair (relay, event) of a NIP-77 relay counts 64 B (one id in an `IdList`), each pair of a `paged` relay its JSON, and each event that no `paged` relay holds its JSON once (its body). So the hour cannot drain it at any split between NIP-77 and paged history. A line that `feed::read_line` skips is not held, and the lines of one id are one event on the union of their relays; a line before the line above it in that order stops the build. The files have records of fixed width, read with `read_at` of the standard library (the workspace forbids `unsafe`, so no `mmap`): `events.jsonl` (the JSON of each event as a frame carries it, `Event::to_json`, one line each in that order), `events.bin` (per event its offset, `created_at` and `id`), `pairs.bin` (per relay its pairs as `created_at`, `id`, event number, in that order), `relays.bin` (the number of events and the bytes of `events.jsonl`, then the first pair of each relay and the number of pairs) and `ids.bin` (`id` and event number, sorted by id). In RAM: the starts of `relays.bin` (8 B per relay) and nothing per event; the build holds 32 KiB per relay and the ids of 1/256 of the events at a time. A relay with a store answers `REQ`, `COUNT`, `NEG-OPEN` and `NEG-MSG` from it by the rules of the relay that holds its events in RAM: a filter reads the pairs of its window newest first, and in one second the lowest `id` first (the order of `newest_first`), and stops at its `limit`; an `ids` filter looks each id up in `ids.bin` and serves it when the relay holds it. A NEG set is the run of `pairs.bin` of its window behind the `NegentropyStorageBase` trait of the `negentropy` crate, read at each use: 0 B per item in RAM. A `NEG-OPEN` filter with more than `since` and `until` (collect sends only those) matches each event of its window and holds its set in RAM, as the relay with its events in RAM does. `Store::open` checks the length of each file against `relays.bin`; a read that fails inside `find_lower_bound`, which returns no `Result`, is kept and turns the answer into `NEG-ERR`. Any other read that fails answers `NEG-ERR` or `CLOSED`, never a part of the events. The reads run off the lock of the relay, so a cold read never holds a live push. A relay with a store answers `EVENT` with `blocked:` and its store never changes. `setup.history` of the report holds `events`, `pairs` and `least_bytes`. Measured (#1372 study): one corpus file of 2,616,019 events has 1,167 B of JSON per event and 17.9 pairs per exported event on its 2,000 top relays, and DuckDB exports it sorted in 31 s on 4 threads; from the page cache a random 44 B record reads in 0.72 µs (`pread`) and the items of a full NEG session (1,000,000 × 44 B) in 10.9 ms. At 20 MB/s that is about 13 to 18 M events and 27 to 33 GB of files, and about 50 to 65 GB in `work` while the export and its sort run (estimates).

<a id="load-report"></a>**The report.** Each run writes one JSON document, `report.json` (its `flags` say which test it is), beside `report.md`, the text for people rendered from it, and `metrics.parquet`, in the folder `<git common directory>/loadtest/<UTC time>/` (`crash-drill/<UTC time>/` for the drill; `git rev-parse --git-common-dir`). That folder is shared by every worktree of the clone, so a report outlives the checkout of a `tools/longrun` job, and a held-out script finds it from any checkout. The harness writes the measured values and no pass mark: a held-out script judges each value against [docs/EXIT.md](../EXIT.md) itself. The density job writes its report in `/work/scratch/density/<UTC time>/` instead, beside its run log and the keys it read, on the scratch disk that holds its engine; it writes no `metrics.parquet`: its time series are in `report.json`. The multimonth job writes no `metrics.parquet` either (its time series are in `report.json`). Its harness writes the report into `/work/scratch/multimonth/<UTC time>/`, beside its run log, its series and the keys it read. A held-out script takes the newest report of the row and reads neither `flags` nor `partial`. So only the test of the row copies `report.json` and `report.md` into `loadtest/<UTC time>/`: a run with no flag whose report is not `partial`. A run with a flag (`--quick`, `--self-test`, `--sync-rows`) and a `partial` run leave nothing there.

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

`commit` is the full commit of the build under test, so the report records which code a proof ran on ([docs/EXIT.md#early-proofs](../EXIT.md#early-proofs)). `oom_kill` holds, per container, the OOM kills of the run, no kill counted twice: the larger of two counts, each of which counts a kill at most once. The first is the `oom` events of the container on the Docker event stream, which the harness follows from `started_ms` to `ended_ms`; a follower that ends before `ended_ms` fails the run with its reason. The second is a sum over the starts of the container (one per raw `State.StartedAt`): per start, the larger, never the sum, of the largest `oom_kill` of the cgroup `memory.events` of that start and 1 when no step of the harness ended that start. The harness samples each container each second and once more at `ended_ms`: the `oom_kill` of its cgroup first, then its `State.StartedAt` and `State.Status`. A step stops and starts a container only through one function of the harness, which records the `State.StartedAt` of each start it makes (row 4 stops ClickHouse). No step ended a start when the next start is not one of those, or when it is the last start and at the sample of `ended_ms` its `State.Status` is not `running` or its cgroup cannot be read; such an end counts as a kill. When that cgroup read fails and the state read after it names a `running` start that no sample before named, the read was of the gap before that start: the harness reads the cgroup once more, after the state, and only this second read decides for the new start. Why (measured on Docker 29.10.1, #1368 and PR #1369): after an OOM kill of the main process and a start by the restart policy, the cgroup of the new start reads `oom_kill 0`, and Docker sets `RestartCount` to 0 on a stop and start. The cgroup of the killed start reads `oom_kill 1` for a short time and then is gone until the next start, so one kill can show in both marks of its start, and their sum would count it twice; it also shows on the stream, so the sum of the two counts would. The sample of `ended_ms` reads the cgroup because the other marks come late: the `oom` event reached the stream 0.4 to 4.7 s after the kill, and 4.6 s after it Docker still answered `running` with the old `StartedAt`; so a kill in the last seconds of the run shows in no other mark. The cgroup is read first: when it reads 0 after a kill, Docker has begun the next start, and the state read after it is `restarting` or has the new `StartedAt`. The second read: a state read waits while Docker ends and starts the container, so after a failed cgroup read it can answer `running` with the new `StartedAt` (16 of 16 kills measured). The start before already counts that kill as its end, and a count of the new start for that failed read would count the kill twice. Docker reports a start `running` only after its cgroup exists (the second read gave `oom_kill 0` each time), so a second read that fails is a kill of the new start. A failed read with a start that a sample before named needs no second read: the cgroup of that start was there and is gone. The stream is followed, not read at the end: the daemon keeps only its last 256 events. A run with no start of its own does not follow it ([docs/EXIT.md#runs](../EXIT.md#runs)); the harness does, because it makes starts: a kill of a child process after the last cgroup sample before a stop that the harness makes shows only on the stream. `containers` holds, per service of the stack, the container `Id` and the raw `State.StartedAt` at the start and at the end of the run, and at the end `State.Status` and `State.OOMKilled`. `corpus_skipped` counts the corpus lines not fed, by reason (`unread`, `too_large`, `invalid`, `ephemeral`, `no_relay`): collect records no sighting for them, so row 0 does not wait for one. The measure `skipped` of row 0 counts, per step, the copies that the replay relays did not send. The relays of the load test hold at most 2.6 GB of unsent copies over all their connections, so the memory of the harness stays bounded when collect reads less than a step feeds; with no room left a relay skips the copy, as nostr-rs-relay does for a subscriber that does not read ([flow.md](flow.md), "Stopping is safe"). A skipped copy has no line in the served log, so row 0 does not judge it: it is not `missing`, and the record does not hold it. `report.md` has the count in its step table and on the line of row 0. The bytes are shared, so a busy relay holds what the others leave: at 100 × live they hold 13.4 s of the copies of all 2,000 relays (measured on the corpus export of a full run: 16.73 copies an event, 1,000 B a copy), more than the copies of a live pause at its limit of 10 s ([collect.md#live](collect.md#live)). A relay skips only when collect is further behind than these bytes over all its sockets; then every relay skips. `setup` holds the shape of the stack: `memory` and `relays` as in its `bigbrotr.toml`, `live_sockets`, `connections`, and `bandwidth_bytes_s` (the `bandwidth` of that file in bytes per second, which row 3's history range is read against). A measure has `row`, `name` and `value`, and `step` (the × live step) or `during` (the row it ran in) where the table says so; a time is p95 or p99 as its name says; `value` is a number, or text for a stage name or a container id. The measures, by `row`:

| `row` | Measures |
|---|---|
| `0` | `missing`, `extra`; once per `step` and once `during` each of rows 3 to 7. `skipped` (the copies that the replay relays did not send, which neither count covers); once per `step` |
| `1` | at `step` 1: `collector_cores`, `clickhouse_cores` (p95 of 10 s samples); at `step` 10: `live_p95_s`, `chain_epoch_max` (the largest chain time over the epoch, a ratio), `parts_max`, `read_pauses` |
| `2` | `events_per_s`, `sightings_per_s`, `memory_errors`, `gives_way` (the stage, text) |
| `3` | `live_p95_s`, `credit_spread` ([flow.md#credit-settles](flow.md#credit-settles)), `collector_memory_last_first` (mean of the last 10 min over the first 10 min), `history_mb_s`, `parts_max`, `inserts_delayed`, `inserts_rejected`, each over the hour of the row ([Row 3 in a run](#load-row3)) |
| `4` | `sessions_not_ended_at_stop`, `resume_s`, `epochs_lost` ([below](#load-rows-measures)) |
| `5` | the clauses of load test row 5 in their order: `others_live_p95_change` (a ratio), `others_lag_s`, `sightings_false_sig`, `sightings_unserved`, `broad_filter_flagged` (1 or 0), `broad_filter_ok_sessions`, `leave_out_not_inconsistent` and `hide_not_inconsistent` (sessions of those two relays not `inconsistent`), `slow_reader_not_ended`, `slow_reader_missing`, `refuse_429_before_120s`, `rate_limited_over_limit`, `flood_pause_ends_max_hour`, `flood_live_closed` (1 or 0), `restricted_samples`, `restricted_absences`, `ignore_until_paged` (1 or 0), `depth_limit_paged` (1 or 0), `depth_limit_written` (1 or 0) ([below](#load-rows-measures)) |
| `6` | `live_p95_s`, `live_x` (the writer rate over live, the setup of the row), `rebuild_covered` (1 when the `id_index` rebuild ran through the whole window of `live_p95_s`, else 0) |
| `7` | `volume_bytes` (the size of the ClickHouse data volume, the setup of the row), `history_guard_reached` and `collection_guard_reached` (1 when free disk fell under that guard during the row, else 0), `credit_zero_ticks`, `live_held_at_guard`, `inserts_rejected`, `prune_freed_bytes`, `resume_s`, `gaps_not_req` |
| `idle` | `pool_bytes` per `pool` (`live`, `history`, `message`) and `during` (the last row of the run; 3 on the stack of row 3): `bb_core_permits_bytes{pool}` of the `/metrics` of collect at the idle point of [flow.md#idle-pools](flow.md#idle-pools), once per run and once more on the stack of row 3, before the harness stops that collect; `collect_container` (text: the `Id`) and `collect_started_ms` (`State.StartedAt` in Unix ms) of the collect container (`docker inspect`), each per `at`: `start` (read after `up`, before the first step or row) and `idle` (read with the scrape). Every start of a process gives a new `StartedAt` (measured, Docker 29.10.1: a restart by the restart policy, `docker restart`, a stop and a start), and a recreated container a new `Id`. Not `RestartCount`: Docker sets it back to 0 at a `docker restart` and at a stop and a start (measured). The harness writes the four values as it reads them and compares nothing: the held-out script requires them equal. The harness starts collect once per stack and never restarts it; a run of rows 0 to 5 has two stacks: row 3 first on its own ([Row 3 in a run](#load-row3)), then one for the steps, row 4 and row 5. Each of the two has its own reading of every value of this row, before its `down`, and then every value of the row carries `during` (3, then the last row of the run). A row that needs another stack (row 7: the 8 GiB volume) gets its own `up` inside its run, and the row `idle` of that run is of its last stack: `start` is read after that `up`. No collect container at a reading, a scrape without the family or without one of the pools is a harness error, never 0 |
| `small` | with `--memory 6GB`: `collector_memory_last_previous` (mean of the last 10 min over the 10 min before) |
| `scale` | `relays`, `answering_relays`, `live_sockets` (the most relays of `relay_status` with socket `connected` at one reading, every 10 s), `live_sockets_min` (the fewest in the second half of the step), `revisit_relays` (socket `revisit`, at the reading of the most), `minutes`, `collector_cores`, `clickhouse_cores`, `collector_memory_first_bytes` and `collector_memory_last_bytes` (the mean of the first and of the last 10 min, or of each half of a shorter step), `collector_memory_last_first`; from the connection log of the replay relays (one line, in Unix µs, when a connection opens, first asks a live subscription and closes), per address: `address_live_max`, `address_other_max`, `address_opens_max` (in any second) and `address_breaches` (the counts over 32 live sockets, 16 other sockets or 4 opens; on the addresses of the relays that never answer only the opens). The server logs an event late by a different amount each time: from the client's `connect` or drop to the log line, p50 0.12 ms and at most 5.9 ms on loopback (9,600 connections at 320 opens/s beside 2,000 open sockets, host load 54 on 28 cores, measured, PR #1660). So the check takes a slack of 10 ms: a close counts 10 ms early but never before its own open, and an opens window is 990 ms |
| `read` | `point_clients`, `scan_clients`, `fed_sightings_per_s`, `fed_events_per_s`, `chain_p50_s` (the largest of the three phases; absent when a phase has no epoch, so the row is not run), `point_p99_ms` (`bb.event_by_id`, `bb.presence_of`, the `bb.relay` row) and `relays_of_event_p99_ms` (`bb.sightings_of`), each over the reads of phases 2 and 3, `writer_sightings_per_s` and `writer_events_per_s` (written while the scans run); per `phase` (1 writer alone, 2 with the lookups, 3 with the scans too): `phase_sightings_per_s`, `phase_events_per_s`, `phase_epochs` (the epochs of collect sealed in the phase: commit time less chain time), `phase_chain_p50_s` (absent with no epoch), `phase_point_p99_ms`, `phase_relays_of_event_p99_ms`, `phase_scan_p99_ms`, `phase_reads`, `phase_refused` (asks that `reader` refused at its 16 queries, asked again: their wait is in the latency) and `phase_failed` (counted at the 600,000 ms time limit of `reader`) |
| `public` | `anon_addresses`, `addresses_at_limit` (of the `anon_addresses`, those that got at least one 429), `addresses_one_48`, `writer_live_x`, `token_requests_per_s`, `operator_event_requests`, `operator_sql_requests`, `over_budget_requests`, `over_budget_other_status` (over-budget requests answered with any status other than 422, 429 or 503, 200 included), `over_budget_slower` (answered after their budget), `live_p95_s`, `read_pauses`, `operator_point_p99_ms`, `operator_503_busy` |
| `density` | `sightings_month`, `events_month`, `sightings_per_event`, `relay_share` (the share of the sightings on the relays of rank 1 to `top` of the test corpus bucket, `top` 1, 10, 100, 1000, per `source`: `bucket`, `profile`, `month`), `fill_s`, `fill_sightings`, `fill_events`, `chain_epoch_max`, `chain_p50_ms`, `chain_p99_ms` and `parts_max` (per `step` 1 and 10), `merge_quiet_s`, `parts_after_merge` (per `table`), `compaction_need_bytes` and `free_bytes` (the free disk before and at its low point during the `OPTIMIZE FINAL` of `events`; with `table` `sightings` for the second one), `read_ms` (p99) and `read_p50_ms` (per `path` of the `plan` names, `parts` 1, 10, 30, 100 and `mode` `cold` or `warm`), `optimize_final_s` (per `table`: the one `OPTIMIZE FINAL` of a full-density `events` partition, then the one of `sightings`; present when it ran), `import_orders` (a list of the orders run: `oldest-first`, `newest-first`), `import_unequal` (orders whose rows differ from the month written), `scan_peak_bytes` (per `view`: `bb.event`, `bb.sighting`), `scan_rows` (per `view`: the rows the scan returned; absent when it failed), `day_pass_s`, `rebuild_s` |
| `multimonth` | `months`, `backlog_cleared_s` (from the end of the sync until every month partition of `events` and `sightings` is back to its part count before the sync, in the time the engine ran: the merges of the engine, then the forced merge of each month, `OPTIMIZE TABLE ... PARTITION ... FINAL` one partition at a time, as the engine does once a month is 30 days quiet and maintain does on harm, [data.md#compaction](data.md#compaction); absent and `partial` when not within 48 h), `merge_quiet_s` (to the end of the last merge of the engine), `parts_above_before_merge` (the parts above the count before, then), `month_merge_s` (the forced merges), `peak_disk_need_bytes` (the largest bytes of the folders of the database during the sync and the backlog, less the bytes of its active parts at the end), `largest_partition_bytes` (per `table` and `partition`, at the end), `read_ms` (p99) and `read_p50_ms` (per `path` `event_by_id`, `sightings_of`, `presence_of`, `address`, `by_author`, `tags`, `by_time` and `relay_sightings`, warm and cold reads together, during the sync and the backlog; the first three through their `bb.*` views, the other five with the SQL of their rows of [api.md#read-paths](api.md#read-paths) on the tables; a read that fails counts at the time limit of the `reader` profile, 600,000 ms), `read_by_mode_ms` (p99) and `read_by_mode_p50_ms` (per `path` and `mode` `cold` or `warm`), `reads`, `reads_failed` and `reads_paused` (per `path` and `mode`; a read during a pause of the engines is not measured), `chain_epoch_max`, `chain_p50_ms`, `chain_p99_ms` (steps 2 to 5 of [flow.md#epoch](flow.md#epoch): events, then sightings and the four locators, then sessions, then the PostgreSQL `batch` row), `epochs_paused` (epochs not measured: the engine was paused), `sync_rows`, `sync_s`, `fill_s`, `free_bytes_low`, `events`, `sightings`, `restricted_events`, `profile_skipped` (corpus rows that are no Nostr event) |

<a id="load-rows-measures"></a>**The measures of rows 4 and 5.** Row 4: `sessions_not_ended_at_stop` judges the live sessions that started before the stop and did not end before it. Reading resumed at R: collect adds each pause of a live socket to `bb_net_read_pause_seconds_total` when the socket is read again, and R is the last 1 s sample of the first run of rises of that counter after the start of ClickHouse, each rise less than 10 s after the one before; a later pause of any socket is not of the stop. A session still `open`, or with `ended` later than R − 10 s, counts: the pause that ends a session lasts more than the 10 s of the pause limit ([collect.md#live](collect.md#live), rule 1). When none does, the sessions together claim the sum of R − `ended` (1 s more each, for the two reads of one clock), at least the seconds their sockets were not read; when that sum is below the rise of the counter over that run, each of them counts. With no such sample reading never stopped, against the row, and each live session that ran up to the start counts. With no live session of the stop the measure is left out. `resume_s` runs from the start command to the commit of the first `batch` row after it. `epochs_lost` counts the epochs acknowledged in the row before the stop whose sightings, each in the first epoch whose W covers its `first_seen`, are fewer when read after the start than when read just before the stop. Row 5: `others_live_p95_change` is the live p95 of the fed relays with the hostile relays over that of the baseline without them, less 1; `others_lag_s` is the live p99 of the fed relays with the hostile relays. The two inconsistency counts are the closed history sessions (`neg`; for the relay that hides from broad `REQ` answers too, `req` and `neg`) whose asked window holds a hidden event and whose status is not `inconsistent`. `slow_reader_not_ended` counts the live sessions of the slow-reader relay whose window holds an instant at which the relay dropped a live event; `slow_reader_missing` the events of its burst with no sighting on it, plus the pairs it served (live or in a history answer) with no sighting on it: row 0 for that relay. `refuse_429_before_120s` counts the upgrades less than 120 s after the one before, with no measure when collect never dialled the host; `rate_limited_over_limit` the refused requests after the first, with no measure when the host refused none. `restricted_samples` counts the `REQ` filters, on any relay of the run, whose `ids` name an event of kind 4 or 1059, plus the `samples` rows of those kinds; `restricted_absences` the history sessions of the restricted relay that end `inconsistent` or `violation`, plus those `samples` rows that are `not_served`. `ignore_until_paged` is 1 also when the relay was not probed: an unprobed class passes nothing. A clause with nothing to judge (no closed session that asked a hidden event, no dropped event, no live copy in a phase, no dial of the 429 host, no refusal of the rate-limited host) has no measure, so the row is `not run` with a note in `report.md`, never passed.

The density report adds `partial` (true when a step did not fit in `--max-hours` or failed), `partial_reasons` (one line per step cut) and `series`: `fill` (per block: rows, time, parts per table), `epochs` (per chain epoch: `step`, the INSERT times, `chain_ms`, parts per table, merges running), `merge` (every 10 s until quiet: parts, merges, free disk), `optimize` (free disk every second of each `OPTIMIZE FINAL`), `reads` (every timed read: `parts`, `path`, `mode`, `ms`).

The crash drill writes `crash-drill/1`: `format` (`crash-drill/1`), `commit`, `build`, `flags` (as in the load test report), `cycles` (one object per cycle: `cycle`, `load_s` (the seconds of load), `acked_epochs`, `present_epochs`, `judged_rows` (the live rows of the windows judged before the drop: of each relay those received before its `pinned` time at the kill, all of a relay with none), `lost_unsynced_bytes`, `cold_bytes_max` (the largest `bb_store_cold_bytes` of collect, read every 10 s during the load; `null` when no read gave one), `pinned_relays` (the relays whose live cursor had a `pinned` time at the kill), `locator_gaps`, `locator_gaps_outside_marked`, `skipped_inserts` (the locator inserts that the writer logged as skipped for an acknowledged epoch, each epoch, table and insert day once), `skipped_outside_marked` (of those, the ones whose table and insert day have no `marked_day` row), `marked_days` (the insert days `collect` marked after the stop), `repaired_days` (of those, the days `maintain`'s repair rebuilt before the gaps were read; from v0.3), `by_arrival_gaps`, `statistics_differences`, `invariants`) and `statistics_tables` (the tables compared with their rebuild, `author_kind` and `current` among them). A field that a later stage adds is `null` before it.

**The test corpus values of the reads.** The rows that judge reads "within 2 × the test corpus values" use the single-client p99 of [api.md#read-paths](api.md#read-paths), or the upper end of its measured range: `id_index` 10.3 ms, `address` 36 ms, `by_author` 7 ms, `tags` 17.6 ms, `by_time` 3 ms, `relay_sightings` 13.5 ms. A path with no measured value there is reported and not judged.

Completeness (row 0), at every step: after the step the harness compares the served log of the replay server with `sightings FINAL` (methods `live` and `req`) by its own SQL, not through `doctor`; and for every `ok` history session it requires every event the replay server served in that session's window. A copy that a replay relay skipped is not in the served log; the report counts it ([the report](#load-report)). Its pass value is row 0 of [docs/EXIT.md#load-test](../EXIT.md#load-test).

Tests next to the rows. A test with an exit row has its pass value there and only there. The column "Wall time" says where a row can sit: a fast row (at most about two hours) is an exit row of its stage; a long row is a row of the v1.0 exit, and no stage waits for it.

| Test | Condition | Pass value | Wall time | `tools/longrun` job | Release |
|---|---|---|---|---|---|
| Load test rows 0 to 7 | [flow.md#load-test](flow.md#load-test): steps of 20 min on the replay server, row 3 for 1 h | [docs/EXIT.md#load-test](../EXIT.md#load-test) | fast (replay) | `loadtest` | v0.2 (rows 0 to 5), v0.3 (rows 6 and 7) |
| Scale | 5,000 registered relays and 2,500 live sockets on the replay server, 1 × live, the computed `connections` | one step of 20 min: [EXIT v0.3](../EXIT.md#v0.3) row 2; the whole test: [EXIT v1.0](../EXIT.md#v1.0); per-address limits respected | one step fast; the whole test long (timeout 12 h) | `scale` | v0.3 (one step); v1.0 (the whole test) |
| Smallest supported memory | load test rows 1, 3, 4, 7 at `memory = "6GB"`, `--relays seeds:20`, units scaled ([config.md#init-tests](config.md#init-tests)) | [EXIT v0.3](../EXIT.md#v0.3) row 14 (`v0.3-smallmem.sh`) | fast (replay, about 2 h) | `loadtest` | v0.3 |
| Read load | the harness feeds the writer at 300 k sightings/s and 20 k events/s, the peak need of a history sync (measured, engine probe): collect of the test-dial build, fed by the replay relays with 15 copies of each event, because `replay` depends on `core` only ([dependency rules](#dependency-rules)) and cannot drive `store::Writer`; three phases of 20 min (`--quick`: 5) on one stack, the writer alone, then with 128 clients of the `bb.*` lookup views as `reader` (the reads of `event` and `relay show`), then with those and 32 clients of heavy SQL scans as `reader` | [EXIT v0.3](../EXIT.md#v0.3) row 17; through `serve`: [EXIT v0.6](../EXIT.md#v0.6) row 6 | fast (replay) | `loadtest` | v0.3; v0.6 again with the point reads through `serve` |
| Public load | `public` mode: anonymous reads from 1,000 client addresses at the per-address limits plus 10,000 addresses of one IPv6 /48, writer at 10 × live; during the load, one token request per second and `bigbrotr event` and `bigbrotr sql` from the operator | [EXIT v0.6](../EXIT.md#v0.6) row 5 | fast (replay) | `loadtest` | v0.6 |
| Full-density month | one month at 10 G sightings written and read on the engines (the density study); one `OPTIMIZE FINAL` of a full-density `events` partition; lookups at 1, 10, 30 and 100 parts | [EXIT v1.0](../EXIT.md#v1.0), start values: chain under 50% of the epoch at 1 × live; compaction of the month fits in free disk; the reads of [api.md](api.md#read-paths) within 2 × the test corpus values | long (timeout 12 h) | `density` (`gates/density/run`) | the study now, in parallel with the build; v1.0 (the pass row) |
| Many months | 6 months at full density, then a simulated history sync that inserts into all 6 at once; about 1.8 TB on `/work`, up to 2.3 TB at the peak of the history sync, and about 3 days of run (estimates: 287 GB per merged month with every kind `full`, from the full-density month, #523; the peak adds one `OPTIMIZE` of a month and the parts in flight) | [EXIT v1.0](../EXIT.md#v1.0) | long (timeout 96 h) | `multimonth` | v1.0 |
| Parquet round trip | types: every column type of one test corpus partition through Parquet and DuckDB; full density: export and import of the full-density month in several orders | equal types; equal rows | types fast; full density long | none (types); `density` (full density) | types: measured by the study ([DECISIONS.md](../../DECISIONS.md)); full density: with the export command from v0.4, a row of [EXIT v1.0](../EXIT.md#v1.0) |
| Target disks | rows 1 to 4, the disk stall test of the engine probe and event-by-id p95 truly cold, on the disk class the product exit names (two mirrored SATA SSDs) | [EXIT v1.0](../EXIT.md#v1.0) | long | none: the owner's host | an owner step of v1.0 |

Reference measurements on the development disk: at 300 k sightings/s and 20 k events/s the chain took 0.59 s at p50 and 1.03 s at p95 (measured); point reads kept the writer at full rate up to 128 clients (measured); one large burst of writes stalled the host disk for 8 minutes (measured).

`tools/longrun` has one timeout per job (`density` 12 h, `multimonth` 96 h, `scale` 12 h, `loadtest` 12 h, `crash` 12 h, `alias` 12 h, `alias-no-event` 4 h, `nip77-share` 3 h, `nip66-feed` 3 h, `nip66-keep` 4 h, `probe-keep` 4 h; start values) and a stack size per job, so a multi-day run is not killed at the limit of a short one.

Each release that changes the write path or adds a background job passes row 3 again with that job active; for the jobs of v0.4 the harness seeds two closed days and keeps the rebuilds of their tables due through the hour ([closed days](#closed-days), [EXIT v0.4](../EXIT.md#v0.4) row 13). A red row does not block work in progress: it opens a `correctness` issue that goes ahead of the others, and it blocks the release tag.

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

Release: v0.2 (rows 0 to 5); v0.3 (rows 6 and 7, one step of scale, smallest supported memory, read load; the harness of the job `multimonth`); v0.6 (public load); v1.0 (the long rows: the whole scale test, full-density month, many months, the full-density Parquet round trip, target disks).

<a id="crash-drill"></a>
### The crash drill

The chain promises that an acknowledged epoch is on disk. `kill -9` does not prove it, because the page cache survives the process. The drill mounts the ClickHouse data on LazyFS, which drops unsynced writes, and runs 20 cycles at 10 × live. The writer logs epoch ids and row counts outside the store. After each cycle the drill checks, by release (pass values: [docs/EXIT.md](../EXIT.md) v0.2 row 3 and v0.3 row 13):

- v0.2: every acknowledged epoch is present, and `doctor`, read after the next start of collect with `epoch_journal` empty, shows 0 in every invariant (so its `epoch-cut` exception cannot pass a cycle without step 3.0 of the start); every locator gap (an acknowledged event with no `id_index` row) is inside an insert day of `marked_day`, the day that `collect` marks at start after an unclean stop ([collect.md#start-stop-crash](collect.md#start-stop-crash)). Nothing rebuilds a marked day at v0.2: `maintain` and the locator rebuild are v0.3. The cycle runs with cold months: the cold buffers hold bytes during its load. An epoch is present when it holds, for each relay, the rows received before that relay's `pinned` time at the kill (every row of a relay with none). Why: a cold row waits up to 300 s in RAM, and the epoch transaction keeps the relay's `pinned` at its oldest unwritten cold row ([flow.md#epoch](flow.md#epoch), "Hot and cold months"); a row at or after `pinned` can be in the page cache inside the window of an acknowledged epoch and still be dropped with no acknowledged epoch lost, and the start asks the relay again from `pinned`. Every locator insert that the writer skipped for an acknowledged epoch has its `marked_day` row.
- v0.3: also, after `maintain` has run its repair after an unclean stop (it rebuilds the marked insert days of each locator, [data.md#unclean-stop](data.md#unclean-stop)), `id_index` has a row for every acknowledged event: 0 locator gaps.
- v0.4: also, with the job per insert day active, every statistics table equals a rebuild from the record (the statistics tables and `derived_state` are written with `fsync_after_insert` and `fsync_part_directory`, so a checkpoint is never newer than its rows); `author_kind` and `current`, which the repair rebuilds after an unclean stop of the host, equal their rebuild; `by_arrival` has a row for every acknowledged body row. <a id="closed-days"></a>The statistics hold closed insert days only, and a day closes only after its UTC day has ended ([statistics.md#day-job](statistics.md#day-job)), so a drill of about an hour has no closed day of its own. So before its first cycle the drill seeds the two insert days before the day it starts: the example `seed_days` of the store test kit writes events that `bigbrotr-replay generate` makes, as sightings of the drill's replay relays, through `Writer::commit` as collect, each epoch sealed by a test clock on one of the two days, so its rows and its `batch` rows carry that `ins`; the first epoch of the drill's collect closes the second day. The drill then starts maintain, waits until the job has done both days (each `derived` row of a statistics table has `done_ins` of the second day), and only then starts its first cycle. After each kill it writes a boot id of its own into the checkpoint of the job row `repair`, so the next check of maintain sees a host restart and the repair rebuilds `author_kind` and `current` in every cycle ([data.md#unclean-stop](data.md#unclean-stop), step 3). From v0.4 each cycle object also gives `statistics_rows`, the rows of the compared statistics tables at the check, read with `FINAL`: above 0 in each cycle, it shows that the comparison held rows (the issue that builds these checks adds it to the list of `crash-drill/1` above, with the code that writes it). Load test row 3 with the jobs of v0.4 active needs their statements inside the measured hour, and two small seeded days take the job seconds. So the harness seeds the same two days, and through the hour it keeps a rebuild of every statistics table due: it queues the job row `rebuild:<table>` of each table again when the last one has ended. A rebuild reads the record of every closed day and writes its table again with the statements and insert settings of the day job, while the history load of the hour writes the record. So a job that slows the chain or fills the merge pool fails the row. The jobs do not fill the hour: maintain starts a due job only at its 10 s tick, the harness queues again only after the last rebuild has ended, and a job waits while `bulk` is not `may_start`. So the rule reads the statements alone, and it bounds the gaps between them. A job statement is a row of `system.query_log` with `query_kind` `Insert` and `type` `QueryFinish` or `ExceptionWhileProcessing`, whose `tables` holds a statistics table, its `_next` table or a working table of the day pass (measured on ClickHouse 26.8.59.11: the row of an `INSERT ... SELECT` holds its target and its sources in `tables`). A statistics table is a table of the sets of [statistics.md](statistics.md#v03); no locator is one, so an insert of collect into `by_arrival`, which the same migration adds, is no job statement. The rule names no user: maintain is the only writer of these tables ([statistics.md#day-job](statistics.md#day-job)), and the ClickHouse user of maintain differs by stack (`bigbrotr`, the admin user of `tests/load/compose.yaml`; `admin` in an installation). Its interval starts at `query_start_time_microseconds` and lasts `query_duration_ms`. The report of row 3 gives `stats_job_s`, the seconds of the hour inside the union of these intervals (a second in which two statements run counts once), and `stats_gap_max_s`, the longest time of the hour outside the union. The run counts as a run with the jobs active only inside the two bounds of [EXIT v0.4](../EXIT.md#v0.4) row 13, the one home of their values: `stats_job_s` has a least value, so that the statements take a real part of the hour, and `stats_gap_max_s` a greatest value, so that they are spread over all of it. Idle jobs give 0 and 3,600, and jobs that run in one part of the hour only fail the second bound. Both bounds are estimates (start values) until a load run with the jobs measures them: one cycle is the rebuild of every table, seconds each on two small days, then up to 10 s to the next tick, and a pause of `bulk` makes a gap longer. A bound that working jobs miss moves in that row, by a plan PR with the measured numbers behind it, and the owner then changes the held-out script, which copies them. The report gives no wait time: no query log records a wait for the go-ahead, and the rule needs none.

Each cycle checks every epoch acknowledged since the first cycle, so a later loss of an earlier epoch is found too: its `acked_epochs` counts them, and the summary line names those of the last cycle.

The column "lost unsynced" proves that the drill really threw data away; `crash_drill::detects_a_lost_epoch` proves that it can fail. Fallback if LazyFS cannot run on the test machine: a hard power-off of a scratch VM.

```text
crash drill · bigbrotr dev-91c07ab · 20 cycles at 10× live · lazyfs on /var/lib/clickhouse
cycle  load      acked epochs  lost unsynced  cold held  pinned  present after restart  id_index   statistics  invariants
1      3 min 12  96            2.1 MB ✓       48.0 MB ✓  12      96 / 96 ✓              covers ✓   = rebuild ✓ 0 ✓
…
✓ 20 of 20 cycles · 2,914 acknowledged epochs · 0 lost · 240 pinned relays at the kills · 0 locator gaps · 0 statistics differences · 0 invariant violations
```

At v0.2 the `id_index` column reads `gaps and skips in marked days ✓` and the summary line names `locator gaps outside marked days` and `skipped locator inserts outside marked days`; the statistics column is absent before v0.4. A cycle passes with cold bytes held (`cold_bytes_max` above 0), and the drill with pinned relays at the kills above 0 over its cycles. The text is a rendering of the drill's `crash-drill/1` document ([Load test L](#load-report)), which the held-out scripts read.

Release: v0.2 (exit criterion: epochs, and every locator gap inside a marked day); v0.3 (0 locator gaps after the repair); v0.4 (statistics on two seeded closed days, `author_kind`, `current`, `by_arrival`).

<a id="acceptance"></a>
### Acceptance checks

Each exit criterion of a release has a row in its table in [docs/EXIT.md](../EXIT.md), the one home of every pass value, and a script `tests/acceptance/vX.Y-<name>.sh` or the gate tests that judge it. An exit test named in another file of this specification is a link to its row; no file keeps a second copy of a pass value. A script reads only the `--json` outputs of the product on the running stack, its own SQL, an independent client's log, or, for a criterion about the build, the outputs of `gh` and `cargo test` (`v0.1-ci.sh`, `v0.1-verify.sh`). `tests/acceptance/run vX.Y` runs the scripts of one release, `vX.Y-*.sh`, in name order, and exits 1 if one fails (no argument: the milestone that `tools/next` names); so the scripts of the next release, which fail until their work is done, never make the current close red. The gate does not run it. The planner drafts the scripts of a release when its wave starts, as a pull request that the owner reads and merges; the path is protected, so nobody makes a release green by changing the check. The same script is the simplest proof that a new install works.

The oracles. A check that reads only what the product writes cannot see what the product never wrote. So the record is judged against an independent source, `tests/acceptance/oracle/oracle.py`: a client with no BigBrotr code (Python standard library only: its own WebSocket client, NIP-01 id and BIP-340 signature check).

- Live (v0.1; again in the 72 h and 7-day runs of v1.0): the oracle opens two sockets to each of the first 4 relays of `config/tracer-relays.txt`, each socket with its own live subscription, and logs `(relay, socket, id, receive time)`. A pair `(relay, id)` is judged only when both sockets of that relay got the event and the two receive times are at most 2 s apart; the time of the pair is the earlier receive time. The receive time of a socket is the first time that socket logged the id as a live event (after the `EOSE` of its subscription, over all its reconnects); later copies do not count. A pair that one socket did not get, or got more than 2 s after the other, is "relay diverged": it is not judged, so it is not missing, not found later, and not part of the covered share. "Relay diverged" is its own count; it has no pass value and does not fail the row. With no judged pair, the check cannot judge and fails. Why two sockets: a relay may serve a different set of events on each connection, or send one late on one of them ([census.md](census.md#write-probe), "Why a second connection"), so one socket cannot tell a collect miss from a relay that diverged. Measured on the 65-minute run of build e097943 (#528): 669 of the 721 missing pairs came from `wss://relay.ditto.pub`, which did not send them on collect's socket while collect read it, or sent them while collect reconnected and reached the oracle 5 to 15 s late; in the same hour collect got 1,462 live events of that relay that the oracle never logged. The other 52 were the defect of #588. After the run, `v0.1-oracle.sh` reads `sightings`, `sessions` and `relays` with its own SQL. A judged pair inside a live session of that relay counts as found only by a sighting with method `live` (or `live_auth`), because the first-seen time is the one fact that a later `req` cannot fetch again; a judged pair found only by another method is its own count, "found later by req", with pass value 0 ([EXIT v0.1](../EXIT.md#v0.1) row 2); the covered share is the share of the judged pairs. Every row that names the live oracle (v0.2 row 4, v0.3 row 1, v1.0 rows 1 and 2) uses these pair rules.
- History (v0.2): for 20 real relays of at least 5 software families, a paged `REQ` walk of a random sub-window of at most 1 h inside one `ok` `req` session over a closed window: every id it returns is in the record of that relay ([EXIT v0.2](../EXIT.md#v0.2) row 5). A sub-window of a covered window is covered too, and a walk of 1 h at most keeps the oracle from taking hours on the address it shares with the record it judges.
- NIP-77 (v0.2): on at least 5 real NIP-77 relays (strfry and at least one other implementation), a walk of a random sub-window of at most 1 h of one `ok` `neg` session, run within 15 minutes after the session ended (sessions picked by `ended`, newest first; a session with `missing` above 100 is not taken): every id of the walk is in the record of that relay or in the `unserved` of the session ([collect.md#nip77](collect.md#nip77)); every id of the record that the walk does not return is on the session's `have` side, or is an older version of a replaceable or addressable event, or is named by a kind 5 that the relay serves, or has expired (NIP-01 lets a relay drop old versions). Bytes: NEG-MSG bytes per id of the remote set, summed over all `ok` `neg` sessions with at least 10,000 remote ids, from the session column `remote_ids` ([data.md#sessions](data.md#sessions)), at most the start value of [EXIT v0.2](../EXIT.md#v0.2) row 6. The study "NIP-77 share" measured 64.0 B per id on a first sync of 735 relays ([collect.md#nip77](collect.md#nip77)).

Software families. The run harnesses and the exit rows take the family of a relay from the fixture `tests/acceptance/data/families.tsv` (relay URL and family, from the newest NIP-11 `software` of that relay in the test corpus, built by [the project tool](#corpus-tool)); a relay that is not in it is `unknown` and counts toward no family. No release before v0.5 fetches NIP-11 ([census.md](census.md)), so no family comes from the product.

Runs on staging (65 minutes at a stage, 72 hours and 7 days at v1.0). The 65-minute runs are fast rows of v0.1, v0.2 and v0.3 ([EXIT v0.1](../EXIT.md#v0.1) row 1, [EXIT v0.2](../EXIT.md#v0.2) row 4, [EXIT v0.3](../EXIT.md#v0.3) row 1). The 72-hour and 7-day runs are long: they are rows of [EXIT v1.0](../EXIT.md#v1.0), each runs as soon as the code it measures is in `dev`, and no stage v0.1 to v0.10 waits for them; the soak runs beside the stages and in the gaps between the runs ([The soak on staging](#staging)). The script's `start` mode, run when the run starts, writes `RUN_START` (Unix ms) and `RUN_COMMIT` (the label `org.opencontainers.image.revision` of the image that collect runs, [Artefacts](#artefacts)) into the run folder, so each run records the commit it ran on; the check counts only what was written since then, through its own SQL, so a record left on the same volumes by an earlier run counts for nothing. v1.0 gets its tag only after its long runs pass on the code of the tag: a run that passed on an earlier commit counts when no file of its paths changed since, by the check of [../EXIT.md#early-proofs](../EXIT.md#early-proofs). If a long run fails, the fix merges and the run starts again from zero. A merge never stops a long run: it ends on its build, and a change of its paths runs it again later on a newer build. During a run of a stage (65 minutes), only a merge that changes the record path restarts it: `crates/core/`, `crates/net/`, `crates/store/`, `crates/bigbrotr/src/collect/`, `migrations/`. A change to reads, jobs, the rest of the CLI, the web pages, docs or tools does not.

Upgrades. The two upgrade rows of each stage from v0.4 ([docs/EXIT.md](../EXIT.md#upgrades)) test the mechanism only, because no stage before v1.0 keeps data: `vX.Y-upgrade.sh` (U1: `migrate` applies every migration of the stage to an empty database) and `vX.Y-upgrade-refuse.sh` (U2: `migrate` on a database of the stage before exits 2, writes nothing and names the rebuild). No stage before v1.0 checks an older `bigbrotr.toml`. The upgrade and the rollback with data kept, and the upgrade during a backup, run once at size at v1.0, from the v0.10 tag ([EXIT v1.0](../EXIT.md#v1.0) rows 11 and 12). From v1.0 upgrades are supported from the release before only ([deploy.md#upgrade](deploy.md#upgrade)).

```sh
# tests/acceptance/v0.1-collect.sh (the check part, abridged): row 1 of docs/EXIT.md#v0.1
test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: run the start mode when collect starts"
start=$(cat "$RUN_LOG/RUN_START")
counts=$($CH --query "SELECT uniqExact(id), count(), uniqExact(relay),
    toInt64(toUnixTimestamp64Milli(max(fs)) - toUnixTimestamp64Milli(min(fs)))
  FROM (SELECT id, relay, min(first_seen) AS fs FROM bigbrotr.sightings WHERE src = 0
        GROUP BY created_at, id, relay, method HAVING fs >= fromUnixTimestamp64Milli(toInt64($start)))" < /dev/null)
read -r events sightings relays span <<EOF
$counts
EOF
[ "$events" -ge 1000 ] && [ "$sightings" -ge "$events" ] && [ "$relays" -ge 18 ] && [ "$span" -ge 3600000 ] \
  || fail "under 1,000 events, fewer sightings than events, under 18 relays, or a span under 3,600 s"
$BB doctor --json | jq -e '.format == "bigbrotr.doctor/1"
  and (.invariants | has("sightings_without_event") and has("events_without_sighting"))
  and ([.invariants[]] | add) == 0' > /dev/null || fail "doctor: an invariant above 0"
```

A script names the tools it needs in a comment line at its top (`# Tools: jq, docker compose, duckdb`) and fails with one line that names a missing tool. Tools that the development host lacks are installed there when their row first runs; none is part of the image.

The counts come from the script's own SQL since `RUN_START`; the invariants come from the `bigbrotr.doctor/1` document ([cli.md#doctor](cli.md#doctor)), whose committed schema keeps its field names ([SQL and migrations](#migrations)). Its companion `tests/acceptance/v0.1-oracle.sh` runs the live oracle above.

Release: v0.1 (the scripts of v0.1, `run vX.Y`, the live oracle); v0.2 (the history and NIP-77 oracles); v0.4 (the upgrade rows U1 and U2); v1.0 (the 72-hour and 7-day runs, the upgrade and rollback with data kept from the v0.10 tag).

<a id="release-tests"></a>
### Tests and exit checks by release

The tests that start in each release, and a summary of its held-out exit checks. The rows with their pass values and scripts are in [docs/EXIT.md](../EXIT.md), one table per stage (the planner adds rows at the end of a table when it plans the stage); the tests that other files define are listed with their release in [Integration with real engines](#integration). A stage v0.1 to v0.10 closes on fast checks only: each takes at most about two hours of wall time. Every long proof is a row of v1.0.

| Release | Tests that start | Exit checks (held-out, `tests/acceptance/`) |
|---|---|---|
| v0.1 tracer | unit, property, differential, vectors, fuzz `event_parse`, `relay_msg`, `url_canonical`; integration of the chain; replay (live); `layers`; logs | 65 min on 20 tracer relays; the live oracle; scrub; the vectors; CI under 10 min ([EXIT v0.1](../EXIT.md#v0.1)) |
| v0.2 engine | hostile relays (`Refuse`, `DropWhenUnread`, `EmptyAnswer`, `HideFromSet` and the restricted kinds of `AuthorOnly` included); fuzz `neg_msg`; load test rows 0 to 5; crash drill (epochs, gaps inside marked days); the spot checks with ids held elsewhere, `live::no_thrash_above_bucket`; the tests of the settled DDL `schema::tables_match_data_md`, `schema::frozen_ddl_hash`, `schema::src_rows_stay_apart`, `schema::canon_map_equals_merged`; mutants | load test rows 0 to 5; the crash drill, 20 cycles; the 65-min run on 200 relays since `RUN_START` with the live oracle; the history oracle on 20 relays of that run, 5 families (families from the test corpus NIP-11); NIP-77 on 5 relays of that run with bytes per remote id; the logical model settled (the gate tests pin its hash) ([EXIT v0.2](../EXIT.md#v0.2)) |
| v0.3 keep | fuzz `nip19`; the `samples` tests; `presence::restricted_is_unknown`, `text_renders_from_document`, `presence_words_match_bb_presence`, `collect_never_writes_relay_state`, `evidence::collect_rows_are_checks`, `LimitConn`, `BrokenAaaa` and the census tests of [census.md#exit-tests](census.md#exit-tests), `backup_verify_restores_counts`, `backup_expiry_keeps_bases`, `prune::restart_after_crash`, `relays::live_first_under_memory`, `init::golden_files`, `init::refuses_below_smallest_memory`, `alerts::every_rule_has_fix_and_anchor`; load test rows 6 and 7; crash drill with 0 locator gaps; the scale harness; smallest supported memory; read load (SQL); the scan views under the reader limits | the 65-min run on every relay of the registry with its census part; one step of scale; upgrade and rollback on a data set of minutes; install on a clean host with `init` and 1 h of collect; backup, `backup verify` and restore on an empty host, of 10 min of collect; the estimate that `init` prints; the age of the seed list (the first list from one validation pass of at least 6 h) and of the CDN range file; the census tests and the outage drill with collect running; load test rows 6 and 7; the crash drill after the repair; smallest memory on replay; alerts leave the host; retention keeps bases; the physical layout settled (the gate tests pin its hash) ([EXIT v0.3](../EXIT.md#v0.3)) |
| v0.4 read | fuzz `filter_json`, `cursor`; `budget_refuses_before_running`, `count_is_exact_after_replay`, `stats_as_of_after_rebuild`, `coverage_tables_equal_sessions` (reasons included), the tests of the claims of v0.4, `arrival_walk_survives_locator_skip`, `relay_map_undo`, `keep_removes_whole_months`, `month_replace_leaves_no_old_row`, `month_kept_after_source_removed`; crash drill with statistics, `author_kind`, `current` and `by_arrival`; mutants on `query` | upgrade rows U1 and U2: the migrations on an empty database, a v0.3 database refused; A01 to A08 equal on two installations after the round trip of an export (an import at size at v1.0); export then import gives the same rows; the crash drill with the statistics; the arrival walk read measured; the relay map undo through `relay alias --none`; `keep` by duration and by size ([EXIT v0.4](../EXIT.md#v0.4)) |
| v0.5 observatory | fuzz `nip11_doc`; `CatchAll`, `TwoPorts`, `Rebind` (NIP-11), `AuthorOnly` and `NoReadChallenge` (`probe::read_back_authenticated`), `WriteAuth`, `KindAllowList`; census checks; the audit and its transitions; `removal_table_equals_audit_rows`, the tests of the claims of v0.5 | upgrade rows U1 and U2 (a v0.4 database refused); the audit gate tests on replay relays; the census on replay relays and on real relays (about 2 h) ([census.md#exit-tests](census.md#exit-tests)); NIP-66 events valid for readers ([EXIT v0.5](../EXIT.md#v0.5)) |
| v0.6 surfaces | fuzz `http_filter`; `relay_path_vs_subresource`, `public_hides_secret_paths`, `cli_equals_http`, `web_states_matrix`, `public_budget_enforced_by_engine`, `public_reads_scan_views`; access modes, tokens, the cookie, trusted proxies; output escaping; public load; read load through `serve` | upgrade rows U1 and U2 (a v0.5 database refused); the public load with the operator check; the read load through `serve`; going public behind the proxy; every documentation example against a real instance; the accessibility check on the demo; arm64 images start ([EXIT v0.6](../EXIT.md#v0.6)) |
| v0.7 stable | a schema diff of `/v1`, the `--json` documents, the views and the configuration against the settled v0.7 forms | upgrade rows U1 and U2 (a v0.6 database refused); independent review of every critical mechanism not yet reviewed; SBOM and build attestation ([EXIT v0.7](../EXIT.md#v0.7)) |
| v0.8 analytics | the analytics tables against direct queries on fixtures with their confounding cases ([Confounding cases](#confounding-cases)); `spot::deleted_target_after_request`; `stats_words_v08`; the states matrix with the v0.8 pages | upgrade rows U1 and U2 (a v0.7 database refused); the tables equal their direct queries; the names ([EXIT v0.8](../EXIT.md#v0.8)) |
| v0.9 protocols | fuzz `relay_client_msg`; relay conformance; `search::analyzer_v1_vectors` | upgrade rows U1 and U2 (a v0.8 database refused); strfry syncs by NIP-77; the relay equals HTTP on 1,000 filters; the NIP-77 server memory measured ([EXIT v0.9](../EXIT.md#v0.9)) |
| v0.10 graph | `core::rank` property tests ([Unit and property](#unit)); the ranking against a reference computation and at a past cut; the walk vectors; `follow_span_equals_direct`, `author_counts_equals_direct`, `relay_reach_equals_direct`, `zap_month_equals_direct`, `zap_amount_vectors`; the `nip85::` tests; the states matrix with the v0.10 pages; at the close `schema::fold_equals_chain` and `schema::no_trail` ([data.md#fold](data.md#fold), [README.md#no-trail](README.md#no-trail)) | upgrade rows U1 and U2 on the folded files (a v0.9 database refused by the fingerprint); the fold and no trail; the run equals the reference and is the same at a past cut; the answer from one key is the same twice and within its stated error; assertions stored, signed only on change, deleted on leaving the floor, the same event served and pushed; zap vectors; the NIP-85 daily change reported from staging ([EXIT v0.10](../EXIT.md#v0.10)) |
| v1.0 validate | no new test: the long jobs of `tools/longrun` and the runs on staging | every long proof, the rows of [EXIT v1.0](../EXIT.md#v1.0), which hold the pass values: 1 the 72 h run on 200 relays and 2 the 7-day run on every relay of the registry, since `RUN_START`, each with the live oracle and the refusal measure; 3 the census in the 7-day run, every check on at least 1,500 relays; 4 the estimate check (±30%); 5 the scale test; 6 the full-density month with its export and import; 7 the multi-month test; 8 the run on the target disks (owner step); 9 the restore drill at size; 10 the seed list of a refresh over 48 hours of staging record, validated over the 7 days of row 2; 11 and 12 the upgrade and rollback with data kept from the v0.10 tag and the upgrade during a backup at size; 13 the record-path review in reviewer mode `record`; 14 the security review of the whole; 15 a full audit round with its completeness check; 16 both freezes and no trail on the release commit; 17 72 h at the smallest memory; 18 the import at size. The first production install is an owner step of `ROADMAP.md`, not an exit row |

Release: as in the table.

<a id="staging"></a>
### The soak on staging

The staging instance ([deploy.md#staging](deploy.md#staging)) runs the soak from v0.1. It runs the newest green build of `dev` all the time, on the widest relay set that the stage supports: the 20 tracer relays at v0.1, the 200 relays of the history configuration at v0.2, every relay of the registry from v0.3. A new green build replaces the old one. When the schema changed, the staging data is dropped and built again; no stage keeps it.

A watcher reads the soak: the sweeper, in its maintenance pass, reads `status`, `doctor`, the alerts and the oracle results of staging and opens one issue per defect, with the label `correctness`. So slow defects (memory growth, refusals, drift) show while the code is young, and nobody waits for them.

The soak gates nothing: no stage close, no merge and no tag waits for it. Its measures (the refusal measure, the dedupe window sizes, the session bytes per day, the share `f`) are reports; the long runs of v1.0 set the start values from them. The runs of the exit tables (65 min at a stage; 72 h and 7 days in rows of v1.0, as soon as the code each measures is in `dev`) use the same stack, with `RUN_START`, one run at a time: the run's build and relays replace the soak for the time of the run, and the soak goes on after it ([Acceptance checks](#acceptance)).

Release: v0.1 (the soak and its watcher); v0.3 (every relay of the registry).

<a id="mutants"></a>
### Mutation tests

No coverage threshold. Each stage gives every line of a critical path that it changed one mutation result: `cargo mutants` runs as entries of the `tools/longrun` job `mutants`, never as one run over a moving `dev`. A surviving mutant is a result, not a failure: `cargo mutants` exits 2, and `tools/longrun` records the entry as done and posts its `MISSED` lines in one comment on the Close issue of the stage (its result, below); the sweeper's `tests` target makes each line a box with the test to write, not a percentage to raise. A mutant whose tests run past its timeout (exit 3) is a result too, with its `TIMEOUT` line (its box: the result of an entry, below); a baseline that fails (exit 4) is a failure.

```text
$ cargo mutants -p bigbrotr-store -f crates/store/src/ops/prune.rs --in-diff stage.diff -j 2 --shard 0/2 --sharding round-robin --cargo-test-arg=--lib --cargo-test-arg=--test=ops
MISSED crates/store/src/ops/prune.rs:42:17: replace < with == in Month::parse
48 mutants tested in 41m 12s: 1 missed, 43 caught, 4 unviable
```

**An entry.** `tools/longrun add mutants <commit> [--base <commit>] [--issue N] <file>...` queues the entries of these files at `<commit>`. It refuses a `<commit>` that `git merge-base --is-ancestor <commit> origin/dev` does not accept (the job runs the `compose.yaml` and the build scripts of that commit), and each `<file>` that is not a file at `<commit>` (a directory, a glob, a missing path). It puts each file in its test set (the table below; a set is of one crate, because a test binary name belongs to one crate), lists the mutants of each set at `<commit>` (`cargo mutants --list`; with `--base`, `--in-diff` of `git diff <base> <commit>`), and queues ⌈n / n_max⌉ entries for a set of n mutants, `--shard K/N --sharding round-robin` with K from 0 to N − 1: each holds at least one mutant, and a set with no mutant queues nothing. So nobody types a shard, a glob or a test set. One `add` queues its sets in the order of their first file in the command. Entries run one at a time, in the order they were queued, and a job of another name, due or queued, runs before the next entry, so an exit-row job waits at most for the entry that runs. Each entry runs in a checkout of its commit, on engines of its own (the `compose.yaml` of that commit as the Compose project `bigbrotr-mutants`, on ports of their own, removed with their volumes at the end; never the shared engines, which every gate and worktree loads), with `-j 2` and no `--timeout`: `cargo mutants` then runs the baseline with no limit and gives each mutant 5 times the baseline test time T, and the 12 h of the job end a hang of the baseline (a `failed` entry, below). The tests are the unit tests of the crate and the test binaries of the set only. A narrower test set can turn a caught mutant into a survivor, never a survivor into a caught one: a survivor of such an entry is a test that the mechanism's own tests lack.

**The result of an entry.** An entry leaves the queue only at its result line, so a dead runner loses nothing: the next start runs it again. Each entry posts one comment on the open Close issue of the earliest stage, and with `--issue N` the same comment on issue N: its state, the commit, the files, the shard, the counts (tested, caught, missed, timeout, unviable) and its `MISSED` and `TIMEOUT` lines. A comment over the 65,536 characters of a GitHub comment goes out as several, cut at line ends; an entry whose comment cannot be posted is `failed`. The states:

- `ok`: exit 0, 2 or 3.
- `timeout`: the 12 h of the job ended an entry of 2 or more mutants after its baseline and at least one of its mutants ended (the outcome of each, with its time, is in `mutants.out/outcomes.json`). It is queued again as its two halves, the round-robin shards K and K + N of 2N, each with at least one mutant.
- `failed`: any other exit, a baseline that fails included; an entry that the 12 h ended before its baseline ended, or before one of its mutants ended (a hang of the engines, the build or a test, or a baseline so slow that no mutant fits: each half would meet it again); an entry of one mutant that the 12 h ended. It opens or comments on the issue `longrun/mutants failed`, which names the entry to queue again after the fix.

So a split ends: each half is smaller, an entry of one mutant is never split, and an entry that tested nothing is never split. The tool never queues a shard of no mutants. The base of a file moves only when each mutant of its set is in an `ok` entry (the first entry or a half of it).

A `TIMEOUT` line is a mutant whose tests ran past 5 × T: a hang, or a survivor slowed by a load spike (on this host T of one test binary has varied over 5 times: `census_epoch` 96 s and 778 s). Its entry is `ok` and its mutant does not run again, so it needs a box like a `MISSED` line: the sweeper's `tests` target reads both (`.claude/agents/sweeper.md`).

**The size of an entry.** n_max = ⌊2 × (36,000 − T) / (b + T)⌋, with T one run of the test set (the baseline), b the build of one mutant and 2 the jobs at once: an entry ends in 10 h of the 12 h of the job when each of its mutants runs its whole test set once. It is not a worst case: a hang runs 5 × T, and a load spike makes T longer; such an entry can reach the 12 h, and the `timeout` state above splits it. Measured on the development host on 2026-12-18 (load 41 to 50, the `/work` disk 99.7 % busy, PR #1734; builds from the v0.1 mutants run of #528):

| Test set | Files | T | b | n_max |
|---|---|---|---|---|
| `core`, every test | every file of `core` | 15 s | 11 s | 2,768 |
| `net`, every test (`bandwidth` 128 s) | every file of `net` | 180 s | 43 s | 321 |
| `store`, writer and chain: `census_epoch`, `chain_1` to `chain_4`, `collect_lock` | `writer.rs`, `writer/`, `chain.rs`, `chain/` | 1,178 s | 73 s | 55 |
| `store`, operations: `ops` | `ops/` | 822 s | 73 s | 78 |
| `store`, migrate: `migrate`, `schema` | `migrations/` | at most 464 s | 73 s | 132 |
| `store`, the rest: every test binary but `census_epoch`, `chain_1` to `chain_4`, `migrate`, `ops` and `schema` | every other file of `store` | at most 696 s | 73 s | 91 |

Every test of `store` takes 2,519 s (n_max 25). The tests of `store` wait on the `/work` disk: on a hosted runner `chain` (before its split into `chain_1` to `chain_4`) took 74 s and `ops` 101 s. A new measure of T (engines with their data in memory, `--test-tool nextest`, faster tests) changes only the last column.

**The scope of a stage.** The critical paths are the files of the critical crates `core`, `net` and `store` (`query` from v0.4, when it joins the workspace), but the two files below. A file stays when it holds a mechanism of [Mechanisms that need an independent review](#critical), or when an exit row is judged by what it writes. Four groups stay by the second rule only:

- `doctor` (`crates/store/src/ops/doctor.rs` and `ops/doctor/`, 248 mutants): its exit 0 judges [EXIT v0.3](../EXIT.md#v0.3) rows 3 to 5 and 19, [EXIT v1.0](../EXIT.md#v1.0) rows 9 and 11, and the [upgrade rows](../EXIT.md#upgrades) from v0.4.
- `crates/store/src/migrations/schema.rs` (109): it writes the text of `migrations/clickhouse/SCHEMA.md`, by which [EXIT v0.10](../EXIT.md#v0.10) row 10 judges the fold.
- `crates/core/src/doc/` (58): `removed_or_retyped` is the logic of `schemas::frozen_documents_are_additive`, which judges [EXIT v0.7](../EXIT.md#v0.7) row 3.
- `crates/core/src/metrics.rs`, `crates/net/src/metrics.rs`, `crates/store/src/metrics.rs` (8): the registration of the metric families and their labels; EXIT v0.3 row 11 and EXIT v1.0 row 3 count connections from a metric.

An entry takes the lines of its files changed since the base (`--base`); the base of a file is the commit of its last ok entries (the commit in their comments), and the first commit when it had none. The run queues the entries of a lane once the Hardening issue of that lane in the stage is closed, on the head of `dev` (`--base` and the files of the lane in the critical paths that `git diff --name-only <base> <commit>` names), and at the close those of the lanes still without entries. Left out (mutants at `ab924532`, 129 of 5,234), with no mechanism of that list and no exit row to judge:

- `crates/store/src/ops/progress.rs` (66): the progress bar on stderr.
- `crates/store/src/testkit.rs` (63): the test kit (the feature `testkit`), not product code.

The mutants of the v0.1 close did not run (#528, box 2). The owner's entries on `96250add` (the tag `v0.1.0`), with `--issue 528`, take the files of that box, the `store` files first:

1. `crates/store/src/writer.rs`, `crates/store/src/writer/census.rs`, `crates/store/src/writer/chain_id.rs`, `crates/store/src/writer/cold.rs`, `crates/store/src/chain.rs`, `crates/store/src/chain/census.rs`: 501 mutants, 10 entries, `--shard 0/10` to `--shard 9/10`.
2. `crates/store/src/url.rs`: 22 mutants, one entry (the rest of `store`).
3. `crates/net/src/dial.rs`: 119 mutants, one entry.
4. `crates/core/src/url.rs`, `crates/core/src/verify.rs`: 197 mutants, one entry.

Their comments come to the open Close issue of the earliest stage too, so the `tests` sweeper of v0.2 makes each `MISSED` and each `TIMEOUT` line a box. The base of v0.2 is `96250add` for these files, once each of their mutants is in an ok entry, and the first commit for every other critical file: 4,280 mutants at `ab924532` (`core` 489, `net` 1,498, `store` 2,293), 35 entries (3 of them the migrate set, 309 mutants), about 308 h of the queue by the size rule.

Release: v0.2.

<a id="ci"></a>
## The gate and the CI tiers

Each check runs once per commit, in the cheapest place that can run it. Checks over 10 minutes block no merge: they run apart and open an issue when they fail.

| Tier | Runs | Where | Time | If it fails |
|---|---|---|---|---|
| T0 fast gate | `tools/gate fast` on the working tree: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets --locked -- -D warnings`, and the same clippy of each crate `gates/*/Cargo.toml` (`--manifest-path`); no tracked absolute home path; the design site check (`design/study/tools/build.py --check`) when a file under `design/` differs from `origin/dev`, or when `origin/dev` is missing | developer machine, pre-push hook `tools/hooks/pre-push` | < 1 min, warm cache | the push does not start |
| T1 full gate | `tools/gate full [commit]` in a clean checkout: T0, while the engines of `compose.yaml` start in the background; the engines up and at their pinned versions (ClickHouse 26.8, PostgreSQL 18), and the S3 server of the tests up ([test groups](#test-groups)); test databases older than 24 h dropped; `cargo nextest run --workspace --locked` (unit, property, differential, vectors, integration, small replay, layers; 8 tests at a time, [the test runner](#test-runner); a test that fails runs once more, [flaky tests](#flaky)), then `cargo test --workspace --locked --doc` (the doc tests); the three lines of [the test time](#test-budget); each target that cargo takes as a test is in a unit of the shares of `tools/gate tests`, so no test binary falls out of T2; the generated references build (OpenAPI, the JSON schemas of the documents, the metrics reference), `SCHEMA.md` is fresh, and each generated schema of a settled document keeps every key of its committed file (`schemas::frozen_documents_are_additive`); every job `INSERT` in `crates/jobs/sql/` pins the insert block size settings of [statistics.md#rules](statistics.md#rules) (a text check, from v0.4); the paths of `CODEMAP.md` exist; `tools/profile --check --offline`; the self-test of every tool; no release build: a test that needs one is a [release test](#release-build-tests). Cores, memory and the number of gates at a time come from `tools/profile` | development machine: the gate of a merge train only with `tools/merge-train --local`, the owner's flag, or while hosted `dev` is red ([the gate of a train](#train-gate)) | 872 to 3,717 s for a train beside the workers' builds (2026-12-18 and 2026-12-19) | the PR does not merge |
| T2 hosted CI | `ci.yml`: N test shares (the `matrix.part` of `ci.yml`; 4 when the size rule was written, PR #1550; the size rule in [DECISIONS.md](../../DECISIONS.md#code-and-process), hosted CI): N jobs `tools/gate tests --part I/N` (a matrix, I = 1 to N) and one job `tools/gate checks`, each on its own clean runner, each share job with its own engines from `compose.yaml`, a cold build with a dependency cache keyed on `Cargo.lock`; a test is stopped at the hard limit of [the test time](#test-budget) and has failed; one final job `gate` that needs the N share jobs, `checks`, `release-build` and `long` (`cargo audit`), and is green only when each of them is; the only release build (artefact `bigbrotr-linux-amd64`) and image `dev-<sha>`, with its `compose.yaml` (the image pinned by digest) and `SHA256SUMS` as artefacts, the candidate build of `upgrade --from` ([cli.md#upgrade](cli.md#upgrade)), names in [Artefacts](#artefacts); the [release tests](#release-build-tests) against that image and binary; `cargo audit` | GitHub Actions: each push to `dev`, and each merge train on its branch `train/*` ([the gate of a train](#train-gate)); never on a pull request | < 10 min (v0.1 criterion, `tests/acceptance/v0.1-ci.sh`) | a push run: one issue `ci/<job> failed`; `main` does not advance. A train run: the PRs of the train do not merge. A test that fails and then passes its one retry, in either: the run stays green, and one issue `flaky: <test>` ([flaky tests](#flaky)) |
| T3 nightly | fuzz targets, one job per target with its own timeout; the T2 jobs again only when the head of `dev` has no green push run | GitHub Actions | 25 min per target | an issue with the minimized input |
| T4 per stage | `cargo mutants` on the lines of the critical paths that the stage changed (entries of the `tools/longrun` job `mutants`) | longrun | entries sized to 10 h | the survivors as one comment per entry on the Close issue ([Mutation tests](#mutants)) |
| T5 longrun | load test L, crash drill, engine tests, measurements (`tools/longrun` jobs `loadtest`, `crash`, `density`, `multimonth`, `scale`, `alias`, `alias-no-event`, `nip77-share`, `nip66-feed`, `nip66-keep`, `probe-keep`, each with its own timeout, [Load test L](#load-test)) | development machine, the longrun cores of `tools/profile` | hours; `multimonth` up to 96 h | an issue `longrun/<job> failed`; a `correctness` issue; a fast row blocks the tag of its stage, a long row the v1.0 tag |
| T6 acceptance | `tests/acceptance/run vX.Y` (the scripts of that release only) | the release stack | minutes for a stage v0.1 to v0.10 (at most about two hours a row); days for v1.0 | no tag |
| Release | the release workflow `release.yml` builds the images (amd64; arm64 from v0.6) and attaches the static binary; the site workflow `pages.yml` publishes the documents of the tag with the generated references (OpenAPI, JSON schemas, metrics reference) from that binary at `/docs/X.Y/`: a tag starts it on `dev`, because the environment `github-pages` deploys only from a branch, and each run of it builds every tag whose tree has `docs/guide/` | GitHub Actions, on a tag | — | no release; no `/docs/X.Y/` for that tag |

<a id="artefacts"></a>**Artefacts of a push run.** Fixed names, so a held-out script finds them itself: it takes the newest green push run of `ci.yml` for the commit under test and runs `gh run download <run> -n <name>`; the build of the tag before is the release (`gh release download vX.Y.0 -p compose.yaml -p SHA256SUMS`).

| Name | What it is |
|---|---|
| `bigbrotr-linux-amd64` | the release binary |
| image `ghcr.io/bigbrotr/bigbrotr:dev-<sha>` | the release image, `<sha>` the full commit; for `linux/amd64`, and from v0.6 also `linux/arm64` in one manifest, as the release builds it; the OCI label `org.opencontainers.image.revision` holds the full commit |
| `candidate` | `compose.yaml` (first line: the version; the image pinned by digest) and `SHA256SUMS`: the candidate build of `upgrade --from` ([cli.md#upgrade](cli.md#upgrade)) |
| `candidate-test-dial` | the same two files for the image `dev-<sha>-test-dial`, built with the feature `test-dial` ([The replay server](#replay)), and the image `ghcr.io/bigbrotr/bigbrotr-replay:dev-<sha>` |
| `candidate-next` | the same two files for the image `dev-<sha>-next`: this commit with `tests/upgrade/probe.sql` added as the next ClickHouse migration (`online`: it creates one empty table) and the version of the next stage with the suffix `-next` ([EXIT v0.3](../EXIT.md#v0.3) row 3, [EXIT v1.0](../EXIT.md#v1.0) row 12) |

The two test builds are never released: `release.yml` builds neither.

- <a id="release-build-tests"></a>A test that needs the release image or the release binary is a release test: it runs in T2, never in T1. A `docker build` runs under `dockerd`, outside the cores, the memory and the `gate_kb` of `tools/profile`, and leaves a build layer of about 559 MB per commit on the host. On hosted CI one cold release build takes 155 to 240 s (the build step of `release-build`), and the `gate` job took 472 to 688 s (the 9 newest green push runs on 2026-12-15), so in T1 the build would add that time to the longest job of each run. A release test has `#[ignore = "release build: ci.yml release-build"]` and builds nothing: it reads the image tag from `RELEASE_IMAGE` or the path of the binary of the Dockerfile target `binary` from `RELEASE_BINARY`, and with a variable that it reads unset it fails and names it. The `release-build` job builds the image and the target `binary` in one builder, then, before it pushes the image, runs `cargo test --locked --workspace --test deploy -- --ignored` with both variables set. `--workspace` keeps the features of T1: `-p bigbrotr` drops the feature `serde` of `url` and builds `url`, `clickhouse` and the `hickory` crates again. The share jobs of `tools/gate tests` and `release-build` use `Swatinem/rust-cache` with one `shared-key` (`workspace`), which the share jobs save (`cache-on-failure: false`) and `release-build` only restores (`save-if: false`); the `checks` job has its own key (`checks`). Only a run on `dev` saves a cache (`save-if`): the cache of another branch serves no other run and takes room from the caches of `dev`. The new key `checks` makes one `checks` run cold. On the dev host, after `cargo test --workspace --locked --no-run`, that command builds 0 units; cold, its test binary takes 132 s (4 jobs). The cost on a runner is not measured.
  - Time. A run takes as long as its longest job. In the same 9 runs `release-build` took 219 to 300 s, and the `gate` job took 174 to 431 s more. The test step adds the cache restore (it took 17 to 28 s in the old `gate` job), the toolchain, the test build and the tests. When the cache key changes (`Cargo.lock`, a member manifest or the toolchain file), `release-build` restores an older entry, because a share job saves the new one only at its end, and in the old one-job `gate` the test build could use all of the 174 s; the slack up to the longest share job is not measured yet. So "the run does not get longer" is not a promise: `tests/acceptance/v0.1-ci.sh` fails when a run passes 600 s, whichever job is the longest, and the `timeout-minutes` of `release-build` follows its measured runs (the header of `ci.yml`).
  - <a id="release-build-time"></a>The order of the job. The job is as long as the image build, and nothing that needs no image waits for it. The build of the image runs in the background from the first step. Its last part compiles one crate on one core (the binary, `codegen-units = 1` with LTO: 270 s of the 421 s of the build in the push run 50676609356), and three of the four cores of the runner are idle. Beside that part the job restores the cargo cache, builds the test binary of the release tests (`cargo test --locked --workspace --test deploy --no-run`) and starts the engines of the loopback check. It waits for the line `Compiling bigbrotr v` of the build before it starts them: before that line the build uses every core. When cargo no longer prints that line, these steps run after the image, as before: slower, never wrong. After the image, the release tests and the loopback check run at the same time, and both must pass. Until 2026-12-20 the steps ran one after another after the image: the cache restore, the test build and the release tests, then the engines and the loopback check, 100 to 124 s (102 s in that push run: 17 s, 36 s and 46 s). What is left after the image is the loopback check: its `collect` runs for a fixed 30 s, in which the release guard refuses 4 dials, and that time is not cut. Measured on a hosted runner on 2026-12-20 (run 50680845534, the jobs of a train run): the image build took 421 s and the job 459 s, where the push run 50676609356 took 542 s with an image build of the same 421 s. The cache restore and the step with the test build and the engines took 29 s and 47 s, inside the 283 s of the last part of the build; the step after the image took 33 s.
  - The guard, a T1 test in the target `deploy` of `crates/bigbrotr`: each `#[ignore` in `crates/` and `gates/` is either `#[ignore = "release build: ci.yml release-build"]` in a file of the target `deploy`, or `#[ignore = "quarantine #N"]` outside it, with `N` the open issue of a flaky test; any other form fails the test, a bare `#[ignore]` too. The step of `release-build` runs the target `deploy` with `--ignored`. Each release test, run from the test binary with `--ignored --exact` and both variables unset, fails and names a variable. So no test runs in no tier, a test that reads neither variable cannot take the release reason, and `--ignored` in `release-build` runs only release tests.
- <a id="train-gate"></a>Only the gate of the merge train blocks a merge (the required status `gate/full`); T0 stops a push early. `main` advances only through `tools/promote`, to a commit whose T2 push run is green.
  - The gate of a train is a T2 run on the train itself. `tools/merge-train` builds the train (`origin/dev`, then the squash of each ready PR), pushes that commit as a branch `train/<id>`, starts `ci.yml` on it (`workflow_dispatch`) and reads the conclusion of the run. Success: it writes the status `gate/full` on the head of each PR and merges them in order. The branch is deleted after its run.
  - Failure is red. A job that runs into its `timeout-minutes` is cancelled for GitHub, and so is its run, but the job `gate` still runs and fails. So a cancelled run with a job that failed or timed out is red too: a test that hangs is a red gate, not an outage. Measured on the push runs 50218728533, 50204602973 and 50204593003 of `dev` (2026-12-18): one share cancelled 13 min 15 s or 16 s after its start (`timeout-minutes: 13`), the job `gate` failed, the run `cancelled`. Before 2026-12-20 such a run had no verdict: a test that hangs would cost four runs and their waits, about 70 minutes, and end with the line `no verdict`, and the next train would be the same train. A cancelled run with no such job (a newer push or a person cancelled it: its job `gate` is cancelled too) has no verdict, as before.
  - Red at the first red job. A run with a job that failed is red whatever its other jobs do, so `tools/merge-train` cancels the run then and does not wait for them: the verdict comes when the first red job ends, not when the longest job ends, and the runner jobs of the run are free for the next run. The text of the verdict says `cancelled at its first red job` and has the failed job with the end of its log; it does not name a job that would have failed later. A run that is cancelled so opens no issue of a flaky test, because its job `report` does not run; the same flaky test is filed by the next run that ends. Not while hosted `dev` is red: the baseline below needs every failed test of the run.
  - A red train is settled by one round of such runs at the same time: `dev` alone, and the train without each of its PRs in turn (a train of over 6 PRs: without each of 6 groups of PRs). The longest train that passed merges at once, so the tree that merges always passed a run as one tree. A PR is dropped when a train passed, the same train with that PR is red, and no train that passed holds it: the status failure and a comment with the run, its failed jobs, its jobs that were cancelled or timed out, and the end of the log of each (of a cancelled job: up to the line that stopped it, so the comment shows the test that hung). So one bad PR in n is known, and the other n - 1 merge, one run after the red one; before 2026-12-19 it cost `dev` alone and about log2(n) more gates, one after another. When nothing passed but `dev` and no PR is proven red (two bad PRs), each PR (each group) runs alone on `dev` in one more round: a red PR is dropped and the oldest green one merges. `dev` alone red: once more; red twice: no PR is dropped and the issue `gate/dev failed` opens. A PR that is neither merged nor dropped stays ready.
  - <a id="round-cost"></a>What a round costs. A run holds 6 runner jobs at a time (the N = 4 shares, `checks`, `release-build`) and the plan runs 20 jobs at once (GitHub Free); GitHub gives runners to the jobs that wait in the order of their runs. Three rules keep a round near the time of one run.
    - `dev` alone is read, not run, when `dev` has a push run of `ci.yml` of that exact commit: that run has every job of a train run, on the same tree. Green there: `dev` alone is green; "green" asks each of its jobs that a train run has, so a push run that is red only by `cargo audit` is green here. Red there: red, as a run of `dev` alone (the second run of `dev` alone is a run of its own). Still running: the tool reads it until it ends and never cancels it. No verdict from it (a newer push cancelled it, no end in 1,800 s), or no such run: `dev` alone gets a run of its own, as before 2026-12-20. The gate line says `(dev alone, its push run)`. So the round of a train of up to 3 PRs is at most 3 runs, 18 jobs, and no job waits.
    - Each red run of the round ends at its first red job (above), and the round ends when it is decided: when no verdict of the runs that are left can change the train that merges or the PRs that are dropped, those runs are cancelled (the line `round decided: not needed: ...`). The tool tries each end of each run that is left (green, red, no verdict); it never ends a round so while `dev` alone has no verdict or is red. The train without the last PR (or group) starts first, and so on to the train without the first: of two trains that pass, the one with the older PRs merges, so the runs that get runners first are the ones that decide. One case: a train that was red by a flaky test. When the two first runs pass, every PR is in a train that passed and the older train merges: the other runs are cancelled.
    - A train of 4 to 6 PRs keeps a round of one run per PR, 24 to 36 jobs (42 with `dev` alone before 2026-12-20), though 4 to 16 of them wait for a runner. A smaller round does not decide as fast: a round of 3 groups (18 jobs) names the group of the bad PR, not the PR, and the next round costs the time of one more run. By a model of the 20 runners with the job seconds of the run 50680845534 (one run of the round passes; each other run is red in one job and cancelled at it): a round of 3 runs takes 494 s, of 4 runs 494 to 644 s, of 6 runs 494 to 921 s (the mean over the place of the run that passes: 569 to 874 s, by the job that is red), and two rounds of 3 runs take 988 s. A model, not a measured round.
    - Measured before these rules, 2026-12-20 16:29 UTC, a train of 6 with one bad PR: the round of 7 runs took 1,146 s for runs of about 520 s each. `dev` alone ran 726 s though the push run of the same commit (50646406569) was green 30 minutes before; each of the 5 red runs was red in `tests 3/4` alone and ran its 5 other jobs to their end; the run that passed was the train without the last PR, and it was the last to get runners (its first job after 478 s). No round is measured with these rules yet.
  - A train that merged or dropped a PR starts the next train at once, so a PR that got ready meanwhile, or that a round left out, waits for no coordinator turn. `origin/dev` must still be the commit that the train was built on when it merges; else nothing merges and the next train takes the PRs. The next train has the arguments of the first, but no `--owner N` for a PR that the train dropped: with a fix due on a path that no agent can edit, `--owner N` sends PR N to the train, so each next train would drop it again, with one more comment and no end (a harness on 2026-12-20: 236 drop comments in 75 s). That PR is at step owner again.
  - A train run has the N share jobs, `checks`, `release-build` and the final job `gate`: every test and check of T1, and the [release tests](#release-build-tests), which T1 never runs. It has no job `long` (a new advisory is no fault of a PR; the push run of `dev` reports it), no fuzz, no artefact, no image push, no cache save and no reporter issue: `tools/merge-train` reads the run itself. Each branch is its own concurrency group, so a train run and the push run of `dev` cancel nothing of each other.
  - While hosted `dev` is red, a train still runs on hosted CI, and the red push run of `dev` is the baseline of its verdicts (the owner, 2026-12-20). Hosted `dev` is red when the newest push run of `ci.yml` on `dev` with a verdict is red (a run that a newer push cancelled has no verdict; a cancelled run with a job that ran into its timeout is red, as for a train), a job that a train run has too (`tests`, `checks`, `release-build`) failed or ran into its timeout in it, and the reporter issue `ci/<job> failed` of that job is open. A push run in which a job only ran into its timeout opens no reporter issue by itself (its job `report` is skipped: the three runs above), so it is a baseline only while that issue is open from an earlier red run; a train finds a hang on `dev` by its own round (`dev` alone red twice: the issue `gate/dev failed`). A train run stands on the same `dev` and has the same jobs, so it would be red for the same reason, on the train and on `dev` alone: nothing would merge, the fix of the issue included. `tools/merge-train` reads this at the start of each train and writes the line `hosted dev is red (#N): baseline of K failed tests` in `.git/loop.log`. The baseline is the tests that failed in that push run, in any of its attempts, and its jobs that ran into their timeout. A red run of that train (the train, `dev` alone, each run of a round) is green when each of its jobs that failed has failed tests in its log, each of those tests is in the baseline, and each of its jobs that ran into its timeout did so in the baseline run too; the line `baseline: run R is red as dev is (#N): <tests>` says so. Any other failure is red, as with a green `dev`: a failed test that is not in the baseline, a job that failed with no failed test (clippy, fmt, a build, a check), a log that cannot be read. A baseline that cannot be read is empty. So a doubt is never green. The failed tests come from the log of the failed steps (`gh run view --log-failed`). A share runs `cargo test`, which prints `test <name> ... FAILED` for each failed test, then `test result: FAILED. P passed; F failed` and ``error: test failed, to rerun pass `-p <crate> --test <target>` `` for each red test binary: a failed test is that selector with the name, and a job whose F is not the number of its names is not read. The tool asks again at its next run: after a green push run on `dev`, or once the issue is closed, there is no baseline, and every verdict is the conclusion of the run. A push run that is red only by `long` (`cargo audit`) or by a fuzz job changes nothing, because no train run has those jobs; a red push run with no open reporter issue changes nothing either. `main` does not move meanwhile: `tools/promote` needs a green push run. A share runs `cargo test --no-fail-fast`, and its doc tests also after a red test binary: a red test binary stops no share, so a run names every failed test of its commit, and a train run gates the test binaries after a red one too. Without it `cargo test` stops at its first red test binary: in the push run of `dcb3c9ca` share 2/4 stopped at the target `ops` and share 4/4 at the target `deploy`, so the baseline would hide a new failure in each test binary after them. A green share runs the same tests as before. A red share runs about as long as a green one: the slowest share of each of the 15 newest green push runs took 277 to 540 s (2026-12-20), under the 13 minutes of its job; no red share with `--no-fail-fast` is measured yet. Measured on 2026-12-20: the push run 50491510446 of `dcb3c9ca` was red in `tests 2/4` and `tests 4/4`, in both of its attempts (#1834: a defect that shows only on a runner). In the target `ops`, `restore::backup_verify_restores_counts` failed in the first attempt and `verify::verify_order` in the second; in the target `deploy`, `cli::restore_sets_each_user_from_its_file` failed in both: a baseline of 3 tests. No PR merged from 2026-12-19 13:11 UTC to 2026-12-20 07:55 UTC, 18 h 44 min. After that, for some hours of 2026-12-20, a train gated on the development machine by itself while hosted `dev` was red (PR #1843; its first train was green in 1,305 s). The owner removed that the same day: such a gate took 40 to 60 minutes, and about 2 hours with the halving of a red train, where a hosted run takes about 10 minutes and its round runs at the same time; the run lost many hours.
  - No verdict from hosted CI (`ci.yml` does not start, no run in 180 s, a run of another commit than the train, a cancelled run in which no job failed or timed out, no job after 300 s, no end in 1,800 s): `tools/merge-train` starts a new run of the same commit after 60 s, then after 180 s, then after 600 s. A run with no job after 300 s is stuck in the queue of GitHub: the tool cancels it, and the new run starts at once, with no wait; it counts as one of the three. A run starts its first job (`changed`) 8 to 10 s after its start, and a run whose jobs wait for a runner has jobs, so it is not stuck. Measured on 2026-12-20: the run 50659327882 of a round had no job from 17:52:04 to 18:13:46 UTC, 21 min 42 s, while the two other runs of the round ended after 505 and 555 s and left their runners free; then it ran green in 474 s. The cause is on the side of GitHub. Before, the tool waited for such a run for up to 1,800 s. With no verdict from the fourth run the train ends: nothing merges, no PR is dropped for it, the tool exits 0 with a line `no verdict` in `.git/loop.log`, and its next run starts the next train. No gate runs on the development machine in its place: an outage of GitHub is short, and T1 takes 20 to 45 minutes and the cores of the workers (the owner, 2026-12-19).
  - `tools/merge-train --local` is the owner's flag: each gate of that train is T1 on the development machine, and a red train is settled by `dev` alone and the halving, as before 2026-12-19. No train takes it by itself.
  - Measured on 2026-12-18 and 2026-12-19: the 23 green T1 gates of trains took 872 to 3,717 s (median 1,397 s and 1,806 s) on the development host, beside the builds and tests of the workers; the 34 green push runs of `ci.yml` took 391 to 828 s (median 464 s and 483 s). The place of the gate sets the time of every merge.
- `tools/gate full <commit>` gates a commit on the development machine. Hosted CI runs the same script with the same engine versions and the same `compose.yaml`, in N shares of the tests plus the checks, each its own job. `tools/gate checks [commit]` is `full` without the engines and without the tests; it builds no test binary. `tools/gate tests --part I/N [commit]` runs share I of N of the test binaries of `full` under nextest, as `full` does ([the test runner](#test-runner)): `cargo nextest run --workspace --locked --no-fail-fast` with only target selectors added, so every share builds with the features of `full`, and a red test stops no share ([the gate of a train](#train-gate)); the share with the unit `--doc` then runs the doc tests under `cargo test`. Neither writes a status. A unit of the shares is one selector (`--lib`, `--bin NAME`, `--test NAME`, `--doc`), read from `cargo metadata` of the checkout when the gate runs; each unit is in exactly one share, so the checks and the N shares together run every test and check of `full`: a train is gated with no `full`, so `checks` runs the check of the shares and the check of `.config/nextest.toml` too. <a id="covered"></a>The check of the shares: each target that cargo takes as a test is in a unit, and each unit is such a target. The list of those targets comes from cargo with no build of a test binary: `cargo clippy --workspace --tests --locked --message-format=json -- -D warnings`, the clippy of T0 once more, on the test targets alone (`--tests`: the targets with `test = true`, the ones that `cargo test` builds as test binaries). After T0 every unit of it is fresh, so cargo compiles nothing and names each target in a `compiler-artifact` message, with `"test": true` in its profile when it compiles the target as a test: 0.3 s for the 92 test targets on the development host and 0.1 s on a hosted runner (2026-12-20, run 50682052100, where `checks` took 155 s). Until 2026-12-20 the list came from `cargo test --workspace --locked --no-run`: fresh after the tests of `full`, but in `checks`, whose cache holds clippy artefacts and no test build, a cold build of every test binary only for the list, 193 to 248 s of a job of 256 to 437 s. The split is greedy on the checked-in seconds of the slow units (`WEIGHTS` in `tools/gate`: the test seconds of each unit under nextest on a hosted runner, refreshed with `tools/gate weights`): it needs no state and no clock, so every runner computes the same shares from the same commit, and a stale weight costs balance, never coverage. <a id="test-shares"></a>The shares are not cut by test (`cargo nextest run --partition`), which would need no weights and would spread a test group over the shares: measured on hosted runners on 2026-12-20, the slowest share then took 471, 521 and 612 s (cut by position twice, then by a hash of the test name) against 444 and 435 s by test binary. Each share then builds every test binary (100 to 160 s against 35 to 70 s), and the share that draws `postgres::tcp_answers_right_after_up_wait` runs it beside a fourth of every other test. A cut by test pays when no test takes minutes. Hosted CI never runs on a pull request: a train run starts only by `workflow_dispatch` from `tools/merge-train`, on a branch that it pushed.
- Nothing generated is committed, with two exceptions: `SCHEMA.md` (lane `store-schema`) and the JSON Schemas of the settled documents, each in the lane of the crate that defines its type ([SQL and migrations](#migrations)). So two lanes never conflict on a generated file, and a settled document cannot lose or change a key without a red gate.
- The memory budget in `tools/profile` counts the real limits: gates at a time × the memory of one full gate + the largest longrun job (the memory it declares: `MEM_KB` + its Compose limits) + staging + the development engines + the worker builds ≤ 90% of the machine's memory ([DECISIONS.md](../../DECISIONS.md#code-and-process), host budget). The memory of one full gate is measured: `tools/profile --measure-host` records the peak of the resident set sizes of one gate's process tree (`gate_kb` in `tools/project.json`), and the budget counts it × 1.25 (start value); while nothing is measured, it is the 16 GB of `LIMIT` in `tools/gate`, and `tools/profile` says "gate memory: assumed". The staging size of a stage is the need that `config check` computes for the relay set of that stage × 1.25, rounded up to a whole GB, written as the `memory` of the staging `bigbrotr.toml` ([deploy.md#staging](deploy.md#staging)); `tools/profile --check` reads it and lowers the number of gates at a time to fit (with the assumed 16 GB per gate, 2 gates while staging holds 16 GB: 2 × 16 + 9 + 16 = 57 GB). A worker build is measured too. Builds at once are at different moments of their time, so n of them count as their sum, not as n times the peak of one: n × the mean + 3 × the standard deviation × √n of the memory of one cold build over its time, built as the agents build (`BUILD_MEAN_KB` 906,633 and `BUILD_SD_KB` 536,101 in `tools/profile`, measured on 2026-12-21; the peak of that build was 3,474,040 KB). A long job declares the memory it needs, at most what the host has free beside one gate, the engines and `STAGING_KB`, and `tools/longrun` starts it only when that memory is free. While it runs, its declaration is one more term of the budget, because hard limits bound it (the `MemoryMax` of its scope and the Compose limits of its stack): the workers are those that fit beside it, at least one, and the gates at a time are what is left, so a job takes gate slots before workers. With 15 workers on the development host the load test (32,000,000 KB) leaves 6 workers and mutants (21,631,488 KB) leaves all 15. The limits of its own check may rise when the check needs them, a product limit never ([config.md#shares](config.md#shares)). Staging and the measurement jobs get separate cores, or staging pauses during a measurement.
- <a id="test-runner"></a>The test runner. T1 and the shares of T2 run the tests under `cargo-nextest`: `cargo nextest run --workspace --locked --test-threads 8`, each test in a process of its own, the tests of every test binary at once, 8 at a time. `cargo test` runs one test binary after another, 8 threads in each: a binary lasts as long as its slowest test, and a binary with fewer than 8 tests leaves threads idle. Both run the same tests: 1,217 in 73 test binaries, 3 of them ignored (the two lists compared by binary and name on `d537079d`). nextest runs no doc test, so `cargo test --workspace --locked --doc` runs after it.
  - Measured on the development host on 2026-12-18: `d537079d`, the engines of `compose.yaml` with no fsync (#1695), as a gate that is not the train runs its tests (cores 0 to 15, nice 10, 8 at a time), one run at a time, the two runners in turn. `cargo test`, then nextest with the doc tests: 3,772 s then 1,658 s on a busy host (load 54 and 40), 1,368 s then 916 s (load 17 and 18), 872 s then 680 s on a calm host (load 10 and 18): 56 %, 33 % and 22 % less. Three nextest runs in a row took 916 s, 975 s and 1,185 s (load 18 to 28), each green: 1,217 passed (1,214 and the 3 doc tests), as under `cargo test`. Of 5 nextest runs 4 were green and one failed `kill_in_gap_answer` (#1679, a test that also fails under `cargo test`); of 3 `cargo test` runs 2 were green and one failed a test on a reset connection. Under nextest the 8 places are full to the end: the seconds of all tests, summed and divided by 8, are the run time within 2 %. So the gain is the idle threads of `cargo test`, which are more when single tests are slow (a busy host), and what is left is the time of the tests themselves on the shared engines and disk.
  - What no pull request can change: `tools/gate` gives nextest one retry of a failed test, which names a flaky test ([flaky tests](#flaky)), no default filter and the profile `default`, ignores every `NEXTEST_*` variable outside hosted CI, and refuses a `.config/nextest.toml` that holds anything but [test groups](#test-groups). That file is no core file, so it must not be able to leave a test out, run one more often or pass one that fails.
  - The shares of T2 run nextest too, from 2026-12-20. They ran under `cargo test` until then: on 2026-12-18, on a hosted runner (4 cores), nextest at 8 tests at a time made no push run shorter (a push run lasts as long as its `release-build` job), and the tests that waited on the wall clock (#1678, #1679, both closed since) failed more often: 4 of 10 share jobs were red in two runs by hand, against 9 of 128 share jobs of the 32 push runs of that day under `cargo test`. The shares moved for two things that `cargo test` does not have: the [test groups](#test-groups), without which the tests of one binary that change state of the whole server ran beside each other in a share, and the one retry that names a [flaky test](#flaky). Measured on hosted runners on 2026-12-20, the gate seconds of the four shares: 271, 284, 440 and 295 under `cargo test` (push run 50658433388); 230, 273, 306 and 435 under nextest with the test groups (run 50667027669 by hand). The slowest share holds the deploy tests in both. Under `cargo test` their test binary ran alone; under nextest their servers run beside other tests and take the cores from them (the units beside them took 2 to 3 times their seconds), so `WEIGHTS` counts for the unit `--test deploy` the seconds that it adds to the tests beside it, and its share holds little else.
- <a id="flaky"></a>Flaky tests. A flaky test fails and then passes with no change of the code. Each false red costs a gate, and for a train a round of runs, so the gate finds a flaky test, names it and it is fixed first. It is never hidden and never left to fail again.
  - Detect, by one retry. The gate (T1 and the shares of T2) runs a test that failed once more (`--retries 1` of nextest, from `tools/gate`; no file and no variable changes it). Red twice: the test failed and the gate is red, as with no retry. Red, then green: the test is flaky, and the gate stays green. No other retry exists: no retry loop, no retry inside a test, no second run of a job to get a green one. The doc tests run under `cargo test`, with no retry.
  - Never silent. The gate prints one line `flaky: <binary id> <test>` per flaky test and counts them in its last line (`..., N tests, K flaky`); `tools/merge-train` writes the count at the end of the gate line of `.git/loop.log`. A gate whose log does not name each flaky test that nextest counted is red.
  - One issue per flaky test: `flaky: <binary id> <test>`, with the label `correctness`. The job `report` of `ci.yml` opens it, or adds a comment with the new run to the open one, for a push run of `dev` and for a train run, also when the run is green. A new issue starts with the line `Lane: <lane>`, the lane of the file of the test ([Lanes](#reporter-lane)), so it stands in the queue and in the bundles of its lane. The log of the share has the output of the failed try. After a full gate on the development machine, the one who ran it opens the issue from the `flaky:` lines.
  - Fixed first. The label `correctness` starts the issue before every other READY issue ([LOOP.md](../LOOP.md#order-of-work)). The fix removes the cause: the test waits for a fact and not on the wall clock, names its own objects, or joins the group `server-global` when it changes state of the whole server ([test groups](#test-groups)). A longer timeout, a retry inside the test and a weaker assertion are no fix.
  - Quarantine, 48 h at most. A flaky test that fails twice in one gate before its fix is merged stops merges: it goes into quarantine with its issue, `#[ignore = "quarantine #N"]` ([the guard](#release-build-tests)). A quarantine is at most 48 h old: by then the fix is merged and the `#[ignore]` is gone, or the test is deleted in a PR that gives the reason and opens an issue for a new test of the same property.
- <a id="test-budget"></a>The test time. The hosted run is as long as its longest job, and a share is as long as its tests: the time of the tests is a cost of every merge, so the gate counts it, bounds one test, and `tools/signs` holds the sum against a ceiling. The seconds are those of a hosted runner (4 cores, 8 tests at a time): on the development host, beside the workers, the same test takes up to 3 times as long, so no number of the host is a budget.
  - The budget of one test: 30 s. A test over it is not red: it is counted and named, and it is work for the `Tests:` sweep of the stage and for the lane of the test.
  - The hard limit of one test: 240 s, 8 times the budget. On hosted CI nextest names a test `SLOW` at each 30 s that it runs and stops it at 240 s (`slow-timeout = { period = "30s", terminate-after = 8 }`). A stopped test has failed, as any failed test: it runs once more ([flaky tests](#flaky)), and a test that is stopped twice makes the gate red. Its fix is a `correctness` issue, and the fix makes the test cheaper with the same property: a smaller input, a clock that the test moves, one engine start in place of many. The limit is never raised for a test, a test is never weakened to pass it, and no list of exceptions exists. `tools/gate` gives nextest the limit in a file of its own (`--tool-config-file`), so no pull request moves it: `.config/nextest.toml` may hold only [test groups](#test-groups). The owner lowers the limit as the slow tests are fixed. Not on the development host: `backup::backup_expiry_keeps_bases` took 242 and 252 s in two full gates there on 2026-12-20, and 144 to 199 s in five hosted runs; a limit there would be red by the load of the host, and the gate of a merge is the hosted run.
  - Three lines in every gate that ran tests, before its last line, from the test lines of nextest: `test time: <S> test-s in <N> tests, <S/N> s per test`; `over 30 s: <K> tests, <S> test-s`; `slowest: <s> s <binary id> <test>; ...`, the 10 slowest. The test seconds are those of every try of every test, summed; a test counts once, with its longest try. The last line of the gate has the test seconds (`..., N tests, S test-s`), `tools/merge-train` sums the shares of a hosted run and writes `S test-s` at the end of the gate line of `.git/loop.log`, and `tools/gate budget <log>` prints the three lines of a log.
  - The ceiling of the suite: 8,000 test seconds in one hosted gate, for 4 shares. `tools/signs` prints the test seconds of the newest green hosted gate of a train, and `ALARM` over the ceiling. Then the `Tests:` sweep comes first (the tests over the budget, by the `slowest:` lines of the shares), then one more share, and the owner sets the ceiling again with the number of shares. Why 8,000: it is 1.4 times the median of the three newest runs below (5,794), above what one commit differs from run to run. In time: a share runs 6.5 to 7.4 test seconds in each second of its tests (the five runs below; 8 tests at a time, less the test groups and the last tests), so 8,000 test seconds are 270 to 310 s of tests a share at a perfect balance; the slowest share takes 1.1 to 1.5 times the mean, and its job about 100 s more (the runner, the cache, the build, the engines): a job of 400 to 560 s, as long as `release-build` today (438 to 542 s), and over the 600 s of the run on a slow runner ([DECISIONS.md](../../DECISIONS.md#code-and-process), hosted CI). It is an alarm, not a target: over it, the shares set the time of every merge.
  - Measured on 2026-12-20, five hosted runs under nextest (50667027669, 50668304869, 50675751923, 50676609356, 50677093490): 1,538 to 1,675 tests, 5,590 to 7,447 test seconds (the three newest: 5,590, 5,794 and 6,730), 3.4 to 4.8 s per test; 29 to 43 tests over 30 s, which hold 30 to 41 % of the test seconds; 12 to 20 tests over 60 s. The slowest test of a run took 144 to 238 s: `backup::backup_expiry_keeps_bases` 144 to 199 s, `postgres::tcp_answers_right_after_up_wait` 122 to 236 s, `collect_lock clean_mark_never_beside_a_row_of_the_next_writer` 67 to 238 s. Two tests came within 4 s of the hard limit, once, in the run 50667027669 (a split of the shares that is not the one of today). The test seconds of one commit differ by about 20 % from run to run, because a test is slower beside a test that starts servers: read the ceiling on several runs, not on one. The suite grew from 289 tests on 2026-12-13 to 1,675 on 2026-12-20; before this rule nothing counted its time.
- A longrun job runs only when the path it needs is in `dev` and one of its paths changed since its last result. No agent waits for a long check: the result comes later, as an issue or a green row in `tools/status`.

Release: v0.1; the committed schemas from the first settled document (`doctor/1`, v0.1); the staging size of each stage by the rule above; [the test time](#test-budget) from v0.2; the release tests from v0.3; the [artefacts](#artefacts) `candidate`, `candidate-test-dial` and `candidate-next` with the images `dev-<sha>-test-dial` and `dev-<sha>-next` from v0.3 ([DECISIONS.md](../../DECISIONS.md#code-and-process), "The candidate builds"); the image `bigbrotr-replay:dev-<sha>` from v0.4, with [`serve --events`](#replay-serve).

<a id="quality"></a>
## Code quality rules

| Rule | Check | Why |
|---|---|---|
| No `unsafe` | `unsafe_code = "forbid"` | cryptography is in `secp256k1` and `sha2`; nothing else needs it |
| No warnings | clippy `-D warnings` in T0 | a warning ignored today is a bug tomorrow |
| One way for each result | review; the simplify sweep at each close | two ways drift apart |
| No dead code, no useless option, no layer with one user | clippy; the cargo lint `unused_dependencies = "deny"` of the root `Cargo.toml`; the simplify sweep | each option is one more state to test |
| A comment says why, never what | review | the code says what |
| No Nostr bytes in logs, issues, commits | log helpers take ids; the log test | the bytes come from strangers |
| Exact dependency versions, one list | `[workspace.dependencies]` with `=x.y.z`; `cargo audit` | see [Dependency policy](#dependencies) |
| Code size recorded | product and test lines per crate at each close against the estimate | see [Code size](#code-size) |
| PR size | one bundle per PR: up to 12 issues and 16 boxes, the first issue included (a box: a `- [ ]` line of the issue body; an issue with none counts 1), each with no lane that the first issue lacks, each with its place in the start stage or the stage right after it, each one complete mechanism; no line limit ([the compile rule](#compile-rule) is the exception); a fresh reviewer reads every PR ([DECISIONS.md](../../DECISIONS.md)) | a mechanism split over PRs is reviewed in pieces that each look right |
| One cause, one issue | before `gh issue create`, a search of the open issues for the test or the symbol, and a comment on the issue that names it; a defect in the diff under review is a must-fix of that PR, never a new issue; at most one new leftover issue per lane and PR, a box per leftover: the reviewer in mode `pr` checks it; the same mechanical repair in the tests of another lane rides in the same PR ([the follow-up of a test repair](#test-follow-up)); `tools/next` prints `lint` lines for the issues it can check ([DECISIONS.md](../../DECISIONS.md#code-and-process), "One cause, one issue") | an issue costs a claim, a PR, a review and a train entry whatever its size: measured on 2026-12-20, 1.88 reviews per issue in a PR of one issue, 0.67 in a PR of three or more |
| No unreviewed commit | a commit after the last "Review:" comment of a PR gets a review of the diff since that comment before the merge train takes it; a plan PR with a commit after its last review gets the plan review again; the one escalation rule is written in `DECISIONS.md` and read by `tools/merge-train` | a fix for a red gate or a conflict is where logic changes under pressure |
| A wrong specification has a path | an implementer PR may change the specification section that its issue cites, in the same PR, with a line `Spec change:` and the reason; the reviewer checks that line first. A wrong settled or frozen item ([ARCHITECTURE.md#what-freezes](../ARCHITECTURE.md#what-freezes)) or `DECISIONS.md` row: the implementer opens the PR as a draft with the line `Spec conflict: <anchor>: <reason>`, labels the issue `blocked` and ends; `tools/next` prints `replan #N` for it, so the planner drafts the decision at once | otherwise the review loop enforces a wrong text, or the implementer builds it |

- MSRV is the pinned toolchain (1.100.1, edition 2024), also written in `rust-version`. It rises only by the owner, in its own commit: `rust-toolchain.toml` is a core file (`tools/profile`). One compiler to test. Those who build with a distribution's Rust install rustup.
- Lints: the default set with `-D warnings` plus the restrictive lints of the root `Cargo.toml`, each with its product risk beside it, and `clippy.toml` (`unwrap`, `expect` and `panic` allowed in tests). `print_stdout` is allowed only in `crates/bigbrotr/src/cli`, the one output type. Not `clippy::pedantic`.
- Every `Cargo.toml` carries the SPDX licence field `MIT OR Apache-2.0` (through `license.workspace = true`).

Release: v0.1.

<a id="dependencies"></a>
## Dependency policy

Each dependency is other people's code in the hot path, and a shared lockfile is the first collision point between parallel branches.

- Exact versions (`=x.y.z`) in one `[workspace.dependencies]` list. A new dependency needs a row in `DECISIONS.md` and the `deps` lock. Updates happen in the periodic sweep, or at once in a dedicated issue for a security advisory.
- The set for v0.1 and v0.2: `tokio`, `tokio-tungstenite` (rustls), `tokio-rustls` (no default features; a normal dependency of `net` only: `dial` does the TLS handshake of a `wss` dial itself, so the message limit sits between TLS and tungstenite and `tls_ms` is timed apart; `tokio-tungstenite` already builds the crate, so the tree gains no crate), `futures-util` (no default features, the features `sink` and `std`; a normal dependency of `net` only: `StreamExt::next` and `SinkExt::send` are the only read and write of the `WebSocketStream` that `dial` returns, and `tokio-tungstenite` already builds the crate with these features, so the tree gains no crate), `rustls`, `webpki-roots` (the trust roots, compiled in: the static musl binary has no dependable system store, and every host gets the same result, [collect.md#dial-guard](collect.md#dial-guard)), `idna` (URL rule R4: an IDN host becomes punycode by UTS #46, which the standard library does not do, [census.md#url-rules](census.md#url-rules)), `socket2`, `hickory-resolver`, `serde`, `serde_json`, `sha2`, `secp256k1` (schnorr), `negentropy`, `clickhouse`, `tokio-postgres`, `toml`, `clap` (derive), `tracing`, `tracing-subscriber`, `bytes`, `hex`, `rand`, `blake3`, `prometheus-client` (v0.2), `schemars` (the JSON Schema of each document, generated from its Rust type, [cli.md#json-contract](cli.md#json-contract)). Dev: `proptest`, `nostr` (no default features; reference of the differential test only). No `nostr-sdk`: its 0.45.7 relay pool delivers through broadcast rings that drop messages under load, which is why the actor is BigBrotr's own.
- <a id="admission"></a>**Admission rules.** A crate joins only if it passes all four: **maintained** (a release in the last 12 months, start value); **small** (few crates added to the tree, counted with `cargo tree -e normal,build` over the current set; a smaller crate wins unless it costs our code more); **no network at build** (no build script that downloads; a C library is built from vendored source, as `ring` already is); **licence** that lets the binary ship as `MIT OR Apache-2.0` (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0). Its `DECISIONS.md` row exists before the issue that adds it can be claimed. A crate that pulls `thiserror` in transitively is allowed: the rule below is about our code (`tokio-tungstenite` already pulls it in).
- Additions planned with their release, each with its row in `DECISIONS.md` (checked by the four rules on 2026-12-10; the crates added to the tree are measured over the v0.2 set):

| Need | Crate | Release | Crates added (measured) | Licence |
|---|---|---|---|---|
| HTTP client of notify and the heartbeat | `hyper` (client, http1), `hyper-util`, `hyper-rustls` (webpki roots) | v0.3 | 13 | MIT; Apache-2.0 OR ISC OR MIT |
| Shell completions | `clap_complete` | v0.3 | 1 | MIT OR Apache-2.0 |
| Object-store client of backup | `rusty-s3` (signs requests; the bytes go through the `hyper` client) | v0.3 | about 12 over `hyper` | BSD-2-Clause |
| Compression of the backup files | `zstd` (vendored libzstd) | v0.3 | 3 | BSD-3-Clause |
| Unicode normalization (NFKC) of the search analyzer | `icu_normalizer` | v0.9 | 0: `idna` already pulls it in | Unicode-3.0 |
| X.509 parser of the census (`ssl` check, `certs`) | `x509-cert` | v0.5 | 7 | Apache-2.0 OR MIT |
| MMDB reader of the census | `maxminddb` | v0.5 | 3 | ISC |
| HTTP server stack of serve | `axum` (no default features: http1, tokio, query, json), on the `hyper` of notify | v0.6 | 12 over `hyper` | MIT |
| Template engine | `askama` | v0.6 | 10 | MIT OR Apache-2.0 |
| OpenAPI generator | `utoipa` | v0.6 | 6 | MIT OR Apache-2.0 |
| SOCKS5 client of collect and the census (overlay networks) | `tokio-socks` | v0.5 | 3 | MIT |
| Regular expressions of the test `schema::no_trail` (a dev-dependency of `store`) | `regex` | v0.10 | 3 (`memchr` and `regex-syntax` are in the tree) | MIT OR Apache-2.0 |

  The session cookie MAC uses keyed BLAKE3, already in the set.
- No `thiserror`, no `anyhow`, no metrics facade, no ORM, no MCP crate (agents use the official ClickHouse MCP server, [api.md#mcp](api.md#mcp)).
- `cargo audit` runs in T2 on every push. An advisory opens an issue at once. Two advisories (RUSTSEC-2026-0224, RUSTSEC-2026-0232) were verification caches in Nostr crates.
- From v0.7 each release ships an SBOM of the dependencies and a signed build attestation ([deploy.md](deploy.md#signed-releases)).

Release: v0.1.

<a id="code-size"></a>
## Code size

Code size is a record. At each release close the closing comment gives the product Rust lines per crate (tests and generated files excluded) against the estimate of [The workspace](#workspace) and [What each release adds in code](#per-release). A crate above 1.5 × its estimate becomes a simplification target with a written reason. Beside them, the comment gives the test lines per crate (the crate's `tests/` directories and `#[cfg(test)]` modules); a crate whose test lines are above 3 × its product lines (start value) becomes a target of the `Tests:` sweep, with the reason written (tests that repeat one property, tests of trivial code). No test is removed for the number alone. The total estimate is the last column of [What each release adds in code](#per-release): about 76,950 lines of product Rust up to v0.10, `replay` and web templates excluded, × 1.5 uncertainty (estimate), the sum of the crate rows of [The workspace](#workspace) and of what later stages add to the crates built so far; about 45,950 at the v0.3 close (estimate). The first measurement is the v0.1 close; the rows of the crates that exist are their counts at `ab924532`.

Release: v0.1 onward.

<a id="lanes"></a>
## Lanes

A lane is a set of paths. Lanes do not share files, and a lane takes at most its `lane_cap` of `tools/project.json` in workers at a time (default two, `store-schema` one; [DECISIONS.md](../../DECISIONS.md#code-and-process), lane capacity). A bundle holds one place in each lane of its first issue, and no other issue of it has a lane that the first one lacks: a first issue of two lanes takes the issues of each of its lanes. In a lane a `correctness` issue goes before any other issue: the next free place of the lane takes the oldest one, with its bundle. While it waits only for that place or for a lock, it stops no other lane ([DECISIONS.md](../../DECISIONS.md#code-and-process), fixes first). <a id="reporter-lane"></a>A reporter issue (`flaky: <test>`, `ci/tests failed`, `longrun/<job> failed`) has the `Lane:` line that its reporter wrote, and the label `critical` for a critical lane: the one lane of the files of its failing tests, or of the path that the job needs, as `tools/next --lane` names it (the file of a test: the root file of its test binary, then the module files that the test path names). With two lanes, no lane or no test (`ci/checks failed`), it has no line, and its lane is the lane of the path its fix touches. A shared interface has one owner lane. Files outside every lane change only under a lock. The process around lanes is in `AGENTS.md` and `docs/LOOP.md`.

| Lane | Paths | Owns | From |
|---|---|---|---|
| gates | `gates/` | studies and their results; the project tools `gates/seeds/`, `gates/corpus/` | v0.1 |
| measure | `crates/replay/`, `tests/load/` | replay server, load test report | v0.1 |
| core | `crates/core/` | the event, `Admitted`, URL rules, permits, the documents | v0.1 |
| net | `crates/net/` | dial guard, actor, codec, REQ walk, NIP-77 client and server set | v0.1 |
| store | `crates/store/` | the writer and chain, dedupe, governor, lookups, `sql`, the relay map, the census writer, `StoreCmd`, the test kit | v0.1 |
| store-schema | `migrations/`, `deploy/clickhouse/`, `crates/store/src/migrations/`, `crates/store/src/schema/`, `crates/store/src/pg/rows/`, `crates/store/tests/schema/`, `crates/store/tests/migrate.rs` | the migrations (tables, users, `bb.*` views), the ledger and `migrate`, the settled-DDL tests, `SCHEMA.md`, the coordination row functions | v0.1 |
| store-ops | `crates/store/src/ops/`, `crates/store/tests/ops/`, `crates/store/schemas/doctor-1.json`, `crates/store/schemas/scrub-1.json`, `crates/store/schemas/backup-1.json`, `crates/store/schemas/backup.run-1.json`, `crates/store/schemas/backup.list-1.json`, `crates/store/schemas/restore-1.json` | backup and its manifest, `backup verify`, restore, compaction, prune, the repair, `doctor`, `scrub` (`OpsCmd`) | v0.1 |
| app | `crates/bigbrotr/` | the CLI, the configuration file, `init`, render, status, alerts, `maintain`, keys | v0.1 |
| deploy | `crates/bigbrotr/src/deploy/`, `crates/bigbrotr/tests/deploy/`, `config/`, `compose.yaml`, `Dockerfile`, `deploy/collect.yaml`, `deploy/maintain.yaml`, `deploy/observe/`, `deploy/proxy/`, `deploy/staging/`, `tests/upgrade/` | Compose, the image, `config env`, the shipped lists (`config/`), staging, the test builds of a push run | v0.1 |
| collect | `crates/bigbrotr/src/collect/`, `crates/bigbrotr/tests/collect.rs`, `crates/bigbrotr/tests/collect/` | the scheduler, admission, the collect wiring | v0.1 |
| census | `crates/census/`, `deploy/census.yaml` | relay state, checks, NIP-66 format | v0.3 |
| data | `crates/jobs/` | job SQL, the day job, rebuilds, the graph job | v0.4 |
| data-io | `crates/jobs/src/io/`, `crates/jobs/tests/io/` | export and import formats, `export`, `import`, `keep`, `refetch` (`IoCmd`) | v0.4 |
| serve | `crates/query/`, `crates/serve/`, `deploy/serve.yaml` | the query core; the API, `openapi.json`, access, the archive relay | v0.4 |
| web | `crates/serve/src/web/`, `crates/serve/templates/`, `crates/serve/static/`, `crates/serve/tests/web/` | the web pages, templates, charts, the demo | v0.6 |

| Lock | Paths | Why |
|---|---|---|
| plan | `ROADMAP.md`, `DECISIONS.md`, `docs/ARCHITECTURE.md`, `docs/EXIT.md`, `docs/spec/`, `plan/` | the plan changes with a decision row; one exception: the `Spec change:` line of [Code quality rules](#quality) |
| deps | `Cargo.toml`, `Cargo.lock` | the lockfile is the classic collision point; `rust-toolchain.toml` and `.cargo/` are core files, the owner's |
| ci | `.github/workflows/` | decides what green means; the CI issue holds every `ci.yml` change of a wave |
| process | `tools/next`, `tools/status`, `tools/longrun`, `tools/publish-issues`, `tools/signs`, `.github/ISSUE_TEMPLATE/`, `.github/pull_request_template.md`, `.github/ruleset-dev.json`, `.github/ruleset-main.json` | the process files outside the core: the run changes them, one PR at a time |
| docs | `README.md`, `AGENTS.md`, `docs/LOOP.md`, `docs/CODEMAP.md`, `docs/guide/` | hand-written references and the user pages, outside the lanes; a lock path is a prefix, so `docs/` would also take `docs/spec/` |

The `collect` lane exists from v0.1, because the v0.1 tracer builds the `collect` role in its paths; the longest path wins, so a file under `crates/bigbrotr/src/collect/` is never lane `app`, a file under `crates/store/src/ops/` is lane `store-ops` and a file under `crates/serve/src/web/` is lane `web`. The paths of a sub-lane are its source folder, its tests, and the committed schema of each settled document whose type it defines. A path is a folder or one file, never a pattern, and `crates/store/schemas/` holds files of `store` and of `store-ops`, so each schema file of `store-ops` is listed by name. The process tests of the `collect` role are `crates/bigbrotr/tests/collect.rs`, or the folder `crates/bigbrotr/tests/collect/` when they are several modules; `crates/bigbrotr/tests/common/` stays in lane `app`, whose tests use it too. `crates/store/tests/migrate.rs` holds the tests of `migrate`, so it is a path of `store-schema`. A plan PR that settles a document of a sub-lane, or gives a sub-lane a test file outside its folders, adds the path in the same PR. A lane that carries more than about 80 agent hours in one phase is split by paths into sub-lanes. Each shared entry point of two sub-lanes is created by one contract issue before the sub-lane starts: `StoreCmd` with an empty `OpsCmd` (store, store-ops, store-schema), the clap tree with `config env` (app, deploy), `JobsCmd` with an empty `IoCmd` (data, data-io), the router with an empty web router (serve, web). A later issue that must change a shared file names both lanes on its `Lane:` line. `docs/CODEMAP.md` is under the `docs` lock in this table and in the locks of `ROADMAP.md` ([ROADMAP.md](../../ROADMAP.md#locks)), which `tools/next` reads.

<a id="compile-rule"></a>
**The compile rule.** A new variant of a public enum, or a changed public signature, can stop a file of another lane from compiling: a `match` with no wildcard arm (E0004), a call (E0061, E0308), a struct literal that lacks a new public field (E0063), a pattern of a variant whose fields changed (E0164), an import of a public item that moved (E0432). Then no order of two PRs keeps `dev` green: the arm cannot be written before the variant exists, and the variant cannot merge without the arm. An issue that the plan writes with such a change in view names both lanes. For every other issue, the PR that makes the change also repairs the file of the other lane, inside these bounds:

- It changes only the lines that the compiler error names: the arms of the new variants, the changed call, literal, pattern or import; a literal in an existing test counts, a new test does not. A new variant joins an existing arm (`A | New => ...`) only when every value of that arm is right for it: for an error, the same exit code and the same problem. Else its arm takes the values that the specification or a `Spec answer:` comment names; with neither, the repair is a spec conflict. One exception to the named lines: a new argument of the changed call, or a new field of the changed literal, for which that lane has no value at that line. The repair builds it from values that the specification or a `Spec answer:` comment names, and carries it to that line through private items of that lane only: an import, a `let`, a name in an existing pattern, a parameter of a private function (no `pub`) and the calls of that function. With no named value, or a carry through any other item, the repair is a spec conflict.
- It adds no function, type, test or behaviour to the other lane. A repair that needs one is a spec conflict (`AGENTS.md`), and the planner answers it.
- The PR body has one line per file, `Other lane: <path>: <error code>: <what>`. The Hardening issue of that lane, or the Close issue when the lane has none, gets one finding line: the test and the final wording of the arm belong to that lane.
- While it is open, the PR holds one slot of the other lane: `tools/next` counts an open PR as a holder of each lane that its files touch, so a lane at its cap starts no issue until the PR merges. The PR itself never waits for that lane. The measured cost is in `DECISIONS.md`, "The compile rule". The PR that merges second resolves a text conflict in the file.

<a id="harness-lock"></a>
**The lock of a harness.** A crate under `gates/` (lane `gates`) that links a crate of the workspace by path is its own workspace with its own `Cargo.lock` (today `gates/write-path`: `bigbrotr-core`, `bigbrotr-store`), and `tools/gate fast` builds it with `--locked`. A PR that changes the dependencies of a linked crate also changes that lock: with the old lock `--locked` refuses the new manifest, and with the new lock it refuses the old manifest, so no order of two PRs keeps `dev` green. The PR writes the lock of each such harness, under the same rule and inside these bounds:

- Cargo writes it, not a hand: `cargo metadata --offline --format-version 1 --manifest-path gates/<name>/Cargo.toml > /dev/null`; when the cache holds a newer version of a package than the root `Cargo.lock`, `cargo update --offline --manifest-path gates/<name>/Cargo.toml -p <name> --precise <version>` sets the version of the root lock. The `Cargo.toml` of the harness does not change; a repair of its source under the compile rule stays allowed.
- Each package entry that the change adds to that lock, or changes in it, is in the root `Cargo.lock` of the same PR with the same name, version and checksum. Else (the harness pins a version of its own, or its `Cargo.toml` must change) the repair is a spec conflict.
- The PR body has the line `Other lane: gates/<name>/Cargo.lock: --locked: <what>`; the finding line and the slot of lane `gates` are as above.

<a id="metric-reference"></a>
**The reference of a metric family.** The metrics reference is read from `reference_registry` in `crates/bigbrotr/src/metrics/mod.rs` (lane `app`). It makes one placeholder series in each family of another crate that has no series at the start ([Metrics](#metrics): a scrape leaves out a family with no series), and the tests of that file count the label sets by hand (`no_relay_label`). A PR of another lane that registers a new family with a label stops one of these tests with no compiler error: with no series at the start, `every_metric_has_help_and_unit` counts one registered metric more than the reference; with series at the start, the count of `no_relay_label` changes. The placeholder cannot be written before the family exists, so no order of two PRs keeps `dev` green. The PR repairs that file under the same rule and inside these bounds:

- In `reference_registry`, one line for each new family with no series at the start: a series made through the public items of the family (`get_or_create`, or the accessor of its crate), with a label value that is one lower-case word. A family with series at the start gets no line.
- The hand counts in the tests of that file that the new series change, with their comments. No other line, no new test, no new function.
- The PR body has the line `Other lane: crates/bigbrotr/src/metrics/mod.rs: reference: <family>`; the finding line and the slot of lane `app` are as above. An issue that the plan writes with a new family of another crate in view still names lane `app`.

<a id="written-text"></a>
**The text of a written value.** A test of another lane can compare the whole text of a value that the lane of a PR makes (a column of a written row, a key of a document) with one literal. When the issue of the PR changes that text to the form that a section of `docs/spec/` names, the test fails with no compiler error. The other lane cannot expect the new text before it is written, and a test that accepts both texts, or compares fewer parts of the value, is weaker. So no order of two PRs keeps `dev` green with the test at its strength. The PR repairs that test under the same rule and inside these bounds:

- In each failing comparison of that value, only the expected literal changes, in the statement of the comparison as `cargo fmt` writes it: to the text that the section names for the inputs of the test. Every part of the old literal stays; a removed part is a spec conflict. The new part comes from values of the test's inputs or of its independent source of truth that it holds at that line (in `restart_asks_gap_from_w`, S and U from the `REQ` log), and from constants that the specification names; never from the value under test, its row, or a call into the code under test. The `Source of truth` sentence of the comment of the test may add the sections of the new part. No other line, no new test, no new function.
- A test that fails for another reason (a count, a status, a part of the value that the issue does not change), or a new part with no such source, makes the repair a spec conflict.
- The PR body has one line per file, `Other lane: <path>: text: <value>`; the finding line and the slot of the other lane are as above. An issue that the plan writes with such a change in view names both lanes.

<a id="test-follow-up"></a>
**The follow-up of a test repair.** A PR can remove a cause from the tests of its lane through a test helper (the test kit of `store`, a `tests/common/` module) and leave the same cause in tests of another lane: the same old call, at other sites. Here `dev` stays green in either order. But cut by lane, one cause is one issue, one PR, one review and one train entry per lane for the same edit (2026-12-20: the PR of #1937 gave each store test a reader of its own, and #1948 and #1949, 1 box each, asked that edit of 3 tests of `store-ops` and 3 of `collect`). The PR makes the edit in the tests of the other lane too, under the same rule and inside these bounds:

- Only test files of the other lane (a file under `tests/`, or a module under `#[cfg(test)]`), and in them only the statement that makes the old call and the import of the helper. The same edit at every site. A site that needs another change (an assertion, a fixture, a product line) is left: it is a leftover.
- It adds no function, type or test to the other lane, and the PR runs the test binary of each file it changes there.
- The PR body has one line per file, `Other lane: <path>: follow-up: <what>`; the finding line and the slot of the other lane are as above. No new issue is opened for such a site.

No Hardening issue is opened for a lane that has no feature issue in the milestone; its findings go to the close. A Close issue waits for every other open issue of its milestone that has no label `later`, whatever its `Depends on:` line names (`tools/next`: `<- milestone M: N open`). A Hardening issue of a stage is work for the end of that stage: the fill of the next stage never takes it, and it starts when every other issue of its lane in its stage is closed ([DECISIONS.md](../../DECISIONS.md#product-and-releases), the order of starts, (3)).

Release: v0.1 (gates, measure, core, net, store, store-schema, store-ops, app, deploy, collect); census v0.3; data, data-io and serve v0.4; web v0.6.

<a id="critical"></a>
## Mechanisms that need an independent review

A PR that touches one of these gets the `critical` label in any lane, and a reviewer who did not write the code reviews it. Beyond that, each mechanism gets one review against this specification by a reviewer who did not build it.

<a id="review-rule"></a>**When the review runs.** The review of a mechanism runs in the stage that completes the mechanism: `tools/next` prints its `record` line once the Hardening issue of its lane in that stage is closed, and the comment goes on the Close issue of that stage. Each review is a reviewer run in mode `record`: one mechanism, read against this section and the sections it cites. Its comment has the first line `Record review: <mechanism>: <no must-fix | must-fix>`, a line `Head: <commit>` (the commit it read) and a line `Paths: <path> …` (the files of the mechanism it read); `tools/next` prints it as a close item. A later check accepts the comment when it says `no must-fix` and `git diff --stat <Head>..<tag> -- <Paths>` is empty, with no file left out (the test folders that [early proofs](../EXIT.md#early-proofs) leave out are for long proofs only); else the review runs again on the tag's code. Two exit rows check every mechanism: [EXIT v0.7](../EXIT.md#v0.7) row 4 the mechanisms outside the record path, [EXIT v1.0](../EXIT.md#v1.0) row 13 the record path. 

| Mechanism | Stage | Lane |
|---|---|---|
| `verification` | v0.2 | core |
| `dedupe` | v0.2 | store |
| `permits` | v0.3 | collect |
| `backup` | v0.3 | store-ops |
| `restore` | v0.3 | store-ops |
| `url-identity` | v0.4 | store |
| `chain` | v0.5 | store |
| `walk` | v0.5 | collect |
| `nip77` | v0.5 | collect |
| `alias` | v0.5 | census |
| `day-job` | v0.5 | data |
| `delete` | v0.5 | data-io |
| `dial-guard` | v0.5 | net |
| `keys` | v0.5 | app |
| `parsers` | v0.6 | serve |
| `access` | v0.6 | serve |
| `escaping` | v0.6 | web |
| `views` | v0.7 | store-schema |
| `release` | v0.7 | deploy |

The stage is the one whose Hardening issue of that lane starts the first review of the mechanism; a later stage that extends a mechanism reviews it again from its own Hardening issue. A comment on the Close issue of a stage before the one in the table is not accepted: it read a mechanism that was not complete. Independence is by procedure: the coordinator starts each review as a fresh reviewer that did not build the mechanism ([docs/LOOP.md](../LOOP.md), `record`). Every agent posts as one login, so no script can see who wrote a comment. The exit script checks what a comment shows: for each mechanism the newest `Record review: <mechanism>:` comment on the Close issues from the stage in the table above up to the tag; its first line says `no must-fix`; its `Head:` is a commit of the repository; each path of its `Paths:` exists at `Head:`; and `git diff --stat <Head>..<tag> -- <Paths>` is empty. The security review of the whole is a row of [EXIT v1.0](../EXIT.md#v1.0) too.

Record path, checked by the v1.0 row (the mechanism names of the `record` mode in brackets):

- The write chain, the watermark and the epoch transaction (`chain`).
- Verification: `admit`, the `Admitted` type, the signature fingerprint, the reject reasons (`verification`).
- The dedupe map and "no sighting before its body" (`dedupe`).
- URL rules and the relay identity (`url-identity`).
- Backup and `backup verify` (`backup`); restore, `reconcile` and the identity sequences after a restore (`restore`).

Checked by the v0.7 row, or by the row of a later stage that completes them (the mechanism names of the v0.7 exit row in brackets):

- REQ walk rules, sessions, spot checks and coverage claims (`walk`).
- NIP-77 client and server, the sample proof, transitions (`nip77`).
- Byte permits, the governor, the refusal class (`permits`).
- The alias test (`alias`).
- `scrub`, compaction and the exact `bb.*` views (`views`).
- The job per insert day, its replay rules, the coverage tables (`day-job`).
- `prune`, `keep` and `refetch` (they delete or replace data); import (`delete`).
- Every parser of bytes from a relay or a reader (`parsers`).
- The dial guard (`dial-guard`).
- Access modes, tokens, the signed cookie, trusted proxies, the two reader users, the request budget and the global anonymous cap (`access`).
- Output escaping in the templates (`escaping`).
- Key loading and signing with the identity key and the probe key; the NIP-85 key derivation (`keys`).
- A migration; the release and signing workflow (`release`).

Release: v0.1 onward: each review in the stage that completes its mechanism; the v0.7 check of every mechanism outside the record path; the v1.0 check of the record path.
