# Roadmap

The whole product as an ordered train: every goal has a row or a trigger. Mechanisms: `docs/spec/`. Exit tables: [docs/EXIT.md](docs/EXIT.md), run by `tests/acceptance/run vX.Y`. A stage name (v0.1 to v1.0) is a group of work, no version, and stands only in this file, in the exit tables and in the milestones.

## Product

Not in the product: a data service for others, dataset publishing (Zenodo, Hugging Face, DOI), privacy or legal frameworks, removal policies, the owner's infrastructure. The releases and what is free until `1.0.0`: `DECISIONS.md`, "Everything may change until `1.0.0`".

## Release train

v0.1 to v0.10 are build stages; v1.0 "validate" is the harden phase and ends with the release `0.1.0`.

| Release | A user can | Exit, short |
|---|---|---|
| v0.1 tracer | run `collect` on 20 relays for an hour and get a verified record that an independent oracle confirms | [table](docs/EXIT.md#v0.1): record, oracle, scrub, vectors, CI |
| v0.2 engine | collect live and history (paged REQ, NIP-77) from 200 relays under flow control | [table](docs/EXIT.md#v0.2): load test, crash drill, 65 min run with the history and NIP-77 oracles |
| v0.3 keep | install with Compose on amd64, answer four questions, collect from every relay of the registry and store the data: backup and restore, alerts, `status`, `bigbrotr sql`, `event`, `relay show` | [table](docs/EXIT.md#v0.3): 65 min run; install, upgrade, restore on a data set of minutes |
| v0.4 read | read with the query core (`author`, `coverage`, `stats`, `query`), the first statistics, current state; `export` and `import`; `keep` by duration or size | [table](docs/EXIT.md#v0.4): export then import gives equal rows; each statistics table equals its reference query |
| v0.5 observatory | run the full census, publish NIP-66, reach Tor relays, AUTH with `[identity]`, the audit and the removals by cause, `refetch`, `prune` by kind, mark, author, id and provenance, a monitor-only install | [table](docs/EXIT.md#v0.5): the audit on replay relays; the census on real relays |
| v0.6 surfaces | read through the HTTP API, OpenAPI and the web pages; publish an instance in public mode; run on arm64 | [table](docs/EXIT.md#v0.6): public load test; API equals CLI on every resource |
| v0.7 stable | use the `--json`, API and configuration formats (frozen at `1.0.0`); verify release attestations and the SBOM | [table](docs/EXIT.md#v0.7): every remaining critical mechanism reviewed; every threat has its test |
| v0.8 analytics | read arrival spread, answers to id checks, deletion compliance, events no audited holder has, author-selective absence | [table](docs/EXIT.md#v0.8): each table equals its reference query on a fixture |
| v0.9 protocols | sync from an archive relay (NIP-77 server), search with NIP-50 | [table](docs/EXIT.md#v0.9): relay equals HTTP on 1,000 filters; strfry syncs from the archive relay |
| v0.10 graph | follow history, counts per key, relay reach, zap amounts, ranking, NIP-85 | [table](docs/EXIT.md#v0.10): rank equals a reference at a past cut; NIP-85 served equals pushed; one schema file, and a database of another build is refused |
| v1.0 validate | install the release `0.1.0` (the owner's production); upgrade a candidate with its data | [table](docs/EXIT.md#v1.0): every long proof |

## How the work is ordered

- Dependencies only; no date anywhere. An issue is ready when its `Depends on:` issues are closed. Two phases (`phase` of `tools/project.json`; `DECISIONS.md`, "Build first, harden after").
- **Build**: every feature up to v0.10 starts when it is ready and its lanes and locks are free, the longest chain first, then the earlier stage. A feature is done when it works in normal use and its main tests pass. The milestone v0.10 holds all the build work that is left, of every stage; the owner closes it when it has no open issue: no close pass, no exit exam, no tag.
- **Harden** (the milestone v1.0), after the last feature. First efficiency (#3023: every piece of work, what it costs and what makes it grow), then the simplification (#2640), then the reviews per lane, the long proofs, the extreme cases, every exit table, then the one close: the run reports, the owner tags `0.1.0`. Every parked issue is there, not started in the build phase: one "Hardening v1.0: <lane>" per lane, the `Run:` and `Study:` issues, the label `harden`. The order of starts is at the head of `tools/next`.
- The planner writes each decided stage's issues; the coordinator publishes them.
- The soak: staging runs the newest green `dev` build; the lead reads it in the build phase, after it the sweeper opens one `correctness` issue per defect. It gates nothing.
- A longer proof is a v1.0 row ([early proofs](docs/EXIT.md#early-proofs)).

## The parts

The code, its tests, its tables and its texts are written again, each part in the best form that is known now (`AGENTS.md`). A fault of a part is repaired in the new form, not in the old one before; only false or lost data, a stop or a hole for a stranger is repaired at once. A row goes when its part is in `dev`.

| Part | Issue | Holds |
|---|---|---|
| 1 | #2655 | A session, from its order to its row; the live subscription as one state |
| 2 | #2794 | The epoch and what writes beside it: what an import writes, prune, the start after a stop |
| 3 | #2947 | Reads: one current version, one cursor, one time for a request; the walk of a query |
| 4 | #3063 | Statistics: what a step says once; what is counted again, and when |
| 5 | #3055 | The census: the one rule of the aliases, one budget of connections, one verdict |
| 6 | #3064 | The documents of the API, settings |
| 7 | #2751 | The files of export and import, doctor, backup and restore |
| 8 | #2749 | Pages: words, names, one skeleton, tables |
| 9 | #2749 | Pages: charts and home |
| 10 | #2749 | Pages: event, author, relay; failed and unknown answers |

Then fresh readers read everything again, and what they prove is written again.

## Later, each with its trigger

| Row | Trigger |
|---|---|
| Own MCP tools (until then: the official ClickHouse MCP server with the reader user) | a user needs a tool that SQL cannot give |
| Roles under systemd with external engines (the static binary stays, as the CLI) | a user cannot run Compose |
| Serve or the engines on a second host | one host is measured too small for serve beside collect |
| Opt-out by `robots.txt`; AUTH keys derived per relay | a relay operator asks |
| NIP-66 as a project-signed profile article | the NIP-66 author agrees on the form |
| DVM read gateway; LNURL lookups; author filter | a user asks |
| PoW write probes | PoW-for-write relays become a measurable share of the census |
| Loss estimate on paged relays from `missing_known` | the first months of data of the spot checks |
| Rank history; other edge kinds; a graph page; NIP-85 kinds 30383 to 30385, per-user keys, zap tags | a user asks |
| I2P, Lokinet | a measurable relay population on them (today 0 in the NIP-66 feed) |
| NIP-46 remote signing | a publisher of NIP-66 or NIP-85 will not keep the key on the host |
| Stand-alone dashboard; client libraries; Helm chart; Grafana dashboards; packages; crates.io | a user asks, or a maintainer offers |

## Studies

#955 is an issue of v1.0, and the codecs are a box of #2114; a result that changes a decision is a plan PR.

| Study | Question | Informs |
|---|---|---|
| #955 | how many bytes of `sessions` a day the soak writes (estimate 15 B per event) | codecs, the size budget |
| #2114 | which codec of `first_seen` is smallest at every relay | codecs |

## Lanes

| Lane | Paths | Owns the interface | Critical | From |
|---|---|---|---|---|
| gates | `gates/` | measuring harnesses; the project tools `gates/seeds/`, `gates/corpus/` | no | v0.1 |
| measure | `crates/replay/`, `tests/load/` | replay server, load test report | no | v0.1 |
| core | `crates/core/` | the event, `Admitted`, URL rules, permits, the documents | yes | v0.1 |
| net | `crates/net/` | dial guard, actor, codec, REQ walk, NIP-77 client and server set | yes | v0.1 |
| store | `crates/store/` | the writer and chain, dedupe, governor, lookups, `sql`, the relay map, the census writer, `StoreCmd`, the test kit | yes | v0.1 |
| store-schema | `migrations/`, `crates/store/src/migrations/`, `crates/store/src/pg/rows/`, `crates/store/tests/schema/`, `crates/store/tests/migrate.rs` | the schema files (tables, users, `bb.*` views), the ledger and `migrate`, the DDL tests, `SCHEMA.md`, the coordination row functions | yes | v0.1 |
| store-ops | `crates/store/src/ops/`, `crates/store/tests/ops/`, `crates/store/schemas/doctor-1.json`, `crates/store/schemas/scrub-1.json`, `crates/store/schemas/backup-1.json`, `crates/store/schemas/backup.run-1.json`, `crates/store/schemas/backups-1.json`, `crates/store/schemas/restore-1.json` | backup and its manifest, `backup verify`, restore, compaction, prune, the repair, `doctor`, `scrub` (`OpsCmd`) | yes | v0.1 |
| app | `crates/bigbrotr/` | the CLI, the configuration file, `init`, render, status, alerts, `maintain`, keys | no | v0.1 |
| deploy | `crates/bigbrotr/src/deploy/`, `crates/bigbrotr/tests/deploy/`, `config/`, `compose.yaml`, `Dockerfile`, `deploy/collect.yaml`, `deploy/maintain.yaml`, `deploy/observe/`, `deploy/proxy/`, `deploy/staging/`, `tests/upgrade/` | Compose, the image, `config env`, the shipped lists (`config/`), staging | no | v0.1 |
| collect | `crates/bigbrotr/src/collect/`, `crates/bigbrotr/tests/collect.rs`, `crates/bigbrotr/tests/collect/` | the scheduler, admission, the collect wiring | yes | v0.1 |
| census | `crates/census/`, `deploy/census.yaml` | relay state, checks, NIP-66 format | no | v0.3 |
| data | `crates/jobs/` | job SQL, the day job, rebuilds, the graph job | yes | v0.4 |
| data-io | `crates/jobs/src/io/`, `crates/jobs/tests/io/` | export and import formats, `export`, `import`, `keep`, `refetch` (`IoCmd`) | yes | v0.4 |
| serve | `crates/query/`, `crates/serve/`, `deploy/serve.yaml` | the query core; the API, `openapi.json`, access, the archive relay | no | v0.4 |
| web | `crates/serve/src/web/`, `crates/serve/templates/`, `crates/serve/tests/web/` | the web pages, templates, charts | no | v0.6 |

A file is in one lane, that of the longest path that holds it ([code.md](docs/spec/code.md#lanes)). A lane takes at most its `lane_cap` of `tools/project.json` in workers at once; from cap 2, one defect more. From: the stage of the first own issue of the lane; its paths are in force now. Critical areas in any lane (label `critical`): the list in `docs/spec/code.md`, "Mechanisms that need an independent review".

## Locks

| Lock | Paths |
|---|---|
| plan | `ROADMAP.md`, `DECISIONS.md`, `docs/ARCHITECTURE.md`, `docs/EXIT.md`, `docs/spec/`, `plan/` |
| deps | `Cargo.toml`, `Cargo.lock` |
| ci | `.github/workflows/` |
| process | `tools/next`, `tools/status`, `tools/longrun`, `tools/publish-issues`, `tools/signs`, `.github/ISSUE_TEMPLATE/`, `.github/pull_request_template.md`, `.github/ruleset-dev.json`, `.github/ruleset-main.json` |
| docs | `README.md`, `AGENTS.md`, `docs/LOOP.md`, `docs/CODEMAP.md`, `docs/guide/` |

## Reserved mechanisms

None is built: each waits for its trigger.

| Mechanism | Trigger | Room that the design keeps |
|---|---|---|
| Id store in front of `events` (never RocksDB beside the engines) | event by id p95 above 200 ms cold on the target disk class | none needed: built from `events` |
| NVMe for open months | the full-density run below 300,000 sightings/s, or above 300 parts | the storage policy `record` |
| permessage-deflate on relay sockets | inbound bytes above the bandwidth share | none needed |
| Second observer with its own tables | a user runs two vantage points | none needed |
| Old months on a slow volume (age tiering) | record bytes above half the disk, and a second disk class | `record` can take a second volume; whole months move by age |
| ClickHouse object storage disk | an installation outgrows its local disks | `record` can take an S3 disk |
| Read replica | reads slow the writer under the [reader limits](docs/spec/flow.md#reader-limits) | the reader user and the `bb.*` views are the only read contract |
| Bitmaps of events per relay | a question needs set operations on many relays at once, and a direct count over sightings is measured too slow | none needed: built from `sightings` |
| A level between two levels | a user needs a storage depth that no level gives | the gaps of 10 between `meta`, `lean` and `full` |

## Owner steps

Each is an open `needs-owner` issue.

| Step | Issue | Stage |
|---|---|---|
| Public visibility of the `ghcr.io/bigbrotr/bigbrotr` image | #566 | v0.3 |
| The two proposals upstream: the small NIP-66 pull request, and the NIP-85 tags that only an archive can measure | #1187 | later |
| The run on the target disks ([EXIT](docs/EXIT.md#v1.0) row 8) | #2085 | v1.0 |
| The `AAAA` records of `bigbrotr.com`, which leads to the Pages site over IPv4 only | #784 | v1.0 |
| The production install and its `identity_key` | #927 | v1.0 |
