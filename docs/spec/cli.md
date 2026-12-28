<a id="cli"></a>
# Command line

One binary, `bigbrotr`, does two jobs. The roles (`collect`, `census`, `serve`, `maintain`) run for a long time, one per Compose service. Every other command is an operator command: it starts, does one thing, prints a result and exits with a code. In an install folder they run by the wrapper `./bigbrotr`, which `config env` generates ([deploy.md#wrapper](deploy.md#wrapper)): a command that only reads runs in the service `reader`, which stays up and has the secrets of a reader alone, so its answer comes at once; every other command starts a container of the service `cli`. The wrapper works from any folder and through a link, and prints only what the command prints.

```
$ ./bigbrotr --version
bigbrotr 0.5.0 · schema ch 0014 pg 0009 · x86_64-linux-musl
```

The line has the version, the schema to which `migrate` of this binary brings ClickHouse and PostgreSQL, and the target of the build. It asks no engine, so it answers with all of them stopped; with no address of an engine (the static binary outside an installation) it leaves the schema out. A build that is not a release has its commit in the version, `0.5.0+a41c9e2`, as relays see it ([collect.md#user-agent](collect.md#user-agent)). Test: `version::long_form`.

A command that only reads runs in the service `reader`, which stays up and holds the passwords of the two read-only users alone; every other one runs in a container of its own of the service `cli` ([deploy.md#wrapper](deploy.md#wrapper)). The `cli` service has the same image and secrets as the roles and the whole `bigbrotr.toml`, no restart and no dependencies, so it works with the roles stopped (a restore needs that), and the CLI version always matches the schema. It mounts the install folder read-write, because `config env`, `upgrade`, `init --secrets`, the `key` commands and `restore` write files there; each role mounts only its own file of `deploy/roles/`, read-only, which `config env` writes from `bigbrotr.toml` ([config.md#reload](config.md#reload)). Every operator flow exists as a command with `--json` before a web page shows it ([web.md](web.md)).

Terminal output in this file is plain text: it fixes the content of each command. The look of a command that is built is in its [reference screens](#reference-screens). Numbers in examples are made up but agree with each other and with [deploy.md#sizing](deploy.md#sizing).

<a id="rules"></a>
## Rules

- Data on stdout, logs on stderr. Every command works in a pipe.
- Text for people on a terminal; with `--json`, one JSON document. The text of a command is a rendering of its JSON document and nothing more: every fact a person sees is a field a script can read. A test renders the text of each command from its JSON document and compares.
- A command that reads a resource prints the same JSON document as the HTTP API for that resource ([api.md#documents](api.md#documents)).
- One exit code per outcome, the same in every command ([Exit codes](#exit-codes)).
- No questions outside a terminal. Each question has a flag. An action that deletes data, changes what is collected or makes a new identity key asks for the object name on a terminal and `--confirm=<name>` in a script. `key import identity <file>` asks nothing: the file that the operator names is the choice, and the old key file stays ([key](#key)).
- Each error says what happened with the numbers, the commands to go on, and the state the system stays in. A way forward is a whole command that a person can copy (`bigbrotr relay block wss://nos.lol --confirm=nos.lol`), never a part of one.
- A text for people names a page of the documentation site by its full URL with the version (`https://bigbrotr.com/docs/0.3/backup`), never a file of the repository: an operator has an install folder and a browser. The test `texts::no_repository_path` reads the source of every text of the binary and fails on a file of the repository, and `texts::docs_urls_of_the_closed_list` keeps the addresses to one list of pages. A release and any other build print the same texts: a command that comes later `does not run yet` (`texts::no_build_phase_text`).
- One name for one thing. A flag has one spelling in every command (`--kinds`, `--since`, `--until`, `--month`, `--dry-run`, `--sort`, `--limit`, `--cursor`, `--all`), an action has one command, and no name has a second, hidden one ([README.md#no-trail](README.md#no-trail)); the suggestion of the parser covers a slip.
- `--dry-run` prints the plan that the confirmation prints, writes nothing and exits 0. The commands of the tree that take it: `prune`, `restore`, `upgrade`, `migrate`, `relay block`, `relay sync`, and from their stage `export`, `refetch`, `relay discover`, `rebuild --drop-removed` and `sql`. No other command has the flag.
- A path argument names a file that the `cli` service sees: the install folder, the backup target, and any folder that the operator mounts into the service ([deploy.md#compose-override](deploy.md#compose-override)). When a path is not found there, the error adds one line: `this command runs in a container that sees only the install folder: copy the file into it, or give it on standard input (-)` (the last part only where the command reads `-`); for a folder (`upgrade --from`) the line ends with `copy the folder into it`. Outside the service (a static binary, a CI runner) every path is in sight, so the line is left out. A command that reads one file takes `-` for standard input (`relay add --file -`, `key import identity -`); `config check` takes a path only, because it compares the files beside it too. `import` and `export` move whole folders, so they check the place of a path too ([import](#import)); `import` takes no `-`: a run that stopped goes on from its checkpoint, so it needs the file.
- <a id="file-with-an-error"></a>An error in `bigbrotr.toml` stops no read. A command that only reads the databases (`query`, `stats`, `author`, `event`, `coverage`, `rank`, `meta`, `relay list`, `relay show`) needs their addresses, and of the file only what the record holds: the kinds and the relays. So it answers with the exit code that it has without the error. It goes by the keys of the file when each of them can be read, as with a `memory` below the need, else by the copy that the last `config env` wrote, on which the installation runs, else by the defaults; one warning in its log names the error and which of the three it was. A command that writes, or whose answer is the file itself (`kinds`, `config`), exits 2. Test: `file_errors::no_read_stops_at_the_file`.
- No command writes `bigbrotr.toml`. Only `init` creates it, and `init` never overwrites a file. `restore` writes `bigbrotr.toml.restored` beside it.
- English only, Simple Technical English.

Release: v0.1

<a id="grammar"></a>
## Grammar

Roles and checks are verbs (`bigbrotr collect`, `bigbrotr status`, `bigbrotr doctor`, `bigbrotr upgrade`). Objects take noun-verb (`bigbrotr relay add`, `bigbrotr backup run`, `bigbrotr key new`). The read commands are nouns, in the singular, with the names of the HTTP resources (`bigbrotr event ID`, `bigbrotr author NPUB`, `bigbrotr stats replication`). The help text comes from the code (clap doc comments), so it cannot differ from the binary; the command reference on the documentation site is generated from it.

Time arguments (`--since`, `--until`, `--month`, `--before`) take a day `YYYY-MM-DD` or a month `YYYY-MM` (UTC; a month means its first day for `--since` and its end for `--until`; both ends of a range are included, and `--month M` equals `--since M --until M`). `--since` also takes `all`, `none` (for `init`), or a duration back from now, as `24h` or `180d`. A duration has a short and a long form, `180d` and `"180 days"`, and both are read on the command line and in the configuration file ([config.md#time-window](config.md#time-window)); `init` writes the long form. `init` writes a month as its first day: `--since 2025-01` becomes `since = "2025-01-01"`. `--since`, `--until`, `--at`, `--arrived-since` and `--arrived-until` of the read commands, those of `export`, and `--since` of `refetch` and `relay discover` take a time value (`api.md#time-values`): Unix seconds, a day, a month, an RFC 3339 instant with `Z`, a span back from now, or `now`. `--since` and `--until` of `stats` and `coverage` take a day or a month; `--month` and `prune --before` take a month only. One parser, `core::time`, reads them for the CLI and for a filter.

Event references (`event`, the `#e` and `#a` values of `query`) take hex, `note1…`, `nevent1…`, `naddr1…` and the coordinate form `kind:pubkey:d`. Author references take hex, `npub1…` and `nprofile1…`. A relay reference (`<relay>` in the command tree and every `--relay`: each command that looks a relay up) takes the forms of [api.md#relay-references](api.md#relay-references), or the relay number that logs and notifications print (`17`); the answer prints the canonical URL and the number. `relays` of the file and an answer of `init` take the same forms, without the number. `relay add` and `relay normalize` take no number: they are the commands that judge a URL. A word of at most 32 letters, digits and hyphens, with no dot, is no host but a part of one: `relay show damus` exits 2 with `no relay has the name damus` and at most three known relays whose host has it, each as a whole command, the active ones first; none has a secret path. A registry that cannot be read, or gives no answer in 3 s (start value), has the same exit and the words that nobody could look, not that there is none. A URL with no verb (`bigbrotr relay wss://nos.lol`) is refused with the command that shows it. Tests: `errors::near_names`, `cli::a_name_that_nobody_could_look_up`. A reference that names nothing is refused with what an id is and how long the text was (`an id has 64 hex characters, and this has 3`), never with the text, which can be a secret key.

One command form. Every command that a surface prints (a hint of the CLI, a `fix` of a document, the command of a `cite`, a page) and every command that this specification names in a sentence is written `bigbrotr <command>`: the name of the static binary and of the wrapper alike. In the install folder a person types `./bigbrotr`, the wrapper ([deploy.md#wrapper](deploy.md#wrapper)). It tells the program the name that the person typed, and each text for people prints its commands with that name, so a command runs as it is printed: `./bigbrotr` in the folder, `bigbrotr` where a link in the `PATH` names the wrapper, the whole path from another folder. A JSON document, a log and a page have `bigbrotr`, because they are read elsewhere. What a stranger wrote (a content, the name of a relay) stays as it is. Tests: `caller::a_command_has_the_name_that_was_typed`, `cli::reads_at_once` (its case `printed_commands_run_as_printed`). A shell example of this specification often types `$ bigbrotr …` for short: in the install folder that stands for `./bigbrotr …`, which an example with a path in its prompt types in full (`/srv/bigbrotr $ ./bigbrotr import …`). Two texts print the literal `./bigbrotr`, because a person pastes them in the install folder before anything else: the `next:` block of `init` and the `README` that `init` writes. `init` also prints the one line that makes `bigbrotr` a command of every folder (a link to the wrapper in `/usr/local/bin`). The static binary runs only the commands of [deploy.md#static-binary](deploy.md#static-binary).

Release: v0.1; `naddr` and coordinates v0.3

<a id="command-tree"></a>
## Command tree

Each release adds the commands its need asks for: v0.3 keep (install, collect from every relay of the registry, keep the data), v0.4 read, v0.5 observatory, v0.6 surfaces.

| Command | What it does | From |
|---|---|---|
| **Roles** | | |
| `collect` | connect to relays, admit events, write the record | v0.1 |
| `census` | the relay registry: the `open` and `read` check, health and the life cycle (v0.3); discovery, every check, NIP-66 publication (v0.5) | v0.3 |
| `maintain` | compaction, backups and the daily backup verify step, the alert rules and notifications, scrub, locator rebuilds (v0.3); statistics jobs and `keep` (v0.4) | v0.3 |
| `serve` | HTTP API and web interface (v0.6); archive relay (v0.9) | v0.6 |
| `migrate [--dry-run] [--confirm=<migration>] [--no-backup]` | apply pending schema migrations, then exit; `--dry-run` prints the plan and applies nothing | v0.1 |
| **Set up** | | |
| `init [--yes] [--force] [--secrets] [--backup <url>] [--restore <url>] [answer flags]` | four questions, then write `compose.yaml`, `bigbrotr.toml`, `.env`, `secrets/`, `deploy/`, the data folder, `bigbrotr` and `README`; with `--restore` no question, and a folder for a backup ([init](#init)) | v0.3 |
| `config check [FILE] [--kinds <list>] [--strict]` | validate the file and print each value, its origin and its effects ([config.md#config-check](config.md#config-check)) | v0.1 |
| `config env` | write `deploy/` and the marked block of `.env` from `bigbrotr.toml`, your lines of `.env` and the secret files present; create the bind folders. After it, `docker compose up -d` restarts exactly the roles whose keys changed ([config.md#reload](config.md#reload)) | v0.3 |
| `upgrade [<version> \| --from <dir>] [--dry-run] [--confirm=<version>]` | with no argument, print this release, the next one and the newest; with one, fetch and check that release's `compose.yaml`, or read a candidate build's from a folder, and take the pre-upgrade backup ([upgrade](#upgrade)) | v0.3 |
| `key show` · `key new identity\|probe\|nip85` · `key import identity <file\|->` | the installation's keys, and what uses each ([key](#key)) | v0.3; `key new probe` v0.5; `key new nip85` v0.10 |
| `open [--token <name>]` | print the login link of the web interface, for the `ops` token or the named one | v0.6 |
| `token new <name> [--ops] [--rows-per-minute N]` · `token list` · `token remove <name>` | make, list and remove the tokens of the web interface and the API ([Roles and short commands](#short-commands)) | v0.6 |
| `notify test` | send a test alert to `notify_url` and a test request to `heartbeat_url`, and print the answer of each ([deploy.md#monitoring](deploy.md#monitoring)) | v0.3 |
| `completions <shell>` | print shell completions (bash, zsh, fish) | v0.3 |
| **Health** | | |
| `status [<part>] [--watch]` | the verdict and what each role does now; with a part, the detail of that part: `collect` (each stage of the flow), `history` (why history is slow or stopped), `relays`, `census`, `disk`, `backup` ([status](#status)) | v0.2 (`collect`, `history`, `disk`); v0.3 (the first screen, `relays`, `census`, `backup`) |
| `doctor [--full] [--strict] [--probe] [--report]` | full check: engines, schema, configuration, folders, invariants, detached parts, disk, census, backup; `--probe` measures the disk and the processor of the host too; `--report` prints one document for a bug report ([doctor](#doctor)) | v0.1; `--probe` v0.3; `--report` v0.7 |
| `health [<role>]` | exit 0 when the role is ready: the Compose healthcheck; with no role, exit 0 while the verdict is `ok` or `warn`: the one call of a script | v0.1; with no role v0.3 |
| `wait` | stay up and do nothing until SIGTERM: Compose runs it in the service `reader` ([deploy.md#reader-service](deploy.md#reader-service)) | v0.3 |
| `meta` | what this installation is and has: its name, its version, its access mode, the span of its record ([api.md#res-meta](api.md#res-meta)) | v0.6 |
| **Relays** | | |
| `relay list` | relays in the registry (`--scope collected\|known`, `--state active\|dormant\|alias\|blocked`, `--health up\|down\|unknown`, `--socket probe\|connected\|backoff\|refused\|spent\|revisit`, `--network`, `--nip`, `--software`, `--requires`, `--writes`, `--q`, `--country`, `--sort events_30d\|relay\|open_p50_ms\|last_check_ms\|unexplained_share\|reachable_share`, `--limit`, `--cursor`, `--all`, `--candidates`, `--count-by state\|health\|network\|country`, `--format csv`) | v0.3; `--q` and `--format csv` v0.4; `--sort unexplained_share` and `--country` v0.5; `--count-by` v0.6; `--sort reachable_share` v0.10 |
| `relay show <relay> [--sessions] [--checks [--type T] [--since D] [--until D]] [--nip11]` | one relay: the fields of `bigbrotr.relay/1`; `--sessions` lists its sessions, `--checks` its checks, `--nip11` the versions of its NIP-11 document | v0.3; `--nip11` v0.6 |
| `relay alias <url> --of <url>` · `relay alias <url> --none` | make an address an alias of a relay, or a relay of its own again (a new relay map version) | v0.4 |
| `relay add <url>… [--file F\|-]` | add URLs as candidates and run their first validation attempt now | v0.3 |
| `relay block <relay> [--dry-run]` · `relay unblock <relay>` | stop collecting and checking a relay (past rows stay); unblock gives it the state back that it had, and it is asked again at once | v0.3 |
| `relay normalize <url>…` | print the canonical form of URLs under URL rules v1; writes nothing | v0.3 |
| `relay sync <relay> --month <YYYY-MM> \| --since D --until D [--dry-run]` | queue one history window of one relay as a `job` row that collect runs; `--dry-run` prints the plan and writes nothing ([collect.md#relay-sync](collect.md#relay-sync)) | v0.3 |
| `relay check <relay>` | test one relay now: every check of the census ([census.md#checks](census.md#checks)), then its class (`nip77`, `paged`, `live`, [collect.md#class](collect.md#class)) | v0.2 (the class); v0.5 (the checks) |
| `relay discover [--dry-run] [--since D]` | run one discovery pass now | v0.5 |
| **Read** (ClickHouse user `reader`) | | |
| `event <ref> [--at T] [--raw] [--scan --since D]` · `event <ref> --relays [--presence <list>] [--relay <relay>]` | one event with its provenance and presence; its relays, one row each ([event](#event)) | v0.3; `--relays` v0.4 |
| `sql [QUERY] [--out FILE] [--dry-run]` | run SQL (`--dry-run`: print the estimate and run nothing), or open the ClickHouse client, as `reader` ([sql](#sql)) | v0.3; `--dry-run` v0.4 |
| `author <hex\|npub\|nprofile>` | an author's summary ([author, coverage, query](#author-coverage-query)) | v0.4 |
| `kinds [--kinds <list>] [--family <list>]` | the kind registry: name, NIP, family, class and the storage level here ([api.md#res-kinds](api.md#res-kinds)) | v0.4 |
| `coverage [--by relay\|month] [--relay <url>] [--since] [--until] [--month]` | what was collected per relay and month, and what is unknown | v0.4 |
| `query ['<NIP-01 filter>'] [filter flags] [--sort created_at\|arrived_ms] [--limit] [--cursor] [--all] [--count [--by day\|month\|kind]] [--with relays]` | run a filter through the query core, as the API does: one JSON filter as the argument, or the flags of the GET parameters (`--ids`, `--coordinates`, `--authors`, `--kinds`, `--tag <letter>=<value>`, `--since`, `--until`, `--month`, `--relay`, `--arrived-since`, `--arrived-until`), never both; `--with relays` adds the column `RELAYS` | v0.4 |
| `stats events\|replication\|authors\|delay\|deletions\|overlap` · `stats relay <url>` (`--since`, `--until`, `--month`, `--kinds`, `--period`, `--count-by`, `--as-of`, `--limit`, `--cursor`, `--compare previous\|year`, `--format csv`) · `stats` · `stats summary` | the statistics, by the question; with no question the index of the questions; `summary` the headline numbers over time ([stats](#stats)) | v0.4; `stats delay` v0.5 |
| `stats arrival-spread\|spot-checks\|deletion-compliance\|no-holder-left\|selective-absence` | the analytics questions ([stats](#stats)) | v0.8 |
| `stats relay-census\|one-group` | the relays per day by one fact, the events of one group of relays ([stats](#stats)) | v0.5 |
| `stats relay-reach\|zaps` | relay reach, zap receipt amounts ([stats](#stats)) | v0.10 |
| `rank [<pubkey>] [--min-rank N]` · `rank --from <key>` | the newest converged ranking run and its keys; the ranking from one key ([rank](#rank)) | v0.10 |
| **Data in and out** | | |
| `import <path> [--source <name>] [--again]` | import a folder written by `export`, or a JSONL file of signed events with `--source` ([import](#import)) | v0.4 |
| `export --out <dir> [--kinds] [--since] [--until] [--month] [--relay] [--format parquet\|jsonl] [--after <manifest>] [--graph] [--public] [--dry-run]` | write Parquet or JSONL into a folder with a manifest ([export](#export)) | v0.4 |
| **Maintenance** | | |
| `backup run [--tag T] [--take-over]` · `backup list [--from URL]` · `backup verify [<id>] [--all]` | backup to `BIGBROTR_BACKUP_URL`; list the backups at a target; prove one ([backup and restore](#backup)) | v0.3 |
| `restore <id> [--from URL] [--dry-run]` | restore into empty engines | v0.3 |
| `prune --before YYYY-MM` | remove whole months of the record ([prune](#prune)) | v0.3 |
| `prune --import <N>` | remove every row of one import | v0.4 |
| `prune --provenance` · `--kinds` · `--marked` · `--author` · `--id` | the other prune forms | v0.5 |
| `refetch --kinds <list> [--since D]` · `--cancel` | fetch richer bodies after a level raise ([refetch](#refetch)) | v0.5 |
| `reconcile` | move the cursors back to W, and the identity sequences above the record | v0.2 |
| `scrub [--sample N]` | compute ids and verify signatures of stored events again | v0.1 |
| `rebuild <table> [--drop-removed [--confirm=<table>] [--dry-run]]` | rebuild one derived table from the record now ([rebuild](#rebuild)) | v0.3 |
| `schema json [<document>]` · `schema metrics` · `schema docs` · `schema config` · `schema alerts` · `schema openapi` · `schema changes <older> <newer>` | print the JSON Schema of a document, or the name of every document; the metrics reference ([code.md#metrics](code.md#metrics)); the reference of the `bb.*` views; every key of the configuration; every alert rule; the OpenAPI document that `/openapi.json` serves ([api.md#openapi](api.md#openapi)); what changed between two such documents ([api.md#versioning](api.md#versioning)) | v0.1; `schema config`, `schema alerts` v0.3; `schema openapi` v0.6; `schema changes` v0.10 |

Global options: `-c, --config <FILE>` (env `BIGBROTR_CONFIG`, default `/etc/bigbrotr/bigbrotr.toml`), `--json`, `-q, --quiet`, `-v, --verbose` (repeatable; `-vv` adds each read of ClickHouse), `--color auto|always|never` (`NO_COLOR` is respected), `-h`, `--help`, `-V, --version`. No other option is global. Every command that prints a list takes `--limit`, `--cursor` and `--all`: `--all` prints every row as text and, with `--json`, one page document per line. The help of a command lists its own options first, then the global ones under the heading `Global options`, then one to three examples under `Examples` (`init` has one for each goal of [product.md#users](product.md#users)); the test `help::examples_parse` runs each example through the parser. No line of a help is longer than 80 columns.

The roles and the commands without a section of their own (`config env`, `open`, `notify test`, `completions`, `health`, `reconcile`, `scrub`, `schema`) are in [Roles and short commands](#short-commands). The roles also serve `/healthz`, `/readyz` and `/metrics` ([deploy.md#monitoring](deploy.md#monitoring)).

There is no `seal` command: a month is never closed for correctness, and `maintain` compacts by harm ([data.md#compaction](data.md#compaction)). There is no `alerts` command: `status` lists the alerts firing now with their fix and the alerts that ended in the last 24 hours, and maintain logs one line per change. A role is never a group of commands: the detail of a role is a part of `status` (`status collect`, `status census`), discovery is `relay discover`, and `rebuild` is a command of its own. A role that is started on a terminal first prints `this runs the <role> role until Ctrl-C; in an installation Compose runs it`, so `bigbrotr maintain` typed to see its commands surprises nobody. There are no commands for engines the user runs outside Compose (a later row, [deploy.md#static-binary](deploy.md#static-binary)).

Screens: [help/bigbrotr.txt](../../crates/bigbrotr/screens/help/bigbrotr.txt), [help/relay.txt](../../crates/bigbrotr/screens/help/relay.txt), [help/relay-list.txt](../../crates/bigbrotr/screens/help/relay-list.txt), [help/status.txt](../../crates/bigbrotr/screens/help/status.txt).

The first help has the commands in the groups `Start`, `Configure`, `Relays`, `Read`, `Data in and out`, `Care`, `Reference` and `Roles`, then the global options, the exit codes and the page of the documentation of this version. The line of a group of commands is the names of the commands in it. `status` is about now, `doctor` about the record and `config check` about the file, and the line of each says so. The first help does not have `health` and `wait`, which Docker runs, nor `migrate`, `rebuild`, `reconcile`, `refetch`, `relay check` and `relay sync`, which another text names when one is the way forward; each has its own `--help`.

Release: per row

<a id="exit-codes"></a>
## Exit codes

| Code | Meaning | Examples |
|---|---|---|
| 0 | done, possibly with warnings; or nothing to tell yet, and the text says when | `doctor` with a warning; `status` with active warnings; a role stopped with SIGTERM after its last epoch |
| 1 | environment error during the run: a retry later can succeed | ClickHouse or PostgreSQL unreachable; not enough disk for an import; id index being rebuilt; no network; `migrate` waited 300 s for the schema lock |
| 2 | usage or configuration: a retry without a change fails again | unknown option; invalid `bigbrotr.toml`; `--confirm` missing outside a terminal; schema newer than the binary; `init` without a terminal and without `--yes`; `query` over budget (`query-too-broad`); `prune` refused because the file still collects the data; `upgrade` that skips a release; `migrate` without the pre-upgrade backup; a backup target on the data file system, or of another installation; a `restore` of a backup whose registry is damaged |
| 3 | the check completed and found a problem | `doctor` with an invariant above 0 or a broken detached part (also the alert `RecordPartBroken`); `scrub` with wrong rows; `scrub` or `reconcile` on a schema older than the binary; `backup verify` with a proof that failed, or that the target did not take; `restore` with a damaged month, and its plan; `upgrade` with a checksum that does not match; `relay add` with a rejected row; `import` with wrong rows, or with no row of a table; `config check --strict` or `doctor --strict` with a warning |
| 4 | not found | `event`, `author`, `relay show`, `relay alias`, `restore` and `backup verify` with an id, a tag or a URL that names no backup; `stats` with a word that is no question of the release |
| 130 | interrupted with Ctrl-C | the command says what it already wrote |

"Not found" (4) and "cannot answer" (1) are different: with an incomplete id index a command never says "not found".

Release: v0.1 (0 to 3), v0.3 (4)

<a id="output"></a>
## Output conventions

| Situation | stdout | stderr | Colors and symbols |
|---|---|---|---|
| Terminal | text for people: aligned tables, thousands separators, units | compact text logs: a command from `warn` (`-v` for info), a role from `info` (`-v` for debug) | yes, unless `NO_COLOR` or `--color never` |
| Pipe or file, without `--json` | plain text: tab-separated, no header, bare numbers | JSON log lines | no; symbols become words (`ok`, `error:`, `warning:`) |
| `--json` | one JSON document; a list is one page document (`--all`: one page per line) | as above | never |
| `-q` | only the result (`relay list`: the URLs; `status`: the verdict line; `doctor`: the answer and the findings; `token new`: the secret) | errors only | as the base case |
| Roles | nothing | JSON log lines; on a terminal, compact text as above | no |

One command has an exception to the row of the pipe: `migrate` prints the same lines as on a terminal, with the words of its marks and bare counts, because its plan is a text to keep in a file and to read ([migrate](#migrate)).

By default a command prints what it understood, the plan with sizes, one line per phase, one result line and the next command. A command that runs for minutes or hours in the foreground (`import`, `export`, `restore`, `backup verify`, `scrub`, `rebuild`, `doctor --full`) says in its plan whether a person may stop it, on the line `stop`, the last one before the first line of progress: `safe: it writes nothing`, or `do not stop: a restore starts again at zero: run it in tmux`. The key `stop` of its document says the same: `state`, `safe` or `not_safe`, and `detail`, the sentence. Ctrl-C ends such a command with exit 130 and the text of what it wrote. So a lost SSH session is no guess. `-q` prints the result only; `-v` adds detail, and what an answer cost: the rows that ClickHouse read for it and its time. `-vv` adds each statement that a read sent to ClickHouse, with its own rows and time: the names of its parameters and not their values. They are lines of the log on stderr, so a result in a pipe stays as it is.

**Every page of a list.** With `--all` a command reads its list page after page, `--limit` items each (default 100), until `next` is `null`, and prints each page as it reads it, so the memory holds one page: on a terminal one table with one header, and the footer after the last page; in a pipe the rows; with `--json` one page document per line, each with its own `next` (`bigbrotr relay list --json --all | jq -c '.items[]'`). `--all` and `--cursor` exclude each other. A row that enters while the command runs is in the list when its place is after the last page read; a row whose place does not change is there once. A page that fails ends the command with its error, after the pages before it.

<a id="empty"></a>**A list with nothing in it says so.** Where a list prints no text, one line on stderr names what there is none of (`no relay matches`, `no event matches`), so a person can tell "none" from a fault: stdout stays empty for a script, `--json` has its document, `-q` prints nothing, and the exit code is 0. Test: `read::an_empty_list_says_so`.

<a id="first-screen"></a>**The first screen.** What a command prints on a terminal before a person adds a flag follows six rules:

1. **At most 80 columns** on a terminal of 80 columns. A wider terminal gets more columns of a table, never longer lines. The width is `COLUMNS` when it is a number, else the size of the terminal, else 80; a narrower terminal gets the lines of 80. The long column of a table (a URL, a reason) is cut where the line would pass the width, and a sentence of a row stands under it. A fact that is longer than its line breaks between its words, a long value (a URL) is cut at its end with `…`, and a list prints its count and its first three items (`200 relays: wss://nos.lol, wss://relay.ditto.pub, wss://relay.dreamith.to … 197 more`); `--json` and a pipe are never cut.
2. **A mark has two places, and no other.** First on its line, after the label, when it is the state or the result of the whole line (`✓ engines …`, `collect   ● running`, `✗ cursors beyond acknowledged: …`). Last on its line, when it flags one value of that line: `!` and `✗` for a value past its threshold (`backup    s3 · last ok 31 h ago !`), `✓` for one fact that the line proves (`release   0.4.0 → 0.5.0 · the next release ✓`). A mark never stands in the middle of a line: a line with two facts to mark is two lines.
3. **A state has its mark.** A role, a relay and a check print the state mark before the state word.
4. **A way forward has its own line**, under what it mends, as a whole command that is never cut (a longer one goes on in the next line; the cursor of a next page is one word to copy, so its line is never broken): after `fix:` a command or a step that changes something, after `more:` one that only reads (`core::service::way`), at column 4 under `ways forward` in an error. A command stands once on a screen, under the first thing that it mends: with nothing to mend, the sentence says so, and what the program does by itself. Tests: `render::a_fix_changes_something`, `render::a_problem_is_named_once`.
5. **A screen of details starts with its answer**: the line `verdict` with its fix while the verdict of the installation is not `ok`; then what holds now of the part in plain sentences, and what to do, a command or a decision in the sentence. `Nothing to do.` stands only beside the verdict `ok`: a part does not see the faults of the others ([what judges what](#judges)). The facts stand under it. The inner numbers (parts, merges, addresses, hashes, the limits of the engines) and the words of the program for its own parts (credit, governor, permits, dedupe, chain, epoch, cold, wanted, bucket, canary), and the rows that hold them, stand only under `-v`; a count that is under `-v` alone changes no answer. An alert that the numbers of a part do not say is said first ([flow.md#alerts](flow.md#alerts)), so no part is calm beside it. In a pipe the answer is the field after `answer`; `-q` prints it alone. The screens: each part of [status](#status), [relay show](#relay), [doctor](#doctor) and [config check](config.md#config-check).
6. **A row says something.** A row whose every fact is none, zero or absent stands only under `-v`. Test: `render::no_empty_row`.

A size of the configuration prints as its shortest exact text with at most one decimal (`6GB`, `512KiB`, `1.5TB` for `"1500GB"` in the file), but in `config check` as the file writes it; an estimate has two digits (`about 2.2 TB`).

<a id="judges"></a>**What judges what.** There is one verdict of the installation, made by one function (`query::status`, [flow.md#alerts](flow.md#alerts)), and no other surface makes its own:

| Command | It judges | It does not say |
|---|---|---|
| `health <role>` | one process: it runs and both engines answered its last look ([deploy.md#ready](deploy.md#ready)), for Compose | whether the installation works |
| `config check` | a file: valid or not, and what it will do | what runs now |
| `status` with its parts, `/v1/status`, the page of the status, `health`, the alerts and the heartbeat | the installation: the verdict, its cause and its repair, from the rows of the roles | whether the stored record is whole |
| `doctor` | the record: engines, schema, files, invariants | why an installation does not work; it prints the verdict of `status` first, and its own checks under it |

**One cause, on every screen.** While the verdict is not `ok`, each part of `status` and `doctor` print the same first line and the same repair, and each JSON document has it under `verdict`. A number that was not measured is "not measured" or `—`, never 0 and never a good value.

<a id="repairs"></a>**A printed repair repairs that fault and touches nothing else.** The repair of a service has these commands, made in one place (`core::service`) from a closed list of the services of `compose.yaml`; a word that a row or a relay wrote never stands in one, so each is safe to paste.

| Command | What it does |
|---|---|
| `docker compose up -d --no-recreate <service>` | starts the service when it does not run, with the services that it needs. A container that is there keeps its id: a change of the configuration that waits is not applied by it, and an engine never starts again under a role |
| `docker compose up -d` | the one repair that can make a container again: when no role runs, and when census, maintain and serve have stopped while collect runs, which Compose stops before it makes an engine again ([from 2.29.4](deploy.md#compose-versions)). It starts every service, `reader` too, of which no row tells, and ends the change that [an `up` that was cut short](deploy.md#cut-short) left half done. `--no-recreate` could start the containers of the release before there |
| `docker compose ps -a <service>` | shows the container, a stopped one too |
| `docker compose logs <service> --tail 50` | its last lines; the engines write their warnings and errors there too |

One command applies a change of the files: `bigbrotr config env && docker compose up -d` ([config.md#reload](config.md#reload)). A command never names itself as the way forward. Tests: `fixes::each_printed_repair_repairs`, `screens::no_calm_beside_an_alert`.

<a id="reference-screens"></a>**The reference screens are the look.** Each file `crates/bigbrotr/screens/<command>/<case>.txt` is what a command prints from a fixed document on a terminal of 80 columns, below the line of the command; `<case>.120.txt` is the text at 120 columns, where it is another one. The cases are the ordinary screen, the first hour, a bad moment, the largest values and, where it has more, `-v`. A section of the specification names the screens of its command and holds no copy of one; the text of a command that is not built stays in its section until its issue builds it, and so do a text with an exit code or `--json`.

One command writes every screen again, and nobody edits a file by hand:

```
BIGBROTR_SCREENS=write cargo nextest run --workspace --locked -E 'test(screens_are_the_files)'
```

Without the variable the same test compares: a changed word fails it, and it prints the old text, the new text and this command. A pull request shows the change of each screen, and its review judges the look there. What a look cannot say holds for every screen by a test (`render::screens`): no line is wider than its terminal, also in ASCII (`first_screen_fits`); a mark is first or last on its line (`a_mark_is_first_or_last`); a colour is on a mark or on the `error:` or `warning:` that starts a finding, and a pipe has none (`colour_is_on_the_mark_of_a_terminal`); each value of a document changes the text, or a list in the test says why it does not (`no_value_is_lost`); a screen of details starts with its answer (`a_detail_screen_starts_with_its_answer`), and a word of the program for a part of it stands only under `-v` (`builder_words_are_under_v`); and a hostile string in any field stays inert (`hostile_documents_render_inert`, [security.md#output](security.md#output)).

Marks: thirteen, one meaning each, the same set in the design (`design/study/SPEC.md`, section 9), in this specification and in the binary. Four state marks, before a state word: `●` full (served, up, ok, running, idle), `◐` half (up with failed checks, warn, interrupted, announced), `○` ring (down, fail, absent, not found, not running, paused, stopped, stale), `◌` dotted (unknown). Three message marks: `✓` done or passed; `!` goes on, with something to know; `✗` refused or failed, always followed by a sentence. And `·` separator; `→` from … to; `…` shortened; `—` no value; `█` and `▁` the filled and the empty cell of a progress bar. In a pipe a message mark is its word (`ok`, `warning:`, `error:`), `→` is `->`, `—` stays, `·` is a tab, and a state mark and a bar are left out, because the state word and the percent stand beside them. In ASCII the marks are `*`, `~`, `o`, `?`, `+`, `!`, `x`, `|`, `->`, `...`, `-`, `#` and `.`, each as wide as its mark but `->` and `...`. Color goes on the mark, and on the `error:` or `warning:` that starts a finding, never on the sentence; only bold, dim, green, red and yellow, never a background. ASCII when the encoding is not UTF-8 or with `TERM=dumb`: the `cli` service gets `NO_COLOR`, `TERM`, `LANG`, `LC_ALL`, `LC_CTYPE` and `COLUMNS` from the terminal of the person ([deploy.md#compose-yaml](deploy.md#compose-yaml)), so no flag sets the form. Text that comes from relays or authors is printed with control characters and bidirectional controls as visible escapes ([security.md#output](security.md#output)).

| Value | For people | In JSON |
|---|---|---|
| Counts | exact with separators in results (167,425,709); rounded in text with `k`, `M`, then "billion" (about 21 M events, 1.71 billion events); `G` only with bytes | integers |
| Sizes | GB = 10^9, GiB = 2^30, as in the configuration file | whole bytes (`_bytes`) |
| Ratios | percent with one decimal (19.6 %) | 0 to 1 (`*_share`): one suffix on every document but `bigbrotr.doctor/1`, settled at v0.1 |
| Times | always UTC, always written with "UTC" or "Z" | `created_at` and `t_*` in seconds; an instant of this installation in whole milliseconds (`*_ms`); a day or a month as text; no RFC 3339 text in a document but `bigbrotr.doctor/1`, settled at v0.1 |
| Durations | 2 h 21 min, 41 s, 1.8 s | seconds (`_s`) |
| Ids | event ids in hex, authors as npub with the hex once in the author header; full ids in the view of one object, shortened (`5d1e40aa…a77c`) only in narrow columns | lowercase hex |
| Not measured | `—` or a sentence ("7-day figure after 7 days") | `null`, never 0 and never a missing key |

Progress: one bar per phase, of two lines: the bar with the count, then the share, the measured speed and the elapsed time. Time left appears only after 5 minutes of stable speed and is written "about". A finished phase stays on one line with its measured time. Outside a terminal: one JSON log line every 10 s.

```
relays      ████████████████  19,286 rows in 3 s
events      ███████▁▁▁▁▁▁▁▁▁  71,204,118 of 167,425,709 events
            42 % · 3,912 events/s · about 6 h 50 min left
```

```
{"ts":"2027-05-13T04:12:10Z","level":"info","msg":"progress","phase":"events","done":71204118,"total":167425709,"rate_per_s":3912}
```

Error messages have one form: what (one sentence, with the exact object), why (the numbers), ways forward (whole commands to copy, the most likely first; none under a refused field, whose reason says its right form), the final state ("Nothing was changed.", "nothing was deleted"). An engine that does not answer is named with its address, without a password, and the cause in words; an engine that answers and refuses a statement (a limit, a missing grant) is another problem, with no hint to look at the container ([Errors under stress](#errors) gives its type). In JSON each error is a `bigbrotr.problem/1` document whose `type` is stable (`store-unavailable`), the same field and values as an API error ([api.md#errors](api.md#errors)).

Release: v0.1

<a id="json-contract"></a>
## JSON contract

- A command that reads a resource prints the document of that resource as [api.md#documents](api.md#documents) defines it, equal to the HTTP body (the comparison test is in [api.md#documents](api.md#documents)): `bigbrotr status --json` is the body of `/v1/status`, `bigbrotr event <ref> --json` the body of `/v1/events/{id}`, `bigbrotr relay list --json` a `bigbrotr.relays/1` page. `api.md` owns these shapes; this file shows the same examples. Before v0.6 the documents exist only in the CLI; their shapes are already those of `api.md`.
- A command that is not a resource (`doctor`, `init`, `config check`, `config env`, `upgrade`, `key show`, a part of `status`, `scrub`, `sql`, `import`, `export`, `backup`, `restore`, `prune`, `refetch`, `migrate`) prints its own document, with `"format"` first and then `"ok"`. A document has the name of what it holds ([api.md#documents](api.md#documents)): a thing or a list (`bigbrotr.backups/1`, `bigbrotr.keys/1`, `bigbrotr.tokens/1`); a part of a family (`bigbrotr.status.census/1`); the report of an action (`bigbrotr.backup.run/1`, `bigbrotr.config.check/1`). A rename of a command never renames a document; the two documents that keep an older name are in [status](#status), "The document". A list form is a page as in the API: `{"format", "ok", "items", "next"}`.
- Every document starts with `"format"`; one schema name per shape, the same in `openapi.json`, in `bigbrotr schema json` and in this file.
- Inside a major version only additions: new keys, and new values of an enum documented as open. From v1.0, removing, renaming, changing a type or a meaning makes the next major version, and for two releases after it `--json-format <name>/1` still prints the form before. Before v1.0 the name stays `/1` and a plan pull request changes it with every consumer ([README.md#no-trail](README.md#no-trail)). Readers ignore unknown keys.
- Types: integers for counts, bytes and Nostr times; decimals only for ratios and speeds; and the three forms of [api.md#conventions](api.md#conventions), "Unknown is not zero": `null` (no value), an absent key (the schema marks it optional), `0` (a count).
- A failed command with `--json` prints a `bigbrotr.problem/1` document on stdout, the same object as an API error ([api.md#errors](api.md#errors)), and the text for people on stderr; the exit code stays the one of the table.
- `bigbrotr schema json <document>` prints the JSON Schema of a document (`schema json backups`, `schema json config.check`), and `bigbrotr schema json` the name of every document, one per line. The `schemars` crate generates it from the Rust type of the document. The gate generates every schema and checks each example document of this file and of [api.md](api.md) against it, and the release attaches the schemas ([code.md#ci](code.md#ci)).
- Every document of a public resource has a command that prints it (`meta`, `relay list --count-by`, `relay show --nip11`, `stats` with no question among them), so the comparison of the CLI with the HTTP body covers them all ([api.md#resources](api.md#resources)). From v0.6 the head of a column in the text is the `title` of the field in the schema of the document (`core::doc::labels`), never a word of the renderer ([api.md#openapi](api.md#openapi)).
- **Settled and frozen documents have a committed schema.** The schema of each settled or frozen document is committed, one file per document in the lane that owns its type (for example `crates/store/schemas/doctor-1.json`), and changed only by additions. The gate fails when a generated schema removes a key of the committed one or changes its type or meaning; before v1.0 a plan pull request that updates every consumer may change it. These files, `SCHEMA.md` and the [reference screens](#reference-screens) are the three exceptions to the rule that nothing generated is committed ([code.md#ci](code.md#ci)).

| Change | Version |
|---|---|
| new key (`doctor` adds `census` and `parts` at v0.3) | `/1` stays |
| new value of an open enum (`"health": "unknown"`) | `/1` stays |
| key renamed or removed; type changed; meaning changed | from v1.0 the next major version; before v1.0 `/1` stays, changed by a plan pull request |

`doctor/1` is settled at v0.1 because the acceptance tests read it, so its schema is the first committed one. A document is settled from the stage whose held-out exit script reads it, every document at the tag `0.1.0`, and all are frozen at v1.0, each with its committed schema ([api.md#documents](api.md#documents)).

Release: v0.1; the column heads from the schema titles v0.6

<a id="init"></a>
## init

`init` makes an install folder in an empty folder. It asks four questions, shows an estimate after each answer and a summary at the end, then writes the files. After its questions the summary has what the answers cost together and what was not asked; with `--yes` it has the answers too. The written files are one line, with `-v` and in a pipe a row for each with what is in it, and the last line before `next:` says to keep a copy of `secrets/identity_key`. Enter at every question gives exactly the key defaults, and every answer has a flag. [config.md#questions](config.md#questions) owns what each answer and flag writes into the file; this section shows the sessions.

**The four questions.** A question is asked only when the program cannot know the answer, the answer changes the installation by a factor or changes its purpose, and a newcomer can answer it from their aim in one line. Everything else is a key in the file with a good default, written as a commented line.

| # | Question | Answers | Default | Flag |
|---|---|---|---|---|
| 1 | Which relays? | `discovered`: every relay of the registry · the best N of the seed list on the networks of the file ([config.md#seeds-networks](config.md#seeds-networks)), written into the file as a list · your own URLs | `discovered` | `--relays discovered\|seeds:N`, `--relay <url>` (repeatable) |
| 2 | What to store of each event? | the level names: `full` · `lean` · `meta`; from v0.5 also `nothing` (measure relays only) | `full` | `--store full\|lean\|meta\|nothing` |
| 3 | How far back should history go? | `all` · a duration (`180d`) · a month (`2025-01`) or a date · `none` (live only) | `all` | `--since` |
| 4 | How much memory may BigBrotr use? | a size | the computed need of answers 1 to 3, rounded up to a whole GB; never a share of the RAM | `--memory` |

Every question accepts what it prints. The need of question 4 is the size to type (`need: 7GB`, never 6.2 GB), and a smaller size, from what the services need together on (`3GB` at the default keys), works too: the line below the answer says how many live sockets it holds. A relay question takes one URL, and a list gets `one relay for each answer`. Tests: `init::the_printed_need_is_accepted`, `init::one_relay_for_each_answer`.

At v0.3 and v0.4 `"discovered"` means the relays of the seed list plus the relays the user adds (`bigbrotr relay add`); discovery from events arrives at v0.5.

Keys that are flags only, never questions ([config.md#questions](config.md#questions)):

- `--kinds <list>` (numbers and closed ranges, for example `--kinds 0,3,10002,10050`) writes `default = "skip"`, `encrypted = "skip"`, and one line per kind or range at the level of question 2. Like each answer that stores an event, it keeps the deletion and vanish requests whole ([config.md#requests-whole](config.md#requests-whole)). The file always holds numbers.
- `--encrypted <level>` (`full` keeps the content of the `encrypted` kind group, [config.md#encrypted](config.md#encrypted)) wins over the `encrypted` line that `--store` or `--kinds` would write: `--kinds 0,3 --encrypted full` writes `encrypted = "full"`.
- `--content-max <size>` (`16KiB`) writes `content_max`: a larger content of a kind that people do not read is not stored ([config.md#content-max](config.md#content-max)).
- `--provenance off`; `--search off`, `text`, `all` or a list of kinds as for `--kinds` (v0.9, [config.md#search-kinds](config.md#search-kinds)); `--data <dir>` (the data folder, default `./data`, [deploy.md#data-folder](deploy.md#data-folder)); `--yes` (no questions: every unanswered question takes its default); `--force` (write the files on a machine below the smallest supported memory, for another host).
- `--secrets` writes only the secret files that are missing and never overwrites one ([deploy.md#secrets](deploy.md#secrets)); with `--json` it prints `bigbrotr.init.secrets/1`: the files it wrote, and what a new password or key needs.
- `--backup <url>` writes the backup target into `.env` as `BIGBROTR_BACKUP_URL` (`file:///mnt/usb/bigbrotr-backups` or `s3://bucket/prefix`, [deploy.md#backup](deploy.md#backup)), so an install command can close the first setup gap; the summary then prints `backup` with the target kind, and for an `s3://` target the line `write secrets/backup_credentials before the first start`. The summary always says what a target needs, `a backup target needs about 182 GB, then about 25 GB a month` ([deploy.md#target-room](deploy.md#target-room)), so a person can choose the disk or the bucket before the first backup.
- <a id="init-restore"></a>`--restore <url>` makes the folder for a restore of the backups at that target on a new host ([deploy.md#restore](deploy.md#restore)). It asks nothing, because the answers are in the backup. It writes what `init --yes --backup <url>` writes, with two differences: `bigbrotr.toml` is a placeholder of six lines, whose only relay does not exist, so an installation that starts by mistake stays empty; and `secrets/` can be there with the files that come from the old host (`identity_key`, `probe_key`, `backup_credentials`), which stay. A `secrets/` with an engine password is an installation, and `init` refuses it. Its memory is all that is available in whole GB, for the restore alone, or `--memory`. It runs the probe of the host as every `init`, and warns of a slow disk; it compares nothing with a need, because the relays are in the backup. The flags of the questions do not go with it. Then `bigbrotr restore` puts the `bigbrotr.toml` of the backup in the place of the placeholder and runs `config env`. `BIGBROTR_BACKUP_URL` names the target to restore from, not one for the backups of this host: they are off until a person chooses ([deploy.md#target-owner](deploy.md#target-owner)), and `init` says so. Screen: [init/restore.txt](../../crates/bigbrotr/screens/init/restore.txt). Tests: `init::a_folder_for_a_restore`, `install::restore_on_another_host`.
- `--relays` takes `discovered` or `seeds:N`, and `--relay` takes a URL. `--relays wss://x` exits 2 with `--relays takes discovered or seeds:N; for a URL write --relay wss://x`. An N above the list takes the whole list, and `init` says how many relays that is.

`init` never asks about provenance, search, levels per kind, the size of a content (an answer that does not fit the disk names `--content-max` with what it saves), Tor, bandwidth, monthly transfer, the disk guard, connections, NIP-66, AUTH, the backup target, the alert targets or serve access: each is a key with a default, shown in the file, or a secret file the summary names.

**Machine facts are shown, never used to decide.** `init` prints the cores, the total and available memory (`MemAvailable` of the host), and the device, type and free space of the data folder's file system. Before its first question it runs the probe of the host, 2 to 10 s, and prints on the line `speed` the synced writes a second of the disk and the signature checks a second of a core, and on the line `carries` the most relays that this machine carries with the memory for them ([deploy.md#host-probe](deploy.md#host-probe)). It uses them only to check: the memory need against the available memory, the disk the answers need against the free space, and the speed of the disk and the processor against what the relays need. A disk that is an HDD or as slow as one is named as not supported, and as the usual cause of slowness, under the facts and again under the summary. When an answer does not fit, `init` says so after the answer, names a narrower answer that fits with its numbers, and changes nothing itself; at the end it asks whether to change the answers. It never chooses relays, levels, the history window or memory from the machine. When the available memory is below the smallest supported memory (`"3GB"` at the default keys), no answer fits: `init` says that BigBrotr does not run on this machine, writes nothing and exits 2, also with `--yes`; `--force` writes the files for another host ([config.md#detection](config.md#detection)).

**The estimate** after each answer and in the summary reads the header of the shipped `config/seeds.txt` (measured on the staging instance, [census.md#seeds](census.md#seeds)): the network rate, the bytes per kind, and for each line the cumulative event share and the mean relays per event of the first N lines. For `seeds:N` the rate is the network rate times the share of the first N lines. Other relays of the seed list count each at the share that it serves alone; a URL that is not in the seed list has none, and the disk and traffic estimates say `unknown until 24 h of collection`, and `status` prints them then. A build with no seed list says so in place of the network rate, and takes relays by `--relay` or at question 1, which then has the one answer `3`; without one it exits 2 with that command (test `init::own_relays_need_no_list`). The arithmetic is that of [config.md#init-files](config.md#init-files) and [deploy.md#sizing](deploy.md#sizing).

With `--json`, `init` prints `bigbrotr.init/1` after it writes the files. `machine.probe` is the result of the probe, the same part as in `bigbrotr.doctor/1`, against the need of the answers; `machine.carries` has the `relays` and the `memory_bytes` for them, `null` where the machine carries none. Keys read by tests: `estimate.bytes_per_event`, an object with one number per kind group of [data.md#kind-groups](data.md#kind-groups) (`encrypted`, `app`, `social`, `other`) and `total`, the bytes per stored event at the answers' levels; `estimate.event_share`, the share of events of each group, from the same header. With the default levels both equal the header of `config/seeds.txt`: staging runs the default levels ([census.md#seeds](census.md#seeds)).

**What `init` writes**, in an empty folder:

| File | Content |
|---|---|
| `compose.yaml` | the file of this release, the same bytes as the release attachment. `init` copies it from `/usr/share/bigbrotr/compose.yaml` of the image that runs it; the file pins the runtime image, which is built before the layer that adds the file, so no image names its own digest ([deploy.md#compose](deploy.md#compose)). The install fetches no file and names the version once. Where the file is not there (the static binary), `init` exits 2 and names the release attachment. `bigbrotr upgrade` replaces it |
| `bigbrotr.toml` | `relays` and `memory` as active lines, the keys an answer or a flag set, and every other key as a commented line with its default; the header names the machine, the answers and the same command with flags ([config.md#init-files](config.md#init-files)) |
| `.env` | your lines (`BIGBROTR_DATA`, `BIGBROTR_UID`, `BIGBROTR_GID`, `BIGBROTR_INSTANCE` and `COMPOSE_PROJECT_NAME` set to the name of the install folder, `BIGBROTR_SQL_PORT`, `BIGBROTR_HTTP_PORT` and `BIGBROTR_EDGE_SUBNET` with their defaults, an empty `BIGBROTR_BACKUP_URL` and `COMPOSE_PROFILES`) and the generated block ([deploy.md#compose](deploy.md#compose)) |
| `secrets/` | one password per engine user (`ch_admin`, `ch_collect`, `ch_census`, `ch_reader`, `ch_reader_public`, `pg_bigbrotr`, `pg_reader`); the `identity_key` (from v0.3, used from v0.5); the `ops` serve token and `serve_cookie_key` (from v0.6); mode 0600, owned by the person who runs `init` |
| `deploy/`, `bigbrotr` | generated by the same code as `config env`; `bigbrotr` is the wrapper ([deploy.md#wrapper](deploy.md#wrapper)) |
| the data folder | `clickhouse/`, `postgres/` (mode 0700), owned by the same person |
| `README` | the handover document ([deploy.md#handover](deploy.md#handover)), which prints its commands as `./bigbrotr …` |

`init` runs with `--user "$(id -u):$(id -g)"` in the documented command, so every file belongs to the operator, and it writes that uid and gid into `.env`. As root it gives what it made to uid and gid 65532, the user of the image, writes those into `.env` and says so in one line; the `next:` block then starts with `chown 65532:65532 .` ([deploy.md#root](deploy.md#root)), and after the short line with the `cd` and the whole path ([deploy.md#one-line](deploy.md#one-line)). It never overwrites a file: in a folder that holds one of its files it exits 2, names the files it found (an engine folder with files in it counts: its passwords are not the new ones) and says how to start again (`found bigbrotr.toml, .env, secrets/. init never overwrites. To start again: mkdir ../bigbrotr-new && cd ../bigbrotr-new`). Outside a terminal it asks nothing and needs `--yes`; without it, it exits 2 and prints the command with `--yes`. A run that cannot end takes away the files that it made, so the next one finds the folder as it was.

The secret path of a relay URL (never published, [data.md#export](data.md#export)) stands only in the list of `bigbrotr.toml`, which then has mode 0600. Every other line shows it as `/…`, and in place of the command that gives the same result `init` says that no command shows the answers.

The `next:` block has three commands, and they work as pasted in the install folder: `docker compose up -d`, `./bigbrotr status` and `./bigbrotr open` (after the short line, a `cd` into it comes first of all, [deploy.md#one-line](deploy.md#one-line); after a run as root, the `chown` comes first; after `--restore`, the commands of the restore are there). `config check` is not a step of the install, because `init` has checked the file that it wrote; it is the line `after an edit of bigbrotr.toml`. `init` cannot see the Docker version from inside its container, so the script of the short line checks it ([deploy.md#one-line](deploy.md#one-line)), and by hand the first command is `docker version --format '{{.Server.Version}}'` (27 or newer, [deploy.md#compose](deploy.md#compose)).

`init --help` shows the goals of [product.md#users](product.md#users) as its examples, so a person finds their case without the documentation. Screen: [help/init.txt](../../crates/bigbrotr/screens/help/init.txt).

The default installation, Enter at every question (the answer `4 nothing` of question 2 is there from v0.5):

Screen: [init/init.txt](../../crates/bigbrotr/screens/init/init.txt).

A machine where the need does not fit (8 GB of RAM, a 500 GB disk with 466 GB free). The numbers are those of [config.md#shares](config.md#shares) and [deploy.md#sizing](deploy.md#sizing):

Screen: [init/changed.txt](../../crates/bigbrotr/screens/init/changed.txt).

The history guard of the second session follows the rule of [config.md#init-files](config.md#init-files) at the answers' rate: a month of `events` at 1.94 M a day is 16.7 GB and its text index 5.1 GB, so `disk_free_min` is 27 GB and the history guard 45 GB; (466 − 183 − 37 − 45) ÷ (25.1 + 5.1) = 6.6 months (estimate). A duration counts its days at the answers' rate, 350 M events for 180 days, and adds the profiles, contact lists and relay lists from before, 82 M ([collect.md#present-state](collect.md#present-state)). In the second round each question is one line. With `--yes` the same warnings stand under the summary, each narrower answer as its flag.

A machine below the smallest supported memory (2 GB of RAM), exit 2:

Screen: [init/too-small.txt](../../crates/bigbrotr/screens/init/too-small.txt).

A data folder on an HDD, or on a disk as slow as one: the warning changes no answer and no file.

Screen: [init/slow-disk.txt](../../crates/bigbrotr/screens/init/slow-disk.txt).

No questions, with a backup target that needs credentials, and a folder that is not empty:

Screens: [init/yes-backup.txt](../../crates/bigbrotr/screens/init/yes-backup.txt), [init/not-empty.txt](../../crates/bigbrotr/screens/init/not-empty.txt).

The head of the file of the default installation; the header form and the key order are those of [config.md#example-default](config.md#example-default), which shows every key:

```toml
# bigbrotr.toml · written by bigbrotr init 0.5.0 on 2027-05-12
# this machine: 16 cores · 64.0 GB RAM (58.2 GB available) · 3.6 TB free on ./data (NVMe)
# answers: relays discovered · store full · since all · memory 7GB
# same file: bigbrotr init --yes
# A line that starts with "#" shows the default and why. The value of every key: bigbrotr config check -v
# Check a change before a restart: bigbrotr config check

[collect]
relays = "discovered"                # every active relay; the census adds new ones
# networks = ["clearnet"]            # add "tor" to reach .onion relays; it starts the Tor service
# since = "all"                      # oldest created_at that history asks for: "all", a duration, a date, "none"
# keep = "off"                       # remove the oldest whole months: a duration ("18 months") or a size ("400GB")
# provenance = "all"                 # "off": no sightings; saves about 67 B per event, NIP-77 history costs more
# default = "full"                   # level of a kind no rule names: "full", "lean" (no content), "meta" (id, author, kind, time, tags d and expiration), "skip"
# content_max = "none"               # "16KiB": no larger content of a kind that people do not read; saves about 45 B per event
# max_event_size = "512KiB"          # a larger event is rejected and counted
# auth = "off"                       # "on": answer NIP-42 with the identity key when a relay refuses a read

[collect.kinds]
# encrypted = "lean"                 # 4, 13, 445, 1059, 1234, 7374-7376, 10013, 17375, 30024, 31234: ciphertext not stored
# A list of kinds only: default = "skip" and encrypted = "skip" above, then one line per kind:
# "0" = "full"                       # profiles; "30000-30099" = "lean" for a range; replaceable = "full" for a class

[resources]
memory = "7GB"                       # the whole installation; computed need for these answers: 6.2 GB
# disk_free_min = "auto"             # max(10 GB, 1.2 × the largest partition); history stops at × 5/3
```

Tests: the sessions are [reference screens](#reference-screens), with the machine facts and the clock fixed; `init::next_block_works_as_pasted`; `init::existing_files_named`, `init::relays_flag_names_relay`, `init::backup_flag_writes_env`, and the golden files of [config.md#init-tests](config.md#init-tests). They fix the machine facts and the clock; `config check --strict` passes on every golden file except those with `--provenance off`, the one flag whose file carries a warning by design; Enter at every question writes the same files as `init --yes`; a machine with 3.4 GB available writes nothing and exits 2, and `--force` writes the default file. Also: every question has its flag; `init` on a folder with any of its files exits 2 and changes nothing.

Release: v0.3 (the `identity_key` written, `--force`, `--backup`, `compose.yaml` written by `init`); `--store nothing` v0.5; the serve token and serve secrets v0.6

<a id="status"></a>
## status

`status` gives the verdict with its command first, then one line per role with its state, then what was collected, how far history is, the disk, the backup, the other alerts and where they go, and the setup gaps last. It answers "is it working, what did it do, what must I do" on one screen of at most 80 columns ([the first screen](#first-screen)); what the engine feels (the governor, the write chain, the dedupe map, the memory of each service) is the detail of a part, below. Every line is a field of `bigbrotr.status/1` ([api.md#res-status](api.md#res-status)). It reads the status rows in PostgreSQL, so it works when ClickHouse is down ([flow.md#status](flow.md#status)). It exits 0 with every verdict: it worked and reports the state. For a scripted check use `health` (the verdict as an exit code) or `doctor` (the data); `status -q` prints only the verdict line.

`init` gives it right after `docker compose up -d`, when no role has written a number yet. It answers at once: the verdict is `starting`, with exit 0, for at most 2 min after the start of collect ([flow.md#who-watches](flow.md#who-watches)), and the disk is `not known yet`. A script that waits for a healthy installation asks `health`, which exits 1 while the verdict is `starting`. `status collect`, `status history` and `status disk` draw the first row of collect alone: until it is there they exit 1 with the problem `no-status`. So does `status` when no row came in the 2 min, or when collect does not run and the installation is older than its first 2 min, with the commands that start collect and show its log. Tests: `stack::next_block_works_as_pasted`, `status::the_first_row_comes`, `first_row::starting_on_every_surface`.

Screen: [status/status.txt](../../crates/bigbrotr/screens/status/status.txt).

| Line | Meaning |
|---|---|
| verdict | `ok`, `warn`, `fail`, `starting` or `unknown`, with the first reason and its value: the ten-second answer; of an alert also since when (a time alone is of today), and the alert has no second line. The way forward is on the next line, after `fix:`, or after `more:` when it only reads. A record that this release cannot use comes before all else (`SchemaRefused`), because no role starts on it: its fix is the way back. Then the disk below the collection guard, from a reading of now, not from the last row of collect. `ok` needs a rule evaluation of the last 30 s: without one it is `starting · the first check comes in the first 30 s` while the roles have just started (`starting · the first numbers of collect come in the first 2 min` before the first row of collect), and else `unknown · maintain does not run`, which names each other role that is stopped too, with one command for all of them ([flow.md#who-watches](flow.md#who-watches)). A setup gap never sets it |
| config | only when something is left to do with the files, a line for each with `!`: `bigbrotr.toml has an error, and the roles run on without the edit`, with the first error (the screen is that of the file applied last, and `config check` is the fix); `not applied: <services>`, the engines too, and under it which engines the apply starts again; `generated files stale`; then, after `fix:`, the one way (`config_fix`; [config.md#reload](config.md#reload)) |
| wrong row | only when the row of collect holds a value that no collect gives: each such value with what is wrong and `!`. The other lines hold the nearest value that is possible (`wrong_values`, [api.md#res-status](api.md#res-status)) |
| collect | the state mark and the state (`running`, `paused`, `stopped`, `late`, `stale`); one total, the relays that collect reads, and how many of them answer (an open live subscription and an EOSE received), or `no relay is read yet` before collect has one; then the rest by name: `wait for their first connection` since collect started, with about how long it takes until each had it (at the pace of new connections, then at the rate so far), `connect now`, `have no new connection left` (they wait at most 5 min for the next one of the budget that all roles share, [collect.md#limits](collect.md#limits)), `do not connect now` (the last connection failed; "down" is a word of the census alone, [census.md#health-word](census.md#health-word)), `wait` (their host is paused after a refusal), `refuse` this installation ([census.md#refusals](census.md#refusals)), `are read each hour or each day` (beyond the live budget, [collect.md#relays](collect.md#relays)) and `are not live for the traffic limit` ([flow.md#live-cap](flow.md#live-cap)); new events stored per second, 1-minute average; the live lag, from receipt to acknowledged write (`lag.live_p95_s`, [api.md#res-status](api.md#res-status)), with `!` above its target of 5 s, and not while a relay waits for its first connection: what that relay sends meanwhile comes later than any lag says. A value that a rule judges says for how long it holds and when it becomes an alert, until the alert fires: `live 16.8 s behind for 2 min, an alert after 5 min !`, `no relay answers for 40 s, an alert after 10 min !` (`pending`) |
| census | the state; the age of the last check (`no round has ended yet` before the first); the clock of the host when it stops the signing or its offset is not known ([census.md#clock](census.md#clock)); with `-v` the end of the last round of checks and the relays by health, which `status census` has too |
| serve | only where serve ran (v0.6): the state; its address on this host with the access mode; the requests since its start (`127.0.0.1:7070 private · 1,204 requests`). In Compose that is the published port, `BIGBROTR_HTTP_PORT` as the container has it, not the address inside the container |
| maintain | the state; the next jobs (`no job is planned` with none); from v0.4 the month that `keep` removes next, announced 24 h before ([config.md#keep](config.md#keep)); from v0.9 `text index build (41 %)` while maintain builds the index of the search ([config.md#search](config.md#search)), and `text index stopped: not enough memory for a merge` after a stop ([config.md#search-guard](config.md#search-guard)); `statistics waits for live` and `backup waits for the end of statistics` while a job gives way ([flow.md#jobs-wait](flow.md#jobs-wait)); from v0.10 `author_dist waits for 3.7 GB of free space · needs 0.4 GB more free space` while the disk has no room for the run of that table ([statistics.md#author-dist](statistics.md#author-dist)); while a refetch waits or runs `refetch of kind 30023: 120,000 of 481,220 events done · 2,317 with no known holder` and the kinds behind it, and for a week after one ended by itself `refetch of kind 30023 ended 2 d ago: 470,000 richer · 8,903 that no relay gave · 2,317 with no known holder` ([refetch](#refetch)); below a disk guard the jobs that it holds and the free space that they wait for ([flow.md#days](flow.md#days)), and `daily statistics wait for a prune` while a removal of whole months runs ([data.md#prune-stats](data.md#prune-stats)) |
| stored | the events that the record has got, from relays and from imports (`stored`), which is the answer of `bigbrotr query --count '{}'` too; the relays that gave them, no number of relays with `provenance = "off"`, because nobody wrote it down; where something was imported, the first number is what the archive holds and beside it stands what came from relays (`147,835 events · 3 from 1 relay`); then the new events of today and of yesterday from relays (UTC days, `seen`). The writer counts them at each acknowledged epoch and keeps them in the PostgreSQL table `seen`, one row for each lane of its writer, so the line holds with ClickHouse down. Before the first acknowledged epoch (`seen` is `null`) the line reads `stored    nothing yet`, and with an import before it the events of the import and `nothing from relays yet`; an installation that only imports has its events alone. Under it stands the number of sightings with its day, `8.30 billion sightings up to 2027-05-17`: the [one count](statistics.md#sighting-count), of the closed insert days and of the imports in them. Before the first closed day it reads `31,880 sightings so far, at 10:14 UTC`, with more than 2 M rows `at most 15.3 M sightings so far, at 10:14 UTC`, whose short form is rounded up, and with ClickHouse down `sightings unknown: ClickHouse did not give it`. The command takes the login that its container has, so the line is the same in the container of each role; with no password of a ClickHouse user it reads `sightings unknown: no login for ClickHouse here`. The census reads no `memory`, so the file in its container has none: `status` goes there by the least one, and a line of its log says it. The read has 3 s, and the rest of the screen does not depend on it. A count of a million or more is rounded with `about` (`58.2 M`, `1.71 billion`; never `G` for a count): a repeated body counts until a merge removes it |
| import | the import that started last: its run, its source, the new events that it stored, `rows were left out` with `!` when its report says so, and when it ended, or that it has not (`not ended, started 3 min ago`: it runs, or the same command goes on). Where collect runs, until a day after its end; no line before the first import |
| prune | only while an action of `prune` or `keep` has not ended: its form, never the key or the ids, with `!` and when it started; that an answer can still hold what it removes; and what ends it when it stopped in the middle: `maintain`, in minutes when nothing holds it up (no room on the disk for its rewrite, an `id_index` that is not whole, an import that is written), or with no `maintain` its next start or the next `prune` ([data.md#stays-removed](data.md#stays-removed)) |
| history | the relays whose history is done, of all collected relays, and those that are begun, or with nothing left to ask those that history does not ask (a relay of class `live` gives none): `0 of 1,812 relays done, 357 begun`; and how many days are left, `about` or `at least` ([flow.md#history-days](flow.md#history-days)), with no days while `days_left` is `null` (the first hour of collect, too little that came to tell, or no history left), and `only the newest profiles and lists from before 2026-06-28 are left` once the months of every relay are done ([collect.md#present-state](collect.md#present-state)); `status history` names what sets the end, the events received and the rate; `stopped: the disk is almost full` with `!` while the free space is below the history guard (`disk.free_bytes` below `disk.history_guard_bytes`, [flow.md#disk](flow.md#disk)) |
| traffic | only with `transfer_per_month`: the bytes of this calendar month against the cap, both in the unit of the cap (`0.6 of 1.5TB this month`, and `less than 0.1` for bytes that round to nothing in it); while the cap keeps relays out of live, `live on 380 of 1,812 relays`, those with a live subscription, and how many the cap keeps out of live; and with `!` that the cap is reached ([flow.md#live-cap](flow.md#live-cap)) |
| network | only while the network carries less than the file asks for: the new connections a second of all roles, the most that the file sets, the pace that broke the network last and how long ago, and in how long the pace is that of the file again by itself; with `!`, that the network takes no new connection now, or none over IPv4, with the command that names the relays of the canary, for the case that other programs do connect; or none beside so many open ones, with the two things that help: the key `[resources] connections` with a value that fits, or another network ([collect.md#learned-pace](collect.md#learned-pace)). `status collect` has the same line, and its first sentence says it |
| disk | the ClickHouse data, the free space of the data folder's file system, with the size of that file system from the alert `DiskLow` (`41 GB free of 466 GB`, `disk.volume_bytes`), and the time left before the history guard at the growth of the last 7 days; no folder name, which `status disk` gives; `!` from the alert `DiskLow`, or below the history guard with the time until that alert, `✗` at the collection guard |
| backup | the target kind, the last good backup, and the last proven one ([deploy.md#backup-verify](deploy.md#backup-verify), "How far it is"), or `1 of 112 partitions not proven` while a partition has no passed proof; `!` after the one that the alert `BackupLate` names, and when that is the good backup, the last proven one on the next line; a verify that failed is a line of its own with `✗` |
| migration | from v0.10: a heavy migration whose rewrite waits for `bigbrotr migrate --confirm=<migration>`, with its partitions and bytes; while maintain runs it, the partitions done; with no room for the next partition, the bytes that are missing; after a failure, that it failed, with the same command ([migrate](#migrate)); no line when there is none |
| rank | from v0.10: the last run of the ranking with its insert day and its passes; behind a run that did not converge, the run that stays in force; behind one whose keys are gone, as after a restore, "its keys are gone, it is computed anew" with the time since which the new run is due, or "back some minutes after the statistics are complete"; or the graph that needs more memory than the bound, with its keys, its follows, the need and the bound ([statistics.md#rank](statistics.md#rank)); no line without `[rank] seeds` |
| memory | only when collect uses more than 90 % of its limit: `collect` and both values, with `!`; of the engines `status` knows the limit alone |
| alerts | each other firing alert, which the verdict does not name (`-v` names each), with its severity, the instant it started, its value, and its way forward on the next line; then the alerts that ended in the last 24 hours (`ended in the last 24 h: DiskLow 02:10 → 03:40 UTC`); no line with none |
| notify | `on` or `off` for each alert target ([deploy.md#monitoring](deploy.md#monitoring)), never a URL; the last alert sent and whether the heartbeat runs, which `setup` says when it is off; `off` is a setup gap, never a warning; while the verdict is `fail`, `heartbeat stopped at` with the start of the alert that the verdict names, and while it is `unknown`, `heartbeat stopped`; a target that takes no post is a line of its own, with the HTTP status and a time: since when the alert fails (`✗ last alert failed since 2027-05-11 09:52 UTC: HTTP 503`), and for the heartbeat, which is not retried, its last request (`✗ last heartbeat failed at 2027-05-11 09:52 UTC: HTTP 500`); no line with both targets off, which `setup` says, and none before maintain has run |
| the version line | the version, the time since the oldest role started, the instant of the answer; with `-v` the hash of the file that `status` reads, with `applied` when the file is applied to every running role ([config.md#reload](config.md#reload)) |
| setup | the parts of the installation that are not set up: `backup none` (no backup target) or `backup off` (each backup is refused, as after a restore: `status backup` says why and the way on), `notify off`, `heartbeat off`, `ranking off` (v0.10), then the page that says how to set each (`setup` of the document gives the steps); not printed when every part is set ([deploy.md#setup-gaps](deploy.md#setup-gaps)) |
| more | the parts that the binary has; not in the first hour, where `try` stands |

A role that has a row and does not work prints what it is, and under it, after `fix:`, the command that starts it: `○ stale` with `last tick 31 s ago, its last numbers:` and the numbers of that tick; `◌ no state` for a collect, a census or a maintain that has not given a first tick, with no command while the verdict is `starting`. A role that is `late` has `●`, the age of its last tick and its last numbers, on collect the reason too (`a write takes long` when an epoch waits, else `an engine or the disk is slow`), and no command that starts it: it runs ([flow.md#late-role](flow.md#late-role)). The answer of a part that is about collect says it too, with the command that shows its log; after 10 min, when collect can hang, with `bigbrotr status` in its place, whose verdict judges that, and with no reason but the epoch that waits. A `backup` line needs a target and a `notify` line a target that is on: with neither the `setup` line says it.

Where the file names no relay (`relays = []`, [config.md#which-relays](config.md#which-relays)) or every kind is `skip` ([config.md#questions](config.md#questions), from v0.5), no collect is to run. The first screen then has no `collect` and no `history` line, no `stored` line when nothing was ever collected, and never the form of the first hour. `status collect`, `status history` and `status relays` answer that collect does not run and there is nothing to do; the first two print nothing else, and `status relays` names the paused hosts too, which the census does not ask either. `status disk` has the line `collect   does not run`. With `relays = []` and no ranking to send no census is to run either: the first screen has no `census` line, and `status census` answers that there is nothing for it to do. `relay show <relay>` has the measures of the census and says `not collected`, also when an earlier collect left a row of the relay. Screens: [status/collect-monitor.txt](../../crates/bigbrotr/screens/status/collect-monitor.txt), [status/monitor.txt](../../crates/bigbrotr/screens/status/monitor.txt).

<a id="first-start"></a>The first hour has its own form: the verdict says `first start`, `stored` says since when, and a `try` block names three commands that answer at once. It is printed while `seen` is `null` (a new installation, or one with no network: the verdict says `first start` alone and the line reads `stored    nothing yet`) or its first epoch is younger than 1 hour. Its words stand beside `ok` alone: an installation that collects nothing gets its `NothingLive` after 10 minutes, at the first start too.

Screens: [status/first-start.txt](../../crates/bigbrotr/screens/status/first-start.txt), [status/first-minute.txt](../../crates/bigbrotr/screens/status/first-minute.txt), [status/first-hours.txt](../../crates/bigbrotr/screens/status/first-hours.txt).

**Parts.** `status <part>` gives the detail of one part of the first screen, and `--watch` redraws the first screen or a part every 2 s until Ctrl-C (exit 130) or until the reader closes the pipe: on a terminal in the place of the last one; outside a terminal each read after the one before, with no control code, and with `--json` one document for each read. A read that fails prints its problem and the next one is tried; when the first one fails the command exits with its code. One idiom, so a part is found by its name:

| Part | What it prints |
|---|---|
| `status collect` | whether collect keeps up, and what holds history, with the key that makes it faster or that no setting does ([flow.md#history-limit](flow.md#history-limit)), or why it is late; the relays, the connections of live and of history that are open beside the most that may be, the events, the traffic of live and of history, and the memory of each service against its limit. With `-v` the limits of the engines, and each stage of the flow with what is in flight, the oldest item, the rate and the use; the governor line (credit, parts, merges, the ids that wait for a body), the write chains of live and of history against their epochs, the lag of each step, the share of received events that the dedupe map answered, and of repeated bodies; then the bottleneck, or that no stage is at its limit ([flow.md#status](flow.md#status)) |
| `status history` | whether history goes on, how fast and why no faster; the relays whose history is done, and the months done of the months to do, each relay counting its own; the speed, the share of the credit in its cap. With `-v` its bytes, and each value that limits it beside its threshold, with `!` when it is past it, `✓` when it is not and no mark when the last tick did not read it. The first sentence names each limit that holds history, the total cold quota ([flow.md#cold-quota](flow.md#cold-quota)), the memory of history ([flow.md#history-memory](flow.md#history-memory)) and the traffic of the day with the time when history goes on ([flow.md#transfer](flow.md#transfer)) among them, with its command. With no such limit it names what most relays wait for, with the key that makes history faster or that no setting does ([flow.md#history-limit](flow.md#history-limit)). Then the day down to which half of the relays are done, how many days are left, `about` or `at least`, with what sets the end, a host or a limit that all share, or why that is not known yet ([flow.md#history-days](flow.md#history-days)), and what comes after it: the newest profiles and lists from before `since`, with the relays that give them already or still ([collect.md#present-state](collect.md#present-state)), the events received with the rate of the last hour, and the relays by what they wait for ([flow.md#history-progress](flow.md#history-progress)) |
| `status relays` | how many relays are not read live, then each of them with its reason in four groups: `not live`, beyond the live budget, the per-address cap or the traffic limit, read by the revisits; `waiting`, the hosts that are paused for a refusal, with the answer that refused; `spent`, the relays with no new connection left in the budget that all roles share ([collect.md#limits](collect.md#limits)), with the time of the next one; `backoff`, the relays whose last connection failed, with the last error, the failed attempts and the next one. A relay whose host is paused stands under its host and in no other group. The status row of the relay says which of the limits holds it out of live (`revisit_reason`, [data.md#postgresql](data.md#postgresql)). A terminal shows the first 10 of each group and the count of the rest, a pipe and `--json` every one. With an explicit `[collect] relays` list only the relays of the list. What the sockets of one relay do is in [relay show](#relay) |
| `status census` | whether the census checks the relays, and how many are up; the census loop, the registry counts by state and health, and what each relay took of the publications; with `-v` their addresses, the rounds, the counts per network, the vantage, discovery, the write probe, publication and the canary ([census.md#reading](census.md#reading)) |
| `status disk` | whether there is room and what stops now; the free space, with the age of the reading when it is older than 3 ticks, and a collect that does not run with the command that starts it, because nothing resumes without it; the growth, who uses the file system, and what each table holds: its rows, its size and the size of a row, the largest first (on a terminal the first eight and the sum of the others). Its rows are those of the parts, so a copy that a merge will take away still counts. While no threshold is reached, nor in less than 14 days at this growth (as `DiskLow`, also while no rule is evaluated), a terminal says at which free space history and live stop, and `-v` has the rest, as a pipe does: the guards and the room before each, the whole months that `prune --before` can drop now with their sizes, and ways forward. On a disk without that room they stand on the first screen ([Errors under stress](#errors)) |
| `status backup` | whether there is a good backup and how old it is, `late` from the age of the alert `BackupLate` on, for the backup and for its proof, with the commands to go on; the target, its room with what it uses, what is free and about what it will use in 30 days, `!` when it is full before that ([deploy.md#target-room](deploy.md#target-room)), a run that was refused, with why and the ways on (`refused`, [deploy.md#backup](deploy.md#backup), "A refused run"), the last complete backup with its id, the time of the last proven one, a run that has not ended, the last backup run and the last verify run, each with its error when it failed, what the verify waits for with a partition of its turn left (`waits`), the verify cycle and the partitions whose last proof failed, until the next backup starts them again ([deploy.md#backup-verify](deploy.md#backup-verify), "A failed proof"). It says "the backup works" only of a backup whose every partition has passed a proof; before that it says how many did. There is no command while one of the two commands runs, because the next one only waits for its lock. All of it is read from PostgreSQL ([data.md#postgresql](data.md#postgresql), "Backup runs"), so it answers while the target does not; `backup list` reads the target itself |

Screens, each beside its first hour and a bad moment in the same folder: [status/collect.txt](../../crates/bigbrotr/screens/status/collect.txt), [status/collect-detail.txt](../../crates/bigbrotr/screens/status/collect-detail.txt), [status/collect-prune-runs.txt](../../crates/bigbrotr/screens/status/collect-prune-runs.txt), [status/history.txt](../../crates/bigbrotr/screens/status/history.txt), [status/history-no-relay.txt](../../crates/bigbrotr/screens/status/history-no-relay.txt), [status/relays.txt](../../crates/bigbrotr/screens/status/relays.txt), [status/census.txt](../../crates/bigbrotr/screens/status/census.txt), [status/disk.txt](../../crates/bigbrotr/screens/status/disk.txt), [status/backup.txt](../../crates/bigbrotr/screens/status/backup.txt), [status/backup-late-proof.txt](../../crates/bigbrotr/screens/status/backup-late-proof.txt), [status/stale.txt](../../crates/bigbrotr/screens/status/stale.txt), [status/late.txt](../../crates/bigbrotr/screens/status/late.txt), [status/unknown.txt](../../crates/bigbrotr/screens/status/unknown.txt), [status/prune-runs.txt](../../crates/bigbrotr/screens/status/prune-runs.txt), [status/not-applied.txt](../../crates/bigbrotr/screens/status/not-applied.txt).

**The document.** `--json` prints `bigbrotr.status/1`, and each part prints its own document (`bigbrotr.status.collect/1`, `bigbrotr.status.census/1`, and so on): a part of `status` takes the family name `bigbrotr.status.<part>/1`; no other rename of a command renames a document (`rebuild` prints `bigbrotr.maintain.rebuild/1`, `relay check` prints `bigbrotr.relay.probe/1`). [api.md#res-status](api.md#res-status) owns every field, those of the first screen among them: `seen`, `traffic`, `alerts_ended`, the history fields and the role state `paused`.

The document of the first screen above:

```
$ bigbrotr status --json
{ "format": "bigbrotr.status/1", "bigbrotr": "0.5.0", "as_of_ms": 1810626000000,
  "verdict": { "state": "ok", "reason": null, "value": null, "fix": [] },
  "setup": [ { "id": "heartbeat", "state": "off",
               "fix": ["write the URL into the secret file secrets/heartbeat_url", "bigbrotr config env",
                       "docker compose up -d"] } ],
  "config_hash": "5e1d07c2", "config_error": null, "config_applied": true, "not_applied": [],
  "generated_current": true, "config_fix": [],
  "schema": { "postgres": 9 }, "collects": true, "runs_census": true,
  "roles": {
    "collect": { "state": "running", "config_applied": true, "since_ms": 1810096800000, "heartbeat_age_s": 4, "held_by": null,
      "relays": { "live": 1642, "beyond_live_budget": 0, "beyond_traffic": 0, "connecting": 0, "first_dial": 0, "first_dial_s": null, "spent": 0, "backoff": 158, "paused": 9, "refusing": 3,
                  "history": 1812, "history_done": 1211, "history_begun": 598 },
      "ingest": { "events_per_s": 34.7, "received_per_s": 336.0, "dedupe_hit_share": 0.996, "repeated_bodies_share": 0.0002 },
      "governor": { "credit_share": 1.0, "parts_max": 87, "merge_pool_share": 0.31, "wanted": 12408, "delayed_inserts": 0 },
      "history": { "received_events": 1911402733, "received_bytes": 1204118000000, "bytes_per_s_1h": 4810000.0,
                   "reached": "2024-03-01", "held_by": "bandwidth",
                   "waits": { "asked": 214, "host_pace": 96, "host_pace_at_key": 41, "hourly_connections": 12,
                              "relay_wait": 138, "memory": 0, "sockets": 141,
                              "credit": 0, "own_fault": 0, "own_fault_clock": 0, "own_fault_path": 0 },
                   "days_left": 9, "end": "bandwidth", "present": null },
      "bottleneck": "sockets", "auth_clock_off_s": null },
    "census": { "state": "running", "config_applied": true, "since_ms": 1810096800000, "heartbeat_age_s": 7,
      "last_check_ms": 1810625280000, "last_round_ms": 1810625700000, "clock_offset_s": 0,
      "relays": { "up": 1682, "down": 127, "unknown": 3, "refusing": 3,
                  "addresses": 1240, "addresses_cdn": 61 } },
    "maintain": { "state": "idle", "config_applied": true, "since_ms": 1810096800000, "heartbeat_age_s": 9,
      "next": [ { "job": "backup", "at_ms": 1810633800000 }, { "job": "backup_verify", "at_ms": 1810635600000 } ],
      "keep": null, "text_index": null, "rank": null, "migration": null,
      "waiting": [], "waits_for_space": null, "statistics_held_by": null, "refetch": null } },
  "stored": 857204118,
  "seen": { "events": 857204118, "relays": 1688, "since_ms": 1801563120000,
            "events_today": 1204113, "events_yesterday": 3011870 },
  "sightings": { "count": 8301557004, "count_at_most": null, "relays": 1688, "first_seen_ms": 1810113101000,
                 "last_seen_ms": 1810598289000, "span_s": 485188, "as_of": "2027-05-17", "so_far_ms": null,
                 "missing": {} },
  "imported": null,
  "prune": null,
  "traffic": null,
  "network": null,
  "lag": { "admit_s": 0.03, "epoch_s": 2.0, "chain_s": 0.31, "derived_s": 0.9, "live_p95_s": 1.9 },
  "disk": { "used_bytes": 412004118000, "free_bytes": 3190000000000, "volume_bytes": 3604000000000,
            "refuse_bytes": 31000000000, "collection_guard_bytes": 41300000000, "history_guard_bytes": 51700000000,
            "days_to_history_guard": 2241 },
  "memory": { "collect": { "used_bytes": 2100000000, "limit_bytes": 3307502686 },
              "clickhouse": { "limit_bytes": 6954299809 },
              "postgres": { "limit_bytes": 268435456 } },
  "backup": { "target": "s3", "last_ok_ms": 1810615200000,
              "verify": { "cycle_done": 41, "cycle_total": 112, "last_failure_ms": null,
                          "last_proven_ms": 1809589200000, "unproven": 0 } },
  "notify": { "on": true, "last_sent_ms": null, "last_error": null },
  "heartbeat": { "on": false, "last_sent_ms": null, "last_error": null },
  "alerts": [], "alerts_ended": [], "warnings": [], "pending": [], "wrong_values": [],
  "links": { "self": "/v1/status" } }
```

Release: v0.2 (collect lines, `status collect`, `status history`, `status disk`), v0.3 (the first screen: verdict, `setup`, every role, `seen`, `history`, `traffic`, disk, backup, alerts with those that ended, notify; `status relays`, `status census`, `status backup`), v0.6 (serve line)

<a id="relay"></a>
## relay

The registry and its rules (URL rules v1, candidates, validation, aliases, state and health) are in [census.md](census.md). State words: `active`, `dormant`, `alias`, `blocked`; health words, only inside `active`: `up`, `down`, `unknown`; a candidate is `waiting` or `expired`. A relay that refuses this installation is shown as such, never as `down`. Every count of relays carries the count of their distinct addresses, CDN addresses apart ([census.md#reading](census.md#reading)), on a terminal with `-v`.

`relay list` reads the registry (PostgreSQL), the per-relay status row of collect and the statistics tables. Every column and the footer are fields of `bigbrotr.relays/1` ([api.md#res-relays](api.md#res-relays)):

Screens: [relay/list.txt](../../crates/bigbrotr/screens/relay/list.txt), [relay/list.120.txt](../../crates/bigbrotr/screens/relay/list.120.txt), [relay/list-detail.txt](../../crates/bigbrotr/screens/relay/list-detail.txt), [relay/list-empty.txt](../../crates/bigbrotr/screens/relay/list-empty.txt).

A terminal of 96 columns adds `SEEN 30D` (`18,204,118`), one of 120 columns `ON NO OTHER 2026-11` (`3.1 % (of 1,294 covering)`), and one of 140 columns `REACH` (`97.1 %`, the reachable share of `stats relay-reach`), each with a sentence under the footer that says what the column counts. `relay list -v` prints under each relay its [facts of a choice](api.md#relay-facts), those that `relay show` has on the lines `keeps`, `access`, `writes` and `declared`. A pipe has every column at any width, then four with the same facts: what the relay asks for, what it did with a write, what it keeps and the number of authors that declare it; and `--json` every field. The mark of a relay is that of its health while it is `active` (`●` up, `◐` up with failed checks in the last 24 h, `○` down, `◌` unknown), and the line under a `◐` says them ([census.md#failing](census.md#failing)); a relay that is `dormant`, `blocked` or an `alias` has `○`, and one that refuses this installation `◌` in `relay show`.

`CLASS` is the relay class found by `relay check` (`live`: the relay gives no history). `OPEN P50` is `open_p50_ms` (it is not a round trip): the median of the census `open` checks of 24 h, TCP connect to upgrade, from this installation. `SEEN 30D` (`events_30d`) and `ON NO OTHER` (`seen_on_no_other`) read the statistics and coverage tables, so they are `—` (null) before v0.4. `ON NO OTHER` always carries its denominator `relays_covered`; `relay show` splits it by whether the author declares the relay. When `relays_covered / relays_collected` or `weighted_share` of that month is below `low_coverage_ratio`, the header reads `ON NO OTHER 2026-11 (low coverage)`: the flag is month-wide, never per relay, and the number is never hidden ([statistics.md#coverage](statistics.md#coverage)). The footer prints `matching` and the `counts` above 0, and names the command that has each count and the addresses; health counts are `bigbrotr status census`.

Filters and order use the words of the API: `--scope collected|known`, `--state`, `--health`, `--network`, `--nip` (tested where a test exists, else declared, [census.md#checks](census.md#checks)), `--software`, `--requires auth|payment`, `--writes <words>` (what the relay did with the event of the write probe, the words of `writes.word`: `kept,stored`), `--q <text>`, `--country <code>` (v0.5), `--sort events_30d|relay|open_p50_ms|last_check_ms` (a value of `--sort` is the name of a field), from v0.5 `--sort unexplained_share` (the `unexplained` removals as a share of the ids audited in the last complete month, highest first; relays that are not audited last), and from v0.10 `--sort reachable_share` (`reach.reachable_share`, highest first; relays not measured last), `--limit`, `--cursor`. From v0.4 `--format csv` prints the rows of the page as CSV: its header is the field names (a file for programs), never the titles. From v0.6 `--count-by state|health|network|country` prints the counts of the matching relays by that word (`bigbrotr.relay_counts/1`) in place of the list. The aliases are `--scope known --state alias`: they have no flag of their own, and from v0.4 the last line of the list names that form. `--health down` and `--socket <state>` show the socket columns instead (socket state, attempts, next attempt, last error or last refusal; examples, `--socket refused` among them, in [collect.md#backoff](collect.md#backoff)). `-q` prints only URLs; outside a terminal the table is tab-separated with no header; `--json` prints a `bigbrotr.relays/1` page, the body of `GET /v1/relays` with the same filters.

```
$ ./bigbrotr relay list --health down -q
wss://relay.example.net
$ ./bigbrotr relay list --json | jq -c '{format, n: (.items | length), counts, next}'
{"format":"bigbrotr.relays/1","n":100,"counts":{"collected":1482,"known":21604,"paused":9,"refusing":3,"candidates":1184,"aliases":27,"addresses":{"collected":1103,"collected_cdn":58,"known":11870,"known_cdn":476}},"next":"eyJrIjpbMzgyMDQxMTcsIndzczovL3JlbGF5LmV4YW1wbGUuY29tIl0sImYiOiIzYTllNWMxN2QwYjJmODQ2In0"}
```

`relay list --candidates` prints the queue of the URLs that are found and not validated, in the order of the URL: the URL, the network, the source, `waiting` or `expired`, the attempts, the next attempt and the reason of the last failure ([census.md#validation](census.md#validation)). A candidate is not a relay, so the page is a document of its own, `bigbrotr.candidates/1`, and a filter or a sort of relays beside `--candidates` exits 2. The number after the rows counts the whole queue.

Screen: [relay/list-candidates.txt](../../crates/bigbrotr/screens/relay/list-candidates.txt).

`--socket <states>` (`probe`, `connected`, `backoff`, `refused`, `spent`, `revisit`) and `--health down` alone ask about the socket of collect, so they print its columns in place of `CLASS` and what follows it; the two examples are in [collect.md#backoff](collect.md#backoff).

`relay show` gives everything known about one relay, and what collect does with it now. Its first sentence says how the relay is and how it is read. The line `relay` carries the URL and the relay number, the number that logs and notifications print in place of a URL ([security.md#logs](security.md#logs)); the number is also a way to name the relay ([Grammar](#grammar)), so it is printed with no thousands separator. Its last two lines, after `more:`, name the other views of the same relay, a whole command on each: `bigbrotr stats relay <relay>` and `bigbrotr relay show <relay> -v`. The document is `bigbrotr.relay/1` ([api.md#res-relay](api.md#res-relay), content fixed by [census.md#reading](census.md#reading)) with two more keys, which `GET /v1/relays/{relay}` does not have. `now` is the row that collect writes for the relay, read from PostgreSQL ([flow.md#status](flow.md#status)), `null` for a relay that collect does not read or has not read yet. `collect` has the state of collect, the age of its last tick, what holds a late one and `auth_clock_off_s`, the same as `status` ([flow.md#late-role](flow.md#late-role)), and `live` and `now` are of that tick; it is `null` for a relay that collect does not read, and while no collect has given a tick. While collect does not run, is late or waits for the disk, the first sentence says so in place of `Nothing to do`, with the command to go on. The rate, the history of the day, the failed attempts, the next one and the last error are lines of `live`; the budgets of the host, the spot checks, what the relay serves, the invalid events, the silences, the read pauses, the cold rows and the ids that wait for a body stand under `-v`. From v0.6 `relay show <relay> --nip11` prints the versions of the NIP-11 document of the relay (`bigbrotr.nip11/1`).

Screens: [relay/show.txt](../../crates/bigbrotr/screens/relay/show.txt), [relay/show-detail.txt](../../crates/bigbrotr/screens/relay/show-detail.txt), [relay/show-new.txt](../../crates/bigbrotr/screens/relay/show-new.txt), [relay/show-login.txt](../../crates/bigbrotr/screens/relay/show-login.txt), [relay/show-login-refused.txt](../../crates/bigbrotr/screens/relay/show-login-refused.txt), [relay/show-login-clock.txt](../../crates/bigbrotr/screens/relay/show-login-clock.txt), [relay/show-down.txt](../../crates/bigbrotr/screens/relay/show-down.txt), [relay/show-spent.txt](../../crates/bigbrotr/screens/relay/show-spent.txt), [relay/show-no-collect.txt](../../crates/bigbrotr/screens/relay/show-no-collect.txt), [relay/show-late.txt](../../crates/bigbrotr/screens/relay/show-late.txt), [relay/show-cdn.txt](../../crates/bigbrotr/screens/relay/show-cdn.txt), [relay/show-unblocked.txt](../../crates/bigbrotr/screens/relay/show-unblocked.txt).

| Line | Field of `bigbrotr.relay/1` | From |
|---|---|---|
| relay | `relay`, `relay_id`, `network`, `class` | v0.3 |
| state | the sentence of the relay ([census.md#sentence](census.md#sentence)): `state` (with `alias_of` and `alias_at_ms` for an alias), `health`, `failing`, `down_since_ms`, `refused`; for a relay that is down `seen_up_by` | v0.3 |
| discovered | `discovered` | v0.3 |
| aliases | `aliases` | v0.3 (the list is empty until aliases exist, v0.4) |
| twin | `twin`, only when it is not `null` | v0.3 |
| live | `live` (`socket`, `sockets`, `session`, `since_ms`); `now` (`live_rate`, `attempts`, `next_attempt_ms`, `last_error`, `seen_on_no_other`) | v0.3 |
| host, spot checks, serves, invalid, silence, reading, cold, wanted, written | the rest of `now`, with `-v` | v0.3 |
| the first sentence, for a relay that asks for a login | `refused.login_ms`, and `auth`: whether `[collect] auth` is `"on"`, so that collect answers it | v0.5 |
| received | `received` (`last_24h`, `total`, `rejected`, `announced`), and the open sessions with no number yet, "not counted yet" (`open_sessions`) | v0.3 |
| refusals | `refused.by`, with the words `login`, `rate`, `payment` and `blocked` that are not 0 | v0.6 |
| history | `collection.history` | v0.3 |
| collection | `collection.events_30d`, `collection.seen_on_no_other`, `collection.arrived_first` | v0.4; `arrived_first` v0.10 |
| removals | `collection.removals`, by cause; "not audited" when `audited` is 0; `deleted` in its word where the requests are not known ([statistics.md#not-known](statistics.md#not-known)) | v0.5 |
| keeps, access, writes, declared | `keeps`, `access` with `dm_without_auth`, `writes`, `declared_by`: the [facts of a choice](api.md#relay-facts), each in its word when it was not measured; `keeps` has each kind that the relay drops sooner than the rest | v0.5 |
| reach | `reach`: the reachable share, the days measured, the place in its network | v0.10 |
| checks | `latest.open` (with `phases_ms`, `family`), `latest.read` | v0.3 |
| latency | `latency` | v0.3 |
| rounds | `open_success` | v0.3 |
| asked | `asked`, only when it is not `null`: what this installation asked of the relay on this UTC day; with refusals, their answers by count: `3 refusals (429 × 2, notice_slow × 1)` | v0.3 |
| refused, limited, pace | `refused`, `limited`, `pace`, in the exact text of [census.md#reading](census.md#reading), only when they apply | v0.3 |
| nip11, ssl, dns · http, net · geo | `latest.nip11` (with `declared_nips`, `limitation`, the errors in words; a field over 4,096 bytes is said to be so, [census.md#nip11-rules](census.md#nip11-rules)), `tested_nips`, `latest.ssl`, `latest.dns`, `latest.http`, `latest.net`, `latest.geo`; for an address in the CDN ranges `dns · http` adds "behind CDN <provider>" and `net · geo` prints the ASN as "edge network" | v0.5 |
| alerts | `alerts` | v0.3 (`SeenOnNoOtherHigh`, `ListedRelayDown`); census facts v0.5 |

For an alias the document holds `alias_of` and no measurements, and so does the text. `alias_of` is the decided target, and `alias_at_ms` the time of that decision, on the line under the sentence. The relay map counts the sightings of the alias under the target while the target is not an alias; when the target later becomes an alias itself, under the end of the chain, the first relay that is not an alias, and under the alias itself for a cycle or a chain over 8 steps ([census.md](census.md), "No alias points to an alias when it is decided"; [data.md#canonical](data.md#canonical)). The document has no field for that end, so the text names the target with that condition; `bigbrotr relay show <target>` shows the next step, and the `aliases` line of the end lists the alias. A relay that refuses, one whose host is paused, one whose new connections fail and one that is dormant each have their lines too. A URL that a discovery named and the census has not checked is no relay yet: `relay show` says so, exits 4 and gives `bigbrotr relay check <url>`.

Screens: [relay/show-alias.txt](../../crates/bigbrotr/screens/relay/show-alias.txt), [relay/show-blocked.txt](../../crates/bigbrotr/screens/relay/show-blocked.txt), [relay/show-closed.txt](../../crates/bigbrotr/screens/relay/show-closed.txt), [relay/show-paused.txt](../../crates/bigbrotr/screens/relay/show-paused.txt), [relay/show-limited.txt](../../crates/bigbrotr/screens/relay/show-limited.txt), [relay/show-dormant.txt](../../crates/bigbrotr/screens/relay/show-dormant.txt).

The text after the state is the one sentence of the relay ([census.md#sentence](census.md#sentence)). In a run of refused rounds it says since when the relay refuses this installation in place of its health, and the `refused` line below says what that means: "waiting (rate limit)" for a run shorter than 7 days, "refuses this installation" from then on ([census.md#refusals](census.md#refusals)). Under the sentence of a `down` relay stands how many other monitors see it up ([census.md#seen-by](census.md#seen-by)): 0 of them points to the relay, a few of them to the network of this machine.

`--sessions` lists the relay's sessions, newest first, as a `bigbrotr.sessions/1` page (the body of `GET /v1/relays/{relay}/-/sessions`). `--checks` lists its checks, newest first, as a `bigbrotr.checks/1` page (the body of `GET /v1/relays/{relay}/-/checks`), with `--type`, `--since` and `--until`; it is the CLI path of the 30-day health trend of the relay page ([web.md#relay](web.md#relay)). At v0.3 and v0.4 the page holds the `open` and `read` checks; from v0.5 every check. `WINDOW` is in `created_at`. A terminal of 96 columns adds `MISSING` to the sessions, one of 120 columns `ACCESS` and `TOOK`.

Screens: [relay/sessions.txt](../../crates/bigbrotr/screens/relay/sessions.txt), [relay/sessions.120.txt](../../crates/bigbrotr/screens/relay/sessions.120.txt), [relay/checks.txt](../../crates/bigbrotr/screens/relay/checks.txt).

`relay add` creates a candidate (`source = operator`) and makes its first validation attempt at once ([census.md#validation](census.md#validation)). A candidate that passes enters the registry as `active`; the next pass of the census makes its [alias test](census.md#alias-test), which can turn it into an `alias`. With a list in `[collect] relays`, collect does not read the registry for new relays: the line of a relay that is not on the list says `not read: the file names its relays`, also of one that was known already, and the command prints the line to add to the file. Exit 3 when at least one URL was rejected.

```
$ ./bigbrotr relay add 'wss://Relay.Example.org/' wss://nos.lol https://relay.example.com
✓ wss://relay.example.org   candidate (operator) · validation passed · the census measures it · not read: the file names its relays
· wss://nos.lol             already known: relay 17, active
✗ https://relay.example.com rejected: scheme must be ws or wss (R1)
1 added · 1 known · 1 rejected
! collect reads [collect] relays in bigbrotr.toml, a list of 100 URLs. To collect this relay,
  add this line to that list:
    "wss://relay.example.org",
  then: bigbrotr config env && docker compose up -d
$ echo $?
3
```

`relay normalize` prints the canonical form and the URL rules that applied, each in words with its number (`lower case (R2) · no final slash (R7)`); the example is in [census.md#url-rules](census.md#url-rules).

`relay block` stops collection and census checks of a relay at once; its past rows stay. A URL that is not in the registry gets a `blocked` row, so discovery skips it. Only the user blocks and unblocks; `relay unblock` keeps the id: a relay that was `active` is `active` again, and collect connects to it at its next read of the registry; any other one is `dormant`. The census checks both at once ([census.md#cadence](census.md#cadence), "Unblocked"). The answer says which of the two asks it next (`next` of `bigbrotr.relay.unblock/1`: `collect` or `census`), or why nothing does: `not_listed`, `[collect] relays` is a list without it; `network_off`, `[collect] networks` does not hold its network; `not_running`, the role that would ask it does not run. Until that check every surface says "unblocked, being checked", or of a relay that nothing measures that its health is not measured ([census.md#sentence](census.md#sentence)). `--confirm` takes the host or the canonical URL of the relay, in `relay block` and in `relay alias` alike; `--dry-run` prints the lines above the prompt, reads the engines, changes nothing and exits 0. The sockets and the copies of those lines are the ones that `relay show` prints. A block that `--confirm` names reads and writes PostgreSQL alone, so a relay can be blocked while ClickHouse does not answer. A URL in a command that a text gives to copy is in quotes when a shell would read one of its characters.

```
$ ./bigbrotr relay block wss://spam.example.net
Block wss://spam.example.net (relay 9114, active, up)?
collect closes its 2 sockets at its next registry read.
census stops checking it; nothing new is stored from it.
Its 12,881 copies in all sessions stay in the record.
Type the host to confirm: spam.example.net
✓ wss://spam.example.net · relay 9114 · blocked (was active)
  collect closes its sockets at its next registry read
  undo: bigbrotr relay unblock wss://spam.example.net
$ ./bigbrotr relay block wss://spam2.example.net < /dev/null
error: relay block changes what is collected and needs a confirmation
nothing was changed; not on a terminal, so run:
ways forward:
    bigbrotr relay block wss://spam2.example.net --confirm=spam2.example.net
$ echo $?
2
```

`relay alias <url> --of <url>` makes the first address an alias of the second relay, inside the scope of an alias ([census.md#scheme-pair](census.md#scheme-pair)): both on the same endpoint (scheme, host and port), or the address on `ws` port 80 and the target on `wss` port 443 of the same host; `relay alias <url> --none` makes it a relay of its own again. The aliases of the first address keep it as their target: the relay map counts them under the new target, and after `--none` under the first address again ([census.md#alias-test](census.md#alias-test)). It is a user decision, written as a state transition with the reason `operator` like `relay block`, and it writes no row of the record: the next day pass writes a new version of the relay map, and `maintain` counts again what the changed addresses of that day touch in the relay statistics ([census.md#relay-identity](census.md#relay-identity), [data.md#canonical](data.md#canonical)). It asks for the address on a terminal and needs `--confirm=<url>` in a script, because it changes what the counts say. A target outside that scope (another host, another port, or a `ws` target for a `wss` address), or a target that is itself an alias, exits 2; a URL that is not in the registry exits 4 ([census.md#life-cycle](census.md#life-cycle)).

Screens: [relay/alias.txt](../../crates/bigbrotr/screens/relay/alias.txt), [relay/alias-none.txt](../../crates/bigbrotr/screens/relay/alias-none.txt). On a terminal the question names both relays, their numbers and states, and how many copies of the address count under the target from the next relay map.

```
$ ./bigbrotr relay alias wss://nos.lol --of ws://nos.lol --confirm=wss://nos.lol
error: in a scheme pair the target is the wss address: bigbrotr relay alias ws://nos.lol --of wss://nos.lol
nothing was changed
ways forward:
    bigbrotr relay alias ws://nos.lol --of wss://nos.lol
$ echo $?
2
```

The version is the one that the next day pass writes. When the loaded map holds the decision already (an undo before that pass), the answer says that the counts say it already, with the loaded version. `--json` prints the document `bigbrotr.relay.alias/1`: `relay`, `relay_id`, `state` and `was` (the states after and before), `alias_of`, `map_version` and `map_loaded` (false: the next day pass writes that version). A refusal that the two URLs show comes before the question; the others are judged in the transaction of the decision. When ClickHouse does not answer, nothing is written, because the command cannot say the version.

`relay check` and `relay sync` print what collect does for one relay; examples in [collect.md#class](collect.md#class) and [collect.md#relay-sync](collect.md#relay-sync). `relay check` tests one relay now, and it is the one command that does: it makes every check of the census once and prints it ([census.md#checks](census.md#checks)), then finds the class of a relay whose connection opened. It stores no check: a row of `checks` counts for the health of a relay only in a round whose [canary](census.md#canary) passed, and the census makes such a round of each relay by itself. `relay sync` takes one window: `--month`, or `--since` with `--until`. `relay add` (its validation), `relay check` and `relay sync` open their connections through the same per-relay and per-host connection budget as the roles: they read the host pause and count their connections and requests in the same PostgreSQL columns, so the total holds across the roles and the CLI ([collect.md#limits](collect.md#limits)). They write no `checks` row. `relay check` reaches a relay as collect does: over the proxy for an `.onion` one when `networks` holds `"tor"`, with the kinds of the file, and with the identity key for a relay that asks for a login when `[collect] auth` is `"on"`. `relay add` and `relay check` name the contact of `[identity]` in their requests, so an error in `bigbrotr.toml` ends them with exit 2 before a connection.

Release: v0.2 (`check` with the class), v0.3 (`sync`; a relay by its host or its number, `list`, `show` with `live`, `received`, `alerts`, `--sessions`, `--checks`; `add`, `normalize`, `block`, `unblock`), v0.4 (`SEEN 30D`, `ON NO OTHER`, `relay alias`, `--format csv`), v0.5 (the census checks of `check`, every check in `show` and `--checks`, the `removals` line, `--sort unexplained_share`, NIP-11), v0.6 (`--count-by`, `--nip11`)

<a id="census"></a>
## census

`status census` prints the census loop (the last `open` and `read` checks, the next ones), the registry counts by state and health with their addresses, the relays waiting (rate limit) and those that refuse this installation, the `limited` rounds, the counts per network, the vantage, the last 24 hours of discovery, the write probe, publication with the number of `active` relays that it does not announce, and with `-v` the canary; the file gives the canary pool, so a file with an error ends it with exit 2. The files in the containers of collect and maintain do not say what the census publishes, so it exits 2 there too. `relay discover` (v0.5) runs one discovery pass of the census over the stored events now, from the `cli` service, and prints what it found and wrote; `--since D` reads the insert days from D on again; `--dry-run --since 24h` writes nothing and prints what each source found, the URLs the rules rejected and the per-event and per-host caps. Both outputs, and the document `bigbrotr.status.census/1`, are fixed in [census.md#reading](census.md#reading) and [census.md#sources](census.md#sources).

Release: v0.3 (`status census`), v0.5 (`relay discover`, the full status)

<a id="event"></a>
## event

`event` answers "do you have this event, from which relays, since when?" in three blocks: the event, where it was seen, and where its absence is proven. It accepts hex, `note1…`, `nevent1…`, `naddr1…`, `kind:pubkey:d` and the short id of a row of `query`, `c25bcd77…ea93`, or the first 8 characters or more of an id: with two stored events that have it, the command names them and exits 2. A coordinate (`naddr`, `kind:pubkey:d`) gives the current version of that addressable or replaceable event, with the number of its stored versions (`versions` of `bigbrotr.event/1`, "current version of 3", and with no other one "current version, the only one stored"); the older ones carry `marks.replaced` ([data.md#current-state](data.md#current-state)).

The text is a rendering of `bigbrotr.event/1` and of the first page of its `bigbrotr.event_relays/1` (the relays that served or announced it, one row per sighting), and nothing more ([api.md#res-event](api.md#res-event), [api.md#res-event-relays](api.md#res-event-relays)). It leads with the author's own write relays, the comparison a person has in mind, then one line for each of the four words `served`, `announced`, `absent`, `unknown` over the collected relays at one instant ([data.md#presence](data.md#presence)). `unknown` is printed with its split by reason (`unknown_by_reason`).

Screens: [event/event.txt](../../crates/bigbrotr/screens/event/event.txt), [event/event.120.txt](../../crates/bigbrotr/screens/event/event.120.txt), [event/every-presence.txt](../../crates/bigbrotr/screens/event/every-presence.txt), [event/deleted.txt](../../crates/bigbrotr/screens/event/deleted.txt), [event/scan.txt](../../crates/bigbrotr/screens/event/scan.txt).

A terminal of 96 columns adds the column `after created_at` (`< 2 s`, `+4.1 s`). The lines under `unknown` explain the reasons that hold a relay: `removed: the window was removed (prune, keep)` and `restricted kind: relays serve this kind only to a party, so absence is never claimed`, with its page of the documentation, are the two others. In a pipe the content is whole and each tag is a field. Where collect had read no relay at that instant, as with a record that came by import alone, no 0 stands for an answer: `which relays had it: not collected`, with the reason, is in the place of the four lines, and `--relays` says it before its rows ([event/imported.txt](../../crates/bigbrotr/screens/event/imported.txt)).

"Absent" is proof: an `ok` history session covered that moment and did not have the event, or (from v0.5) a later audit found it gone. "Unknown" is not, and it carries one reason; a window removed by `prune` or `keep` is `unknown` with the reason `removed` ([data.md#presence](data.md#presence)). `method` is `live` or `req` (the relay served the bytes), `neg` (the relay listed the id in a NIP-77 set: announced), or `import` (shown as "imported", never as a local observation). "after created_at" is `delay_ms`, given for `live` sightings only, printed "< 2 s" under 2 s: `created_at` has whole seconds and client clocks differ by seconds. A session proves absence at its end, so the line `absent` says "at the last check" and `--relays --presence absent` gives each relay's date (`absent_as_of_ms`). The write-relay line reads the author's kind 10002 version that held at `created_at`, among the versions stored here ([statistics.md#write-relay-span](statistics.md#write-relay-span)). The line `absent` has `gone`, the relays that served the event and hold it no more, with its removal causes (`○ absent    61 · at the last check · gone 1: unexplained 1`): the causes that hold a relay, in the order of [statistics.md#removal-causes](statistics.md#removal-causes), a comma between them ("gone 3: retention 2, unexplained 1"); "gone 0" when no relay is; "deleted not collected" where the requests to delete are not known and can be the cause. With `provenance = "off"` for the period the block reads "provenance not recorded in this period"; after `--scan`, which reads the event only, "provenance not read: a scan gives the event only". From v0.4 the last line gives the references: `cited by 2 notes · reactions 14 · reposts 1 · zaps 0`. "cited by notes" counts kind 1 events that tag the id, mentions and quotes included.

`--at <time>` gives the presence at an earlier instant (a time value, [api.md#time-values](api.md#time-values); the API parameter `at`); the default is now. `--relays` gives the page `bigbrotr.event_relays/1` ([api.md#res-event-relays](api.md#res-event-relays)), one row per collected relay: `--presence <list>` takes the four words (the default is `served,announced`), and `--relay <relay>` gives the one row of that relay, whatever its word, and exits 4 for a relay that collect does not read; with `--json` it prints that page. Before the rows of a terminal stands one line with the relays of each word, as `presence` of the page has them, and the words that were not asked: `served 0, announced 0, absent 0, unknown 1 (not asked 1); --presence unknown for the others`; in a pipe with no row the line of [the empty list](#empty) has it. Under each relay, and in a pipe as the last field of its row, stands what proves the word: each sighting of a relay that has the event ("live 2027-05-14 08:58:22.104", with "auth" after the method when the session was logged in, and "by" the alias URL when it came by one), the proof of an `absent`, the reason of an `unknown`. The first screen is the absent relays of [api.md#res-event-relays](api.md#res-event-relays): a later audit found the event gone from the first (v0.5), and an `ok` session covered its time on the second without it. In the text the word for a relay that stopped serving the event is `gone` (`presence.gone`, `gone_by_cause`), a mark reads `deletion requested 2026-12-01` (`marks.deletion_requested`), an imported sighting reads `imported (import 3)` from `import_id`, and the name of a replaceable or addressable event is its `coordinate`.

Screens: [event/relays-absent.txt](../../crates/bigbrotr/screens/event/relays-absent.txt), [event/relays.txt](../../crates/bigbrotr/screens/event/relays.txt).

The third proof (v0.5) is a retention horizon ([api.md#res-event-relays](api.md#res-event-relays)): the audit session found that the relay holds nothing with `created_at` in `[t_from, t_min)`, or nothing of the event's kind, and the event's `created_at` is in that range. Its proof prints `t_min` to the second, as the `created` line prints `created_at`, because the event and the horizon can fall on the same day: "served req 2026-11-28 17:05:02.118, below the horizon 2026-11-29 00:00:00 of session 81711502 (retention)". The part up to the comma is the first of the relay's `sightings` that served the event before the removal; a relay that never served it (`absent`, not `gone`) has none, and the part is left out: "below the horizon 2026-11-29 00:00:00 of session 81711502 (retention)". A horizon of the event's kind alone names it, as the relay can hold older events of other kinds: "below the kind 1 horizon 2026-11-29 00:00:00 of session 81711502 (retention)".

`--raw` prints the signed event as one JSON line that any Nostr tool can verify. For a `lean` or `meta` event `--raw` refuses (exit 2), because the stored row no longer matches its id; `--json` gives the row. `event` reads the configuration file, which says what the marks and the citations can know here, and goes on beside one with an error ([Rules](#file-with-an-error)); `--raw` and `--relays` hold nothing of it and do not read it.

Screen: [event/coordinate.txt](../../crates/bigbrotr/screens/event/coordinate.txt).

```
$ ./bigbrotr event ba72499bfa121e836b2ac15726ee7d6b0af6ab13c38e92cae0d15057b159987f
✗ not found: no event with this id in the record.
  the record holds 100 relays, history from 2026-11-14 (since = 180 days) · kinds per [collect.kinds]
  id index complete to 09:41:12 (lag 3 s)
  an event of a skipped kind, or of a removed period, is never found.
$ echo $?
4
$ ./bigbrotr event ba72499b…   # during an index rebuild
error: cannot answer now: the id index is being rebuilt after a restore (62 %, about 40 min left).
The record may hold this event. Retry later, or search the record directly (slow):
  bigbrotr event ba72499b… --scan --since 2027-01-01
$ echo $?
1
```

`--json` prints `bigbrotr.event/1`, the body of `GET /v1/events/{id}`; the whole document, with the event of this excerpt, is in [api.md#res-event](api.md#res-event), and this file keeps no second copy. An excerpt:

```
$ ./bigbrotr event 9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b --json | jq -c '{provenance, sightings, presence}'
{"provenance":"all","sightings":{"rows":27,"first_seen_ms":1795874591412,"first_live_ms":1795874591412,"by_method":{"live":10,"req":15,"neg":2}},"presence":{"at_ms":1796812937104,"relays":1482,"served":24,"announced":2,"absent":1204,"gone":1,"unknown":252,"gone_by_cause":{"retention":0,"superseded":0,"deleted":0,"expired":0,"unexplained":1},"unknown_by_reason":{"not_asked":230,"refused":14,"not_provable":8,"restricted_kind":0,"removed":0}}}
```

Release: v0.3 (`--at`, `unknown_by_reason`); v0.4 (marks, references, `--relays` with `--presence` and `--relay`); v0.5 (`gone`, `gone_by_cause`, the retention proof)

<a id="author-coverage-query"></a>
## author, coverage, query

`author` prints `bigbrotr.author/1`, the summary of one author ([api.md#res-author](api.md#res-author)); the list of the author's events is `query` with an `authors` filter.

Screens: [author/author.txt](../../crates/bigbrotr/screens/author/author.txt), [author/one-time-key.txt](../../crates/bigbrotr/screens/author/one-time-key.txt).

The screen is the document of [api.md#res-author](api.md#res-author). A line of a fact that the document does not have is not printed. From v0.10 the line `counts` has the measured counts of the key with their insert day, `followers` the followers gained and lost, with "only the kind 3 versions this installation stored count", and `rank` the rank with its run, or the words of `rank_state` in its place ([web.md#states](web.md#states)): the counts stay. The `writes to` lines are the outbox check: of the events of the last 90 days that the relay had to hold, those seen on it, or the reason why there is no share. A part that is `null` for a known cause stands on the line `missing` with its word ([web.md#states](web.md#states)). A terminal names the first 10 kinds, the 5 newest months and the first 5 relays of `found on`, with the number of the others; a pipe has all. `-q` prints the npub.

`query` takes a NIP-01 filter (JSON) and runs it through the query core with the request budget of the API. It prints the events newest first, with `--limit` and `--cursor`. With no `until` the list ends 15 minutes after now, as over HTTP ([api.md#newest](api.md#newest)), a terminal has that end under the rows, and when events are dated later the first page says on stderr how many, with the filter that prints them; the cursor is bound to the filter and carries no meaning for the reader, as in the API. `--sort arrived_ms` walks by arrival instead (epoch number, then id), so a script that follows new data with `--cursor` also gets the events with an old `created_at` that history finds; `--arrived-since` and `--arrived-until` start and end that walk at an instant ([api.md#arrival](api.md#arrival)). A page that the budget ended before it was full says so with the time that it read down to, on a terminal before its cursor and in a pipe on stderr; `--all` goes on without a word. A page by arrival that is not at the end of the data says how far behind it is, and names `bigbrotr export` for a whole copy. `--count` prints how many events of the filter are stored here, on a terminal and on stderr of a pipe with how many relays were read for the time that was asked, and with `--cite` how to cite it, or a `missing` line that says why there is no citation (`cite: over budget`), instead of the events, a `bigbrotr.count/1` document ([api.md#counts](api.md#counts)); with `--by day|month|kind` it prints a row for each UTC day, UTC month or kind too, and in a pipe these rows alone. A filter of which nothing can be known says why in place of the rows and of the number, in a pipe on stderr: its kinds are not stored, or nothing is found by a tag that stored events of a kind can have lost. When something is found by such a tag, the rows stand with a line that there can be more, the number is "at least 12", and both name the kinds ([statistics.md#untagged](statistics.md#untagged)). `--json` prints a `bigbrotr.events/1` page, the body of `POST /v1/events/query` with the same filter. Over budget it exits 2 with the estimate and the fields to add, as the API's `query-too-broad` error (a retry without a change fails again); an invalid filter exits 2. The filter is one JSON argument or the flags of the GET parameters, never both (exit 2): `--ids`, `--coordinates`, `--authors`, `--kinds`, `--tag <letter>=<value>` (repeatable), `--since`, `--until`, `--month`, `--relay`, `--sort created_at|arrived_ms`, `--arrived-since`, `--arrived-until`, `--limit`, `--cursor`, `--all`, `--count`. In a JSON filter the keys are `coordinates` and `sort`. The fields of a filter and the values of `--sort` are those of the event list ([api.md#res-events](api.md#res-events)); a value of `--sort` is the name of a field. The text has no column that no field of `bigbrotr.events/1` holds (the count of relays comes with `--with relays`), and a page asked by `--ids` or `--coordinates` ends with `not found: <n> ids, <n> coordinates` from `not_found`, the part that is not zero. With `--with relays` a page has at most 100 rows.

Screens: [query/events.txt](../../crates/bigbrotr/screens/query/events.txt), [query/relays.txt](../../crates/bigbrotr/screens/query/relays.txt), [query/arrival.txt](../../crates/bigbrotr/screens/query/arrival.txt), [query/short.txt](../../crates/bigbrotr/screens/query/short.txt), [query/skipped.txt](../../crates/bigbrotr/screens/query/skipped.txt), [query/untagged.txt](../../crates/bigbrotr/screens/query/untagged.txt).

A row begins with the id of the event, which `event` takes, and its author: in a pipe both whole, the author as `npub1…`; on a terminal both short, the first 8 and the last 4 characters. A terminal of 96 columns adds the column `LEVEL`, and by arrival one of 120 the column `CREATED`; a pipe has every column. The content is the last column and the one that a narrow terminal cuts first; `event` prints it whole. With `--with relays` the column `RELAYS` before it is the number of relays on which the event was seen, `—` where provenance was off when it arrived; `--json` has each relay with its method and its first time ([api.md#res-events](api.md#res-events)).

`coverage` reads the coverage tables `coverage_month` and `coverage_span` ([statistics.md](statistics.md)), the same core function as `GET /v1/coverage` ([api.md#res-coverage](api.md#res-coverage)), with the same filters: `--by relay|month`, `--relay`, `--network`, `--state`, `--method`, `--status`, `--since`, `--until`, `--month`, `--limit`, `--cursor`. `--json` prints a `bigbrotr.coverage/1` page.

Screens: [coverage/month.txt](../../crates/bigbrotr/screens/coverage/month.txt), [coverage/month-detail.txt](../../crates/bigbrotr/screens/coverage/month-detail.txt), [coverage/first-day.txt](../../crates/bigbrotr/screens/coverage/first-day.txt), [coverage/relay.txt](../../crates/bigbrotr/screens/coverage/relay.txt), [coverage/one.txt](../../crates/bigbrotr/screens/coverage/one.txt).

The columns are the fields of `bigbrotr.coverage/1` with `by=month`, and they add up to `relays_collected`. The words are those of the presence reasons: `refused` and `not_asked` mean the same on both resources ([api.md#res-coverage](api.md#res-coverage)). What each word means stands under the table with `-v`; without it one line says that a relay that was not asked is unknown. A month whose `relays_covered / relays_collected` or `weighted_share` is below `low_coverage_ratio` (0.8) has a line "low coverage" under its row, with the weighted share. Without `--by month` the command prints one row per relay, with the part of the asked time that was covered and the refusals; under it how far back its history is and whether that goes on ([api.md#history](api.md#history)), and its newest windows. A pipe has the history in a column, and all the windows in the last one. An answer with one relay has a row for each of its methods under that of the relay. A pipe has the shares of the document in place of the percent.

Release: v0.4

<a id="stats"></a>
## stats

`stats` answers questions from the statistics tables ([statistics.md](statistics.md)). The views are named by the question, with the names of the API resources, one JSON document per command ([api.md#res-stats](api.md#res-stats)); the storage tables behind them can change. Every answer carries its coverage (the denominator it rests on) and its cut, so it can be cited and read again later.

| Command | Question | API resource | From |
|---|---|---|---|
| `stats events` | how many events, by day or month, and by kind, NIP or family | `/v1/stats/events` | v0.4 |
| `stats replication` | on how many relays the events of a month were seen holding at any time; `--count-by held_at_last_audit\|content_groups` for the other counts | `/v1/stats/replication` | v0.4; `held_at_last_audit` v0.5 |
| `stats authors` | keys that signed an event, per day, week and month, one-time keys apart | `/v1/stats/authors` | v0.4 |
| `stats cited` | the events that the most different authors replied to, quoted, reacted to, reposted or zapped on one insert day: `--day` (the same as `--as-of`; the last closed day if none is given); `--reference reply\|quote\|reaction\|repost\|zap` counts one kind of reference; `--only stored` leaves out the events that are not in this record | `/v1/stats/cited` | v0.8 |
| `stats delay` | how long after `created_at` an event first arrives (live only), by kind; late first live arrivals by class | `/v1/stats/delay` | v0.5 |
| `stats deletions` | deletion and vanish requests and how many stored events they mark | `/v1/stats/deletions` | v0.4 |
| `stats overlap` | which relays hold the same events: Jaccard and containment per pair | `/v1/stats/overlap` | v0.4 |
| `stats relay <url>` | the statistics of one relay | `/v1/stats/relays/{relay}` | v0.4; the `arrival_delay` and `removals` parts v0.5; `reach` v0.10 |
| `stats author-volume` | how many authors signed an event of a kind, a NIP or a family in a month, and the share of the most active | `/v1/stats/author-volume` | v0.4 |
| `stats summary` | the headline numbers over time: the first and the last value shown for each period, and what changed | `/v1/stats/summary` | v0.4 |
| `stats` | every question with its meaning and its headline now | `/v1/stats` | v0.4 |
| `stats arrival-spread` | arrival spread across relays, live only, by band of k | `/v1/stats/arrival-spread` | v0.8 |
| `stats spot-checks` | answers to spot checks: "announced, not served" and "claimed absent, served by id", two shares | `/v1/stats/spot-checks` | v0.8 |
| `stats deletion-compliance` | what relays that received a deletion request did with its targets | `/v1/stats/deletion-compliance` | v0.8 |
| `stats no-holder-left` | events that no audited holder still has | `/v1/stats/no-holder-left` | v0.8 |
| `stats selective-absence` | author-selective absence, with its denominators and the other explanations | `/v1/stats/selective-absence` | v0.8 |
| `stats relay-reach` | the reachable share and the latency from this installation, never one score | `/v1/stats/relay-reach` | v0.10 |
| `stats relay-census` | how many relays each ended day had, or how many have each value of one fact, with `--by` and `--scope` | `/v1/stats/relay-census` | v0.5 |
| `stats one-group` | the events that were seen on the relays of one host, one country, one software alone; with `--by` the groups of one property | `/v1/stats/one-group` | v0.5 |
| `stats zaps` | receipt amounts (unverified) by month; by receiver (`p`), zapped event (`e`) or stated sender (`P`) with `--target-type`, of one key or event with `--target` | `/v1/stats/zaps` | v0.10 |

The second statistics set of v0.5 (`delay_first`, `relay_lag`, `relay_removal_month`) fills `stats delay` and the parts of `stats relay` that read it ([api.md#res-stats](api.md#res-stats)).

Screens: [stats/stats.txt](../../crates/bigbrotr/screens/stats/stats.txt), [stats/first.txt](../../crates/bigbrotr/screens/stats/first.txt), [stats/first-day.txt](../../crates/bigbrotr/screens/stats/first-day.txt), [stats/stats-detail.txt](../../crates/bigbrotr/screens/stats/stats-detail.txt), [stats/events.txt](../../crates/bigbrotr/screens/stats/events.txt), [stats/events-recent.txt](../../crates/bigbrotr/screens/stats/events-recent.txt), [stats/events-ranked.120.txt](../../crates/bigbrotr/screens/stats/events-ranked.120.txt), [stats/events-detail.txt](../../crates/bigbrotr/screens/stats/events-detail.txt), [stats/events-cite.txt](../../crates/bigbrotr/screens/stats/events-cite.txt), [stats/question-first-day.txt](../../crates/bigbrotr/screens/stats/question-first-day.txt), [stats/events-month.txt](../../crates/bigbrotr/screens/stats/events-month.txt), [stats/compare.txt](../../crates/bigbrotr/screens/stats/compare.txt), [stats/compare.120.txt](../../crates/bigbrotr/screens/stats/compare.120.txt), [stats/replication.txt](../../crates/bigbrotr/screens/stats/replication.txt), [stats/authors.txt](../../crates/bigbrotr/screens/stats/authors.txt), [stats/author-volume.txt](../../crates/bigbrotr/screens/stats/author-volume.txt), [stats/cited.txt](../../crates/bigbrotr/screens/stats/cited.txt), [stats/delay.txt](../../crates/bigbrotr/screens/stats/delay.txt), [stats/deletions.txt](../../crates/bigbrotr/screens/stats/deletions.txt), [stats/events-left-out.txt](../../crates/bigbrotr/screens/stats/events-left-out.txt), [stats/replication-left-out.txt](../../crates/bigbrotr/screens/stats/replication-left-out.txt), [stats/author-volume-left-out.txt](../../crates/bigbrotr/screens/stats/author-volume-left-out.txt), [stats/delay-left-out.txt](../../crates/bigbrotr/screens/stats/delay-left-out.txt), [stats/deletions-left-out.txt](../../crates/bigbrotr/screens/stats/deletions-left-out.txt), [stats/overlap.txt](../../crates/bigbrotr/screens/stats/overlap.txt), [stats/relay.txt](../../crates/bigbrotr/screens/stats/relay.txt), [stats/summary.txt](../../crates/bigbrotr/screens/stats/summary.txt), [stats/rebuilding.txt](../../crates/bigbrotr/screens/stats/rebuilding.txt), [stats/not-stored.txt](../../crates/bigbrotr/screens/stats/not-stored.txt), [stats/arrival-spread.txt](../../crates/bigbrotr/screens/stats/arrival-spread.txt), [stats/arrival-spread-one.txt](../../crates/bigbrotr/screens/stats/arrival-spread-one.txt), [stats/arrival-spread-first.txt](../../crates/bigbrotr/screens/stats/arrival-spread-first.txt), [stats/spot-checks.txt](../../crates/bigbrotr/screens/stats/spot-checks.txt), [stats/deletion-compliance.txt](../../crates/bigbrotr/screens/stats/deletion-compliance.txt), [stats/no-holder-left.txt](../../crates/bigbrotr/screens/stats/no-holder-left.txt), [stats/selective-absence.txt](../../crates/bigbrotr/screens/stats/selective-absence.txt), [stats/relay-reach.txt](../../crates/bigbrotr/screens/stats/relay-reach.txt), [stats/reach-not-measured.txt](../../crates/bigbrotr/screens/stats/reach-not-measured.txt), [stats/relay-census.txt](../../crates/bigbrotr/screens/stats/relay-census.txt), [stats/relay-census-all.txt](../../crates/bigbrotr/screens/stats/relay-census-all.txt), [stats/one-group.txt](../../crates/bigbrotr/screens/stats/one-group.txt), [stats/one-group-country.txt](../../crates/bigbrotr/screens/stats/one-group-country.txt), [stats/zaps.txt](../../crates/bigbrotr/screens/stats/zaps.txt), [stats/zaps-receivers.txt](../../crates/bigbrotr/screens/stats/zaps-receivers.txt).

The answers are documents of [api.md#res-stats](api.md#res-stats). A text is its items, then a line for each fact that changes how they are read: `missing` with its words; `period` when the command named no start, the last 30 days or the last 12 months ([api.md#res-stats](api.md#res-stats), "Which periods an answer holds"), with the command that gives all under it; and `complete`, the last insert day with the relays covered of the last month, by its name when the answer has others (the percent is the share weighted by events), after a line that names the months of low coverage. `-v` adds `meaning`, what is counted and among what, and the coverage of each month, or of each month and kind for `replication`. A ranked answer (one period, the largest number first) has from 100 columns, when it takes no other column its room, a bar beside its first number; the first page of a walk says it for all of them. A page with more after it has bars only when its order is by that number, as that of `cited` and of `events --sort events` is: in any other a later page can have a larger one, so `author-volume` has none there. `cited` names its one insert day, `no-holder-left` that other relays may still have the event, and `relay` that its list of days has the last 30. `selective-absence` prints the other causes of a missing event before its first number, always. `events on` is the distribution of one item, by the number of relays, as `by events` is by the events that an author signed and `delay` by the time to the first live arrival: with more items in the page only `--json` has it. `HALF IN` and `95 % IN` are the ends of the buckets that hold the median and the 95th percentile, `early` for a first arrival before `created_at`; `LATE` counts the first live arrivals of 1 h and more, by class in `late`. <a id="cite"></a>`--cite` prints how to cite the answer, for `stats` and for `query --count`; `-v` and `--json` always have it. The line has one format, owned by [api.md#cut](api.md#cut); it ends with the command that gives the same answer again. On a terminal it stands on its own lines, broken between two words, first where a part ends: the lines joined by a space are the field, and no word of it is cut.

A pipe has the items alone, tab-separated and bare, so a script reads one form; what stands under them on a terminal goes to stderr there, one line for each fact, with `--cite` the citation whole on the last one (`-q` leaves all of it out). `stats relay` and `stats selective-absence` have more than one list: the first column of a pipe names the part. The pair of `stats overlap` stands under its numbers.

`stats` with no question has one line for each: its name and the question in words, the number of the last month, and the change on the month before. The questions whose answer is a list stand under them. `missing` says of a question, or of its number alone, why it is not there ("delay: not recorded"; in the first week the arrival spread names the insert day of its first rows), and `complete` how far the tables are counted. `-v` adds what each question counts.

<a id="first-day"></a>**Before the first counted day** nothing is wrong, and no table or job is named: `stats`, each question, `coverage` and `rank` say when the first full day is counted, with the hour and how long it is until then ([api.md#first-count](api.md#first-count)), and the command that counts what is stored now (`bigbrotr query '{}' --count --by kind`), and exit 0. A pipe has these lines on stderr. With `--json`, with `--format csv` and with `-q` in a pipe, where no text says it, a question that has no document yet prints the problem and exits 1: a script did not get what it asked for. So does `-q coverage` in a pipe, which has no line to print. A question of whole months says the same until the first of the months that it asks for is counted: when that can be at the earliest. Tests: `stats::the_first_day`, `stats::the_first_month`.

`stats summary` has one line for each headline and period: the last value shown and its day, the first one where it is another, then what moved behind the numbers (`revised`, `coverage`). In a pipe the values are those of the document, and `stats` has one row for each question: the question, the first day of the period, the number, the change, the last insert day, the field, the theme and the sentence; the unit, the first value, its day and the coverage of a headline.

Flags, with the words of the API parameters: `--since` and `--until` (days or months of `created_at`; `--since all` for every period), `--month` (one month: `--month 2026-11` equals `--since 2026-11 --until 2026-11`), `--kinds`, `--relay <url>`, `--period day|week|month` (where the question has periods), `--count-by` (replication), `--as-of <insert day>`, `--limit N` (items per page, default 100, maximum 500, as in the API), `--cursor`. A flag of a question that does not take it exits 2. `--as-of` gives the answer as it was with that insert day as the last one included, exact for the per-period tables, also after a rebuild ([api.md#cut](api.md#cut)); `stats authors`, `stats overlap` and `stats replication --count-by held_at_last_audit|content_groups` keep only their last state, so `--as-of` there exits 2 with the problem `cut-not-kept` ("this question is not kept per insert day: it keeps only its last state"), which names the SQL recipe or the block of `/docs/methods` that says how the question is counted, as the API's `422 cut-not-kept` ([api.md#errors](api.md#errors)). `stats deletions` and `stats relay` take `--as-of`: their parts from per-period tables are exact, and `targets` and `marked` are those that the job counted at the end of that day. "not kept per insert day", the word of `missing`, stands for these two on a day with no count of its own, and with an `--as-of` before the current cut for `seen_on_no_other`, `overlap` and (v0.10) `reach`: the `--as-of` of the current cut, the one in their `cite`, gives every part ([api.md#cut](api.md#cut)). The `cite` line starts with the source and says "as of insert day" (`Example Observatory (npub1…) · bigbrotr 0.4.0 · replication 2026-11, kinds 1 · as of insert day 2026-12-09 · …`, [api.md#cut](api.md#cut)); when the months of `stats overlap` or of `stats replication --count-by content_groups` were counted on different days, it says "as of insert days" with the first and the last, and the text prints the day of each month, the `as_of` of its items. `stats` with no question prints the statistics index, `bigbrotr.stats/1`; `stats summary` prints the headline numbers over time (`bigbrotr.stats.summary/1`); `--compare previous|year` adds the value of the other period and the change, printed with both values in the column `CHANGE` (`+4.0 % on 2026-10 (56.0 M)`; below 100 columns a table keeps beside it only the number that it is of), with one line `change` for the months whose coverage is not that of the other period, or for the days, weeks or kinds of a month when the others have the same, and in a pipe as four columns (the change, the other period, its value, `coverage_changed`); it is refused on `overlap` and on every other question with no number for it; and `--format csv` prints the rows of the page as CSV ([api.md#res-stats](api.md#res-stats)).

`stats overlap` takes two read parameters, the start values of [statistics.md#overlap](statistics.md#overlap): `--group-containment` (0.99) and `--group-min-shared` (10,000 events). `--relay-a <relay> --relay-b <relay>` (both or neither) ask for one pair, the `relay_a` and `relay_b` of [api.md#res-stats](api.md#res-stats): the stored item of the pair for each month, or "not in the stored set" with SQL recipe 13 for a month of `not_stored`; a month whose direct count for `--relay` does not fit the budget prints the same. `--largest N` (2 to 1,000) leaves the pairs of the N relays with the most events of each month, and `--sort events` puts the most shared events of one month first; `stats arrival-spread`, `stats deletion-compliance` and `stats selective-absence` take `--sort events` too, for the kinds and numbers of relays with the most events, and for the most told or expected ones. A page holds 12 months at most, whatever `--limit` says, so `--since all` can need `--cursor`. A pair of relays of one month joins one group when both of its containments are at least `--group-containment` and it shares at least `--group-min-shared` events. The groups are the connected components of these pairs; the output prints their number as "distinct content groups". A pair contained only one way prints "the events of A are also on B": a small relay whose users' clients also write to a large relay is contained in it with no copy between the two.

The read parameters of v0.8 and v0.10 are flags with the same words ([api.md#res-stats](api.md#res-stats)): `--min-answers`, `--author-share`, `--relay-share`, `--days`, `--min-checks`, `--network`; `stats spot-checks` also takes `--sort not_served_share|served_share|relay`, the `sort` of the API. The month tables of v0.8, `relay-reach`, `relay-census` and `one-group` keep only their last state: `--as-of` there exits 2, as for `stats overlap`. `stats relay-reach` has a window that ends now, so it takes `--days` (1 to 366) and no `--since`, `--until` or `--month`; those of `stats spot-checks` are the days in which the relays were asked.

The texts of these questions. `stats cited` has under each event its author and the start of its text, or "not in this record", and before them how many of its authors stand in the ranking, where the day was counted with one ("371 ranked"); a pipe has that number after the one of the authors. `stats arrival-spread` has one row for each month, kind and number of relays (`2`, `3-4`, `5-9`, …, `50+`): `HALF IN`, `95 % IN` and `ALL IN` are the ends of the buckets of the median, the 95th percentile and the largest spread, and `spread` the histogram of a page with one row. `stats spot-checks` has two lines under each relay, one for the ids that it announced and one for those that it said not to have, each with its own share; a share of too few answers is "fewer than 20 answers", in a pipe too, never 0. `stats deletion-compliance` has a dash under `STILL SERVED` where no check asked the relay for a target. `stats selective-absence` prints the other explanations of a missing event before its first number (in a pipe on stderr), then for each relay and kind the counts, what the relay states of itself, and the first three authors that stand out, with the number of the others; `--json` and a pipe have each of them. `stats relay-reach` prints "not measured" for a relay with too few checks, `OPEN` and `READ` as medians beside the share and never in it, and from 110 columns the time that nothing judged and the time that the relay refused. `stats relay-census` prints `OF`, the relays of which the fact is known, beside each count, and says that one relay can have several values. `stats one-group` prints `ON ONE RELAY`, which no property changes, and `NOT KNOWN`, the events of the relays of which the property is not known. On a terminal both leave out the column that `--by` makes the same in each row; a pipe has every column, `of_events` last. A month that is not recorded has one row of dashes, and `missing` names it.

`stats zaps` says two things before its first number: that a receipt is a claim of its publisher and proves no payment, and which share of all the receipts that count in the period the 10 largest signers signed, also above the rows of one target (in a pipe on stderr). An amount is in sats on a terminal, to the last millisatoshi (`1,234.567`), and in a pipe the whole number of millisatoshi of the document, whose unit a line on stderr names. The classes that are in no sum follow the median, each with its count, then the sats of `self` and `receiver_signed`: of the months whole a terminal of 80 columns has the first two classes, one of 104 columns each count and one of 150 columns everything; with a target the first class comes at 104 columns, each count at 120 and everything at 180. A pipe has every column, the type and the target too (`—` in a month whole). Of a target a terminal shows the short form of the `npub1…` or of the id, and its whole form from 230 columns on; a pipe and `--json` have 64 hex characters. Under the rows stands once, also after the pages of `--all`, that whom the receipts stored without their tags name and what they state is not known, then each month that has some with their number; such a month with nothing else that was asked has a row of dashes ([api.md#res-stats](api.md#zaps-unknown)).

`--json` prints the document of the resource with the same filter. A table that is being rebuilt answers with its last good state and exits 0; the text prints "rebuilding since T; numbers as of D" and the document carries `rebuilding` ([api.md#res-stats](api.md#res-stats)). `stats replication`, `stats overlap` and `stats relay` count sightings: a month in `not_recorded` has no number, as a month of `stats arrival-spread`, `deletion-compliance`, `no-holder-left` and `selective-absence` whose item says `not_recorded`, and one line names these months with "not recorded" ([api.md#res-stats](api.md#res-stats)). The states of [web.md#states](web.md#states) hold for every command: the same case prints the same words ("not recorded", "not collected", "not audited", "not measured by this installation", "not yet: after the next count", "not kept per insert day"), read from the same source as `/v1/meta` or from the `missing` field of the document. Rows removed by `prune` or `keep` stay counted: statistics count what was observed ([prune](#prune)); a removed import is the exception (`prune --import`). After a rebuild, the answers that read the entity tables (`relay_span`, `author_kind`, `author_relay`: `author`, for example) cover only the months still in the record ([statistics.md#rebuild](statistics.md#rebuild)). Only `stats relay` prints a month for it, "since <month>": the field `since`, the month of the oldest event that `relay_span` has of the relay ([api.md#res-stats](api.md#res-stats)).

From v0.4, `stats events` and `stats author-volume` take `--by kind|nip|family|all`, `--family <list>` and `--sort start|events`; every question with a comparison takes `--compare previous|year`; and every `stats` command that prints items, and `relay list`, take `--format csv`, one page unless `--all` is given, with one line on stderr when more follows ([api.md#res-stats](api.md#res-stats)). `stats summary` takes `--name <list>`, `--since`, `--until`, `--month` and `--as-of` ([api.md#res-stats-summary](api.md#res-stats-summary)).

Release: v0.4; the second set v0.5; the analytics questions v0.8; `relay-reach` and `zaps` v0.10

<a id="rank"></a>
## rank

`rank` prints the ranking of the newest converged run, the document of [api.md#res-rank](api.md#res-rank): `rank` the keys by position (`--min-rank`, `--limit`, `--cursor`, `--all`), `rank <pubkey>` one key, and `rank --from <key>` the personalized PageRank from that key over the graph of the same run, estimated by 1,000,000 walks (`bigbrotr.rank_estimate/1`; `--limit` up to 1,000). A key is hex, `npub1…` or `nprofile1…`.

Screens: [rank/rank.txt](../../crates/bigbrotr/screens/rank/rank.txt), [rank/first-day.txt](../../crates/bigbrotr/screens/rank/first-day.txt), [rank/from.txt](../../crates/bigbrotr/screens/rank/from.txt).

A rank is the opinion of the seeds, so the run stands before any key: its number, insert day and passes, the seeds and their names (the first 3 on a terminal), and its graph (`nodes`, those with a stored list, those with no out-edge, `edges`). An estimate has its `meaning`, the run and the number of its walks there. A terminal of 80 columns shows the position, the rank and the whole key; a wider one the name that the holder of the key gives, cut where it does not fit, then the score and the followers ([api.md#declared-name](api.md#declared-name)). A pipe has the rows alone, tab-separated and with every column, and the rest goes to stderr, one line for each fact, once.

`rank --from` reads the graph from ClickHouse for its one answer, as `serve` does once per run: a graph of 50 million edges is some seconds (estimate), and a terminal says that it is read. What it needs is counted before the read against the same bound as in `serve`, `memory` / 16 ([config.md#shares](config.md#shares)). The same key and run print the same keys and scores, whatever the machine.

With no `[rank] seeds` both forms exit 4 with "no ranking: set [rank] seeds, for example your own key", the steps, and the page of the guide on the ranking (`setup#rank`). With seeds and no converged run, with a graph over the memory bound, or while the ranking is computed anew after a restore, they exit 1 with `rank-unavailable`, its `state` and the seconds to wait ([api.md#errors](api.md#errors)); before the first counted day the text says when that is ([stats](#first-day)). A key outside the graph exits 4 with "not in the graph of run N". A ranking keeps its last state only: `--as-of` exits 2 with `cut-not-kept`.

Release: v0.10

<a id="kinds"></a>
## kinds

`kinds` prints the kind registry of the build ([data.md#kind-registry](data.md#kind-registry)) with the level at which this installation stores each kind: `bigbrotr.kinds/1` ([api.md#res-kinds](api.md#res-kinds)). It reads the configuration and no engine, so it answers while they are down. `--kinds <list>` asks for some kinds, also for one that no line names (`—`); `--family <list>` keeps the lines of some families; the two do not go together.

Screen: [kinds/kinds.txt](../../crates/bigbrotr/screens/kinds/kinds.txt).

`KEPT` is the storage level, `skip` for a kind that is not collected. A terminal of 100 columns or more also shows the marks of a kind; a pipe always has them.

Release: v0.4

<a id="sql"></a>
## sql

`sql` connects as the read-only user `reader` (ClickHouse settings profile `bb_reader`) and prints a table. Without a query it opens the ClickHouse client. Public counts go through the exact `bb.*` views; a plain `count()` on the record tables is wrong while unmerged rows exist. The SQL reference starts with one page, "question → view", with the statistics views first and the scan views marked "slow: always with kind and a time range" ([api.md#sql-views](api.md#sql-views)). From v0.4 `sql --dry-run "<query>"` prints the estimate of the query and does not run it.

```
$ ./bigbrotr sql "SELECT kind, level, count() AS events FROM bb.event
               WHERE kind IN (0, 1, 7, 9735) AND created_at >= toUnixTimestamp(now()) - 86400
               GROUP BY kind, level ORDER BY events DESC"
connected as reader to clickhouse:8123 · profile bb_reader · data as of 2027-05-13 08:00:04Z
kind  level  events
   7  full   781442
   1  full   402118
9735  full    88310
   0  full    41226
4 rows · 0.3 s · read 1,430,000 rows, 41 MB
```

The first line names W of collect with its date: the text is rendered from the document alone, with no clock, so it cannot leave the date out for today. A number column aligns right. The table shows the first 1,000 rows (a terminal shows a few screens); past them `sql` reads no more, and a last line names the shown rows, the rows of the answer and the forms that give them all (on stderr with `-q`). Off a terminal `sql` prints one JSON object per row (JSONL), the same objects as the items of `--json`. `sql` prints the rows as they come, and JSONL, `--json` and `--out` write them as they come, so its memory does not grow with the rows of the answer.

With `--dry-run` the text is a row per table that the query would read, the sums, the limits of `bb_reader`, and, when the query reads all the events or all the sightings, a last line that says what to add ([api.md#sql-limits](api.md#sql-limits), "The cost before the run"):

```
$ ./bigbrotr sql --dry-run "SELECT kind, count() FROM bb.event GROUP BY kind"
connected as reader to clickhouse:8123 · profile bb_reader · data as of 2027-05-13 08:00:04Z
table            rows         parts  marks
bigbrotr.events  433,120,004     41  52,880
would read 433,120,004 rows (parts: 41, marks: 52,880) · the statement did not run
limits of bb_reader: max_execution_time 600 s · max_memory_usage 4 GB · max_result_bytes 1 GB
slow: add a kind and a created_at range
```

A query whose subqueries ran for the estimate has one more line, `its subqueries read 5,682 rows for this estimate`. `-q` keeps the tables and the line `slow`. `--dry-run` needs a query and takes no `--out` (exit 2, nothing written). A query that ClickHouse does not estimate exits 1 with `sql-failed`: a syntax error, two statements, a table that `reader` may not read, or a statement that is no `SELECT`.

A query over the `bb_reader` limits fails with the ClickHouse error and exit 1. Every error that ClickHouse gives for the statement (a limit, a write that `reader` has no grant for, a syntax error) exits 1 with the problem `sql-failed` (status 422), whose detail is the engine's text. For a person it is one line, the words of the engine with the position (`error: Syntax error: failed at position 16 (x) (line 3, col 2): x y`); its code and the list of what its grammar takes there come with `-v`. ClickHouse copies values into its errors, so on a terminal the detail shows its control characters as visible escapes ([security.md#output](security.md#output)). A timeout adds the hint of [api.md#sql-limits](api.md#sql-limits). `sql` exits 2 with the problem `sql-refused` (status 400) when it cannot run as asked: `ch_reader` breaks the file rules of [security.md#secrets](security.md#secrets) or ClickHouse refuses the login of `reader`, the statement chooses the form of its own answer (a `FORMAT` clause, or one of the settings `default_format`, `format`, `output_format` and `framing_output_format`), the statement has no result set to write to `--out`, the folder of `--out` does not exist, or, without a query, no `clickhouse` program is on `PATH`; then the fix is the command that opens the client in the ClickHouse container and asks for the password: `docker compose exec clickhouse clickhouse client --user reader --database bigbrotr --ask-password`. A write of the file of `--out` that fails for another cause, a full disk first, exits 1 with the problem `sql-out-failed` (status 507) and the fix "free space where the file goes, then run it again"; Ctrl-C while `--out` runs exits 130 and says that nothing was written to the file. In both cases the file that was there stays as it was and no new file is left. The client opens as `reader` on its native port, with the password in its environment, never in an argument. `sql` finds a statement that chooses the form of its answer before it runs it: it asks ClickHouse, as `reader`, for the canonical text of the statement (`formatQueryOrNull`, a query that reads no table), and a statement whose text has the clause or sets one of the four settings is never sent to run. So the parser of ClickHouse finds the choice, in any spelling and for any format, the one that `sql` asks for included; the same words in a literal, a comment, a name or the value of another setting refuse nothing, and a literal may hold bytes that are not UTF-8. The four settings are the ones of ClickHouse 26.8 that change the form of an answer (measured: of its 84 settings with a text value, set to the name of a format and of a framing, no other one changes it): `output_format` and `format` win over a `FORMAT` clause, `default_format` over the form that `sql` asks for, and `framing_output_format` puts the answer in packets. One of them in the `SETTINGS` clause of a subquery, or with the value `DEFAULT`, changes nothing and is refused too. A `SET` of one is accepted and holds for nothing: each `sql` is one request.

`--json` prints a `bigbrotr.sql/1` document: `{"format", "ok", "items", "next": null}`, one item per row, its keys the columns in the order of the query. A value keeps every digit and every byte. A number is the number that ClickHouse writes in JSON, with every digit of a UInt128 or a Decimal(38, 9), at the top and inside an Array, a Map or a Tuple; `nan` and `inf` are `null`, as ClickHouse writes them in JSON. A FixedString, such as a binary id of the raw tables, is the hex of its bytes, as the ids of the `bb` views. Any other string that is not UTF-8 is `\x` and the hex of its bytes (`unhex('00ff')` gives `"\\x00ff"`), and so is a UTF-8 string that starts with `\x` (the text `\xff` gives `"\\x5c786666"`), so each text gives its bytes back. The answer does not name the type of a value of a `Variant` or of a `Dynamic`: in a `Variant` a string is a FixedString when no other type of the variant writes a string (a `Variant(FixedString(32), UInt64)`), and a FixedString in a `Dynamic`, or beside a `String`, a `Date` or another type written as a string, is a string. The JSON is ASCII: every other character is a `\u` escape. `--out x.parquet` or `--out x.csv` writes the rows to a file; the format follows the extension, and CSV text cells are made safe for spreadsheets ([security.md#output](security.md#output)); a number keeps its sign. Every text cell and every column name is in double quotes, and `NULL` is a bare `\N`, as ClickHouse writes CSV; a number and a boolean are bare. So a CSV reader gets each text cell as `sql` wrote it: the empty text and the text `\N` are not `NULL`, and the spaces at the ends of a text stay (ClickHouse and PostgreSQL read an empty bare cell as `NULL`, and ClickHouse cuts the spaces around a bare cell). Parquet is ClickHouse's own output: an `Enum8` reads back as `String` from the file alone, because Parquet keeps the names of an enum and not their numbers. The file is written beside the target and renamed at the end, so a statement that fails leaves no file and the file that was there. With `--out` the text is one line, `wrote 10,000 rows to x.parquet · 1.2 MB`, and `--json` adds `out` (`path`, `rows`, `bytes`) to a document with no items. With `--dry-run` the document has `estimate` and no items.

Agents read through the official ClickHouse MCP server with the `reader` user; the documentation shows the setup. It inherits every limit of `bb_reader`.

Release: v0.3; `--dry-run` v0.4

<a id="import"></a>
## import

One command, `import <path>`, and the path says the form: a folder with a `MANIFEST.json` is an export folder; a file is JSONL (plain or `.zst`) and needs `--source <name>`; any other path exits 2 and names both forms. Every imported event goes through the same admission as collection: levels from `[collect.kinds]`, dedupe, and for every `full` row the id computed again and the signature verified. A `lean` or `meta` row of an export folder cannot be verified (its content or its tags are not there, so its id cannot be computed again): it is imported as the source states it, and the output and the `imports` row count it as "not verifiable" ([data.md#import](data.md#import)). A rejected row goes to `rejects/<N>.jsonl`, never to the record. Each import gets a number N in `imports` ([data.md#import](data.md#import)), and every sighting it writes carries `src = N`: an import is never counted as a local observation, never changes a local `first_seen`, and is shown as "imported". `prune --import N` removes one import in one step ([prune](#prune)). Import streams start only when the governor has credit, so live collection never slows down, and each block is on disk before it counts.

| Path | Source | Sightings | From |
|---|---|---|---|
| a folder with `MANIFEST.json` | a folder written by `export` on another installation, Parquet or JSON lines, private or `--public` | as exported: the relay URL of each sighting (through the URL rules) and its method, with `src = N` | v0.4 |
| a file, with `--source <name>` (1 to 64 lower-case letters, digits, `.`, `_` and `-`, a letter or a digit first) | any file of signed NIP-01 events, one per line | on a placeholder relay `import:<name>` (network `import`), method `import`, `src = N`; relay counts and public views leave network `import` out | v0.4 |

```
/srv/bigbrotr $ ./bigbrotr import ./export-staging
source    export folder · 27.0 GB · MANIFEST.json ✓
          from observatory
          written by bigbrotr 0.4.0 (3f9c2ab)
          signed ✓ by the key
          npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg
          events 41,220,318 · sightings 402,881,940 · relay URLs 2,310
import    number 1 · every row gets src = 1 · shown as imported, never
          as local
relays    2,310 URLs through the URL rules:
          2,071 new here, 239 known here
          2 conflicts: the registry here wins, the report lists them
checks    every full event: id computed again, signature verified
          failures go to rejects/
          lean and meta rows: imported as the source states them,
          counted as not verifiable
stays     in the folder: 5,120,004 sessions, 1,204,331 transitions,
          41,876 rows of retention, 903,220 samples, 10,442,871 checks,
          the statistics; to read them there: duckdb -init views.sql
pace      starts only when governor credit is high;
          live collection is never slowed
disk      needs about 30.5 GB in ClickHouse · free 2.3 TB
          (estimate: record 25.7 GB, indexes and statistics 4.8 GB)
stop      safe: the same command goes on and writes only missing rows
relays    2,310 rows
events    17,312,534 / 41,220,318 · 42 %
events    41,220,318 rows
sightings 402,881,940 rows
no relay  20,108,441 / 41,220,318 · 48 %
no relay  41,220,318 events looked at
counts    the sightings of this import
```

```
/srv/bigbrotr $ ./bigbrotr import ./export-staging   # again, after it finished
✓ nothing to do: this folder (manifest sha256 7d1e…09c2) is import 1,
  finished 2027-05-13 in 2 h 51 min.
  events 41,220,318 = manifest ✓
  sightings 402,881,940 = manifest ✓
  rejected 0 · not verifiable 1,904,227
  --again reads it all and writes only missing rows
  (a replay repeats work, never a row)
  to undo it: bigbrotr prune --import 1
```

```
/srv/bigbrotr $ ./bigbrotr import ./archive-2024.jsonl.zst --source archive-2024
source    archive-2024.jsonl.zst · 2.1 GB compressed
          one NIP-01 event per line
import    number 2 · sightings go to import:archive-2024
          (network import), method import, src = 2
checks    every event: id computed again, signature verified
          failures go to rejects/
levels    1,931,204 events without the content, 1,018 events not stored:
          the levels of [collect.kinds] here
pace      starts only when governor credit is high;
          live collection is never slowed
disk      needs about 2.7 GB in ClickHouse · free 2.3 TB
          (estimate: record 2.1 GB, indexes and statistics 674.9 MB)
stop      safe: the same command goes on and writes only missing rows
events    9,882,410 lines
counts    the sightings of this import
! jsonl:archive-2024 is import 2 · 14 min 2 s
  not ok    wrong rows were left out
  new       3,103,208 stored
            full 2,211,090 · lean 640,118 · meta 252,000
  known     6,776,751 already in the record
  skipped   1,018 of a skip kind or pruned by name: counted, not stored
  invalid   1,433
            id mismatch 1,201
            bad signature 232
            → rejects/2.jsonl
  sightings 9,879,959 with src = 2
  levels    1,931,204 events without the content, 1,018 events not
            stored: the levels of [collect.kinds] here
  report    imports/2.json
  to undo it: bigbrotr prune --import 2
$ echo $?
3
```

Every line ends in exactly one counter (3,103,208 + 1,018 + 6,776,751 + 1,433 = 9,882,410); an event over `max_event_size` has a counter of its own, `too large`, whose line stands only when there is one. A command that cannot finish does not start: the disk check runs before the first row.

**A stop and a repeat.** Ctrl-C ends the command after the block that it writes at that moment, and a second Ctrl-C ends it at once. A stop, or an error on the way, leaves the blocks that were written whole. The same command goes on after the last of them, under the same number, and adds its counts to those of the first part; one with `--again` too, which starts at the first row only when the run before it has ended. An import of a folder that stopped before a `prune --import` of another run starts at the first row too, under the same number, with new counts ([data.md#prune-import](data.md#prune-import)). A source is known by the SHA-256 of its manifest, or by that of the file with its `--source`: when the run of that source has ended, the same command reads nothing and prints `nothing to do`, with the exit code of the run. A line of progress comes at the end of each phase, and each 10 s within one; after the rows of a folder the phase `no relay` looks at each of its events for a sighting, and gives one that has none to the relay of the import ([data.md#import-pseudo-relay](data.md#import-pseudo-relay)), and `counts`, the last phase of every import, is one statement with no progress; the relays that are new here enter in groups of 500, each whole or not there. A source over 1 GB has a line `reads` before the plan: the sums, the footers and the levels are read once first. `--again` after the end keeps the report and the rejected rows of the run before it: the second reading writes `imports/<N>.2.json` and `rejects/<N>.2.jsonl`, the third `.3`.

**Rejected rows.** A line of `rejects/<N>.jsonl` is a JSON object: `row`, the number of the row or of the line, from 1; `reason`, a word of [collect.md#verification](collect.md#verification), or for a sighting that is wrong in itself one of [data.md#own-folder](data.md#own-folder); `raw`, the row of an event as it was read; and `file` for a folder. A line of a file is at most `max_event_size` + 1 KiB, as a message of a relay ([config.md#event-size](config.md#event-size)): of a longer one, and of one that is no UTF-8, the file has no `raw`. It is the one place that holds a byte of a rejected event: no message, no report and no log line repeats one. The file ends with the line that reaches 1 GB (10^9 bytes), so no source can fill the disk of the engines with it: the rows after that are counted and not written, `rejects_full` of the report is `true`, and the screen says that the file is full. A file of a folder with more rows than its `MANIFEST.json` names ends the import with exit 1 before a row beyond that number goes there. A run with a rejected row or a wrong sighting exits 3, and so does one in which no row of a table came in; its last lines start with `!` and say which of the two it is (`not ok`). An event over `max_event_size` is in the file too, and is no fault of the source: alone it leaves `✓` and exit 0, as a kind at `skip` does, and as an event that a `prune` by author or by id removed ([data.md#stays-removed](data.md#stays-removed)).

**A folder from a stranger** is checked whole before a number is taken: each file of its manifest is in the folder, at a path that `export` can write, once, is no link, and has its bytes and its SHA-256; the rows of a table are the sum of its files; each Parquet file has the columns that an import reads, with values of their kind, and the rows that the manifest names, and each of its pages unpacks to the size that it names, for one that does not can hold a core of ClickHouse for good ([data.md#parquet-pages](data.md#parquet-pages)); and a `MANIFEST.sig` is the signature of the manifest by its `source.npub`. Else exit 2 with the file and what is wrong with it, and nothing is written. The plan says from whom the folder is and whether it is signed. What a folder of your own needs, and the reasons of a row that is left out: [data.md#own-folder](data.md#own-folder); the guide page [Bring your own data](../guide/bring-your-own-data.md) makes one.

**Which path.** In the `cli` service `import` and `export --out` check the place of the path before they read or write anything. They follow its links and take the nearest folder of it that exists. When that folder is on a file system of the container itself (the device of `/`, `/tmp`, `/dev` or `/dev/shm`), the command exits 2: the container ends with the command, and its files go with it. So `/tmp/may`, a disk that is not mounted, and a link of the install folder whose target is outside are refused; `./exports/new` is not. A path inside the install folder with nothing at it is `not found`, exit 2. On every machine a word of the command that is no UTF-8 is exit 2: the steps that the command prints could not name it. The service is known by its working folder `/run/bigbrotr`: outside it (the static binary, a CI runner) no path is refused for its place.

```
/srv/bigbrotr $ ./bigbrotr import /mnt/big/archive
error: /mnt/big/archive is not on a disk that this command sees
this command runs in a container that sees only the install folder
put the folder there, or open its disk: in compose.override.yaml
  services: {cli: {volumes: ["/mnt/big:/mnt/big"]}}
then:
ways forward:
    bigbrotr config env
    bigbrotr import /mnt/big/archive
$ echo $?
2
```

The volume is the folder that holds the path, after its links. `config env` stands in the steps because it adds the file to `COMPOSE_FILE` ([deploy.md#compose-override](deploy.md#compose-override)); a file that is there already needs only its new line. For a path in `/tmp`, `/dev` or directly in `/` the text gives the first way only (`put the folder there`).

A file whose first line is no JSON object exits 2 with the text that names both forms, with no import number and no file in `rejects/`; an empty file reads 0 events and exits 0. An import writes `events`, `sightings` and the registry rows of addresses new here. The other tables of an export folder (sessions, checks, documents, transitions, retention, samples, the statistics) are facts of the other installation and only its `views.sql` reads them ([data.md#import](data.md#import)), and `follows`, `follow_span`, `rank` and `rank_runs` are computed here again. The line `stays` of the plan and of the result names each of these tables that has a row, with its rows: the facts with the command that reads them there, the four with the words `computed here again`. The key `not_read` has the same. The line `levels` says how many events the levels of this configuration leave without their content, before anything is written.

**The report.** Each run writes its report, the document `bigbrotr.import/1`, to `imports/<N>.json` in the install folder (beside `rejects/`) and prints it with `--json`. Keys read by tests: `import_id` (N), `name` (`export:<name>` or `jsonl:<name>`), `source` (what the manifest states of its maker, `null` for a file) and `signed`, `report` (the file of this document), `events` (`read`, `new`, `known`, `skipped`, `too_large`, `rejected` with `rejected_by`, `not_verifiable`), `levels` (`without_content`, `not_stored`), `not_read` (what a folder holds and no import takes: `rows` by table, `statistics`, `views`; `null` for a file), `sightings` (`read`; `written`, those of the source that the record holds with `src = N`: one that the source has twice counts once; `left_out`, and `left_out_by` its count by reason ([data.md#own-folder](data.md#own-folder)); `replaced`, those of a URL whose secret path `export --public` replaced by `/…`; `placeholder`, those that the import gave to the events of a folder that had none of this run or of collect, also in an earlier run of N; the sum of `written` and `placeholder` is exact, but each repeat of a sighting on `import:unnamed` in the folder itself, as from two imports into its installation, moves one from `placeholder` to `written`), `relays` (`new`, `known`, `refused`, and `replaced`, the relays whose URL has such a `/…`, two secret paths of one host as two), `conflicts` (one item per address whose registry row here wins: `url`, `state_here`, `state_folder`), and for an export folder `manifest` (`events`, `sightings`: the rows its `MANIFEST.json` names). `stop` is the line `stop` of the plan ([#output](#output)), `rejects` the file of the rejected rows, `null` with none, and `rejects_full` whether it holds only the first of them.

Release: v0.4

<a id="export"></a>
## export

`export` writes a subset of the record into a folder: Parquet (events, requests, sightings, sessions, transitions, retention, samples, checks, relays, and the statistics by period of the whole installation, `stats`) or JSONL (the same tree, with the events and the sightings as lines: `events/month=…/part-0000.jsonl.zst`, and `requests` and `sightings` the same way). The manifest (`MANIFEST.json`, counts, the SHA-256 of each file, filter, cut, config hash, version) is written last: if it is there, the folder is complete. With an identity key `MANIFEST.sig` signs it ([data.md#export](data.md#export)). A folder also has the table `requests`: the deletion and vanish requests that its marks rest on and its filter leaves out, so an import computes the same marks ([data.md#export-requests](data.md#export-requests)). The cut is an insert day: an export holds the rows inserted up to that day, so exports add up. File format: [api.md#export](api.md#export) and [data.md#export](data.md#export).

```
$ ./bigbrotr export --kinds 1,6,7 --month 2027-05 --out ./exports/notes-2027-05
plan      filter kinds 1, 6, 7 · all relays
          created_at 2027-05-01 → 2027-05-31 (UTC), both days included
          levels as stored (an export never adds content)
          kinds 5 and 62 left out: read with a later folder,
          an event of this one shows no deletion or vanish request that
          entered after the cut
          with the requests to delete or to vanish that name these
          events, of any kind and time: their marks rest on them
          format parquet
          cut rows inserted up to insert day 2027-06-20
          412,330 rows entered after it and are in no folder:
          export --after this manifest once 2027-06-21 is closed
          size at most 4,190,277 stats
                       100 relays
                       5,016 sessions
                       1,912 samples
                       24,410 checks
                       10,411,520 events
                       68,214,784 sightings
          about 3.0 GB (from the indexes, estimate)
stop      safe: the manifest is written last, so a folder with no
          manifest is not complete; run the command again
stats     3,902,114 rows · 10 files
relays    100 rows · 1 file
sessions  4,212 rows · 1 file
samples   1,740 rows · 1 file
checks    24,410 rows · 1 file
events    10,088,104 rows · 48 files
requests  3,911 rows · 14 files
sightings 67,590,297 rows · 101 files
✓ ./exports/notes-2027-05 · 2.8 GB · 180 files
next time:
  bigbrotr export --after ./exports/notes-2027-05/MANIFEST.json \
      --out <DIR> --kinds 1,6,7 --month 2027-05
```

```
$ ./bigbrotr export --relay wss://nos.lol --format jsonl --out ./exports/nos-lol
...
events    3,412,077 rows · 18 files
requests  1,204 rows · 6 files
sightings 4,620,411 rows · 9 files
left out  events 1,170,221 lean, 38,113 meta: JSONL holds only events that
          verify; Parquet keeps them, with their level
✓ ./exports/nos-lol · 1.1 GB · 50 files
next time:
  bigbrotr export --after ./exports/nos-lol/MANIFEST.json \
      --out <DIR> --relay wss://nos.lol --format jsonl
```

`--since` and `--until` name the first and the last day or month of `created_at`, both included, and `--month M` is one whole month: an export of May is `--month 2027-05`, and `--until 2027-06-01` would hold the first day of June too. The plan line prints both ends with `both days included`. The size counts the months of the window only. A line `removed` of the plan names what `prune` or `keep` took from these rows ([data.md#export-removed](data.md#export-removed)). The window and `--kinds` select events; the sightings of these events and the sessions whose window overlaps go with them. `--relay` selects the events seen on one relay, under each of its URLs, and their sightings there. The follow graph and the ranking are of the whole installation, so they are in a folder with no filter, and with a filter only when `--graph` asks for them ([data.md#graph-files](data.md#graph-files)); the plan says their size. `--out` is a new or an empty folder inside the install folder, or on another disk, by the rule of [import](#import). `--after <MANIFEST.json>` takes only the rows inserted after the cut of that manifest; its filter is given again, as the line `next time` prints it, because two folders with different filters do not add up: the plan says so when they differ. `--dry-run` stops after the plan. `--json` prints the manifest with the key `stop`; with `--dry-run` it prints the plan, `bigbrotr.export.plan/1`. The command waits while collect needs the machine and says so (`waits`). Time is never predicted before the start.

An insert day is closed when its statistics job has ended, so an installation on its first day has nothing to export: exit 2, with the first day and from when it can be exported. A folder that is not empty or cannot be made is exit 2 too. A relay that the registry does not hold is exit 4, and the text does not repeat the URL, which can hold a secret. An export that stops after its start (a full disk, an engine that is down) is exit 1: the folder has no `MANIFEST.json`; delete it and run again. So is a `prune` or `keep` action that begins while the export runs, and one that has not ended when it starts, before a folder is made: the text names the action and the command to run again ([data.md#export-prune](data.md#export-prune)).

Export then `import` on an empty installation gives the same rows: an exit test of v0.4 ([deploy.md#exit-tests](deploy.md#exit-tests)). `--public` writes a folder that may leave this machine ([api.md#export](api.md#export), the row "Public"); the plan of a folder without it says what it holds: `holds 3 relay URLs with a secret path · --public replaces their paths` ([data.md#export](data.md#export)). A JSONL folder has the tree of a Parquet folder, and `import` reads it as an export folder, with its sightings files.

Release: v0.4

<a id="doctor"></a>
## doctor

`status` says whether the installation works; `doctor` says whether its data, its schema and its files are sound. It reads engines, schema, configuration and generated files, the owner of every bind folder, record invariants, ClickHouse's detached parts and the daily part snapshot, the read indexes, the disk, the last round of the census and the backup, and changes nothing; only [`--probe`](#doctor-probe) writes, one small file that it removes. Exit 0 with warnings, 3 with a problem; `--strict` also counts warnings. Above its own answer it prints the verdict of `status` with its repair while that is not `ok` ([what judges what](#judges)); the exit code is that of its own checks. A role that is not running is a warning (`These do not run: collect, …`, key `roles_stopped`), never a problem: `doctor` judges the data, the schema and the files, and `status` with the alert `RoleDown` judges the roles. So right after `migrate` on a new installation, with only the engines up, `doctor` exits 0 ([../EXIT.md#upgrades](../EXIT.md#upgrades)). A bind folder not owned by `BIGBROTR_UID` is a problem of its own, `wrong folders`, before the others and beside every other check. A folder of uid 0 is what Docker makes where a disk is away, so its fix asks first `is its disk mounted?`; the `chown` command comes after it ([deploy.md#data-folder](deploy.md#data-folder)). When an engine does not answer too, that folder is the likely cause: `doctor` then ends with this problem and exit 2. Setup gaps (no backup target, `notify_url` or `heartbeat_url` off) are printed on a `setup` line, as in `status`; they are neither warnings nor problems ([deploy.md#setup-gaps](deploy.md#setup-gaps)).

The first line is the answer: how many checks passed, or how many found a problem. Each finding follows with its ways forward, then one line for each group of checks, which starts with the mark of the group: `✓` when all of them passed, `!` with a warning, `✗` with a problem; a line of facts with no check (`census`, `data`, `disk`) has none ([the first screen](#first-screen)). On a terminal a count of what is wrong stands there only when it is above 0, and with `-v` always; a group that has only such counts (`detached`) then has no line, and the answer counts its check. `census` says when its newest round of checks ended, or `no round has ended yet`: a fact of the first minutes ([deploy.md#ready](deploy.md#ready)), and no line with no census that runs. `-q` prints the answer and the findings. In a pipe each check is a line of its own, `ok` or `error:`, then the group, the check and its value (test `render::doctor_in_a_pipe`). `doctor` answers in seconds at any size ([its bound](#doctor-bound)). The one exception is its wait for an epoch of collect in flight: seconds beside a healthy collect, at most 300 s (below). The invariants of the record (sightings without event, sessions beyond data, and the others below) are checked by maintain's daily job for each closed insert day, which reads each insert day anyway for the statistics, and stored per day. `doctor` reads the stored results and checks only the open insert days. A closed day that no pass has reached yet is read neither here nor there: `doctor` names the days in `invariants_not_checked`, on the invariants line ("not checked insert day 2027-05-17") and in its answer, which then does not say that the record is whole, with a warning from the second one on, because one waits for minutes after each midnight. With no checked day at all they start at the insert day of the first epoch in `batch`: no row of the record is read for it. `doctor --full` sweeps every partition again, with a progress bar and the time it takes; the field names of `doctor/1` are the same either way.

Screens: [doctor/doctor.txt](../../crates/bigbrotr/screens/doctor/doctor.txt), [doctor/first.txt](../../crates/bigbrotr/screens/doctor/first.txt), [doctor/first-hours.txt](../../crates/bigbrotr/screens/doctor/first-hours.txt), [doctor/problem.txt](../../crates/bigbrotr/screens/doctor/problem.txt), [doctor/sample.txt](../../crates/bigbrotr/screens/doctor/sample.txt), [doctor/wrong-folder.txt](../../crates/bigbrotr/screens/doctor/wrong-folder.txt), [doctor/not-applied.txt](../../crates/bigbrotr/screens/doctor/not-applied.txt).

What stands still or goes wrong while the installation runs is judged by `status`, whose verdict `doctor` prints first: the clock of the host (`ClockOffset`), the memory of the engines (`ClickHouseRestarts`, `PostgresRestarts`), statistics that lag (`DerivedLag`), a role that is down. `key show` prints the keys, and `notify test` proves the way of the alerts.

```
$ ./bigbrotr doctor --json
{ "format": "bigbrotr.doctor/1", "ok": true, "bigbrotr": "0.5.0", "at": "2027-05-18T07:40:12Z",
  "verdict": { "state": "ok", "reason": null, "value": null, "fix": [] },
  "config": { "path": "/etc/bigbrotr/bigbrotr.toml", "hash": "5e1d07c2", "valid": true, "config_applied": true,
              "generated_current": true },
  "census": { "last_round_ms": 1810625700000 },
  "engines": { "clickhouse": { "reachable": true, "version": "26.8.59.11" }, "postgres": { "reachable": true, "version": "18.1" } },
  "schema": { "clickhouse": { "applied": 14, "expected": 14, "hashes_match": true },
              "postgres": { "applied": 9, "expected": 9, "hashes_match": true } },
  "data": { "exact": true, "events": 857204118, 
            "sightings": { "count": 8301557004, "count_at_most": null, "relays": 1688, "first_seen_ms": 1810113101000,
                           "last_seen_ms": 1810598289000, "span_s": 485188, "as_of": "2027-05-17",
                           "so_far_ms": null, "missing": {} } },
  "invariants": { "sightings_without_event": 0, "events_without_sighting": 0, "sessions_beyond_data": 0,
                  "cursors_beyond_acknowledged": 0, "relays_missing_in_clickhouse": 0, "identity_sequences_behind_data": 0 },
  "invariants_checked_to": "2027-05-17", "detached_parts": 0,
  "parts": { "snapshot_ms": 1810609200000, "uncovered": 0 },
  "disk": { "free_bytes": 3190000000000, "free_ratio": 0.886, "refuse_bytes": 31000000000,
            "collection_guard_bytes": 41300000000, "history_guard_bytes": 51700000000 },
  "backup": { "target": "s3", "last_ok_ms": 1810624200000,
              "verify": { "cycle_done": 41, "cycle_total": 112, "last_failure_ms": null,
                          "last_proven_ms": 1809587400000, "unproven": 0 } },
  "setup": [],
  "findings": [],
  "summary": { "ok": 19, "warn": 0, "fail": 0 } }
```

<a id="doctor-probe"></a>**`--probe`: does this host carry the relays?** After its checks `doctor --probe` measures the disk of the data folder and the processor, and compares them and the memory with what the configured relays need, by the rules of [deploy.md#host-probe](deploy.md#host-probe). It writes one file of 4 KiB in the data folder and removes it. The group `host` has one line for each part and one for each thing that was not measured, and with `-v` also the best half second of the disk, the operations of other programs on it, the speed of one core and the available memory; the document has the key `probe`, absent without the option. Each part that falls short, and a disk that was not measured, is one warning (`probe.disk`, `probe.processor`, `probe.memory`), so the exit code stays 0, and 3 with `--strict`. With no valid configuration file the numbers stand alone. When an engine does not answer, `doctor --probe` measures all the same and its problem has the numbers: a slow disk can be the cause. With `--report` the probe is in the report.

Screens: [doctor/probe.txt](../../crates/bigbrotr/screens/doctor/probe.txt), [doctor/slow-disk.txt](../../crates/bigbrotr/screens/doctor/slow-disk.txt), [doctor/busy-disk.txt](../../crates/bigbrotr/screens/doctor/busy-disk.txt).

<a id="doctor-bound"></a>**A look takes no engine from the writer.** The open insert days of a busy installation hold 10 M events and more, and a check of all of them slows the inserts of the same minutes. So each read of the record without `--full` runs in the workload of the reads of the operator, with 2 threads, and ends at 4 M rows or 30 s (start values). A read that would pass this bound is not made; `doctor` reads less in its place and says so:

- **The two checks of the open days** (`sightings_without_event`, `events_without_sighting`) read a sample: 16 acknowledged epochs in even steps over the open days, the newest one always in, and 32 events of each, neighbours in `created_at`, in at most 5 s (start values). The document has `invariants_part`, `{"epochs", "epochs_checked", "events_checked"}`, and the text the line `open day    a sample: 512 events checked · from 16 of 4,012 writes`, with the command that checks all, `bigbrotr doctor --full`; its first sentence says that the open days were checked by a sample. The key and the line are absent when every event was checked. A sample waits for no epoch in flight: an acknowledged epoch has all its rows. It finds the loss of a part or of an epoch, not of one row, and not a sighting whose event was never written: the check of the closed day by maintain and `--full` find these.
- **`events` of `data`** is the rows of the active parts, `exact` is `false`, and the text says `about`. `sightings` is no count of `doctor`: it is the [one count](statistics.md#sighting-count) with its relays and its first and last arrival, the same with `--full`.
- **`relays_missing_in_clickhouse`** reads the relays of `sessions` alone: a relay gives a sighting only in a session.
- **`identity_sequences_behind_data`** reads the numbers of the imports from `imports` and `prune_log`, not from every sighting: only a restore that was cut leaves sightings of an import that neither names, and `reconcile` and `--full` read them.

`--full` reads every row, in parts that are ranges of the key of `sightings`, and before each part it waits, for at most 60 s, while the governor of a live collect holds bulk work.

Tests: `doctor::open_day_is_bounded`, `doctor::finds_a_missing_sighting_with_full`, `doctor::a_session_of_the_epoch_in_flight_is_no_fault`, `doctor::a_sample_keeps_the_rule_of_the_checks`, `doctor::full_reads_in_the_room_of_the_governor`, `config_env::one_wrong_folder` (a backup folder of root beside engines that answer: every other check runs, exit 3).

The v0.1 acceptance test reads its invariants (`tests/acceptance/v0.1-collect.sh`). It counts events, sightings, relays and the span with its own SQL on the record, never through `doctor` ([code.md#acceptance](code.md#acceptance)):

```
bigbrotr doctor --json | jq -e '.format == "bigbrotr.doctor/1"
  and (.invariants | has("sightings_without_event") and has("events_without_sighting"))
  and ([.invariants[]] | add) == 0'
```

When it finds a problem, it exits 3 and the ways forward never delete data. collect already moves cursors back by itself at its start ([deploy.md#power-loss](deploy.md#power-loss)); the check stays as proof.

From v0.3 `doctor` warns when the file is not applied to a running role, or when the generated files are stale ([config.md#reload](config.md#reload)). A warning, never a problem, as for a role that is not running: the record is whole, and what is left is a step of the operator. So `doctor` exits 0, and 3 with `--strict`. The `config` line then starts with `!`. `not applied: <roles>` stands in place of `applied to every role`, and the generated files go to the line under it, so that four roles fit 80 columns: `! config      valid · not applied: collect`, then `generated files stale` or `generated files current`. With stale files alone the line reads `valid · applied to every role · generated files stale`. In the document `config_applied` or `generated_current` is `false`, and `findings` has one warning with the key `config`: its detail has the words of the two `config` lines of `status`, joined by ` · ` (`not applied: collect · generated files stale`), so it names the roles, and its `fix` is the list of `config_fix`, the one way that `status` prints after `fix:`. `doctor/1` has no list of the roles: `bigbrotr.status/1` holds `config_applied` for each ([api.md#res-status](api.md#res-status)). With no role to compare `config_applied` is `null`, and the line says nothing of the roles. Test: `doctor::config_not_applied_is_a_warning`.

`doctor --report` (v0.7) prints one JSON document for a bug report, `bigbrotr.report/1`: the documents of `doctor`, `status`, `status census` and `config check` (the keys `doctor`, `status`, `status_census` and `config_check`), with `versions`: the binary, both engines and both schemas. A command that gives no document has its problem in that place, so an engine that is down hides no other part. The report holds no secret, no URL of an alert or backup target, no relay URL, and no folder, host, user or database of the installation. In every text a relay URL is `relay <number>`, or `relay ?` when the registry does not have it, and any other URL is `(URL)`. Each folder or file that a variable `BIGBROTR_*`, a line of `.env` or a value of the file names, the install folder and the home folder are `(path)`, so a folder below one stays readable (`(path)/clickhouse`); each host, user and database in their URLs, in any form that the engine takes, a file named with no `/`, the domain, the name of the instance, the host and the user of the process, and any other text of the operator in the file are `(name)`. A name that the release gives (`clickhouse`, `bigbrotr`, a login, the path of the file in the container) and a word of the program (`tor`) stay. In `config_check` a value stays when it is a number, a truth value or a word that every file can have (`"discovered"`, `"18 months"`); a list, as the relays, is its length, and any other text of the operator is `(text)`, also for a key that a later version adds; so are the old and the new value of a change. The last line on stderr names the one thing that the command cannot read, the logs: `add the logs: docker compose logs --since 1h --no-color > logs.txt`. The exit code is that of `doctor`, but 3 also when an engine does not answer: the document is whole then too. The issue form for an operator asks for this file.

`doctor` warns `public mode without a proxy` when `[serve] access = "public"` while `COMPOSE_PROFILES` does not hold `proxy` and `[serve] trusted_proxies` is empty: TLS and the client address then rest on nothing in front of serve ([security.md#public-mode](security.md#public-mode), [deploy.md#public](deploy.md#public)). A warning, not a problem: exit 0 unless `--strict` (v0.6).

`./bigbrotr doctor` warns, with the key `compose`, of a Compose plugin before 2.29.4, with the version that it found and the one to have: an older one stops an engine under its roles ([deploy.md#compose-versions](deploy.md#compose-versions)). It refuses nothing. The version comes from the wrapper, because no container sees Compose: a `doctor` that starts in another way does not know it and says nothing of it. Tests: `ops::doctor::tests::an_old_compose_is_named`, `cli::containers_of_their_own` (its case `doctor_names_an_old_compose`).

While a `prune` or `keep` action is `running` in `prune_log` (it stopped in the middle, or it runs now), `doctor` warns `prune in progress: <what> <arg>, step <n> of 3` and does not count `events_without_sighting` and `sightings_without_event` as broken; the next start of maintain finishes the action ([data.md#prune-restart](data.md#prune-restart)).

`events_without_sighting` leaves out the events that a `prune --import` kept with no sighting, as collect can have received them with no trace, and no other event of their insert days ([data.md#prune-kept](data.md#prune-kept)). `doctor` says how many they are: the last line of `invariants` is `events kept by prune <n> (with no sighting, not counted)`, and the document has `"events_kept_by_prune": <n>` beside `invariants`. It is no fault and no warning, so it changes no exit code. With none, the item and the key are absent (v0.4).

While the `state` of a locator is not `ok`, after a restore or a broken part, or while a whole rebuild runs or has stopped before its end, `doctor` warns `derived` and names each such locator: a search that misses in it answers "index incomplete", never "not found". Maintain rebuilds each one with no command ([code.md#maintain-jobs](code.md#maintain-jobs)), so the first fix is `docker compose up -d --no-recreate maintain`, which starts a maintain that does not run and changes nothing for one that does. The second is `docker compose logs maintain --tail 50`, which has the error of a rebuild that fails each time. A warning, not a problem: the record is whole, and the locator is rebuilt from it.

While an epoch of collect has its rows written and is not acknowledged, `doctor` waits before it counts `events_without_sighting` and `sessions_beyond_data`: until collect acknowledges that epoch, in whichever lane it is, or until no session holds the collect lock ([data.md#write-chain](data.md#write-chain)). Beside a healthy collect the wait is seconds. When the epoch is still in flight after 300 s (start value), `doctor` exits 1 with the problem `epoch-in-flight` (status 503): `epoch <n> of collect is still in flight after 300 s`, and the way forward: run `bigbrotr doctor` again, then `docker compose logs collect --tail 50` if the same epoch stays in flight. It prints no `doctor/1` document then, so no invariant shows 0 for a check that was not done ([Output conventions](#output)). A slow or stuck chain is a state of collect and not a finding about the record, and a run later can succeed ([Exit codes](#exit-codes)).

From v0.2, when the writer of collect has stopped ([data.md#writer-stopped](data.md#writer-stopped): no session holds the collect lock and no insert with a chain id runs) and an `epoch_journal` row exists, collect stopped between the `events` and `sightings` steps of that epoch. Its bodies are not a fault: `doctor` does not count in `events_without_sighting` a body whose key a journal row holds, and warns `epoch-cut`: `collect stopped in the middle of the write <n>; its next start writes the <k> sightings that are missing`, with `<n>` the number of the epoch, with the fix `docker compose start collect` ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3.0). A warning, not a problem: exit 0 unless another check fails. A body with no sighting and no journal row still counts. One warning per row that holds a body which the second read still finds with no sighting; `<k>` counts the entries of the row for those bodies, one per id, relay and method, as the start writes them. A row with no such body gives none: its bodies did not land, or a start has just written their sightings. `doctor` takes nothing of a row that cannot be read (its `n` disagrees with its bytes): it prints no document, and its error names the epoch of the row, as the start of collect does.

From v0.3, when an insert day before today is open, the clean-stop mark `collect_stop.clean` is false and no session holds the collect lock or `prune_pause`, collect stopped without a clean stop (a crash, a kill, an OOM kill) and has not started since ([statistics.md#clean-stop](statistics.md#clean-stop)). Every later day then stays open: maintain checks and stores none of them, and from v0.4 no statistics of them are built. `doctor` warns `collect-unclean-stop`: `insert days from <d> are open: collect stopped without a clean stop after its batch of <time> and has not started since; its next start closes them`, with the fix `docker compose start collect`. A warning, not a problem, as for a role that is not running. With no `batch` row of collect there is no batch to name and no such warning: nothing of collect was acknowledged, and the rows of a first epoch that a stop cut have the warning `epoch-cut` (test `doctor::unclean_stop_named`). While a session holds `prune_pause` there is no such warning: a collect that starts in the pause of a prune clears the mark, frees its lock and waits ([collect.md#prune-pause](collect.md#prune-pause), step 4), so the mark says nothing until the pause ends (test `doctor::no_unclean_stop_in_a_prune_pause`).

`doctor` reads "no insert with a chain id runs" in `system.processes`, and only when no session holds the collect lock and its first read found a body with no sighting. A query counts only with the whole chain id, which ends in the token of `chain_token` ([data.md#writer-stopped](data.md#writer-stopped)): a query of another user with an id that starts like a chain id does not make `doctor` wait. The read needs the column `query_id` alone. At v0.2 `doctor` has one ClickHouse user, the one of `BIGBROTR_CLICKHOUSE_URL`: in the collect service that is `collect`, which has this one column, so `docker compose run --rm collect doctor` works while collect is stopped. From v0.3 the `cli` service holds `ch_admin` for this read ([deploy.md#services](deploy.md#services)). A user that cannot read the column gets code 497: `census`, `reader` and `reader_public` never get it, because the ids hold the token. `doctor` then cannot know that the writer has stopped, so it prints no `doctor/1` document and exits 2 with the problem `store-privilege`, which names the missing grant as the engine gives it, and the way forward `bigbrotr migrate`: the migration gives `collect` the column. It never takes the writer as stopped on a read that failed.

At v0.1 `doctor` already reports all six invariants, but `reconcile` arrives at v0.2. So at v0.1 three of them, `cursors_beyond_acknowledged`, `relays_missing_in_clickhouse` and `identity_sequences_behind_data`, are reported with no repair command: the fix text says "repair: `bigbrotr reconcile` (v0.2)" and that data collected by v0.1 is throwaway ([ROADMAP.md](../../ROADMAP.md)). The exit code is 3, as for any invariant above 0. At v0.1 and v0.2 `doctor` computes the invariants directly (the record is small); the stored per-day results start at v0.3.

`parts` reads `part_snapshot` ([data.md#postgresql](data.md#postgresql)): each block range that maintain recorded at its last daily snapshot must lie inside an active part of the same partition, unless `prune` or `keep` dropped that partition since; an uncovered range is a problem (exit 3), the sign of a part lost in a move ([deploy.md#move-clickhouse](deploy.md#move-clickhouse)). `setup` has the shape of the `setup` list of `bigbrotr.status/1` ([api.md#res-status](api.md#res-status)); the text has the `setup` line of `status` as its last line, and none when every part is set. `doctor` reads the gaps from its own environment, so it names them also before maintain has run, and counts none as a warning or a problem.

Release: v0.1 (`doctor/1` settled; frozen at v1.0; the wait for an epoch in flight), v0.3 (stored invariants, `--full`, `--probe`, the bound of a run without it, detached parts, `parts`, `wrong_folders`, `setup`, `compose`, backup, generated files, `prune in progress`, `collect-unclean-stop`, `derived`), v0.6 (`public mode without a proxy`), v0.7 (`--report`)

<a id="backup"></a>
## backup and restore

The mechanism (target, manifest, pieces, retention, the daily verify step) is in [deploy.md#backup](deploy.md#backup); the new-host and rollback steps are in [deploy.md#restore](deploy.md#restore). A backup id is its UTC start time to the minute (`2027-05-16T0911Z`); a tag (`pre-0.5.0`) can stand for the id, and of two backups with one tag it names the newer. A run that finds a backup of its own minute at the target waits once for the next minute, under the job lock, says so on stderr (`a backup of this minute exists: the next one starts at 09:12 UTC`), and makes its backup with the id of that minute. A run that a late live holds up says so there too, the first time ([flow.md#jobs-wait](flow.md#jobs-wait)): `waits     live is late: each step of the backup starts when live is in time, or after 10 min`.

`backup run` first says that the backup is complete, then the room of the target, what it copied of each table and what it removed at the target. A target of another installation is refused; `--take-over` makes it the one of this installation, for a person who knows that the other machine is gone ([deploy.md#target-owner](deploy.md#target-owner)). Ctrl-C ends it with exit 130, also while it waits, and its row in `status backup` with it: with no manifest yet, what it wrote is no backup, and the next run removes it. Screens: [backup/run.txt](../../crates/bigbrotr/screens/backup/run.txt), [backup/run-first.txt](../../crates/bigbrotr/screens/backup/run-first.txt).

`backup verify` first says whether what it restored is as it was written; a proof that failed has a line of its own with what went wrong, and the way forward is the next `backup run`; a partition with no room for its proof stands on the line `no room`, with its size, and a target that took no `PROOF.json` on the line `proofs` ([deploy.md#proofs](deploy.md#proofs)). Screens: [backup/verify.txt](../../crates/bigbrotr/screens/backup/verify.txt), [backup/verify-failed.txt](../../crates/bigbrotr/screens/backup/verify-failed.txt), [backup/verify-unwritten.txt](../../crates/bigbrotr/screens/backup/verify-unwritten.txt).

`backup list` prints one row a backup with what is known of it, `proven`, `proven in part: 12 of 126`, `damaged: events March 2026` or `not proven yet`, and under the one to take the command that restores it. It reads the target alone, so a new machine with empty engines prints the same ([deploy.md#proofs](deploy.md#proofs)). In a pipe a row is: id, tag, bytes written, pieces, shared pieces, the word of `trust`, proven parts, parts, `take`, and each damaged part with its cause. A backup whose `BACKUP.json` is damaged, or of another build, ends no list: it has its row with the word `unreadable`, `unreadable` of the document names it, `-q` leaves it out, and the one to take is another. The rows go by the times of the backups, and the one to take is the last one made, also when a clock was wrong: a line says how many backups are later than the clock of this host (`ahead`; [deploy.md#backup-order](deploy.md#backup-order)). With `--json` each row has its `number`. Screens: [backup/list.txt](../../crates/bigbrotr/screens/backup/list.txt), [backup/list-proven.txt](../../crates/bigbrotr/screens/backup/list-proven.txt), [backup/list-later.txt](../../crates/bigbrotr/screens/backup/list-later.txt), [backup/list-behind.txt](../../crates/bigbrotr/screens/backup/list-behind.txt), [backup/list-unreadable.txt](../../crates/bigbrotr/screens/backup/list-unreadable.txt), [backup/list-empty.txt](../../crates/bigbrotr/screens/backup/list-empty.txt).

```
$ ./bigbrotr backup list --json
{"format":"bigbrotr.backups/1","ok":true,"target":"file:///mnt/usb/bigbrotr-backups","next":null,
 "items":[{"id":"2027-05-16T0911Z","number":33,"tag":null,"bytes_written":612004118,"pieces":31,"pieces_shared":4,
           "parts":126,"proven":71,"trust":"damaged",
           "damaged":[{"table":"events","partition":"202603","name":"events March 2026",
                       "detail":"checksum: part 202603_1_9_2: Checksum doesn't match"}],"take":true},
          {"id":"2027-05-15T0911Z","number":32,"tag":"pre-0.5.0","bytes_written":604113802,"pieces":31,"pieces_shared":28,
           "parts":126,"proven":12,"trust":"in_part","damaged":[],"take":false}],
 "unreadable":[],"ahead":0}
```

`backup run --json` prints `bigbrotr.backup.run/1`: `id`, `tag`, `target` (no credential, no query), `expiry_before` and `expiry_after` (`backups`, `incomplete`, `pieces` removed), `postgres` (`tables`, `rows`, `bytes`), `tables` (per record table in copy order: `partitions`, and the partitions copied as `bases` and as `increments`), `config`, `pieces` and `pieces_shared` (named by the manifest, and of them written by earlier backups), `bytes_written` (as `backup list` gives it), `unreadable` (the backups at the target whose manifest does not read, as `backup list` names them: [deploy.md#unreadable-backup](deploy.md#unreadable-backup)), `room` (`used_bytes`, `free_bytes`, `in_30_days_bytes`: [deploy.md#target-room](deploy.md#target-room)), `elapsed_s`.

`backup verify` proves now the partitions of the newest backup whose turn it is, then those with no passed proof on a backup of the last 30 days, for up to 1 h, as the daily run does, and says so on the line `stop` before it starts: Ctrl-C ends it, the proofs done stay, and the next run goes on with the others. `backup verify <id> --all` proves every partition of that backup one at a time, in the space of one partition (stopped and run again, it proves first the partitions that it had not reached), and exits 3 when a count differs or a config file of the backup is missing at the target. A piece with damaged data marks the chain of that partition bad and raises the alert `BackupVerifyFailed` ([flow.md#alerts](flow.md#alerts)); the next backup starts a new base for that partition, and `bigbrotr backup run` does it now ([deploy.md#backup-verify](deploy.md#backup-verify)). A target that does not answer, or holds the backup no more, ends the run with exit 1 and marks nothing. The document says of each partition whether it was restored, or only read because its files passed a restore before (`way`: [deploy.md#proof-ways](deploy.md#proof-ways)); `--all` restores each one. A partition whose restore would bring free space below the history guard is left out and named with its size (`no_room` with `--json`), and the run goes on with the next; when it could prove none, or not all with `--all`, it exits 1 and says how much space it needs. `backup verify` takes `disk_free_min` from the configuration file, so it is refused (exit 2) when that file was not read or did not pass its check; `backup run` needs no room on that disk and no key of the file. `backup run` refuses a `file://` target on the same file system as the ClickHouse data (exit 2).

Every command that writes or deletes at the target (`backup run`, `backup verify`, `restore`, the backup of `upgrade`) holds the PostgreSQL job lock `backup`, as maintain's daily jobs do. A command waits at most 60 s (start value) for it, then exits 1:

```
$ ./bigbrotr backup run
error: the backup target is busy: maintain holds the job lock backup (daily backup, started 09:11, 4 min ago).
Waited 60 s. Retry when it ends: bigbrotr status backup
Nothing was written.
$ echo $?
1
```

For an `s3://` target each of these commands writes the ClickHouse named collection `bb_backup` from `secrets/backup_credentials` once it holds the job lock `backup`; `backup list` reads the target through its own process and does not write it ([deploy.md#backup](deploy.md#backup)).

`restore` writes only into empty engines and never merges into a running record:

```
$ ./bigbrotr restore 2027-05-16T0911Z
error: the restore was refused: clickhouse database bigbrotr is not empty
(2,604,118 rows in events). restore writes only into empty engines; it never
merges into a running record; nothing was written
ways forward:
    on a new host, or here after docker compose down and with a new data
    folder (BIGBROTR_DATA in .env): bigbrotr config env, docker compose up -d
    clickhouse postgres, then:
    bigbrotr restore 2027-05-16T0911Z --confirm=2027-05-16T0911Z
$ echo $?
2
```

A restore prints its plan, asks for the id, shows its progress, and at its end gives the commands that start the installation. Screens: [restore/restore.txt](../../crates/bigbrotr/screens/restore/restore.txt), [restore/bad-events.txt](../../crates/bigbrotr/screens/restore/bad-events.txt). The line `backups` says that they are off until a person says whose the target is ([deploy.md#target-owner](deploy.md#target-owner)).

It reads all that it brings back. A damaged month costs that month: an older piece stands in its place, or it stays empty, the other months are as in the backup, the line `damaged` names each one, and the exit code is 3. Screens: [restore/damaged.txt](../../crates/bigbrotr/screens/restore/damaged.txt), [restore/lost.txt](../../crates/bigbrotr/screens/restore/lost.txt). A damaged table with no month ends the restore with exit 2, with nothing of the backup left in the engines and the command that restores the newest older backup that may be good ([deploy.md#damaged-backup](deploy.md#damaged-backup)). Events after the time of the backup are fetched again from the relays, and their `first_seen` is the new arrival time. What a prune removed or lowered after that time is back: run those prunes again. The line `publish` is there when the file of the backup has a publication on (`publication_off` in `--json`): the written file has it off, and the line names the table to turn it on again ([deploy.md#restore](deploy.md#restore)).

The plan of `--dry-run` compares the names and the sizes of the files at the target with the manifest and reads no data: it names each month that lacks a file and what stands in its place, and exits 3. Screens: [restore/dry-run.txt](../../crates/bigbrotr/screens/restore/dry-run.txt), [restore/dry-run-damaged.txt](../../crates/bigbrotr/screens/restore/dry-run-damaged.txt).

With `--json`, `restore` prints `bigbrotr.restore/1`; `damaged` holds each damaged part (`table`, `partition`, `name`, `detail`, and `instead`, the older backup in its place or `null`), and the key `orphans_removed` holds the rows of `events` that it removed for want of a restored sighting, the count of the `orphans` line, and from v0.4 `statistics_queued` the statistics tables whose rebuild it queued ([deploy.md#restore](deploy.md#restore) step 8; before v0.4, and for a backup with no such table, the line `indexes` names the locators only). `statistics_unknown` holds the names of `derived` in the backup that the restored schema has no table for: nothing rebuilds them, and the text adds the line `this release has no table <name>: not built`. `backup list` lists the backups at the target; with `--from URL` it lists a target that `.env` does not name yet, on a new host. With no target set and no `--from` it exits 2 with the problem `no-backup-target`: `no backup target is set: BIGBROTR_BACKUP_URL in .env is empty` and the two steps that set one, as every other command that needs the target. `restore --dry-run` makes every check up to the question, prints the plan (the backup, its partitions and size, the engines, both empty, and the [room on the disk](deploy.md#restore-room)) and writes nothing, the named collection neither; `--json` prints it as `bigbrotr.restore.plan/1`. It needs no `--confirm`, and refuses what the restore refuses. A `restore` that finds the rows of a restore that stopped says so: `a restore of 2027-05-16T0911Z stopped here. A restore does not continue`, with the way on: `docker compose down`, delete the data folder of the restore (`BIGBROTR_DATA` in `.env`, `./data` by default), `bigbrotr config env`, start the engines, run it again. It knows by its mark, the PostgreSQL table `restore_mark` with the id of the backup, which `restore` makes in the transaction of its first rows and drops with its last write; no schema file has it. While the mark is there and no restore runs, the record is a part of the backup: `doctor` finds a problem, and `backup run`, `backup verify` and `migrate` are refused with exit 2 and the same text. Every role waits for `migrate`, so none starts on such a record. While `BIGBROTR_BACKUP_URL` is not set, `--from` takes an `s3://` URL (a `file://` target is the folder that `config env` mounts at `/backups` from `BIGBROTR_BACKUP_URL`); once it is set, `--from` names that target or is refused with exit 2 before any write: that is the target of the host, which maintain backs up to and writes into the one collection `bb_backup` of the host before each backup. Outside a terminal the confirmation is `--confirm=<id>`, the id of the backup, also when the command names it by its tag (`restore pre-0.5.0 --confirm=2027-05-18T0911Z`).

Release: v0.3

<a id="prune"></a>
## prune

Semantics, refusal rules and the `removed` marker: [config.md#prune](config.md#prune); what each form does to the tables: [data.md#prune](data.md#prune).

```
bigbrotr prune --before YYYY-MM                       (v0.3)
bigbrotr prune --import <N>                           (v0.4)
bigbrotr prune --provenance --before YYYY-MM          (v0.5)
bigbrotr prune --kinds <list> [--to lean|meta] [--before YYYY-MM]   (v0.5)
bigbrotr prune --marked --to lean|meta                (v0.5)
bigbrotr prune --author <hex|npub>                    (v0.5)
bigbrotr prune --id <ref>                             (v0.5)
        [--dry-run] [--confirm=<name>]
        name: the month, the import number, the kinds as typed,
        "marked", the npub or the id
```

Three rules hold for every form:

- **What frees space, and when.** `--before` removes whole `created_at` months, but for the newest profile, contact list and relay list of each author and the requests that name one ([data.md#present-state](data.md#present-state)): the space returns at once, at any free space, so it is the form for a full disk. Every other form rewrites partitions: `--kinds <list> --to lean|meta` inserts the poorer copy, then deletes the richer rows, per partition and in that order, so a crash loses nothing; `--marked` writes a row that wins over the old one ([data.md#marked-level](data.md#marked-level)); `--import`, `--provenance`, `--kinds`, `--author` and `--id` are lightweight deletes: deleted rows keep their space until the partition is rewritten. So each prune marks the partitions it touched, and maintain compacts each marked partition with `OPTIMIZE TABLE … PARTITION … FINAL` at its daily heavy hour, under the compaction rules: a pruned partition first, one partition at a time per table, only when free space minus the partition stays above the history guard ([data.md#compaction](data.md#compaction)). The plan line says which case applies and when the space returns.
- **Pruned periods answer `unknown`, reason `removed`.** Each prune leaves a `removed` marker that the presence rule and the coverage read: a pruned window answers `unknown` with the reason `removed`, never "covered, 0 events" or `absent` ([data.md#presence](data.md#presence)). Sessions and census checks are never pruned.
- **Statistics keep what was observed.** `prune` and `keep` remove rows from the record and the locators, not from the statistics tables. `prune` prints this; `bigbrotr rebuild <table> --drop-removed` removes them from a table on request ([rebuild](#rebuild)). Two exceptions: after `--author` a statistic names the author only where others do ([data.md#stays-removed](data.md#stays-removed)); and an import is not an observation, so `prune --import N` starts a rebuild of every statistics table without the rows of import N, and the cut of later answers no longer lists N ([statistics.md#rules](statistics.md#rules)).

```
$ ./bigbrotr prune --before 2025-01 --dry-run
error: bigbrotr.toml still collects this period: since = "all" asks history for months before 2025-01.
Deleting them now would let history fetch them again. Move since forward first, then run prune:
  since = "2025-01-01"
  then: bigbrotr config env && docker compose up -d
Nothing was changed.
$ echo $?
2
```

The plan, which a person reads before the question, then the result. Every form that removes events says that collect stands still until it ends ([collect.md#prune-pause](collect.md#prune-pause)). Screens: [prune/before.txt](../../crates/bigbrotr/screens/prune/before.txt), [prune/before-dry-run.txt](../../crates/bigbrotr/screens/prune/before-dry-run.txt), [prune/before-damaged.txt](../../crates/bigbrotr/screens/prune/before-damaged.txt), [prune/before-none.txt](../../crates/bigbrotr/screens/prune/before-none.txt), and with statistics tables that are not built, which never count what goes (`not_counted_by` of the document), [prune/before-not-counted.txt](../../crates/bigbrotr/screens/prune/before-not-counted.txt).

Each plan has a line `backup`: until when the newest complete backup holds what goes, the days of `[resources] backups` after its start at least, and how much of it no proof has passed, so a person knows if there is a way back (`held` of the document: `id`, `kept_days`, `until_ms`, `partitions`, `unproven`, `damaged`, the parts that failed their last proof; `null` with no backup). A tag keeps a backup for longer: `bigbrotr backup run --tag <name>` before the prune.

The other forms. Screens: [prune/provenance.txt](../../crates/bigbrotr/screens/prune/provenance.txt), [prune/author.txt](../../crates/bigbrotr/screens/prune/author.txt), [prune/kinds-lean.txt](../../crates/bigbrotr/screens/prune/kinds-lean.txt), [prune/kinds-meta.txt](../../crates/bigbrotr/screens/prune/kinds-meta.txt), [prune/import.txt](../../crates/bigbrotr/screens/prune/import.txt). What an author with no stored event dated up to the removal stays away too, and the plan says so: [prune/author-not-stored.txt](../../crates/bigbrotr/screens/prune/author-not-stored.txt). For one who was removed before, the plan and the result say up to when that held, and that it now holds up to the new removal: [prune/author-again.txt](../../crates/bigbrotr/screens/prune/author-again.txt), [prune/author-again-stored.txt](../../crates/bigbrotr/screens/prune/author-again-stored.txt) ([data.md#stays-removed](data.md#stays-removed)).

`--marked --to` lowers for good the events that are deleted, expired or vanished at the end of the last closed day ([data.md#marked-level](data.md#marked-level)). Its plan says which day that is, how many events go by each reason, what stays, when the old rows leave the disk and the backups and how much the compaction writes for it, and that an event which becomes marked later stays whole until the next run. Before the first closed day, and when nothing is left to lower, it says so and writes nothing. Screens: [prune/marked-lean.txt](../../crates/bigbrotr/screens/prune/marked-lean.txt), [prune/marked-meta.txt](../../crates/bigbrotr/screens/prune/marked-meta.txt), [prune/marked-none.txt](../../crates/bigbrotr/screens/prune/marked-none.txt).

`--import` removes a run that ended and one that stopped, never one that runs: while a process writes import N, the command, a dry run too, exits 1 with the problem `collect-not-stopped` and changes nothing. It does the same while a process writes another import of a folder, which can count on events that go with import N. When such an import M did not end, the plan adds the line `import M did not end: it reads its source again when it goes on` ([data.md#prune-import](data.md#prune-import)). An event stays when any other source has a sighting of it, and also when collect can have received it with no sighting to say so: provenance was `off` on its insert day or on a later day, or a `--provenance` prune of its month came after it ([data.md#prune-import-events](data.md#prune-import-events)). The plan then adds the lines `<n> events stay: collect can have received them with no trace,` and `as provenance was off or pruned since they came`. While provenance is `off`, every event stays, and only the sightings go. After it the same file is a new import with a new number.

`--id` finds its event through `id_index`. While the index is incomplete ([data.md#locators](data.md#locators)), an id that it does not find can still be stored, so the command exits 1 with the problem `index-incomplete` ([Exit codes](#exit-codes)): the same prune can succeed later. Its fix names `bigbrotr rebuild id_index`, for an index that no rebuild fills now. At the plan, a dry run too, nothing is changed and no row is written. When a rebuild of the index begins after the plan and hides the event from step 1, the detail says that nothing is removed and that the event is still stored, and names its `prune_log` row, which stays `running`. The next prune or start of maintain goes on from there once the index is complete ([data.md#prune-restart](data.md#prune-restart)).

A rewrite (`--import`, `--kinds`, `--marked`, `--author`, `--id`) with no room for its next partition exits 1 with the problem `prune-no-room` (status 507), as for any lack of disk ([Exit codes](#exit-codes)). Refused before step 0, it has changed nothing. Stopped later, the detail names its `prune_log` row, which stays `running` at its step, and the next prune or start of maintain with room goes on from there ([data.md#prune](data.md#prune), "Rewrites under a full disk"). `--marked` asks only for the room of the rows it writes; the compaction after it has the room rule of every compaction. Each `prune --marked`, a later one too, touches almost every month, and all of them are due together: at 10 G events 2.8 TB (default levels) to 11.5 TB (heavy) to write, 8 to 32 h at 99 MB/s, one partition at a time (estimate). With a list of kinds, a kind that was done stays done: the problem names the kinds done and the kinds left, and the same command goes on. The plan of `--kinds` prints one line per kind (rows, partitions, what goes) and one `check` line per kind, all before the one question. The fix: `bigbrotr prune --before YYYY-MM` frees space under every guard, then the same prune again.

Release: v0.3 (`--before`), v0.4 (`--import`), v0.5 (the other forms)

<a id="refetch"></a>
## refetch

A level raise (for example `"30023" = "full"` after a year of `lean`) applies to new events and imports at once. Rows already stored become richer only by a refetch, because NIP-77 never lists an id the installation already holds, and a live copy of a known id is only a sighting. Until v0.5 there is no refetch, and `config check` says exactly that, with no promised row count ([config.md#change-level](config.md#change-level)).

`bigbrotr refetch --kinds <list> [--since D] [--dry-run]` reads the ids of each kind of the list stored below the level the file now asks for, but not those of the marked events that were lowered ([data.md#marked-level](data.md#marked-level)), asks the relays that served them by id (`REQ` with `ids`, 500 per filter) with the history credit, and writes each richer row with its stored `ins`. When it ends, the `level_raise` wait of the statistics ends too ([statistics.md#level-raise](statistics.md#level-raise)). It runs in the background in collect; the command starts it, prints the plan and returns; `status` shows the progress.

Screens: [refetch/dry-run.txt](../../crates/bigbrotr/screens/refetch/dry-run.txt), [refetch/started.txt](../../crates/bigbrotr/screens/refetch/started.txt), [refetch/kinds.txt](../../crates/bigbrotr/screens/refetch/kinds.txt), [refetch/cancel.txt](../../crates/bigbrotr/screens/refetch/cancel.txt).

The plan of a kind has the levels at which its events are stored now, how many they are, how many of them a relay of the registry in state `active` is known to hold, and the bytes of content that these had when they came, the mean of all of them taken for each: an estimate, as an event that is not served brings none. A relay that no longer serves an id leaves that row at its level. `--json` prints `bigbrotr.refetch/1`. `status` says how far the first refetch is, and what the last one brought: rows made richer, rows that no relay gave, rows with no holder (`roles.maintain.refetch`). An event is done when a relay gave it, when those that hold it were asked in vain, or when none of them could be asked for an hour; one that is written for collect and waits is not.

- The kinds run one after the other, in the order typed, each as one job. A kind that the list names alone always has its plan line, also with no row below the level. A range takes the kinds that have a stored event and that the file does not `skip`.
- The command starts nothing and exits 2 (`refetch-refused`) for a kind named alone that the file sets to `skip`; for a kind that collect runs at another level than the file, as the bodies would come at that level (apply the file first); and for a kind whose refetch waits or runs. `--dry-run` answers also when collect runs at another level.
- `--cancel` stops every refetch, or with `--kinds` those of the list, the waiting ones too. The rows made richer so far stay, and no row of a stopped refetch is left in PostgreSQL. The same command starts it again: it reads only what is still below the level.

How the rows reach collect, and what the end of a refetch leaves in its `job` row: [collect.md#refetch](collect.md#refetch).

Release: v0.5

<a id="key"></a>
## key

The installation uses up to three keys on the network ([security.md#secrets](security.md#secrets)): the `identity_key`, its one name (it signs each folder of `export` from v0.4, [data.md#export](data.md#export), answers NIP-42 when `[collect] auth = "on"`, and signs NIP-66 when publishing is on, both from v0.5); the `probe_key`, made only when the write probe is turned on; and the `nip85_key` (v0.10), a secret from which the NIP-85 service key of each view is derived, made only by `key new nip85` when NIP-85 publication is turned on ([nip85.md#service-key](nip85.md#service-key)). `init` writes the `identity_key` at v0.3, so the name exists, with its off-host copy, before any role uses it. Both are stable, never per session. Neither is the operator's personal key.

Screens: [key/show.txt](../../crates/bigbrotr/screens/key/show.txt), [key/show-used.txt](../../crates/bigbrotr/screens/key/show-used.txt), [key/new.txt](../../crates/bigbrotr/screens/key/new.txt), [key/new-probe.txt](../../crates/bigbrotr/screens/key/new-probe.txt), [key/new-nip85.txt](../../crates/bigbrotr/screens/key/new-nip85.txt), [key/import.txt](../../crates/bigbrotr/screens/key/import.txt), [key/import-stdin.txt](../../crates/bigbrotr/screens/key/import-stdin.txt).

On a terminal `key new identity` first shows the npub that it replaces and says who must be told, and asks to type `identity`. `key show` says what uses a key and what for: `export` for the identity key with every configuration, and the roles by the values of the file; and has a line for a key that does not exist, with the command that makes it.

`key new identity` and `key import identity` run `config env` after the key file, because `.env` names the installation by the npub of the key ([config.md#identity](config.md#identity)): `✓ wrote .env`, and each other file that was not current. When `config env` cannot run (an error in `bigbrotr.toml`), the new key is in place, the old one is kept, and the command exits 1 with the fix; `config check` says `generated files stale` until then. After `key new identity` and `key import identity` the last line names the restart of the roles that use the key, `docker compose up -d --force-recreate collect census`: only the content of a secret file changed, so `docker compose up -d` alone sees no change and makes no container again ([deploy.md#secrets](deploy.md#secrets)). `key import` takes a file in the key format (`nsec1…` or 64 hex characters, one line), for a key that a paid relay already admitted; the file is in the install folder, or `-` reads the key from standard input, so it need not touch the disk of the host twice. `key new probe` makes the probe key; the first one replaces nothing, so it asks nothing, and with a `probe_key` in place it asks to type "probe" and keeps the old file. Its last line is the way to start the probe with the new key, or, with `write_probe = false`, the value that turns it on. `key new nip85` makes the NIP-85 secret; with a `nip85_key` in place, `key new nip85` asks to type "nip85" and keeps the old file, because a new secret changes every service key, and readers must update their kind 10040. `key show` prints the identity key, the key of `[census.publish] key_file` when it is set, and the probe key, each with the roles that use it with the values of `bigbrotr.toml`, or the values that are off when no role does; and the service key of the current view beside `nip85_key`, or that there is none, because `[rank] seeds` is empty or `bigbrotr.toml` has an error. `config check` refuses two equal keys among the identity key, the probe key, the `nip85_key` and the `[census.publish] key_file` key (the separation rule of [security.md#secrets](security.md#secrets)). `--json` of `key show` prints `bigbrotr.keys/1` (npubs and users only, never a secret; a key with no file has `file` and `npub` `null`; for `nip85` `npub` is the service key and `view` names its view); `key new` and `key import` print `bigbrotr.key.new/1` and `bigbrotr.key.import/1` (the npub, the file, its mode and the old file kept). A replacement keeps at most one old file a day: a second `key new` or `key import` on the same UTC day exits 2 and changes nothing, so no old key is overwritten. A key file that is a symbolic link is not replaced (exit 2, nothing changed): the old copy would be the link, not the key. The `key` commands and `init` write every key file with mode 0600, owned by `BIGBROTR_UID`; the file rules of [security.md#secrets](security.md#secrets) apply.

Release: v0.3 (`key show`, `key new identity`, `key import identity`); v0.4 (`export` among the uses of the identity key); v0.5 (`key new probe`, the roles that use each key); v0.10 (`key new nip85`)

<a id="upgrade"></a>
## upgrade

`bigbrotr upgrade <version>` moves the install folder to a newer release ([which one](deploy.md#which-release)); the whole procedure and the rules behind it are in [deploy.md#upgrade](deploy.md#upgrade). It runs in the running (old) binary, and the steps after it run in the new one. Before v1.0 an installation is for trying the stage: the next stage may need the data dropped and built again, and `migrate` says so and refuses to guess. The upgrade promise starts at v1.0.

Screens: [upgrade/upgrade.txt](../../crates/bigbrotr/screens/upgrade/upgrade.txt), [upgrade/dry-run.txt](../../crates/bigbrotr/screens/upgrade/dry-run.txt), [upgrade/candidate.txt](../../crates/bigbrotr/screens/upgrade/candidate.txt), [upgrade/next.txt](../../crates/bigbrotr/screens/upgrade/next.txt), [upgrade/newest.txt](../../crates/bigbrotr/screens/upgrade/newest.txt).

```
$ ./bigbrotr upgrade 1.6.0
error: this installation runs 1.4.0 and cannot take 1.6.0
upgrades go one release at a time, so 1.5.0 comes first; nothing was changed
ways forward:
    bigbrotr upgrade 1.5.0
$ echo $?
2
```

**A candidate build.** `upgrade --from <dir>` takes a build that is not a release: `<dir>` holds its `compose.yaml` and `SHA256SUMS`, the same two files that a release attaches. Each push run of hosted CI makes them for its image `dev-<sha>`, with that image pinned by digest ([code.md#ci](code.md#ci)); a test makes them for a local build. `upgrade` checks `compose.yaml` against `SHA256SUMS`, reads the version from the first line of `compose.yaml` (a suffix such as `0.4.0-next` counts as that release), and then does what it does for a release: the check of the release, the `pre-<version>` backup with the version without its suffix (`pre-0.4.0` for `0.4.0-next`), `compose.yaml.<old version>`. It downloads nothing, so no pre-release on GitHub is needed. The output says `candidate build, not a release` on the `release` line. Why a folder and not an image reference: `upgrade` runs in the `cli` container, which has no Docker socket, and the new `compose.yaml` (the engine pins, the services, the secrets) comes with the build, not with its image.

`bigbrotr upgrade` with no argument changes nothing: it reads the release list and prints `this installation runs 1.4.0 · the next release is 1.5.0 (2027-04-28) · newest 1.6.0` and `to upgrade: bigbrotr upgrade 1.5.0`, so the operator need not know the number (the release that it names is the newest one that this installation can take); it is the upgrade check of [product.md#outbound](product.md#outbound), on request only. `--dry-run` with a version does the release check, the fetch and the checksum, prints the backup and the files it would write, and writes nothing. Without a backup target, `upgrade` says that a rollback is then impossible and asks for the version (`--confirm=1.5.0` in a script). A checksum that does not match exits 3 and writes nothing. A `compose.yaml.<old version>` that is there already and is another file than `compose.yaml` is the way back of an earlier upgrade: `upgrade` never writes over it, and refuses (exit 2) before the backup. An install folder that cannot be written is refused before the backup too (exit 2). When the exchange of the files fails after the backup, the old `compose.yaml` stays and the error names the backup that was made. Of two upgrades of one folder at once, the second finds the `compose.yaml` of the first and changes nothing (exit 2). GitHub that does not answer exits 1, and a release that is not there exits 4. The release check asks GitHub for the newest 100 releases and leaves out drafts and pre-releases.

`--json` prints `bigbrotr.upgrade/1`: `from` and `to` (the builds; `to` is `null` when there is no release to take), `released` and `newest` (only with no argument), `candidate`, `source`, `images` (`name`, `version`, `was`, `pinned`), `backup` (`tag`, `target`, and after the run `id`, `bytes_written`, `elapsed_s`; `null` with no target), `dry_run`, `kept` and `wrote` (the two files) and `next` (the commands to run now). With `--dry-run` these last ones say what an upgrade would do.

Release: v0.3 (the command with no argument, with `<version>` and with `--from <dir>`, `--dry-run`, with a fast proof); v1.0 (the upgrade promise)

<a id="rebuild"></a>
## rebuild

`bigbrotr rebuild <table>` rebuilds one derived table from the record: a locator (`id_index`, `tags`, `by_time`, `by_author`, `by_arrival`) or a statistics table ([statistics.md#rebuild](statistics.md#rebuild)). It runs that procedure: a new table `<table>_next` filled one `created_at` month at a time (`id_checks`: one `asked_at` month), in slices, by the files of the day job up to the last closed insert day, `EXCHANGE TABLES` with the old one, then the daily job goes on with it; the other tables get the days that close meanwhile, between two months. It runs in the foreground with a progress line per month, takes the job lock of that table and then the lock `day_pass` of the day job, for which it waits with one line while a day runs ([statistics.md#rebuild](statistics.md#rebuild)), and waits for the governor between months (rebuilds stop at the history guard, [flow.md#disk](flow.md#disk)). It takes `disk_free_min` from the configuration file, as `backup verify` does ([deploy.md#backup](deploy.md#backup)): while no session holds the collect lock, its wait is one governor tick of its own before each month, under the guards of that value ([flow.md#governor](flow.md#governor)). Without it the command is refused with exit 2, after the check of the table name and before any engine is reached: `rebuild needs disk_free_min of [resources], and the configuration file was not read or did not pass its check`. Until it ends, reads of the table answer "rebuilding" with the age of the last good state. A record table is refused with exit 2. A statistics table keeps the rows of the months whose record rows `prune` or `keep` removed (statistics count what was observed); `--drop-removed` leaves them out, so the table counts only the record as it is. That deletes numbers that cannot be computed again, because the record rows of those months are gone: so `--drop-removed` prints the months and the rows that leave the table and asks for the table name on a terminal, `--confirm=<table>` in a script, and `--dry-run` prints the same plan and changes nothing ([Rules](#rules)). The run removes the months of the plan that the person confirmed and no other one: a month that `prune` removes after the plan keeps its rows. After a stop before the new table is in place the same command asks again. The plan waits for no go-ahead of the governor. With no removed month in the table it says so and rebuilds with no question; a month of which the table has only events that came again (`readded`) is not a removed month here, because the record has them. **One answer covers every table that loses the numbers.** `active_authors`, `relay_list_stats` and `author_cohort` are made from `author_day` and keep no removed month of their own: when it loses one, they lose it too when they are counted again: by a rebuild, or by a run of `maintain`, which asks nobody. So the plan of `author_day` names them. The two tables of one month step (`selective_absence` and `selective_absence_author`, [statistics.md#monthly](statistics.md#monthly)) lose a month together, and the plan of each names the other; so do the three tables of the zap receipts, which every rebuild makes together ([statistics.md#zap-month](statistics.md#zap-month)), and their plan says that rows of other months can change: the next receipt of an invoice of the dropped month counts. No other plain rebuild takes a removed month out of a table that has months, and that of `active_authors` or `author_cohort` names the months that it loses before it starts and in its last lines (`relay_list_stats` has no month in its rows: it counts the last month that ended). `--drop-removed` of `active_authors` or `author_cohort` alone says that the months are still in `author_day`, so a later run counts them again. The entity tables (`relay_span`, `author_kind`, `author_relay`, `current`, `deletion`) have no month in their rows, so they never have removed months to keep: after any rebuild they cover the months still in the record ([statistics.md#rebuild](statistics.md#rebuild)). There is no question for them, and each rebuild names the removed months before it starts. A rebuild of a statistics table with a relay column first reloads the relay map when changes wait, and the reload makes every other relay table due: `maintain` rebuilds them ([data.md#canonical](data.md#canonical)).

Screens: [rebuild/statistics.txt](../../crates/bigbrotr/screens/rebuild/statistics.txt), [rebuild/locator.txt](../../crates/bigbrotr/screens/rebuild/locator.txt), [rebuild/drop-removed.txt](../../crates/bigbrotr/screens/rebuild/drop-removed.txt), [rebuild/drop-removed-source.txt](../../crates/bigbrotr/screens/rebuild/drop-removed-source.txt), [rebuild/drop-removed-others.txt](../../crates/bigbrotr/screens/rebuild/drop-removed-others.txt), [rebuild/drop-removed-none.txt](../../crates/bigbrotr/screens/rebuild/drop-removed-none.txt).

A locator has no epoch and no insert-day limit (the chain keeps writing it, [statistics.md#rebuild](statistics.md#rebuild), "Locators"), so its first line names only the table and its last line the months and the time of the run. It is emptied first and filled in place, so a stopped rebuild leaves the months that it had read, and a miss in it answers "index incomplete" until a rebuild of it has ended: the same command, or maintain, which starts it again with no command ([code.md#maintain-jobs](code.md#maintain-jobs)); `rebuild <locator> --drop-removed` exits 2: a locator has no removed month to drop. A second run while another process holds the job lock exits 1 (`rebuild-running`) and changes nothing. A statistics table that is made in one step, from other tables or from the sessions, has no line per month: its first line ends with `in one step`. A table of the monthly job (`overlap`, `seen_only_here`) is replaced month by month, so its line `stop` says that the old rows of a month answer until its new ones are made. A stop at the last step says that the new table is in place, or that removed months of a monthly table can be gone. A row of `delay_first` needs the other events of its burst, which can lie in another month than the row. So once a prune has removed a month, each rebuild of this table says before it starts, and the plan of `--drop-removed` too, also with no removed month in the table: `rows of other months can go or change too: a row needs the other events of its burst, which can be in a removed month`. A table made from one whose rebuild never ended is refused with exit 2 and the command that rebuilds that one; before the first insert day is closed every statistics table is refused with exit 2. A whole table of the month end ([statistics.md#monthly-whole](statistics.md#monthly-whole)) exits 1 while a table that it reads is `failed`, rebuilt or worked on. `--json` prints `bigbrotr.maintain.rebuild/1`, the name that the document had before the command moved (a rename of a command renames no document): the table, `dry_run`, `statistics` (`epoch`, `insert_day` and `rows` of a statistics table, and `not_counted`, the removed months that it counts no more; `null` for a locator and with `dry_run`), `drop` (with `--drop-removed` the plan, else `null`: the `months` and their `rows`, the `tables` that lose them too; of a table with no month in its rows, `not_counted`, the removed months, or `made_from`, the tables that it counts; `made_from` also names a table that still has the `months`; `depends_on`, what a row of a month that stays needs of the removed ones, else `null`), each month with `took_s`, and `elapsed_s`.

Release: v0.3 (locators), v0.4 (`by_arrival`; statistics tables; `disk_free_min` of the file, for the tick with collect stopped; the question of `--drop-removed`)

<a id="migrate"></a>
## migrate

Migrations go forward only and are numbered in both engines. Each binary knows the last migration it expects and the fingerprint of each one. `migrate` announces the migration, takes the schema lock in exclusive mode once the old roles have released it, and applies what is pending ([deploy.md#upgrade](deploy.md#upgrade)). With nothing pending it exits 0 at once, announces nothing and takes no schema lock, so a plain `docker compose up -d` never pauses collect; its user step, from v0.4 the write of the table `kinds` and the mark of a database where collect never ran, and from v0.10 the `done` row of a heavy migration with nothing to rewrite still run ([deploy.md#upgrade](deploy.md#upgrade)). It waits at most 300 s (start value) for the old roles; when they still hold the lock (maintain cancels a long backup or verify step late), it deletes its announcement, exits 1 and names the roles and the statement, and the old roles go on writing; `docker compose up -d` a few minutes later tries again. Online migrations and the schema part of a heavy one run at once; the rewrite of a heavy one waits for `--confirm=<migration>`, which is consent to its disk and time cost, and then runs in the background under the governor while the roles keep running; after a rewrite that failed, the same `--confirm` queues it again. `--dry-run` prints what is pending, its type, rows, disk needed and an estimate, and applies nothing. Its line `config` says what the release of this binary changes in your file: `new keys` are the keys and tables that this release added and the file does not write, `removed keys` the keys of the file that this binary does not read, each with its new form; `removed keys` is complete after any upgrade, `new keys` is about this one release: an upgrade before 1.0.0 can pass over releases ([which one](deploy.md#which-release)), and the notes of each release that it passed over name the keys it added. The error of `config check` for each removed key follows on a line of its own. A file that cannot be read gives `config  not read` and the reason, and the rest of the plan prints. `--json` has the line as `config`: `not_read` (the reason, else `null`), `new_keys` and `removed_keys` (`key`, `message`); without `--dry-run` it is `null`. When a backup target is set, `migrate` refuses without the `pre-<version>` backup, except on a database without record rows or one that `restore` made and nothing was written since ([deploy.md#upgrade](deploy.md#upgrade)); `--no-backup` goes on without it.

Screens: [migrate/dry-run.txt](../../crates/bigbrotr/screens/migrate/dry-run.txt), [migrate/dry-run-no-backup.txt](../../crates/bigbrotr/screens/migrate/dry-run-no-backup.txt), [migrate/confirm.txt](../../crates/bigbrotr/screens/migrate/confirm.txt), [migrate/applied.txt](../../crates/bigbrotr/screens/migrate/applied.txt), [migrate/nothing.txt](../../crates/bigbrotr/screens/migrate/nothing.txt), [migrate/dry-run-removed-key.txt](../../crates/bigbrotr/screens/migrate/dry-run-removed-key.txt), [migrate/dry-run-no-file.txt](../../crates/bigbrotr/screens/migrate/dry-run-no-file.txt).

```
$ ./bigbrotr status      # an old binary after the new migrate ran
error: schema is newer than this binary: clickhouse 0014, postgres 0009
bigbrotr 0.4.0 knows up to clickhouse 0012 and postgres 0008, and never runs on a schema it does not know.
  go forward: bigbrotr upgrade 0.5.0 has written compose.yaml; run docker compose up -d
  go back:    deploy.md#restore with the backup pre-0.5.0
$ echo $?
2
```

**The rewrite of a heavy migration.** A heavy migration in the ClickHouse ledger waits for consent while it has no `job` row: `rewrites` of `bigbrotr.migrate/1` gives it the state `waiting`, and maintain writes it into its status row with the partitions and bytes of the moment, so `status` prints its line `migration` ([api.md#res-status](api.md#res-status), `maintain.migration`). While ClickHouse does not answer, maintain keeps the value of its last row. `--confirm=<migration>` writes the `job` row in state `queued` ([data.md#migrations](data.md#migrations)).

A new installation has nothing to rewrite, because every row written after the schema part has the new form. So `migrate`, after the files of both engines and also when nothing is pending, writes the row in state `done` for each heavy migration that has no row and whose tables hold no part. A run that stopped before this step is completed by the next run, and no role starts before `migrate` has ended. This is a step of `migrate`, not of the files: `restore`, which runs the same files on empty engines, leaves it out, because the `job` rows of the backup say what was rewritten. Its empty check takes these `done` rows for what they are, rows that `migrate` writes itself, so a pair that only `migrate` filled is still empty; the load puts the `job` rows of the backup in their place.

maintain runs a `queued` row as one of its heavy jobs, `migration`, the lowest migration number first: one partition a run, each after a go-ahead of the governor, by the rules that a compaction has for its room and for the parts that it replaced ([data.md#compaction](data.md#compaction)); a daily job that is due goes between two partitions ([code.md#maintain-jobs](code.md#maintain-jobs)). So a partition is rewritten only when the free space less 1.4 × its size stays at the history guard or above it. `needs … free at most` of `--dry-run` is that free space for the largest partition: the history guard, 5/3 of `disk_free_min_bytes` of the `governor` row ([flow.md#disk](flow.md#disk)), plus 1.4 × its size; with no such row (collect never ran on this database), the guard that `disk_free_min = "auto"` gives for the partitions of the moment; 0 for tables that hold no part. So its ✓ and the start of the rewrite are one rule. With no room nothing runs, the row keeps its state, and the line `migration` gives the bytes that are missing. The checkpoint of the row holds the last partition done; after the last partition the row is `done`.

The rewrite of a partition is a mutation, which the engine goes on with after the query that sent it is gone. Measured on ClickHouse 26.8.59.11: after a `KILL QUERY … SYNC` of the `ALTER` the mutation ran on; a mutation that failed stayed in `system.mutations` with `is_done = 0`, and every later mutation of the table then answered with its error, also the rewrite of another partition and the `DELETE` of a prune. So maintain ends the mutation with `KILL MUTATION`, by the table and the command of the file, and waits until `system.mutations` lists none of it with `is_done = 0`. It does this before it writes `failed` with the error, when a `migrate` announces itself ([deploy.md#upgrade](deploy.md#upgrade)), at a clean stop, and before each partition, for what a killed run left; the partition that was stopped is rewritten again, after the last one of the checkpoint. Only an answer of the engine makes the row `failed`: after a connection that ended, or an engine that stopped while the mutation ran, the row stays `running` and the job runs again an hour later. After a `failed` row `--confirm` queues a new one, which goes on from the checkpoint of the failed one. A rewrite that is an `OPTIMIZE` is no mutation: maintain cancels it by its query id, as a compaction.

The text says "nothing to apply" only when nothing was applied and nothing is pending. A pipe or a file gets the same lines, with the words of the symbols and bare counts: the plan is read by a person before an upgrade.

Migration names, numbers and versions in these examples are made up and fix nothing: each file takes the next free number of its engine when its pull request merges ([data.md#migrations](data.md#migrations)), and `--confirm` takes the full name that `--dry-run` prints. A test finds a migration by its name part (`tags_codec`), never by its number.

Release: v0.1 (`migrate`), v0.3 (`--dry-run` with the line `config`, `--confirm`, `--no-backup`, the schema lock), v0.10 (the rewrite of a heavy migration by maintain, and the `done` row of a new installation)

<a id="short-commands"></a>
## Roles and short commands

The roles take no arguments besides the global options. Each one logs JSON lines on stderr and writes nothing on stdout. A role exits 0 after SIGTERM once its last epoch is acknowledged, 2 when `bigbrotr.toml` or the schema is not valid for it (it does not start), and 1 when an engine stays unreachable at start for 60 s (start value); Compose then restarts it.

| Command | Output | Exit codes |
|---|---|---|
| `config env` | one `✓ wrote <file>` line per file it writes (`deploy/compose.yaml`, each file of `deploy/roles/` that it writes, the two files of `deploy/config/`, the one of `deploy/shown/`, `deploy/clickhouse/config.d` and `users.d` with the SHA-256 of `ch_admin` and the setting of `[search] enabled` for the inserts of `admin`, `deploy/observe/`, `deploy/caddy/` while the profile `proxy` is on, `deploy/made`, the wrapper `bigbrotr`, the marked block of `.env`), one `✓ made <folder>` line per bind folder it created (owned by `BIGBROTR_UID`: the data folders, the `file://` backup folder), the secret files `ch_reader_public`, `pg_reader` and `serve_cookie_key` when they were missing ([deploy.md#secrets](deploy.md#secrets)), the line `project <name>`, the Compose project of the installation ([deploy.md#two-installations](deploy.md#two-installations)), and "then: `docker compose up -d`", which restarts exactly the roles whose keys changed ([config.md#reload](config.md#reload)). A run with nothing to write prints `✓ every generated file is current`. A bind folder that the `cli` does not have, because it lies outside the install folder, has a line that says so, and the command that makes it on the host stands before `docker compose up -d` ([deploy.md#outside-folder](deploy.md#outside-folder)). It never touches your lines of `.env` or anything outside `deploy/`, the wrapper `bigbrotr` and the folders it creates, and in `deploy/roles/` it deletes no file ([deploy.md#compose](deploy.md#compose)). `--json` prints `bigbrotr.config.env/1`: `files`, `folders`, `not_mounted`, `project` and `then`, the commands to run in their order | 0; 1 when a file cannot be written (a full disk, a folder with no right to write: the roles and their files stay as they were, [deploy.md#one-run](deploy.md#one-run)); 2, with nothing written, for an invalid file, a `.env` or a user that it refuses ([deploy.md#env-file](deploy.md#env-file)), a `BIGBROTR_BACKUP_URL` that the rules of the target refuse, a missing secret it cannot make (`ch_admin`, `backup_credentials`), or a bind folder that exists and is not owned by `BIGBROTR_UID`, or whose links lead in a circle |
| `open [--token <name>]` | the login link of the `ops` token, or of the named one, in two lines: `on this machine:  http://127.0.0.1:7070/login?token=…` and `from another machine, first:  ssh -L 7070:127.0.0.1:7070 <this host>`; with the `proxy` profile also `on its public name:  https://<BIGBROTR_DOMAIN>/login?token=…`. The port is the one that the running serve has; with no serve that runs, `BIGBROTR_HTTP_PORT` of `.env`, 7070 by default. When `.env` names another one that no container has yet, a line says so with `docker compose up -d` (`next_port`). It first asks serve for `/v1`, with no token: where nothing answers in 5 s, or another program does, it prints no link but what it found and the command that starts serve. It reads the tokens file and starts no browser: the arguments of a process are open to every user of the host. The link holds a secret: it goes to stdout only, never into a log. `--json` prints `bigbrotr.open/1` | 0; 1 when serve does not answer; 2 when the tokens file is missing; 4 for a token name that is not in the file |
| `token new <name> [--ops] [--rows-per-minute N]` · `token list` · `token remove <name>` | `new` adds one line to `secrets/serve_tokens` (`name secret rows-per-minute scope`, [security.md#secrets](security.md#secrets)) with a secret of 24 random bytes (`bbt_` and 48 hex characters) and the scope `read`, or `ops` with `--ops` ([api.md#access](api.md#access)), and prints the secret once with the login link and the header form `Authorization: Bearer …`, with `-q` the secret alone, on one line, for a script; a name that exists exits 2, and so does a name that is not 1 to 32 characters of `a-z`, `0-9`, `-` and `_`. `list` prints the name, the quota and the scope of each token, never a secret. `remove` deletes the line after the name is typed (`--confirm=<name>` in a script); the last token with the scope `ops` cannot be removed, nor the last one of all, because serve refuses a file with no token and goes on with those it has. serve looks at the file by itself ([api.md#access](api.md#access)), so `new` and `remove` end with the line `serve knows it within 10 s`: by then the new token works, and a removed token and its cookies have ended. `--rows-per-minute` takes `unlimited` (the default) or a number with `M` or `G`. The file keeps mode 0600 and is written in place, in the same file, then fsync: Compose mounts the one file, and after a rename serve would read the old one until its container starts again. `--json` prints `bigbrotr.token.new/1` (the report of an action: it holds the secret) and `bigbrotr.tokens/1` (the list, of `remove` the tokens that stay: never a secret) | 0; 2 a name that exists or is refused, or the last `ops` token; 4 a name that is not in the file |
| `completions <shell>` | the completion script for `bash`, `zsh` or `fish` on stdout, for the command name `bigbrotr`. Its help gives the line that installs it for each shell (`bigbrotr completions bash > ~/.local/share/bash-completion/completions/bigbrotr`) | 0; 2 for another shell |
| `notify test` | sends one post to `notify_url`, the document `bigbrotr.notify/1` with `"type": "test"`, and one request to `heartbeat_url`, and prints one line per target: `notify     ✓ 200 in 0.31 s`, `heartbeat  off: secrets/heartbeat_url is missing`; never a URL. It reads the two secret files of the install folder and changes no alert state ([deploy.md#monitoring](deploy.md#monitoring)). `--json` prints `bigbrotr.notify.test/1` | 0 each target that is on answered 2xx; 1 a target did not; 2 no target is on, or a secret file breaks a file rule |
| `health [<role>]` | nothing when ready; one line with the reason on stderr when not. It asks `/readyz` of the role ([deploy.md#ready](deploy.md#ready)), at the port of `BIGBROTR_METRICS_LISTEN` or the one of its role, and needs no secret and no engine. With no role it judges the installation by the rule of the heartbeat: ready while the verdict is `ok` or `warn`, not while it is `fail`, `starting` or `unknown`; it reads what `status` reads. So one line of cron or CI is `bigbrotr health \|\| <tell me>` | 0 ready; 1 not ready or not reachable |
| `meta` | what this installation is and has, the text of `bigbrotr.meta/1`: name, version, access mode, the periods of the configuration, the span of the record; `--json` is the body of `GET /v1/meta` ([api.md#res-meta](api.md#res-meta)) | 0; 1 the engines are not reachable |
| `reconcile` | whether something was repaired, then one line per step, with or without a repair ([reconcile/reconcile.txt](../../crates/bigbrotr/screens/reconcile/reconcile.txt)): cursors moved back to W (how many), relay rows copied between the engines (a relay row rebuilt in PostgreSQL keeps its id and the host id of its copy), relay, host, session, import and rank run sequences moved above the maximum in ClickHouse and PostgreSQL ([collect.md#start-stop-crash](collect.md#start-stop-crash)); never deletes a row. A copy whose URL or host has another id in PostgreSQL is not copied; the line names its id. collect runs its cursor part by itself at each start. `--json` prints `bigbrotr.reconcile/1` with `cursors` (`checked`, `moved_back`), `relays` (`to_clickhouse`, `to_postgres`, `conflicts`: those ids) and `sequences` (one `name`, `from`, `to` per sequence moved, as the next value) | 0; 1 engine unreachable; 3 a schema older than this binary: nothing runs, and the problem is the one `doctor` gives for it, fix `bigbrotr migrate` (with `--json` a `bigbrotr.problem/1`) |
| `scrub [--sample N]` | computes the id and checks the signature of every stored `full` event again (with `--sample N`, of N stored rows, in runs of neighbours at up to 1,000 places that lie evenly over the record from a random start: it reads these places alone, so its cost does not grow with the record; a sample of more than half of the rows is a check of every row; `lean` rows: the signature on the stored id only; `meta` rows have no signature and are skipped, [config.md#levels](config.md#levels)), one progress bar, then the count of the events checked and of the wrong ids and signatures, and the first 100 bad ids ([scrub/bad.txt](../../crates/bigbrotr/screens/scrub/bad.txt)); in a pipe the first line is `ok` or `error:` and the three counts. It writes nothing. `--json` prints `bigbrotr.scrub/1` with `checked`, `bad` (the count of bad rows: `bad_id + bad_sig`), `bad_id`, `bad_sig` and `bad_ids` (the first 100). `--sample 0` is a usage error: it would check nothing. | 0 all good; 3 at least one bad row, or a schema older than this binary as for `reconcile`; 2 `--sample 0`; 1 engine unreachable |
| `schema json [<document>]` · `schema metrics` · `schema docs` · `schema config` · `schema alerts` · `schema openapi` · `schema changes <older> <newer>` | the JSON Schema of a document, named by the document (`schema json stats.authors`, `schema json backups`), and with no argument every document name, one per line; no second spelling; the name, type, unit, labels and help text of every metric, as Markdown; the reference of the `bb.*` views from their comments (the text of `SCHEMA.md`); every key of `bigbrotr.toml` with its type, unit, default, first release and the roles that restart for it; every alert rule with its severity, condition, what it says, its fix and its anchor (with `--json` the two lists are `bigbrotr.config_keys/1` and `bigbrotr.alert_rules/1`); the OpenAPI document, the bytes that `/openapi.json` serves; what the second of two such files has, changed or lost against the first, as Markdown, one table per route and document. The pages of the documentation site for keys, alerts, metrics and the changes of the API are these outputs, so they cannot differ from the binary | 0; 2 for an unknown document name, or a file that is no such document |

Release: v0.1 (`health`, `scrub`, `schema`, roles), v0.2 (`reconcile`), v0.3 (`config env`, `completions`, `notify test`, `health` with no role, `schema config`, `schema alerts`), v0.6 (`open`, the `token` commands, `meta`, `schema openapi`), v0.10 (`schema changes`)

<a id="errors"></a>
## Errors under stress

A problem that carries a wait prints it from `retry_after_s`, before the ways forward: `retry in 41 s` (v0.6, [api.md#errors](api.md#errors)).

A command that reads the engines and has no address of them runs in no installation: it exits 2 with `this command needs a running installation` and the command to give there, `./bigbrotr status` in the install folder (test `status::no_engine_address_text`).

The disk reaches a threshold. Live collection stops at the collection guard, and that is the alert `CollectionPaused` and the verdict `fail` ([flow.md#alerts](flow.md#alerts)); `status disk` says what stops at which free space and what to do:

Screens: [status/paused.txt](../../crates/bigbrotr/screens/status/paused.txt), [status/disk.txt](../../crates/bigbrotr/screens/status/disk.txt).

From v0.4 a way forward of `status disk` is `keep = "360GB"` in `[collect]`, which bounds the disk: the oldest whole months go by themselves ([config.md#keep](config.md#keep)); the size is that of the file system minus 2 × the history guard. A month row has the size that `prune --before` frees; the three oldest are named, and the rest is one row.

ClickHouse does not answer. `status` still works, because it reads the status rows in PostgreSQL ([flow.md#status](flow.md#status)); a read command fails:

```
$ ./bigbrotr event a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18
error: cannot reach ClickHouse at http://clickhouse:8123
connection refused, 3 tries in 6 s.
PostgreSQL answers: bigbrotr status shows the roles.
ways forward:
    docker compose up -d --no-recreate clickhouse
                      starts it when it does not run
    docker compose ps -a clickhouse
                      running? restarting?
    docker compose logs clickhouse --tail 50
                      the last error
$ echo $?
1
$ ./bigbrotr event a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18 --json
{"format":"bigbrotr.problem/1","type":"/docs/problems#store-unavailable","title":"ClickHouse does not answer","status":503,
 "detail":"connection refused, 3 tries in 6 s.\nPostgreSQL answers: bigbrotr status shows the roles.",
 "engine":"clickhouse","address":"http://clickhouse:8123",
 "fix":["docker compose up -d --no-recreate clickhouse","docker compose ps -a clickhouse","docker compose logs clickhouse --tail 50"]}
```

A command, and a role at its start, tries the first connection of an engine 3 times, with waits of 2 s and 4 s (start values): that carries the restart of an engine, and a person still looks at the terminal. No second try follows an engine that answers (a refused login, a database that is not there) or one that was silent for 30 s. A command that says how the installation is now (`status`, `doctor`, `health`, `open`) gives up after 3 s, whether the engine refuses or is silent; the block of `config check` about the record has one try, and `health <role>` asks no engine. The cause is in words: `connection refused`, `name not found`, `timed out`, `no route to the host`, `the connection was closed`, `the answer is not from ClickHouse`.

An engine that answers and refuses a statement is another problem than "ClickHouse does not answer", and no way forward looks at the container. Its type says what helps:

- **`query-too-broad`, 422, exit 2:** a read of the query core over the rows, the time or the memory of one query. The same read fails again, and a narrower one fits ([api.md#budget](api.md#budget)).
- **`store-refused`, 503, exit 1:** a read of the core over the memory that all the queries of its user or of the server share, and a statement of a command that does not read through the core (`doctor`) over any limit, a full disk, a missing table. The text is the engine's, and the same statement can pass later. An answer of the API has this type with words of its own: the text of the engine can hold bytes of the record.
- **`store-privilege`, 403, exit 2:** a missing grant. The way forward is `bigbrotr migrate`.
- **`sql-failed`, 422, exit 1:** the statement of `bigbrotr sql`, for each of these causes ([SQL](#sql)).

`event` and `relay` read through the core from #702 on; until then a limit of one query is for them what it is for `doctor`.

A statement of `doctor` over the memory that other reads share:

```
$ bigbrotr doctor
error: ClickHouse refused a statement: over its memory limit
code 241: User memory limit exceeded: would use 2.13 GiB, maximum: 1.98 GiB. (MEMORY_LIMIT_EXCEEDED)
(count the relays missing in clickhouse)
ways forward:
    run the same command again: other reads share the limit
    bigbrotr status collect
                      the memory of ClickHouse against its limit
$ echo $?
1
```

Tests: `errors::engine_down_names_address_and_cause` (a closed port: the address without its password, `connection refused`, three tries in 6 s, the three ways forward), `errors::engine_refusal_is_store_refused` (a statement of `doctor` over a memory limit of 1 MiB: type `store-refused`, the code of the engine, exit 1, no `docker compose ps` line).

Meanwhile collect stops acknowledging. A live pause longer than 10 s ends the live sessions at the instant reading stopped, so coverage never claims the gap; when ClickHouse answers, each relay asks its gap as `req` from that instant minus 120 s, or from the start of an older gap that no recovery answered ([collect.md#live](collect.md#live)). No acknowledged epoch is lost.

The exact texts of TOML syntax errors come from the `toml` crate, and those of usage errors from `clap`; the examples in this file fix the content of each message, not its wording. The speeds and durations in the import, export, backup and restore examples are examples; the load test (v0.2) and the restore test (v0.3) give the measured values for the documentation.

Release: v0.3; the wait of a problem v0.6
