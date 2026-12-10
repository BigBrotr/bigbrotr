# Roadmap

The whole product as an ordered train: every goal has a row or a trigger. Only the running wave has issues. Each mechanism, with its release: `docs/spec/`.

## Product

BigBrotr is an open-source Nostr observatory and archive that a user installs on one host: it collects events and the proof of which relay served each one, checks the relays, and serves the record through a CLI, read-only SQL, an HTTP API and web pages.

Not in the product: running a public data service, dataset publishing (Zenodo, Hugging Face, DOI), privacy or legal frameworks, removal policies, crawler identity policy, the owner's infrastructure. Releases are `0.x` only, no patch release (one exception after v0.3: a serious security or data-loss defect); the owner names a 1.0 (DECISIONS.md, R-45).

## Release train

| Release | A user can | Artefact | Exit, short |
|---|---|---|---|
| v0.1 tracer | run `collect` on 20 relays for an hour and get a verified record with one sighting per relay | binary `bigbrotr-linux-amd64`, dev Compose | the criteria below |
| v0.2 engine | collect live and history (paged REQ, NIP-77) from 200 relays under flow control; keys and formats freeze | image `dev-SHA` | load test rows 1-7 at 3,000 connections; crash drill 20 cycles; 72 h run: 99% of copies resolved in RAM, repeated bodies at most 1%; NIP-77 at most 70 B per id; schema frozen |
| v0.3 archive | install with Compose or the static binary, collect from every reachable relay (registry with URL rules, seeds, validation), import the Python corpus, read with the CLI, SQL, the first API resources and web pages, back up and restore, read the first statistics tables | first installable release: image and musl binaries for amd64 and arm64, `SHA256SUMS` | 7-day run on all relays; corpus import with the alias map, 0 URL collisions on 19,286 URLs; scale test (5,000 relays, 2,500 sockets, a full-density month); engine tests on the production disks; `small` preset load test; restore on an empty host with equal counts |
| v0.4 observatory | run the census (discovery, aliases, checks, health, canary, write probe), publish extended NIP-66, reach Tor relays, AUTH, complete history sync and the 7-day audit, export and JSONL import, the full API, public read-only mode, `prune` and `keep`, the second statistics set, serve or engines on a second host | release | 7-day audit round on all relays; export then import gives equal rows; a local outage publishes nothing; serve on a second host by two URLs |
| v0.5 stable | upgrade from v0.3 without loss, verify release attestations | attested release, SBOM | upgrade from v0.3 tested; every critical mechanism reviewed once by a reviewer who did not build it; every threat of `docs/spec/` has its test; no configuration key removed without an error |
| v0.6 analytics | read propagation in seconds, selective availability, deletion compliance, events every relay lost, evidence of censorship | release | each table equals its reference query on a fixture |
| v0.7 protocols | sync from an archive relay (NIP-77 server), search with NIP-50, query through MCP | release | relay and MCP equal HTTP on 1,000 filters; strfry syncs from the archive relay |
| v0.8 graph | read relay quality, ranking (personalized PageRank), zap totals and NIP-85 assertions | release | ranking converges on the corpus graph; NIP-85 events verify |

## Later, each with its trigger

| Row | Trigger |
|---|---|
| DVM read gateway | a user asks |
| PoW write probes | PoW-for-write relays become a measurable share of the census |
| LNURL lookups | a user asks for the payment data of relays |
| Availability job by id on paged relays | the v0.6 availability from samples is not enough for a user |
| I2P, Lokinet | a measurable relay population on them (today 0 in the NIP-66 feed) |
| Read replica; ClickHouse object storage disk | an installation outgrows one host or one disk (R-07) |
| Author filter for collection | a user asks (R-13) |
| Bitmaps of sightings | a direct count over sightings is measured too slow (R-05) |
| Multi-letter tags, client usage | a user asks |
| NIP-46 remote signing | a publisher of NIP-66 or NIP-85 will not keep the key on the host |
| Stand-alone dashboard; client libraries; Helm chart; Grafana dashboards; packages; crates on crates.io | the trigger of each in C-OUT-11 (a user asks, or a maintainer offers) |

## Exit criteria of v0.1, due 2026-12-24

Each is a held-out check, run by `tests/acceptance/run` on the stack of `compose.yaml`.

- `tests/acceptance/v0.1-collect.sh`, on the staging stack in `/work/staging`, not the development stack of the gate: after 65 minutes of `collect` on the 20 relays of `config/tracer-relays.txt`, `bigbrotr doctor --json` (format `bigbrotr.doctor/1`) shows events, sightings at least events, at least 10 relays with sightings, a span of at least 3,600 s, and every invariant 0 (no sighting without its event, no event without a sighting, no session or cursor beyond the data).
- `tests/acceptance/v0.1-scrub.sh`: `bigbrotr scrub --json` over every stored event: id and signature checked again, 0 bad.
- `tests/acceptance/v0.1-verify.sh`: the verification chain gives the held-out verdict for each of the 38 messages of `tests/acceptance/data/v0.1-events.jsonl` (8 valid; the reject reasons `bad_json`, `duplicate_key`, `missing_field`, `bad_field`, `bad_id`, `bad_sig`). At v0.1 every copy gets the full signature check.
- `tests/acceptance/v0.1-ci.sh`: hosted CI on `dev` takes under 10 minutes, and its artefact prints `bigbrotr 0.1.0`.

