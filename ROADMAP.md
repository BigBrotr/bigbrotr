# Roadmap

What is left until the product is finished, in three steps. How the work goes: `docs/LOOP.md`. Mechanisms: `docs/spec/`. The proofs: `docs/EXIT.md`.

Not in the product: a data service for others, dataset publishing (Zenodo, Hugging Face, DOI), privacy or legal frameworks, removal policies, the owner's infrastructure.

## The three steps

Each step is a milestone, and its open issues are the whole list of its work. No step has a date here.

| Step | Ends when |
|---|---|
| `0.1.0` | Every feature works; no known fault loses or falsifies data, serves a stranger or stops an installation; no page is slow; the dashboard is whole. It is installed by us, and staging runs it. The checklist is #2095 |
| `The rewrite` | The whole repository, code, tests and texts, is in the best form that we know, and a fresh reader finds nothing to make better. No feature is lost |
| `1.0.0` | What only days on real machines show is proven, the formats freeze, and others can install it |

Between the steps come `0.1.1`, `0.2.0` and on, as often as there is something worth installing. What is free to change until `1.0.0`: `DECISIONS.md`, "Everything may change until `1.0.0`".

## The parts of the rewrite

The shape of the whole is the design in #2640, and each part is a piece of it. A part takes all its callers, its tests and its texts with it in one pull request. Where a caller belongs to a part that is still old, a **bridge** stands: one small file on the old side, with a row in the register of #2640. The new code takes no form, name or type from the old, and the part that removes a bridge is not done while it stands. The five below come from which crate uses which module today: the author of a part looks at each caller first, and corrects this table and the register.

| No. | Part | Issue | Holds | After | Bridges |
|---|---|---|---|---|---|
| 1 | The test world | #3098 | Made relays with a known truth, one clock, a proxy that cuts at every statement; the filled databases; the first story. The author of a part writes its questions, its stops and the inputs of its real faults before the part begins, and a story only for a fault that no cheaper place can show | | |
| 2 | The model | #3102 | The arrival spread, from the count to the page: the frame of a count and the frame of a question, the style of all the others | 1 | makes A, B, C |
| 3 | Statistics and questions | #3063 | One runner for every count; a question described once | 2 | removes A, B |
| 4 | The epoch | #3066 | One way in for every writer, one line of numbers for epochs and removals, one answer to which epochs are open and which days are closed | 1 | makes D |
| 5 | The session | #2655 | A relay and a session, each one value with one owner; the rooms of the connections | 4 | makes E, removes D for `collect` |
| 6 | The census | #3055 | Aliases, one budget of connections, one verdict | 5 | removes E and the rest of D |
| 7 | Reads and documents | #2947, #3064 | One account and one end for each read, one current version, the archive relay; one form for each fact | 3, 4 | removes C |
| 8 | Upkeep | #3067 | Prune, backup and restore, doctor, export and import | 4, 7 | |
| 9 | The pages | #3068 | One skeleton, one name for each thing, one table, the charts; the terminal from the same documents | 3, 7 | |
| 10 | The settings | #3064 | One place for each key; every other part takes plain values | all | |

Two tracks go beside each other: what is counted and answered (2, 3, 7, 9) and what is written (4, 5, 6, 8). They meet at the tables and at the answer of part 4.

| Bridge | What the old side does until then |
|---|---|
| A | The old day job runs a table of the new frame |
| B | The old lists of the API, the terminal and the menu show a question of the new frame |
| C | The old doors of `query` give the new frame its budget and its statement |
| D | The rows of the old collector and of the old census go into the new commit |
| E | The old census asks the new rooms for its connections |

With each part go its chapter of the specification (#2752: one article on how the product works, and the guide, stay), the cut of its crate (#2899) and what the repository does not need any more (#3099: this file goes too, last). #3023 (what each piece of work costs) and #2751 (a table of the statistics that changed is counted again, with the record kept) go beside the parts that they touch.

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

## Lanes

| Lane | Paths | Owns the interface | Critical |
|---|---|---|---|
| gates | `gates/` | measuring harnesses; the project tools `gates/seeds/`, `gates/corpus/` | no |
| measure | `crates/replay/`, `crates/world/`, `tests/load/` | replay server, test world, load test report | no |
| core | `crates/core/` | the event, `Admitted`, URL rules, permits, the documents | yes |
| net | `crates/net/` | dial guard, actor, codec, REQ walk, NIP-77 client and server set | yes |
| store | `crates/store/` | the writer and chain, dedupe, governor, lookups, `sql`, the relay map, the census writer, `StoreCmd`, the test kit | yes |
| store-schema | `migrations/`, `crates/store/src/migrations/`, `crates/store/src/pg/rows/`, `crates/store/tests/schema/`, `crates/store/tests/migrate.rs` | the schema files (tables, users, `bb.*` views), the ledger and `migrate`, the DDL tests, `SCHEMA.md`, the coordination row functions | yes |
| store-ops | `crates/store/src/ops/`, `crates/store/tests/ops/`, `crates/store/schemas/doctor-1.json`, `crates/store/schemas/scrub-1.json`, `crates/store/schemas/backup-1.json`, `crates/store/schemas/backup.run-1.json`, `crates/store/schemas/backups-1.json`, `crates/store/schemas/restore-1.json` | backup and its manifest, `backup verify`, restore, compaction, prune, the repair, `doctor`, `scrub` (`OpsCmd`) | yes |
| app | `crates/bigbrotr/` | the CLI, the configuration file, `init`, render, status, alerts, `maintain`, keys | no |
| deploy | `crates/bigbrotr/src/deploy/`, `crates/bigbrotr/tests/deploy/`, `config/`, `compose.yaml`, `Dockerfile`, `deploy/collect.yaml`, `deploy/maintain.yaml`, `deploy/observe/`, `deploy/proxy/`, `deploy/staging/`, `tests/upgrade/` | Compose, the image, `config env`, the shipped lists (`config/`), staging | no |
| collect | `crates/bigbrotr/src/collect/`, `crates/bigbrotr/tests/collect.rs`, `crates/bigbrotr/tests/collect/` | the scheduler, admission, the collect wiring | yes |
| census | `crates/census/`, `deploy/census.yaml` | relay state, checks, NIP-66 format | no |
| data | `crates/jobs/` | job SQL, the day job, rebuilds, the graph job | yes |
| data-io | `crates/jobs/src/io/`, `crates/jobs/tests/io/` | export and import formats, `export`, `import`, `keep`, `refetch` (`IoCmd`) | yes |
| serve | `crates/query/`, `crates/serve/`, `deploy/serve.yaml` | the query core; the API, `openapi.json`, access, the archive relay | no |
| web | `crates/serve/src/web/`, `crates/serve/templates/`, `crates/serve/tests/web/` | the web pages, templates, charts | no |

A file is in one lane, that of the longest path that holds it ([code.md](docs/spec/code.md#lanes)). Critical areas in any lane (label `critical`): the list in `docs/spec/code.md`, "Mechanisms that need an independent review".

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
