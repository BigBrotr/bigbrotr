<a id="spec"></a>
# BigBrotr specification

This folder is the specification of BigBrotr: the decided design, one version only. Issues, pull requests and agents cite it. Where code and this specification differ, one of them is a bug: fix the code, or change the specification in the same pull request.

<a id="files"></a>
## Files

| File | What it fixes |
|---|---|
| [product.md](product.md) | what the product is, for whom, the four roles, the presets, what each release lets a user do, what is outside the product |
| [collect.md](collect.md) | acquisition: actors, live, history (paged REQ, NIP-77), verification, dedupe map, scheduler, limits per relay, AUTH, Tor |
| [flow.md](flow.md) | queues, byte permits, governor, epochs and the write chain, disk thresholds, reader limits, metrics and alerts |
| [data.md](data.md) | every table and view: DDL, keys, codecs, partitions, compaction, exact counts, sizes (measured), queries |
| [statistics.md](statistics.md) | the derived statistics tables, the job per insert day, replay rules, releases |
| [census.md](census.md) | discovery, URL rules, aliases, validation, life cycle, checks, cadence, write probe, networks, geolocation |
| [nip66.md](nip66.md) | what is stored and what is published: the three layers, the monitor profile, examples, upstream proposals |
| [config.md](config.md) | `bigbrotr.toml`: every table and key, defaults, reload, levels, provenance, prune and keep, presets, `config check` |
| [cli.md](cli.md) | every command: grammar, flags, output, JSON contract, exit codes |
| [api.md](api.md) | HTTP API: resources, parameters, errors, pagination, access modes, read-only SQL, export files, archive relay, MCP |
| [web.md](web.md) | the web interface: pages, states, technology, operator view, demo snapshot |
| [deploy.md](deploy.md) | Compose install, static binary, sizing, disk thresholds, backup and restore, upgrade, more than one host, hardening, monitoring, staging |
| [security.md](security.md) | the threat model and the rules R-50 to R-56 with their tests |
| [code.md](code.md) | crates, dependency rules, interfaces between crates, errors, logs, metric names, tests, load test, replay server, gate |
| [../ARCHITECTURE.md](../ARCHITECTURE.md) | one page: what freezes, the data model, the size budget; links into this folder |

The plan (releases, issues, decisions) is in `ROADMAP.md` and `DECISIONS.md` at the root of the repository.

Release: —

Decides: —

<a id="cite"></a>
## How to cite

Cite a section by file and anchor: `docs/spec/collect.md#dedupe-map`. Every section has a stable anchor, written on the line before its heading as `<a id="dedupe-map"></a>` (GitHub keeps the `id` of an empty `a` element; it drops other heading attributes). An anchor does not change when the title changes; a new section gets a new id in lower case with hyphens. Every section ends with two lines:

- `Release: v0.3`: the release that builds it; `per row` when a table names releases per row.
- `Decides: C-COL-3, R-20`: the choice ids of the earlier design pages and the review rows that the section settles. To find where an id is settled: `grep -rn "Decides:.*C-COL-3\b" docs/spec/`.

Every number carries its status: `(measured)` with where it was measured (the corpus, the development disk), `(estimate)`, or `(start value)` for a threshold set after a real run. A line `Open:` marks a point that waits for a test or for the owner; nothing else is tentative.

Release: —

Decides: —

<a id="vocabulary"></a>
## Vocabulary

One term per concept, the same in SQL columns, API fields, CLI output, web labels and documentation.

**Events and provenance**

