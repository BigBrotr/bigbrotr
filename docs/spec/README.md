<a id="spec"></a>
# BigBrotr specification

This folder is the specification of BigBrotr: the decided design, one version only. Issues, pull requests and agents cite it. Where code and this specification differ, one of them is a bug: fix the code, or change the section that the issue cites in the same pull request with a `Spec change:` line. A `DECISIONS.md` row is never changed this way: the pull request stays a draft with a `Spec conflict: <anchor>: <reason>` line, and the planner decides ([../../AGENTS.md](../../AGENTS.md)).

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
| [web.md](web.md) | the web interface: pages, states, technology, operator view |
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

1. **The name survives a reader who knows Nostr.** Clients send events to relays; some relays copy events from others, and none has to. A relay may drop what the NIPs let it drop (an older version of a replaceable event, a deleted event, an expired event, events past its retention). One installation is one point of view.
2. **A statement that a relay holds, lacks or is late on an event is made only on events the relay was expected to hold:** events whose author declares the relay ([statistics.md#write-relay-span](statistics.md#write-relay-span)), inside a window that a session covered, and not removed for a cause that the NIPs allow ([statistics.md#removal-causes](statistics.md#removal-causes)).
3. **The denominator is a count of things, it has a name, and it is shown with the number.**

Words that assert intent or value ("censorship", "mirror", "quality", "cannot be replaced", "dead", "on purpose", "loses data") are not used for a measurement.

The stages that `Release:` lines name, each for one need ([product.md#releases](product.md#releases)). v0.1 to v0.10 are build stages, the groups of features: a feature starts when its dependencies are closed, whatever its stage, and no stage after v0.1 has a close, an exit exam or a tag of its own. None keeps data for the next. v1.0 is the harden phase: it judges every exit table, holds every long proof, and ends with the first release, `0.1.0`, for the owner's own production. A stage name is no version, and everything may change until the release `1.0.0` ([DECISIONS.md](../../DECISIONS.md#product-and-releases)):

| Release | Name | The need it serves |
|---|---|---|
| v0.1 | tracer | a verified record that an independent oracle confirms (developers) |
| v0.2 | engine | history and flow control on 200 relays; the logical model (developers) |
| v0.3 | keep | the first stage that installs from the documentation: install, collect every relay of the registry (the seed list and the relays the user adds), back up and restore; the physical layout |
| v0.4 | read | the query core, statistics with coverage, export and import, `keep` |
| v0.5 | observatory | the full census, NIP-66, Tor, AUTH, the audit and `refetch` |
| v0.6 | surfaces | the HTTP API, the web pages, public mode, arm64 |
| v0.7 | stable | the `--json`, API and configuration formats (frozen at `1.0.0`), attested releases |
| v0.8 | analytics | arrival spread, answers to id checks, deletion compliance, events no audited holder still has, author-selective absence |
| v0.9 | protocols | the archive relay and NIP-50 |
| v0.10 | graph | follow history, counts per key, relay reach, zap receipt amounts (unverified), ranking, NIP-85 |
| v1.0 | validate | the hardening, every long proof, the release `0.1.0`, the first production install |

Release: —

<a id="no-trail"></a>
## Nothing built on the way leaves a trail

Only the product at the release `1.0.0` counts. Before it a change replaces what it changes, however large, in the same pull request, with every consumer: code, tests, documents, examples and this specification. Nothing is kept for an earlier build or an earlier `0.x` release: no alias of an old name, no reader of an old format, no flag for an old behaviour, no second path to the same result. No build before `1.0.0` keeps data ([deploy.md#upgrade](deploy.md#upgrade)), so none needs any of these.

Every version mark is 1 until `1.0.0`. Before it a change edits the definition of version 1; the marks exist for changes after it. A sentence of this specification that makes a change "the next version" speaks of a change after `1.0.0`. A new mark gets a row in this table in the pull request that adds it:

| Mark | What it names | Pattern that the test reads |
|---|---|---|
| document name | each `--json` and API document, the export manifest, the reports of the load test and the crash drill ([api.md#documents](api.md#documents), [code.md#load-report](code.md#load-report)) | `bigbrotr\.[a-z0-9_.]+/(\d+)`, `loadtest/(\d+)(?:[^\d-]\|$)`, `crash-drill/(\d+)(?:[^\d-]\|$)` |
| committed schema file | the JSON Schema of a document ([code.md#migrations](code.md#migrations)) | `schemas/[a-z0-9_.]+-(\d+)\.json` |
| API path prefix | `/v1` ([api.md#versioning](api.md#versioning)) | ``(?:^\|[\s"'`(])/v(\d+)\b`` |
| URL rules | `norm_version` ([census.md#url-rules](census.md#url-rules)) | `norm_version\s*=\s*(\d+)`, `URL rules v(\d+)` |
| NIP-11 conformance rules | `rule_version` ([census.md#nip11-rules](census.md#nip11-rules)) | `rule_version"?\s*[:=]\s*(\d+)`, `conformance rules v(\d+)` |
| check definition | `checks.method` ([census.md#checks](census.md#checks)) | `(?:census\|collect)-v(\d+)` |
| alias method | `relay.alias_method` ([census.md#alias-test](census.md#alias-test)) | `live-v(\d+)` |
| search analyzer | the index and query analysis ([api.md#search](api.md#search)) | `[Aa]nalyzer(?:[ _]\|::)v(\d+)` |
| NIP-66 extended format | the label `bigbrotr-1` ([nip66.md#extended](nip66.md#extended)) | `bigbrotr-(\d+)` |
| rank algorithm | `rank_runs.algorithm` and the NIP-85 service key ([nip85.md#service-key](nip85.md#service-key)) | `algorithm (\d+)`, `ALGORITHM: u8 = (\d+)` |

The schema follows the same rule: each engine has one file of its tables, which a schema change edits in place until the tag `1.0.0` ([data.md#fold](data.md#fold)); `statistics.sql`, which makes the tables of ClickHouse that can be counted again ([data.md#statistics-file](data.md#statistics-file)), and `views.sql`, which makes what keeps no row there ([data.md#views-file](data.md#views-file)), are edited in place always.

**The check.** The gate test `schema::no_trail` ([code.md#migrations](code.md#migrations)) reads this section and checks the files of the product, each check in the paths that it names:

1. Each engine has the migration file `0001_record.sql`, ClickHouse also `statistics.sql` and `views.sql`, and every other migration file is in the test's list of files added after the tag `1.0.0`. The list is empty until that tag; the pull request that adds such a file adds it to the list. The four files have no statement for an earlier state of the schema: no statement starts with `ALTER TABLE`, `DROP` or `RENAME`, read statement by statement with no comment ([data.md#fold](data.md#fold)). None starts with `COMMENT ON`, whose words the fingerprint would count ([data.md#fingerprint](data.md#fingerprint)), and the file of PostgreSQL has no backslash, no `/*`, and `$` only in the two lines around the body of a function.
2. No pattern of the table captures a number above 1. The test reads each pattern as its cell writes it, with `\|` read as `|`, in the syntax of the `regex` crate ([code.md#dependencies](code.md#dependencies): no look-around), one line at a time. A row whose patterns match nothing fails too, so a mark that goes also leaves the table. It reads only the paths of the product (`crates/*/src/`, `crates/*/schemas/` with the names of its files, `crates/jobs/sql/`, `migrations/`, `config/`, `deploy/`, `compose.yaml`, `docs/spec/`), and the API path prefix only where the product defines or documents its own routes (`crates/query/src/`, `crates/serve/`, `deploy/`, `docs/spec/api.md`, `docs/spec/web.md`): a test, a study of `gates/` and a tool hold relay paths such as `/v2` and test inputs, which are no mark of the product.
3. No word of the `Words:` line below, case ignored. A word that ends in `-` matches at the start of a word, a word that starts with `_` at the end of an identifier, any other word at the start of an identifier. This check reads only the paths where a name belongs to the product: `migrations/`, `config/`, `deploy/`, `crates/*/schemas/` and `compose.yaml`. Why: over every file the list found 82 lines on `dev` (2026-12-22), all honest names and no trail (a local `old_events`, the ClickHouse setting `old_parts_lifetime`, the S3 call `list_objects_v2`, the word "compatible"), and none in these paths.
4. No dead code that the lint cannot see, and from the tag `1.0.0` no table that nothing reads. No `allow` and no `expect` under `crates/*/src/` names the lint `dead_code`, in any form of the attribute (alone, after other lints, with a reason, over several lines, inside `cfg_attr`), so the lint of the gate (`clippy -D warnings`, [code.md#ci](code.md#ci)) fails on a field of the configuration or the flag types that no code reads, as long as no derived trait reads the field. In the build phase a part is built before the code that reads it: the line `Dead code:` below names the files that may hold the attribute, each with the issue that uses or removes the code. The pull request of that issue takes its file off the line, and a file of the line that holds no such attribute fails. One file stays on it: the function `shipped_text` of `crates/net/src/addr/cdn.rs` runs only in the build script of the crate, which includes the file, and the binary reads the copy that the script writes. From the tag `1.0.0`, every table of the schema files is read: a `FROM` or a `JOIN` names it in SQL text under `crates/*/src/` or `crates/jobs/sql/`, or in a view or a dictionary source of the schema files; a `bb` view is an interface for SQL users and counts as read. The table check is not in the test before that tag, and #2246 adds it: in the build phase a table is built before the code that reads it (`prune_keys` and `level_raise` on 2026-12-22). No check covers a column that no code reads; the review and the simplify sweep of the close look for one.

Words: `deprecat-`, `legacy-`, `compat-`, `obsolete-`, `old_`, `_v2`.

Dead code: `crates/net/src/addr/cdn.rs` (the build script).

A failure names the file, the line and the rule. The v1.0 exit runs the test again on the release commit ([../EXIT.md#v1.0](../EXIT.md#v1.0) row 16).

Release: v0.2 (one file of tables per engine, `views.sql` and `schema::no_trail`)

<a id="vocabulary"></a>
## Vocabulary

One term per concept, the same in SQL columns, API fields, CLI output, web labels and documentation. A word that is not in this section is not a product term: it is plain English, and it must not stand for one of these concepts. `design/study/names.html` shows the same words to a person who names a field, a flag or a column.

A name of this section is the name that a surface takes. Where a built document, view or text still prints an earlier name, [api.md#names](api.md#names) lists it with the issue that changes it, with the code and its tests.

<a id="name-rules"></a>**The rules of a name.**

1. One concept has one word on every surface. A second word for the same concept is a defect.
2. A name says the meaning, not the storage key (`insert_day`, not `ins`; `import_id`, not `src`).
3. A JSON key is snake_case. A closed list has one spelling: snake_case, but for the reasons of a check and of a state, which copy the NIP-01 prefixes and keep the hyphen. A URL path, a problem type and an alert anchor are kebab-case. A CLI flag is the parameter name with `-` for `_`. An alert name is one PascalCase word.
4. A unit is the last suffix of an integer: `_ms`, `_s`, `_bytes`, `_msat`. A field of a time type, a date or a month has no suffix.
5. The axis gives the unit: the author's clock is in seconds (`created_at`, `t_from`, `t_to`, `t_min`); this installation's clock is in milliseconds (`*_ms`); a day is `YYYY-MM-DD`, a month `YYYY-MM`, both UTC.
6. `until` includes its end (NIP-01). `t_to` and `to_*` exclude theirs. `*_min` and `*_max` include both.
7. `state` is where a lasting thing stands now (a relay, a role, an alert). `status` is how a finished thing ended (a session, a check, an HTTP answer). `change` is what an audit found (a transition).
8. A relay is `relay` in each document, its own too. A reference to an event or an author has the name of the thing (`event`, `author`); inside its own document the thing has `id`, `pubkey`. In an output a relay is its URL, never a number alone.
9. `null`: no value. None exists, or it is not known; when it is not known for a known cause, `missing` names the cause. An absent key: the field does not belong to this shape, and the schema says so. `0`: a count.
10. A count has the name of the thing it counts. A part of a counted whole is `*_share`, 0 to 1. A percentile is `p50`, `p95`. A half-open range is `from_*`, `to_*`.
11. A name does not claim more than was observed. The point of view ("as this installation saw it") is said once per document, in `meaning`; it enters a name only where the name alone would state a fact about a relay or the network (`seen_on_no_other`).
12. Inside a Nostr event and a NIP-01 filter, the NIP's names win (`pubkey`, `created_at`, `authors`, `since`).
13. A label for people may differ from its field. Then the label is the `title` of the field in its schema, and nowhere else.

<a id="terms"></a>**The terms.** The columns of each table:

- **Means exactly**: the definition.
- **Field or document**: the name in JSON, in the `bb.*` views, in an export file or in the configuration file.
- **Label**: the words for people. It is the `title` of the field in its schema, so it is written once; the pages and the column heads of the CLI read it there. A CSV has the field names: it is a file for programs. "—": a person never reads the term.
- **CLI**: the head of a column, or the command word or flag.
- **Where**: A (API and `--json` documents), C (CLI text), S (SQL views), X (export files), W (web pages), F (the configuration file), L (logs, metrics, alerts), D (documentation only).
- **Rejected**: the words that were considered and refused, each with its reason.

**The installation and its parts**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| installation | one BigBrotr that a person runs: its file, its engines, its record | `cut.source`, `meta.identity` | "this installation" | — | all | "instance" (a second word); "node", "server" (a host); "we" |
| operator | the person who runs an installation; "the operator of this relay" for the other person | — | "the operator of this installation" | — | W D | "admin", "owner", "user" for this person |
| install folder | the folder that `init` writes: the file, `.env`, `secrets/`, `deploy/`, the wrapper | — | — | `init` | C D | "home", "root" |
| data folder | the one folder that holds the data of the engines | `./data` | "on ./data" | `status disk` | C D | "volume" (no named volume exists) |
| role | One of the four long-running modes of the binary: `collect`, `census`, `serve`, `maintain`. | `roles.<role>` | the role name | `collect`, `census`, `serve`, `maintain` | A C L | "service" (a Compose word: a role runs as one service), "daemon", "worker" |
| role state | where a role stands: `running`, `idle`, `paused`, `stopped`, `late`, `stale` | `roles.<role>.state` | the word, after its mark | the state column of `status` | A C W | "status" (how a finished thing ended); "down" (a health word) |
| record | The ClickHouse tables that hold the facts: `events`, `sightings`, `sessions`, `samples` (from v0.3), `relays`, the census tables, `retention` (created at v0.4, rows from v0.5), `transitions` (from v0.5), and `headline_log` and `deletion_log` (from v0.4: what the installation showed, and what the requests to delete asked for, on each closed day). Backed up; never rebuilt. | the database `bigbrotr` | "the record" | `doctor`, `prune` | S D C | "archive" (the relay interface), "database" (two engines exist) |
| derived table | A table built from the record (`id_index`, `tags`, `by_time`, `by_author`, the statistics and coverage tables). Rebuildable. | `bb.derived_state.table_name` | — | `rebuild <table>` | S C | "index", "cache" |
| statistics table | A derived table of counts, built by the job per insert day. It counts what was observed: `prune` and `keep` do not remove rows from it. | `bb.<table>` | — | `stats` | S A | "aggregate", "rollup" |
| compaction | The maintain job that merges a partition when its part count or its known repeated rows pass a threshold. Exact reads never depend on it. | — | — | — | D | "optimize", "vacuum" |
| `bb.*` views | The documented, exact public views. Public counts go through them, never through `count()` on a record table. | the database `bb` | — | `sql`, `schema docs` | S X | "public tables" |
| query core | The one code path that turns a request into engine queries, used by the CLI reads (v0.4), the API and the web interface (v0.6) and the archive relay (v0.9). | — | — | — | D | "API layer" |
| the test corpus | The data set that the project measures and tests on: 167,425,709 events (about 167 M) with their relay observations (3,864,316,584 address sightings), 2026-03-15 to 2026-06-15, collected by an earlier crawler written in Python and kept read-only on the development host (`/work/archive/bigbrotr-python-2026`). It is not part of the product and is not distributed. A number marked "measured on the test corpus" comes from it; it is also the data of the studies, bulk data for load tests and the source of fixtures, through the project tool `gates/corpus/` ([code.md#corpus-tool](code.md#corpus-tool)). | — | "measured on the test corpus" | — | D | "the old database", "the Python data" as a product path |
| export | a folder of files with a manifest, cut by insert day | `bigbrotr.export/1` (`MANIFEST.json`) | — | `export` | X C | "dump", "backup" (it is not one) |
| import run | one import, with its number | `bigbrotr.import/1`, `import_id` | "import 3" | `import <path>`, `prune --import N` | A C S X | "source" as its number |
| backup | An incremental save of the record, the statistics tables and the coordination tables to `BIGBROTR_BACKUP_URL`, with a manifest. | `bigbrotr.backup/1`, `bigbrotr.backups/1` | "last ok 3 h ago" | `backup run`, `list`, `verify` | C A | "snapshot" |
| proven · proven in part · damaged · not proven yet | What is known of a backup: every part of it passed its last proof · some did · a part failed its proof or lacks a file at the target · none has a proof. "The backup works" is said of a proven one alone ([deploy.md#proofs](deploy.md#proofs)). | `items[].trust`: `proven`, `in_part`, `damaged`, `not_proven`; `bigbrotr.backup.proof/1` | "proven in part: 12 of 112" | `backup list`, `status backup` | C | "ok", "verified" of a whole backup |
| damaged month | A month of a table that a restore could not bring back as the backup holds it: an older piece stands in its place, or it is empty until collect has asked for it again ([deploy.md#damaged-backup](deploy.md#damaged-backup)). | `damaged[]` of `bigbrotr.restore/1` | "restored, with 1 damaged month" | `restore` | C | "lost partition", "corrupt" |
| backup target | where backups go: `BIGBROTR_BACKUP_URL` | `backup.target` | "s3" | `status backup` | C A | "destination", "remote" |
| backup verify | The one check of a backup: each day maintain restores some partitions of the newest backup, one at a time, into a scratch database, compares each with the manifest and drops it ([deploy.md#backup](deploy.md#backup)). | `backup.verify {cycle_done, cycle_total, last_failure_ms, last_proven_ms, unproven}` | "last proven 12 d ago", "verified 41 of 112 partitions" | `backup verify [<id>] [--all]` | A C | "test restore", "check" (the census has checks) |
| prune · keep | The explicit command that deletes rows; the configuration file never deletes. `keep` is the optional key that removes the oldest whole months past a duration or above a size and leaves a `removed` marker; off by default. | `prune_log`, `[collect] keep` | — | `prune`, `keep` | C F | "delete", "retention" (a relay has that) |
| refetch | The command that makes stored rows of a kind richer after a level raise, by asking the relays that served them (v0.5). | `bigbrotr.refetch/1` | — | `refetch --kinds` | C | "backfill", "upgrade" (a release has the word) |
| identity key · probe key | Two key files. The identity key is the installation's one stable name: it answers NIP-42 AUTH when `auth = "on"` and signs NIP-66 when publishing is on. The probe key signs the write probe, is made only when the probe is turned on, and is never the identity key. Neither is the user's personal key ([security.md#secrets](security.md#secrets)). | `source.npub` | "npub1…" | `key show`, `new`, `import` | C A | "account", "the operator's key" |
| token | a secret that opens the API and the pages; it has a name, a quota and a scope | `secrets/serve_tokens` | the token name | `token new`, `list`, `remove`; `open` | C A W | "API key", "password" |
| scope | what a token opens: `read` or `ops` | the fourth field of a token | "read", "ops" | `token new --ops` | C A | "role" (a role is a mode of the binary), "level" |
| access mode | Who may read serve: `private` (a token on every request, the default) or `public` (anonymous reads of the pages and `/v1`; a token for the rest). The peer address is never a boundary. | `access_mode`; `[serve] access` | "private", "public" | `config check` | A F W | `access` as the field (a sighting has `access`) |
| anonymous reader | a request with no token, in `public` mode | — | — | — | A W | "guest", "visitor" as a field word |
| surface | a way to read the installation that `serve` offers: `api`, `web`, `relay` | `meta.surfaces`, `[serve] surfaces` | — | — | A F | "interface", "endpoint" |

**Events**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| event | A signed Nostr event (NIP-01). Its id is the sha256 of its fields; two events with the same id are the same event. | `event` (the signed object, always alone under this key), `bigbrotr.event/1` | "event" | `event <ref>` | all | "message", "post", "note" for every kind |
| event id | the 32-byte id | `id` (lower-case hex) | "id" | `id` | all | "hash" |
| body | The stored fields of an event, as its storage level allows. One per id. | the stored fields of `event` | — | — | S D | "copy", "payload" |
| coordinate | the name of a replaceable or addressable event: `kind:pubkey:d` | `coordinates` (filter); input `naddr1…` | "coordinate 30023:52f2…:attic-log" | `event <ref>`; the line `coordinate` | A C W | `addresses`, "address" (a network address has the word) |
| author | A key with at least one stored event of another kind than those that one-time keys sign (445 and 1059, the mark `one_time_key` of [data.md#kind-registry](data.md#kind-registry)). Every author statistic counts authors only and reads no event of these kinds ([statistics.md#author-kind](statistics.md#author-kind)). | `pubkey`; `authors`; `bigbrotr.author/1` | "author"; "Keys that signed an event" for the count | `author <key>`, `--authors` | all | "user", "account", "person", "profile" |
| one-time key | A key whose every stored event is of a kind that a fresh random key signs each time: a gift wrap (1059, NIP-59) or a group message (445, NIP-EE). Such a key is not a person. One-time keys are counted apart and are in no author statistic. | `one_time_key`, `one_time_keys` | "one-time keys are counted apart" | — | A W S | "gift-wrap key", "anonymous key", "burner" |
| kind | the kind number of an event | `kind`; `kinds` (a list) | "kind 1" | `--kinds 1,6,7` | all | `--kind` for a list |
| kind class | `regular`, `replaceable`, `addressable` or `ephemeral`, as NIP-01 defines by kind number. Ephemeral kinds are `skip` unless a rule names them by number; then they are collected live only. | `class` in `config check` | the word | `config check --kinds` | C | "type" |
| family (of kinds) | the group of a kind in the kind registry ([statistics.md](statistics.md)) | `family` | the family name | `--family` | A W | "category", "type" |
| kind registry | the shipped list that names each kind, its NIP and its family ([data.md#kind-registry](data.md#kind-registry)) | `bigbrotr.kinds/1` (`GET /v1/kinds`); `bb.kind_day` | "Kinds" | `kinds` | A C W S | "kind table", "catalogue" |
| note · reply | an event of kind 1 · a note that replies (the test of [statistics.md#author-counts](statistics.md#author-counts)): `replies` is a part of `notes` | `notes`, `replies` (`counts`) | "note", "reply" | — | A W | "post" (a client word; the NIP-85 tag keeps `post_cnt`) |
| storage level | How much of a kind is stored: `full` (everything), `lean` (no content; tags and signature stay), `meta` (id, author, kind, time, the tags `d` and `expiration`), `skip` (not stored). In the schema `meta = 10`, `lean = 20`, `full = 30`. The same names answer the `init` store question. | `level` | "kept", "kept without content", "not kept", with the word beside it | `level` | all | "tier", "mode"; "truncated", "redacted" (they state intent) |
| encrypted kinds | The kinds whose content is ciphertext by their NIP (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234). The left side `encrypted` in `[collect.kinds]`, default `lean` ([config.md#encrypted](config.md#encrypted)). A storage group only: it decides what is stored, never what a session can prove, and it may grow with a release. | `[collect.kinds] encrypted` | "encrypted kind" | `init --store` | F W D | "private", "DM" |
| restricted kinds | The kinds that relays serve only to an authenticated party: 4, 78, 1059 and 30078 (NIP-17, NIP-78). Absence is never claimed for them, in any session, anonymous or authenticated: the installation's keys are never a party. Presence for them is `unknown` with the reason `restricted_kind`; no spot check samples them, no `gone` row is written for them, and removal statistics leave them out. Part of the logical model, so it changes only under the version rule ([collect.md#restricted](collect.md#restricted)). | reason `restricted_kind` | "restricted kind" | — | A W D | "private" |
| mark | a fact about an event that comes from another event or from the clock | `marks`; the point up to which the requests are in them: `marks_as_of_ms` (one event, an instant), `marks_to` (a page, an insert day) | — | — | A S X | "flag", "status" |
| deletion requested | a valid kind 5 of the same author names the event (NIP-09) | `marks.deletion_requested`; `deletion_request {id, created_at}` | "The author asked to delete it on D" | "deletion requested" | A S X W C | `deleted` (the event is stored and shown); "retracted", "removed" |
| vanish requested | a kind 62 of the author covers the event (NIP-62) | `marks.vanish_requested`; `vanish_request` | "The author asked to vanish on D" | "vanish requested" | A S X W C | `vanished` |
| expired · replaced | a NIP-40 `expiration` in the past · a newer version of the coordinate exists | `marks.expired`, `marks.replaced` | "expired", "replaced" | the same | A S X W C | — |
| marked event | An event that its author asked to delete (NIP-09) or whose author vanished from every relay (NIP-62, `ALL_RELAYS`), or whose `expiration` passed (NIP-40). A replaced version is no marked event. It is kept as any other until the operator runs `prune --marked --to lean\|meta` ([config.md#marked](config.md#marked)); a **lowered row** is its row at that level, which no later copy makes richer. | `marks` | "content not kept: the author asked to delete this event" | `prune --marked` | A C W D | "deleted event" (it is stored and shown); "tombstone" (a store word) |
| version | one stored event of a coordinate | `versions` (a count) | "current version of 3" | the same | A C W | "revision" |
| verified | the id was computed again and the signature was checked at admission, on the whole event | `verified {id, sig, at}` | "id ✓ signature ✓ (checked at admission)" | the same | A C W | "valid" (only a `full` event is a valid Nostr event to give back) |
| admission | The check at entry: size and shape, the id computed again, the signature, the filters, the dedupe map. Only an admitted event reaches the writer. | — | "checked at admission" | — | C D | "validation" (a candidate is validated), "ingest" |
| rejected | A message that fails admission. It leaves no row, only a counter per relay and reason. | `received.rejected`, `bb.session.rejected` | "rejected" | `status collect` | A C S | "invalid" (one reason of several), "dropped" |
| references | stored events that cite an event with an `e` tag, by kind | `references {cited_by_notes, reactions, reposts, zaps}` | "cited by 2 notes · reactions 14 · reposts 1 · zaps 0" | "cited by 2 notes · 14 reactions · 1 repost · 0 zap receipts" | A C W | "replies" for `cited_by_notes` (mentions and quotes count) |

**Relays**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| relay | A canonical URL with its path, under URL rules v1. `ws://h` and `wss://h` are two relays. An internal id, never reused. | `relay`; `bigbrotr.relay/1`, `bigbrotr.relays/1` | the URL | `--relay`, `relay show <relay>`; head `RELAY` | all | `relay_url` (the type, not the thing); a number alone |
| relay number | the registry number of a URL, never reused | `relay_id` | "relay 17" in the header line of a relay command | a relay argument takes it | S C L | `relay` for a number; `id` |
| alias | A URL that leads to the same relay as another URL of the same endpoint (scheme, host and port), or a `ws` URL that leads to the `wss` relay of the same host on the default ports (the scheme pair, [census.md#scheme-pair](census.md#scheme-pair)): proved by the alias test of the census (v0.5), or declared by the user with `bigbrotr relay alias <url> --of <url>` and undone with `--none` (v0.4). Recorded, never connected, never measured. Its canonical relay is a versioned mapping that reads apply; a sighting keeps the URL that produced it. | `alias_of` (the relay), `aliases` (a list), `alias` on a sighting; `state` `alias` | "alias of <relay>" | `relay alias <url> --of <relay>` | all | "mirror" (it asserts intent), "duplicate"; `address` |
| relay map | the versioned mapping from each URL to its canonical relay | `cut.canon` | "map 14" in `cite` | — | A S X | "canonical table" |
| network address | the IP address that an `open` check connected to, or the host name of an overlay relay | `addresses`, `addresses_cdn`, `ip` | "on 1,103 addresses and 58 CDN addresses" | the footer of `relay list` | A C W | "IPs" (an overlay relay has none), "servers", "hosts" |
| host | The host name of a relay URL. Host-level checks (DNS, TLS, address, location) run once per host or address. | `pace.host` | "host" | — | A C | "domain", "server" |
| registry | The list of known URLs with state, health, aliases and discovery source, in PostgreSQL. | `bb.relay` | — | `relay list` | S C D | "relay table", "directory" (the web uses it for a view) |
| candidate | A URL found but not yet validated, in the candidate queue: `waiting` or `expired`. A candidate is not a relay. | `counts.candidates` | "candidates 1,184" | `relay list --candidates` | A C | "pending relay" |
| state | What BigBrotr does with a relay: `active`, `dormant`, `alias`, `blocked`. Only the user sets `blocked`. | `state`; `state_reason` (`down-7d`, `refused-30d`) | the word | head `STATE`; `--state` | all | "status"; "dead", "banned" |
| health | What the last rounds say about an `active` relay, from this installation: `up`, `down` (unreachable from this installation), `unknown`. A round answers when the relay answered NIP-01 on a fresh connection, or a socket of this installation to it delivered; a `refused` or `limited` round never changes health ([census.md#health-evidence](census.md#health-evidence)). | `health` | the word after its mark; `down` reads "unreachable from this installation" | head `HEALTH`; `--health` | all | "online", "offline", "dead", "degraded"; a score |
| relay class | How history is asked from a relay: `nip77`, `paged`, `live` (no history). Found by the probe. | `class` in a relay document | the word | head `CLASS`; `relay check` prints it | A C W | `history_method` (`method` is how a sighting came); "type" |
| network | `clearnet`, `tor`, `i2p`, `loki` (the NIP-66 `n` values); `import` for placeholder relays of an import. | `network` | the word | `--network` | all | "transport" |
| collected | collect reads this relay now | `collected` (a boolean), `scope=collected`, `counts.collected`, `relays_collected` | "collected"; in a sentence "the relays it collects from" | `--scope collected`; head `collected` of `coverage` | all | "read", "monitored", "tracked", "crawled"; a second meaning |
| known | in the registry, collected or not | `scope=known`, `counts.known` | "known", never as a headline number | `--scope known` | all | "discovered" (a value of the file), "total relays" |
| not asked | no role of this installation asks the relay, whatever the relay does: an import brought it (`imported`), or its network is off (`network_off`) | `not_asked` | "not asked by this installation"; "its network is off: …" | the state line of `relay show` | A C W | "down", "unknown" |
| check | One measurement of a relay or host in a round (`open`, `read`, `write`, `stored`, `retained`, `nip11`, `http`, `dns`, `ssl`, `net`, `geo`; and `live`, the deliveries of collect's sockets in a 5-min bucket), with a status (`ok`, `fail`, `skip`, `unknown`) and a reason from a closed list. | `type`; `bigbrotr.checks/1`; `latest.<type>` | the type word | `relay show --checks --type T`, `relay check` | A C S X | "probe" (the write probe has the word), "test", "ping" |
| check status · reason | how a check ended: `ok`, `fail`, `skip`, `unknown` · why, from one closed list with hyphens | `status`, `reason`, `reason_text` | the word; the reason in words | the same | A C S X | "result", "error" |
| round | One pass of the census checks over the relays due at that time. | `round`; `health_days[].rounds` | "rounds" | `status census` | A C S | "cycle", "tick" (a role has ticks) |
| round outcome | how a round went for a relay: `answered`, `limited`, `failed`, `refused`, `unknown` | `round_outcome`; the keys of `health_days` | the word | — | A S | "result"; "judged" |
| canary | A few known relays and DNS checked each round, so a local network fault is `unknown`, not a relay fault. | `rounds` | "census stopped: unknown" | `status census -v` | C D | "self test" |
| refused | The class of "the relay refused this installation": HTTP 401, 402, 403, 429 or 451 on the upgrade, HTTP 503 with a `Retry-After` header, `CLOSED rate-limited:`, `CLOSED blocked:` to the live `REQ` or to the census `read`, or a rate `NOTICE`. It pauses the host for collect and census together and never changes health ([collect.md#backoff](collect.md#backoff)). One rule on every surface: "waiting (rate limit)" for a run of refusals shorter than 7 days, "refuses this installation" from 7 days, `dormant` with the reason `refused-30d` from 30 days ([census.md#refusals](census.md#refusals)). | `refused {count, last_ms, paused_until_ms, since_ms, words, answer, by, login_ms}`; `login_ms` is the last time that it asked for a login in the place of an event | "waiting (rate limit)" for a run under 7 days, "refuses this installation" from 7 days | `relay list --socket refused` | A C W L | "blocked us", "banned", "down" |
| paused | reading is stopped for now and starts again by itself: a host after a refusal, or collect at the collection guard | `refused.words` `paused`; role state `paused`; `counts.paused` | "waiting (rate limit)"; "paused at the collection guard" | the lines of `status` | A C W L | "suspended", "throttled" |
| limited | A round in which a fresh connection to the relay failed or was refused while a socket of this installation to it delivered, or got HTTP 503 without `Retry-After` while this installation held a socket to its host. The relay answers and limits new connections: health does not change ([census.md#health-evidence](census.md#health-evidence)). | `limited {count, answer}` | "limited: N rounds in 24 h" | `relay show` | A C W | "degraded", "failing" |
| pace | the interval between two checks of a relay, and what sets it | `pace {interval_s, base_interval_s, stretched, host, …}` | "checked every 7.5 h, not every 30 min" | `relay show` | A C | "rate", "schedule" |
| vantage | where a network time was measured from | `latency.vantage {families, geohash, asn}`; `source.vantage` | "measured from AS 24940, area u0, IPv4 and IPv6" | `relay show` | A C W X | "location" (it is a cell, not a place), "probe site" |
| latency | the time of a check from this installation | `open_p50_ms`, `read_p50_ms`; `ms` of one check | "Open, median 24 h"; "Read, median" | head `OPEN P50` | A C W | "RTT" (not a round trip), "ping", "speed" |
| reachable share | reachable seconds over measured seconds, from the census of this installation | `reachable_share`, `reachable_s`, `unreachable_s` | "Reachable, 30 d" | `stats relay-reach`; `--sort reachable_share` | A C W S | `availability`, "uptime" (a property of the relay for every reader) |
| measured | the seconds with a result, reachable or unreachable | `measured_s`; `unknown_s` for the rest | "of 696 h measured · 24 h unknown" | the same | A C W | `judged_s` (not plain; it reads as a verdict) |
| NIP-11 document | one version of what a relay declares about itself | `bigbrotr.nip11/1`, `bigbrotr.nip11_doc/1`; `latest.nip11`; the export folder `nip11/` | "NIP-11 document" | `relay show --nip11` | A C X W | `docs` (the documentation has the word) |
| declared NIPs · tested NIPs | what NIP-11 states · what this installation saw work | `declared_nips`, `tested_nips` | "declares", "tested here" | `--nip` | A C W | "supported" (it claims that they work) |
| software | the `software` and `version` of the NIP-11 document, as written | `software`, `version` | "strfry 1.0.4, as declared" | `--software` | A C W S | "implementation" |
| declared name | the `name` of the current profile of a key, as its holder wrote it; nobody checked it, so it stands beside the key ([api.md#declared-name](api.md#declared-name)) | `name`, `seed_names` | the name beside the key | head `NAME` | A C W | "username", "verified name" |
| seed list | `config/seeds.txt`, shipped with each release: relays of the project's staging instance that are alive, answer, serve verified events, need no AUTH or payment, one URL per host, in coverage order. Its header carries the network rate, the bytes per kind, and per line the cumulative event share and the mean relays per event, which `init` reads for its estimates ([census.md#seeds](census.md#seeds)). | — | — | `init --relays seeds:N` | C D F | "bootstrap list" |
| write probe | the optional test that writes an event to a relay and reads it back | `latest.write`, `[census] write_probe` | "write probe" | `relay check` | A C F | "write test" |

**Collection and provenance**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| sighting | The fact "relay R served or announced event E", with `first_seen`, the method and the import run that brought it (`import_id`: `null` for this installation; the raw table keeps the storage key `src`, `0` for this installation). The table has one row per (event, relay, method, access, import run); the count of sightings, the same on every surface, has each event once for each relay ([statistics.md#sighting-count](statistics.md#sighting-count)). It always names the URL that produced it, imports included. | `sightings[]`; `bb.sighting`, `bb.sightings_of(id)`; `sightings/` | "which relays had it" as the heading; "first seen" | the table of `event` | all | "copy", "observation", "event_relay" |
| provenance | The set of sightings of an event. Configured as `all` or `off`; with `off` no sighting is written. | `provenance`; `[collect] provenance` | "not recorded in this installation" when off | the same | A F W C | "tracking", "history" |
| first seen | The first instant BigBrotr received or saw E from R, in milliseconds (seconds for imported rows). Different from `created_at` (signed by the author) and from the insert day. | `first_seen_ms` (JSON), `first_seen` (SQL, a timestamp) | "first seen (UTC)" | head `first seen (UTC)` | all | `seen_at`; "arrived" (an arrival is the first copy of an event anywhere) |
| method | How a sighting is known: `live` (arrived on a live subscription), `req` (served on a history request), `neg` (announced in a NIP-77 set), `import` (from an import). | `method` | the word | head `method`; `--method` | all | "source", "type"; for how a relay serves history (that is its class) |
| access | how the relay let this installation in: `anon`, or `auth` after NIP-42 | `access` | "anonymous", "with AUTH" | — | A S X | "auth" as a boolean (a third value may come) |
| import id | the number of the import run that brought a sighting; none for a sighting of this installation | `import_id` (`null`: this installation) | "imported (import 3)" | `prune --import N` | A S X C | `src` (a storage key; the follower of an edge in the v0.10 files); `import` (a reserved word in three languages); `0` for "none" |
| session | A period of collection from one relay with a method, a filter, a window, an access (`anon`, `auth`) and one of eleven statuses: `open`, `ok`, `interrupted`, `saturated`, `refused_auth`, `refused_size`, `refused_age`, `refused`, `violation`, `no_credit`, `inconsistent` ([collect.md#sessions](collect.md#sessions)). The only proof of coverage. `refused`: the host pause began during the session; it covers the stretch walked and checked. `inconsistent`: a spot check found a claimed absence false; the session covers nothing. | `bigbrotr.sessions/1`; `session` (its number); `bb.session` | "session 81388120" | `relay show --sessions` | A C S X | "connection" (one socket carries several), "job", "crawl" |
| session status | how a session ended: `open`, `ok`, `interrupted`, `saturated`, `refused_auth`, `refused_size`, `refused_age`, `refused`, `violation`, `no_credit`, `inconsistent`. `no_credit`: the governor stopped it. `inconsistent`: two answers do not agree: this window is not proven; it has the sign of `unknown`, not the red one of `violation` | `status` | the word with a space for `_` | head `status` | A C S X | "state", "result" |
| actor | The task in collect that owns the sockets of one relay. | — | — | — | D | "worker", "connection" |
| window | a range on the `created_at` axis that a session asks or covers | `t_from`, `t_to`; `windows[]` | "2026-11-28 → 2026-11-29" | `relay sync --month M` | A C S X | `--window` as a flag; a span that ends now |
| socket state | Where the actor of a relay stands: `probe`, `connected`, `backoff`, `refused` (its host is paused), `spent` (the shared budget of new connections of the relay or of its host is spent, [collect.md#limits](collect.md#limits)), `revisit` (no live socket: the collect share holds no more live sockets, or the address cap; the relay gets the daily `REQ` walk of the last 48 h, [collect.md#relays](collect.md#relays)). | `live.socket` | the word | `--socket`; `status relays` | A C | "connection state" |
| live · history | reading what relays send now · asking for the past (`req` or `neg`) | `sockets {live, history}`; `relays.live`, `relays.history_done` | "live", "history" | the lines `collect` and `history` of `status` | A C W | "realtime", "backfill", "sync" |
| received | the events that a relay sent in the sessions of this installation, repeats of known events included; an open session counts with its number so far | `received {last_24h, total, rejected, announced, open_sessions}`, the last one for the open sessions with no number yet; `received_per_s`; `found` of a session | "events received, 24 h" | `status collect` | A C W | `copies`; "sightings" (another count); "messages" |
| credit | The share of history work the governor allows now, from 0 to 100%. | `governor.credit_share` | "history speed 40 %"; "credit" only under `-v` | `status history` | A C L | "budget" (the limit of a read), "quota" (a token has one) |
| governor | The loop that every 10 s reads the engine and the disk and sets the history credit. | `roles.collect.governor` | — | `status collect -v` | A C D | "throttle", "scheduler" |
| epoch | One step of the write chain: what was admitted, of live every 2 s and of history every 10 s, is written to ClickHouse in a fixed order, then committed in one PostgreSQL transaction, then acknowledged ([flow.md#epoch](flow.md#epoch)). | `lag.epoch_s`; the cursor of an arrival walk | — | `status collect` | A C D | "batch" (a table has the name), "tick" |
| dedupe map | The in-memory map of the newest ids, so an event that a relay sends again costs one id check, not a read or a second write. | `ingest.dedupe_hit_share` | "answered by the dedupe map 99.6 %" | `status collect -v` | A C D | "cache", "bloom filter" |
| known read | The read of the record that decides whether a copy whose id the dedupe map lacks is new ([collect.md#known-read](collect.md#known-read)). | `dedupe.waiting` | "waiting 1,204" | `status collect -v` | C D | "fallback" (the read by the key of `events`) |
| guard | a threshold of free disk space at which work stops: history first, then live | `disk.history_guard_bytes`, `disk.collection_guard_bytes` | "the history guard", "the collection guard" | `status disk` | A C L | `*_stop_bytes`; "watermark" |
| audit | A NIP-77 history pass over windows already covered, on a schedule, to find events added to a relay or gone from it ([collect.md#audit](collect.md#audit)). | `removals.audited` | "audited", "not audited" | — | A C W | "rescan", "verify" (a backup has the word) |
| spot check | A request by id that tests a claim of a session: an id the relay served before (`known`), announced (`announced`), or that another relay holds (`elsewhere`) ([collect.md#spot-checks](collect.md#spot-checks)); also the target of a deletion request that the relay received (`deleted_target`), which tests no claim of the session. Each id asked is one row with its claim and its outcome: `served`, `not_served` or `not_checkable` ([data.md#samples](data.md#samples)), from v0.3. The raw table and its section keep the name `samples` until the schema issue renames them. | `bb.spot_check`, `/v1/stats/spot-checks`, `bigbrotr.stats.spot_checks/1` | "asked again by id" | `stats spot-checks` | A C S X | `sample` (a statistical sample has the word), `id-checks` |
| gone · back | after a sighting, an audit asked the relay again over the time of the event and the event was not in the answer, or it is below a retention horizon · it was there again | `presence.gone`, `gone_by_cause`; `transitions[].change` | "Not returned when asked again"; "back" | "gone 1: unexplained 1" | A C W S X | `stopped` (what the relay does for every reader; final); "deleted", "lost", "removed" (they state a cause) |
| retention horizon | the `created_at` below which an audited relay holds nothing, of the kinds that the audit asked for: one for the whole relay, and one for each kind that it drops sooner | `proof.retention {t_from, t_min, kind}`; `bb.retention` | "below the horizon 2026-11-29 00:00:00", "below the kind 1 horizon 2026-11-29 00:00:00" | the same | A C S X | "cutoff", "TTL" |
| removal cause | The class of a sighting that is gone: `retention`, `superseded`, `deleted`, `expired` or `unexplained`, computed by the statistics job from the record. `unexplained` is the rest: none of the other causes applies ([statistics.md#removal-causes](statistics.md#removal-causes)). | `cause`; `removals {…}` | the word; `unexplained` reads "Gone with no cause in the record" | the words after "gone N:" | A C W S | "loss", "lost" (a word of value); "reason" (an `unknown` has one) |
| declared write relay | Relay R is a declared write relay of event E when the kind 10002 version of E's author that held at `created_at(E)` lists R with no marker or with `write` (NIP-65). Only the versions that this installation stored count ([statistics.md#write-relay-span](statistics.md#write-relay-span)). | `write_relays`; `relay_list[]` with `marker`, `declared_since` | "Declared relays"; "declares"; "declared since D" | "writes to …" | A C W S | "outbox relay" (a word of client developers), "your relays" |
| outbox check | for each declared write relay: the author's events that it was expected to hold, and how many were seen there | `relay_list[] {seen, expected, share, reason}`, `last` | "seen 59 of 61 expected" | the same | A C W | "missing 2" (some are unknown); "compliance" |
| expected on a relay | An event that relay R was expected to hold: R is a declared write relay of the event at `created_at` (or R served it before), a session on R covered its window, and no removal cause that the NIPs allow applies. A statement that a relay holds, lacks or is late on an event counts only such events; each statistic states its own further conditions ([#claims](#claims)). | `expected` | "expected" | the same | A C W S | "should have" |
| seen on no other | events of a month with a sighting on this relay and on no other collected relay | `seen_on_no_other {month, events, share, declared}`; `bb.seen_on_no_other` | "On no other relay" | head `ON NO OTHER 2026-11` | A C W S X | `seen_only_here` ("here" is also the installation); "unique", "exclusive"; `sole_source` |

**Presence and coverage**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| presence | the answer to "did relay R have event E at instant T": one of four words | `presence`; `bigbrotr.event_relays/1`; `bb.presence(relay, id, at)`, `bb.presence_of(id, at)` | the four words | head `presence`; `--presence` | all | `state`; "seen" as a field |
| served | the relay sent the event (`live`, `req` or `import`), and no removal of it there is in force ([data.md#presence](data.md#presence)) | `served` | "served by" | "served on 4" | all | "has it", "holding it now" (a sighting does not say that the relay still has it) |
| announced | the relay listed the id in a NIP-77 set and never sent it | `announced` | "announced by" | "announced on 1" | all | "advertised", "claimed" |
| absent | a closed session covered the event's time without it, or it is gone; always with its proof | `absent`, `absent_as_of_ms`, `proof` | "absent at the last check on" | head `PRESENCE` `absent` | all | "missing", "not found on", "does not have it" |
| unknown | no proof either way; always with one reason: `not_asked`, `refused`, `not_provable`, `restricted_kind`, `removed` | `unknown`, `reason`, `unknown_by_reason` | "not asked", "unknown: refused", "cannot be proved", "restricted kind", "removed here" | "unknown on 34: not asked 29 · …" | all | zero, "no data", "failed" |
| seen on N | served and announced together, as a heading only, then split | no field | "Seen on 26 relays" | "seen on 26: served 24, announced 2" | C W | a field `seen`; "available on", "exists on" |
| at | the instant of a presence answer | `at_ms`; the parameter `at` | "at 2027-05-14 09:41:12 UTC" | `--at <time>` | A C W | "as of" (the cut) |
| proof | what proves an `absent`: a session, a transition or a retention horizon | `proof` with one of `session`, `transition`, `retention` | "session 81388120 neg anon over …, ok" | head `PROOF` | A C W | "evidence" (a round has evidence) |
| coverage | For a relay, a window and a set of kinds: a closed session covers the part of the window that it read, all of it when it ends `ok` ([data.md#sessions](data.md#sessions)). Outside coverage, presence is unknown. Reads take it from the derived tables `coverage_month` and `coverage_span` ([statistics.md#coverage](statistics.md#coverage)). | `bigbrotr.coverage/1`; `bb.coverage(…)`, `bb.coverage_month` | "1,294 of 1,482 collected relays covered 2026-11" | `coverage` | all | "complete", "synced" (they claim that every event is held), "crawled" |
| covered · partial · refused · paused · not asked | where each collected relay stands for one month | `relays_covered`, `partial`, `refused`, `paused`, `not_asked` | the words | the heads of `coverage --by month` | A C W | "done", "failed" |
| low coverage | the flag of a month whose covered or weighted share is below 0.8 | `low_coverage` | "low coverage", beside the number | "low coverage" | A C W | "partial", "incomplete data" (every month is partial) |
| denominator | the count that a number was counted among; shown with the number | `coverage[] {relays_covered, relays_collected, weighted_share, low_coverage}` | "of 1,294 covering" | the line `coverage` | A C W S | "base", "sample size" |

**Time and cuts**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| signed time | what the author signed, in seconds; any value up to 2^64 − 1 | `created_at`; `t_from`, `t_to`, `t_min` | "by created_at", once per block | `--since`, `--until`, `--month` | all | "created in", "dated", "posted" (an author can sign any time); a timestamp type |
| local instant | a time of this installation's clock, in milliseconds | `*_ms` (JSON); a timestamp with no suffix (SQL, Parquet) | "2026-12-09 10:42 UTC" | the same | all | RFC 3339 text in a document; "Z" in a text for people; the reader's local time |
| time value | what a time parameter or flag takes: Unix seconds, `YYYY-MM-DD`, `YYYY-MM`, an RFC 3339 instant, `24h` or `30d` back from now | `since`, `until`, `at`, `arrived_since` | — | `--since 30d`, `--at 2026-12-01` | A C | raw milliseconds in a parameter; `--window` |
| insert day | The UTC day a row entered this installation. The only time axis that moves forward; statistics, exports and backups are cut by it. The raw tables keep the storage key `ins`, a day number; every view, document and export file has `insert_day`, a date. | `insert_day` (a date) | "insert day 2026-11-28" | — | A S X | `ins` (a storage key; a day number needs a cast) |
| cut | what an answer was computed from | `cut {as_of, source, canon, canon_old_months, canon_removed, imports, config_hash, schema, software}` | the line `cite` | `--as-of` | A C W X | "snapshot", "version" |
| as of | the point on the write axis up to which an answer holds every row: a day for a statistic, an instant for a record read | `cut.as_of` (a date); `as_of_ms` (record reads only); `as_of=` | "as of insert day 2026-12-09"; "data as of 2026-12-09 10:42 UTC" | `--as-of 2026-12-09` | A C W S X | `ins_max`, `done_ins`; "updated", "live" |
| complete to | the newest insert day that the statistics job finished: the default cut | `complete_to` | "complete to 2026-12-08" | the line `complete` | A C W | "updated" (a page drawn today can be complete to three days ago) |
| rebuilding | a statistics table is being built again; the answer is its last good state | `rebuilding {since_ms, good_as_of}` | "rebuilding since T; numbers as of D" | the same | A C W | an error |
| failed | the last run of a statistics table failed, or it waits behind one that did ([statistics.md#failed](statistics.md#failed)) | `failed {table, waits_for, why, reason, months, since_ms, tries, tried_ms, next_ms}`, `roles.maintain.failed[]` | "overlap failed for 2019-12: there was not enough memory for it" | the same | A C W | "not yet", "being counted" |
| cite | one line that lets a reader get the same number again; it names the installation | `cite`; `links.self` | "Use these numbers" is the block; the line keeps its name | the line `cite` | A C W X | "reference", "permalink" for the line |
| day · month | a UTC day or month of the axis that the document names | `day`, `month` (`"2026-11"`; a date in SQL) | "2026-11" | `--month 2026-11` | all | `202611` (a number that jumps on a chart axis) |
| period | the grain of a series: `day`, `week` (ISO, from Monday), `month` | `params.period`; an item has `start` | "per day", "per week", "per month" | `--period` | A C W | `period` in each item; "interval", "bucket" |
| last | a span that ends now or at the cut | `"last": "7d"`; a fixed definition may be a suffix (`events_30d`, `last_24h`) | "in 7 days", "30 d" | — | A C W | `window`, `d1` |
| arrival | the first time an event entered this installation, by any relay or by an import; the order of a follower | `arrived_ms`; `sort=arrived_ms`; `arrived_since` | "arrived" | `--sort arrived_ms` | A C | "inserted", "received" (per relay) |
| delay | first live sighting minus `created_at`; for `live` only | `delay_ms`; `stats.delay` | "after created_at"; "< 2 s" under 2 s | head `after created_at` | A C W S | "latency" (a check has it), "lag" (the pipeline has it) |
| arrival delay (of a relay) | the first live arrival on a relay minus the first live arrival anywhere | `arrival_delay[] {from_ms, to_ms, events}`; `bb.arrival_delay` | "arrival delay on this relay, measured from this host" | `stats relay` | A C W S | `relay_lag` (the table), "slowness" |
| lag | how far a stage of this installation is behind | `lag {admit_s, epoch_s, chain_s, derived_s, live_p95_s}` | "live 1.9 s behind" | the line `collect` | A C L | "delay" |

**Numbers**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| count | a number of distinct things; exact, or refused | `events`, `relays`, `authors`, `requests`; `bigbrotr.count/1` | the thing, with what was observed: "Events seen, 2026-11" | thousands separators | all | `n`, `k`, `count`, `total` alone |
| seen | counted from what this installation received: a sighting exists, or a row of a statistics table built from them; a later prune does not lower it | no prefix in a field; `status.seen` | "Events seen" | head `SEEN 30D` | A C W | "stored" (false after a prune), "indexed", "observed" (longer) |
| stored | in the record now | `data.events` of `doctor`; `stored` of `status`, which a prune does not lower | "in the record"; "stored" on the status screen | `doctor`; the line `stored` of `status` | C A | "seen" |
| share | a part of a counted whole, 0 to 1 | `*_share` | percent with one decimal, with its base: "3.1 % (of 1,294 covering)" | the same | all | `_ratio`, `_rate`, `availability`, "percentage" as a field |
| change | the value of a closed period against another, signed | `change`, `compared {start, …}`, `coverage_changed` | "↑ 4.0 % on 2026-10 (56.0 M)"; the arrow has the word "up" or "down" | `+4.0 % on 2026-10 (56.0 M)` | A C W | an arrow or a colour alone; "growth"; "MoM" |
| percentile | a value below which a share of the measurements lies | `<what>_p50_<unit>`, `p95_<unit>` | "median" for p50 | head `OPEN P50` | A C W S | `open_ms_p50`, `msat_median` |
| bucket | a half-open range of a histogram | `from_s`, `to_s`, `from_ms`, `to_ms`; `from_*` `null`: no lower bound | "1–2 s" | the same | A C W S | `b`, `kb` (storage keys) |
| closed range | a range that includes both ends | `relays_min`, `relays_max` | "3–5" | the same | A C W S | `relays_from`, `relays_to` |
| size | bytes | `*_bytes`; `received_bytes` (the bytes of content that came, whatever level keeps them; not of the event), `disk_bytes` | "0.14 GB" | GB = 10^9, GiB = 2^30 | all | `bytes` alone; "size" as a field |
| rounded count | a count in a sentence or a figure | — | "58.2 M", "1.28 billion" | the same | C W | "1.28 G" for a count, "1.28 B" |
| estimate · measured · start value | the status of a number in a text | — | "about", "estimate" | `init`, `config check` | C D W | a number with no status |
| unverified | a value that its publisher claims and BigBrotr cannot check | `"verified": false` | "Receipt amounts (unverified)"; "as written, not checked" beside a NIP-05 name | `stats zaps` | A C W | "claimed" as a field |

**Statistics**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| question | one statistic that the installation answers; named by what it asks | `bigbrotr.stats.<question>/1`; `/v1/stats/<question>` | the title of its page | `stats <question>` | A C W | "metric" (Prometheus has metrics), "report", "KPI" |
| statistics index | the list of every question with its meaning, axis, periods, parameters and views | `bigbrotr.stats/1` (`GET /v1/stats`) | "Statistics" | `stats` | A C W S | "catalogue", "registry" (the relays have one) |
| headline | the one number that stands for a question, and a total that belongs to no question; written once per closed insert day | `now` of the index; `bigbrotr.stats.summary/1` with `first` and `last`; `bb.headline_log` | the label of its field | `stats`, `stats summary` | A C W S | "KPI", "overview" |
| meaning | one sentence that says what a document counts, on which axis, among what | `meaning` | the caption; "How it is counted" is the block around it | printed under the answer | A C W | "description" (every field has one), "methodology" |
| params | every read parameter that an answer used, defaults included | `params` | — | the flags | A C | "options", "config" |
| events (question) | distinct events seen, by `created_at` day, week or month and kind | `stats.events`; `bb.kind_day` | "Events seen" | `stats events` | A C W S X | "stored events" |
| authors (question) | authors with an event whose `created_at` is in the period | `stats.authors`; item `authors` | "Keys that signed an event" | `stats authors` | A C W S X | `active-authors` ("active" is the word of user analytics); "users" |
| cited (question) | the events that the most different authors replied to, quoted, reacted to, reposted or zapped on one insert day; the author of the event never counts | `stats.cited`; item `authors`, `ranked` (of them, the keys above the floor of the ranking), `replies`, `quotes`, `reactions`, `reposts`, `zaps`; `params.reference`; `bb.cited_day` | "Most cited events" | `stats cited` | A C W S | "trending", "best", "top"; "score" (no number mixes the kinds of reference) |
| author volume | how many authors signed an event of a kind, a NIP or a family in a month, and how the events are spread over them | `stats.author_volume`; `authors`, `in_no_other`, `top10_share`, `buckets`; `bb.author_volume_month` | "Keys that used it" | `stats author-volume` | A C W S | "users of a kind"; a sum of the authors of each kind (it counts a person once per kind) |
| replication | for each event of a month: on how many collected relays it was seen holding at any time; or held at the last audit; or over distinct content groups | `stats.replication`; `count_by`; an item per month and kind: `one_relay_share`, `relays_p50`, `buckets` of `relays_min`, `relays_max`, `events` | "relays seen holding at any time" | `stats replication --count-by` | A C W S X | "copies per event", "redundancy" (a word of value) |
| content group | Relays whose events of a month are contained in each other both ways (containment at least 0.99 in both directions, at least 10,000 shared events, start values). A relay count is also given over distinct content groups; one-way containment joins no group ([statistics.md#overlap](statistics.md#overlap)). | `groups {distinct_content_groups, joined}` | "content groups" | `stats overlap` | A C W | "mirror group", "cluster" |
| overlap | for two relays and a month: the events seen on both | `stats.overlap`; `relay_a`, `relay_b`, `shared`, `jaccard`, `a_in_b`, `b_in_a` | "the events of A are also on B" | `stats overlap --relay-a --relay-b` | A C W S X | "similarity", "copies of each other" |
| removals | the sightings of a relay that are gone, by removal cause, with the ids audited | `removals {…, audited, unexplained_share}` | "Gone with no cause in the record" for `unexplained` | `relay show`, `stats relay` | A C W S | "loss", "deleted events" |
| arrival spread | for events seen live on k relays: the time from the first to the last live arrival | `stats.arrival_spread` | "arrival spread" | `stats arrival-spread` | A C W S | "propagation time" (it claims a path) |
| deletion compliance | what relays that received a deletion request did with its targets | `stats.deletion_compliance` | the label of [web.md#stats](web.md#stats) | `stats deletion-compliance` | A C W S | "obedience" |
| no holder left | events that no audited holder still returns | `stats.no_holder_left` | "no audited holder still has it" | `stats no-holder-left` | A C W S | "lost from Nostr" |
| selective absence | expected events of some authors that a relay does not return, with the other explanations | `stats.selective_absence`; `explanations` | the label of [web.md#stats](web.md#stats) | `stats selective-absence` | A C W S | "censorship", "evidence" |
| relay reach | per relay: reachable, unreachable and unknown time, and latency, from this installation | `stats.relay_reach`; `reach` | "Reachable, 30 d" | `stats relay-reach` | A C W S | "uptime report", one score |
| relay census | how many relays there were on an ended day, or have one value of a fact: of those that answered a check, or of every known one | `stats.relay_census`; `params.by`, `params.scope`; `relays`, `counted` | "Relays that answered" | `stats relay-census` | A C W S | "online relays", "market share" |
| one group | the events whose every relay, among those on which this installation saw them, has one host, address, autonomous system, country, network, operator or software in common | `stats.one_group`; `params.by`; `on_one_relay`, `not_known` | "Seen on one group of relays alone" | `stats one-group` | A C W S | "centralised", "at risk" |
| zap receipt amounts | amounts that zap receipts state, unverified; a whole number of millisatoshi in a document, sats on a terminal and a page | `stats.zaps`; `msat`, `p50_msat`, `receipts` | "Receipt amounts (unverified)" | `stats zaps` | A C W S | "zaps sent", "volume" |
| rank | the scaled value (0 to 100) of a key in the newest converged run | `rank`, `score`, `position`, `run`; `bigbrotr.rank/1`, `bigbrotr.rank_estimate/1` | "rank 25 · run 412 of 2026-12-09" | `rank [<key>]`, `rank --from` | A C W S X | "reputation", "trust score" |

**Reading: documents, pages, limits, problems**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| document | one JSON object with one schema; the same from the CLI and the API | `format` = `bigbrotr.<name>/<major>` | — | `--json`, `schema json <name>` | A C | "response", "payload" |
| page | a part of a list | `items`, `next` | "… 1,476 more" | `--limit`, `--cursor`, `--all` | A C W | `offset`, `page=` |
| cursor | the position of the next page; opaque, bound to the filter | `next`; `cursor=` | — | `--cursor` | A C | "token", "position" (a stream has one) |
| filter | the question of an event read: the NIP-01 fields and the extensions `coordinates`, `relay` | `ids`, `authors`, `kinds`, `#<letter>`, `since`, `until`, `month`, `relay`, `search` | the form fields | `query` with the same flags | A C W | "query" for the object |
| sort | the order of a list: the name of a field, one fixed direction each | `sort=` | the sorted column | `--sort` | A C W | `order` |
| with | the one expansion of an event list: each item with its sightings | `with=relays` | — | `--with relays` | A C | `include`, `fields`, `expand` |
| plan | the read path that the core chose; a client does not branch on it | `plan` | — | `-v` | A C | "strategy" |
| cost | what one answer took: the rows that ClickHouse read for it and the time of its reads | `cost {rows, ms}` | — | `-v` | A C | "budget" (the limit), "price" |
| budget | the read limit of one request: rows, time, memory | `budget {max_rows_to_read, max_time_ms}` | "over the budget of one request" | exit 2 | A C W | "quota" (per minute), "timeout" |
| quota | the rows that a token or an address may read in a minute | the third field of a token; the RateLimit headers | "rate limit" | `token new --rows-per-minute` | A C | "budget", "throttle" |
| missing word | the known cause of a `null`: `not_recorded`, `not_collected`, `not_audited`, `not_tested`, `not_measured`, `not_yet`, `failed`, `not_kept_per_insert_day`, `over_budget`, `not_read`, `no_login`, `restricted_kind`, `not_scanned` | `missing.<path>` | the token with spaces ("not recorded"); `not_measured` reads "not measured by this installation", `not_yet` "not yet: after the next count", `not_read` "unknown: ClickHouse did not give it", `no_login` "unknown: no login for ClickHouse here", `not_scanned` "not read: a scan gives the event only" | the same | A C W | a sentence as a value; a page that works the case out |
| links | paths to the documents that a client would else build by hand | `links {self, …}` | "JSON" | — | A W | "hrefs", `_links` |
| problem | an error, as one document with a stable type | `bigbrotr.problem/1`; `type`, `title`, `status`, `detail`, `fix`, `request_id` | the title, then the ways forward | `error:` on stderr; the exit code | A C W | "error" as the document name, "exception" |
| fix | the commands or steps to go on, the most likely first | `fix[]` | after `fix:`, on its own line | the same | A C W L | "hint", "suggestion", "remediation" |
| exit code | the outcome of a command: 0, 1 (try later), 2 (change something), 3 (a check found a problem), 4 (not found), 130 | — | — | `$?` | C | one code per error |
| reader | the read-only ClickHouse user of SQL, the CLI reads and token requests | `reader`, profile `bb_reader`; `reader_public` for anonymous requests | "connected as reader" | `sql` | S C | "readonly", "guest" |
| view family | `lookup` (a parametric view that hits a key), `statistics`, `scan` (slow: give a kind and a range) | `bb.help.family` | "slow: always with a kind and a created_at range" | `schema docs` | S | "fast", "table" |
| recipe · reference analysis | a tested SQL query of the documentation · one of A01 to A08, which also run on DuckDB | — | — | — | S X D | "example", "snippet" |

**Operation**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| verdict | the ten-second answer on the installation: `ok`, `warn`, `fail`, with its first reason and that reason's fix, or `unknown` while nothing evaluates the rules | `verdict {state, reason, value, fix}` | "verdict ok" | the first line of `status`; `health` | A C W L | "health" (a relay has it), "status" (the command) |
| setup gap | a part of the installation that is not set up: `backup`, `notify`, `heartbeat`, `ranking`; it never sets the verdict | `setup[] {id, state, fix}` | "setup     heartbeat off" | the line `setup` | A C W | "warning", "todo" |
| alert | a rule that the binary evaluates; it fires and it ends | `alerts[] {name, severity, since_ms, value, fix, doc}`; `bigbrotr.notify/1` | the name, its severity, since when; the fix on the next line | the line `alerts`; `schema alerts`; `notify test` | A C W L | "alarm", "incident", "event" |
| severity | `critical` (the record or a role is at risk now) or `warn` (a person must act soon) | `severity` | the word | the same | A C W L | "level" (a kind has a level), "priority" |
| alert state | `firing` or `resolved` | `state` in `alert_state` and in the post | "firing", "ended 02:10 → 03:40 UTC" | the same | A C L | "active", "open", "closed" |
| warning | a rule that sets the verdict to `warn` and that nobody has to act on: `PartsHigh`, `StatisticFailed`, `DiscoveryFailed`, `ChainSlow` | `warnings[]` | the name | the line `alerts` | A C W | "notice", "info" |
| alert name | one PascalCase word; its anchor is the name with hyphens | `name`: `EngineDown`, `PostgresRestarts`, `ClickHouseRestarts`, `ClickHouseBusy`, `NothingLive`, `LiveStopped`, `RoleDown`, `RoleLate`, `InsertRejected`, `RecordPartBroken`, `ScrubFailed`, `CollectionPaused`, `LiveLagHigh`, `HistoryCreditZero`, `DerivedLag`, `DiskLow`, `ClockOffset`, `SeenOnNoOtherHigh`, `RefusedHigh`, `BackupLate`, `BackupVerifyFailed`, `ListedRelayDown`, `TextIndexStopped`, `CommitSlow`, `DiskSyncLate`, `RelayMapCycle`, `StatisticFailed`, `DiscoveryFailed` | the name | the same | A C W L | a sentence as a name |
| notify · heartbeat | Two optional secret files, never in `bigbrotr.toml`: `notify_url` receives each alert on which a person must act, when it starts and when it ends; `heartbeat_url` receives one request every 5 minutes (start value) while the status verdict is not `fail`, for a dead-man service outside the host. `config check` and `status` print `notify` and `heartbeat` each as `on` or `off`, never a URL ([security.md#secrets](security.md#secrets), [flow.md#alerts](flow.md#alerts)). | `notify {on, last_sent_ms, last_error}`, `heartbeat {…}` | "notify on · heartbeat off" | the line `notify`; `notify test` | A C F | "webhook" (one of several targets), "ping" |
| status part | a part of `status` with its own detail: `collect`, `history`, `relays`, `relay <relay>`, `census`, `disk`, `backup` | `bigbrotr.status.<part>/1` | the part name | `status <part>` | A C | a flag for a part |
| stage | one step of the flow in collect: sockets, hosts, permits, admission, dedupe, writer, chain, engine, wanted, derived | `bigbrotr.status.collect/1` | the stage name | `status collect -v` | A C | "phase" (a long command has phases), "pipeline step" |
| bottleneck | the one resource that limits collect now | `roles.collect.bottleneck` | "bottleneck now: history bandwidth" | `status collect -v` | A C | "limit", "problem" |
| what holds history | the limit that keeps history from going faster: one that holds all of it, else what most relays with history left wait for ([flow.md#history-limit](flow.md#history-limit)) | `roles.collect.history.held_by`: `disk`, `transfer`, `memory`, `bandwidth`, `database`, `processor`, `credit`, `answers`, `host_pace`, `hourly_connections`, `relay_wait`, `sockets`, `own_fault`; `waits` | "History is as fast as the relays answer." | `status collect`, `status history` | A C | "idle"; "bottleneck" (the stage of collect) |
| wanted | Ids announced by NIP-77 whose body is not fetched yet. | `governor.wanted` | "12,408 ids wanted" | `status collect -v` | A C | "pending", "queue" |
| history done | the relays of which history has nothing left to ask, of all collected relays | `relays.history_done`, `relays.history_begun` | "1,211 of 1,812 relays done, 598 begun · at least 9 days left" | the line `history` | A C W | "synced", "complete" |
| history of a relay | how far back the past of one relay is read, and whether that goes on | `history {state, state_ms, t_from, uncovered_s, oldest_event}` | "back to 2025-10, still asking"; "all of it, from 2021-03" | the line `history` of `relay show`, the line under each relay of `coverage` | A C W | "history covered", a share of what was asked without the word "asked" |
| traffic | the bytes of this calendar month against `transfer_per_month` | `traffic {month_bytes, cap_bytes, cap_reached}` | "traffic" | the line `traffic` | A C | "bandwidth" (a rate, another key), "usage" |
| doctor finding · invariant | one line of `doctor` · a count that must be 0 in a correct record | `bigbrotr.doctor/1`; `invariants` | "✓ engines …" | `doctor [--full] [--strict]` | A C | "check" (the census has checks), "test" |
| mark (on a screen) | one of thirteen signs with one meaning each: four state marks, three message marks, and `·`, `→`, `…`, `—`, `█`, `▁` | — | `●` `◐` `○` `◌`, `✓` `!` `✗` | first on its line | C W | colour alone; a sign with two meanings |
| dry run | print the plan of a command that changes data, write nothing | — | "plan" | `--dry-run` | C | `--plan` |
| confirmation | the name of the object, typed on a terminal or given in a script | — | — | `--confirm=<name>` | C | `--yes`, `--force` |
| strict | a warning becomes exit 3 | — | — | `--strict` | C | `--fail-on-warn` |
| the file | `bigbrotr.toml`: the one configuration file; only `init` writes it | `config_hash`; `bigbrotr.config.check/1` | "config 5e1d07c2 applied" | `config check`, `config env` | C F A | "settings", "the config" in a text for people |
| default | The value of a key that the file does not write. One set only: the value the project runs itself, safe on the smallest supported machine, with its reason next to it. | — | "default" as the origin of a value | `config check` | C F | "preset", "profile" (a Compose word) |
| default installation | What Enter at every `init` question gives: the key defaults, nothing else. The whole network (`"discovered"`: at v0.3 and v0.4 the seed list plus the relays the user adds; discovery from events from v0.5), every kind `full` except the encrypted kinds (`lean`), all history, provenance on, memory = the computed need ([config.md#defaults](config.md#defaults)). | — | — | `init --yes` | C D F | "standard profile", "preset" |
| share (of memory) | The part of `memory` of one service: first what its work needs, then, for ClickHouse and collect, 69% and 31% of what is left, for collect up to what its relays use. Inside the collect share live sockets come first; the history pool takes what remains, never less than the history floor of 20 sockets ([config.md#shares](config.md#shares)). | `memory {…}` of `config check` | "collect 902 MB / 1.92 GB" | `status`, `config check` | C F A | "limit" for the part |
| wrapper | `./bigbrotr`, the shell script that `config env` writes; it chooses where a command runs ([deploy.md#wrapper](deploy.md#wrapper)); in every other text the command is `bigbrotr` | — | — | `./bigbrotr` | C D | "script", "launcher" |
| Compose profile | A set of optional Compose add-ons that the operator chooses: `observe` (Prometheus for graphs), `proxy` (HTTPS for a public instance), `cli` (only for `docker compose run`) ([deploy.md#services](deploy.md#services)). `collect` and `tor` are plain services that `config env` turns on or off from `bigbrotr.toml`. The only meaning of the word "profile" besides a ClickHouse settings profile. | `COMPOSE_PROFILES` | — | — | D F | "profile" for a preset or a user |
| upgrade · migration | The move of an installation to the next release. A migration is a numbered, forward-only schema change: `online` (runs at start) or `heavy` (rewrites data; needs `--confirm`). | `bigbrotr.upgrade/1`, `bigbrotr.migrate/1` | "the next release is 0.5.0" | `upgrade [<version>]`, `migrate [--dry-run]` | C | "update" |
| metric | one Prometheus series, named after the part it measures | `bb_<part>_<what>_<unit>` | — | `schema metrics` | L | "statistic" (a question), "counter" for every type |

**Data in and out**

| Term | Means exactly | Field or document | Label | CLI | Where | Rejected |
|---|---|---|---|---|---|---|
| manifest | the last file of an export folder; it says what the folder is | `MANIFEST.json`, `bigbrotr.export/1` | — | `export` | X C | "index", "metadata" |
| source | where data came from: the installation that made a cut or a folder; the name of an import; how a URL entered the registry | `cut.source`, `source {name, npub, …}`; `imports[].source`; `discovered.source` | "imported from <source> on <day>"; "declared by <source>" | `import <path> --source <name>` | A X C W | `src`; "origin" (a CORS word); "the only relay that gave an event" |
| public export | a folder that may leave the machine: the path of each secret relay is replaced, and every event is as it is stored, with its marks | `"access_mode": "public"`, `left_out` | — | `export --public` | X C | "anonymized", "sanitized" (they promise more) |
| delta | an export of the rows that entered after the cut of another manifest | `cut.after`, `cut.base_sha256` | "next time: bigbrotr export --after …" | `export --after <manifest>` | X C | "incremental backup", "diff" |
| data dictionary | the list of every table and column with its meaning | `SCHEMA.md`; `tables.<t>.columns`; `bb.help` | — | `schema docs` | X S D | "codebook" |
| licence | one optional SPDX word for the observations of this installation; events belong to their authors | `licence`; `[identity] licence` | "no licence stated" | — | X F | "terms", "copyright" |
| not verifiable | an imported row at `lean` or `meta`, or one that a public export wrote without content: its id cannot be computed again | `events.not_verifiable` of `bigbrotr.import/1` | "not verifiable" | the result line of `import` | A C | "unverified" (a claim of a publisher has that word), "invalid" |
| placeholder relay | `import:<name>`, the relay of the sightings of a JSONL import; network `import`; never connected | `network` `import` | "imported" | — | A S C | "pseudo relay", "virtual relay" |

**Words that only a page prints**

They have no field. [web.md](web.md) owns their use; they are here so that one section holds every word.

| Term | Means exactly | Rejected |
|---|---|---|
| Directory · Collection | the two views of the relay list; "Collection" is also a tab of the relay page | "Record" (the vocabulary has the word), "Monitor" |
| How it is counted | the block with `meaning`, the axis and what is left out; it links the methods page of the documentation | "Methodology", "Notes", "Caveats" |
| Use these numbers | the block with the cite line, the permalink, JSON, CSV, SQL and the command | "Cite this" (one use of six), "Export", "Share" |
| The numbers | the table twin of a chart | "Data", "Table" |
| context line | the line of a page that says whose view this is and the time of the data | "banner", "header" |
| operator login · log out | the token session | "sign in" (no account exists) |

<a id="closed-lists"></a>**The closed lists.** A value that is not in its list is a bug. A list has one spelling. "Open" means: a release may add a value, and a
client accepts a value that it does not know.

| List | Field | Values | Open |
|---|---|---|---|
| storage level | `level` | `full`, `lean`, `meta` (`skip` only in the file) | no |
| presence | `presence` | `served`, `announced`, `absent`, `unknown` | no |
| unknown reason | `reason`, `unknown_by_reason` | `not_asked`, `refused`, `not_provable`, `restricted_kind`, `removed` | yes |
| method | `method` | `live`, `req`, `neg`, `import` | no |
| access | `access` | `anon`, `auth` | yes |
| session status | `status` | `open`, `ok`, `interrupted`, `saturated`, `refused_auth`, `refused_size`, `refused_age`, `refused`, `violation`, `no_credit`, `inconsistent` | yes |
| transition | `change` | `gone`, `back` | no |
| removal cause | `cause`, `gone_by_cause` | `retention`, `superseded`, `deleted`, `expired`, `unexplained` | yes |
| spot check outcome | `outcome` | `served`, `not_served`, `not_checkable` | no |
| relay state | `state` | `active`, `dormant`, `alias`, `blocked` | no |
| state reason | `state_reason` | `validated`, `down-7d`, `refused-30d`, … (hyphens) | yes |
| health | `health` | `up`, `down`, `unknown` | no |
| why no role asks a relay | `not_asked` | `imported`, `network_off` | yes |
| round outcome | `round_outcome` | `answered`, `limited`, `failed`, `refused`, `unknown` | yes |
| relay class | `class` | `nip77`, `paged`, `live` | yes |
| history state | `history.state` | `asking`, `stopped`, `done`, `refused_age`, `refused_auth`, `refused_size`, `depth_limit`, `not_asked` | yes |
| network | `network` | `clearnet`, `tor`, `i2p`, `loki`, `import` | yes |
| socket state | `live.socket` | `probe`, `connected`, `backoff`, `refused`, `spent`, `revisit` | yes |
| check type | `type` | `open`, `read`, `write`, `stored`, `retained`, `nip11`, `http`, `dns`, `ssl`, `net`, `geo`, `live` | yes |
| check status | `status` | `ok`, `fail`, `skip`, `unknown` | no |
| check reason | `reason` | the list of `census.md#checks`, with hyphens: `timeout`, `port-closed`, `rate-limited`, `after-auth`, … | yes |
| address family | `family` of an `open` check | `v4`, `v6` | no |
| what a relay asks for | `access.asks`, `access.stated`, `access.seen` | `auth`, `payment` | yes |
| write probe | `writes.word` | `refused`, `no_answer`, `accepted`, `stored`, `not_readable_yet`, `kept`, `gone`, `readable_late`, `not_readable` | yes |
| refusal words | `refused.words` | `paused`, `refuses`, `refuses_daily`, `bot_protection` | yes |
| candidate | — | `waiting`, `expired` | no |
| outbox reason | `relay_list[].reason` | `not_declared_for_writes`, `not_collected`, `no_events`, `not_recorded`, `removed`, `not_covered`, `below_retention`, `not_yet`, `over_budget` | yes |
| missing word | `missing.<path>` | `not_recorded`, `not_collected`, `not_audited`, `not_tested`, `not_measured`, `not_yet`, `failed`, `not_kept_per_insert_day`, `over_budget`, `not_read`, `no_login`, `restricted_kind`, `not_scanned` | yes |
| statistics theme | `theme` of `bigbrotr.stats/1` | the list of themes of [web.md#stats-index](web.md#stats-index), its one home | yes |
| route access | `access` of a route in `bigbrotr.index/1` | `public`, `ops` | no |
| period | `params.period` | `day`, `week`, `month` | no |
| storage level of a kind | `level` of `bigbrotr.kinds/1` | `full`, `lean`, `meta`, `skip` | no |
| mark of a kind | `marks` | `encrypted`, `restricted`, `text`, `one_time_key` | yes |
| kind class | `class` of `bigbrotr.kinds/1` | `regular`, `replaceable`, `addressable`, `ephemeral` | no |
| kind family | `family` | the list of families of [data.md#kind-registry](data.md#kind-registry), its one home | yes |
| key of an item | `by` of `events` and `author-volume`, `params.by` | `kind`, `nip`, `family`, `all` | yes |
| fact of the census | `params.by` of `relay-census` | `all`, `state`, `health`, `network`, `source`, `country`, `asn`, `cdn`, `ipv6`, `software`, `version`, `nip_declared`, `nip_tested`, `requires`, `retention_declared`, `read`, `write`, `tls_verify`, `tls_issuer`, `operator` | yes |
| scope of the census | `params.scope` of `relay-census` | `answered`, `known` | no |
| property in common | `by` of `one-group`, `params.by` | `host`, `address`, `asn`, `country`, `network`, `operator`, `software` | yes |
| axis of a question | the field axis of `bigbrotr.stats/1` | `created_at`, `insert_day`, `asked_at`, `census_day` | yes |
| counted events | `counts` of `bigbrotr.stats/1` | `published`, `standing`, `no_events` | no |
| earlier cut of a question | the field as_of of `bigbrotr.stats/1` | `per_insert_day`, `last_state` | no |
| headline | the names of `bigbrotr.stats.summary/1`, `--name` | the list of [statistics.md#headline-log](statistics.md#headline-log), its one home | yes |
| unit of a headline | `unit` | `events`, `bytes`, `events_on_relays`, `authors`, `keys`, `relays`, `share` | yes |
| headline change | `what` of `changes` | `revised`, `coverage_fell` | yes |
| replication count | `count_by` | `seen_at_any_time`, `held_at_last_audit`, `content_groups` | yes |
| count basis | `basis` | `distinct_ids`, `locator`, `statistics` | yes |
| provenance | `provenance` | `all`, `off` | no |
| role | the keys of `roles` | `collect`, `census`, `serve`, `maintain` | no |
| role state | `roles.<role>.state` | `running`, `idle`, `paused`, `stopped`, `late`, `stale` | yes |
| verdict | `verdict.state` | `ok`, `warn`, `fail`, `unknown` | no |
| severity | `severity` | `critical`, `warn` | no |
| alert state | `state` | `firing`, `resolved` | no |
| setup id · state | `setup[].id`, `.state` | `backup`, `notify`, `heartbeat` · `none`, `off` | yes |
| access mode | `access_mode` | `private`, `public` | no |
| token scope | the fourth field of a line of the tokens file | `read`, `ops` | yes |
| rank state | `rank_state`, `surfaces.rank` | `ready`, `no_seeds`, `unknown`, `no_converged_run`, `failed`, `over_memory_bound`, `computed_anew`, `not_in_graph` | yes |
| export format | `--format` | `parquet`, `jsonl`; `csv` for one list or one statistic | yes |
| view family | `bb.help.family` | `lookup`, `statistics`, `scan` | no |
| problem type | `type` | the list of `api.md#errors`, kebab-case, after `/docs/problems#` | yes |
| exit code | — | `0`, `1`, `2`, `3`, `4`, `130` | no |

Release: v0.1; the names of this section on every surface v0.3 and v0.4, each with its issue ([api.md#names](api.md#names))
