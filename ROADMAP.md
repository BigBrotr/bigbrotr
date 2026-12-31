# Roadmap

What is left is in #2640: the product of today is made better one piece at a time, the heaviest first (the owner, 31 December 2026). How a piece goes: `docs/LOOP.md`. Mechanisms: `docs/spec/`. The proofs: `docs/EXIT.md`.

Not in the product: a data service for others, dataset publishing (Zenodo, Hugging Face, DOI), privacy or legal frameworks, removal policies, the owner's infrastructure.

| Release | When |
|---|---|
| `0.1.0` | The pieces of #2640 are done. It is installed by us only; the checklist is #2095 |
| `1.0.0` | What only days on real machines show is proven, the formats freeze, and others can install it |

What is free to change until `1.0.0`: `DECISIONS.md`, "Everything may change until `1.0.0`".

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
| measure | `crates/replay/`, `tests/load/` | replay server, load test report | no |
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