| Term | Definition |
|---|---|
| event | A signed Nostr event (NIP-01). Its id is the sha256 of its fields; two events with the same id are the same event. |
| body | The stored fields of an event, as its storage level allows. One per id. |
| sighting | The fact "relay R served or announced event E", with `first_seen` and the method. One row per (event, relay, method). |
| provenance | The set of sightings of an event. Configured as `all` or `off`; with `off` no sighting is written. |
| `first_seen` | The first instant BigBrotr received or saw E from R, in milliseconds (seconds for imported rows). Different from `created_at` (signed by the author) and from the insert day. |
| method | How a sighting is known: `live` (arrived on a live subscription), `req` (served on a history request), `neg` (announced in a NIP-77 set), `import` (from an import). |
| insert day (`ins`) | The UTC day a row was written. The only time axis that moves forward; statistics, exports and backups are cut by it. |
| storage level | How much of a kind is stored: `full` (everything), `lean` (no content; tags and signature stay), `meta` (id, author, kind, time), `skip` (not stored). |
| kind class | `regular`, `replaceable`, `addressable` or `ephemeral`, as NIP-01 defines by kind number. Ephemeral kinds are always `skip`. |
| class 1 kind | A kind with encrypted or opaque content (4, 334, 445, 1000, 1059, 30078, 31234), stored in its own partitions ([data.md#class-1](data.md#class-1)). |
| admission | The check at entry: size and shape, the id computed again, the signature, the filters, the dedupe map. Only an admitted event reaches the writer. |
| rejected | A message that fails admission. It leaves no row, only a counter per relay and reason. |

**Relays**

| Term | Definition |
|---|---|
| relay | A canonical URL with its path, under URL rules v1. `ws://h` and `wss://h` are two relays. An internal id, never reused. |
| host | The host name of a relay URL. Host-level checks (DNS, TLS, address, location) run once per host or address. |
| alias | An address proved to be a copy of another relay on the same scheme, host and port. Recorded, never connected, never measured, no sightings. |
| registry | The list of known relays with state, health, aliases and discovery source, in PostgreSQL. |
| candidate | A URL found but not yet validated, in the candidate queue: `waiting` or `expired`. A candidate is not a relay. |
| state | What BigBrotr does with a relay: `active`, `dormant`, `alias`, `blocked`. Only the user sets `blocked`. |
| health | What the last census rounds say about an `active` relay: `up`, `flaky`, `down`, `unknown`. |
| relay class | How history is asked from a relay: `nip77`, `paged`, `live` (no history). Found by the probe. |
| network | `clearnet`, `tor`, `i2p`, `loki` (the NIP-66 `n` values); `import` for placeholder relays of an import. |
| check | One measurement of a relay or host in a round (`open`, `read`, `write`, `stored`, `retained`, `nip11`, `http`, `dns`, `ssl`, `net`, `geo`), with a status (`ok`, `fail`, `skip`, `unknown`) and a reason from a closed list. |
| round | One pass of the census checks over the relays due at that time. |
| canary | A few known relays and DNS checked each round, so a local network fault is `unknown`, not a relay fault. |

**Collection and flow**

| Term | Definition |
|---|---|
| actor | The task in collect that owns the sockets of one relay. |
| session | A period of collection from one relay with a method, a filter, a window, an access (`anon`, `auth`) and a status (`ok`, `interrupted`, `saturated`, `refused_auth`, `refused_age`, … the list in [collect.md#sessions](collect.md#sessions)). The only proof of coverage. |
| coverage | For a relay, a window and a set of kinds: an `ok` session covers it. Outside coverage, presence is unknown. |
| audit | A NIP-77 history pass over windows already covered, on a schedule, to find events added to a relay or gone from it ([collect.md#audit](collect.md#audit)). |
| transition | A `gone` (the relay no longer has event E) or `back` (it has E again) row, written only by an `ok` audit session. |
| presence: `served` · `announced` · `absent` · `unknown` | The four answers to "did relay R have event E at time T" ([data.md#presence](data.md#presence)). `served`: a `live`, `req` or `import` sighting. `announced`: only `neg` sightings. `absent`: not seen in a covered window, or a `gone` transition; always shown with its proof. `unknown`: anything else; unknown is not zero. |
| dedupe map | The in-memory map of ids admitted in the last 48 h, so a copy costs one id check, not a second write. |
| epoch | One step of the write chain: every 2 s everything admitted is written to ClickHouse in a fixed order, then committed in one PostgreSQL transaction, then acknowledged ([flow.md#epoch](flow.md#epoch)). |
| governor | The loop that every 10 s reads the engine and the disk and sets the history credit. |
| credit | The share of history work the governor allows now, from 0 to 100%. |
| wanted | Ids announced by NIP-77 whose body is not fetched yet. |

**Data and reads**

| Term | Definition |
|---|---|
| record | The ClickHouse tables that hold the facts: `events`, `sightings`, `sessions`, `transitions`, `relays` and the census tables. Backed up; never rebuilt. |
| derived table | A table built from the record (`id_index`, `tags`, `by_time`, `by_author`, the statistics tables). Rebuildable. |
| statistics table | A derived table of counts, built by the job per insert day. |
| compaction | The maintain job that merges a partition so duplicate rows from replays disappear. |
| `bb.*` views | The documented, exact public views. Public counts go through them, never through `count()` on a record table. |
| query core | The one code path that turns a request into engine queries, used by the CLI reads, the API, the web interface, the archive relay and MCP. |
| access mode | Who may read serve: `loopback`, `token`, `public`. |

**Installation and operation**

| Term | Definition |
|---|---|
| role | One of the four long-running modes of the binary: `collect`, `census`, `serve`, `maintain`. |
| preset | The starting file that `init` writes, by machine size: `small`, `medium`, `large`. |
| Compose profile | A set of optional Compose services (`census`, `serve`, `tor`, `observe`, `cli`). Never called "preset". |
| share | The part of `memory` given to each process after the fixed parts: ClickHouse 62%, collect 28%, serve 7%, PostgreSQL 3%. |
| backup | An incremental copy of the record, the statistics tables and the PostgreSQL dump to `BIGBROTR_BACKUP_URL`. |
| restore drill | A restore into a scratch database that checks counts and then drops it. |
| export | A folder of Parquet or JSONL files with a manifest written last, cut by insert day. Not a backup. |
| prune | The explicit command that deletes rows. The configuration file never deletes. |
| keep | The optional key that removes whole months older than a duration and leaves a `removed` marker. Off by default. |
| migration | A numbered, forward-only schema change: `online` (runs at start) or `heavy` (rewrites data; needs `--confirm`). |
| monitor key · probe key · AUTH key | Three separate key files: NIP-66 publication, the write probe, NIP-42 AUTH. None is the user's personal key. |

Release: v0.1

Decides: C-PRD-9, C-PRD-10, C-PRD-11, C-PRD-12, C-PRD-13, C-PRD-14, C-PRD-15, C-PRD-16