## Lanes

| Lane | Paths | Owns the interface | Critical |
|---|---|---|---|
| gates | `gates/` | studies and their results | no |
| measure | `crates/replay/`, `tests/load/` | replay server, load test report | no |
| wire | `crates/core/`, `crates/net/` | the event, `Admitted`, permits, dial guard | yes |
| store | `crates/store/`, `migrations/`, `deploy/clickhouse/` | the schema, the writer, the database commands | yes |
| app | `crates/bigbrotr/`, `config/`, `compose.yaml`, `Dockerfile`, `deploy/collect.yaml`, `deploy/observe/` | the CLI, the configuration file | no |
| serve | `crates/query/`, `crates/serve/`, `deploy/serve.yaml` | the API, `openapi.json`, the web pages | no |
| data | `crates/jobs/`, `deploy/maintain.yaml` | job SQL, export and import formats | yes |
| census | `crates/census/`, `deploy/census.yaml` | checks, NIP-66 format | no |

Critical areas in any lane (label `critical`): the list in `docs/spec/code.md`, "Mechanisms that need an independent review".

Lane map: v0.1 and v0.2 gates, measure, wire, store, app; v0.3 adds serve and data (crates `query`, `serve`, `jobs`); v0.4 adds census (crate `census`); v0.5 to v0.8 all lanes.

## Locks

| Lock | Paths |
|---|---|
| plan | `ROADMAP.md`, `DECISIONS.md`, `docs/ARCHITECTURE.md`, `docs/spec/`, `AGENTS.md` |
| deps | `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` |
| ci | `.github/workflows/` |
| docs | `README.md`, `docs/reference/`, `docs/LOOP.md` |
| schema | `migrations/clickhouse/` |

## Studies before the v0.2 freeze

Each is a `Study:` issue in the `gates` lane; its result is a `DECISIONS.md` row. The freeze happens at the v0.2 close, so a study may use v0.2 work and still answer before it.

| Study | Question | State |
|---|---|---|
| Full-density month | does a month of 10 G sightings hold the write rate, the merges and the reads (R-25) | open; `tools/longrun` job `density` |
| Parquet round trip | export then import in several orders gives the same rows (R-02) | open |
| Write path at p95 1 s | is the chain p95 at most 1 s at 300,000 sightings/s (1.03 s measured on the probe), with the partition and fsync choice | open; the v0.2 load test answers it before the v0.2 close; a fail changes that choice before the freeze |
| Corpus census rest | `created_at` outside 2020-2039; messages over 512 KiB (class-1 kinds: measured, `data.md#class-1`) | open |
| Live `first_seen` in ms | the real cost per sighting (estimate +1.25 B) | open, needs live data |

Before v0.3: reader CPU limits (R-27). Before v0.4, on live relays: alias test thresholds (R-30), write probe kind and AUTH (R-36).

## Reserved mechanisms

Each comes in only when its trigger is measured; the threshold is in `DECISIONS.md`.

| Mechanism | Trigger |
|---|---|
| Id store in front of `events` | event by id p95 above 200 ms cold on a production disk |
| Half-month partitions or NVMe for open months | the full-density study misses the write targets |
| Group fsync | ClickHouse 26.11 or later, and the chain p95 above 1 s |
| permessage-deflate on relay sockets | inbound bytes above the bandwidth share |
| Second observer with its own tables | a user runs two vantage points |
| Class-1 partitions on a slow volume | class-1 bytes above half the disk |

## Owner steps

Each is a `needs-owner` issue of its release, with the exact command.

| Step | Release |
|---|---|
| GitHub labels, rulesets, `dev` branch (see `docs/LOOP.md`, Handoff) | v0.1 |
| Engine tests on the production disks (load test rows 1-4 and the disk stall test) | v0.3 |
| Point `bigbrotr.com` at the Pages site; `docs.bigbrotr.com` redirects | v0.3 |
| Public visibility of the `ghcr.io/bigbrotr/bigbrotr` image | v0.3 |
| A new NIP-66 monitor key; retire the old NIP-66 key of the Python predecessor with a last event | v0.4 |
| The probe key and the AUTH key for the owner's instance | v0.4 |
| Answers: C-OUT-1 to C-OUT-11, R-10 (meta and skip), R-36 (probe kind and AUTH), R-37 (small NIP-66 choices, profile article) | before the release that uses each |
