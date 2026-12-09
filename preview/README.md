# BigBrotr product preview

The product before the code: what it does, how it works inside, how to configure, use, install and build it. Everything here is a mockup with invented data, unless a number is marked as measured.

Every open question is a **choice**:

- It has an id `C-<PAGE>-<n>`.
- It lists the options with their pros and cons.
- It marks the recommendation with ★.
- It says what it depends on and who decides it.

[`choices.html`](choices.html) lists all of them. Its first section, "What to decide first", gives the choices that freeze with a release. The decision sessions are in `plan/PLAN.md` of BigBrotr/bigbrotr-lab.

To browse the pages, clone the repository and open `preview/index.html`. Below, each page is shown by its first screen.

![The map, dark theme](../screens/preview-index-dark.webp)

## The product

### 00 · [Map](index.html)

This page: the product in one minute, the four jobs, the design status, how to review.

![Map](../screens/preview-index.webp)

### 01 · [Vision, users, principles](product.html)

Why it exists, the principles with their reasons, five complete paths from installation to the first answer, what it is not, the vocabulary. C-PRD choices: sentence, first user, profiles, relay state and health, vocabulary, license

![Vision, users, principles](../screens/preview-product.webp)

### 02 · [How it works](system.html)

The whole architecture: one binary with its roles, the engines with one task each (ClickHouse, PostgreSQL, Parquet; RocksDB only if a measurement asks for it), the journey of an event, what happens at a crash.

![How it works](../screens/preview-system.webp)

## The technical core

### 03 · [Collection and sync](collect.html)

One actor per relay: live, history with NIP-77 or REQ paged backward to EOSE, admission, in-RAM dedup, sessions.

![Collection and sync](../screens/preview-collect.webp)

### 04 · [Queues and bottlenecks](flow.html)

Byte permits, governor every 10 s, per-relay limits, delay per stage, load test with thresholds written first.

![Queues and bottlenecks](../screens/preview-flow.webp)

### 05 · [Data model and storage](data.html)

ClickHouse and PostgreSQL tables, keys and partitions, storage levels per kind, sizes, Parquet for export and backup.

![Data model and storage](../screens/preview-data.webp)

### 06 · [Configuration](config.html)

The bigbrotr.toml file: what to collect and how many resources, error messages, effect of each change.

![Configuration](../screens/preview-config.webp)

### 07 · [Discovery and monitoring](census.html)

Relay registry and URL rules, NIP-11 and NIP-66 checks, overlay networks, optional publishing with your key.

![Discovery and monitoring](../screens/preview-census.webp)

## Using it

### 08 · [Command line](cli.html)

Each command with its full output, --json, exit codes, errors that say how to get out.

![Command line](../screens/preview-cli.webp)

### 09 · [Web interface](web.html)

The screens (v0.11): relay, event with its provenance, coverage, installation status.

![Web interface](../screens/preview-web.webp)

### 10 · [SQL, API, export, relay, MCP](api.html)

Real SQL queries, HTTP requests and responses, Parquet and JSONL export, read-only archive relay, MCP tools.

![SQL, API, export, relay, MCP](../screens/preview-api.webp)

### 11 · [Install and operate](deploy.html)

Compose, sizes and resources, upgrades, backup and restore, health and alerts.

![Install and operate](../screens/preview-deploy.webp)

## Building it

### 12 · [Code, modules and tests](code.html)

Rust workspace: crates core, net, store, query, census, serve, jobs, replay and the binary; arrows only downward; tests on real engines.

![Code, modules and tests](../screens/preview-code.webp)

### 13 · [Releases and critical path](roadmap.html)

From v0.1 to v0.11: what each release unlocks, exit criteria, what blocks what.

![Releases and critical path](../screens/preview-roadmap.webp)

### 14 · [All choices](choices.html)

Each choice of the site in one list: id, question, recommended option, status.

![All choices](../screens/preview-choices.webp)

