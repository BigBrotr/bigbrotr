<a id="spec"></a>
# BigBrotr specification

This folder is the specification of BigBrotr: the decided design, one version only. Issues, pull requests and agents cite it. Where code and this specification differ, one of them is a bug: fix the code, or change the section that the issue cites in the same pull request with a `Spec change:` line. A settled or frozen item ([../ARCHITECTURE.md#what-freezes](../ARCHITECTURE.md#what-freezes)) or a `DECISIONS.md` row is never changed this way: the pull request stays a draft with a `Spec conflict: <anchor>: <reason>` line, and the planner decides ([../../AGENTS.md](../../AGENTS.md)).

<a id="files"></a>
## Files

| File | What it fixes |
|---|---|
| [product.md](product.md) | what the product is, the seven users and the constraints that are not users, the four roles, the first run and the default installation, what each release lets a user do, what is outside the product |
| [collect.md](collect.md) | acquisition: actors, live, history (paged REQ, NIP-77), verification, dedupe map, scheduler, limits per relay, AUTH, Tor |
| [flow.md](flow.md) | queues, byte permits, governor, epochs and the write chain, disk thresholds, reader limits, metrics and alerts |
| [data.md](data.md) | every table and view: DDL, keys, codecs, partitions, compaction, exact counts, sizes (measured), queries |
| [statistics.md](statistics.md) | the derived statistics tables, the job per insert day, replay rules, releases |
| [census.md](census.md) | discovery, the seed list, URL rules, aliases, validation, life cycle, checks and their rhythm, write probe, networks, geolocation |
| [nip66.md](nip66.md) | what is stored and what is published: layer 1 (base tags), layer 2 (outcome tags), the opt-in extended tags, the monitor's own events, examples, the upstream proposal |
| [nip85.md](nip85.md) | the NIP-85 assertions of the ranking: the derived service key, the tags and their counts, the floor set, signing on change, served and pushed as own events |
| [config.md](config.md) | `bigbrotr.toml`: the rule of a default and every default with its reason, the line between `init` and the file (the four questions, the flags), every table and key, levels and the `encrypted` storage group, provenance, prune and keep, constants, `config check`, five example files |
| [cli.md](cli.md) | every command: grammar, flags, output, JSON contract, exit codes |
| [api.md](api.md) | HTTP API: resources, parameters, errors, pagination, access modes, read-only SQL, export files, archive relay |
| [web.md](web.md) | the web interface: pages, states, technology, operator view, demo snapshot |
| [deploy.md](deploy.md) | Compose install, the static binary as the CLI, sizing, disk thresholds, backup, verify and restore, upgrade, hardening, monitoring, staging |
| [security.md](security.md) | the threat model and its rules with their tests |
| [code.md](code.md) | crates, dependency rules, interfaces between crates, errors, logs, metric names, tests, load test, replay server, gate |
| [../ARCHITECTURE.md](../ARCHITECTURE.md) | one page: what freezes, the data model, the size budget; links into this folder |

The plan (releases, issues, decisions) is in `ROADMAP.md` and `DECISIONS.md` at the root of the repository; the exit tables are in `docs/EXIT.md`.

Release: —

<a id="cite"></a>
## How to cite

Cite a section by file and anchor: `docs/spec/collect.md#dedupe-map`. Every section has a stable anchor, written on the line before its heading as `<a id="dedupe-map"></a>` (GitHub keeps the `id` of an empty `a` element; it drops other heading attributes). An anchor does not change when the title changes; a new section gets a new id in lower case with hyphens. Every section ends with one line, `Release: v0.3`: the release that builds it; `per row` when a table names releases per row.

Every number carries its status: `(measured)` with where it was measured (the test corpus, the development disk), `(estimate)`, or `(start value)` for a threshold set after a real run. A line `Open:` marks a point that waits for a test or for the owner; nothing else is tentative.

<a id="claims"></a>
**A published number says what was measured, and its name claims no more.** Every number, label and state that a surface publishes passes three tests:

1. **The name survives a reader who knows Nostr.** Clients send events to relays; relays do not fetch them from each other. A relay may drop what the NIPs let it drop (an older version of a replaceable event, a deleted event, an expired event, events past its retention). One installation is one point of view.
2. **A statement that a relay holds, lacks or is late on an event is made only on events the relay was expected to hold:** events whose author declares the relay ([statistics.md#write-relay-span](statistics.md#write-relay-span)), inside a window that a session covered, and not removed for a cause that the NIPs allow ([statistics.md#removal-causes](statistics.md#removal-causes)).
3. **The denominator is a count of things, it has a name, and it is shown with the number.**

Words that assert intent or value ("censorship", "mirror", "quality", "cannot be replaced", "dead", "on purpose", "loses data") are not used for a measurement.

The stages that `Release:` lines name, each for one need ([product.md#releases](product.md#releases)). v0.1 to v0.10 are build stages, the groups of features: a feature starts when its dependencies are closed, whatever its stage, and no stage after v0.1 has a close, an exit exam or a tag of its own. None keeps data for the next. At the tag `0.10.0`, when the last feature has merged, the logical model, the physical layout and the formats are settled. v1.0 is the harden phase: it judges every exit table, holds every long proof, and is the first release for real use (the tag `1.0.0`):

| Release | Name | The need it serves |
|---|---|---|
| v0.1 | tracer | a verified record that an independent oracle confirms (developers) |
| v0.2 | engine | history and flow control on 200 relays; the logical model (developers) |
| v0.3 | keep | the first stage that installs from the documentation: install, collect every relay of the registry (the seed list and the relays the user adds), back up and restore; the physical layout |
| v0.4 | read | the query core, statistics with coverage, export and import, `keep` |
| v0.5 | observatory | the full census, NIP-66, Tor, AUTH, the audit and `refetch` |
| v0.6 | surfaces | the HTTP API, the web pages, public mode, arm64 |
| v0.7 | stable | `--json`, API and configuration formats to rely on, attested releases |
| v0.8 | analytics | arrival spread, answers to id checks, deletion compliance, events no audited holder still has, author-selective absence |
| v0.9 | protocols | the archive relay and NIP-50 |
| v0.10 | graph | follow history, counts per key, relay reach, zap receipt amounts (unverified), ranking, NIP-85 |
| v1.0 | validate | every long proof, both freezes, the start of the upgrade promise, the first production install |

Release: —

<a id="no-trail"></a>
## Nothing built on the way leaves a trail

Only the product at v1.0 counts. Before v1.0 a change replaces what it changes, in the same pull request, with every consumer: code, tests, documents, examples and this specification. Nothing is kept for an earlier stage: no alias of an old name, no reader of an old format, no flag for an old behaviour, no second path to the same result. No stage before v1.0 keeps data ([deploy.md#upgrade](deploy.md#upgrade)), so no stage needs any of these.

Every version mark is 1 until v1.0. Before v1.0 a change edits the definition of version 1; the marks exist for changes after v1.0. A sentence of this specification that makes a change "the next version" speaks of a change after v1.0. A new mark gets a row in this table in the pull request that adds it:

| Mark | What it names | Pattern that the test reads |
|---|---|---|
| document name | each `--json` and API document, the export manifest, the reports of the load test and the crash drill ([api.md#documents](api.md#documents), [code.md#load-report](code.md#load-report)) | `bigbrotr\.[a-z0-9_.]+/(\d+)`, `loadtest/(\d+)(?:[^\d-]\|$)`, `crash-drill/(\d+)(?:[^\d-]\|$)` |
| committed schema file | the JSON Schema of a settled document ([code.md#migrations](code.md#migrations)) | `schemas/[a-z0-9_.]+-(\d+)\.json` |
| API path prefix | `/v1` ([api.md#versioning](api.md#versioning)) | ``(?:^\|[\s"'`(])/v(\d+)\b`` |
| URL rules | `norm_version` ([census.md#url-rules](census.md#url-rules)) | `norm_version\s*=\s*(\d+)`, `URL rules v(\d+)` |
| NIP-11 conformance rules | `rule_version` ([census.md#nip11-rules](census.md#nip11-rules)) | `rule_version"?\s*[:=]\s*(\d+)`, `conformance rules v(\d+)` |
| check definition | `checks.method` ([census.md#checks](census.md#checks)) | `(?:census\|collect)-v(\d+)` |
| alias method | `relay.alias_method` ([census.md#alias-test](census.md#alias-test)) | `live-v(\d+)` |
| search analyzer | the index and query analysis ([api.md#search](api.md#search)) | `[Aa]nalyzer(?:[ _]\|::)v(\d+)` |
| NIP-66 extended format | the label `bigbrotr-1` ([nip66.md#extended](nip66.md#extended)) | `bigbrotr-(\d+)` |
| rank algorithm | `rank_runs.algorithm` and the NIP-85 service key ([nip85.md#service-key](nip85.md#service-key)) | `algorithm (\d+)`, `ALGORITHM: u8 = (\d+)` |

The schema follows the same rule: each engine has one schema file, which a schema change edits in place until the tag `0.10.0` ([data.md#fold](data.md#fold)).

**The check.** The gate test `schema::no_trail` ([code.md#migrations](code.md#migrations)) reads this section and checks the files of the product, each check in the paths that it names:

1. Each engine has the migration file `0001_record.sql`, and every other migration file is in the test's list of files added after the tag `0.10.0`. The list is empty until that tag; the pull request that adds such a file adds it to the list. `0001_record.sql` has no statement for an earlier state of the schema: no statement starts with `ALTER TABLE`, `DROP` or `RENAME`, read statement by statement with no comment ([data.md#fold](data.md#fold)).
2. No pattern of the table captures a number above 1. The test reads each pattern as its cell writes it, with `\|` read as `|`, in the syntax of the `regex` crate ([code.md#dependencies](code.md#dependencies): no look-around), one line at a time. A row whose patterns match nothing fails too, so a mark that goes also leaves the table. It reads only the paths of the product (`crates/*/src/`, `crates/*/schemas/` with the names of its files, `crates/jobs/sql/`, `migrations/`, `config/`, `deploy/`, `compose.yaml`, `docs/spec/`), and the API path prefix only where the product defines or documents its own routes (`crates/query/src/`, `crates/serve/`, `deploy/`, `docs/spec/api.md`, `docs/spec/web.md`): a test, a study of `gates/` and a tool hold relay paths such as `/v2` and test inputs, which are no mark of the product.
3. No word of the `Words:` line below, case ignored. A word that ends in `-` matches at the start of a word, a word that starts with `_` at the end of an identifier, any other word at the start of an identifier. This check reads only the paths where a name belongs to the product: `migrations/`, `config/`, `deploy/`, `crates/*/schemas/` and `compose.yaml`. Why: over every file the list found 82 lines on `dev` (2026-12-22), all honest names and no trail (a local `old_events`, the ClickHouse setting `old_parts_lifetime`, the S3 call `list_objects_v2`, the word "compatible"), and none in these paths.
4. No dead code that the lint cannot see, and from the tag `0.10.0` no table that nothing reads. No `allow` and no `expect` under `crates/*/src/` names the lint `dead_code`, in any form of the attribute (alone, after other lints, with a reason, over several lines, inside `cfg_attr`), so the lint of the gate (`clippy -D warnings`, [code.md#ci](code.md#ci)) fails on a field of the configuration or the flag types that no code reads, as long as no derived trait reads the field. In the build phase a part is built before the code that reads it: the line `Dead code:` below names the files that may hold the attribute, each with the issue that uses or removes the code. The pull request of that issue takes its file off the line, and a file of the line that holds no such attribute fails. One file stays on it: the function `shipped_text` of `crates/net/src/addr/cdn.rs` runs only in the build script of the crate, which includes the file, and the binary reads the copy that the script writes. From the tag `0.10.0`, every table of the schema files is read: a `FROM` or a `JOIN` names it in SQL text under `crates/*/src/` or `crates/jobs/sql/`, or in a view or a dictionary source of the schema files; a `bb` view is an interface for SQL users and counts as read. The table check is not in the test before that tag, and #2246 adds it: in the build phase a table is built before the code that reads it (`prune_keys` and `level_raise` on 2026-12-22). No check covers a column that no code reads; the review and the simplify sweep of the close look for one.

Words: `deprecat-`, `legacy-`, `compat-`, `obsolete-`, `old_`, `_v2`.

Dead code: `crates/bigbrotr/src/alerts/rules_file.rs` (#559), `crates/bigbrotr/src/collect/scheduler/mod.rs` (#2281), `crates/bigbrotr/src/render/status.rs` (#637), `crates/net/src/addr/cdn.rs` (the build script).

A failure names the file, the line and the rule. The v1.0 exit runs the test again on the release commit ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 16).

Release: v0.2 (one schema file per engine and `schema::no_trail`, #1005)

<a id="vocabulary"></a>
## Vocabulary

One term per concept, the same in SQL columns, API fields, CLI output, web labels and documentation.

**Events and provenance**

| Term | Definition |
|---|---|
| event | A signed Nostr event (NIP-01). Its id is the sha256 of its fields; two events with the same id are the same event. |
| body | The stored fields of an event, as its storage level allows. One per id. |
| sighting | The fact "relay R served or announced event E", with `first_seen`, the method and the source `src` (`0` = this installation, `N` = the import with id N). One row per (event, relay, method, source). It always names the relay address that produced it, imports included. |
| provenance | The set of sightings of an event. Configured as `all` or `off`; with `off` no sighting is written. |
| `first_seen` | The first instant BigBrotr received or saw E from R, in milliseconds (seconds for imported rows). Different from `created_at` (signed by the author) and from the insert day. |
| method | How a sighting is known: `live` (arrived on a live subscription), `req` (served on a history request), `neg` (announced in a NIP-77 set), `import` (from an import). |
| insert day (`ins`) | The UTC day a row was written. The only time axis that moves forward; statistics, exports and backups are cut by it. |
| storage level | How much of a kind is stored: `full` (everything), `lean` (no content; tags and signature stay), `meta` (id, author, kind, time, the tags `d` and `expiration`), `skip` (not stored). In the schema `meta = 10`, `lean = 20`, `full = 30`. The same names answer the `init` store question. |
| marked event | An event that its author deleted (NIP-09) or vanished from every relay (NIP-62, `ALL_RELAYS`), or whose `expiration` passed (NIP-40). A replaced version is no marked event. `[collect] marked` is the highest level at which it is kept ([config.md#marked](config.md#marked)); a **lowered row** is its row at that level, which no later copy makes richer. |
| kind class | `regular`, `replaceable`, `addressable` or `ephemeral`, as NIP-01 defines by kind number. Ephemeral kinds are `skip` unless a rule names them by number; then they are collected live only. |
| encrypted kinds | The kinds whose content is ciphertext by their NIP (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234). The left side `encrypted` in `[collect.kinds]`, default `lean` ([config.md#encrypted](config.md#encrypted)). A storage group only: it decides what is stored, never what a session can prove, and it may grow with a release. |
| restricted kinds | The kinds that relays serve only to an authenticated party: 4, 78, 1059 and 30078 (NIP-17, NIP-78). Absence is never claimed for them, in any session, anonymous or authenticated: the installation's keys are never a party. Presence for them is `unknown` with the reason `restricted_kind`; no spot check samples them, no `gone` row is written for them, and removal statistics leave them out. Part of the logical model, so it changes only under the version rule ([collect.md#restricted](collect.md#restricted)). |
| author | A key with at least one stored event that is not a kind 1059 gift wrap (NIP-59). Every author statistic counts authors only and reads no kind 1059 event ([statistics.md#author-kind](statistics.md#author-kind)). |
| gift-wrap key | A key whose every stored event is a kind 1059 gift wrap. NIP-59 signs each wrap with a fresh random key, so such a key is not a person. Gift-wrap keys are counted apart and are in no author statistic. |
| admission | The check at entry: size and shape, the id computed again, the signature, the filters, the dedupe map. Only an admitted event reaches the writer. |
| rejected | A message that fails admission. It leaves no row, only a counter per relay and reason. |

**Relays**

| Term | Definition |
|---|---|
| relay | A canonical URL with its path, under URL rules v1. `ws://h` and `wss://h` are two relays. An internal id, never reused. |
| host | The host name of a relay URL. Host-level checks (DNS, TLS, address, location) run once per host or address. |
| alias | An address that is a copy of another relay on the same endpoint (scheme, host and port), or a `ws` address that is a copy of a `wss` relay of the same host on the default ports (the scheme pair, [census.md#scheme-pair](census.md#scheme-pair)): proved by the alias test of the census (v0.5), or declared by the user with `bigbrotr relay alias <url> --of <url>` and undone with `--none` (v0.4). Recorded, never connected, never measured. Its canonical relay is a versioned mapping that reads apply; a sighting keeps the address that produced it. |
| registry | The list of known relays with state, health, aliases and discovery source, in PostgreSQL. |
| candidate | A URL found but not yet validated, in the candidate queue: `waiting` or `expired`. A candidate is not a relay. |
| state | What BigBrotr does with a relay: `active`, `dormant`, `alias`, `blocked`. Only the user sets `blocked`. |
| health | What the last rounds say about an `active` relay, from this installation: `up`, `flaky`, `down` (unreachable from this installation), `unknown`. A round answers when the relay answered NIP-01 on a fresh connection, or a socket of this installation to it delivered; a `refused` or `limited` round never changes health ([census.md#health-evidence](census.md#health-evidence)). |
| relay class | How history is asked from a relay: `nip77`, `paged`, `live` (no history). Found by the probe. |
| network | `clearnet`, `tor`, `i2p`, `loki` (the NIP-66 `n` values); `import` for placeholder relays of an import. |
| check | One measurement of a relay or host in a round (`open`, `read`, `write`, `stored`, `retained`, `nip11`, `http`, `dns`, `ssl`, `net`, `geo`; and `live`, the deliveries of collect's sockets in a 5-min bucket), with a status (`ok`, `fail`, `skip`, `unknown`) and a reason from a closed list. |
| round | One pass of the census checks over the relays due at that time. |
| canary | A few known relays and DNS checked each round, so a local network fault is `unknown`, not a relay fault. |
| refused | The class of "the relay refused this installation": HTTP 429 or 403 on the upgrade, HTTP 503 with a `Retry-After` header, `CLOSED rate-limited:`, `CLOSED blocked:` to the live `REQ` or to the census `read`, or a rate `NOTICE`. It pauses the host for collect and census together and never changes health ([collect.md#backoff](collect.md#backoff)). One rule on every surface: "paused (rate limit)" for a run of refusals shorter than 7 days, "refuses this installation" from 7 days, `dormant` with the reason `refused-30d` from 30 days ([census.md#refusals](census.md#refusals)). |
| limited | A round in which a fresh connection to the relay failed or was refused while a socket of this installation to it delivered, or got HTTP 503 without `Retry-After` while this installation held a socket to its host. The relay answers and limits new connections: health does not change ([census.md#health-evidence](census.md#health-evidence)). |
| seed list | `config/seeds.txt`, shipped with each release: relays of the project's staging instance that are alive, answer, serve verified events, need no AUTH or payment, one URL per host, in coverage order. Its header carries the network rate, the bytes per kind, and per line the cumulative event share and the mean relays per event, which `init` reads for its estimates ([census.md#seeds](census.md#seeds)). |

**Collection and flow**

| Term | Definition |
|---|---|
| actor | The task in collect that owns the sockets of one relay. |
| session | A period of collection from one relay with a method, a filter, a window, an access (`anon`, `auth`) and one of eleven statuses: `open`, `ok`, `interrupted`, `saturated`, `refused_auth`, `refused_size`, `refused_age`, `refused`, `violation`, `budget`, `inconsistent` ([collect.md#sessions](collect.md#sessions)). The only proof of coverage. `refused`: the host pause began during the session; it covers the stretch walked and checked. `inconsistent`: a spot check found a claimed absence false; the session covers nothing. |
| socket state | Where the actor of a relay stands: `probe`, `connected`, `backoff`, `refused` (its host is paused), `revisit` (no live socket: the collect share holds no more live sockets, or the address cap; the relay gets the daily `REQ` walk of the last 48 h, [collect.md#relays](collect.md#relays)). |
| coverage | For a relay, a window and a set of kinds: an `ok` session covers it. Outside coverage, presence is unknown. Reads take it from the derived tables `coverage_month` and `coverage_span` ([statistics.md#coverage](statistics.md#coverage)). |
| audit | A NIP-77 history pass over windows already covered, on a schedule, to find events added to a relay or gone from it ([collect.md#audit](collect.md#audit)). |
| spot check · sample | A request by id that tests a claim of a session: an id the relay served before (`known`), announced (`announced`), or that another relay holds (`elsewhere`) ([collect.md#spot-checks](collect.md#spot-checks)); from v0.8 also the target of a deletion request that the relay received (`deleted_target`), which tests no claim of the session. Each id asked is one `samples` row with its claim and outcome: `served`, `not_served` or `not_checkable` ([data.md#samples](data.md#samples)), from v0.3. |
| transition · retention | What an `ok` audit session finds gone, from v0.5 ([data.md#transitions](data.md#transitions)). A `retention` row: the relay holds nothing below a `created_at` horizon in the audited window, so every sighting below it is gone. A transition: a `gone` (the relay no longer has event E inside its retained range) or `back` (it has E again). |
| removal cause | The class of a copy that is gone: `retention`, `superseded`, `deleted`, `expired` or `unexplained`, computed by the statistics job from the record. Only `unexplained` is called loss ([statistics.md#removal-causes](statistics.md#removal-causes)). |
| declared write relay | Relay R is a declared write relay of event E when the kind 10002 version of E's author that held at `created_at(E)` lists R with no marker or with `write` (NIP-65). Only the versions that this installation stored count ([statistics.md#write-relay-span](statistics.md#write-relay-span)). |
| expected on a relay | An event that relay R was expected to hold: R is a declared write relay of the event at `created_at` (or R served it before), a session on R covered its window, and no removal cause that the NIPs allow applies. A statement that a relay holds, lacks or is late on an event counts only such events; each statistic states its own further conditions ([#claims](#claims)). |
| content group | Relays whose events of a month are contained in each other both ways (containment at least 0.99 in both directions, at least 10,000 shared events, start values). A relay count is also given over distinct content groups; one-way containment joins no group ([statistics.md#overlap](statistics.md#overlap)). |
| presence: `served` · `announced` · `absent` · `unknown` | The four answers to "did relay R have event E at time T" ([data.md#presence](data.md#presence)). `served`: a `live`, `req` or `import` sighting. `announced`: only `neg` sightings. `absent`: not seen in a covered window, or gone (a `gone` transition or a `retention` horizon); always shown with its proof and `absent_as_of`, the end of the session that proves it. `unknown`: anything else, with one reason: `not_asked`, `refused`, `not_provable`, `restricted_kind` or `removed` (a window that `prune` or `keep` removed); unknown is not zero. |
| dedupe map | The in-memory map of ids admitted in the last 48 h, so a copy costs one id check, not a second write. |
| epoch | One step of the write chain: every 2 s everything admitted is written to ClickHouse in a fixed order, then committed in one PostgreSQL transaction, then acknowledged ([flow.md#epoch](flow.md#epoch)). |
| governor | The loop that every 10 s reads the engine and the disk and sets the history credit. |
| credit | The share of history work the governor allows now, from 0 to 100%. |
| wanted | Ids announced by NIP-77 whose body is not fetched yet. |

**Data and reads**

| Term | Definition |
|---|---|
| record | The ClickHouse tables that hold the facts: `events`, `sightings`, `sessions`, `samples` (from v0.3), `relays`, the census tables, `retention` (created at v0.4, rows from v0.5), `transitions` (from v0.5) and `headline_log` (from v0.4: what the installation showed on each closed day). Backed up; never rebuilt. |
| derived table | A table built from the record (`id_index`, `tags`, `by_time`, `by_author`, the statistics and coverage tables). Rebuildable. |
| statistics table | A derived table of counts, built by the job per insert day. It counts what was observed: `prune` and `keep` do not remove rows from it. |
| compaction | The maintain job that merges a partition when its part count or its known repeated rows pass a threshold. Exact reads never depend on it. |
| `bb.*` views | The documented, exact public views. Public counts go through them, never through `count()` on a record table. |
| query core | The one code path that turns a request into engine queries, used by the CLI reads (v0.4), the API and the web interface (v0.6) and the archive relay (v0.9). |
| access mode | Who may read serve: `private` (a token on every request, the default) or `public` (anonymous reads of the pages and `/v1`; a token for the rest). The peer address is never a boundary. |
| the test corpus | The data set that the project measures and tests on: 167,425,709 events (about 167 M) with their relay observations (3,864,316,584 address sightings), 2026-03-15 to 2026-06-15, collected by an earlier crawler written in Python and kept read-only on the development host (`/work/archive/bigbrotr-python-2026`). It is not part of the product and is not distributed. A number marked "measured on the test corpus" comes from it; it is also the data of the studies, bulk data for load tests and the source of fixtures, through the project tool `gates/corpus/` ([code.md#corpus-tool](code.md#corpus-tool)). |

**Installation and operation**

| Term | Definition |
|---|---|
| role | One of the four long-running modes of the binary: `collect`, `census`, `serve`, `maintain`. |
| default installation | What Enter at every `init` question gives: the key defaults, nothing else. The whole network (`"discovered"`: at v0.3 and v0.4 the seed list plus the relays the user adds; discovery from events from v0.5), every kind `full` except the encrypted kinds (`lean`), all history, provenance on, memory = the computed need ([config.md#defaults](config.md#defaults)). |
| default | The value of a key that the file does not write. One set only: the value the project runs itself, safe on the smallest supported machine, with its reason next to it. |
| Compose profile | A set of optional Compose add-ons that the operator chooses: `observe` (Prometheus for graphs), `proxy` (HTTPS for a public instance), `cli` (only for `docker compose run`) ([deploy.md#services](deploy.md#services)). `collect` and `tor` are plain services that `config env` turns on or off from `bigbrotr.toml`. The only meaning of the word "profile" besides a ClickHouse settings profile. |
| share | The part of `memory` given to each process after the fixed parts: ClickHouse 62%, collect 28%, serve 7%, PostgreSQL 3%. Inside the collect share live sockets come first; the history pool takes what remains, never less than the history floor of 20 sockets ([config.md#shares](config.md#shares)). |
| backup | An incremental copy of the record, the statistics tables and the coordination tables to `BIGBROTR_BACKUP_URL`, with a manifest. |
| backup verify | The one check of a backup: each day maintain restores one partition of the newest backup into a scratch database, compares it with the manifest and drops it ([deploy.md#backup](deploy.md#backup)). |
| export | A folder of Parquet or JSONL files with a manifest written last, cut by insert day. Not a backup. |
| prune | The explicit command that deletes rows. The configuration file never deletes. |
| keep | The optional key that removes the oldest whole months past a duration or above a size and leaves a `removed` marker. Off by default. |
| refetch | The command that makes stored rows of a kind richer after a level raise, by asking the relays that served them (v0.5). |
| migration | A numbered, forward-only schema change: `online` (runs at start) or `heavy` (rewrites data; needs `--confirm`). |
| identity key · probe key | Two key files. The identity key is the installation's one stable name: it answers NIP-42 AUTH when `auth = "on"` and signs NIP-66 when publishing is on. The probe key signs the write probe, is made only when the probe is turned on, and is never the identity key. Neither is the user's personal key ([security.md#secrets](security.md#secrets)). |
| notify URL · heartbeat URL | Two optional secret files, never in `bigbrotr.toml`: `notify_url` receives each alert when it starts and when it ends; `heartbeat_url` receives one request every 5 minutes (start value) while the status verdict is not `fail`, for a dead-man service outside the host. `config check` and `status` print `notify: on|off, heartbeat: on|off`, never a URL ([security.md#secrets](security.md#secrets), [flow.md#alerts](flow.md#alerts)). |

Release: v0.1
