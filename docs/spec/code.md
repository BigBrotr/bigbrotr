<a id="code"></a>
# Code, modules and tests

This file specifies how the repository is built: the roles and processes, the crates and their public interfaces, the dependency rules and their machine checks, errors, logs and metrics, the test strategy from a unit test to the load test, the gate and the CI tiers, code size, the dependency policy, and the mechanisms that need an independent review. The flow control and the write chain are in [flow.md](flow.md); the data model in [data.md](data.md); Compose and resources in [deploy.md](deploy.md).

Two lessons shape this file. An earlier Rust design had 268,896 lines, 49.5% of them (133,170 lines) for one durability rule (measured); BigBrotr writes the same function with an at-least-once chain of a few hundred lines and records the code size crate by crate at each release close. An earlier Python collector held Rust objects across the FFI and reached 27 to 54 GB of resident memory (measured); no test had seen it, because no test ran under load with a memory limit. So the test plan has the load test and the crash drill at the top, not only unit tests.

<a id="roles"></a>
## Roles and processes

One binary, `bigbrotr`, has four roles that run as separate processes, plus the one-time `migrate` command and the CLI. The word is "role": the same program in another job; a Compose "service" is the container.

| Role | Does | Writes | ClickHouse user | Release |
|---|---|---|---|---|
| `migrate` | applies the numbered migrations of both engines, then exits 0; refuses a schema newer than it knows | schemas, users, grants | `admin` | v0.1 |
| `collect` | actor per relay, admission, dedupe, writer and chain, scheduler, governor; the only writer of the live record | `events`, `sightings`, `sessions`, `transitions`, `relays`, chain lookup tables (`id_index`, `tags`, `by_time`, `by_author`); PostgreSQL `batch`, `cursor`, `wanted`, `marked_day`, `governor`, `relay_status` | `collect` | v0.1 |
| `census` | discovery, validation, checks, NIP-66 publishing when enabled | its own tables of [census.md#storage](census.md#storage) (`rounds`, `checks`, `docs`, `certs`, `ip_info`, `alias_tests`, `relay_latest`, `relay_health_day`, the `relays`, `hosts` and `relay_state_log` copies; its own 10 s epochs, same writer module); PostgreSQL `relay`, `candidate`, `host`, `endpoint`, `relay_state_log`, `probe_key`, `job`, `outbox` | `census` | v0.4 (registry v0.3) |
| `serve` | HTTP API, web interface; later archive relay and MCP; all on the query core | nothing | `reader` | v0.3 |
| `maintain` | jobs per insert day, compaction, backup, scrub, rebuilds; `keep` from v0.4 | derived tables (SQL inside ClickHouse), files | `admin` | v0.3 |
| CLI | short commands: status, doctor, relay management, reads, backup, import | PostgreSQL registry (`relay add`, `block`); jobs | `reader` for reads; `admin` for restore, scrub, reconcile, import | v0.1 |

Rules:

- One role per process, one process per container. Each role has its own memory limit; a panic in `serve` does not stop collection; `serve` restarts without touching the sockets. All the hot path (actors, admission, dedupe map, writer, chain, scheduler, governor) stays in `collect`, because the dedupe map and the byte permits cannot cross a process boundary without hiding the bottleneck the governor must see.
- The roles never call each other: no RPC, no internal port, no queue. They talk through PostgreSQL rows; the table below names the writers of each.
- One `collect` per database: `collect` takes a PostgreSQL advisory lock at start and exits with code 1 if another process holds it ([collect.md](collect.md)).
- The record of events and sightings has one writer type, `store::Writer`, and it accepts only `Admitted` ([The Admitted type](#admitted)). `collect` owns the live writer. A bulk import runs the same writer in the import job, only when the governor row shows headroom, with fsync off and one sync at the end ([flow.md](flow.md)). The engine permissions enforce the rest: `census` has `INSERT` only on its own tables and the `relays`, `hosts` and `relay_state_log` copies, never on `events`, `sightings`, `sessions` or `transitions`; `reader` has none.
- The governor runs inside `collect` and writes a governor row to PostgreSQL every 10 s. `maintain` and the import read it before each heavy step and treat a row older than 30 s as "no headroom" ([flow.md](flow.md)).
- An internal error ends the process: `panic = "abort"` in the release build. Compose restarts the role, recovery is the designed one ([flow.md](flow.md)), and the alert fires. A process with a dead chain task and a live socket loop is worse than a restart.

| PostgreSQL row or table | Written by | Read by | For |
|---|---|---|---|
| `relay`, `candidate` | `census`; `collect` for a new listed URL and, when census does not run, the dormant rule ([collect.md#backoff](collect.md#backoff)) and candidate validation ([census.md#validation](census.md#validation)); CLI `relay add` (a candidate), `block` | `collect`, every 30 s | which relays exist and their state; a change takes effect without a restart |
| `batch`, `cursor` | `collect`, in the epoch transaction | `collect` at start; status; `reconcile` | live watermark and history progress, never ahead of the data |
| `wanted` | `collect` | `collect`; the governor | ids announced by NIP-77 without a body |
| `governor` | `collect`, every 10 s | `maintain`, import; `serve`, CLI `status` | engine headroom and the stage summary |
| `marked_day` | `collect` (a skipped locator insert, an unclean stop) | `maintain`; `query` (open marks) | insert days to rebuild; a marked day makes a miss answer "index incomplete" |
| `job`, `derived` | CLI, `maintain`, `census` (discovery positions) | `maintain`; `serve` | work to do and the checkpoint of each derived table |
| `outbox`, `outbox_send` | `census` | `census` | signed NIP-66 events that wait for delivery; they survive a restart |
| `relay_status` | `collect`, at the 10 s tick for the relays whose values changed | `serve`, CLI `status` | the per-relay status, also with ClickHouse down ([flow.md#status](flow.md#status)) |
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
| Read-only SQL | works | down |
| Export | works | down; files already written stay readable |
| HTTP API, web | works, data frozen, `as_of` says how old | `503 store-unavailable` with `retry-after`; the status page still works |
| Archive relay, MCP (v0.7) | works | `CLOSED` with `error:`; tool error |
| NIP-66 publishing | independent | rounds wait: nothing is published without saved measurements |
| `/metrics`, `/readyz` | the `collect` ones disappear: alert `RoleDown` | `readyz` false |

Decided in other files and only linked here: Compose shape and profiles, laptop engines, migrations as a one-time service, health checks, overlay profile names ([deploy.md](deploy.md)); epoch length, read indexes in the chain, the delivery guarantee, behaviour with ClickHouse down, SIGTERM drain ([flow.md](flow.md)).

Release: v0.1 (collect, migrate, CLI); v0.3 (serve, maintain); v0.4 (census).

Decides: C-SYS-1, C-SYS-2, C-SYS-3, C-SYS-5, C-SYS-6, C-SYS-14, C-SYS-16, R-06, R-07 (one `collect` per database), R-21. Linked: C-SYS-4, C-SYS-7, C-SYS-8, C-SYS-9, C-SYS-17 ([deploy.md](deploy.md)); C-SYS-10, C-SYS-11, C-SYS-12, C-SYS-13, C-SYS-15 ([flow.md](flow.md)).

<a id="workspace"></a>
## The workspace

One Cargo workspace, one binary, nine crates. Each crate is a compilation unit, a review area and the path of a work lane. Each library crate exports its own group of clap subcommands; the binary joins them, so no file is shared between two lanes.

| Crate | Responsibility | Public interface (sketch) | Lane | From | Lines (estimate) |
|---|---|---|---|---|---|
| `core` | types that cross lanes; strict parse and verification of an event; per-kind policy; byte permits; canonical URLs; signing. No network, no disk, not async. | `Event`, `EventId`, `PubKey`, `Kind`, `RelayId(u32)`, `SessionId(u64)`, `RelayUrl`, `Window`, `Class`; `Received`; `parse`; `verify::{admit, Admitted, Reject}`; `Method`; `Level`, `KindPolicy`; `permit::{Pool, Permit, Credit}`; `url::canonical`; `relay_state`; `sign::Signer`; `Filter` | wire | v0.1 | 1,500 |
| `net` | everything that talks to a relay: dial guard, one actor per relay, message codec, live, REQ walk, NIP-77 client, SOCKS5, AUTH, sending signed events | `dial::Guard`; `actor::{spawn(relay, url, Limits, Pool, Sink) -> Handle, Handle, Report, SessionEnd, Sink}`; `msg::{RelayMsg, ClientMsg}`; `walk::Walk`; `neg::Client`; `neg::ServerSet`; `publish(url, bytes) -> Ack` | wire | v0.1 | 3,500 |
| `store` | ClickHouse and PostgreSQL for the write side: migrations, the writer and the chain, the dedupe map and its fallback read, the governor, `doctor`, `scrub`, `reconcile`; the census writer; the test kit | `Store::connect`; `StoreCmd`; `writer::{Writer, Epoch, Transition, SessionRow, CursorMove}`; `chain::run`; `dedupe::{Map, Seen, KnownId}`; `governor::{run, decide, Signals, State}`; `pg::{collect_lock, relay_id, relays_to_collect, commit_epoch, cursor, wanted, marked_day, job, outbox, governor, relay_status}`; feature `testkit` (`TempDb`) | store | v0.1 | 5,500 |
| `query` | every read: the query core for CLI, API, web, relay and MCP; read paths and budgets; `bigbrotr sql` | `Query::{meta, event, events, count, sightings, coverage, presence, relay, relays, checks, sessions, author, stats, status, config}`; `sql::run(statement, format)` | serve | v0.3 | 1,500 |
| `serve` | the read surfaces: HTTP with OpenAPI, web pages, access modes; later archive relay and MCP | `ServeCmd`; `http`; `web`; `relay`; `mcp` | serve | v0.3 | 2,500, plus web 3,500 |
| `census` | discovery, the alias test (validation step 4), checks, write probe, NIP-66 build and outbox delivery; it calls `net::validate` for steps 1 to 3 | `CensusCmd`; `monitor::Check`; `nip66::build`; `outbox::deliver` | census | v0.4 | 2,500 |
| `jobs` | heavy and periodic work under the governor: jobs per insert day, compaction, backup, restore, import, export, prune, graph | `JobsCmd`; `stats` (SQL files); `import`; `export`; `backup`; `prune`; `graph` | data | v0.3 | 4,000 |
| `replay` | fake relays on real sockets, with hostile modes, for tests and the load test; never in the binary or the image | `bigbrotr-replay` CLI with `loadtest`; `Server::spawn(Config) -> Handle`; `Hostile` | measure | v0.1 | 300 |
| `bigbrotr` | the binary and its library: CLI, reading of `bigbrotr.toml`, the `collect` role that joins net and store, admission stage, scheduler, status | `config::{Config, Derived}`; `collect::run`; `admit`; `scheduler`; `status`; `main.rs` | app | v0.1 | 3,000 |

The sum is about 24,300 lines; without `replay` (never in the binary), the product is about 24,000 lines of Rust without the web templates, with an uncertainty of × 1.5 (estimate).

```text
Cargo.toml, Cargo.lock, rust-toolchain.toml      lock deps
crates/{core,net,store,query,serve,census,jobs,replay,bigbrotr}/
crates/{core,net}/fuzz/                           cargo-fuzz projects, outside the workspace
crates/jobs/sql/                                  job SQL, one file per table and step
migrations/clickhouse/, migrations/postgres/      lock schema; SCHEMA.md generated
deploy/                                           Compose pieces per role; observe profile
config/                                           example bigbrotr.toml, relay lists of the presets
tests/load/, tests/acceptance/                    load test (run), crash drill (crash-drill); owner-held release checks
gates/                                            studies before a freeze (for example gates/density/run)
compose.yaml                                      the development engines of the tests and the gate
docs/                                             spec/, ARCHITECTURE.md, CODEMAP.md, reference/ (generated)
tools/                                            gate, hooks/pre-push, longrun, status, merge-train, promote, next, tick, profile, signs, publish-issues
```

```rust
// crates/bigbrotr/src/main.rs: parse, dispatch, map errors to exit codes
#[derive(clap::Parser)]
enum Cli {
    Collect(CollectArgs),
    #[command(flatten)] Store(bigbrotr_store::StoreCmd),     // migrate, doctor, scrub, reconcile
    #[command(flatten)] Census(bigbrotr_census::CensusCmd),  // v0.4
    #[command(flatten)] Serve(bigbrotr_serve::ServeCmd),     // v0.3
    #[command(flatten)] Jobs(bigbrotr_jobs::JobsCmd),        // maintain, backup, restore, import, export, prune
    Config(ConfigArgs), Status(StatusArgs), Health(HealthArgs), Relay(RelayArgs),
}
```

A new lane touches the binary in one place (its flatten line) and Compose in one line.

Release: v0.1 (core, net, store, replay, bigbrotr); v0.3 (query, serve, jobs); v0.4 (census).

Decides: C-CODE-1, C-CODE-7 (lanes grow with the roles; `jobs` is its own crate from v0.3, so no path moves halfway).

<a id="dependency-rules"></a>
## Dependency rules

Seven rules. The test `crates/bigbrotr/tests/layers.rs` checks each one as the table after the list says; a part that has no check yet says which issue adds it. A rule that only a reviewer checks breaks sooner or later.

1. Edges go only downward: binary → roles → read → I/O → types. A crate may skip layers downward, never go up.
2. `net` and `store` never depend on each other. Only `bigbrotr::collect` joins them. A `net` test needs no database; a `store` test opens no socket.
3. `core` does no I/O and is not async: no tokio, no network, no files. Everything in it is tested with in-memory data and fuzzed.
4. Role crates (`census`, `serve`, `jobs`) do not depend on each other. They meet only through PostgreSQL rows.
5. Only `store::Writer` writes `events` and `sightings` ([Roles and processes](#roles)). The check is also in the engine permissions.
6. `replay` does not use the `net` codec: a bug on both sides of a connection would be invisible.
7. Only `store`, `query` and `jobs` depend on an engine client crate (`clickhouse`, `tokio-postgres`). The other crates use two doors: `Writer::commit(Epoch)` and `Query`. Analytics SQL lives in files under `crates/jobs/sql/`, never inline in Rust. No Rust trait abstracts the engine: one implementation behind a trait costs and proves nothing. An engine change stays inside three crates, the migrations and the `bb.*` views.

| Rule | What the machine checks now | Test |
|---|---|---|
| 1, 2, 4, 6 | every edge between workspace crates is in the hand-written table `ALLOWED`; a crate without a row fails | `crate_edges_point_down` |
| 3 | `core` has no normal dependency on an I/O or async crate (`IO_CRATES`), and no code line under `crates/core/src` names `std::fs`, `std::net`, `std::process`, `tokio::`, `async fn`, `.await` or a socket or file type | `core_does_no_io` |
| 5 | no file under `crates/*/src` or `crates/*/sql`, other than `crates/store/src/writer.rs` or `crates/store/src/writer/`, holds `INSERT INTO events`, `INSERT INTO sightings` (with or without `bigbrotr.`, any spacing or case) or a `.insert(…("events"))` call of the `clickhouse` crate; the engine grants are the second check ([data.md](data.md)) | `only_the_writer_inserts_events_and_sightings` |
| 7, engine part | only `store`, `query` and `jobs` depend on an engine client crate | `only_three_crates_know_the_engines` |
| 3 and 5, the scanners | a temporary tree with clean files passes, and the same tree with a planted `std::fs` in `core`, an `INSERT INTO sightings` in a `.sql` file and a `.insert::<Row>("bigbrotr.events")` call fails with exactly those three findings | `scanners_find_planted_violations` |

Parts with no machine check yet:

- Rule 3, "fuzzed": the issue that adds the first fuzz target adds the check that each public parser of `core` has a target ([Fuzzing](#fuzz)).
- Rule 7, "analytics SQL lives in `crates/jobs/sql/`, never inline": the issue that creates `crates/jobs` (v0.3) adds a test that fails on a SQL `SELECT … GROUP BY` string literal in a `.rs` file of `jobs`.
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

Decides: C-CODE-2, R-06 (the engine check).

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
pub enum Level { Full, Lean, Meta, Skip }    // storage level per kind
pub struct KindPolicy { /* ranges of kinds -> Level, plus the default */ }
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
    pub struct Pool;     // live reserve + history credit, in bytes
    pub struct Permit;   // held from socket read to acknowledged epoch; Drop returns the bytes
    pub struct Credit;   // set by the governor every 10 s
}
```

```rust
// crates/net/src/actor.rs: net knows sockets and Nostr messages, never a database
/// What an actor sends to collect: copies, the NIP-77 lists, and the end of each session.
pub enum Report {
    Copy(Received),
    Need { session: SessionId, ids: Vec<(EventId, u64)> },   // NIP-77: the relay has them, we did not see them there
    Have { session: SessionId, ids: Vec<(EventId, u64)> },   // NIP-77: we saw them there, the relay no longer has them
    SessionEnd(SessionEnd),       // relay, method, access, filter, written window, counts, status (collect.md#sessions)
}
pub type Sink = tokio::sync::mpsc::Sender<Report>;
pub struct Limits { pub live_per_s: u32, pub burst: u32, pub message_max: usize, pub neg_message_max: usize,
                    pub silent_s: u32, pub invalid_max: f32 }
/// One actor per relay: live REQ, then history (NIP-77 or a paged REQ walk) when the scheduler gives it a window.
/// Without a permit it stops reading its socket; TCP slows only that relay.
pub fn spawn(relay: RelayId, url: RelayUrl, limits: Limits, pool: permit::Pool, sink: Sink) -> Handle;
impl Handle {
    pub fn history(&self, w: Window, class: Class, session: SessionId);   // from the scheduler, with credit
    pub fn fetch(&self, ids: Vec<EventId>, session: SessionId);            // body fetch by id, up to 500 per filter
    pub fn stop(&self);                                                     // registry change or clean stop
}
```

```rust
// crates/store/src/writer.rs: the only code that writes events and sightings
pub struct Epoch { /* rows built only through the methods below; constructors private to store */ }
impl Epoch {
    pub fn push(&mut self, a: Admitted, seen: Seen);                         // a body (when new) and its sighting
    pub fn push_announced(&mut self, id: dedupe::KnownId, relay: RelayId, session: SessionId);  // a `neg` sighting
    pub fn push_transition(&mut self, t: Transition);                         // `gone` or `back`, from an `ok` NIP-77 session
    pub fn push_session(&mut self, s: SessionRow);                            // the open row or the final row
    pub fn push_cursor(&mut self, c: CursorMove);                             // history position, `pinned`, wanted rows deleted
}
impl Writer {
    /// relays -> events -> (sightings, transitions, id_index, tags, by_time, by_author in parallel)
    /// -> sessions, each step acknowledged before the next; then the cursors in one PostgreSQL transaction. Err means nothing was acknowledged: the same epoch can be sent again.
    pub async fn commit(&mut self, epoch: Epoch) -> Result<Ack, Error>;
}
pub mod dedupe {
    pub enum Seen { New, Known { sig8: [u8; 8] }, Unsure }   // Unsure: goes to the batched fallback read
    pub struct KnownId(/* private */);                        // only the map builds it: the body is stored or in this epoch
}
```

`push_announced` takes a `KnownId`, which only the dedupe map builds for an id whose body is stored or in an open epoch. So a `neg` sighting without a verified body cannot be written: "no sighting before its body" holds by type, like `Admitted`.

```rust
// crates/bigbrotr/src/collect.rs: the only point where net and store meet
pub async fn run(cfg: &Derived, store: Store) -> Result<(), Error> {
    let _lock = store.collect_lock().await?;                    // pg_try_advisory_lock; exit 1 when taken
    let pool = permit::Pool::new(cfg.collect.live_bytes, cfg.collect.history_bytes);
    let (tx, rx) = mpsc::channel(cfg.collect.queue);            // bounded; the permits bound the bytes
    let actors = scheduler::start(&store, &cfg.collect, cfg.net.limits(), pool.clone(), tx);  // registry every 30 s, windows, credit
    tokio::spawn(store::governor::run(store.clone(), pool.credit()));                       // every 10 s
    let epochs = admit::stage(rx, &cfg.collect.kinds, store.dedupe(), actors);  // filters, verification, dedupe, wanted
    store::chain::run(epochs, store).await                      // epochs of 2 s (a constant), in order
}
```

The byte permit travels with the copy from the socket to the acknowledged epoch. It is the flow-control mechanism, which is why `Permit` is in `core` ([flow.md](flow.md)).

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
/// Size and shape, id recomputed (always, also for copies), then: a kind at `skip` is `Reject::Skipped` (counted as
/// unverified); an id for which `fingerprint` returns the fingerprint of this signature is accepted; any other gets a
/// full Schnorr check. The level of the kind is applied after the checks.
pub fn admit(r: &Received, policy: &KindPolicy, fingerprint: impl Fn(&EventId) -> Option<[u8; 8]>)
    -> Result<Admitted, Reject>;
```

The closure is the dedupe map lookup: `core` stays without I/O, and an id the map does not know, or knows without a fingerprint, gets the full check.

- `Admitted` has no public constructor, no `Default`, no `Deserialize`, and no `From<Event>`.
- `Reject` carries the reason from the closed list of [collect.md#verification](collect.md#verification) (`too_large`, `bad_json`, `duplicate_key`, `missing_field`, `bad_field`, `bad_id`, `bad_sig`), plus `Skipped`, which is counted but is not an error. A rejected message leaves no row, only a counter per relay and reason. `out_of_filter` is decided by the admission stage of `bigbrotr`, which knows the session filter.
- BigBrotr verifies with `sha2` and `secp256k1` directly. It uses no verification cache of any library: a cache in a Nostr library passed forged events (RUSTSEC-2026-0224).
- A differential test compares `admit` with the verification of the `nostr` crate, a dev-dependency only, on generated events and pathological cases (JSON escapes, U+2028, large numbers in `created_at`, empty tags, non-normalized Unicode, kind 65,536 and `created_at` −1 refused). The two must agree on every input.

Release: v0.1.

Decides: R-21, R-20 (the fingerprint path in the type), R-26 (the reject reasons cross the boundary as one enum), C-CODE-3 (configuration as typed structs).

<a id="codemap"></a>
## Where each capability lives

One capability is one module with its name. The table becomes `docs/CODEMAP.md` with the real paths, and a test checks that each path exists.

| Capability | Module | Role | Release |
|---|---|---|---|
| Actors, live, REQ walk, NIP-77 client | `net::{actor, live, walk, neg}`, `bigbrotr::collect` | collect | v0.1 live; v0.2 history; v0.4 NIP-77 on every relay that has it |
| Dial guard | `net::dial` | collect, census | v0.1 |
| Admission: verification, levels | `core::verify`, `core::KindPolicy`, `bigbrotr::admit` | collect | v0.1; levels v0.2 |
| Dedupe map, wanted | `store::{dedupe, pg}` | collect | v0.2 |
| Write chain, epochs, cursors | `store::{writer, chain, pg}` | collect | v0.1 |
| Byte permits, governor, per-relay limits | `core::permit`, `store::governor`, `net::actor` | collect | v0.2 |
| Scheduler: windows, fairness, age bands, audit | `bigbrotr::scheduler` | collect | v0.2; v0.4 |
| migrate, doctor, scrub, reconcile | `store::cmd` | CLI, migrate | v0.1 to v0.2 |
| URL rules, relay registry | `core::url`, `store::pg` | collect, CLI, census | v0.1 canonical form of listed URLs; v0.3 URL rules v1 and registry |
| Relay state and health rule (life cycle thresholds) | `core::relay_state` | census; collect when census is off | v0.1 (collect applies it); v0.4 (census) |
| Read-only SQL (user, views) | `migrations/`, `query::sql` | ClickHouse, CLI | v0.3 |
| Query core, HTTP API, web | `query`, `serve::{http, web}` | serve | v0.3 |
| Jobs per insert day, compaction | `jobs::stats`, `crates/jobs/sql/` | maintain | v0.3 first set; v0.4 second set |
| Import (corpus, JSONL, exports) | `jobs::import` | CLI | v0.3 corpus; v0.4 exports and JSONL |
| Backup, restore | `jobs::backup` | maintain, CLI | v0.3 |
| Status, metrics, alerts | `bigbrotr::status`, `*/metrics.rs`, `deploy/observe/` | all | v0.2; v0.3 observe profile |
| Candidate validation, steps 1 to 3 ([census.md#validation](census.md#validation)) | `net::validate` (the attempt) and `store::pg` (the candidate and registry rows) | collect when census does not run, census, CLI `relay add` | v0.3 |
| Discovery, the alias test, checks, write probe | `census::{discover, alias, monitor, probe}` | census | v0.4 |
| NIP-66 publishing | `core::sign`, `census::{nip66, outbox}` | census | v0.4 |
| Tor | `net::socks` | collect, census | v0.4 |
| Export, prune | `jobs::{export, prune}` | CLI, maintain | v0.4 |
| Archive relay, NIP-50, MCP | `serve::{relay, mcp}`, `net::{msg, neg::ServerSet}`, `query::search` | serve | v0.7 |
| Graph, ranking, NIP-85 | `jobs::graph`, `census::nip85` | maintain, census | v0.8 |

Release: as in the table.

Decides: the codemap section of the earlier code page, remapped to the release train.

<a id="errors"></a>
## Errors

Almost everything that goes wrong comes from outside, and it must never become a crash. Three classes, three behaviours:

| Class | Examples | Behaviour | Where it shows |
|---|---|---|---|
| Caused by the relay | wrong signature, `CLOSED`, timeout, message over the limit, broken JSON | never an `Err` to the caller: a session state, a gap marker, a counter | `bigbrotr relay show`, `bb_bigbrotr_admitted_total{result="bad_sig"}` |
| Engine, transient | network, timeout, too many parts, ClickHouse down | the epoch is not acknowledged; retry with growing wait; the governor lowers the credit; sockets stop reading | alerts `LiveLagHigh`, `InsertRejected` |
| Fatal | unknown key in the TOML, migration fingerprint changed, invariant broken | log, exit with code 1 (2 for usage, configuration or schema); Compose or systemd restarts; the alert fires | `RoleDown`, `doctor` |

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
- `main` maps errors to exit codes: 0 ok, 1 runtime or engine error, 2 usage, configuration or schema, 3 a check found a problem, 4 not found ([cli.md](cli.md)).

Release: v0.1.

Decides: C-CODE-4.

<a id="logs"></a>
## Logs

- JSON lines on stderr; compact text on a terminal. Spans: `epoch{id}`, `session{id, relay, method}`, `job{id}`, `request{id}`.
- No Nostr bytes in logs: no content, no tags, no relay URL, no NIP-11 field, no `NOTICE` or `CLOSED` text. A relay is its `RelayId`; an event is its id prefix only in debug level. The log helpers accept `RelayId`, ids and counts, not strings from relays. Why: the bytes come from strangers; a log line can carry control characters, terminal escapes, secrets or illegal content.
- The test `logs_hold_no_relay_bytes` runs the replay server with marker strings in content, tags, URLs, NIP-11 documents, `NOTICE` and `CLOSED` reasons, captures the logs of `collect` and `census`, and fails if any marker appears ([security.md](security.md#logs)).
- The HTTP request log has method, route template (not the raw path), status, duration, rows read, request id. The client address is logged only at debug level.
- Issues and commits follow the same rule: refer to strangers' data by id or count.

Release: v0.1.

Decides: R-52 (no Nostr bytes in logs, written as a test).

<a id="metrics"></a>
## Metrics

- `prometheus-client` with an explicit registry passed to each crate. No global state; parallel tests do not mix metrics.
- Each crate has its own `metrics.rs` and registers with the prefix `bb_<crate>_`: no central file that two lanes touch. Names end with the unit (`_seconds`, `_bytes`, `_total`, `_ratio`).
- No per-relay label: with 20,000 relays that is 20,000 series per metric. Per-relay facts are in the status rows and in SQL.
- A test regenerates `docs/reference/metrics.md` from the HELP lines and fails if the committed file differs.
- `/metrics`, `/healthz` and `/readyz` listen on a separate port of each role, on the internal network only. The metric list and the alert rules are in [flow.md](flow.md).

```rust
// crates/store/src/metrics.rs
pub struct StoreMetrics { pub chain_seconds: Histogram, pub parts_max: Family<TableLabel, Gauge>,
                          pub governor_credit_ratio: Gauge<f64, AtomicU64>, pub inserts_rejected_total: Counter }
pub fn register(r: &mut Registry) -> StoreMetrics {
    let r = r.sub_registry_with_prefix("bb_store");
    /* one register() per crate; bigbrotr::status and /metrics read the same registry */
}
```

Release: v0.2.

Decides: C-CODE-5.

<a id="migrations"></a>
## SQL and migrations

```text
migrations/
  clickhouse/0001_record.sql   -- the v0.1 tables: events, sightings, sessions, transitions, relays, config_log, id_index, tags
  clickhouse/0002_….sql        -- the next release adds its tables in a new file (by_time, by_author at v0.3); forward only
  postgres/0001_record.sql     -- the v0.1 tables: host, relay, cursor, batch, job, session_id
  postgres/0002_….sql          -- v0.2 adds wanted, governor, relay_status, marked_day; and so on per release
  SCHEMA.md                    -- generated by bigbrotr schema docs; a test checks it is fresh
crates/store/src/migrations.rs -- include_str! of a static list; a test checks the list equals the directory
crates/jobs/sql/*.sql          -- job SQL next to the crate that runs it
```

- The first migration of each engine holds only the v0.1 tables; each later release adds its tables in a new numbered file. A file is never edited after it is merged. COMMENT is the only schema text, and every column names its codec.
- Migrations live at the root, visible to SQL users, under the `schema` lock. The binary embeds them, so an installer needs no source.
- Each file declares `online` or `heavy`; a test checks that an `ALTER` that rewrites data is declared `heavy` ([deploy.md](deploy.md)).
- Tests on the migrations: `list_equals_directory`, `every_column_names_a_codec`, `schema_md_is_fresh`, `rewriting_alter_is_declared_heavy`.
- The `bb.*` views have tests on real engines and on their DuckDB form over an export ([api.md](api.md#sql-views)).
- A rebuild of a table uses a new rebuild number in its insert deduplication tokens: ClickHouse remembers tokens after `TRUNCATE` and `DROP PARTITION` (measured) ([statistics.md](statistics.md)).

Release: v0.1.

Decides: C-CODE-6, R-06 (analytics SQL in files), R-18 (rebuild tokens).

<a id="tests"></a>
## Test strategy

Each level finds a class of errors that the level below cannot see: a unit test does not see a missing fsync; a load test does not see an edge case of the REQ walk.

| Level | Finds | Where | Engines | When | Blocks |
|---|---|---|---|---|---|
| Unit, property | edge cases of pure logic: paging, canonical URLs, levels, shares, guard ranges | `#[cfg(test)]` | none | full gate | the merge |
| Differential | verification that differs from the reference library | `crates/core/tests/differential.rs` | none; `nostr` as reference | full gate | the merge |
| Vectors | a verdict of the verification chain that differs from the held-out list | `crates/core/tests/vectors.rs`, reading `tests/acceptance/data/v0.1-events.jsonl` | none | full gate, and the v0.1 acceptance check | the merge |
| Fuzz | panic, loop or memory growth on hostile bytes | `crates/{core,net}/fuzz` | none | every night, 25 min per target | opens an issue |
| Integration | chain order, idempotency, invariants, migrations, user permissions, views, budgets, access modes | `crates/*/tests/*.rs` | real ClickHouse 26.8 and PostgreSQL 18 | full gate, CI | the merge |
| Replay | actor behaviour with slow, huge, lying relays | `replay::Server::spawn` | real sockets on loopback | full gate, CI | the merge |
| Conformance | surfaces that answer one filter differently | `serve/tests/conformance.rs` | real engines | full gate, from v0.7 | the merge |
| Load test L | a bottleneck hidden by a queue; memory growth; reads that slow the writer | `tests/load/run` (`tools/longrun` job `loadtest`) | the Compose stack | longrun | the release |
| Crash drill | an epoch acknowledged but not on disk | `tests/load/crash-drill` (job `crash`) | stack that loses the page cache | longrun, 20 cycles | the release |
| Engine tests | full-density month; production disks | `gates/density/run` (job `density`); load test rows on the production disks | a test engine | longrun | the release named below |
| Acceptance | the product does not do what the release promises | `tests/acceptance/` | the running stack | release close | the tag |

Rules for every test:

- A test names its property and its independent source of truth. An expected value copied from the code's output repeats the code.
- No sleep and no clock assertion in gate tests. Time is injected (a fake clock in `core`); waits are on events.
- No engine mocks. Tests use the engines of `compose.yaml` (ClickHouse 26.8 and PostgreSQL 18 on 127.0.0.1, reached through `BB_TEST_CLICKHOUSE` and `BB_TEST_POSTGRES`), started once, each test with its own `t_<unix>_<random>` database; the full gate drops those older than 24 h.

<a id="integration"></a>
### Integration with real engines

`store` has a `testkit` feature with `TempDb`: a database in both engines, migrated, with the real users and permissions. Other crates use it as a dev-dependency. An engine error is caused for real, for example by revoking `INSERT` on one table from the writer user.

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

Integration tests with fixed names: `chain_order_events_first`, `epoch_retry_is_idempotent`, `cursor_moves_only_after_ack`, `lean_row_replaced_by_full`, `session_gap_on_failed_epoch`, `known_id_writes_sighting_only`, `unsure_falls_back_to_one_batched_read`, `map_evicts_after_window`, `reader_cannot_write`, `census_cannot_insert_events`, `budget_refuses_before_running`, `count_is_exact_after_replay`.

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

<a id="fuzz"></a>
### Fuzzing

Every parser of outside bytes has a fuzz target. The targets run every night in hosted CI, 25 minutes each. A crash opens an issue with the minimized input, which becomes a unit test. The cargo-fuzz projects are outside the workspace (`crates/<crate>/fuzz`) and build with the nightly toolchain only in that job.

No fuzz target exists yet: the `fuzz` job of `ci.yml` skips when no `fuzz` directory exists, and it keeps no corpus. The issue that adds the first fuzz target (`event_parse`, v0.1) also adds, in the same pull request, the cache of each corpus directory (`crates/<crate>/fuzz/corpus/<target>`) between runs in `ci.yml` (`actions/cache`, key per target and run, restore by prefix), and the check of rule 3 "fuzzed" ([Dependency rules](#dependency-rules)). From that issue on, the corpus is kept between runs.

| Target | Crate | Property | Release |
|---|---|---|---|
| `event_parse` | core | no panic; if `parse` accepts, the canonical serialization recomputes the same id; duplicate keys refused | v0.1 |
| `relay_msg` | net | no panic; no allocation over the message limit | v0.1 |
| `neg_msg` | net | a malformed NIP-77 message closes the session with an error, never a loop | v0.2 |
| `url_canonical` | core | `canonical(canonical(u)) == canonical(u)`; no userinfo accepted; no special address accepted | v0.1 |
| `nip19` | core | no panic; decode then encode gives the input | v0.3 |
| `http_filter` | query | no panic; every accepted query string and POST body becomes a `Filter` inside the limits | v0.3 |
| `cursor` | query | no panic; a forged cursor never changes the filter | v0.3 |
| `nip11_doc` | census | a huge or strange NIP-11 document does not grow memory over the limit | v0.4 |
| `relay_client_msg` | serve | no panic on `REQ`, `COUNT`, `NEG-OPEN`, `AUTH` frames from a client | v0.7 |

Release: v0.1 and as in the table.

Decides: C-CODE-10, R-50 (each parser fuzzed every night).

<a id="replay"></a>
### The replay server and hostile relays

`replay` serves an archive as if it were a network of relays: paged REQ, NIP-77, live at a chosen rate, through real WebSocket sockets on loopback. It runs in process in a test (`Server::spawn`) and as a separate image for the load test (`bigbrotr-replay`). It has its own minimal encoding (about 300 lines), using only `core` types, so a framing bug in `net` becomes a red test.

```rust
// crates/bigbrotr/tests/hostile.rs: hostile relays among 40 normal ones
let net = replay::Server::spawn(replay::Config {
    corpus: fixtures::synthetic(20_000),                // generated, signed events: hosted CI has no corpus
    relays: 40,
    rate: Rate::live(10.0),
    hostile: vec![ Hostile::Flood { months: 242, per_s: 5_000 }, Hostile::Huge { bytes: 64 << 20 },
                   Hostile::BadSigs { per_s: 10_000 }, Hostile::ForgedCopy, Hostile::Slow { bytes_per_s: 1 },
                   Hostile::SameSecond { events: 600 }, Hostile::Advertise { ids: 1_000_000, serve: false },
                   Hostile::Malformed, Hostile::NoPong, Hostile::CatchAll { paths: 50 } ],
}).await;
```

| Hostile relay | What it does | Expected behaviour | Release |
|---|---|---|---|
| `Flood` | 242 months of history at 5,000 events/s | per-relay limit (live 500/s, burst 5,000) and history credit: it does not starve the others; cold parts bounded per epoch | v0.2 |
| `Huge` | one 64 MiB message | over 512 KiB (2 MiB in NIP-77): request closed, gap marker, reconnect; memory does not rise | v0.2 |
| `BadSigs` | 10,000 wrong signatures per second | above 1% invalid: disconnect, wait from 15 min; a counter, never a sighting | v0.2 |
| `ForgedCopy` | serves a known id with a different, invalid signature | the fingerprint differs, the full check fails, no sighting | v0.2 |
| `Slow` | 1 byte per second | 30 s of silence inside a request: gap marker; the permit returns to the pool | v0.2 |
| `SameSecond` | 600 events with one `created_at` | a full page inside one second: saturated gap, then split by kind | v0.2 |
| `AdvertisePopular` | announces popular ids it does not hold | the random sample of announced ids is not served: `violation`, no `neg` sighting for them | v0.2 |
| `Advertise` | announces 1 M ids by NIP-77 and serves none | the 20 random announced ids are not served: session marked `violation`; at 1 M wanted it loses its NIP-77 credit; the session never ends `ok` | v0.2 |
| `Malformed` | duplicate keys, missing fields, wrong types, unknown extra keys | each case rejected with its reason and counted; an extra key is dropped and counted | v0.2 |
| `NoPong` | stops answering pings on a live socket | two missed answers close it; coverage stops at the last answer | v0.2 |
| `CatchAll` | answers on any path of one host with the same events | the alias test makes the paths aliases; per-host cap on candidates | v0.4 |
| `Rebind` | a host name that resolves to a public, then a private address (answers from the fixed table resolver of the guard tests, [census.md#dial-guard](census.md#dial-guard)); a NIP-11 redirect to a private address (served by replay) | the guard connects only to the pinned public address; the redirect is refused ([security.md](security.md#dial-guard)) | v0.1 guard, v0.4 NIP-11 |

The gate and hosted CI run a small version (a few seconds) on generated, signed events (`fixtures::synthetic`), because hosted CI has no copy of the Python corpus. Corpus months (`fixtures::month`) are used only by the load test and the `tools/longrun` jobs on the development VM. The numbers are measured in load test row 5.

The dial guard blocks loopback and private addresses, so a test binary reaches the replay server only when built with the Cargo feature `test-dial`. The feature lets the guard allow loopback and the Compose test network, nothing else. It is never in a release build, and it changes nothing else: a `test-dial` build differs from a release build only in the allow list of the guard. Every test that talks to the replay server uses it, the load test included. The release build job of hosted CI builds without it and checks that the release binary refuses a host name that resolves to 127.0.0.1 with `blocked-address` (a literal loopback URL is already refused by URL rule R10 before any dial; details in [collect.md](collect.md#dial-guard)). The full gate builds no release binary, so it cannot run this check.

Release: v0.1 server (paged REQ and live); v0.2 NIP-77 serving (with the `negentropy` crate, for set reconciliation only); hostile modes as in the table.

Decides: C-CODE-11, R-20, R-22, R-23, R-24, R-26, R-30 (test modes).

<a id="load-test"></a>
### Load test L

The load test answers one question: does a queue between two stages hide a bottleneck? Its setup, units and the seven rows with their pass values are in [flow.md](flow.md) (load test section): real sockets, real engines, the binary built with `test-dial`, the replay server serving the Python corpus as relays, `memory = "24GB"`, `connections = 3000`, steps at 1, 10, 50 and 100 × live, memory judged on cgroup `memory.current` and `oom_kill = 0`. This section holds the harness and the tests that sit next to the seven rows.

Harness: `cargo run --release -p bigbrotr-replay -- loadtest --compose <file> --corpus <dir> --steps 1,10,50,100` against a Compose stack; `tests/load/run` is the `tools/longrun` entry that runs it on the development host and prints `rows_passed <n>`, and `tests/load/crash-drill --cycles 20` prints `acked_epochs_checked <n>`; `--quick` runs a 10-minute profile on a synthetic corpus generated on the spot. The report goes to `target/loadtest/<time>/report.md` with `metrics.parquet`. The product binary has no test code. The copy rates of the rows (23.08 and 35 copies per event) are upper bounds: with aliases merged the corpus has 9.69 sightings per event (measured).

Tests next to the seven rows, with pass values written before measuring:

| Test | Condition | Pass value | Release |
|---|---|---|---|
| Scale | 5,000 registered relays and 2,500 live sockets on the replay server, `connections = 3000`, 1 × live | as row 1 at 1 ×; collector memory under its share and flat over the last 10 min (≤ 1.1 × the first); `oom_kill` 0; per-address start rate respected | v0.3 |
| Read load | writer at 300 k sightings/s and 20 k events/s; 128 clients of point reads through `serve`; 32 clients of heavy SQL scans as `reader` | the writer keeps its rate (chain p50 under the 2 s epoch); point reads p99 ≤ 200 ms, relays of an event ≤ 500 ms; the heavy scans do not lower the writer rate (the 16-query limit and the CPU share hold) | v0.3 |
| Public load | `public` mode: anonymous reads from 1,000 client addresses at the per-address limits, writer at 10 × live | live p95 ≤ 5 s; 0 read pauses; every over-budget request refused with 422, 429 or 503, none slower than its budget | v0.4 |
| Full-density month | one month at 10 G sightings written and read on the engines (the density study); Parquet export and import of that month in several orders (the Parquet round-trip study, on the month the density study wrote) | chain under 50% of the epoch at 1 × live; compaction of the month fits in free disk; the reads of [api.md](api.md#read-paths) within 2 × the corpus values | study before the v0.2 freeze (`gates/density/run`, `tools/longrun` job `density`); repeated in the v0.3 scale test (R-25) |
| Production disks | rows 1 to 4 and the disk stall test of the engine probe on the production disks | the pass values of the rows | v0.3 |

Reference measurements on the development disk: at 300 k sightings/s and 20 k events/s the chain took 0.59 s at p50 and 1.03 s at p95 (measured); point reads kept the writer at full rate up to 128 clients (measured); one large burst of writes stalled the host disk for 8 minutes (measured).

Each release that changes the write path or adds a background job passes row 3 again with that job active. A red row does not block work in progress: it opens a `correctness` issue that goes ahead of the others, and it blocks the release tag.

```text
$ cat target/loadtest/2027-02-02T0210Z/report.md      # the report of the last tools/longrun job loadtest
load test L · bigbrotr dev-4e1a9c2 · memory = "24GB" · connections = 3000 · replay 5,000 relays · 2027-02-02 02:10Z
test   check                                          pass value   measured
row 1  10× live: live p95                             ≤ 5 s        2.6 s     ✓
row 4  clickhouse stopped 60 s: resume                < 30 s       11 s      ✓
scale  2,500 live sockets: collector memory last/first ≤ 1.1       1.03      ✓
read   128 point readers: writer chain p50            < 2 s        1.15 s    ✓
oom_kill 0 · first saturated stage: store (chain 61 % of the epoch at 100×)
```

Release: v0.2 (rows 1 to 7); v0.3 (scale, read load, production disks); v0.4 (public load).

Decides: R-25, R-27 (read load), C-OUT-4 (public load), C-FLO-15 and C-FLO-16 (linked to [flow.md](flow.md)).

<a id="crash-drill"></a>
### The crash drill

The chain promises that an acknowledged epoch is on disk. `kill -9` does not prove it, because the page cache survives the process. The drill mounts the ClickHouse data on LazyFS, which drops unsynced writes, and runs 20 cycles at 10 × live. The writer logs epoch ids and row counts outside the store. After each cycle every acknowledged epoch is present and `doctor` shows 0 in every invariant. The column "lost unsynced" proves that the drill really threw data away. Fallback if LazyFS cannot run on the test machine: a hard power-off of a scratch VM.

```text
crash drill · bigbrotr dev-91c07ab · 20 cycles at 10× live · lazyfs on /var/lib/clickhouse
cycle  load      acked epochs  lost unsynced  present after restart  invariants
1      3 min 12  96            2.1 MB         96 / 96 ✓              0 ✓
…
✓ 20 of 20 cycles · 2,914 acknowledged epochs · 0 lost · 0 invariant violations
```

Release: v0.2 (exit criterion).

Decides: C-CODE-12.

<a id="acceptance"></a>
### Acceptance checks

Each exit criterion of a release that is a command has a script `tests/acceptance/vX.Y-<name>.sh`. A script reads only the `--json` outputs of the product on the running stack, or, for a criterion about the build, the outputs of `gh` and `cargo test` (`v0.1-ci.sh`, `v0.1-verify.sh`). `tests/acceptance/run` runs every script in name order and exits 1 if one fails; the gate does not run it. The owner writes them; the path is protected, so nobody makes a release green by changing the check. The same script is the simplest proof that a new install works.

A long run (65 minutes, 72 hours, 7 days) is an exit criterion like any other. A release gets its tag only after its long runs pass on the code of the tag. If a long run fails, the fix merges and the run starts again from zero; a code change to the path under test during the run also restarts it.

```sh
#!/bin/sh
# v0.1 exit: 65 minutes of collect on the 20 relays of config/tracer-relays.txt leave a record that breaks no write rule.
set -eu
BB=${BB:-docker compose exec -T collect bigbrotr}
want="bigbrotr $(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
test "$($BB --version)" = "$want"
test "$(grep -c '^wss\?://' config/tracer-relays.txt)" -eq 20
$BB doctor --json | jq -e '
  .format == "bigbrotr.doctor/1" and .data.events > 0 and .data.sightings >= .data.events
  and .data.relays_with_sightings >= 10 and .data.span_s >= 3600
  and (.invariants | has("sightings_without_event") and has("events_without_sighting"))
  and ([.invariants[]] | add) == 0
' > /dev/null
```

This is `tests/acceptance/v0.1-collect.sh`; the field names are those of the `bigbrotr.doctor/1` document ([cli.md#doctor](cli.md#doctor)).

Release: v0.1.

Decides: the release close rule (held-out scripts; a failed long run restarts from zero).

<a id="mutants"></a>
### Mutation tests

No coverage threshold. `cargo mutants` runs daily on the critical crates changed since its last good result (`--in-diff`, `-j 2`, `--timeout 300`). A whole release would take 10 to 30 h (estimate), so only the diff runs. Each surviving mutant becomes an issue with the test to write, not a percentage to raise.

```text
$ cargo mutants -p bigbrotr-store --in-diff last-ok.diff -j 2 --timeout 300
MISSED crates/store/src/chain.rs:88:23: replace < with <= in Chain::ready_to_ack
MISSED crates/store/src/governor.rs:141:12: replace Credit::halve with ()
214 mutants tested in 41m 12s: 2 missed, 195 caught, 17 unviable
```

Critical crates for mutants: `core`, `net`, `store`; `query` from v0.3, when it joins the workspace.

Release: v0.2.

Decides: C-CODE-15, C-CODE-9 (real engines).

<a id="ci"></a>
## The gate and the CI tiers

Each check runs once per commit, in the cheapest place that can run it. Checks over 10 minutes block no merge: they run apart and open an issue when they fail.

| Tier | Runs | Where | Time | If it fails |
|---|---|---|---|---|
| T0 fast gate | `tools/gate fast` on the working tree: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; no tracked absolute home path; the design site check (`design/system/build.py --check`) | developer machine, pre-push hook `tools/hooks/pre-push` | < 1 min, warm cache | the push does not start |
| T1 full gate | `tools/gate full [commit]` in a clean checkout: T0; the engines of `compose.yaml` up and at their pinned versions (ClickHouse 26.8, PostgreSQL 18); test databases older than 24 h dropped; `cargo test --workspace --locked` (unit, property, differential, vectors, integration, small replay, layers, freshness of generated files: `openapi.json`, `SCHEMA.md`, `metrics.md`, `CODEMAP.md`); `tools/profile --check --offline`; the self-test of every tool; no release build. Pinned to cores 0-15, at most 16 GB of address space, six gates at a time | development machine; writes the commit status `gate/full` | target < 10 min (estimate) | the PR does not merge |
| T2 hosted CI | `ci.yml`: `tools/gate full --no-status` on a clean runner, the engines from `compose.yaml`, a cold build with a dependency cache keyed on `Cargo.lock`; the only release build (artefact `bigbrotr-linux-amd64`) and image `dev-<sha>`; `cargo audit` | GitHub Actions, each push to `dev`; never on a pull request | < 10 min (v0.1 criterion, `tests/acceptance/v0.1-ci.sh`) | one issue `ci/<job> failed`; `main` does not advance |
| T3 nightly | fuzz targets; the T2 jobs again only when the head of `dev` has no green push run | GitHub Actions | 25 min per target | an issue with the minimized input |
| T4 daily | `cargo mutants` on the changed critical crates (`tools/longrun` job `mutants`) | longrun | the diff only | an issue per surviving mutant |
| T5 longrun | load test L, crash drill, engine tests, measurements (`tools/longrun` jobs `loadtest`, `crash`, `density`) | development machine, cores 16-27 | hours | an issue `longrun/<job> failed`; a `correctness` issue; blocks the tag |
| T6 acceptance | `tests/acceptance/run` | the release stack | minutes, plus the collection hour | no tag |

- Only T1 blocks a merge (the required status `gate/full`); T0 stops a push early. `main` advances only through `tools/promote`, to a commit whose T2 run is green.
- Every branch, and every pull request from a fork, is gated by `tools/gate full <commit>` on the development machine. Hosted CI runs the same script with the same engine versions and the same `compose.yaml`; it never runs on a pull request.
- A flaky test goes into quarantine with an issue, never into a retry loop.
- A longrun job is due only when the path it needs is in `dev` and one of its paths changed since its last result. No agent waits for a long check: the result comes later, as an issue or a green row in `tools/status`.

Release: v0.1.

Decides: C-CODE-13, C-CODE-14.

<a id="quality"></a>
## Code quality rules

| Rule | Check | Why |
|---|---|---|
| No `unsafe` | `unsafe_code = "forbid"` | cryptography is in `secp256k1` and `sha2`; nothing else needs it |
| No warnings | clippy `-D warnings` in T0 | a warning ignored today is a bug tomorrow |
| One way for each result | review; the simplify sweep at each close | two ways drift apart |
| No dead code, no useless option, no layer with one user | clippy; `cargo udeps` in the periodic sweep | each option is one more state to test |
| A comment says why, never what | review | the code says what |
| No Nostr bytes in logs, issues, commits | log helpers take ids; the log test | the bytes come from strangers |
| Exact dependency versions, one list | `[workspace.dependencies]` with `=x.y.z`; `cargo audit` | see [Dependency policy](#dependencies) |
| Code size recorded | lines per crate at each close against the estimate | see [Code size](#code-size) |
| PR size | one complete mechanism in one lane per PR, no line limit; a fresh reviewer reads every PR ([DECISIONS.md](../../DECISIONS.md)) | a mechanism split over PRs is reviewed in pieces that each look right |

```toml
# Cargo.toml
[workspace]
resolver = "3"
# the list at v0.4; v0.1 has core, net, store, replay, bigbrotr; query, serve, jobs join at v0.3, census at v0.4
members = ["crates/core", "crates/net", "crates/store", "crates/query", "crates/census",
           "crates/serve", "crates/jobs", "crates/replay", "crates/bigbrotr"]
exclude = ["crates/core/fuzz", "crates/net/fuzz"]

[workspace.package]
edition = "2024"
rust-version = "1.100"      # equals rust-toolchain.toml; raised only by the dependency sweep
license = "MIT"
publish = false

[workspace.lints.rust]
unsafe_code = "forbid"
unused_must_use = "deny"
unreachable_pub = "warn"    # the public surface is the table in docs/spec/code.md, nothing more

[workspace.lints.clippy]
unwrap_used = "deny"        # allowed in tests by clippy.toml
expect_used = "deny"
panic = "deny"              # a relay byte must never reach a panic; fatal errors return Err to main
dbg_macro = "deny"
todo = "deny"
print_stdout = "deny"       # the CLI writes through one Output type (allowed in crates/bigbrotr/src/cli)
as_conversions = "deny"     # u64 session ids, u32 relay ids, u64 times: TryFrom, never a silent cut
await_holding_lock = "deny"
large_futures = "warn"

[profile.release]
codegen-units = 1
lto = "thin"
panic = "abort"
```

```toml
# clippy.toml
allow-unwrap-in-tests = true
allow-expect-in-tests = true
allow-panic-in-tests = true
```

- MSRV is the pinned toolchain (1.100.1, edition 2024), also written in `rust-version`. It rises only in the periodic dependency sweep, in its own commit. One compiler to test. Those who build with a distribution's Rust install rustup.
- Lints: the default set with `-D warnings` plus the restrictive lints above, each tied to a product risk. Not `clippy::pedantic`.

Release: v0.1.

Decides: C-CODE-8, C-CODE-16, C-CODE-17.

<a id="dependencies"></a>
## Dependency policy

Each dependency is other people's code in the hot path, and a shared lockfile is the first collision point between parallel branches.

- Exact versions (`=x.y.z`) in one `[workspace.dependencies]` list. A new dependency needs a row in `DECISIONS.md` and the `deps` lock. Updates happen in the periodic sweep, or at once in a dedicated issue for a security advisory.
- The set for v0.1 and v0.2: `tokio`, `tokio-tungstenite` (rustls), `rustls`, `webpki-roots` (the trust roots, compiled in: the static musl binary has no dependable system store, and every host gets the same result, [collect.md#dial-guard](collect.md#dial-guard)), `idna` (URL rule R4: an IDN host becomes punycode by UTS #46, which the standard library does not do, [census.md#url-rules](census.md#url-rules)), `socket2`, `hickory-resolver`, `serde`, `serde_json`, `sha2`, `secp256k1` (schnorr), `negentropy`, `clickhouse`, `tokio-postgres`, `toml`, `clap` (derive), `tracing`, `tracing-subscriber`, `bytes`, `hex`, `rand`, `blake3`, `prometheus-client` (v0.2), `schemars` (the JSON Schema of each `--json` document, generated from its Rust type, [cli.md#json-contract](cli.md#json-contract)). Dev: `proptest`, `nostr` (no default features; reference of the differential test only). No `nostr-sdk`: its 0.45.7 relay pool delivers through broadcast rings that drop messages under load, which is why the actor is BigBrotr's own.
- Additions planned with their release, each with its `DECISIONS.md` row when the release plan opens: an HTTP server stack and `askama`, `utoipa` (v0.3); a SOCKS5 client and an MMDB reader (v0.4); `rmcp` (v0.7).
- No `thiserror`, no `anyhow`, no metrics facade, no ORM.
- `cargo audit` runs in T2 on every push. An advisory opens an issue at once. Two advisories (RUSTSEC-2026-0224, RUSTSEC-2026-0232) were verification caches in Nostr crates.
- From v0.5 each release ships an SBOM of the dependencies and a signed build attestation ([deploy.md](deploy.md#signed-releases)).

Release: v0.1.

Decides: C-CODE-18, R-21 (no library verification cache), R-55 (SBOM).

<a id="code-size"></a>
## Code size

Code size is a record. At each release close the closing comment gives the product Rust lines per crate (tests and generated files excluded) against the estimate of [The workspace](#workspace). A crate above 1.5 × its estimate becomes a simplification target with a written reason. The total estimate is about 24,000 lines of product Rust up to v0.8, `replay` and web templates excluded, × 1.5 uncertainty (estimate). The first real measurement is the v0.1 close.

Release: v0.1 onward.

Decides: the code size record (lesson of an earlier Rust design).

<a id="lanes"></a>
## Lanes

A lane is a set of paths. Lanes do not share files, and one agent at a time works in a lane. A shared interface has one owner lane. Files outside every lane change only under a lock. The process around lanes is in `AGENTS.md` and `docs/LOOP.md`.

| Lane | Paths | Owns | From |
|---|---|---|---|
| gates | `gates/` | studies and their results | v0.1 |
| measure | `crates/replay/`, `tests/load/` | replay server, load test report | v0.1 |
| wire | `crates/core/`, `crates/net/` | the event, `Admitted`, the permits, the dial guard | v0.1 |
| store | `crates/store/`, `migrations/`, `deploy/clickhouse/` | the schema, the writer, the database commands | v0.1 |
| app | `crates/bigbrotr/`, `config/`, `compose.yaml`, `Dockerfile`, `deploy/collect.yaml`, `deploy/observe/` | the CLI, the configuration file | v0.1 |
| serve | `crates/query/`, `crates/serve/`, `deploy/serve.yaml` | the API, `openapi.json`, the web interface | v0.3 |
| data | `crates/jobs/`, `deploy/maintain.yaml` | job SQL, export and import formats | v0.3 |
| census | `crates/census/`, `deploy/census.yaml` | checks, NIP-66 format | v0.4 |

| Lock | Paths | Why |
|---|---|---|
| plan | `ROADMAP.md`, `DECISIONS.md`, `docs/ARCHITECTURE.md`, `docs/spec/`, `AGENTS.md` | the plan changes with a decision row |
| deps | `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` | the lockfile is the classic collision point |
| ci | `.github/workflows/` | decides what green means |
| docs | `README.md`, `docs/reference/`, `docs/LOOP.md` | generated references stay with the lane that makes them |
| schema | `migrations/clickhouse/` | after the v0.2 freeze: keys, partitions, types |

Release: v0.1; serve and data v0.3; census v0.4.

Decides: C-CODE-7.

<a id="critical"></a>
## Mechanisms that need an independent review

A PR that touches one of these gets the `critical` label in any lane, and a reviewer who did not write the code reviews it. Before v0.5 each mechanism also gets one review against this specification by a reviewer who did not build it.

- The write chain, the watermark and the epoch transaction.
- Verification: `admit`, the `Admitted` type, the signature fingerprint, the reject reasons.
- The dedupe map and "no sighting before its body".
- URL rules, the relay identity and the alias test.
- `reconcile` and the identity sequences after a restore.
- REQ walk rules, sessions and coverage claims.
- NIP-77 client and server, the sample proof, transitions.
- Byte permits and the governor.
- `scrub`, compaction and the exact `bb.*` views.
- The job per insert day and its replay rules.
- `prune` and `keep` (they delete data); backup and restore; import.
- Every parser of bytes from a relay or a reader.
- The dial guard.
- Access modes, tokens, trusted proxies, the cookie, the request budget.
- Output escaping in the templates.
- Key loading and signing (publish key, probe key, AUTH key).
- A migration; the release and signing workflow.

Release: v0.1 onward; the full review pass before v0.5.

Decides: the "critical areas" section of the earlier code page, R-50 to R-56 (security mechanisms on the list).
