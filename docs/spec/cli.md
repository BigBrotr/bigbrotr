<a id="cli"></a>
# Command line

One binary, `bigbrotr`, does two jobs. The roles (`collect`, `census`, `serve`, `maintain`) run for a long time, one per Compose service or systemd unit. Every other command is an operator command: it starts, does one thing, prints a result and exits with a code. With Compose the commands run through the `cli` service; with the static binary, directly.

```
$ alias bigbrotr='docker compose run --rm cli'      # once per shell, inside the install folder
$ bigbrotr --version
bigbrotr 0.4.0 (a41c9e2 2027-04-28) · schema ch 0008 pg 0005 · x86_64-unknown-linux-musl
```

The `cli` service has the same image, configuration and secrets as the roles, no restart and no dependencies, so it works with the roles stopped (a restore needs that), and the CLI version always matches the schema. Every operator flow exists as a command with `--json` before a web page shows it ([web.md](web.md)).

Terminal output in this file is plain text: it fixes the content of each command, not its look. Numbers in examples are made up but agree with each other.

<a id="rules"></a>
## Rules

- Data on stdout, logs on stderr. Every command works in a pipe.
- Text for people on a terminal; with `--json`, the same JSON document as the HTTP API for the same resource ([api.md#documents](api.md#documents)).
- One exit code per outcome, the same in every command ([Exit codes](#exit-codes)).
- No questions outside a terminal. Each question has a flag. An action that deletes data or changes what is collected asks for the object name on a terminal and `--confirm=<name>` in a script.
- Each error says what happened with the numbers, the commands to go on, and the state the system stays in.
- No command writes `bigbrotr.toml`. Only `init` creates it, and `init` never overwrites it.
- English only, Simple Technical English.

Release: v0.1

Decides: C-CLI-6, C-CLI-17, C-PRD-20

<a id="grammar"></a>
## Grammar

Roles and checks are verbs (`bigbrotr collect`, `bigbrotr status`, `bigbrotr doctor`). Objects take noun-verb (`bigbrotr relay add`, `bigbrotr backup run`). The read commands are nouns, in the singular, with the same names as the HTTP resources (`bigbrotr event ID`, `bigbrotr author NPUB`). The help text comes from the code (clap doc comments), so it cannot differ from the binary; the command reference on the documentation site is generated from it.

Time arguments (`--since`, `--until`, `--month`, `--window`) take a day `YYYY-MM-DD` or a month `YYYY-MM` (UTC; a month means its first day for `--since` and its end for `--until`). `--since` also takes a duration back from now: a whole number and a unit, `h` (hours) or `d` (days), as in `24h` or `30d`. On the command line the short form is the only duration form; the configuration file uses the long form ([config.md#time-window](config.md#time-window)). `--window` also takes a range `from..to` of days or months.

Release: v0.1

Decides: C-CLI-1, C-CLI-2

<a id="command-tree"></a>
## Command tree

| Command | What it does | From |
|---|---|---|
| **Roles** | | |
| `collect` | connect to relays, admit events, write the record | v0.1 |
| `census` | discover relays, run the checks, publish NIP-66 when enabled | v0.4 |
| `serve` | web interface and HTTP API; archive relay and MCP at v0.7 | v0.3 |
| `maintain` | compaction, backups, scrub, statistics jobs, index rebuilds; `keep` from v0.4 | v0.3 |
| `migrate [--plan] [--check] [--confirm=<migration>]` | apply pending schema migrations, then exit | v0.1 |
| **Set up** | | |
| `init` | write `bigbrotr.toml`, `secrets/`, `deploy/` and `.env` ([init](#init)) | v0.3 |
| `config check [FILE] [--kind N]… [--strict]` | validate the file and print its effects ([config.md#config-check](config.md#config-check)) | v0.1 |
| `config env [--format compose\|systemd]` | write the memory limits and image into `.env` or systemd `limits.conf` | v0.3 |
| `config grants` | print the SQL that creates databases, users and grants on external engines | v0.3 |
| `config clickhouse` | print the ClickHouse server config (storage policies, memory overlay) | v0.3 |
| `completions <shell>` | print shell completions (bash, zsh, fish) | v0.3 |
| **Health** | | |
| `status [--watch] [--stages] [--why credit\|disk] [relay <url>]` | what each role does now ([status](#status)) | v0.2 |
| `doctor [--engines] [--strict]` | full check: engines, schema, invariants, disk, memory, clock, census, backup ([doctor](#doctor)) | v0.1 |
| `health <role>` | exit 0 when the role is ready; the Compose healthcheck | v0.1 |
| **Relays** | | |
| `relay list` | relays in the registry (`--state active\|dormant\|alias\|blocked`, `--health up\|flaky\|down\|unknown`, `--network`, `--nip`, `--class`, `--sort`, `--candidates`, `--aliases`) | v0.3 |
| `relay show <url>` | one relay: state, health, discovery, aliases (or its target), collection, coverage, last checks | v0.3 |
| `relay add <url>… [--file F\|-]` | add URLs as candidates and run their first validation attempt now | v0.3 |
| `relay block <url>` · `relay unblock <url>` | stop collecting and checking a relay (past rows stay); unblock makes it a waiting candidate again | v0.3 |
| `relay normalize <url>…` | print the canonical form of URLs under URL rules v1; writes nothing | v0.3 |
| `relay probe <url>` | find the relay class of a relay (`nip77`, `paged`, `live`) ([collect.md#class](collect.md#class)) | v0.2 |
| `relay sync <url> --window <YYYY-MM\|from..to> [--dry-run]` | fetch one history window of one relay now ([collect.md#nip77](collect.md#nip77)) | v0.2 |
| `relay check <url> [--store]` | run the census checks on one relay now ([census.md#checks](census.md#checks)) | v0.4 |
| `census status` · `census discover [--dry-run] [--since D]` | the census round, registry counts, publishing; run one discovery pass now ([census.md#reading](census.md#reading)) | v0.4 |
| **Read** (ClickHouse user `reader`) | | |
| `event <id\|note\|nevent> [--raw] [--absence] [--scan --since D]` | one event with its provenance ([event](#event)) | v0.3 |
| `author <hex\|npub\|nprofile> [--kinds] [--since] [--limit] [--cursor]` | an author's events, newest first | v0.3 |
| `coverage [--since YYYY-MM] [--relay <url>]` | what was collected per relay and month, and what is unknown | v0.3 |
| `stats kinds\|relays\|replication [--since D] [--month YYYY-MM] [--top N]` | the v0.3 statistics tables ([stats](#stats)) | v0.3 |
| `stats authors\|overlap\|delay` | the v0.4 statistics tables | v0.4 |
| `sql [QUERY] [--out FILE]` | run SQL, or open the ClickHouse client, as `reader`; `--out` writes Parquet or CSV by the file extension ([sql](#sql)) | v0.3 |
| `query '<NIP-01 filter>'` | run a filter through the query core, as the API does | v0.3 |
| **Data in and out** | | |
| `import corpus <dir>` | import the Python Parquet corpus ([import](#import)) | v0.3 |
| `import export <dir>` · `import jsonl <file> --source <name>` | import a folder written by `export`, or a JSONL file of signed events | v0.4 |
| `export --out <dir> [--kinds] [--since] [--until] [--relay] [--format parquet\|jsonl] [--after <manifest>] [--dry-run]` | write Parquet or JSONL into a folder with a manifest ([export](#export)) | v0.4 |
| **Maintenance** | | |
| `backup run [--tag T]` · `backup list` · `backup verify <id>` | incremental backup to `BIGBROTR_BACKUP_URL` ([backup](#backup)) | v0.3 |
| `restore <id> [--from URL]` · `restore --list` · `restore --drill <id>` | restore into empty engines; the drill restores into a scratch database | v0.3 |
| `reconcile` | rebuild cursors and identity sequences from the record | v0.2 |
| `scrub [--sample N]` | compute ids and verify signatures of stored events again | v0.1 |
| `maintain rebuild <table>` | rebuild one derived table from the record now ([maintain rebuild](#rebuild)) | v0.3 |
| `prune …` | delete data explicitly ([prune](#prune)) | v0.4 |
| `schema json <command>` · `schema docs` | print the JSON Schema of a `--json` document; print the schema reference | v0.1 |
| **Later** | | |
| `mcp --stdio [--check]` | MCP server on stdio, on the query core; `--check` tests the tools and the engine and exits | v0.7 |

Global options: `-c, --config <FILE>` (env `BIGBROTR_CONFIG`, default `/etc/bigbrotr/bigbrotr.toml`), `--json`, `-q, --quiet`, `-v, --verbose` (repeatable; `-vv` adds the engine queries), `--color auto|always|never` (`NO_COLOR` is respected), `-h`, `--help`, `-V, --version`.

The roles and the commands without a section of their own (`config env`, `config grants`, `config clickhouse`, `completions`, `health`, `reconcile`, `scrub`, `schema`) are in [Roles and short commands](#short-commands).

The roles also serve `/healthz`, `/readyz` and `/metrics` ([deploy.md#monitoring](deploy.md#monitoring)).

There is no `seal` command: a month is never closed for correctness, and `maintain` compacts each partition that received rows ([data.md#compaction](data.md#compaction)). There is no `alerts` command: Alertmanager keeps the alert history.

```
$ bigbrotr --help
Discover, monitor and archive the Nostr network, with provenance, on your own machine.

Usage: bigbrotr [OPTIONS] <COMMAND>

Roles (long-running, one per Compose service):
  collect    Connect to relays, admit events, write the record
  census     Discover relays, run the checks, publish NIP-66 when enabled
  serve      Web interface and HTTP API on 127.0.0.1:7070
  maintain   Compaction, backups, scrub, statistics and rebuilds on a fixed schedule
  migrate    Apply pending schema migrations, then exit
Set up:
  init       Write bigbrotr.toml, secrets/, deploy/ and .env (--preset small|medium|large)
  config     check | env | grants | clickhouse
  completions
Health:
  status     What each role is doing now (--watch, --why <input>, relay <url>)
  doctor     Check engines, schema, invariants, disk, memory, clock, census, backup
  health     Exit 0 when a role is ready: the Compose healthcheck
Relays:
  relay      list | show | add | block | unblock | normalize | probe | sync | check
  census     status | discover
Read (read-only ClickHouse user):
  event      One event with its provenance (hex id, note, nevent)
  author     An author's events, newest first (hex, npub, nprofile)
  coverage   What was collected per relay and month, and what is unknown
  stats      Counts from the statistics tables
  sql        Run SQL, or open the ClickHouse client, as the reader user
  query      Run a NIP-01 filter through the query core
Data in and out:
  import     corpus | export | jsonl
  export     Write Parquet or JSONL into a folder, with a manifest
Maintenance:
  backup     run | list | verify
  restore    Restore a backup into empty engines (<id> · --list · --drill)
  reconcile  Rebuild cursors and identities from the record
  scrub      Compute ids and verify signatures of stored events again
  maintain rebuild <table>  Rebuild one derived table from the record
  prune      Delete data explicitly: by month, provenance, kind, author or id
  schema     json | docs

Exit codes: 0 ok · 1 runtime error · 2 usage or configuration · 3 a check found a problem · 4 not found
Docs: https://bigbrotr.com/docs/0.4/
```

Release: per row

Decides: C-CLI-1, C-CLI-2, C-PRD-8, R-02, R-14, R-44

<a id="exit-codes"></a>
## Exit codes

| Code | Meaning | Examples |
|---|---|---|
| 0 | done, possibly with warnings | `doctor` with a warning; `status` with active warnings; a role stopped with SIGTERM after its last epoch |
| 1 | environment error during the run | ClickHouse or PostgreSQL unreachable; not enough disk for an import; id index being rebuilt; no network |
| 2 | usage or configuration | unknown option; invalid `bigbrotr.toml`; `--confirm` missing outside a terminal; schema newer than the binary; `init` without a terminal and without `--preset`; `prune` refused because the file still collects the data |
| 3 | the check completed and found a problem | `doctor` with an invariant above 0; `scrub` with wrong rows; `backup verify` with different counts; `relay add` or `import` with rejected rows; `config check --strict` with a warning |
| 4 | not found | `event`, `author`, `relay show`, `restore` with an id that does not exist |
| 130 | interrupted with Ctrl-C | the command says what it already wrote |

"Not found" (4) and "cannot answer" (1) are different: with an incomplete id index a command never says "not found".

Release: v0.1 (0 to 3), v0.3 (4)

Decides: C-CLI-7, C-CLI-16

<a id="output"></a>
## Output conventions

| Situation | stdout | stderr | Colors and symbols |
|---|---|---|---|
| Terminal | text for people: aligned tables, thousands separators, units | compact text logs, warnings and errors only (`-v` for info) | yes, unless `NO_COLOR` or `--color never` |
| Pipe or file, without `--json` | plain text: tab-separated, no header, bare numbers | JSON log lines | no; symbols become words (`ok`, `error:`, `warning:`) |
| `--json` | one JSON document; a list is one page document (`--all`: one page per line) | as above | never |
| `-q` | only the result (`relay list`: the URLs; `doctor`: the last line and the problems) | errors only | as the base case |
| Roles | nothing | JSON log lines | no |

By default a command prints what it understood, the plan with sizes, one line per phase, one result line and the next command. `-q` prints the result only; `-v` and `-vv` add detail and engine queries.

Symbols: `✓` (`ok`) done or passed; `✗` (`error:`) refused or failed, always followed by a sentence; `!` (`warning:`) goes on, with something to know; `·` (`-`) separator; `→` (`->`) from … to; `█ ░` (`# -`) progress; `…` (`...`) shortened. Color goes on the symbol only, never on the sentence; only bold, dim, green, red, yellow and cyan, never a background. ASCII when the encoding is not UTF-8, with `TERM=dumb`, or with `--progress=plain`.

| Value | For people | In JSON |
|---|---|---|
| Counts | exact with separators in results (167,425,709); rounded in text (about 21 M events) | integers |
| Sizes | GB = 10^9, GiB = 2^30, as in the configuration file | whole bytes (`_bytes`) |
| Ratios | percent with one decimal (19.6 %) | 0 to 1 (`_ratio`) |
| Times | always UTC, always written with "UTC" or "Z" | RFC 3339 with `Z`; `created_at` in seconds; sighting times in whole milliseconds (`_ms`) |
| Durations | 2 h 21 min, 41 s, 1.8 s | seconds (`_s`) |
| Ids | event ids in hex, authors as npub with the hex once in the author header; full ids in the view of one object, shortened (`5d1e40aa…a77c`) only in narrow columns | lowercase hex |
| Not measured | `—` or a sentence ("7-day figure after 7 days") | `null`, never 0 and never a missing key |

Every input form is accepted (hex, `note`, `nevent`, `npub`, `nprofile`).

Progress: one bar per phase with count, measured speed and elapsed time. Time left appears only after 5 minutes of stable speed and is written "about". Finished phases stay with their measured time. Outside a terminal: one JSON log line every 10 s.

```
relays    ████████████████  19,286 rows                                3 s
events    ███████░░░░░░░░░  71,204,118 / 167,425,709 · 42 % · 3,912 events/s · about 6 h 50 min left
```

```
{"ts":"2027-05-13T04:12:10Z","level":"INFO","msg":"progress","phase":"events","done":71204118,"total":167425709,"rate_per_s":3912}
```

Error messages have one form: what (one sentence, with the exact object), why (the numbers), ways forward (commands to copy, the most likely first), the final state ("Nothing was changed.", "nothing was deleted"). In JSON each error has a stable `code` (`engine_unreachable`).

Release: v0.1

Decides: C-CLI-8, C-CLI-9, C-CLI-12, C-CLI-13, C-CLI-14, C-CLI-15, C-CLI-18

<a id="json-contract"></a>
## JSON contract

- A command that reads a resource prints the document of that resource as [api.md#documents](api.md#documents) defines it, equal to the HTTP body (the comparison test is in [api.md#documents](api.md#documents)): `bigbrotr status --json` is the body of `/v1/status`, `bigbrotr event <id> --json` the body of `/v1/events/{id}`, `bigbrotr relay list --json` a `bigbrotr.relays/1` page. `api.md` owns these shapes; this file shows the same examples.
- A command that is not a resource (`doctor`, `init`, `config check`, `census status`, `scrub`, `sql`, `import`, `export`, `backup`, `restore`, `prune`, `migrate`) prints its own document `bigbrotr.<command>/1`, with `"format"` first and then `"ok"`. The name is the command words joined with dots: `bigbrotr.config.check/1`, `bigbrotr.backup.list/1`. Its list form is a page as in the API: `{"format", "ok", "items", "next"}`.
- Every document starts with `"format"`; one schema name per shape, the same in `openapi.json`, in `bigbrotr schema json` and in this file.
- Inside a major version only additions: new keys, and new values of an enum documented as open. Removing, renaming, changing a type or a meaning makes `/2`. Readers ignore unknown keys. For two releases after a `/2`, `--json-format <name>/1` still prints the old form.
- Types: integers for counts, bytes and Nostr times; decimals only for ratios and speeds; `null` for "not measured".
- A failed command with `--json` prints a `bigbrotr.problem/1` document on stdout, the same object as an API error ([api.md#errors](api.md#errors)), and the text for people on stderr; the exit code stays the one of the table.
- `bigbrotr schema json <command>` prints the JSON Schema. The `schemars` crate generates it from the Rust type of the document; the schemas are saved in `docs/schemas/`, and a test fails when the generated schema differs from the saved one.

| Change | Version |
|---|---|
| new key (`doctor` adds `census` at v0.4) | `/1` stays |
| new value of an open enum (`"health": "unknown"`) | `/1` stays |
| key renamed or removed; type changed; meaning changed | `/2` |

`doctor/1` freezes at v0.1 because the acceptance tests read it. From v0.5 every `/1` document is stable.

Release: v0.1

Decides: C-CLI-10, C-CLI-11

<a id="init"></a>
## init

`init` writes, in an empty folder: `bigbrotr.toml` from a preset ([config.md#presets](config.md#presets)), `secrets/` (one password per engine user, the probe key, mode 600), `deploy/` (ClickHouse config, observe profile files) and `.env` (image, memory limits, `COMPOSE_PROFILES`). It reads the RAM and disk of the machine and writes `memory` as the preset value, at most 75% of the RAM.

It asks questions only on a terminal and only when `--preset` is missing: at most ten questions, each with a default in brackets; pressing Enter at each gives the `small` preset as it is. `--preset` without other flags writes the preset as it is, with no questions. At the end it always prints the same command without questions. Outside a terminal it asks nothing; without `--preset` it exits 2 with the list of presets.

| Question | Flag |
|---|---|
| Machine size: small, medium, large | `--preset` |
| Relays: the preset list, "discovered", or your own URLs | `--relay <url>` (repeatable), `--relays discovered` |
| History: a date, a duration, or none | `--since` |
| Storage levels: as the preset, or every kind full | `--levels preset\|full` |
| Provenance: all or off | `--provenance` |
| Memory for the whole installation | `--memory` |
| Free disk to keep | `--disk-free-min` |
| History bandwidth and monthly transfer | `--bandwidth`, `--transfer-per-month` |
| Publish NIP-66 with your key (v0.4) | `--publish` |
| Reach .onion relays through Tor (v0.4) | `--tor` |

Other flags: `--yes` (no questions), `--engines external --dir <dir>` (static binary: writes `/etc/bigbrotr/bigbrotr.toml`, `secrets/` and an `env` file with the engine URLs), `--secrets` (write only the secret files that are missing; never overwrite one). A test checks that every question has its flag.

```
~/bigbrotr $ docker run --rm -it -v "$PWD:/work" -w /work ghcr.io/bigbrotr/bigbrotr:0.4.0 init
bigbrotr init · writes bigbrotr.toml, secrets/, deploy/ and .env in /work
this machine: 4 cores · 16.0 GB RAM · 233 GB free on /work (SSD)
Every answer has a flag; the command that repeats this without questions is printed at the end.

? Machine size [small]                                                       small
? Relays: 1 the first 20 of the seed list · 2 discovered · 3 your own URLs [1] 1
? How far back should history go? a date, a duration, or none [12 months]     12 months
? Storage levels: 1 as the preset (lean, with profiles, notes, follows and relay lists full) · 2 every kind full [1]  1
? Provenance: all or off [all]                                                all
? Memory for the whole installation [8GB]                                     8GB
? Keep at least this much disk free [15%]                                     15%
? History download ceiling [2MB/s] · per month, 0 = none [500GB]              2MB/s · 500GB
? Publish the checks as NIP-66 events signed with your key? [y/N]             n
? Reach .onion relays through Tor? [y/N]                                      n

summary   preset small · 20 relays · clearnet · history 12 months · provenance all
          memory 8GB · 100 connections · roles collect, census, serve, maintain
          disk about 5 GB a month (estimate, not measured)
✓ wrote bigbrotr.toml   43 lines · hash 3c1f9a02
✓ wrote secrets/        5 passwords and the probe key, mode 600
✓ wrote deploy/         clickhouse config, observe profile
✓ wrote .env            image, limits of 7 services, COMPOSE_PROFILES=census,serve
same result without questions:
  bigbrotr init --preset small --yes
next:
  alias bigbrotr='docker compose run --rm cli'
  bigbrotr config check
  docker compose up -d
```

```
$ docker run --rm -v "$PWD:/work" -w /work ghcr.io/bigbrotr/bigbrotr:0.4.0 init
error: init asks questions only on a terminal, and stdin is not one. Give a preset:
  bigbrotr init --preset small --yes
presets   small  20 seed relays · light storage levels · memory 8GB
          medium 300 seed relays · every kind full · memory 16GB
          large  every discovered relay · clearnet and Tor · memory 32GB
memory is never more than 75 % of this machine's RAM.
$ echo $?
2
$ docker run --rm -v "$PWD:/work" -w /work ghcr.io/bigbrotr/bigbrotr:0.4.0 init --preset small --yes
error: bigbrotr.toml already exists (hash 3c1f9a02). init never overwrites a file.
To start again, move it away first: mv bigbrotr.toml bigbrotr.toml.old
$ echo $?
2
```

Release: v0.3

Decides: C-CLI-3, C-CLI-4, C-DEP-4, C-DEP-5, C-PRD-4

<a id="status"></a>
## status

`status` says what each role is doing now: for each role a state and the three or four numbers that say whether it is healthy, then disk, memory, network, backup and active warnings. It exits 0 even with warnings: it worked and reports the state. For a scripted verdict use `doctor`.

```
$ bigbrotr status
bigbrotr 0.4.0 · config 3c1f9a02 · up 3 min · schema ch 0008 pg 0005
collect   running   18 relays live · 1 connecting · 1 backoff (relay.example.net: tls expired)
          ingest    6.4 events/s new · 43.1 copies/s · repeated bodies 0.00 %
          lag       live p95 1.8 s · chain 0.07 s of the 2 s epoch (4 %)
          history   since 2026-05-12 (12 months) · 0 of 19 relays done · open windows 2027-05, 2027-04
          governor  credit 100 % · parts max 7 · merges 0.03 · wanted 1,204
census    running   round 1 done 2 min ago · 20 relays · up 19 · down 1
serve     running   127.0.0.1:7070 · access loopback · 0 requests
maintain  idle      next: compaction in 12 min · backup in 23 h 57 min · scrub 0 % of the 30-day cycle
disk      clickhouse 0.3 GB used · 212 GB free (91 %) · history stops at 25 %
memory    collect 0.4 / 1.64 GB · clickhouse 1.1 / 3.63 GB · serve 0.1 / 0.41 GB · postgres 0.1 / 0.18 GB
backup    ! no target: set BIGBROTR_BACKUP_URL in .env, then docker compose up -d
```

| Line | Meaning |
|---|---|
| live | sockets with an open live subscription and an EOSE received |
| backoff | the relay failed; the reason comes from the last session or the census |
| new · copies | new events and sightings per second, 1-minute average |
| repeated bodies | bodies already written that the dedupe map did not recognize; above 1% it is a warning |
| live p95 | from receipt to acknowledged write; target 5 s |
| chain | last write chain against the 2 s epoch; above 50% the disk cannot keep up |
| credit | history credit set by the governor every 10 s |
| wanted | ids announced by NIP-77 whose body is still missing |

Variants: `--watch` redraws every 2 s; `--why credit` explains which governor input keeps the credit low; `--why disk` gives thresholds, growth, largest users of the volume and ways forward; `--stages` shows each stage of the flow and names the bottleneck ([flow.md#status](flow.md#status)); `status relay <url>` shows only what the sockets of one relay do now; `--json` prints `bigbrotr.status/1`.

```
$ bigbrotr status --why credit
governor  credit 0 % for 41 min
  parts max   412 in sightings/202705 (halves above 300, zero above 600) !
  merges      pool 0.94 (halves above 0.9) !
  chain       0.71 s of 2 s (36 %) ✓
  wanted      38,104 (halves above 5 M) ✓
  disk        41 % free (history stops below 25 %) ✓
→ merges are behind the inserts. Credit comes back when parts < 150 and merges < 0.7.
  Usual cause: an HDD under ClickHouse, or memory below the tested minimum.
```

```
$ bigbrotr status --json
{ "format": "bigbrotr.status/1", "bigbrotr": "0.4.0", "as_of_ms": 1810112043000,
  "config_hash": "3c1f9a02", "config_applied": true, "schema": { "clickhouse": 8, "postgres": 5 },
  "roles": {
    "collect": { "state": "running", "since_ms": 1810111862000, "heartbeat_age_s": 4,
      "relays": { "live": 18, "connecting": 1, "backoff": 1, "history": 19, "history_done": 0, "rotated_out": 0 },
      "ingest": { "events_per_s": 6.4, "copies_per_s": 43.1, "repeated_bodies_ratio": 0.0 },
      "governor": { "credit_ratio": 1.0, "parts_max": 7, "merge_pool_ratio": 0.03, "wanted": 1204 } },
    "census": { "state": "running", "since_ms": 1810111862000, "heartbeat_age_s": 7, "round": 1,
      "last_round_ms": 1810111921000, "relays": { "up": 19, "flaky": 0, "down": 1, "unknown": 0 } },
    "serve": { "state": "running", "since_ms": 1810111863000, "heartbeat_age_s": 0,
      "listen": "127.0.0.1:7070", "access": "loopback", "requests": 0 },
    "maintain": { "state": "idle", "since_ms": 1810111862000, "heartbeat_age_s": 9,
      "next": [ { "job": "backup", "at_ms": 1810198260000 } ] } },
  "lag": { "admit_s": 0.03, "epoch_s": 2.0, "chain_s": 0.07, "derived_s": 0.9, "live_p95_s": 1.8 },
  "disk": { "used_bytes": 312004118, "free_bytes": 212118002176, "free_ratio": 0.91,
            "history_stop_ratio": 0.25, "collect_stop_ratio": 0.20, "refuse_ratio": 0.15 },
  "memory": { "collect": { "used_bytes": 402653184, "limit_bytes": 1638924288 } },
  "backup": { "target": null, "last_ok_ms": null, "last_drill_ms": null },
  "alerts": [],
  "warnings": [ { "id": "backup.target_missing", "since_ms": 1810111862000,
    "message": "no backup target", "fix": "set BIGBROTR_BACKUP_URL in .env, then docker compose up -d" } ] }
```

Release: v0.2 (collect lines), v0.3 (all roles, disk, backup), v0.4 (census)

Decides: C-CFG-17

<a id="relay"></a>
## relay

The registry and its rules (URL rules v1, candidates, validation, aliases, state and health) are in [census.md](census.md). State words: `active`, `dormant`, `alias`, `blocked`; health words, only inside `active`: `up`, `flaky`, `down`, `unknown`; a candidate is `waiting` or `expired`.

`relay list` reads the registry (PostgreSQL), the per-relay status row of collect and the record:

```
$ bigbrotr relay list
URL                       STATE   HEALTH CLASS RTT    COPIES 24H FIRST HERE SINCE
wss://relay.damus.io      active  up     nip77 121 ms 612,004    22.5 %     2027-05-12
wss://nos.lol             active  up     nip77 143 ms 544,918    14.9 %     2027-05-12
wss://relay.primal.net    active  up     paged 188 ms 498,113    12.2 %     2027-05-12
wss://relay.nostr.bg      active  flaky  paged 402 ms 97,005      1.7 %     2027-05-12
wss://relay.noswhere.com  active  up     live  347 ms 22,410      1.6 %     2027-05-12
wss://relay.example.net   active  down   —     —      0           —         2027-05-12
… 14 more
20 collected · up 18 · flaky 1 · down 1 · 1,184 candidates (--candidates) · 27 aliases (--aliases)
```

`CLASS` is the relay class found by `relay probe` (`live`: the relay gives no history). `FIRST HERE` is the share of the last 24 h's new events seen first on that relay (sum 100%). `--health down` shows the socket columns instead (example in [collect.md#backoff](collect.md#backoff)). `-q` prints only URLs; outside a terminal the table is tab-separated with no header; `--json` prints a `bigbrotr.relays/1` page, the body of `GET /v1/relays` with the same filters ([api.md#res-relays](api.md#res-relays)).

```
$ bigbrotr relay list --health down,flaky -q
wss://relay.nostr.bg
wss://relay.example.net
$ bigbrotr relay list --json | jq -c '{format, n: (.items | length), next}'
{"format":"bigbrotr.relays/1","n":20,"next":null}
```

`relay show` gives everything known about one relay. For an alias it names the target relay and the alias test.

```
$ bigbrotr relay show wss://nos.lol
wss://nos.lol · relay 17 · clearnet · state active · health up
discovered  2026-12-09 · source seed · collected since 2027-05-12 09:11:41 UTC
aliases     27 addresses on host nos.lol are copies of this relay (bigbrotr relay list --aliases)
collection  class nip77 · probed 2027-05-12 09:11 · access anon · page 500
sockets     live 1 · history 1
live        session 4,118,022 open since 09:11:41 (ok so far)
history     neg 2027-05 ok · neg 2027-04-12 → 2027-04-30 running 61 %
copies      544,918 in 24 h · 1,733,207 since start · 81,302 events first seen here · 0 rejected
coverage    live since 2027-05-12 09:11 · history 2027-04-23 → now
            2027-04-12 → 04-23: unknown (running) · before 2026-05-12: not asked (since = 12 months)
checks      round 09:15 · open 143 ms ok · read 201 ms ok · write skip (write_probe = false)
nip11       strfry 1.2.0 · NIPs 1 2 4 9 11 22 28 40 42 45 70 77 · max_limit 500 · no auth
ssl         verify ok · Let's Encrypt · expires 2027-07-02 (51 days) · host check
alerts      none
$ bigbrotr relay show wss://nos.lol/inbox
wss://nos.lol/inbox · relay 9,402 · clearnet · state alias of wss://nos.lol (relay 17)
alias test  2027-05-02 · method live-v1 · 10 of 10 events also on wss://nos.lol · NIP-11 equal
            never connected, never measured, no sightings · re-test 2027-06-01
```

`relay add` creates a candidate (`source = operator`) and makes its first validation attempt at once ([census.md#validation](census.md#validation)). A candidate that passes enters the registry as `active` or as `alias`. With a list in `[collect] relays`, collect does not read the registry for new relays, so the command prints the line to add to the file. Exit 3 when at least one URL was rejected.

```
$ bigbrotr relay add 'wss://Relay.Example.org/' wss://nos.lol https://relay.example.com
✓ wss://relay.example.org   candidate (operator) · validation: 101, EOSE, 0 events · active, health unknown
· wss://nos.lol             already known: relay 17, active
✗ https://relay.example.com rejected: scheme must be ws or wss (R1)
1 added · 1 known · 1 rejected
! collect reads [collect] relays in bigbrotr.toml, a list of 20 URLs. To collect the new relay,
  add this line to that list and restart collect:
    "wss://relay.example.org",
  bigbrotr config check shows the change before the restart.
$ echo $?
3
```

`relay normalize` prints the canonical form and the URL rules that applied; the example is in [census.md#url-rules](census.md#url-rules).

`relay block` stops collection and census checks of a relay at once; its past rows stay. A URL that is not in the registry gets a `blocked` row, so discovery skips it. Only the user blocks and unblocks; `relay unblock` makes the relay `dormant` with the same id and re-checks it at once ([census.md#life-cycle](census.md#life-cycle)).

```
$ bigbrotr relay block wss://spam.example.net
Block wss://spam.example.net (relay 9,114, active, up)?
collect closes its 2 sockets now; census stops checking it; nothing new is stored from it.
Its 12,881 past sightings and 4 sessions stay in the record.
Type the host to confirm: spam.example.net
✓ blocked · collect closed 2 sockets · undo: bigbrotr relay unblock wss://spam.example.net
$ bigbrotr relay block wss://spam2.example.net < /dev/null
error: relay block changes what is collected and needs a confirmation.
Not on a terminal, so add: --confirm=spam2.example.net
$ echo $?
2
```

`relay probe` and `relay sync` print what collect does for one relay; examples in [collect.md#class](collect.md#class) and [collect.md#nip77](collect.md#nip77). `relay check` runs every census check on one relay and prints it without storing it; `--store` writes it as a round. Example in [census.md#checks](census.md#checks).

Release: v0.2 (`probe`, `sync`), v0.3 (`list`, `show`, `add`, `normalize`, `block`, `unblock`), v0.4 (`check`, the live alias test)

Decides: C-CLI-5, C-CLI-6, C-PRD-14, R-30, R-32, R-33

<a id="census"></a>
## census

`census status` prints the round, the registry counts by state and health, the counts per network, the last 24 hours of discovery, the canary, the write probe and publication. `census discover` runs one discovery pass now; `--dry-run --since 24h` writes nothing and prints what each source found, the URLs the rules rejected and the per-event and per-host caps (at most 50 new candidates per host per day). Both outputs, and their JSON form `bigbrotr.census.status/1`, are fixed in [census.md#reading](census.md#reading) and [census.md#sources](census.md#sources).

Release: v0.4

Decides: R-34, R-35

<a id="event"></a>
## event

`event` answers "do you have this event, from which relays, since when?" in three blocks: the event, where it was seen, and where its absence is proven. It accepts hex, `note1…` and `nevent1…`.

```
$ bigbrotr event a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18
kind 1 · created 2027-05-14 08:58:21 UTC · level full · id ✓ signature ✓ (checked at admission)
id       a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18
author   npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj "attic-relay"
content  first light from the relay in the attic. bigbrotr on an old laptop, 20 relays, 8GB
tags     t attic · client nostrudel

seen on 5 of 20 collected relays
  relay                     method  first seen (UTC)            after created_at
  wss://relay.damus.io      live    2027-05-14 08:58:22.104     +0.9 s  first
  wss://nos.lol             live    2027-05-14 08:58:22.231     +1.0 s
  wss://relay.primal.net    live    2027-05-14 08:58:22.617     +1.4 s
  wss://nostr.mom           live    2027-05-14 08:58:25.080     +3.9 s
  wss://relay.snort.social  neg     2027-05-14 09:31:07.112     +32 min  history, NIP-77
not seen
  absent on 9 relays    an ok history session covered 08:58:21 without it (anonymous access)
  unknown on 6 relays   no ok session covers that time yet, or the relay gives no history
                        --absence lists them
references  replies 2 · reactions 14 · reposts 1   (bigbrotr query '{"#e":["a095f20f…"]}')
```

"Absent" is proof: an `ok` history session covered that moment and did not have the event. "Unknown" is not. `method` is `live` or `req` (the relay served the bytes), `neg` (the relay listed the id in a NIP-77 set), or `import`. With `provenance = "off"` for the period the block reads "provenance not recorded in this period".

`--raw` prints the signed event as one JSON line that any Nostr tool can verify. For a `lean` or `meta` event `--raw` refuses (exit 2), because the stored row no longer matches its id; `--json` gives the row.

```
$ bigbrotr event 8cb610900f9e347fae886dc6507795ec745c4c3fcb2eb2c73e14934c867ee057
kind 30078 · created 2027-05-13 19:02:44 UTC · level lean · id ✓ signature ✓ (at admission)
author   npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj
content  not stored: kind 30078 is lean in [collect.kinds] (2,904 bytes)
tags     d nostrudel/settings
! this row cannot be served back as an event: without content its id no longer matches it.
seen on 1 of 20 collected relays
  wss://nos.lol             live    2027-05-13 19:02:44.910     +0.9 s
```

```
$ bigbrotr event ba72499bfa121e836b2ac15726ee7d6b0af6ab13c38e92cae0d15057b159987f
✗ not found: no event with this id in the record.
  the record holds 20 relays, history from 2026-05-12 (since = 12 months) · kinds per [collect.kinds]
  id index complete to 09:41:12 (lag 3 s)
  an event of a skipped kind, or of a removed period, is never found.
$ echo $?
4
$ bigbrotr event ba72499b…   # during an index rebuild
error: cannot answer now: the id index is being rebuilt after a restore (62 %, about 40 min left).
The record may hold this event. Retry later, or search the record directly (slow):
  bigbrotr event ba72499b… --scan --since 2027-01-01
$ echo $?
1
```

`--json` prints `bigbrotr.event/1`, the body of `GET /v1/events/{id}` ([api.md#res-event](api.md#res-event)); the full list of sightings with the absence proofs is `--absence --json`, a `bigbrotr.sightings/1` page ([api.md#res-sightings](api.md#res-sightings)):

```
$ bigbrotr event 9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b --json
{
  "format": "bigbrotr.event/1",
  "event": {
    "id": "9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b",
    "pubkey": "74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742",
    "created_at": 1795874591, "kind": 1,
    "tags": [["t", "nostr"], ["t", "relays"]],
    "content": "Ran the relay overlap numbers again on last month. …",
    "sig": "1a26f3c041b7a011147fba838553109abe0a91ed7c90ba3374454e60f3d34d709403798fd869f4d46ed28e05c176e5c9c1de94e302e8d83086d0e638faeb2107"
  },
  "level": "full",
  "verified": { "id": true, "sig": true, "at": "admission" },
  "ins": "2026-11-28",
  "sightings": { "provenance": "all", "relays": 27, "first_seen_ms": 1795874591412,
                 "by_method": { "live": 10, "req": 15, "neg": 2 }, "gone": 1 },
  "marks": { "deleted": false, "expired": false, "replaced": false },
  "references": { "replies": 14, "reactions": 31, "reposts": 3, "zaps": 2, "exact": true },
  "links": { "sightings": "/v1/events/9d2dc522…f06b/sightings" }
}
```


Release: v0.3

Decides: C-CLI-2, C-CLI-13, C-PRD-8, C-PRD-11, C-PRD-13

<a id="author-coverage-query"></a>
## author, coverage, query

```
$ bigbrotr author npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj --limit 4
npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj
hex       52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1
profile   attic-relay · "small relay and archive in an attic" · kind 0 of 2027-05-11
events    184 stored · kind 1: 142 · 7: 31 · 6: 5 · 30078: 2 · 3: 2 · 0: 1 · 10002: 1
span      2026-05-12 → 2027-05-14 · on 17 of 20 collected relays
writes to wss://relay.damus.io, wss://nos.lol, wss://relay.primal.net (its kind 10002)
created (UTC)        kind  level  relays  content
2027-05-14 08:58:21  1     full   5       first light from the relay in the attic. bigbrotr on an o…
2027-05-14 07:12:09  7     meta   3       reaction · target not stored (meta keeps id, author, kind, time)
2027-05-13 22:41:03  6     lean   2       repost of 5d1e40aa…a77c · content not stored
2027-05-13 19:02:44  30078 lean   1       app data · d nostrudel/settings · content not stored
more: bigbrotr author npub12tez…qsj --limit 4 --cursor c1.MTgxMDE0Njc5ODo3YzBm
```

The cursor is opaque and bound to the filter, as in the API. `--json` prints a `bigbrotr.events/1` page, the body of `GET /v1/events?authors=<pubkey>` with the same flags ([api.md#res-events](api.md#res-events)).

```
$ bigbrotr coverage --since 2026-12
month    relays  complete      partial  refused  not yet  events
2026-12  1,604   1,301  81 %   162      96       45       58.2 M
2027-01  1,655   1,377  83 %   149      91       38       64.9 M
2027-05  1,893   live since 2027-05-12, revisits of the last 48 h                 71.8 M
complete   an ok session covers the month for every collected kind
refused    the relay refused the window (auth, age or size): bigbrotr relay show <url>
not yet    no session asked yet; counts that need these relays are unknown, not zero
```

`coverage` reads the same core function as `GET /v1/coverage` ([api.md#res-coverage](api.md#res-coverage)); `--relay` gives one row per month for one relay. `--json` prints a `bigbrotr.coverage/1` page, the body of `GET /v1/coverage` with the same parameters.

`query` takes a NIP-01 filter (JSON) and runs it through the query core with the request budget of the API (`loopback` values). It prints the events in the table form of `author`, newest first, with `--limit` and `--cursor` as in `author`; `--json` prints a `bigbrotr.events/1` page, the body of `POST /v1/events/query` with the same filter. Over budget it exits 1 with the estimate and the fields to add, as the API's `query-too-broad` error; an invalid filter exits 2.

Release: v0.3

Decides: C-CLI-2, C-PRD-8, C-PRD-10, C-PRD-11

<a id="stats"></a>
## stats

`stats` reads the statistics tables ([statistics.md](statistics.md)). Every number carries the insert day it is complete to.

```
$ bigbrotr stats kinds --since 30d --top 5
events per kind, created 2027-04-14 → 2027-05-14 · complete to insert day 2027-05-13
kind   events       share   bytes (content)
7      23,401,118   41.2 %  0.31 GB
1      14,889,502   26.2 %  4.02 GB
1059    3,120,447    5.5 %  2.88 GB
6       2,904,331    5.1 %  0.04 GB
0         701,226    1.2 %  0.29 GB
$ bigbrotr stats replication --month 2027-04
relays per event, created 2027-04 · provenance all · complete to insert day 2027-05-13
relays   1       2       3–5     6–10    11–20   > 20
events   31.2 %  14.8 %  21.0 %  18.4 %  11.9 %  2.7 %
counts are relays where BigBrotr saw the event, among the collected relays (coverage: bigbrotr coverage)
```

Flags: `--since` and `--until` (days of `created_at`), `--month` (one month), `--kinds`, `--relay <url>`, `--top N` (rows, default 20). `--json` prints one `bigbrotr.stats/1` page per statistics table the view reads (one line each), each the body of `GET /v1/stats/{table}` with the same filter, with `complete_to`. A table that is being rebuilt exits 1 with "rebuilding" and the age of the last good state.

`stats relays` reads `relay_day`, `relay_span` and `exclusive`; `stats authors` (v0.4) reads `author_day`; `stats overlap` (v0.4) reads `overlap`; `stats delay` (v0.4) reads `delay_first`, which counts live arrivals only ([statistics.md#delay-first](statistics.md#delay-first)). A table that needs provenance says "not recorded" for periods without it.

Release: v0.3 (`kinds`, `relays`, `replication`), v0.4 (`authors`, `overlap`, `delay`)

Decides: C-PRD-8, R-08, R-44

<a id="sql"></a>
## sql

`sql` connects as the read-only user `reader` (ClickHouse settings profile `bb_reader`) and prints a table. Without a query it opens the ClickHouse client. Public counts go through the exact `bb.*` views; a plain `count()` on the record tables is wrong while unmerged rows exist ([data.md](data.md), [api.md](api.md)).

```
$ bigbrotr sql "SELECT kind, level, count() AS events FROM bb.event
               WHERE created_at >= toUnixTimestamp(now()) - 86400 GROUP BY kind, level ORDER BY events DESC LIMIT 4"
connected as reader to clickhouse:8123 · profile bb_reader · data as of 08:00:04Z
kind  level   events
7     meta    781442
1     full    402118
9735  lean    88310
0     full    41226
4 rows · 0.31 s · read 1.43 M rows, 41.2 MB
```

A query over the `bb_reader` limits fails with the ClickHouse error and exit 1. `--json` prints a `bigbrotr.sql/1` document: `{"format", "ok", "items", "next": null}`, one item per row. `--out x.parquet` or `--out x.csv` writes the rows to a file; the format follows the extension.

Release: v0.3

Decides: R-53

<a id="import"></a>
## import

Three forms, always these names. Every imported event goes through the same admission as collection: id computed again, signature verified, levels from `[collect.kinds]`, dedupe. Rejected lines go to `rejects/`, never to the record. Import streams run with fsync off and one final sync, and start only when the governor has credit, so live collection never slows down.

| Form | Source | Sightings | From |
|---|---|---|---|
| `import corpus <dir>` | the Parquet corpus of the Python predecessor | on the relays it names, method `import`, crawl time in seconds; alias addresses merged into their relay | v0.3 |
| `import export <dir>` | a folder written by `export` on another installation | as exported (method kept) | v0.4 |
| `import jsonl <file> --source <name>` | any file of signed NIP-01 events, one per line | on a placeholder relay `import:<name>` (network `import`), method `import`; relay counts and public views leave network `import` out | v0.4 |

```
/srv/bigbrotr $ bigbrotr import corpus /srv/old-bigbrotr/parquet
source    BigBrotr (Python) Parquet archive · manifest found · 111 GB
          events 167,425,709 · sightings 3,864,316,584 · relay URLs 19,286 · collected 2026-03-15 → 2026-06-15
mapping   sightings get method import on the relay the Python crawl named (crawl time, whole seconds)
          relay URLs through the URL rules: 19,286 → 19,286, no collisions
          alias addresses merged: 5,232 addresses into 297 relays · sightings 3.86 G → 1.62 G
          no sessions: the Python crawl left no coverage evidence, so absence stays unknown
checks    every event: id computed again, signature verified · failures go to rejects/
pace      starts only when governor credit is high; live collection is never slowed
disk      needs about 0.10 TB in ClickHouse (estimate) · free 2.31 TB
relays    ████████████████  19,286 rows                                3 s
events    ███████░░░░░░░░░  71,204,118 / 167,425,709 · 42 % · credit 61 % · live p95 2.2 s
```

```
/srv/bigbrotr $ bigbrotr import corpus /srv/old-bigbrotr/parquet     # again, after it finished
✓ nothing to do: this archive (manifest blake3 7d1e…09c2) was imported on 2027-05-13 in 11 h 42 min.
  events 167,425,709 = manifest ✓ · sightings after the alias merge 1,621,771,175 ✓ · rejected 0
  --again reads it all and writes only missing rows (a replay repeats work, never a row)
```

```
/srv/bigbrotr $ bigbrotr import jsonl ./archive-2024.jsonl.zst --source archive-2024
source    archive-2024.jsonl.zst · 2.1 GB compressed · one NIP-01 event per line
evidence  sightings go to import:archive-2024 (network import), method import
events    ████████████████  9,882,410 lines read                     14 min 2 s
✓ archive-2024 imported
  new       3,103,208 stored · full 2,211,090 · lean 640,118 · meta 252,000 (per [collect.kinds])
  skipped   1,018 of a skip kind: counted, not stored
  known     6,776,751 already in the record: one import sighting each, bodies untouched
  invalid   1,433 · id mismatch 1,201 · bad signature 232 → rejects/archive-2024.jsonl
$ echo $?
3
```

Every line ends in exactly one counter (3,103,208 + 1,018 + 6,776,751 + 1,433 = 9,882,410). A command that cannot finish does not start: the disk check runs before the first row.

The corpus disk figure: 447 B per event plus 52 B of merged sightings per event, about 0.08 TB of record, plus indexes and statistics (measured on the development disk, `9-statistics.md`).

Release: v0.3 (`corpus`), v0.4 (`export`, `jsonl`)

Decides: R-18, R-31, R-44

<a id="export"></a>
## export

`export` writes a subset of the record into a folder: Parquet (events, sightings, sessions, relays) or JSONL (signed events only, plus `sightings.jsonl`). The manifest (`MANIFEST.json`, counts, BLAKE3 and SHA-256 of each file, filter, cut, config hash, version) is written last: if it is there, the folder is complete. The cut is an insert day: an export holds the rows inserted up to that day, so exports add up. File format: [api.md](api.md) and [data.md](data.md).

```
$ bigbrotr export --kinds 1,6,7 --since 2027-05-01 --until 2027-06-01 --out ./exports/notes-2027-05
plan      filter kinds 1, 6, 7 · created_at 2027-05-01 → 2027-06-01 (UTC) · all authors · all relays
          levels kind 1 full · kind 6 lean · kind 7 meta (as stored; an export never adds content)
          tables events, sightings, sessions, relays · format parquet
          cut rows inserted up to insert day 2027-06-20
          size about 10 M events, 68 M sightings, 3 GB (from part statistics, estimate)
disk      ./exports has 391 GB free ✓
events    ████████████████  10,088,104 rows                          1 min 04 s
sightings ████████████████  67,590,297 rows                          1 min 49 s
sessions  ████████████████  4,212 rows                               1 s
relays    ████████████████  20 rows                                  0 s
manifest  ✓ MANIFEST.json · BLAKE3 and SHA-256 of 31 files
✓ ./exports/notes-2027-05 · 2.8 GB · 31 files · 2 min 58 s
  config hash 3c1f9a02 recorded: a kind at skip is absent by choice, not by the network
next time: bigbrotr export --after ./exports/notes-2027-05/MANIFEST.json --out ./exports/notes-2027-06
```

```
$ bigbrotr export --relay wss://nos.lol --format jsonl --out ./exports/nos-lol
filter    every kind · created_at 2026-05-12 → now · sightings on wss://nos.lol
events    ████████████████  3,412,077 written · 1,208,334 left out (lean, meta)    31 s
✓ ./exports/nos-lol · 0.7 GB · events-*.jsonl.zst + sightings.jsonl.zst + MANIFEST.json
! left out: lean and meta rows. JSONL holds only events that verify. Parquet keeps them, with the level column.
```

`--dry-run` stops after the plan. Time is never predicted before the start. Export then `import export` on an empty installation gives the same rows: this is an exit test of v0.4 ([deploy.md#exit-tests](deploy.md#exit-tests)).

Release: v0.4

Decides: R-02

<a id="doctor"></a>
## doctor

`status` says what happens; `doctor` says whether the installation is healthy. It reads engines, users, schema, configuration, record invariants, derived indexes, disk, memory, clock, census and backup, and changes nothing. Exit 0 with warnings, 3 with a problem; `--strict` also counts warnings. `--engines` checks only the engines (used before the first start with external engines).

```
$ bigbrotr doctor
bigbrotr 0.4.0 · config /etc/bigbrotr/bigbrotr.toml 3c1f9a02 · 2027-05-15 07:40:12 UTC
engines     clickhouse 26.8.56.12 ✓ · postgres 18.1 ✓ · users collect, census, reader, admin ✓
schema      clickhouse 0008 ✓ · postgres 0005 ✓ · hashes match ✓
config      valid ✓ · running roles use the same hash: collect, census, serve, maintain ✓
data        events 1,712,408 · sightings 11,203,557 · relays with sightings 20
            first seen 2027-05-12 09:11:41 → 2027-05-15 07:40:09 (2 d 22 h)
invariants  sightings without event 0 ✓ · events without sighting (provenance all) 0 ✓
            sessions beyond data 0 ✓ · cursors beyond acknowledged 0 ✓
            relays missing in clickhouse 0 ✓ · identity sequences behind data 0 ✓
derived     id_index, tags complete to 07:40:06 (lag 6 s) ✓ · statistics complete to insert day 2027-05-14 ✓
compaction  partitions waiting 2 · oldest 3 h ✓
disk        91 % free · history stops at 25 %, collection at 20 %, inserts refused at 15 % ✓
memory      every role under its limit · oom kills since start 0 ✓
clock       offset 4 ms ✓
census      round 846 ok · canary 3 of 3 ✓ · geo and net skipped: no database (optional)
backup      ! no target: set BIGBROTR_BACKUP_URL in .env, then docker compose up -d
! 15 ok · 1 warning · 0 problems
$ echo $?
0
```

```
$ bigbrotr doctor --json
{ "format": "bigbrotr.doctor/1", "ok": true, "bigbrotr": "0.4.0", "at": "2027-05-15T07:40:12Z",
  "config": { "path": "/etc/bigbrotr/bigbrotr.toml", "hash": "3c1f9a02", "valid": true, "roles_same_hash": true },
  "engines": { "clickhouse": { "reachable": true, "version": "26.8.56.12" }, "postgres": { "reachable": true, "version": "18.1" } },
  "schema": { "clickhouse": { "applied": 8, "expected": 8, "hashes_match": true },
              "postgres": { "applied": 5, "expected": 5, "hashes_match": true } },
  "data": { "events": 1712408, "sightings": 11203557, "relays_with_sightings": 20,
            "first_seen_min": "2027-05-12T09:11:41Z", "first_seen_max": "2027-05-15T07:40:09Z", "span_s": 253708 },
  "invariants": { "sightings_without_event": 0, "events_without_sighting": 0, "sessions_beyond_data": 0,
                  "cursors_beyond_acknowledged": 0, "relays_missing_in_clickhouse": 0, "identity_sequences_behind_data": 0 },
  "derived": { "complete_to": "2027-05-15T07:40:06Z", "lag_s": 6 },
  "disk": { "free_ratio": 0.91, "history_stop_ratio": 0.25, "collect_stop_ratio": 0.20, "refuse_ratio": 0.15 },
  "clock": { "offset_ms": 4 },
  "backup": { "target": null, "last_ok_at": null, "last_verified_at": null, "last_drill_at": null },
  "findings": [ { "id": "backup.target_missing", "status": "warn", "message": "no backup target",
                  "fix": "set BIGBROTR_BACKUP_URL in .env, then docker compose up -d" } ],
  "summary": { "ok": 15, "warn": 1, "fail": 0 } }
```

The v0.1 acceptance test reads it:

```
bigbrotr doctor --json | jq -e '
  .format == "bigbrotr.doctor/1" and .data.sightings >= .data.events
  and .data.relays_with_sightings >= 10 and .data.span_s >= 3600
  and ([.invariants[]] | add) == 0'
```

When it finds a problem, the fix never deletes data:

```
$ bigbrotr doctor
…
invariants  cursors beyond acknowledged 41 ✗
✗ 14 ok · 1 warning · 1 problem
cursors beyond acknowledged: 41 cursors claim history the record does not hold.
This follows an unclean stop of the host or a partial restore. Fix it without deleting anything:
  bigbrotr reconcile     rebuilds cursors from sessions: 41 move back, the gap is fetched again
  bigbrotr doctor        should then show 0
If it comes back after reconcile, open an issue and attach: bigbrotr doctor --json
$ echo $?
3
```

At v0.1 `doctor` already reports all six invariants, but `reconcile` arrives at v0.2. So at v0.1 three of them, `cursors_beyond_acknowledged`, `relays_missing_in_clickhouse` and `identity_sequences_behind_data`, are reported with no repair command: the fix text says "repair: `bigbrotr reconcile` (v0.2)" and that data collected by v0.1 is throwaway ([ROADMAP.md](../../ROADMAP.md)). The exit code is 3, as for any invariant above 0.

Release: v0.1 (`doctor/1` freezes), v0.3 (`--engines`, backup), v0.4 (census)

Decides: C-CLI-16, R-18

<a id="backup"></a>
## backup and restore

The mechanism is in [deploy.md#backup](deploy.md#backup). The commands:

```
$ bigbrotr backup run
backup 2027-05-16T09:11:03Z → file:///backups
postgres     pg_dump                                   1.2 MB    1 s
events       base: no earlier backup · 6 partitions    2.1 GB   48 s
sightings    base · 6 partitions                       0.6 GB   12 s
others       sessions, transitions, relays, checks, documents, statistics    41 MB    2 s
config       bigbrotr.toml, .env (no secrets)          4 KB
derived      id_index, tags skipped: rebuilt after a restore
✓ backup 2027-05-16 · base · 2.7 GB · 1 min 4 s
$ bigbrotr backup verify 2027-05-16
restore into a scratch database bigbrotr_verify_1810458000
events     rows 2,281,903 = source at backup time ✓ · sample 10,000: id ✓ signature ✓
sightings  rows 14,906,022 = source ✓
postgres   relays 20 · candidates 1,185 · cursors 58 ✓
✓ 2027-05-16 restorable · scratch database dropped · 2 min 31 s
$ bigbrotr backup list --json
{"format":"bigbrotr.backup.list/1","ok":true,"target":"file:///backups","next":null,
 "items":[{"id":"2027-05-16","kind":"base","bytes":2712004118,"base":null,"verified_ms":1810459140000,"tag":null}]}
```

`restore` writes only into empty engines and never merges into a running record:

```
$ bigbrotr restore 2027-05-16 --from file:///backups
error: clickhouse database bigbrotr is not empty (2,604,118 events).
restore writes only into empty engines; it never merges into a running record.
On a new machine: install, run docker compose up -d clickhouse postgres, then restore.
$ echo $?
2
newhost ~/bigbrotr $ bigbrotr restore 2027-05-16 --from file:///backups
Restore backup 2027-05-16 (base, 2.7 GB, verified 2027-05-16 09:15) into clickhouse 26.8.56.12 and postgres 18.1?
Both are empty ✓
Type the backup id to confirm: 2027-05-16
schema     backup ch 0008 · pg 0005 · this binary (0.4.0) knows both ✓
postgres   pg_dump 2027-05-16T09:11Z                    1.2 MB    1 s
events     base · 6 partitions                          2.1 GB   41 s
sightings  base · 6 partitions                          0.6 GB   10 s
others     sessions, transitions, relays, checks, documents, statistics   43 MB   2 s
reconcile  relays 20 in postgres · 20 in clickhouse ✓ · candidates 1,185
identity   next relay id 21 · next session id 4,121,000
cursors    58 rebuilt from sessions · newest acknowledged 2027-05-16T09:11:01Z
scrub      sample of 100,000 events: id ✓ signature ✓
derived    id_index, tags: maintain rebuilds them after start (about 4 min)
✓ restored in 1 min 58 s · start the roles: docker compose up -d
Events after 2027-05-16 09:11 are fetched again from the relays; their first_seen will be the new arrival time.
```

`restore --drill <id>` restores into a temporary database on the same machine with the roles' outbound network blocked, compares the counts with the source at backup time, and drops the database. `status` and `doctor` show the date of the last successful drill. Outside a terminal the confirmation is `--confirm=<id>`.

Release: v0.3

Decides: C-CLI-6, R-02

<a id="prune"></a>
## prune

Semantics, refusal rules and the `removed` marker: [config.md#prune](config.md#prune).

```
bigbrotr prune --before YYYY-MM
bigbrotr prune --provenance --before YYYY-MM
bigbrotr prune --kind N [--to lean|meta] [--before YYYY-MM]
bigbrotr prune --author <hex|npub>
bigbrotr prune --id <hex|note|nevent>
        [--dry-run] [--confirm=<name>]       name: the month, the kind, the npub or the id
```

```
$ bigbrotr prune --kind 4 --to lean
plan     kind 4 full → lean · 12,804,117 rows in 61 partitions (2021-11 → 2027-05)
         content removed; id, author, time, tags and signature stay
frees    about 9.8 GB (estimate) · rows are marked now; space returns as maintain rewrites the partitions
check    bigbrotr.toml stores kind 4 as lean ✓
Type the kind to confirm: 4
✓ marked 12,804,117 rows · rewrite queued: 61 partitions · progress: bigbrotr status
$ bigbrotr prune --before 2025-01 --dry-run
error: bigbrotr.toml still collects this period: since = "2020-01-01" asks history for months before 2025-01.
Deleting them now would let history fetch them again. Move since forward first, then run prune:
  since = "2025-01-01"   (then: bigbrotr config check, docker compose restart collect)
Nothing was changed.
$ echo $?
2
$ bigbrotr prune --author npub1x0rq…k3q9
plan     author npub1x0rq…k3q9 · 214 events · 1,312 sightings
         ! the file has no author filter: these events can arrive again from relays
Type the npub to confirm: npub1x0rq…k3q9
✓ marked 214 events and 1,312 sightings · space returns in the background
```

Release: v0.4

Decides: C-CFG-7, R-14

<a id="rebuild"></a>
## maintain rebuild

`bigbrotr maintain rebuild <table>` rebuilds one derived table from the record: a statistics table ([statistics.md](statistics.md#v03)), `id_index`, `tags`, `by_time` or `by_author`. It runs the procedure of [statistics.md#rebuild](statistics.md#rebuild): a new epoch in the insert tokens, `TRUNCATE`, one `INSERT ... SELECT` per `created_at` month up to the last closed insert day, then the daily job continues. It runs in the foreground with a progress line per month, takes the job lock of that table, and waits for the governor between months (rebuilds stop at the history guard, [flow.md#disk](flow.md#disk)). Until it ends, reads of the table answer "rebuilding" with the age of the last good state. A record table is refused with exit 2.

```
$ bigbrotr maintain rebuild relay_day
relay_day · epoch 3 → 4 · up to insert day 2027-05-11 · 41 months
  2023-01 ✓  1.2 s
  …
  2027-05 ✓  9.8 s
relay_day rebuilt · 19,812,334 rows · 6 min 29 s · daily job continues at 2027-05-12
```

Release: v0.3

Decides: R-18

<a id="migrate"></a>
## migrate

Migrations go forward only and are numbered in both engines. Each binary knows the last migration it expects and the fingerprint of each one. Online migrations run at start; a heavy one (it rewrites data) waits for `--confirm=<migration>`. `--plan` prints what a pending migration does, its type, rows, disk needed and an estimate; `--check` exits 2 when the schema is not the one this binary knows (systemd `ExecStartPre`).

```
$ bigbrotr migrate --plan
schema  clickhouse 0008 → 0009 · postgres 0005 → 0006
  ch 0009_checks_profile   add column to checks              online  < 1 s
  pg 0006_probe_key        new table probe_key               online  < 1 s
config  new keys: none
heavy   none · docker compose up -d applies them at start
$ docker compose logs migrate --no-log-prefix
error: migration ch 0014_events_codec rewrites events: 88 partitions, 1.38 TB
       estimated 3 h 10 min · needs 1.5 TB free · free now 2.3 TB ✓
it does not run at start. Run it when you choose; the roles wait for it:
  bigbrotr migrate --confirm=0014_events_codec
$ bigbrotr status
error: schema is newer than this binary: clickhouse 0009, postgres 0006
bigbrotr 0.4.0 knows up to clickhouse 0008 and postgres 0005, and never runs on a schema it does not know.
  go forward: BIGBROTR_IMAGE=ghcr.io/bigbrotr/bigbrotr:0.5.0 in .env, then docker compose up -d
  go back:    bigbrotr restore pre-0.5.0 on empty engines
$ echo $?
2
```

Migration names and numbers in examples are made up. Upgrade procedure: [deploy.md#upgrade](deploy.md#upgrade).

Release: v0.1 (`migrate`, `--check`), v0.3 (`--plan`, `--confirm`)

Decides: C-DEP-7, C-DEP-8

<a id="short-commands"></a>
## Roles and short commands

The roles take no arguments besides the global options. Each one logs JSON lines on stderr and writes nothing on stdout. A role exits 0 after SIGTERM once its last epoch is acknowledged, 2 when `bigbrotr.toml` or the schema is not valid for it (it does not start), and 1 when an engine stays unreachable at start for 60 s (start value); Compose or systemd then restarts it.

| Command | Output | Exit codes |
|---|---|---|
| `config env [--format compose\|systemd]` | one `✓ wrote <file>` line per file it writes (`.env`, `deploy/` overlay, or the systemd `limits.conf` drop-ins) and the memory to give to engines it does not manage; example in [deploy.md#static-binary](deploy.md#static-binary) | 0; 2 with an invalid file |
| `config grants` | the SQL on stdout, to run as the engines' administrators; the content is in [deploy.md#static-binary](deploy.md#static-binary) | 0 |
| `config clickhouse` | the XML server config on stdout (storage policies `record` and `derived`, memory overlay) | 0; 2 with an invalid file |
| `completions <shell>` | the completion script for `bash`, `zsh` or `fish` on stdout | 0; 2 for another shell |
| `health <role>` | nothing when ready; one line with the reason on stderr when not. At v0.1 `health collect` reads the two engines and the newest `batch` row directly; from v0.3 it is the same check as `/readyz` ([deploy.md#monitoring](deploy.md#monitoring)) | 0 ready; 1 not ready or not reachable |
| `reconcile` | one line per step: cursors rebuilt from sessions (how many moved back), relay rows copied between the engines, relay and session sequences moved above the maximum in ClickHouse ([collect.md#start-stop-crash](collect.md#start-stop-crash)); never deletes a row | 0; 1 engine unreachable |
| `scrub [--sample N]` | computes the id and checks the signature of every stored `full` event again (of N random events with `--sample`; `lean` rows: the signature on the stored id only; `meta` rows have no signature and are skipped, [config.md#levels](config.md#levels)), one progress bar, then `checked N · bad id N · bad signature N` and the first 100 bad ids. It writes nothing. `--json` prints `bigbrotr.scrub/1` with `checked`, `bad` (the count of bad rows: `bad_id + bad_sig`), `bad_id`, `bad_sig` and `bad_ids` (the first 100). | 0 all good; 3 at least one bad row; 1 engine unreachable |
| `schema json <command>` · `schema docs` | the JSON Schema of the `--json` document of a command; the reference of the `bb.*` views from their comments (the text of `SCHEMA.md`) | 0; 2 for an unknown command |

Release: v0.1 (`health`, `scrub`, `schema`, roles), v0.2 (`reconcile`), v0.3 (`config env`, `config grants`, `config clickhouse`, `completions`)

Decides: C-CLI-7, C-CLI-16

<a id="errors"></a>
## Errors under stress

The disk reaches a threshold:

```
$ bigbrotr status
collect   paused since 09:12 · disk 19.6 % free, collection stops below 20 %
          sockets 20 open, not reading · the live gap is fetched again when collection resumes
disk      clickhouse 61 GB used · 91 GB free of 465 GB (19.6 %) · guard at 15 %
warnings  DiskLow since 2027-07-09 · HistoryCreditZero since 07:58 · bigbrotr status --why disk
$ bigbrotr status --why disk
disk      91 GB free of 465 GB (19.6 %), the volume that holds clickhouse
guards    history stops below 25 % · collection below 20 % · ClickHouse refuses inserts below 15 %
who       clickhouse 61 GB (13 %) · other files on this volume 313 GB (67 %)
growth    clickhouse +0.29 GB/day over 7 days · free space −4.1 GB/day: something else is growing
ways forward
  1 free space on this volume, or grow it. Collection resumes within 60 s; nothing to restart.
  2 move ClickHouse to another disk: docs/spec/deploy.md#move-clickhouse
  3 keep less from now on: a lower level in [collect.kinds], then restart collect; free old rows: bigbrotr prune
  4 lower disk_free_min: not below 10 %, ClickHouse needs room to merge
nothing was deleted; no acknowledged epoch was lost.
```

ClickHouse does not answer. `status` still works, because it reads the status rows in PostgreSQL ([flow.md#status](flow.md#status)); a read command fails:

```
$ bigbrotr event a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18
error: cannot reach ClickHouse at http://clickhouse:8123
connection refused, 3 tries in 6 s. PostgreSQL answers: bigbrotr status shows the roles.
ways forward:
  docker compose ps clickhouse              running? restarting?
  docker compose logs clickhouse --tail 50  the last error
  bigbrotr doctor                           engines and users
$ echo $?
1
$ bigbrotr event a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18 --json
{"format":"bigbrotr.problem/1","type":"/docs/problems#store-unavailable","title":"ClickHouse does not answer","status":503,
 "detail":"connection refused, 3 tries in 6 s","engine":"clickhouse",
 "fix":["docker compose ps clickhouse","docker compose logs clickhouse --tail 50","bigbrotr doctor"]}
```

Meanwhile collect stops acknowledging, pauses reading its sockets (TCP slows the relays down), and resumes when ClickHouse answers; no acknowledged epoch is lost ([flow.md](flow.md)).

The exact texts of TOML syntax errors come from the `toml` crate, and those of usage errors from `clap`; the examples in this file fix the content of each message, not its wording. The speeds and durations in the import, export, backup and restore examples are examples; the load test (v0.2) and the restore drill (v0.3) give the measured values for the documentation.

Release: v0.3

Decides: C-CLI-18
