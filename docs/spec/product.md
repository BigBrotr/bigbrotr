<a id="product"></a>
# The product

What BigBrotr is, who installs it, how it is built from far to near, and what a user can do after each release. The words used here are defined once in [README.md#vocabulary](README.md#vocabulary).

<a id="what"></a>
## What BigBrotr is

**Discover, monitor and archive the Nostr network, with provenance, on your own machine.**

This sentence is the first line of the README, the repository description and the project site.

Nostr has no center. Events live on relays. Each relay has a part of them, the same event is on many relays, and nobody knows which ones. To understand the network (how much an event replicates, which relays lose data, which ones answer, who sees what first) a person today writes their own crawler. To keep a part of the network, they write their own archive.

BigBrotr is that crawler and that archive, done once, for everyone. It is open-source software in Rust that the user installs on their own machine. It discovers relays and measures them. It collects public events, live and from history. It verifies each event on the whole received bytes and keeps one body of it. It records every relay where it saw the event, with the first instant and the method. Then it answers: on the command line, in SQL, through an HTTP API and a web interface, and with Parquet and JSONL export; later also as a read-only archive relay and an MCP server.

| Promise | What it means |
|---|---|
| The whole network, or your part | The same binary collects from one relay or from thousands. The user changes values in a file, not the program. |
| Every event with its provenance | Which relay had it, since when, how BigBrotr knows. The known Nostr archives do not keep this: the v0l dumps have no relay field, Pensieve keeps one relay string per event. |
| Never past your limits | Memory, disk, bandwidth and connections have a ceiling. Near a ceiling BigBrotr slows down; it does not crash and does not lose data without a trace. |
| Honest answers | What it did not ask a relay is "unknown", never "zero". Every number names the coverage it rests on. |

**One body, many sightings.** The same event arrives from many relays. BigBrotr verifies it, stores its body once, and writes one small row per relay: the sighting. On the whole Python corpus an event was seen on 9.69 relays after the alias merge (measured; 23.08 before the merge). Sightings are the part no relay gives back later: what is not recorded when it passes is lost. A sighting from NIP-77 reconciliation (method `neg`) proves that the relay announced the event without downloading the body again ([collect.md#nip77](collect.md#nip77)).

Release: v0.1 (the record), v0.3 (first installable)

Decides: C-PRD-1, C-PRD-9, C-PRD-12

<a id="why"></a>
## Why it is needed

- Each study writes its own crawler. Measurement work on Nostr uses from 4 to 712 relays, over short windows, with its own code (estimate from a literature review; paper details not verified).
- Existing archives have no provenance, so replication, overlap between relays and respect for deletions cannot be measured on them.
- Services disappear. An installation of one's own depends on nobody.
- Relay monitors see little: the NIP-66 feed lists 5 Tor relays, 0 I2P and 0 Lokinet (measured 2026-12).

The Python predecessor collected a real archive and is the measure of what not to do again. Its limits came from design choices, not from Nostr:

| Fact of the Python predecessor | Value | What BigBrotr does instead |
|---|---|---|
| Events collected, 2026-03-15 to 2026-06-15 | 167,425,709 (measured) | the first test corpus and an import source ([cli.md#import](cli.md#import)) |
| Sightings (relay, event) | 3,864,316,584 (measured); 1.62 G after the alias merge | rows of 5.38 B in ClickHouse after the alias merge (measured, whole corpus; [data.md#sightings](data.md#sightings)) |
| Relay URLs | 19,286 on 1,969 host names (measured) | a registry with URL rules v1 and aliases ([census.md](census.md)) |
| Collection speed | 21 events/s on average: 167,425,709 events in 92 days (7,948,800 s); 224 events/s in the busiest 48 h: 38,668,488 events first seen from 2026-03-15 14:18 UTC (measured on the archive, first `seen_at` of each event); 40 relays in parallel (configured: `max_tasks` 30 clearnet + 10 Tor) | one actor per relay with a persistent socket, thousands in parallel |
| Events downloaded per event kept | 3.4 (measured) | NIP-77 first, then each missing body once ([deploy.md#sizing](deploy.md#sizing)) |
| Index inserts per row, one writer | 9 (measured) | one write chain every 2 s; the locators in the same chain ([flow.md#epoch](flow.md#epoch)) |
| Archive delay | 24 h (measured) | live p95 target 5 s |

Release: —

Decides: —

<a id="principles"></a>
## Principles

Twelve rules. When two proposals conflict, the principle decides.

| # | Principle | Why | In practice |
|---|---|---|---|
| P1 | The product is the repository | The Python predecessor had no known outside installer: it needed 32 GB and PostgreSQL tuned by hand. | One `compose.yaml`, `bigbrotr init`, `docker compose up -d`. A release that does not install from its documentation is not released. |
| P2 | One architecture at every size | A second small variant (LilBrotr) meant a second schema and two paths to keep alive. | Laptop and server use the same binary, engines and schema. Values in the file change. |
| P3 | Only two questions: what to collect, how much of the machine | The original Rust plan had 983 lines of TOML and a resolver of 1,379 lines. | About 30 keys in four tables ([config.md](config.md)). Engines, schema, formats and protocols are the same for everyone; every other number is a written constant. |
| P4 | Every resource has a ceiling | Without a memory limit, a leak in the Python predecessor reached 54 GB. | Byte permits, memory shares per role, disk thresholds. Near a ceiling history slows first, then live; never a crash from exhaustion ([flow.md](flow.md)). |
| P5 | No silent loss | Data lost without a trace makes every statistic that counts it false. | Every row has a content key: a crash or a replay repeats work, never a wrong row. A gap becomes a session with its outcome. |
| P6 | Unknown is not zero | "Relay R does not have E" and "R was not asked" look the same unless the asking is recorded. | Sessions are the only proof of coverage. Every answer separates seen, not seen in a covered window, and unknown. |
| P7 | Verify at entry, on the whole event | A verification cache in a Nostr library let forged events pass (RUSTSEC-2026-0224). | The id is computed again from the received bytes and the signature is checked before any write, also for kinds stored without content ([collect.md#verification](collect.md#verification)). |
| P8 | Every byte downloaded once | The Python method downloaded 3.4 events per event kept; for the full history that is 416 TB (estimate). | Ids first (NIP-77), then only the missing bodies. Signed, received and inserted times stay separate. |
| P9 | One engine, one job | The Python predecessor kept data and indexes in one PostgreSQL, with 9 index inserts per row and one writer. | ClickHouse is the store of record and the read engine; PostgreSQL holds coordination (megabytes); Parquet is only an export format. No RocksDB, no DuckLake. |
| P10 | Numbers only if measured, with their status | The Python predecessor's README, blog and tools gave three different relay counts. | Documentation and output write "estimate" next to an estimate (`config check`, `init`). |
| P11 | Command line first | The original Rust plan wrote 3,912 lines of interface before it connected to the first relay. | Every operator flow exists as a command with `--json` before a web page shows it. Web pages arrive from v0.3 on the same query core ([web.md](web.md)). |
| P12 | No writes to Nostr without a key and consent | A test installation must not dilute the network's NIP-66 data. | BigBrotr reads. It publishes NIP-66 (later NIP-85) only with a key file and an explicit setting ([nip66.md#enable](nip66.md#enable)). The write probe uses its own key and an event that expires ([census.md#write-probe](census.md#write-probe)). |

Release: v0.1

Decides: C-PRD-17, C-OUT-3, R-01, R-40

<a id="roles"></a>
## Roles

One binary, `bigbrotr`, runs as four long-running roles plus a migration step. The roles split by failure domain and resource profile, not by pipeline step, and they talk only through the two engines. Only collect writes the record.

```mermaid
flowchart LR
  N((Nostr relays)) -->|live, history| COL[collect]
  N -->|checks| CEN[census]
  COL --> CH[(ClickHouse: record and reads)]
  CEN --> CH
  COL <--> PG[(PostgreSQL: registry, cursors, jobs)]
  CEN <--> PG
  MAI[maintain] --> CH
  MAI --> PG
  CH --> SRV[serve]
  SRV --> U[web, HTTP API; later archive relay, MCP]
  CEN -->|NIP-66, optional| N
  CLI[bigbrotr CLI] --> CH
  CLI --> PG
```

| Role | Job | Main resource | Spec | From |
|---|---|---|---|---|
| `collect` | connect to relays, live and history, admit and verify events, write the record in epochs | sockets, CPU for signatures, disk writes | [collect.md](collect.md), [flow.md](flow.md) | v0.1 |
| `census` | discover relay URLs, validate candidates, find aliases, run the checks, keep state and health, publish NIP-66 when enabled | many short connections | [census.md](census.md), [nip66.md](nip66.md) | v0.4 (registry and validation from v0.3) |
| `serve` | web interface and HTTP API on one port; archive relay, NIP-50 and MCP at v0.7 | reads with the `reader` limits | [api.md](api.md), [web.md](web.md) | v0.3 |
| `maintain` | compaction, the statistics job per insert day, index rebuilds, backups, scrub; `keep` from v0.4 | batch work at low priority | [data.md](data.md), [statistics.md](statistics.md), [deploy.md#backup](deploy.md#backup) | v0.3 |
| `migrate` | apply pending schema migrations, then exit | — | [deploy.md#upgrade](deploy.md#upgrade) | v0.1 |
| CLI | every operator command, the same binary | — | [cli.md](cli.md) | v0.1 |

A role can run alone. Monitor only: `census` without `collect` measures the relays that `[collect] relays` names; with `"discovered"` that is the whole registry (`docker compose up -d census maintain serve`). Serve only: `serve` without `collect` serves a restored or imported archive. One `collect`, one `census` and one `maintain` run per database ([deploy.md#more-than-one-host](deploy.md#more-than-one-host)).

Where the 15 services of the original Rust plan went:

| Service of the original Rust plan | Where it lives | From |
|---|---|---|
| seeder | census registry: the seed list `config/seeds.txt` | v0.3 |
| discoverer | census discovery (record, seeds, operator, optional directories) | v0.4 |
| validator | census candidate validation and the alias test | v0.3 (validation), v0.4 (live alias test) |
| monitor | census checks per relay and per host | v0.4 |
| nip66-publisher | census publication, key from a file, outbox in PostgreSQL | v0.4 |
| nip85-publisher | census publication, with the same key rule as NIP-66 | v0.8 |
| synchronizer | collect: live, paged REQ, NIP-77, revisits, audit | v0.1 to v0.4 |
| ingest owner | collect write chain: at-least-once, 2 s epochs, content keys | v0.1 |
| indexer | no separate role: the chain writes ClickHouse; maintain rebuilds `id_index` and `tags` | v0.2 |
| importer | the command `bigbrotr import` | v0.3 (corpus), v0.4 (export folders, JSONL) |
| exporter | the command `bigbrotr export` | v0.4 |
| deriver | maintain: the statistics job per insert day; serve reads current state | v0.3 (first set), v0.4, v0.6 |
| ranker | maintain job | v0.8 |
| api, dashboard | serve: `/v1` and the web interface | v0.3 |
| archive-relay, mcp, search | serve | v0.7 |
| dvm | later row (trigger below) | later |
| contextvm | not in the product | — |

The archive publisher of the original Rust plan (RocksDB, DuckLake) is gone: ClickHouse is the store of record (R-01). Pensieve archives are not an import format; JSONL of signed events is ([cli.md#import](cli.md#import)). Emergency locks become "stop the role", `[census.publish] enabled = false`, or `relay block`.

Release: per row

Decides: C-SYS-3, R-01, R-06, R-07, R-41

<a id="layers"></a>
## Layers, from far to near

| Layer | What it is | Spec |
|---|---|---|
| 1. The network | relays on clearnet and Tor (I2P and Lokinet later); their events, NIP-11 documents, certificates | [census.md#networks](census.md#networks) |
| 2. The registry | every known relay URL, canonical, with state, health, aliases and discovery source; candidates in a queue | [census.md](census.md), [data.md#postgresql](data.md#postgresql) |
| 3. Collection | one actor per relay; live subscriptions; history by NIP-77 or paged REQ; admission and verification; the dedupe map; the scheduler; sessions as proof of coverage | [collect.md](collect.md) |
| 4. Flow control | byte permits, the epoch write chain, the governor, disk thresholds | [flow.md](flow.md) |
| 5. The record | ClickHouse tables `events`, `sightings`, `sessions`, `transitions`, `relays` and the census tables, partitioned by month, compacted by maintain | [data.md](data.md) |
| 6. Derived tables | `id_index`, `tags`, `by_time`, `by_author`, the statistics tables, the census derived tables; all rebuildable from the record | [data.md#locators](data.md#locators), [statistics.md](statistics.md) |
| 7. Reads | CLI, read-only SQL on `bb.*` views, HTTP API, web interface, export; later archive relay, NIP-50, MCP | [cli.md](cli.md), [api.md](api.md), [web.md](web.md) |
| 8. The installation | Compose or the static binary, one file of configuration, secrets as files, backup, upgrade, monitoring | [config.md](config.md), [deploy.md](deploy.md) |

Release: —

Decides: —

<a id="users"></a>
## Who installs it

Five typical users. They are five answers to the same two questions, not five products. The first installable release (v0.3) is built for the researcher with the whole network: it is the hardest case, and the only use already tested on the corpus. Each user starts from a preset ([config.md#presets](config.md#presets)) and edits `[collect]`.

| User | Wants to know | Preset and edits | First full use |
|---|---|---|---|
| Researcher | replication, overlap, deletions, growth of the network | `large`; `memory` raised to the machine; kinds 4 and 1059 stay `lean` (built-in) | v0.3 (all relays, SQL, corpus); v0.4 (NIP-77 everywhere, export) |
| Relay operator | is my relay reachable, is its NIP-11 right, is a copy of its events safe | `small`; `relays = ["wss://my.relay"]`, `since` = the opening day, `default = "full"` | v0.3 (copy with history); v0.4 (checks, NIP-11 conformance, alerts, NIP-66) |
| Archive or mirror | keep a community's relays, everything, and serve it back to clients | `medium`; the community's relays as a list, `since = "2021-01-01"`, `default = "full"` | v0.3 (collection); v0.4 (audit, export); v0.7 (archive relay) |
| Developer | which relays are alive and what they support; where an author's relay list is | `large`; `default = "skip"` with kinds 0, 3, 10002, 10050 `full`; fewer `connections` | v0.4 (census, complete API, OpenAPI); v0.7 (MCP) |
| Small machine | watch the network from home; keep the notes of the last months | `small` as written; `keep = "6 months"` if the disk is small | v0.3 (CLI reads); v0.4 (`keep`, census) |

The first answer of each, with the command that gives it:

| User | First answer | Command |
|---|---|---|
| Researcher | relays per event, by kind and month | `bigbrotr stats replication --month 2027-04`, then `bigbrotr sql` on `bb.*` ([cli.md#stats](cli.md#stats)) |
| Relay operator | the relay seen from outside: state, health, checks, NIP-11 errors, coverage | `bigbrotr relay show wss://my.relay` ([cli.md#relay](cli.md#relay)) |
| Archive or mirror | what only one relay has, so it would be lost if that relay closed | `bigbrotr sql` with the recipe "events on one relay only" (documentation) |
| Developer | live relays with NIP-50; the relays that served an author's kind 10002 | `GET /v1/relays?nip=50&health=up`, `GET /v1/events/{id}/sightings` ([api.md](api.md)) |
| Small machine | where my notes went and which relay saw them first | `bigbrotr author npub1…` ([cli.md#author-coverage-query](cli.md#author-coverage-query)) |

What they do not get, by design:

- The relay operator who collects only their own relay gets no comparison with the whole network: the census measures what `[collect] relays` names ([census.md#scope](census.md#scope)). A second installation in monitor-only mode, or a public NIP-66 monitor, gives the comparison.
- "Are my events also on other relays?" without archiving those relays needs the availability jobs (v0.6).
- One installation measures from one place. A second point of view is a second installation.
- The archive of persons, not relays, needs an author filter: a later row.

Release: v0.3, v0.4, v0.7

Decides: C-PRD-2, C-PRD-5, C-PRD-6, C-PRD-7, C-PRD-8

<a id="presets"></a>
## Presets

`bigbrotr init --preset small|medium|large` writes a commented `bigbrotr.toml` sized for the machine. The axis is the machine size, because memory and connections make an installation fail and the goal does not; the goal is stated by the init questions or by editing `[collect]`. `small` and `large` each have their own load test and pass values; `medium` sits between them. The word "profile" means only a Compose profile (`COMPOSE_PROFILES=census,serve`). The files, values and limits are in [config.md#presets](config.md#presets); the disk, memory and traffic they need are in [deploy.md#sizing](deploy.md#sizing). Pressing Enter at every init question gives the `small` preset, which is what a new installation collects when the user chooses nothing.

Release: v0.3

Decides: C-PRD-3, C-PRD-4, C-CLI-4, C-DEP-4, C-DEP-13

<a id="releases"></a>
## What each release lets a user do

Releases are `0.x.0`. A 1.0 is named only by the owner. There are no patch releases; after v0.3 the one exception is a serious security or data-loss defect ([deploy.md#upgrade](deploy.md#upgrade)). Issues, exit criteria and dates live in `ROADMAP.md`.

| Release | Name | After it, a user can |
|---|---|---|
| v0.1 | tracer | (developers only) collect live from 20 listed relays, verify every event, write the record, and prove it with `bigbrotr doctor --json` |
| v0.2 | engine | (developers only) fetch history by NIP-77 and paged REQ under the governor, on 200 relays; the schema keys, partitions and formats freeze |
| v0.3 | archive | install with Compose or the static binary from the documentation; collect from all reachable relays; import the Python corpus; read with `event`, `author`, `coverage`, `relay`, `stats`, read-only SQL, the first API resources and the first web pages; back up and restore; the first statistics tables; the registry with URL rules, seeds and validation. Exit tests include restore on an empty host and the engine tests on the production disks |
| v0.4 | observatory | run the census: discovery, aliases, checks, health, the canary, the write probe, extended NIP-66 publication; reach Tor relays; answer NIP-42 AUTH with a dedicated key; complete history sync and audit; `export` and import of export folders and JSONL; the complete API; public read-only mode; `prune` and `keep`; the second set of statistics; serve or the engines on a second host |
| v0.5 | stable | upgrade from v0.3 on a tested path; verify signed releases with an SBOM; rely on stable `--json` formats and configuration keys; hardening |
| v0.6 | analytics | read propagation in seconds, selective availability of events on other relays, deletion compliance, the events every relay lost, and evidence of censorship |
| v0.7 | protocols | read the archive as a Nostr relay (REQ, COUNT, NIP-77), search text with NIP-50, and query through MCP |
| v0.8 | graph | read relay quality, a ranking (personalized PageRank from declared seeds) and zap totals, and publish NIP-85 assertions with the user's key |

Later rows, each with the event that brings it back:

| Later row | Trigger |
|---|---|
| DVM read gateway | a user asks for DVM access to an instance |
| PoW write probes | relays that require proof of work for writes become a measurable share of the census |
| LNURL lookups | a user asks for the payment data of relays |
| I2P and Lokinet | a measurable relay population on these networks ([census.md#networks](census.md#networks)) |
| Read replica | reads of a real installation slow the writer despite the reader limits ([deploy.md#reserved](deploy.md#reserved)) |
| Object storage disk | a real installation outgrows its local disks |
| Author filter in `[collect]` | a user asks ([collect.md#relays](collect.md#relays)) |
| Bitmaps of sightings | a measurement shows that a direct count over sightings is too slow (R-05) |
| Availability job by id on paged relays | the v0.6 availability from samples is not enough for a user ([collect.md#audit](collect.md#audit)) |
| Multi-letter tags, client usage | a user asks |
| NIP-46 remote signing | a publisher of NIP-66 or NIP-85 will not keep the key on the host |

Release: per row

Decides: C-OUT-1, C-RMP-1, C-RMP-2, C-RMP-3, C-RMP-10, R-25, R-38, R-43, R-45

<a id="not"></a>
## What BigBrotr is not

| It is not | Why | Instead |
|---|---|---|
| A relay | It accepts no events. The archive relay (v0.7) is read-only: an EVENT gets `OK false`. | A real relay (strfry, nostr-rs-relay), which BigBrotr can then archive. |
| A client | It shows no feeds or conversations. The web interface shows relays, events, provenance and coverage. | A Nostr client, which can read from the archive relay. |
| A service | No hosted instance, no account, no cloud. | The user's own installation. |
| A cluster | One host, vertical scaling; serve and the engines can move to a second host. | Many independent installations for more points of view. |
| A spam or moderation filter | At entry only the signature and the user's filters (relays, kinds, levels) decide. Ranking (v0.8) is a calculation, not a filter. | Lists and reputation in clients; `relay block`. |
| A decryptor | Encrypted kinds are stored as they arrive or without the ciphertext (`lean`). Never decrypted. | — |
| A writer to Nostr on the user's behalf | It publishes only NIP-66 (later NIP-85), with the user's key and an explicit setting. | [nip66.md#enable](nip66.md#enable) |
| A settings panel | Configuration is one TOML file; run-time state changes through the CLI. The web interface writes nothing. | `bigbrotr config check`, git on the file |
| A box of knobs | Two families of keys; everything else is a written constant. | An issue, if a constant does not suit everyone. |
| A Nostr library | The crates serve the product; their interfaces are internal. | The crates nostr, negentropy and similar. |
| A general monitoring system | It exposes metrics and alert rules; it draws no graphs of machines. | Prometheus, Grafana. |

Release: —

Decides: C-WEB-13, R-40, R-41

<a id="out-of-scope"></a>
## Outside the product

The project does not do these six things. Next to each, what the product still does, because the user runs it for their own instance.

| The project does not | The product still |
|---|---|
| run a public data service: an instance for others, hosted data, a live demo | lets a user publish their own instance read-only (`[serve] access = "public"`, [api.md#access](api.md#access)) |
| publish datasets or mint identifiers | writes export files to the user's disk ([cli.md#export](cli.md#export)) |
| write privacy policies or legal texts | collects only public events; the user chooses relays and kinds |
| handle removal requests or keep suppression lists | marks NIP-09 deletions at read time; lets the user block a relay and `prune` rows |
| define how the crawler presents itself to the network | publishes NIP-66 only with the user's key and an explicit setting |
| plan the owner's servers, disks, network or production deployment | is tested on a staging instance on the development VM ([deploy.md#staging](deploy.md#staging)) |

A web interface that a user hosts for their own instance is a product feature, not a data service.

Release: —

Decides: C-OUT-11

<a id="artefacts"></a>
## Release artefacts

Each release attaches: the multi-architecture image `ghcr.io/bigbrotr/bigbrotr:<version>` (amd64, arm64) pinned by digest; static binaries for Linux x86_64 and aarch64; `compose.yaml`; `SHA256SUMS`; from v0.5 an SBOM and signed build attestations ([deploy.md#signed-releases](deploy.md#signed-releases)). The OpenAPI document is generated from the code and published in the documentation ([api.md#openapi](api.md#openapi)). Release notes have four sections: what you can do now, upgrade, measured, known limits ([deploy.md#upgrade](deploy.md#upgrade)).

Release: v0.3, v0.5

Decides: C-DEP-3, R-55

<a id="smaller-outputs"></a>
## Smaller outputs

**Documentation site.** Markdown in `docs/` of this repository, built to a static site in the project style on GitHub Pages. The command and configuration references are generated from the binary. Every command shown in the documentation runs in a test. First version at v0.3: install, configure, operate, SQL recipes, upgrade. One site: `/` landing page, `/docs/`, `/design/`, `/demo/`.

**Project site and domains.** One site, from this repository. The owner points `bigbrotr.com` to it when v0.3 ships; `docs.bigbrotr.com` redirects to `bigbrotr.com/docs/`. Until then the old site stays and the README says that the Python version is archived.

**Demo.** No live instance. From v0.4 each release puts a static snapshot of the web interface of the staging instance under `/demo/` ([web.md#demo](web.md#demo)).

**The design directory.** `design/system/` (tokens, components) is a build input of the web interface and of the documentation site and stays. Preview and plan pages leave the repository when their content has a final home; this specification is that home.

**Repositories and issues.** One repository, `BigBrotr/bigbrotr`, holds code, documentation, design, plan and issues. A second repository needs three conditions at once: other users, another release rhythm, no shared build input; a new one always needs the owner's agreement. Issues live only in GitHub issues of this repository: a milestone is a release; types Bug, Feature, Task; six labels: `needs-owner`, `blocked`, `critical`, `pull-ahead`, `correctness`, `later`. The closed issues of the Python version stay as history.

| Output | Ships | Where and when | If not: the trigger |
|---|---|---|---|
| OpenAPI document | yes | generated from the code, in the documentation, v0.3 | — |
| `observe` Compose profile: Prometheus, Alertmanager, alert rules | yes | `deploy/observe/`, v0.3 | — |
| SQL recipes: the ten questions and the reference analyses A01 to A08 | yes | `docs/`, v0.3; each recipe runs in a test | — |
| Replay server and load test | yes, for contributors | `crates/replay/`, `tests/load/`; not in the release image | — |
| Logo, share images | yes | `design/brand/` | — |
| Grafana dashboards | no | — | a user asks; `status`, the web operator view and the alert rules cover operation |
| Client libraries | no | — | a user asks; OpenAPI generates clients |
| Crates on crates.io | no | crates are internal (`publish = false`) | a user wants a crate as a library |
| Homebrew, apt, Nix packages | no | Compose and the static binary are the two install paths | a package maintainer offers to keep one |
| Helm chart, Kubernetes | no | — | a user runs Kubernetes and asks |
| Notebooks and research analyses | no | outside this project | — |

Release: v0.3 (documentation, site), v0.4 (demo)

Decides: C-OUT-5, C-OUT-6, C-OUT-7, C-OUT-8, C-OUT-9, C-OUT-10, C-OUT-11

<a id="project-choices"></a>
## Project choices

| Point | Decision |
|---|---|
| License | MIT: the `LICENSE` file of the repository; `license = "MIT"` in `Cargo.toml` |
| Telemetry | none, and the README says so. The only outgoing connections go to relays, to the NIP-66 publication relays when enabled, to external directories when configured, and to the backup target |
| Product language | English only: CLI output, errors, API, web interface, documentation |
| Repository language | Simple Technical English: short sentences, common words, one term per concept ([README.md#vocabulary](README.md#vocabulary)) |

Open: (owner) add Apache-2.0 as a second licence, the common choice for Rust projects.

Release: v0.1

Decides: C-PRD-17, C-PRD-18, C-PRD-19, C-PRD-20, C-CLI-17
