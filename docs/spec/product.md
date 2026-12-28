<a id="product"></a>
# The product

What BigBrotr is, who installs it, how it is built from far to near, the first run, and what a user can do after each release. The words used here are defined once in [README.md#vocabulary](README.md#vocabulary).

<a id="what"></a>
## What BigBrotr is

**Discover, monitor and archive the Nostr network, with provenance, on your own machine.**

This sentence is the first line of `bigbrotr --help`, the repository description, and the description that the project site gives of itself.

Nostr has no center. Events live on relays. Each relay has a part of them, the same event is on many relays, and nobody knows which ones. To understand the network (how much an event replicates, which relays stop serving events and why, which ones answer, which events reach this installation first) a person today writes their own crawler. To keep a part of the network, they write their own archive.

BigBrotr is that crawler and that archive, done once, for everyone. It is open-source software in Rust that the user installs on their own machine. It discovers relays and measures them. It collects public events, live and from history. It verifies each event on the whole received bytes and keeps one body of it. It records every relay where it saw the event, with the first instant and the method. Then it answers: on the command line, in SQL, through an HTTP API and a web interface, and with Parquet and JSONL export; later also as a read-only archive relay.

| Promise | What it means |
|---|---|
| The whole network, or your part | The same binary collects from one relay or from thousands. The user changes values in a file, not the program. |
| Every event with its provenance | Which relay had it, since when, how BigBrotr knows. The known Nostr archives do not keep this: the v0l dumps have no relay field, and the Parquet format of Pensieve has none (its earlier ClickHouse builder wrote an empty relay string). |
| Never past your limits | Memory, disk, bandwidth and connections have a ceiling. Near a ceiling BigBrotr slows down; it does not crash and does not lose data without a trace. |
| Honest answers | What it did not ask a relay is "unknown", never "zero". Every number names the coverage it rests on. |

**One body, many sightings.** The same event arrives from many relays. BigBrotr verifies it, stores its body once, and writes one small row per relay: the sighting. On the whole test corpus an event was seen on 9.69 relays after the alias merge (measured; 23.08 before the merge). Sightings are the part no relay gives back later: what is not recorded when it passes is lost. A sighting from NIP-77 reconciliation (method `neg`) proves that the relay announced the event without downloading the body again ([collect.md#nip77](collect.md#nip77)).

Release: v0.1 (the record), v0.3 (the first stage that installs), v1.0 (data kept from here)

<a id="why"></a>
## Why it is needed

- Each study writes its own crawler. Measurement work on Nostr uses from 4 to 712 relays, over short windows, with its own code (estimate from a literature review; paper details not verified).
- Existing archives have no provenance, so replication, overlap between relays and respect for deletions cannot be measured on them.
- Services disappear. An installation of one's own depends on nobody.
- Relay monitors see little: the NIP-66 feed lists 5 Tor relays, 0 I2P and 0 Lokinet (measured 2026-12).

The test corpus was collected by an earlier crawler. Its limits came from design choices, not from Nostr, and they are the measure of what not to do again:

| Fact of the crawler of the test corpus | Value | What BigBrotr does instead |
|---|---|---|
| Events collected, 2026-03-15 to 2026-06-15 | 167,425,709 (measured) | the test corpus: the source of measured numbers, studies, load tests and fixtures, never an input of the product ([README.md#vocabulary](README.md#vocabulary)) |
| Sightings (relay, event) | 3,864,316,584 (measured); 1.62 G after the alias merge | rows of 5.38 B in ClickHouse after the alias merge (measured, whole test corpus; [data.md#sightings](data.md#sightings)) |
| Relay URLs | 19,286 on 1,969 host names (measured) | a registry with URL rules v1 and aliases ([census.md](census.md)) |
| Collection speed | 21 events/s on average: 167,425,709 events in 92 days (7,948,800 s); 224 events/s in the busiest 48 h: 38,668,488 events first seen from 2026-03-15 14:18 UTC (measured on the archive, first `seen_at` of each event); 40 relays in parallel (configured: `max_tasks` 30 clearnet + 10 Tor) | one actor per relay with a persistent socket, thousands in parallel |
| Events downloaded per event kept | 3.4 (measured) | NIP-77 first, then each missing body once ([deploy.md#sizing](deploy.md#sizing)) |
| Index inserts per row, one writer | 9 (measured) | one write chain for each epoch, of live every 2 s and of history every 10 s; the locators in the same chain ([flow.md#epoch](flow.md#epoch)) |
| Archive delay | 24 h (measured) | live p95 target 5 s |

Release: —

<a id="principles"></a>
## Principles

Thirteen rules. When two proposals conflict, the principle decides.

| # | Principle | Why | In practice |
|---|---|---|---|
| P1 | The product is the repository | The crawler of the test corpus had no known outside installer: it needed 32 GB and PostgreSQL tuned by hand. | One `compose.yaml`, `bigbrotr init`, `docker compose up -d`. A release that does not install from its documentation is not released. |
| P2 | One architecture at every size | A second small variant (LilBrotr) meant a second schema and two paths to keep alive. | Laptop and server use the same binary, engines and schema. Values in the file change, never the program. |
| P3 | Few choices, good defaults | Every key is a state that nobody tested, and a long file needs a resolver that hides what runs. | `init` asks four questions: which relays, what to store, how far back, how much memory. Every other key has one default, the value the project runs itself, with its reason next to it ([config.md#defaults](config.md#defaults)). Engines, schema, formats and protocols are the same for everyone; every other number is a written constant. |
| P4 | Every resource has a ceiling | Without a memory limit, a leak in the crawler of the test corpus reached 54 GB. | Byte permits, memory shares per role, disk thresholds. Near a ceiling history slows first, then live; never a crash from exhaustion ([flow.md](flow.md)). |
| P5 | No silent loss | Data lost without a trace makes every statistic that counts it false. | Every row has a content key: a crash or a replay repeats work, never a wrong row. A gap becomes a session with its outcome. |
| P6 | Unknown is not zero | "Relay R does not have E" and "R was not asked" look the same unless the asking is recorded. | Sessions are the only proof of coverage. Every answer separates seen, not seen in a covered window, and unknown. |
| P7 | Verify at entry, on the whole event | A verification cache in a Nostr library let forged events pass (RUSTSEC-2026-0224). | The id is computed again from the received bytes and the signature is checked before any write, also for kinds stored without content ([collect.md#verification](collect.md#verification)). |
| P8 | Every byte downloaded once | The crawler of the test corpus downloaded 3.4 events per event kept; for the full history that is 416 TB (estimate). | Ids first (NIP-77), then only the missing bodies. Signed, received and inserted times stay separate. |
| P9 | One engine, one job | The crawler of the test corpus kept data and indexes in one PostgreSQL, with 9 index inserts per row and one writer. | ClickHouse is the store of record and the read engine; PostgreSQL holds coordination (megabytes); Parquet is only an export format. No RocksDB, no DuckLake. |
| P10 | Numbers only if measured, with their status | The README, blog and tools of the crawler of the test corpus gave three different relay counts. | Documentation and output write "estimate" next to an estimate (`config check`, `init`); `init` reads the network rate from the header of the seed list, never from a constant. |
| P11 | Command line first | A command can be tested, put in a script and read in a log; a page shows only what a command already does. | Every operator flow exists as a command with `--json` before a web page shows it. The HTTP API and the web pages arrive at v0.6, on the same query core as the CLI reads of v0.4 ([web.md](web.md)). |
| P12 | No writes to Nostr without a key and consent | A test installation must not dilute the network's NIP-66 data. | BigBrotr reads. It signs NIP-66 only with the identity key (or the user's `key_file`) and an explicit setting ([nip66.md#enable](nip66.md#enable)), and NIP-85 (v0.10) only with a service key derived from a secret made on request, and an explicit setting ([nip85.md#enable](nip85.md#enable)). Signed events are pushed only to relays the operator lists, and served only by the installation's own relay interface ([What leaves and what is served](#outbound)). The write probe uses its own key, made only when the probe is turned on, and an event that expires ([census.md#write-probe](census.md#write-probe)). |
| P13 | Correct and cheap first; fresh where it is free | The owner, 2026-12-22: freshness is welcome "wherever it can be had together with a light computation and a light read"; when something must give, it is "the least important of the three". | The record and its locators are written in the epoch of the event, so a new event is readable in seconds (one of an old month can wait some minutes, [flow.md#epoch](flow.md#epoch)). Derived data (statistics, the current state) follows by jobs inside fixed limits; no delay is promised for it, and every answer from it shows its `as_of` ([statistics.md#rules](statistics.md#rules), rule 14). Work is incremental or in chunks: no statement computes over the whole record; a rebuild runs one month at a time and one table at a time. Readers cannot weigh the system down ([flow.md#reader-limits](flow.md#reader-limits)). When correctness, the cost of a read, the cost of the computation and freshness conflict, freshness gives way first, and no mechanism is added only for freshness. |

Release: v0.1

<a id="roles"></a>
## Roles

One binary, `bigbrotr`, runs as four long-running roles plus a migration step. The roles split by failure domain and resource profile, not by pipeline step, and they talk only through the two engines. Collect writes events, sightings and sessions; census writes relay state and the census tables. Collect never writes relay state.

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
  MAI -->|alerts, heartbeat, optional| W((notify and heartbeat URLs))
  CH --> SRV[serve]
  SRV --> U[web, HTTP API; later archive relay]
  CEN -->|NIP-66, optional| N
  CLI[bigbrotr CLI] --> CH
  CLI --> PG
```

| Role | Job | Main resource | Spec | From |
|---|---|---|---|---|
| `collect` | connect to relays, live and history, admit and verify events, write the record in epochs | sockets, CPU for signatures, disk writes | [collect.md](collect.md), [flow.md](flow.md) | v0.1 |
| `census` | validate candidates and keep state and health from a fresh `open` + `read`; from v0.5 also discover relay URLs, test aliases, run every check, publish NIP-66 when enabled | many short connections | [census.md](census.md), [nip66.md](nip66.md) | v0.3 (validation steps 1 to 3, health, life cycle), v0.5 (the full census) |
| `serve` | web interface and HTTP API on one port; archive relay and NIP-50 at v0.9 | reads with the `reader` limits | [api.md](api.md), [web.md](web.md) | v0.6 |
| `maintain` | compaction, alert rules with the notify and heartbeat targets, backups and `backup verify`, scrub; the statistics job per insert day and `keep` from v0.4 | batch work at low priority | [data.md](data.md), [statistics.md](statistics.md), [deploy.md#backup](deploy.md#backup), [flow.md#alerts](flow.md#alerts) | v0.3 |
| `migrate` | apply pending schema migrations, then exit | — | [deploy.md#upgrade](deploy.md#upgrade) | v0.1 |
| CLI | every operator command, the same binary; the reads use the query core from v0.4 | — | [cli.md](cli.md) | v0.1 |

A role can run alone. Monitor only (from v0.5): `init --store nothing` writes a file in which every kind is `skip`; `config env` then writes `scale: 0` for the `collect` service ([deploy.md#services](deploy.md#services)), so the plain `docker compose up -d` starts no collector, and census measures the relays that `[collect] relays` names, with `"discovered"` the whole registry ([config.md#questions](config.md#questions)). Import only: `relays = []` names no relay, so no collector starts either, and the installation serves what was imported ([config.md#which-relays](config.md#which-relays)). One `collect`, one `census` and one `maintain` run per database ([deploy.md#more-than-one-host](deploy.md#more-than-one-host)).

ClickHouse is the store of record. Pensieve archives are not an import format; JSONL of signed events is ([cli.md#import](cli.md#import)). There is no emergency lock: to stop something, stop the role, set `[census.publish] enabled = false`, or use `relay block`.

Release: per row

<a id="layers"></a>
## Layers, from far to near

| Layer | What it is | Spec |
|---|---|---|
| 1. The network | relays on clearnet and Tor (I2P and Lokinet later); their events, NIP-11 documents, certificates | [census.md#networks](census.md#networks) |
| 2. The registry | every known relay URL, canonical, with state, health, aliases and discovery source; candidates in a queue | [census.md](census.md), [data.md#postgresql](data.md#postgresql) |
| 3. Collection | one actor per relay; live subscriptions; history by NIP-77 or paged REQ; admission and verification; the dedupe map; the scheduler; sessions as proof of coverage | [collect.md](collect.md) |
| 4. Flow control | byte permits, the epoch write chain, the governor, disk thresholds | [flow.md](flow.md) |
| 5. The record | ClickHouse tables `events`, `sightings`, `sessions`, `relays` and the census tables (`transitions` from v0.5), partitioned by month, compacted by maintain | [data.md](data.md) |
| 6. Derived tables | `id_index`, `tags`, `by_time`, `by_author`, the statistics and coverage tables, the census derived tables; all rebuildable from the record | [data.md#locators](data.md#locators), [statistics.md](statistics.md) |
| 7. Reads | CLI, read-only SQL on `bb.*` views, HTTP API, web interface, export; later archive relay, NIP-50 | [cli.md](cli.md), [api.md](api.md), [web.md](web.md) |
| 8. The installation | Compose (the static binary is the CLI), one file of configuration, secrets as files, backup, upgrade, alerts | [config.md](config.md), [deploy.md](deploy.md) |

Release: —

<a id="users"></a>
## Who installs it

Seven users, derived from what comparable software is used for, what its users ask for, what the test corpus holds, and what the principles rule out. They differ on two aims: the scope of relays (one or a few, or the whole network) and what is kept. They are seven answers to the same four questions, not seven products. There is no telemetry in this field, so how common each user is stays a judgement; the design does not depend on it. The first stage that installs (v0.3) is built for the network researcher with the whole network: it is the hardest case and the product's sentence.

| # | User | Wants | Evidence | `init` flags and file edits | First full use |
|---|---|---|---|---|---|
| A | Network researcher | replication, availability, deletions, selective absence, growth of the network | a research crawl of 712 relays (Wei and Tyson, arXiv 2402.05709); the statistics dashboard of Pensieve | the default installation: `init --yes` ([example](config.md#example-default)) | v0.3 (`event`, `bigbrotr sql`); v0.4 (statistics with coverage, export); v0.5 (audit, removals by cause) |
| B | Corpus builder | a dataset of events to export (Parquet, JSONL) for search, machine learning or a dump | the open issues of Pensieve: Parquet and JSONL export, manifests, provenance of releases | the default installation; provenance stays on: it costs 10 to 15% of the bytes per event (estimate) and keeps history cheap | v0.4 (`export`) |
| C | Monitor and relay directory | which relays are alive and what they support; publish NIP-66 | nostr.watch; 55 authors published kind 10166 in 92 days (measured, test corpus) | `init --store nothing`; then `[census.publish] enabled = true` with `relays`, and `[identity]` | v0.5 |
| D | Relay operator | is my relay reachable, is its NIP-11 right, is a copy of its events safe, direct messages included | strfry issues: archival relay, retention, import from another relay; Haven and Citrine are sold on backup | `init --relay wss://my.relay --encrypted full` ([example](config.md#example-relay)); the secret files `notify_url` and `heartbeat_url` | v0.3 (copy with history, alerts); v0.5 (checks, NIP-11 conformance, NIP-66) |
| E | Community archive | keep a community's relays whole and serve them back to clients | the strfry issue "archival relay (preventing deletes)" | `init --relay <url>` once per relay, `--encrypted full` | v0.3 (collection); v0.4 (export); v0.5 (audit); v0.9 (archive relay) |
| F | Service developer | profiles, follow lists, relay lists (outbox model), a relay directory | services that index relay lists and profiles | `init --kinds 0,3,10002,10050`; `init` adds kinds 5 and 62 at `full` ([example](config.md#example-kinds)) | v0.4 (query core, current state); v0.6 (HTTP API, OpenAPI) |
| G | Personal archivist | where my notes are; keep them | the busiest issue title in a scan of strfry ("Whitelist / Blacklist pubkeys"); Haven and Citrine keep one's own notes | not served: BigBrotr collects by relay, not by author; the author filter is a later row ([What BigBrotr is not](#not)) | — |

Constraints are not users. Little disk, a shared machine, a monthly traffic cap and small memory apply to every user. They are the machine axis and never change the aim:

| Constraint | The lever | Example |
|---|---|---|
| Little disk | the time window, not the kinds: `--since`, then `keep` by size (v0.4) | [config.md#example-small-disk](config.md#example-small-disk) |
| A machine shared with other services | `--memory`: it defaults to the need, never to a share of the RAM; with less memory, fewer relays live or `--relays seeds:N` | [config.md#example-shared](config.md#example-shared) |
| A monthly traffic cap | `transfer_per_month`: it holds for live too, with fewer relays live and the others read each hour or each day; `init` and `config check` print the expected live traffic next to it | [config.md#resources](config.md#resources) |
| Small memory | the smallest supported memory is what the services need together, `"3GB"` at the default keys, which holds the best 63 relays of the seed list with their full history pool (`--relays seeds:63`), and 107 live sockets for the whole network; below it `config check` refuses, and on a machine with less available memory `init` writes nothing and exits 2 | [config.md#defaults](config.md#defaults) |

The first answer of each, with the command that gives it:

| User | First answer | Command |
|---|---|---|
| A | at v0.3, one event with its presence: the relays that served or announced it, with the coverage behind each answer; at v0.4, relays per event by kind and month, with the relays that covered the month as its denominator | `bigbrotr event <id>` (v0.3, [cli.md#event](cli.md#event)); `bigbrotr stats replication --month 2027-04` (v0.4, [cli.md#stats](cli.md#stats)) |
| B | a dated, cut export of events with their sightings | `bigbrotr export` (v0.4, [cli.md#export](cli.md#export)) |
| C | which relays are up and what they declare | `bigbrotr relay list` (v0.3, [cli.md#relay](cli.md#relay)); the published 30166 events (v0.5) |
| D | the relay seen from outside: state, health, coverage; from v0.5 checks and NIP-11 errors | `bigbrotr relay show wss://my.relay` (v0.3, [cli.md#relay](cli.md#relay)) |
| E | the events seen only on one relay, among the relays that covered the month, split by whether the author declares it | `bigbrotr sql` with the reference "question → view" (v0.4) |
| F | the relays that served an author's kind 10002, the current profile | `bigbrotr query` and `bigbrotr author` (v0.4); `GET /v1/…` (v0.6, [api.md](api.md)) |

What they do not get, by design:

- The relay operator who collects only their own relay gets no comparison with the whole network: the census measures what `[collect] relays` names ([census.md#scope](census.md#scope)). A second installation in monitor-only mode, or a public NIP-66 monitor, gives the comparison.
- "Are my events also on other relays?" without archiving those relays needs the answers to id checks (v0.8).
- One installation measures from one place. A second point of view is a second installation.
- A relay that serves direct messages only to the involved key gives them to no installation, so the copy of user D holds what the relay gives an anonymous or authenticated reader. Their absence is never claimed: they are `restricted` kinds ([collect.md#restricted](collect.md#restricted)).

Release: v0.3, v0.4, v0.5, v0.6, v0.9

<a id="first-run"></a>
## The first run and the default installation

`bigbrotr init` asks four questions: which relays, what to store of each event (`full`, `lean`, `meta`; from v0.5 also `nothing`), how far back, and how much memory. Every answer has a flag, and the summary prints the one command that repeats the answers without questions. The rule that draws the line between a question and a key, the flags and what `init` writes are in [config.md#init-rule](config.md#init-rule); the session is in [cli.md#init](cli.md#init).

Enter at every question gives the default installation, which is exactly the key defaults: the whole network (`"discovered"`; at v0.3 and v0.4 it means the relays of the seed list plus the relays the user adds, and discovery from events arrives at v0.5), every kind `full` except the encrypted kinds (`lean`) and the ephemeral kinds (`skip`), all history, provenance on, clearnet, and memory equal to the computed need. Why:

- It is the product's sentence and the v0.3 target.
- The best 20 relays give only 31.7% of the distinct events (measured on the 6 h of the first seed list; 64.8% on the test corpus, by host), so a small default is a biased sample with no relay statistics worth reading.
- With sockets computed from the relays and the bandwidth, the whole network needs about 7 GB of memory (estimate, [config.md#shares](config.md#shares)).
- `encrypted = "lean"` keeps every byte an analysis can read and drops the ciphertext, 43.5% of the raw content bytes (measured, test corpus).

On a machine that cannot hold it, `init` says so before it writes and names a narrower answer that fits (with 4 GB of RAM, the best 63 relays of the seed list at `"3GB"`); the user then narrows a choice they understand. On a machine with less available memory than `"3GB"`, `init` writes nothing and exits 2 ([config.md#detection](config.md#detection)). The word "profile" means only a Compose profile.

Release: v0.3

<a id="releases"></a>
## What each release lets a user do

The stages v0.1 to v0.10 are the groups of features; each serves one need. Order comes from dependencies only; there are no dates. The work has two phases (`DECISIONS.md`, "Build first, harden after"). Build: the features of every stage start when their dependencies are closed, whatever the stage, and no stage has a close, an exit exam or a tag. Harden: the stage v1.0 (validate) holds the reviews, every exit table ([../EXIT.md](../EXIT.md)) and every long proof. A stage name is no version. The first release is `0.1.0`, the complete product, when the last feature has merged and the gate is green; corrective releases follow in the harden phase (`0.1.1`, `0.2.0` and on), and `1.0.0` comes after it. At `0.1.0` the logical model, the physical layout and the formats are settled; at `1.0.0` they freeze ([../ARCHITECTURE.md#what-freezes](../ARCHITECTURE.md#what-freezes)). No stage before v1.0 promises kept data or an upgrade path: until `0.1.0` a schema change needs no migration path: it edits the one schema file of its engine ([data.md#fold](data.md#fold)), and a later build may drop the data and build it again. v1.0 starts the upgrade promise and is the first production install. An installation for real use starts at v1.0; an earlier build can be installed to try it, with data that a later build may drop. From v1.0 there are no patch releases; the one exception is a serious security or data-loss defect ([deploy.md#upgrade](deploy.md#upgrade)). From v1.0 an upgrade is supported from the release before only; a user who skips releases passes through each. Issues and exit criteria live in `ROADMAP.md` and `docs/EXIT.md`.

| Release | Name | After it, a user can |
|---|---|---|
| v0.1 | tracer | (developers only) collect live from 20 listed relays, verify every event, write the record, and prove it with `bigbrotr doctor --json` and an independent oracle that confirms the record |
| v0.2 | engine | (developers only) fetch history by paged REQ and NIP-77 under flow control from 200 relays, with no silent loss on a paused socket and spot checks of every history session; the logical model is built (settled at the tag `0.1.0`): columns, types, enum values, the version rule, `ins`, `src`, the meaning and statuses of sessions, relay identity (URL rules v1) |
| v0.3 | keep | install with Compose on amd64 from the documentation; answer four questions; collect live and history from every relay of the registry (the seed list and the relays the user adds) and store the data, with the minimal census (open and read health, the life cycle, the canary); back up, verify the backup and restore; see `status` and `doctor`, and get alerts at a notify URL and a heartbeat at a dead-man service; read with `bigbrotr sql` (reader user, base `bb.*` views), `event` and `relay show`, `relay list`; free space with `prune --before`. The first stage that installs from the documentation; the physical layout is built here (settled at the tag `0.1.0`). Known limit: no automatic deletion; `status` counts down to the history guard, `DiskLow` warns 14 days before, and `prune --before` frees space at once ([config.md#prune-keep](config.md#prune-keep)) |
| v0.4 | read | read with `author`, `coverage`, `stats` and `query` on the query core; the first statistics with their coverage (replication, active authors, deletions, overlap) and the current state; cite a statistic with its cut and `as_of`; `export`, and `import` of export folders and JSONL; `keep` by duration or by size |
| v0.5 | observatory | run the full census: discovery, the alias test, every check, the write probe; publish NIP-66; reach Tor relays; answer AUTH with the identity key and name the installation in `[identity]`; the audit, the removals per relay by cause and `refetch`; the second statistics set; `prune` by kind, mark, author, id and provenance; a monitor-only installation |
| v0.6 | surfaces | read through the HTTP API (resources named by the question) and OpenAPI, and the web pages with one search box for any identifier; publish an instance in public mode with its own reader user and the `proxy` Compose profile; run on arm64 |
| v0.7 | stable | rely on the `--json`, API and configuration formats (settled at the tag `0.1.0`, frozen at v1.0); verify attested releases with an SBOM; every critical mechanism outside the record path reviewed by someone who did not build it (the record path at v1.0) |
| v0.8 | analytics | read the arrival spread of events across relays, the answers of relays to id checks (two rates), deletion compliance on relays that received the request, the events that no audited holder still has, and author-selective absence with its denominators and other explanations |
| v0.9 | protocols | read and sync the archive as a Nostr relay (REQ, COUNT, NIP-77 server), and search text with NIP-50 |
| v0.10 | graph | read the follow history (follows gained and lost) and measured counts per key, relay reach (availability and latency apart, from this installation), a ranking (personalized PageRank from declared seeds, recomputable at a past cut) beside those counts, the rank from any key on request, and zap receipt amounts (unverified, with medians and the classes counted apart); export the edge tables; publish NIP-85 assertions of the floor set with a derived service key, served and, when listed, pushed |
| v1.0 | validate | install for real use and keep the data: every exit table and every long proof has passed (the 72 h and 7-day runs, the multi-month test, the full-density and scale runs, the run on the target disks, the upgrade and rollback with data kept, the restore drill at size, the seed list validated over days, the security review of the whole, the estimate check); the logical model and the physical layout are frozen; upgrades are supported from the release before; the first production install ([../EXIT.md#v1.0](../EXIT.md#v1.0)) |

Later rows, each with the event that brings it back:

| Later row | Trigger |
|---|---|
| Own MCP tools (until then the documentation shows the official ClickHouse MCP server with the reader user and the `bb.*` reference) | a user needs a tool that SQL cannot give |
| Roles under systemd with the user's own engines (the static binary stays, as the CLI) | a user cannot run Compose |
| Serve or the engines on a second host | one host is measured too small for serve beside collect |
| Opt-out by `robots.txt`; AUTH keys derived per relay | a relay operator asks |
| NIP-66 as a project-signed profile article | the NIP-66 author agrees on the form |
| Author filter in `[collect]` (the personal archive of user G) | a user asks ([collect.md#relays](collect.md#relays)) |
| DVM read gateway | a user asks for DVM access to an instance |
| LNURL lookups | a user asks for the payment data of relays |
| Multi-letter tags, client usage | a user asks |
| PoW write probes | relays that require proof of work for writes become a measurable share of the census |
| I2P and Lokinet | a measurable relay population on these networks ([census.md#networks](census.md#networks)) |
| Read replica; object storage disk | an installation outgrows one host or its local disks ([deploy.md#reserved](deploy.md#reserved)) |
| Bitmaps of sightings | a measurement shows that a direct count over sightings is too slow |
| Id-check job on paged relays | the v0.8 answers to id checks from `samples` are not enough for a user ([collect.md#audit](collect.md#audit)) |
| NIP-46 remote signing | a publisher of NIP-66 or NIP-85 will not keep the key on the host |
| The recipe "two points of view": two export folders side by side in DuckDB, over the relay-months that `ok` sessions of both cover: relays known by one or both, health at the same time, events seen by both, by one, and "A saw it on R, B covered R with the same access and did not", never the sightings of both as one count | a user imports the export of a second installation |
| NIP-45 HyperLogLog (`hll`) in the `COUNT` answers of the archive relay for `{"kinds":[3],"#p":[…]}` and `{"kinds":[7],"#e":[…]}` | a client developer asks to merge the counts of an archive with those of other relays |

Release: per row

<a id="outbound"></a>
## What leaves and what is served

Everything that leaves the installation, and everything it serves, with the key that signs, the setting that turns it on and its default. Nothing else leaves the host but DNS questions: for the hosts of these rows, and for a Compose service that is stopped ([security.md#outbound](security.md#outbound)).

| What | Direction | Signed by | Turned on by | Default | From |
|---|---|---|---|---|---|
| Reads: `REQ` and NIP-77 to relays, NIP-11 and directory GETs | out | — (the `User-Agent` `bigbrotr/<version> (+https://bigbrotr.com/operators)`, with `[identity] contact` when set) | collect, census | on | v0.1; NIP-11 v0.5 |
| AUTH (NIP-42) | out | the identity key | `[collect] auth = "on"` | off | v0.5 |
| The write probe: test events to the probed relay; the kind 0 of the probe key only to `[census.publish] relays`, while NIP-66 publication is on | out | the probe key | `[census] write_probe = true` | off | v0.5 |
| NIP-66: 30166, 10166, the kind 10002 and kind 0 of the signing key | out (pushed) and served | the identity key or `[census.publish] key_file` | `[census.publish] enabled = true`; pushed to `[census.publish] relays`; served from v0.9 with `"relay"` in `[serve] surfaces` | off; no relay | v0.5; served v0.9 |
| NIP-85: 30382 of the floor set, kind 5 on leaving it, the kind 0 of the service key; at the end of a view a last kind 0 and one kind 62 ([nip85.md#signing](nip85.md#signing)) | out (pushed) and served | the service key of the view, derived from `nip85_key` | `[rank.publish] enabled = true` with `[rank] seeds`; pushed to `[rank.publish] relays`; served with `"relay"` in `[serve] surfaces` | off; no relay | v0.10 |
| Alerts, heartbeat, backup to S3, the upgrade check | out | — | the secret files `notify_url`, `heartbeat_url`; `BIGBROTR_BACKUP_URL`; `bigbrotr upgrade` | off | v0.3 |
| The certificate request of the `proxy` profile, with the public name of the installation | out, to an ACME server | — | `COMPOSE_PROFILES=proxy` in `.env` | off | v0.6 |
| The CLI | served on the host | — | always | on | v0.1 |
| SQL (`bigbrotr sql`, the reader user, `bb.*` views) | served on the host | — | always | on | v0.3 |
| Export (Parquet, JSONL) | files on the host | the identity key signs `MANIFEST.sig`, when its file exists ([data.md#export](data.md#export)) | `bigbrotr export` | on request | v0.4 |
| The HTTP API (`/v1`) | served | — | `"api"` in `[serve] surfaces`; `[serve] access` | on; `private` (a token) | v0.6 |
| The web pages | served | — | `"web"` in `[serve] surfaces`; `[serve] access` | on; `private` | v0.6 |
| The relay interface: the archive (read-only) and own events | served | own events keep the signature of their publication | `"relay"` in `[serve] surfaces`; `[serve] access` | on; `private` | v0.9 |

The same table is on the documentation page "What this installation sends and serves".

Release: per row.

<a id="not"></a>
## What BigBrotr is not

| It is not | Why | Instead |
|---|---|---|
| A relay | It accepts no events. The archive relay (v0.9) is read-only: an EVENT gets `OK false`. | A real relay (strfry, nostr-rs-relay), which BigBrotr can then archive. |
| A client | It shows no feeds or conversations. The web interface shows relays, events, provenance and coverage. | A Nostr client, which can read from the archive relay. |
| A personal archive of one's own notes | It collects by relay, not by author; the author filter is a later row. | A personal relay that imports and backs up one's own notes (Haven, Citrine), which BigBrotr can then archive as one relay ([config.md#example-relay](config.md#example-relay)). |
| A service | No instance hosted for a user, no account, no cloud. | The user's own installation. |
| A cluster | One host, vertical scaling. | Many independent installations for more points of view. |
| A spam or moderation filter | At entry only the signature and the user's filters (relays, kinds, levels) decide. Ranking (v0.10) is a calculation, not a filter. | Lists and reputation in clients; `relay block`. |
| A decryptor | Encrypted kinds are stored without the ciphertext (`lean`, the default) or as they arrive (`encrypted = "full"`). Never decrypted. | — |
| A writer to Nostr on the user's behalf | It signs only NIP-66, with the identity key, and from v0.10 NIP-85, with a derived service key; each only with an explicit setting, pushed only to listed relays. | [What leaves and what is served](#outbound) |
| A settings panel | Configuration is one TOML file; run-time state changes through the CLI. The web interface writes nothing. | `bigbrotr config check`, git on the file |
| A box of knobs | Four questions; every other key has one default with its reason; everything else is a written constant. | An issue, if a constant does not suit everyone. |
| A Nostr library | The crates serve the product; their interfaces are internal. | The crates nostr, negentropy and similar. |
| A general monitoring system | It evaluates its own alert rules and posts them to one URL; it draws no graphs of machines. | Prometheus, Grafana (the optional `observe` profile). |

Release: —

<a id="out-of-scope"></a>
## Outside the product

The project does not do these six things. Next to each, what the product still does, because the user runs it for their own instance.

| The project does not | The product still |
|---|---|
| run a data service for others: an instance for a user, hosted data, a promise to be there | serves nobody by itself, and lets a user publish their own instance read-only (`[serve] access = "public"`, [api.md#access](api.md#access)). The project runs one public installation of its own, with the release that everybody installs (not there yet: [The observatory](#observatory)) |
| publish datasets or mint identifiers | writes export files to the user's disk ([cli.md#export](cli.md#export)) |
| write privacy policies or legal texts | collects only public events; the user chooses relays and kinds |
| handle removal requests or keep suppression lists | marks NIP-09 deletions at read time; lets the user block a relay and `prune` rows |
| write a crawl policy for relays (terms, opt-out handling) | sends a fixed `User-Agent` that names BigBrotr, its version and the operators page, plus the user's contact when `[identity] contact` is set; the operators page says what BigBrotr asks, how often, and how to rate-limit or block it ([config.md#identity](config.md#identity)). The project cares for one list only, its own default seeds: a relay operator who asks leaves them (`config/seeds-exclude.txt`, read by the seed refresh, which never adds such a relay back, [census.md#seeds-exclude](census.md#seeds-exclude)). That file is not a suppression list for installations: an installation that already knows the relay, or finds it by discovery, still reads it, and the operator blocks it as the operators page says |
| plan the owner's servers, disks or network | is tested on a staging instance on the development VM ([deploy.md#staging](deploy.md#staging)); the v1.0 exit names a disk class, not a machine, and the first production install is an owner step of v1.0 |

A web interface that a user hosts for their own instance is a product feature, not a data service.

Release: —

<a id="artefacts"></a>
## Release artefacts

| Artefact | From |
|---|---|
| Image `ghcr.io/bigbrotr/bigbrotr:<version>` for amd64, pinned by digest | v0.3 |
| `compose.yaml`, which holds the digest of every image it starts, its own and the engines' ([deploy.md#compose-yaml](deploy.md#compose-yaml)) | v0.3 |
| Static binary for Linux x86_64, used as the CLI (for example `bigbrotr sql` from another machine) | v0.3 |
| `config/seeds.txt` inside the image, refreshed by a reviewed pull request before each release; a release fails when it is older than 60 days ([census.md#sources](census.md#sources)) | v0.3 |
| `SHA256SUMS` | v0.3 |
| The OpenAPI document, generated from the code and published in the documentation ([api.md#openapi](api.md#openapi)) | v0.6 |
| Image and static binary for arm64 (aarch64) | v0.6 |
| SBOM and signed build attestations ([deploy.md#signed-releases](deploy.md#signed-releases)) | v0.7 |
| `install.sh`, the script of the short line; the site serves the one of the newest release as `/install` ([deploy.md#one-line](deploy.md#one-line)) | v0.10 |

Release notes have four sections: what you can do now, upgrade, measured, known limits ([deploy.md#upgrade](deploy.md#upgrade)). A release that changes the list of encrypted kinds names it under upgrade ([config.md#encrypted](config.md#encrypted)).

Release: v0.3, v0.6, v0.7, v0.10

<a id="smaller-outputs"></a>
## Smaller outputs

**Documentation site.** Markdown in `docs/guide/` of this repository, built to a static site in the project style on GitHub Pages. The command and configuration references are generated from the binary, and one page shows every reference screen of the terminal ([cli.md#reference-screens](cli.md#reference-screens)). Every command shown in the documentation runs in a test: the docs job of `pages.yml` types the blocks of the pages, in the order of the site, on installations of the image of the commit, from the first command to the removal, with no relay in reach, and compares the folder of the short line with that of the long one (`docs/guide/check` holds the rules of a block). The answer of each HTTP example of a block is held against `openapi.json`: a status that the page does not name, or a key that is missing or has another type, fails the job with the page and the line. `README.md` shows only commands that these pages have. First version at v0.3: install, configure, operate, alerts, upgrade, and the operators page `https://bigbrotr.com/operators` that the `User-Agent` names. At v0.4: the SQL reference, one page "question → view" first, and the recipes. Until the release `0.1.0` one page builds its image from the source (`deploy/build-image`), so that every command of the pages works as written, but the short line, for which the page of the installation says what to type.

A sentence that the binary has is no text of a page: a line `<!-- meaning: stats.events -->`, `<!-- cite: stats.replication -->` or `<!-- answer: /v1/resolve -->` has in its place the definition of a statistic, the line to cite it with or the example answer of an address, which the build takes from `bigbrotr schema openapi`; so the page "How it is counted" has each definition of [api.md#res-stats-index](api.md#res-stats-index) once, and the check fails when one is missing.

<a id="site"></a>**One site, and one home for each fact.** `docs/guide/build` makes the whole site from this repository, and a page never holds a second copy of what another thing states:

| Address | Home | What holds it true |
|---|---|---|
| `/` | `docs/guide/landing.md` | it opens with what the product is, and beside it one real event: which relays had it, when, which did not, and for how many nobody knows, from the document that an installation printed (`docs/guide/example/`). Its commands are those of the guide, each command that it names parses, and a picture of a page names its day |
| `/install`, `/install.txt`, from the first public release on | `deploy/install.sh` of the tag of the newest one | the script of the short line, byte for byte the signed file of that release ([deploy.md#one-line](deploy.md#one-line)). While there is no release, the landing page shows the long line and how to build the image, and no address of the two is there |
| `/how/`, `/operators/` | `docs/guide/how.md`, `docs/guide/operators.md` | short pages with links to the specification |
| `/nip66/`, `/nip66/bigbrotr-1/`, `/nip85/1/`, `/brand/mark.png` | `docs/guide/nip66.md`, `nip66-bigbrotr-1.md` and `nip85-1.md`; `design/brand/` | an installation signs these addresses into its events ([nip66.md#monitor-identity](nip66.md#monitor-identity), [nip85.md#kind-0](nip85.md#kind-0)), so they never move. A test looks for every address of the site that a file of `crates/` names, and another one compares the tags of these pages with this specification |
| `/docs/<version>/` | `docs/guide/` and the binary of that version | above. The page of the HTTP API is drawn from the OpenAPI document, which lies beside it as a file. Until a version is released, the documents of `dev` answer at its address too, because the binary names it. A search finds one copy: each page names its copy in the newest release as its address (`canonical`), and a page that this release lacks its copy in the version that brings it |
| `/privacy/` | `docs/guide/privacy.md` | what the site and the program know of a person: no cookie, no script, no count of visitors, no telemetry. A test looks for anything that a page loads from another host |
| `/docs/` | the releases and the version in development | the menu leads here from the first release on, and before it to the documents themselves |
| the address of a page of the guide with `.md` | the source of the page | the same text as plain Markdown, for a program that reads it; its links are checked as those of the page |
| `/llms.txt`, `/sitemap.xml`, `/robots.txt` | the built site | `/llms.txt` has the summary of the landing page, then for each page of the guide its title and its first sentence; `/sitemap.xml` has each page that is its own `canonical` |
| `/blog/`, from the first post on | `docs/blog/<date>-<name>.md` | a dated post is history and is never updated. One file is the whole post: the list, the landing page and the feed (`/blog/atom.xml`) take its title and its comment `summary`; its pictures, scripts and results are in `docs/blog/<name>/` and lie beside its page as they are; a Markdown or HTML file there fails the build. While there is no post, there is no `/blog/`, and no page names it |
| `/.well-known/nostr.json`, the pictures of the profile of the project | `docs/guide/root/` | the Nostr identity `hello@bigbrotr.com` |
| `/.well-known/security.txt` | the builder | where to report a weakness (RFC 9116): the private reports of the repository, the one address that the foot of each page names too. Each build writes an end ten to eleven months ahead, so a project where nobody builds for that long says by itself that nobody may read the reports |

The foot of each page leads to the guide, the blog and its feed, the page for relay operators, the source, the licences, the reports of a weakness, the page on privacy and the ways to reach the project. A page of the guide has the list of its heads at its right in a window of 1,360 px or more, and one that is written by hand a link to edit its source.

No page of these runs a script or loads anything from another host. The guide has no search: the list of all its pages stands beside each one, and a search would be the first script of the site. The build fails on a link to a page, a file or a place that the site does not have, also in the documents of an old version, so nothing that they name goes away unseen.

**Project site and domains.** GitHub Pages serves the site at `https://bigbrotr.com/`; `www.bigbrotr.com` and the GitHub Pages address of the repository lead there. The workflow `pages.yml` builds it after each green run of `dev`, and once a month. The `User-Agent` of every build names `https://bigbrotr.com/operators`, and staging reads public relays with it: no stack of the project reads public relays while that link fails. Every text of the binary, of this specification and of the guide names a page by the one address, `https://bigbrotr.com/docs/<version>/…` ([cli.md#rules](cli.md#rules)).

**The documentation site URL.** One constant in the binary and in this specification: `https://bigbrotr.com`. Every other URL is built from it: the operators page `https://bigbrotr.com/operators` (not versioned, because relay operators follow it from the `User-Agent` of every release), the versioned reference `https://bigbrotr.com/docs/<version>/`, the alert pages `https://bigbrotr.com/docs/<version>/alerts#<kebab-name>` that the `doc` field of an alert links ([flow.md#alerts](flow.md#alerts)), and the NIP-66 method page `https://bigbrotr.com/nip66` (not versioned: the kind 0 and the 10166 of a monitor name it, [nip66.md#monitor-identity](nip66.md#monitor-identity)), the page of each extended NIP-66 format, `https://bigbrotr.com/nip66/<format>` (not versioned: a 30166 event names it in its `extension` tag, and a format never changes, [nip66.md#extended](nip66.md#extended)); the first is `https://bigbrotr.com/nip66/bigbrotr-1`, from v0.5. The `User-Agent` is `bigbrotr/<version> (+https://bigbrotr.com/operators)` ([config.md#identity](config.md#identity)).

<a id="observatory"></a>**The observatory.** `https://observatory.bigbrotr.com` is the address of the one public installation of the project: the pages and `/v1/`, open to everybody, on a machine of the owner, with `[serve] access = "public"` and the release that everybody installs. It is not there yet: #2923. It is apart from the site: the site and the way to install stand while the installation is down, an upgrade of one never touches the other, and no secret of the installation is near the site. The two look alike and each links to the other, the site only from the day when the installation answers.

**The design directory.** `design/study/system/` (tokens, components) is a build input of the web interface and of the documentation site and stays; `design/study/tools/build.py --check` checks it. This specification is the home of the product content.

**Repositories and issues.** One repository, `BigBrotr/bigbrotr`, holds code, documentation, design, plan and issues. A second repository needs three conditions at once: other users, another release rhythm, no shared build input; a new one always needs the owner's agreement. Issues live only in GitHub issues of this repository: a milestone is a stage; types Bug, Feature, Task; seven labels: `needs-owner`, `needs-time`, `blocked`, `critical`, `correctness`, `later`, and `harden` for work parked for the harden phase. An issue is ready when its dependencies are closed, whatever its stage ([../../DECISIONS.md](../../DECISIONS.md)).

| Output | Ships | Where and when | If not: the trigger |
|---|---|---|---|
| OpenAPI document | yes | generated from the code, in the documentation, v0.6 | — |
| `observe` Compose profile: Prometheus with the same alert rules as a file, for graphs | yes, optional | `deploy/observe/`, v0.3 | — |
| `proxy` Compose profile: a reverse proxy with automatic HTTPS for public mode | yes, optional | v0.6 | — |
| SQL reference and recipes: the questions of [api.md#sql-recipes](api.md#sql-recipes) and the reference analyses A01 to A08 ([api.md](api.md#reference-analyses)) | yes | `docs/guide/`, v0.4; each recipe runs in a test | — |
| How to use the official ClickHouse MCP server with the reader user | yes | `docs/guide/`, v0.4 | — |
| Replay server and load test | yes, for contributors | `crates/replay/`, `tests/load/`; not in the release image | — |
| Logo, share images | yes | `design/brand/` | — |
| Grafana dashboards | no | — | a user asks; `status`, the web status page and the alert rules cover operation |
| Client libraries | no | — | a user asks; OpenAPI generates clients |
| Crates on crates.io | no | crates are internal (`publish = false`) | a user wants a crate as a library |
| Homebrew, apt, Nix packages | no | Compose is the install path; the static binary is the CLI | a package maintainer offers to keep one |
| Helm chart, Kubernetes | no | — | a user runs Kubernetes and asks |
| Notebooks and research analyses | no | outside this project | — |

Release: v0.3 (documentation, site), v0.4 (SQL reference)

<a id="project-choices"></a>
## Project choices

| Point | Decision |
|---|---|
| Licence | `MIT OR Apache-2.0`: both licence files (`LICENSE-MIT`, `LICENSE-APACHE`) in the repository; `license = "MIT OR Apache-2.0"` in every `Cargo.toml`; one line in the contributing guide: a contribution is offered under both licences unless its author says otherwise |
| Telemetry | none, and the README says so. The only outgoing connections: to relays (WebSocket; from v0.5 also the NIP-11 and HTTP checks of their hosts), each with the `User-Agent` of [config.md#identity](config.md#identity); to the NIP-66 publication relays when publishing is on; to external directories when configured; to the backup target when set; to the notify URL (each alert on which a person must act, when it starts and when it ends) when the secret file `notify_url` exists; to the heartbeat URL (one request every 5 minutes, start value, while the status verdict is not `fail`) when the secret file `heartbeat_url` exists; to GitHub releases only during `bigbrotr upgrade`; to an ACME server from the `proxy` service only with the `proxy` profile (v0.6); and to the DNS server of the host for the names of these hosts, and of a Compose service that is stopped. The full table with what each connection sends is [security.md#outbound](security.md#outbound). The seed list and the CDN range file ship inside the image: nothing is fetched to start |
| Product language | English only: CLI output, errors, API, web interface, documentation |
| Repository language | Simple Technical English: short sentences, common words, one term per concept ([README.md#vocabulary](README.md#vocabulary)) |

Release: v0.1
