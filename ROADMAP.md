# Roadmap

The whole product as an ordered train: every goal has a row or a trigger. Mechanisms: `docs/spec/`. Exit tables: [docs/EXIT.md](docs/EXIT.md), run by `tests/acceptance/run vX.Y`.

## Product

Not in the product: running a public data service, dataset publishing (Zenodo, Hugging Face, DOI), privacy or legal frameworks, removal policies, the owner's infrastructure. The next tags: `0.10.0`, when the last feature has merged and the gate is green, and `1.0.0`, after the harden phase; none between, and no patch release, except from v1.0 for a serious security or data-loss defect (DECISIONS.md).

## Release train

v0.1 to v0.10 are build stages that keep no data; v1.0 "validate" is the first release that keeps data. The logical model and the physical layout are settled at the tag `0.10.0`, when the last feature has merged; both freeze at `1.0.0`. Until that tag a schema change needs no migration path (an earlier database is rebuilt). Until it each engine has one schema file, edited in place (#1005); from it on, a schema change is a migration that keeps data.

| Release | A user can | Exit, short |
|---|---|---|
| v0.1 tracer | run `collect` on 20 relays for an hour and get a verified record that an independent oracle confirms | [table](docs/EXIT.md#v0.1): record, oracle, scrub, vectors, CI |
| v0.2 engine | collect live and history (paged REQ, NIP-77) from 200 relays under flow control | [table](docs/EXIT.md#v0.2): load test, crash drill, 65 min run with the history and NIP-77 oracles |
| v0.3 keep | install with Compose on amd64, answer four questions, collect from every relay of the registry and store the data: backup and restore, alerts, `status`, `bigbrotr sql`, `event`, `relay show` | [table](docs/EXIT.md#v0.3): 65 min run; install, upgrade, restore on a data set of minutes |
| v0.4 read | read with the query core (`author`, `coverage`, `stats`, `query`), the first statistics, current state; `export` and `import`; `keep` by duration or size | [table](docs/EXIT.md#v0.4): migrations apply to an empty database; a v0.3 database is refused with the rebuild message; export then import gives equal rows; each statistics table equals its reference query |
| v0.5 observatory | run the full census, publish NIP-66, reach Tor relays, AUTH with `[identity]`, the audit and the removals by cause, `refetch`, `prune` by kind, author, id and provenance, a monitor-only install | [table](docs/EXIT.md#v0.5): a v0.4 database is refused with the rebuild message; the audit on replay relays; a local outage publishes nothing |
| v0.6 surfaces | read through the HTTP API, OpenAPI and the web pages; publish an instance in public mode; run on arm64 | [table](docs/EXIT.md#v0.6): a v0.5 database is refused with the rebuild message; public load test; API equals CLI on every resource |
| v0.7 stable | rely on `--json`, API and configuration formats (frozen at v1.0); verify release attestations and the SBOM | [table](docs/EXIT.md#v0.7): a v0.6 database is refused with the rebuild message; every remaining critical mechanism reviewed; every threat has its test |
| v0.8 analytics | read arrival spread, answers to id checks, deletion compliance, events no audited holder has, author-selective absence | [table](docs/EXIT.md#v0.8): each table equals its reference query on a fixture |
| v0.9 protocols | sync from an archive relay (NIP-77 server), search with NIP-50 | [table](docs/EXIT.md#v0.9): relay equals HTTP on 1,000 filters; strfry syncs from the archive relay |
| v0.10 graph | follow history, counts per key, relay reach, zap amounts, ranking, NIP-85 | [table](docs/EXIT.md#v0.10): rank equals a reference at a past cut; NIP-85 served equals pushed; one schema file |
| v1.0 validate | install for real use and keep the data; upgrade from the release before | [table](docs/EXIT.md#v1.0): every long proof; both freezes |

## How the work is ordered

- Dependencies only; no date anywhere. An issue is ready when its `Depends on:` issues are closed. Two phases (`phase` of `tools/project.json`; `DECISIONS.md`, "Build first, harden after").
- **Build**: every feature of every stage up to v0.10 starts when it is ready and its lanes and locks are free, the earlier stage first, then `critical`. A feature is done when it works in normal use and its main tests pass. The milestones v0.2 to v0.10 hold only build work; the owner closes one when it has no open issue: no close pass, no exit exam, no tag.
- **Harden** (the milestone v1.0), after the last feature: the reviews per lane, the long proofs, the extreme cases, the format freezes, every exit table, then the one close: the run reports, the owner tags. Every parked issue is there, not started in the build phase: one "Hardening v1.0: <lane>" per lane, "Close v1.0", the `Run:` and `Study:` issues, the label `harden`. Then the order of starts is `DECISIONS.md`, "Plan ahead".
- The planner writes the issues of each decided stage; the coordinator publishes them.
- The soak: staging runs the newest green `dev` build; the sweeper opens one `correctness` issue per defect. It gates nothing.
- A longer proof is a v1.0 row, run in the harden phase ([early proofs](docs/EXIT.md#early-proofs)).

## Later, each with its trigger

| Row | Trigger |
|---|---|
| Own MCP tools (until then: the official ClickHouse MCP server with the reader user) | a user needs a tool that SQL cannot give |
| Roles under systemd with external engines (the static binary stays, as the CLI) | a user cannot run Compose |
| Serve or the engines on a second host | one host is measured too small for serve beside collect |
| Opt-out by `robots.txt`; AUTH keys derived per relay | a relay operator asks |
| NIP-66 as a project-signed profile article | the NIP-66 author agrees on the form |
| DVM read gateway; LNURL lookups; multi-letter tags, client usage; author filter | a user asks |
| PoW write probes | PoW-for-write relays become a measurable share of the census |
| Loss estimate on paged relays from `missing_known` | the first months of v0.8 data |
| Rank history; other edge kinds; a graph page; NIP-85 kinds 30383 to 30385, per-user keys, zap tags | a user asks |
| I2P, Lokinet | a measurable relay population on them (today 0 in the NIP-66 feed) |
| Read replica; ClickHouse object storage disk | an installation outgrows one host or one disk |
| Bitmaps of sightings | a direct count over sightings is measured too slow |
| NIP-46 remote signing | a publisher of NIP-66 or NIP-85 will not keep the key on the host |
| The recipe "two points of view" (two export folders in DuckDB: relays, health, events and absences over the relay-months that both cover) | a user imports the export of a second installation |
| NIP-45 HyperLogLog in the `COUNT` answers of the archive relay | a client developer asks to merge counts across relays |
| Stand-alone dashboard; client libraries; Helm chart; Grafana dashboards; packages; crates.io | a user asks, or a maintainer offers |

## Studies

Each study is a `Study:` issue of v1.0, with no lane, run by the planner in the harden phase, in [that order](#how-the-work-is-ordered) (a long measurement: `tools/longrun` or staging); a result that changes a decision is a plan PR.

| Study | Question | Informs |
|---|---|---|
| Full-density month | 10 G sightings in a month: write rate, merges, reads; one `OPTIMIZE` (time, peak free space); lookups at 1 to 100 parts | partitions, compaction |
| Write path at p95 1 s | chain p95 at most 1 s at 300,000 sightings/s | fsync policy |
| Multi-month | 6 full months, then one history sync into all 6 | partitions |
| Live `first_seen` in ms | the cost per sighting at every relay (19 relays: +1.53 B) | codecs |
| Sessions bytes per day | `sessions` bytes per day on the soak (estimate 15 B per event) | codecs |

Also: reader CPU limits; for v0.5, on live relays: transitions per sighting on 20 relays for 14 days.

## Lanes

| Lane | Paths | Owns the interface | Critical | From |
|---|---|---|---|---|
| gates | `gates/` | studies and their results; the project tools `gates/seeds/`, `gates/corpus/` | no | v0.1 |
| measure | `crates/replay/`, `tests/load/` | replay server, load test report | no | v0.1 |
| core | `crates/core/` | the event, `Admitted`, URL rules, permits, the documents | yes | v0.1 |
| net | `crates/net/` | dial guard, actor, codec, REQ walk, NIP-77 client and server set | yes | v0.1 |
| store | `crates/store/` | the writer and chain, dedupe, governor, lookups, `sql`, the relay map, the census writer, `StoreCmd`, the test kit | yes | v0.1 |
| store-schema | `migrations/`, `deploy/clickhouse/`, `crates/store/src/migrations/`, `crates/store/src/pg/rows/`, `crates/store/tests/schema/`, `crates/store/tests/migrate.rs` | the migrations (tables, users, `bb.*` views), the ledger and `migrate`, the settled-DDL tests, `SCHEMA.md`, the coordination row functions | yes | v0.1 |
| store-ops | `crates/store/src/ops/`, `crates/store/tests/ops/`, `crates/store/schemas/doctor-1.json`, `crates/store/schemas/scrub-1.json`, `crates/store/schemas/backup-1.json`, `crates/store/schemas/backup.run-1.json`, `crates/store/schemas/backup.list-1.json`, `crates/store/schemas/restore-1.json` | backup and its manifest, `backup verify`, restore, compaction, prune, the repair, `doctor`, `scrub` (`OpsCmd`) | yes | v0.1 |
| app | `crates/bigbrotr/` | the CLI, the configuration file, `init`, render, status, alerts, `maintain`, keys | no | v0.1 |
| deploy | `crates/bigbrotr/src/deploy/`, `crates/bigbrotr/tests/deploy/`, `config/`, `compose.yaml`, `Dockerfile`, `deploy/collect.yaml`, `deploy/maintain.yaml`, `deploy/observe/`, `deploy/proxy/`, `deploy/staging/`, `tests/upgrade/` | Compose, the image, `config env`, the shipped lists (`config/`), staging | no | v0.1 |
| collect | `crates/bigbrotr/src/collect/`, `crates/bigbrotr/tests/collect.rs`, `crates/bigbrotr/tests/collect/` | the scheduler, admission, the collect wiring | yes | v0.1 |
| census | `crates/census/`, `deploy/census.yaml` | relay state, checks, NIP-66 format | no | v0.3 |
| data | `crates/jobs/` | job SQL, the day job, rebuilds, the graph job | yes | v0.4 |
| data-io | `crates/jobs/src/io/`, `crates/jobs/tests/io/` | export and import formats, `export`, `import`, `keep`, `refetch` (`IoCmd`) | yes | v0.4 |
| serve | `crates/query/`, `crates/serve/`, `deploy/serve.yaml` | the query core; the API, `openapi.json`, access, the archive relay | no | v0.4 |
| web | `crates/serve/src/web/`, `crates/serve/templates/`, `crates/serve/static/`, `crates/serve/tests/web/` | the web pages, templates, charts, the demo | no | v0.6 |

A file is in the lane of the longest path that holds it ([code.md](docs/spec/code.md#lanes)). No file is in two lanes. A lane takes at most three bundles at once, `store-schema` one (`DECISIONS.md`, lane capacity). A sub-lane's first own issue is in the stage of its From cell; its paths are in force now. Critical areas in any lane (label `critical`): the list in `docs/spec/code.md`, "Mechanisms that need an independent review".

## Locks

| Lock | Paths |
|---|---|
| plan | `ROADMAP.md`, `DECISIONS.md`, `docs/ARCHITECTURE.md`, `docs/EXIT.md`, `docs/spec/`, `plan/` |
| deps | `Cargo.toml`, `Cargo.lock` |
| ci | `.github/workflows/` |
| process | `tools/next`, `tools/status`, `tools/longrun`, `tools/publish-issues`, `tools/signs`, `.github/ISSUE_TEMPLATE/`, `.github/pull_request_template.md`, `.github/ruleset-dev.json`, `.github/ruleset-main.json` |
| docs | `README.md`, `AGENTS.md`, `docs/LOOP.md`, `docs/CODEMAP.md`, `docs/guide/` |

## Reserved mechanisms

Each comes in when its trigger is measured (threshold: `DECISIONS.md`).

| Mechanism | Trigger |
|---|---|
| Id store in front of `events` | event by id p95 above 200 ms cold on the target disk class |
| NVMe for open months | the full-density study misses the write targets |
| Group fsync | ClickHouse 26.11 or later, and the chain p95 above 1 s |
| permessage-deflate on relay sockets | inbound bytes above the bandwidth share |
| Second observer with its own tables | a user runs two vantage points |
| Old months on a slow volume (age tiering) | record bytes above half the disk, and a second disk class |

## Owner steps

Each is a `needs-owner` issue of its stage.

| Step | Stage |
|---|---|
| GitHub labels, rulesets, `dev` branch (`docs/LOOP.md`, Handoff) | v0.1 |
| Read and merge the drafted held-out scripts of a stage | each |
| Public visibility of the `ghcr.io/bigbrotr/bigbrotr` image | v0.3 |
| The small upstream NIP-66 PR, after v0.5 ships; close PR #2241 when it is ready | v0.6 |
| The run on the target disks ([EXIT](docs/EXIT.md#v1.0) row 8) | v1.0 |
| Propose archive facts to NIP-85 (tags only an archive can measure), beside the NIP-66 PR | v1.0 |
| The old site redirects `/operators` to the operators page on GitHub Pages (done 2026-12-22; it stays until the step below) | v0.3 |
| Point `bigbrotr.com` at the Pages site; `docs.bigbrotr.com` redirects | v1.0 |
| The production install and its `identity_key` | v1.0 |
