<a id="cli"></a>
# Command line

One binary, `bigbrotr`, does two jobs. The roles (`collect`, `census`, `serve`, `maintain`) run for a long time, one per Compose service. Every other command is an operator command: it starts, does one thing, prints a result and exits with a code. In an install folder they run by the wrapper `./bigbrotr`, which `apply` generates ([deploy.md#wrapper](deploy.md#wrapper)): a command that only reads runs in the service `reader`, which stays up and has the secrets of a reader alone, so its answer comes at once; every other command starts a container of the service `cli`. The wrapper works from any folder and through a link, and prints only what the command prints.

```
$ ./bigbrotr --version
bigbrotr 0.5.0 · schema ch 0014 pg 0009 · x86_64-linux-musl
```

The line has the version, the schema to which `migrate` of this binary brings ClickHouse and PostgreSQL, and the target of the build. It asks no engine, so it answers with all of them stopped; with no address of an engine (the static binary outside an installation) it leaves the schema out. A build that is not a release has its commit in the version, `0.5.0+a41c9e2`, as relays see it ([collect.md#user-agent](collect.md#user-agent)). Test: `version::long_form`.

A command that only reads runs in the service `reader`, which stays up and holds the passwords of the two read-only users alone; every other one runs in a container of its own of the service `cli` ([deploy.md#wrapper](deploy.md#wrapper)). The `cli` service has the same image and secrets as the roles and the whole `bigbrotr.toml`, no restart and no dependencies, so it works with the roles stopped (a restore needs that), and the CLI version always matches the schema. It mounts the install folder read-write, because `apply`, `upgrade`, `init --secrets`, the `key` commands and `restore` write files there; each role mounts only its own file of `deploy/roles/`, read-only, which `apply` writes from `bigbrotr.toml` ([config.md#reload](config.md#reload)). Every operator flow exists as a command with `--json` before a web page shows it ([web.md](web.md)).

Terminal output in this file is plain text: it fixes the content of each command. What holds for the look of every command is [below](#reference-screens). Numbers in examples are made up but agree with each other and with [deploy.md#sizing](deploy.md#sizing).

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
- `--dry-run` prints the plan that the confirmation prints, writes nothing and exits 0. The commands of the tree that take it: No other command has the flag.
- A path argument names a file that the `cli` service sees: the install folder, the backup target, and any folder that the operator mounts into the service ([deploy.md#compose-override](deploy.md#compose-override)). When a path is not found there, the error adds one line: `this command runs in a container that sees only the install folder: copy the file into it, or give it on standard input (-)` (the last part only where the command reads `-`); for a folder (`upgrade --from`) the line ends with `copy the folder into it`. Outside the service (a static binary, a CI runner) every path is in sight, so the line is left out. A command that reads one file takes `-` for standard input (`relay add --file -`, `key import identity -`); `config check` takes a path only, because it compares the files beside it too. `import` and `export` move whole folders, so they check the place of a path too ([import](#import)); `import` takes no `-`: a run that stopped goes on from its checkpoint, so it needs the file.
- <a id="file-with-an-error"></a>An error in `bigbrotr.toml` stops no read. A command that only reads the databases (`stats`, `event`, `events`, `installation`, `relay list`, `relay show`) needs their addresses, and of the file only what the record holds: the kinds and the relays. So it answers with the exit code that it has without the error. It goes by the keys of the file when each of them can be read, as with a `memory` below the need, else by the copy that the last `config env` wrote, on which the installation runs, else by the defaults; one warning in its log names the error and which of the three it was. A command that writes, or whose answer is the file itself (`kinds`, `config`), exits 2. Test: `file_errors::no_read_stops_at_the_file`.
- No command writes `bigbrotr.toml`. Only `init` creates it, and `init` never overwrites a file. `restore` writes `bigbrotr.toml.restored` beside it.
- English only, Simple Technical English.

<a id="grammar"></a>
## Grammar

Roles and checks are verbs (`bigbrotr collect`, `bigbrotr status`, `bigbrotr doctor`, `bigbrotr upgrade`). Objects take noun-verb (`bigbrotr relay add`, `bigbrotr backup run`, `bigbrotr key new`). The read commands are nouns, in the singular, with the names of the HTTP resources (`bigbrotr event ID`, `bigbrotr author NPUB`, `bigbrotr stats replication`). The help text comes from the code (clap doc comments), so it cannot differ from the binary; the command reference on the documentation site is generated from it.

Time arguments (`--since`, `--until`, `--month`, `--before`) take a day `YYYY-MM-DD` or a month `YYYY-MM` (UTC; a month means its first day for `--since` and its end for `--until`; both ends of a range are included, and `--month M` equals `--since M --until M`). `--since` also takes `all`, `none` (for `init`), or a duration back from now, as `24h` or `180d`. A duration has a short and a long form, `180d` and `"180 days"`, and both are read on the command line and in the configuration file ([config.md#time-window](config.md#time-window)); `init` writes the long form. `init` writes a month as its first day: `--since 2025-01` becomes `since = "2025-01-01"`. `--since` and `--until` of `stats` and `coverage` take a day or a month; `--month` and `prune --before` take a month only. One parser, `core::time`, reads them for the CLI and for a filter.

Event references (`event`, `events --id`) take hex, `note1…`, `nevent1…`, `naddr1…` and the coordinate form `kind:pubkey:d`. Author references take hex, `npub1…` and `nprofile1…`. A relay reference (`<relay>` in the command tree and every `--relay`: each command that looks a relay up) takes the forms of [api.md#relay-references](api.md#relay-references), or the relay number that logs and notifications print (`17`); the answer prints the canonical URL and the number. `relays` of the file and an answer of `init` take the same forms, without the number. `relay add` and `relay normalize` take no number: they are the commands that judge a URL. A word of at most 32 letters, digits and hyphens, with no dot, is no host but a part of one: `relay show damus` exits 2 with `no relay has the name damus` and at most three known relays whose host has it, each as a whole command, the active ones first; none has a secret path. A registry that cannot be read, or gives no answer in 3 s (start value), has the same exit and the words that nobody could look, not that there is none. A URL with no verb (`bigbrotr relay wss://nos.lol`) is refused with the command that shows it. Tests: `errors::near_names`, `cli::a_name_that_nobody_could_look_up`. A reference that names nothing is refused with what an id is and how long the text was (`an id has 64 hex characters, and this has 3`), never with the text, which can be a secret key.

One command form. Every command that a surface prints (a hint of the CLI, a `fix` of a document, the command of a `cite`, a page) and every command that this specification names in a sentence is written `bigbrotr <command>`: the name of the static binary and of the wrapper alike. In the install folder a person types `./bigbrotr`, the wrapper ([deploy.md#wrapper](deploy.md#wrapper)). It tells the program the name that the person typed, and each text for people prints its commands with that name, so a command runs as it is printed: `./bigbrotr` in the folder, `bigbrotr` where a link in the `PATH` names the wrapper, the whole path from another folder. A JSON document, a log and a page have `bigbrotr`, because they are read elsewhere. What a stranger wrote (a content, the name of a relay) stays as it is. Tests: `caller::a_command_has_the_name_that_was_typed`, `cli::reads_at_once` (its case `printed_commands_run_as_printed`). A shell example of this specification often types `$ bigbrotr …` for short: in the install folder that stands for `./bigbrotr …`, which an example with a path in its prompt types in full (`/srv/bigbrotr $ ./bigbrotr import …`). Two texts print the literal `./bigbrotr`, because a person pastes them in the install folder before anything else: the `next:` block of `init` and the `README` that `init` writes. `init` also prints the one line that makes `bigbrotr` a command of every folder (a link to the wrapper in `/usr/local/bin`). The static binary runs only the commands of [deploy.md#static-binary](deploy.md#static-binary).

<a id="command-tree"></a>
## Command tree

Each release adds the commands its need asks for: v0.3 keep (install, collect from every relay of the registry, keep the data), v0.4 read, v0.5 observatory, v0.6 surfaces.

`bigbrotr` with no word is no error: it says with which commands a person begins, in an installation and in a folder that has none, and exits 0. `bigbrotr --help` has them all. Test: `the_program_alone_says_with_what_to_begin`.

| Command | What it does | From |
|---|---|---|
| **Roles** | | |
| `collect` | connect to relays, admit events, write the record | v0.1 |
| `census` | the relay registry: the `open` and `read` check, health and the life cycle (v0.3); discovery, every check, NIP-66 publication (v0.5) | v0.3 |
| `maintain` | compaction, backups and the daily backup verify step, the alert rules and notifications, scrub, locator rebuilds (v0.3); statistics jobs and `keep` (v0.4) | v0.3 |
| `serve` | HTTP API and web interface (v0.6); archive relay (v0.9) | v0.6 |
| `migrate [--dry-run] [--no-backup]` | apply pending schema migrations, then exit; `--dry-run` prints the plan and applies nothing | v0.1 |
| **Set up** | | |
| `init [--yes] [--set NAME=VALUE] [--restore <url>] [answer flags]` | two questions, then the files of an installation in this folder | v0.1 |
| `settings [NAME] [--all]` | your settings and what they become on this machine; with a name or `--all`, what each one does | v0.1 |
| `apply [--no-start] [--moved]` | check `bigbrotr.toml` and make the other files from it; then the services whose files changed start again | v0.1 |
| `keep [--confirm=<code>]` | what the record keeps, what a changed `[keep]` would remove with its count, and the yes to it | v0.1 |
| `upgrade [<version> \| --from <dir>] [--dry-run] [--confirm=<version>]` | with no argument, print this release, the next one and the newest; with one, go to that release ([upgrade](#upgrade)) | v0.3 |
| `key` · `key new identity\|probe\|nip85` · `key import identity <file\|->` | the keys of the installation, and what uses each | v0.1 |
| `token` · `token new <name> [--ops] [--rows-per-minute N]` · `token remove <name>` | the tokens of the web interface and the API | v0.1 |
| `login-link [--token <name>]` | the address that logs a browser in | v0.1 |
| `notify` | send a test alert, and say what each address answered | v0.1 |
| `completions <shell>` | print shell completions (bash, zsh, fish) | v0.3 |
| **Health** | | |
| `status [<part>] [--watch]` | the verdict and what each role does now; with a part, the detail of that part: `collect` (each stage of the flow), `history` (why history is slow or stopped), `relays`, `census`, `disk`, `backup` ([status](#status)) | v0.2 (`collect`, `history`, `disk`); v0.3 (the first screen, `relays`, `census`, `backup`) |
| `doctor [--full] [--strict] [--probe] [--report]` | full check: engines, schema, configuration, folders, invariants, detached parts, disk, census, backup; `--probe` measures the disk and the processor of the host too; `--report` prints one document for a bug report ([doctor](#doctor)) | v0.1; `--probe` v0.3; `--report` v0.7 |
| `health [<role>]` | exit 0 when the role is ready: the Compose healthcheck; with no role, exit 0 while the verdict is `ok` or `warn`: the one call of a script | v0.1; with no role v0.3 |
| `wait` | stay up and do nothing until SIGTERM: Compose runs it in the service `reader` ([deploy.md#reader-service](deploy.md#reader-service)) | v0.3 |
| **Relays** | | |
| `relay list` | relays in the registry (`--scope collected\|known`, `--state active\|dormant\|alias\|blocked`, `--health up\|down\|unknown`, `--socket probe\|connected\|backoff\|refused\|spent\|revisit`, `--network`, `--nip`, `--software`, `--requires`, `--writes`, `--q`, `--country`, `--sort events_30d\|events\|relay\|open_p50_ms\|last_check_ms\|unexplained_share\|reachable_share`, `--limit`, `--cursor`, `--all`, `--candidates`, `--count-by state\|health\|network\|country`, `--format csv`) | v0.3; `--q` and `--format csv` v0.4; `--sort unexplained_share` and `--country` v0.5; `--count-by` v0.6; `--sort reachable_share` v0.10 |
| `relay show <relay> [--sessions] [--checks [--type T] [--since D] [--until D]] [--nip11]` | one relay: the fields of `bigbrotr.relay/1`; `--sessions` lists its sessions, `--checks` its checks, `--nip11` the versions of its NIP-11 document | v0.3; `--nip11` v0.6 |
| `relay alias <url> --of <url>` · `relay alias <url> --none` | make an address an alias of a relay, or a relay of its own again (a new relay map version) | v0.4 |
| `relay add <url>… [--file F\|-]` | ask each URL now: one that answers is a relay from then on, any other one waits for its next turn | v0.3 |
| `relay block <relay> [--dry-run]` · `relay unblock <relay>` | stop collecting and checking a relay (past rows stay); unblock gives it the state back that it had, and it is asked again at once | v0.3 |
| `relay normalize <url>…` | print the canonical form of URLs under URL rules v1; writes nothing | v0.3 |
| `relay sync <relay> --month <YYYY-MM> \| --since D --until D [--dry-run]` | queue one history window of one relay as a `job` row that collect runs; `--dry-run` prints the plan and writes nothing ([collect.md#relay-sync](collect.md#relay-sync)) | v0.3 |
| `relay check <relay>` | test one relay now: whether it answers, its facts, then its class (`nip77`, `paged`, `live`, [collect.md#class](collect.md#class)) | v0.2 (the class); v0.5 (the checks) |
| `relay discover [--dry-run] [--since D]` | run one discovery pass now | v0.5 |
| **Read** (ClickHouse user `reader`) | | |
| `event ID` · `events [FILTER]` · `relay URL` · `relays` · `installation` | a place, with the answer of its page ([places](#places)) | v0.3 |
| `sql [QUERY] [--out FILE] [--dry-run]` | run SQL (`--dry-run`: print the estimate and run nothing), or open the ClickHouse client, as `reader` ([sql](#sql)) | v0.3; `--dry-run` v0.4 |
| `stats events\|replication\|authors\|delay\|deletions\|overlap` · `stats relay <url>` (`--since`, `--until`, `--month`, `--kinds`, `--period`, `--count-by`, `--as-of`, `--limit`, `--cursor`, `--compare previous\|year`, `--format csv`) · `stats` · `stats summary` | the statistics, by the question; with no question the index of the questions; `summary` the headline numbers over time ([stats](#stats)) | v0.4; `stats delay` v0.5 |
| `stats arrival-spread\|spot-checks\|deletion-compliance\|no-holder-left\|selective-absence` | the analytics questions ([stats](#stats)) | v0.8 |
| `stats relay-census\|one-group` | the relays per day by one fact, the events of one group of relays ([stats](#stats)) | v0.5 |
| `stats relay-reach\|zaps` | relay reach, zap receipt amounts ([stats](#stats)) | v0.10 |
| **Data in and out** | | |
| `import <path> [--name <name>] [--again]` | read files of signed events into the record: a file, a folder, or `-` ([import](#import)) | v0.4 |
| `export [filter] [--to <dir>] [--table <names>] [--jsonl] [--with-relays]` | the events of a question as lines on standard output, or a folder with the tables of `bb` as Parquet ([export](#export)) | v0.4 |
| **Maintenance** | | |
| `restore <id> [--from URL] [--dry-run]` | restore into empty engines | v0.3 |
| `reconcile` | copy the relays that one engine lacks, and move the identity sequences above the record | v0.2 |
| `scrub [--sample N]` | compute ids and verify signatures of stored events again | v0.1 |
| `schema json [<document>]` · `schema metrics` · `schema docs` · `schema alerts` · `schema openapi` · `schema changes <older> <newer>` | print the JSON Schema of a document, or the name of every document; the metrics reference ([code.md#metrics](code.md#metrics)); the reference of the `bb.*` views; every alert rule; the OpenAPI document that `/openapi.json` serves ([api.md#openapi](api.md#openapi)); what changed between two such documents ([api.md#versioning](api.md#versioning)) | v0.1; `schema alerts` v0.3; `schema openapi` v0.6; `schema changes` v0.10 |

Global options: `-c, --config <FILE>` (env `BIGBROTR_CONFIG`, default `/etc/bigbrotr/bigbrotr.toml`), `--json`, `-q, --quiet`, `-v, --verbose` (repeatable; `-vv` adds each read of ClickHouse), `--color auto|always|never` (`NO_COLOR` is respected), `-h`, `--help`, `-V, --version`. No other option is global. Every command that prints a list takes `--limit`, `--cursor` and `--all`: `--all` prints every row as text and, with `--json`, one page document per line. The help of a command lists its own options first, then the global ones under the heading `Global options`, then one to three examples under `Examples` (`init` has one for each goal of [product.md#users](product.md#users)); the test `help::examples_parse` runs each example through the parser. No line of a help is longer than 80 columns.

The roles and the commands without a section of their own (`completions`, `health`, `reconcile`, `scrub`, `schema`) are in [Roles and short commands](#short-commands). The roles also serve `/healthz`, `/readyz` and `/metrics` ([deploy.md#monitoring](deploy.md#monitoring)).

There is no `seal` command: a month is never closed for correctness, and `maintain` compacts by harm ([data.md#compaction](data.md#compaction)). There is no `alerts` command: `status` lists the alerts firing now with their fix and the alerts that ended in the last 24 hours, and maintain logs one line per change. A role is never a group of commands: the detail of a role is a part of `status` (`status collect`, `status census`), discovery is `relay discover`, and `rebuild` is a command of its own. A role that is started on a terminal first prints `this runs the <role> role until Ctrl-C; in an installation Compose runs it`, so `bigbrotr maintain` typed to see its commands surprises nobody. There are no commands for engines the user runs outside Compose (a later row, [deploy.md#static-binary](deploy.md#static-binary)).

The first help has the commands in the groups `Start`, `Configure`, `Relays`, `Read`, `Data in and out`, `Care`, `Reference` and `Roles`, then the global options, the exit codes and the page of the documentation of this version. The line of a group of commands is the names of the commands in it. `status` is about now, `doctor` about the record and `config check` about the file, and the line of each says so.

<a id="exit-codes"></a>
## Exit codes

| Code | Meaning | Examples |
|---|---|---|
| 0 | done, possibly with warnings; or nothing to tell yet, and the text says when | `doctor` with a warning; `status` with active warnings; a role stopped with SIGTERM after its last epoch |
| 1 | environment error during the run: a retry later can succeed | ClickHouse or PostgreSQL unreachable; not enough disk for an import; id index being rebuilt; no network; `migrate` waited 300 s for the schema lock |
| 2 | usage or configuration: a retry without a change fails again | unknown option; invalid `bigbrotr.toml`; `--confirm` missing outside a terminal; schema newer than the binary; `init` without a terminal and without `--yes`; `query` over budget (`query-too-broad`); `prune` refused because the file still collects the data; `upgrade` that skips a release; `migrate` without the pre-upgrade backup; a backup target on the data file system, or of another installation; a `restore` of a backup whose registry is damaged |
| 3 | the check completed and found a problem | `doctor` with an invariant above 0 or a broken detached part (also the alert `RecordPartBroken`); `scrub` with wrong rows; a command that reads or changes the record beside a schema that is not the one of the binary (`scrub`, `reconcile`, `prune`, `backup run`, and a `rebuild` of statistics that waited while `migrate` ran); `backup verify` with a proof that failed, or that the target did not take; `restore` with a damaged month, and its plan; `upgrade` with a checksum that does not match; `relay add` with a rejected row; `import` with wrong rows, or with no row of a table; `config check --strict` or `doctor --strict` with a warning |
| 4 | not found | `event`, `relay show`, `relay alias`, `restore` and `backup verify` with an id, a tag or a URL that names no backup; `stats` with a word that is no question of the release |
| 130 | interrupted with Ctrl-C | the command says what it already wrote |

"Not found" (4) and "cannot answer" (1) are different: with an incomplete id index a command never says "not found".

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

By default a command prints what it understood, the plan with sizes, one line per phase, one result line and the next command. A command that runs for minutes or hours in the foreground (`import`, `restore`, `backup verify`, `scrub`, `rebuild`, `doctor --full`) says in its plan whether a person may stop it, on the line `stop`, the last one before the first line of progress: `safe: it writes nothing`, or `do not stop: a restore starts again at zero: run it in tmux`. The key `stop` of its document says the same: `state`, `safe` or `not_safe`, and `detail`, the sentence. Ctrl-C ends such a command with exit 130 and the text of what it wrote. So a lost SSH session is no guess. `-q` prints the result only; `-v` adds detail, and what an answer cost: the rows that ClickHouse read for it and its time. `-vv` adds each statement that a read sent to ClickHouse, with its own rows and time: the names of its parameters and not their values. They are lines of the log on stderr, so a result in a pipe stays as it is.

**Every page of a list.** With `--all` a command reads its list page after page, `--limit` items each (default 100), until `next` is `null`, and prints each page as it reads it, so the memory holds one page: on a terminal one table with one header, and the footer after the last page; in a pipe the rows; with `--json` one page document per line, each with its own `next` (`bigbrotr relay list --json --all | jq -c '.items[]'`). `--all` and `--cursor` exclude each other. A row that enters while the command runs is in the list when its place is after the last page read; a row whose place does not change is there once. A page that fails ends the command with its error, after the pages before it.

<a id="empty"></a>**A list with nothing in it says so.** Where a list prints no text, one line on stderr names what there is none of (`no relay matches`, `no event matches`), so a person can tell "none" from a fault: stdout stays empty for a script, `--json` has its document, `-q` prints nothing, and the exit code is 0. Test: `read::an_empty_list_says_so`.

<a id="first-screen"></a>**The first screen.** What a command prints on a terminal before a person adds a flag follows six rules:

1. **At most 80 columns** on a terminal of 80 columns. A wider terminal gets more columns of a table, never longer lines. The width is `COLUMNS` when it is a number, else the size of the terminal, else 80; a narrower terminal gets the lines of 80. The long column of a table (a URL, a reason) is cut where the line would pass the width, and a sentence of a row stands under it. A fact that is longer than its line breaks between its words, a long value (a URL) is cut at its end with `…`, and a list prints its count and its first three items (`200 relays: wss://nos.lol, wss://relay.ditto.pub, wss://relay.dreamith.to … 197 more`); `--json` and a pipe are never cut.
2. **A mark has two places, and no other.** First on its line, after the label, when it is the state or the result of the whole line (`✓ engines …`, `collect   ● running`, `✗ relays missing in clickhouse: …`). Last on its line, when it flags one value of that line: `!` and `✗` for a value past its threshold (`backup    s3 · last ok 31 h ago !`), `✓` for one fact that the line proves (`release   0.4.0 → 0.5.0 · the next release ✓`). A mark never stands in the middle of a line: a line with two facts to mark is two lines.
3. **A state has its mark.** A role, a relay and a check print the state mark before the state word.
4. **A way forward has its own line**, under what it mends, as a whole command that is never cut (a longer one goes on in the next line; the cursor of a next page is one word to copy, so its line is never broken): after `fix:` a command or a step that changes something, after `more:` one that only reads (`core::service::way`), at column 4 under `ways forward` in an error. A command stands once on a screen, under the first thing that it mends: with nothing to mend, the sentence says so, and what the program does by itself. Tests: `render::a_fix_changes_something`, `render::a_problem_is_named_once`.
5. **A screen of details starts with its answer**: the line `verdict` with its fix while the verdict of the installation is not `ok`; then what holds now of the part in plain sentences, and what to do, a command or a decision in the sentence. `Nothing to do.` stands only beside the verdict `ok`: a part does not see the faults of the others ([what judges what](#judges)). The facts stand under it. The inner numbers (parts, merges, addresses, hashes, the limits of the engines) and the words of the program for its own parts (credit, governor, permits, dedupe, chain, epoch, cold, wanted, bucket, canary), and the rows that hold them, stand only under `-v`; a count that is under `-v` alone changes no answer. An alert that the numbers of a part do not say is said first ([flow.md#alerts](flow.md#alerts)), so no part is calm beside it. In a pipe the answer is the field after `answer`; `-q` prints it alone. The screens: each part of [status](#status), [relay show](#relay), [doctor](#doctor) and [config check](config.md#config-check).
6. **A row says something.** A row whose every fact is none, zero or absent stands only under `-v`. Test: `render::no_empty_row`.

A size of the configuration prints as its shortest exact text with at most one decimal (`6GB`, `512KiB`, `1.5TB` for `"1500GB"` in the file), but in `settings` as the file writes it; an estimate has two digits (`about 2.2 TB`).

<a id="judges"></a>**What judges what.** There is one verdict of the installation, made by one function (`query::status`, [flow.md#alerts](flow.md#alerts)), and no other surface makes its own:

| Command | It judges | It does not say |
|---|---|---|
| `health <role>` | one process: it runs and both engines answered its last look ([deploy.md#ready](deploy.md#ready)), for Compose | whether the installation works |
| `settings` | a file: valid or not, and what it will do | what runs now |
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

One command applies a change of the files: `bigbrotr apply` ([config.md#reload](config.md#reload)). A command never names itself as the way forward. Tests: `fixes::each_printed_repair_repairs`, `screens::no_calm_beside_an_alert`.

<a id="reference-screens"></a>**The look of a command** is drawn in the design of its place, and the page printers of `crates/pages` write it. No file of this repository holds a copy of a screen. For every text: no line is wider than its terminal, also in ASCII; a mark is first or last on its line; a colour is on a mark or on the `error:` or `warning:` that starts a finding, and a pipe has none; a screen of details starts with its answer; and a hostile string in any field stays inert ([security.md#output](security.md#output)).

Marks: thirteen, one meaning each, the same set in the design (`design/study/SPEC.md`, section 9), in this specification and in the binary. Four state marks, before a state word: `●` full (served, up, ok, running, idle), `◐` half (up with failed checks, warn, interrupted, announced), `○` ring (down, fail, absent, not found, not running, paused, stopped, stale), `◌` dotted (unknown). Three message marks: `✓` done or passed; `!` goes on, with something to know; `✗` refused or failed, always followed by a sentence. And `·` separator; `→` from … to; `…` shortened; `—` no value; `█` and `▁` the filled and the empty cell of a progress bar. In a pipe a message mark is its word (`ok`, `warning:`, `error:`), `→` is `->`, `—` stays, `·` is a tab, and a state mark and a bar are left out, because the state word and the percent stand beside them. In ASCII the marks are `*`, `~`, `o`, `?`, `+`, `!`, `x`, `|`, `->`, `...`, `-`, `#` and `.`, each as wide as its mark but `->` and `...`. Color goes on the mark, and on the `error:` or `warning:` that starts a finding, never on the sentence; only bold, dim, green, red and yellow, never a background. ASCII when the encoding is not UTF-8 or with `TERM=dumb`: the `cli` service gets `NO_COLOR`, `TERM`, `LANG`, `LC_ALL`, `LC_CTYPE` and `COLUMNS` from the terminal of the person ([deploy.md#compose-yaml](deploy.md#compose-yaml)), so no flag sets the form. Text that comes from relays or authors is printed with control characters and bidirectional controls as visible escapes ([security.md#output](security.md#output)).

| Value | For people | In JSON |
|---|---|---|
| Counts | exact with separators in results (167,425,709); rounded in text with `k`, `M`, then "billion" (about 21 M events, 1.71 billion events); `G` only with bytes | integers |
| Sizes | GB = 10^9, GiB = 2^30, as in the configuration file | whole bytes (`_bytes`) |
| Ratios | percent with one decimal (19.6 %) | 0 to 1 (`*_share`): one suffix on every document but `bigbrotr.doctor/1` |
| Times | always UTC, always written with "UTC" or "Z" | `created_at` and `t_*` in seconds; an instant of this installation in whole milliseconds (`*_ms`); a day or a month as text; no RFC 3339 text in a document but `bigbrotr.doctor/1` |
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

<a id="json-contract"></a>
## JSON contract

- A command that reads a resource prints the document of that resource as [api.md#documents](api.md#documents) defines it, equal to the HTTP body (the comparison test is in [api.md#documents](api.md#documents)): `bigbrotr status --json` is the body of `/v1/status`, `bigbrotr event <ref> --json` the body of `/v1/events/{id}`, `bigbrotr relay list --json` a `bigbrotr.relays/1` page. `api.md` owns these shapes; this file shows the same examples. Before v0.6 the documents exist only in the CLI; their shapes are already those of `api.md`.
- A document has the name of what it holds ([api.md#documents](api.md#documents)): a thing or a list (`bigbrotr.backups/1`, `bigbrotr.keys/1`, `bigbrotr.tokens/1`); a part of a family (`bigbrotr.status.census/1`); the report of an action (`bigbrotr.backup.run/1`, `bigbrotr.config.check/1`). A rename of a command never renames a document; the two documents that keep an older name are in [status](#status), "The document". A list form is a page as in the API: `{"format", "ok", "items", "next"}`.
- Every document starts with `"format"`; one schema name per shape, the same in `openapi.json`, in `bigbrotr schema json` and in this file.
- Inside a major version only additions: new keys, and new values of an enum documented as open. From v1.0, removing, renaming, changing a type or a meaning makes the next major version, and for two releases after it `--json-format <name>/1` still prints the form before. Before `1.0.0` the name stays `/1` ([api.md#documents](api.md#documents)). Readers ignore unknown keys.
- Types: integers for counts, bytes and Nostr times; decimals only for ratios and speeds; and the three forms of [api.md#conventions](api.md#conventions), "Unknown is not zero": `null` (no value), an absent key (the schema marks it optional), `0` (a count).
- A failed command with `--json` prints a `bigbrotr.problem/1` document on stdout, the same object as an API error ([api.md#errors](api.md#errors)), and the text for people on stderr; the exit code stays the one of the table.
- `bigbrotr schema json <document>` prints the JSON Schema of a document (`schema json backups`, `schema json config.check`), and `bigbrotr schema json` the name of every document, one per line. The `schemars` crate generates it from the Rust type of the document. The gate generates every schema and checks each example document of this file and of [api.md](api.md) against it, and the release attaches the schemas (code.md#ci).
- Every document of a public resource has a command that prints it (`relay list --count-by`, `relay show --nip11`, `stats` with no question among them), so the comparison of the CLI with the HTTP body covers them all ([api.md#resources](api.md#resources)). From v0.6 the head of a column in the text is the `title` of the field in the schema of the document (`core::doc::labels`), never a word of the renderer ([api.md#openapi](api.md#openapi)).
- **The schema of a document** comes from its Rust type alone ([api.md#documents](api.md#documents)). One is committed, because a test of the store reads it: `crates/store/schemas/sql-1.json`.

| Change | Version |
|---|---|
| new key (`doctor` adds `census` and `parts` at v0.3) | `/1` stays |
| new value of an open enum (`"health": "unknown"`) | `/1` stays |
| key renamed or removed; type changed; meaning changed | from `1.0.0` the next major version; before it `/1` stays and changes |

<a id="status"></a>
## status

`status` gives the verdict with its command first, then one line per role with its state, then what was collected, how far history is, the disk, the backup, the other alerts and where they go, and the setup gaps last. It answers "is it working, what did it do, what must I do" on one screen of at most 80 columns ([the first screen](#first-screen)); what the engine feels (the governor, the write chain, the dedupe map, the memory of each service) is the detail of a part, below. Every line is a field of `bigbrotr.status/1` ([api.md#res-status](api.md#res-status)). It reads the status rows in PostgreSQL, so it works when ClickHouse is down ([flow.md#status](flow.md#status)). It exits 0 with every verdict: it worked and reports the state. For a scripted check use `health` (the verdict as an exit code) or `doctor` (the data); `status -q` prints only the verdict line.

`init` gives it right after `docker compose up -d`, when no role has written a number yet. It answers at once: the verdict is `starting`, with exit 0, for at most 2 min after the start of collect ([flow.md#who-watches](flow.md#who-watches)), and the disk is `not known yet`. A script that waits for a healthy installation asks `health`, which exits 1 while the verdict is `starting`. `status collect`, `status history` and `status disk` draw the first row of collect alone: until it is there they exit 1 with the problem `no-status`. So does `status` when no row came in the 2 min, or when collect does not run and the installation is older than its first 2 min, with the commands that start collect and show its log. Tests: `stack::next_block_works_as_pasted`, `status::the_first_row_comes`, `first_row::starting_on_every_surface`.

| Line | Meaning |
|---|---|
| verdict | `ok`, `warn`, `fail`, `starting` or `unknown`, with the first reason and its value: the ten-second answer; of an alert also since when (a time alone is of today), and the alert has no second line. The way forward is on the next line, after `fix:`, or after `more:` when it only reads. A record that this release cannot use comes before all else (`SchemaRefused`), because no role starts on it: its fix is the way back. One whose views or statistics tables are of another release waits for `bigbrotr migrate` ([data.md#views-file](data.md#views-file)), and a ClickHouse that has the rights of another one or refuses the login for `bigbrotr apply` ([data.md#access-file](data.md#access-file)): both are `SchemaBehind`. Then the disk below the collection guard, from a reading of now, not from the last row of collect. `ok` needs a rule evaluation of the last 30 s: without one it is `starting · the first check comes in the first 30 s` while the roles have just started (`starting · the first numbers of collect come in the first 2 min` before the first row of collect), and else `unknown · maintain does not run`, which names each other role that is stopped too, with one command for all of them ([flow.md#who-watches](flow.md#who-watches)). A setup gap never sets it |
| config | only when something is left to do with the files, a line for each with `!`: `bigbrotr.toml has an error, and the roles run on without the edit`, with the first error (the screen is that of the file applied last, and `settings` is the fix); `not applied: <services>`, the engines too, and under it which engines the apply starts again; `generated files stale`; then, after `fix:`, the one way (`config_fix`; [config.md#reload](config.md#reload)) |
| wrong row | only when the row of collect holds a value that no collect gives: each such value with what is wrong and `!`. The other lines hold the nearest value that is possible (`wrong_values`, [api.md#res-status](api.md#res-status)) |
| collect | the state mark and the state (`running`, `paused`, `stopped`, `late`, `stale`); one total, the relays that collect reads, and how many of them answer (an open live subscription and an EOSE received), or `no relay is read yet` before collect has one; then the rest by name: `wait for their first connection` since collect started, with about how long it takes until each had it (at the pace of new connections, then at the rate so far), `connect now`, `have no new connection left` (they wait at most 5 min for the next one of the budget that all roles share, [collect.md#limits](collect.md#limits)), `do not connect now` (the last connection failed; "down" is a word of the census alone, [census.md#health-word](census.md#health-word)), `wait` (their host is paused after a refusal), `refuse` this installation ([census.md#refusals](census.md#refusals)), `let only a known key read`, `refuse a question for all events` and `blocked the last live question` (no live connection before their next probe, [collect.md#no-live](collect.md#no-live)), `are read each hour or each day` (beyond the live budget, [collect.md#relays](collect.md#relays)) and `are not live for the traffic limit` ([flow.md#live-cap](flow.md#live-cap)); new events stored per second, 1-minute average; the live lag, from receipt to acknowledged write (`lag.live_p95_s`, [api.md#res-status](api.md#res-status)), with `!` above its target of 5 s, and not while a relay waits for its first connection: what that relay sends meanwhile comes later than any lag says. A value that a rule judges says for how long it holds and when it becomes an alert, until the alert fires: `live 16.8 s behind for 2 min, an alert after 5 min !`, `no relay answers for 40 s, an alert after 10 min !` (`pending`) |
| census | the state; the age of the last check (`no round has ended yet` before the first); with `-v` the end of the last round of checks and the relays by health, which `status census` has too |
| serve | only where serve ran (v0.6): the state; its address on this host with the access mode; the requests since its start (`127.0.0.1:7070 private · 1,204 requests`). In Compose that is the published port, `BIGBROTR_HTTP_PORT` as the container has it, not the address inside the container |
| maintain | the state; the next jobs (`no job is planned` with none); from v0.4 the month that `keep` removes next, announced 24 h before ([config.md#keep](config.md#keep)); from v0.9 `text index build (41 %)` while maintain builds the index of the search ([config.md#search](config.md#search)), and `text index stopped: not enough memory for a merge` after a stop ([config.md#search-guard](config.md#search-guard)); `statistics waits for live` and `backup waits for the end of statistics` while a job gives way ([flow.md#jobs-wait](flow.md#jobs-wait)); from v0.10 `author_dist waits for 3.7 GB of free space · needs 0.4 GB more free space` while the disk has no room for the run of that table ([statistics.md#author-dist](statistics.md#author-dist)); `overlap failed for 2019-12: there was not enough memory for it · 3 tries since 2026-12-29 02:54 UTC` while the last run of a statistic failed, three of them and then their names, with `behind them: replication_month`, and as the first of the next jobs `overlap again in 17 min` ([statistics.md#failed](statistics.md#failed)); below a disk guard the jobs that it holds and the free space that they wait for ([flow.md#days](flow.md#days)) |
| stored | the events that the record has got, from relays and from imports (`stored`), which is the answer of `bigbrotr events --by kind` too; the relays that gave them, no number of relays with `provenance = "off"`, because nobody wrote it down; where something was imported, the first number is what the archive holds and beside it stands what came from relays (`147,835 events · 3 from 1 relay`); then the new events of today and of yesterday from relays (UTC days, `seen`). The writer counts them at each acknowledged epoch and keeps them in the PostgreSQL table `seen`, one row for each lane of its writer, so the line holds with ClickHouse down. Before the first acknowledged epoch (`seen` is `null`) the line reads `stored    nothing yet`, and with an import before it the events of the import and `nothing from relays yet`; an installation that only imports has its events alone. Under it stands the number of sightings with its day, `8.30 billion sightings up to 2027-05-17`: the [one count](statistics.md#sighting-count), of the closed insert days and of the imports in them. Before the first closed day it reads `31,880 sightings so far, at 10:14 UTC`, with more than 2 M rows `at most 15.3 M sightings so far, at 10:14 UTC`, whose short form is rounded up, and with ClickHouse down `sightings not read this time`. The command takes the login that its container has, so the line is the same in the container of each role; with no password of a ClickHouse user it reads `sightings no login here`. The census reads no `memory`, so the file in its container has none: `status` goes there by the least one, and a line of its log says it. The read has 3 s, and the rest of the screen does not depend on it. A count of a million or more is rounded with `about` (`58.2 M`, `1.71 billion`; never `G` for a count): a repeated body counts until a merge removes it |
| import | the import that started last: its run, its source, the new events that it stored, `rows were left out` with `!` when its report says so, and when it ended, or that it has not (`not ended, started 3 min ago`: it runs, or the same command goes on). Where collect runs, until a day after its end; no line before the first import |
| prune | only while an action of `prune` or `keep` has not ended: its form, never the key or the ids, with `!` and when it started; that an answer can still hold what it removes; and what ends it when it stopped in the middle: `maintain`, in minutes when nothing holds it up (no room on the disk for its rewrite, an `ids` that is not whole, an import that is written), or with no `maintain` its next start or the next `prune` ([data.md#stays-removed](data.md#stays-removed)) |
| history | the relays whose history is done, of all collected relays, and those that are begun, or with nothing left to ask those that history does not ask (a relay of class `live` gives none): `0 of 1,812 relays done, 357 begun`; and how many days are left, `about` or `at least` ([flow.md#history-days](flow.md#history-days)), with no days while `days_left` is `null` (the first hour of collect, too little that came to tell, or no history left), and `only the newest profiles and lists from before 2026-06-28 are left` once the months of every relay are done ([collect.md#present-state](collect.md#present-state)); `status history` names what sets the end, the events received and the rate; `stopped: the disk is almost full` with `!` while the free space is below the history guard (`disk.free_bytes` below `disk.history_guard_bytes`, [flow.md#disk](flow.md#disk)) |
| traffic | only with `transfer_per_month`: the bytes of this calendar month against the cap, both in the unit of the cap (`0.6 of 1.5TB this month`, and `less than 0.1` for bytes that round to nothing in it); while the cap keeps relays out of live, `live on 380 of 1,812 relays`, those with a live subscription, and how many the cap keeps out of live; and with `!` that the cap is reached ([flow.md#live-cap](flow.md#live-cap)) |
| network | only while the network carries less than the file asks for: the new connections a second of all roles, the most that the file sets, the pace that broke the network last and how long ago, and in how long the pace is that of the file again by itself; with `!`, that the network takes no new connection now, or none over IPv4, with the command that names the relays of the canary, for the case that other programs do connect; or none beside so many open ones, with the two things that help: the key `[resources] connections` with a value that fits, or another network ([collect.md#learned-pace](collect.md#learned-pace)). `status collect` has the same line, and its first sentence says it |
| disk | the ClickHouse data, the free space of the data folder's file system, with the size of that file system from the alert `DiskLow` (`41 GB free of 466 GB`, `disk.volume_bytes`), and the time left before the history guard at the growth of the last 7 days; no folder name, which `status disk` gives; `!` from the alert `DiskLow`, or below the history guard with the time until that alert, `✗` at the collection guard |
| rank | from v0.10: the last run of the ranking with its insert day and its passes; behind a run that did not converge, the run that stays in force; behind one whose keys are gone, as after a restore, "its keys are gone, it is computed anew" with the time since which the new run is due, or "back some minutes after the statistics are complete"; or the graph that needs more memory than the bound, with its keys, its follows, the need and the bound ([statistics.md#rank](statistics.md#rank)); no line without `[rank] seeds` |
| memory | only when collect uses more than 90 % of its limit: `collect` and both values, with `!`; of the engines `status` knows the limit alone |
| alerts | each other firing alert, which the verdict does not name (`-v` names each), with its severity, the instant it started, its value, and its way forward on the next line; then the alerts that ended in the last 24 hours (`ended in the last 24 h: DiskLow 02:10 → 03:40 UTC`); no line with none |
| notify | `on` or `off` for each alert target ([deploy.md#monitoring](deploy.md#monitoring)), never a URL; the last alert sent and whether the heartbeat runs, which `setup` says when it is off; `off` is a setup gap, never a warning; while the verdict is `fail`, `heartbeat stopped at` with the start of the alert that the verdict names, and while it is `unknown`, `heartbeat stopped`; a target that takes no post is a line of its own, with the HTTP status and a time: since when the alert fails (`✗ last alert failed since 2027-05-11 09:52 UTC: HTTP 503`), and for the heartbeat, which is not retried, its last request (`✗ last heartbeat failed at 2027-05-11 09:52 UTC: HTTP 500`); no line with both targets off, which `setup` says, and none before maintain has run |
| the version line | the version, the time since the oldest role started, the instant of the answer; with `-v` the hash of the file that `status` reads, with `applied` when the file is applied to every running role ([config.md#reload](config.md#reload)) |
| setup | the parts of the installation that are not set up: `backup none` (no backup target) or `backup off` (each backup is refused, as after a restore: `status backup` says why and the way on), `notify off`, `heartbeat off`, `ranking off` (v0.10), then the page that says how to set each (`setup` of the document gives the steps); not printed when every part is set ([deploy.md#setup-gaps](deploy.md#setup-gaps)) |
| more | the parts that the binary has; not in the first hour, where `try` stands |

A role that has a row and does not work prints what it is, and under it, after `fix:`, the command that starts it: `○ stale` with `last tick 31 s ago, its last numbers:` and the numbers of that tick; `◌ no state` for a collect, a census or a maintain that has not given a first tick, with no command while the verdict is `starting`. A role that is `late` has `●`, the age of its last tick and its last numbers, on collect the reason too (`a write takes long` when an epoch waits, else `an engine or the disk is slow`), and no command that starts it: it runs ([flow.md#late-role](flow.md#late-role)). The answer of a part that is about collect says it too, with the command that shows its log; after 10 min, when collect can hang, with `bigbrotr status` in its place, whose verdict judges that, and with no reason but the epoch that waits. A `backup` line needs a target and a `notify` line a target that is on: with neither the `setup` line says it.

Where the file names no relay (`relays = []`, [config.md#which-relays](config.md#which-relays)) or every kind is `skip` ([config.md#questions](config.md#questions), from v0.5), no collect is to run. The first screen then has no `collect` and no `history` line, no `stored` line when nothing was ever collected, and never the form of the first hour. `status collect`, `status history` and `status relays` answer that collect does not run and there is nothing to do; the first two print nothing else, and `status relays` names the paused hosts too, which the census does not ask either. `status disk` has the line `collect   does not run`. With `relays = []` and no ranking to send no census is to run either: the first screen has no `census` line, and `status census` answers that there is nothing for it to do. `relay show <relay>` has the measures of the census and says `not collected`, also when an earlier collect left a row of the relay.

<a id="first-start"></a>The first hour has its own form: the verdict says `first start`, `stored` says since when, and a `try` block names three commands that answer at once. It is printed while `seen` is `null` (a new installation, or one with no network: the verdict says `first start` alone and the line reads `stored    nothing yet`) or its first epoch is younger than 1 hour. Its words stand beside `ok` alone: an installation that collects nothing gets its `NothingLive` after 10 minutes, at the first start too.

**Parts.** `status <part>` gives the detail of one part of the first screen, and `--watch` redraws the first screen or a part every 2 s until Ctrl-C (exit 130) or until the reader closes the pipe: on a terminal in the place of the last one; outside a terminal each read after the one before, with no control code, and with `--json` one document for each read. A read that fails prints its problem and the next one is tried; when the first one fails the command exits with its code. One idiom, so a part is found by its name:

| Part | What it prints |
|---|---|
| `status collect` | whether collect keeps up, and what holds history, with the key that makes it faster or that no setting does ([flow.md#history-limit](flow.md#history-limit)), or why it is late; the relays, the connections of live and of history that are open beside the most that may be, the events, the traffic of live and of history, and the memory of each service against its limit. With `-v` the limits of the engines, and each stage of the flow with what is in flight, the oldest item, the rate and the use; the governor line (credit, parts, merges, the ids that wait for a body), the write chains of live and of history against their epochs, the lag of each step, the share of received events that the dedupe map answered, and of repeated bodies; then the bottleneck, or that no stage is at its limit ([flow.md#status](flow.md#status)) |
| `status history` | whether history goes on, how fast and why no faster; the relays whose history is done, and the months done of the months to do, each relay counting its own; the speed, the share of the credit in its cap. With `-v` its bytes, and each value that limits it beside its threshold, with `!` when it is past it, `✓` when it is not and no mark when the last tick did not read it. The first sentence names each limit that holds history, the total cold quota ([flow.md#cold-quota](flow.md#cold-quota)), the memory of history ([flow.md#history-memory](flow.md#history-memory)) and the traffic of the day with the time when history goes on ([flow.md#transfer](flow.md#transfer)) among them, with its command. With no such limit it names what most relays wait for, with the key that makes history faster or that no setting does ([flow.md#history-limit](flow.md#history-limit)). Then the day down to which half of the relays are done, how many days are left, `about` or `at least`, with what sets the end, a host or a limit that all share, or why that is not known yet ([flow.md#history-days](flow.md#history-days)), and what comes after it: the newest profiles and lists from before `since`, with the relays that give them already or still ([collect.md#present-state](collect.md#present-state)), the events received with the rate of the last hour, and the relays by what they wait for ([flow.md#history-progress](flow.md#history-progress)) |
| `status relays` | how many relays are not read live, then each of them with its reason in five groups: `not live`, beyond the live budget, the per-address cap or the traffic limit, read by the revisits; `refuse`, the relays that refuse what live asks, each with what it refuses, until their next probe ([collect.md#no-live](collect.md#no-live)); `waiting`, the hosts that are paused for a refusal, with the answer that refused; `spent`, the relays with no new connection left in the budget that all roles share ([collect.md#limits](collect.md#limits)), with the time of the next one; `backoff`, the relays whose last connection failed, with the last error, the failed attempts and the next one. A relay whose host is paused stands under its host and in no other group. The status row of the relay says which limit or which refusal holds it out of live (`no_live`, [data.md#postgresql](data.md#postgresql)). A terminal shows the first 10 of each group and the count of the rest, a pipe and `--json` every one. With an explicit `[collect] relays` list only the relays of the list. What the sockets of one relay do is in [relay show](#relay) |
| `status census` | whether the census checks the relays, and how many are up; the census loop, the registry counts by state and health, and what each relay took of the publications; with `-v` their addresses, the rounds, the counts per network, the vantage, discovery, the write probe, publication and the canary ([census.md#reading](census.md#reading)) |
| `status disk` | whether there is room and what stops now; the free space, with the age of the reading when it is older than 3 ticks, and a collect that does not run with the command that starts it, because nothing resumes without it; an engine refusal that is off, and until when ([flow.md#refusal-off](flow.md#refusal-off)); the growth, who uses the file system, and what each table holds: its rows, its size and the size of a row, the largest first (on a terminal the first eight and the sum of the others). Its rows are those of the parts, so a copy that a merge will take away still counts. While no threshold is reached, nor in less than 14 days at this growth (as `DiskLow`, also while no rule is evaluated), a terminal says at which free space history and live stop, and `-v` has the rest, as a pipe does: the guards and the room before each, the whole months that `prune --before` can drop now with their sizes, and ways forward. On a disk without that room they stand on the first screen ([Errors under stress](#errors)) |

**The document.** `--json` prints `bigbrotr.status/1`, and each part prints its own document (`bigbrotr.status.collect/1`, `bigbrotr.status.census/1`, and so on): a part of `status` takes the family name `bigbrotr.status.<part>/1`; no other rename of a command renames a document. [api.md#res-status](api.md#res-status) owns every field, those of the first screen among them: `seen`, `traffic`, `alerts_ended`, the history fields and the role state `paused`.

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
      "relays": { "live": 1642, "beyond_live_budget": 0, "beyond_traffic": 0, "no_live": { "auth_required": 0, "blocked": 0 }, "connecting": 0, "first_dial": 0, "first_dial_s": null, "spent": 0, "backoff": 158, "paused": 9, "refusing": 3,
                  "history": 1812, "history_done": 1211, "history_begun": 598 },
      "ingest": { "events_per_s": 34.7, "received_per_s": 336.0, "dedupe_hit_share": 0.996, "repeated_bodies_share": 0.0002 },
      "governor": { "history": "goes", "history_since_ms": 1810366800000, "parts_max": 87 },
      "history": { "received_events": 1911402733, "received_bytes": 1204118000000, "bytes_per_s_1h": 4810000.0,
                   "reached": "2024-03-01", "held_by": "bandwidth",
                   "waits": { "asked": 214, "host_pace": 96, "host_pace_at_key": 41, "hourly_connections": 12,
                              "relay_wait": 138, "memory": 0, "sockets": 141,
                              "history": 0, "own_fault": 0, "own_fault_clock": 0, "own_fault_path": 0 },
                   "days_left": 9, "end": "bandwidth", "present": null },
      "bottleneck": "sockets", "clock_offset_s": 0 },
    "census": { "state": "running", "config_applied": true, "since_ms": 1810096800000, "heartbeat_age_s": 7,
      "last_check_ms": 1810625280000, "last_round_ms": 1810625700000, "clock_offset_s": 0,
      "relays": { "up": 1682, "down": 127, "unknown": 3, "refusing": 3,
                  "addresses": 1240, "addresses_cdn": 61 } },
    "maintain": { "state": "idle", "config_applied": true, "since_ms": 1810096800000, "heartbeat_age_s": 9,
      "next": [ { "job": "backup", "at_ms": 1810633800000 }, { "job": "backup_verify", "at_ms": 1810635600000 } ],
      "keep": null, "text_index": null, "rank": null, "indexes": [],
      "waiting": [], "waits_for_space": null, "failed": [] } },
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

<a id="relay"></a>
## relay

The registry and its rules (URL rules v1, candidates, validation, aliases, state and health) are in [census.md](census.md). State words: `active`, `dormant`, `alias`, `blocked`; health words, only inside `active`: `up`, `down`, `unknown`; a candidate is `waiting` or `expired`. A relay that refuses this installation is shown as such, never as `down`. Every count of relays carries the count of their distinct addresses, CDN addresses apart ([census.md#reading](census.md#reading)), on a terminal with `-v`.

`relay list` reads the registry (PostgreSQL), the per-relay status row of collect and the statistics tables. Every column and the footer are fields of `bigbrotr.relays/1` ([api.md#res-relays](api.md#res-relays)):

A terminal of 96 columns adds `SEEN 30D` (`18,204,118`), one of 120 columns `ON NO OTHER 2026-11` (`3.1 % (of 1,294 covering)`), and one of 140 columns `REACH` (`97.1 %`, the reachable share of `stats relay-reach`), each with a sentence under the footer that says what the column counts. Where collect reads no relay, `SEEN` with the events of the whole record stands in place of `SEEN 30D`. A relay that nothing asks has `not asked` under `HEALTH`, and `-v` says why ([census.md#sentence](census.md#sentence)). `relay list -v` prints under each relay its [facts of a choice](api.md#relay-facts), those that `relay show` has on the lines `keeps`, `access`, `writes` and `declared`. A pipe has every column at any width, then four with the same facts: what the relay asks for, what it did with a write, what it keeps and the number of authors that declare it; and `--json` every field. The mark of a relay is that of its health while it is `active` (`●` up, `◐` up with failed checks in the last 24 h, `○` down, `◌` unknown), and the line under a `◐` says them ([census.md#failing](census.md#failing)); a relay that is `dormant`, `blocked` or an `alias` has `○`, and one that refuses this installation `◌` in `relay show`.

`CLASS` is the relay class found by `relay check` (`live`: the relay gives no history). `OPEN P50` is `open_p50_ms` (it is not a round trip): the median of the census `open` checks of 24 h, TCP connect to upgrade, from this installation. `SEEN 30D` (`events_30d`) and `ON NO OTHER` (`seen_on_no_other`) read the statistics and coverage tables, so they are `—` (null) before v0.4. `ON NO OTHER` always carries its denominator `relays_covered`; `relay show` splits it by whether the author declares the relay. When `relays_covered / relays_collected` or `weighted_share` of that month is below `low_coverage_ratio`, the header reads `ON NO OTHER 2026-11 (low coverage)`: the flag is month-wide, never per relay, and the number is never hidden ([statistics.md#coverage](statistics.md#coverage)). The footer prints `matching` and the `counts` above 0, and names the command that has each count and the addresses; health counts are `bigbrotr status census`.

Filters and order use the words of the API: `--scope collected|known`, `--state`, `--health`, `--network`, `--nip` (tested where a test exists, else declared, [census.md#checks](census.md#checks)), `--software`, `--requires auth|payment`, `--writes <words>` (what the relay did with the event of the write probe, the words of `writes.word`: `kept,stored`), `--q <text>`, `--country <code>` (v0.5), `--sort events_30d|relay|open_p50_ms|last_check_ms` (a value of `--sort` is the name of a field), from v0.5 `--sort unexplained_share` (the `unexplained` removals as a share of the ids audited in the last complete month, highest first; relays that are not audited last), and from v0.10 `--sort reachable_share` (`reach.reachable_share`, highest first; relays not measured last), `--sort events` (the events of the whole record seen on the relay, highest first), `--limit`, `--cursor`. With no `--scope` and no `--sort` the list has the start values of the API: where collect does not run it holds every known relay, by `events`, and its column `SEEN` has that number in place of `SEEN 30D`. From v0.4 `--format csv` prints the rows of the page as CSV: its header is the field names (a file for programs), never the titles. From v0.6 `--count-by state|health|network|country` prints the counts of the matching relays by that word (`bigbrotr.relay_counts/1`) in place of the list. The aliases are `--scope known --state alias`: they have no flag of their own, and from v0.4 the last line of the list names that form. `--health down` and `--socket <state>` show the socket columns instead (socket state, attempts, next attempt, last error or last refusal; examples, `--socket refused` among them, in [collect.md#backoff](collect.md#backoff)). `-q` prints only URLs; outside a terminal the table is tab-separated with no header; `--json` prints a `bigbrotr.relays/1` page, the body of `GET /v1/relays` with the same filters.

```
$ ./bigbrotr relay list --health down -q
wss://relay.example.net
$ ./bigbrotr relay list --json | jq -c '{format, n: (.items | length), counts, next}'
{"format":"bigbrotr.relays/1","n":100,"counts":{"collected":1482,"known":21604,"paused":9,"refusing":3,"candidates":1184,"aliases":27,"addresses":{"collected":1103,"collected_cdn":58,"known":11870,"known_cdn":476}},"next":"eyJrIjpbMzgyMDQxMTcsIndzczovL3JlbGF5LmV4YW1wbGUuY29tIl0sImYiOiIzYTllNWMxN2QwYjJmODQ2In0"}
```

`relay list --candidates` prints the queue of the URLs that are found and not validated, in the order of the URL: the URL, the network, the source, `waiting` or `expired`, the attempts, the next attempt and the reason of the last failure ([census.md#validation](census.md#validation)). A candidate is not a relay, so the page is a document of its own, `bigbrotr.candidates/1`, and a filter or a sort of relays beside `--candidates` exits 2. The number after the rows counts the whole queue.

`--socket <states>` (`probe`, `connected`, `backoff`, `refused`, `spent`, `revisit`) and `--health down` alone ask about the socket of collect, so they print its columns in place of `CLASS` and what follows it; the two examples are in [collect.md#backoff](collect.md#backoff).

`relay show` gives everything known about one relay, and what collect does with it now. Its first sentence says how the relay is and how it is read. The line `relay` carries the URL and the relay number, the number that logs and notifications print in place of a URL ([security.md#logs](security.md#logs)); the number is also a way to name the relay ([Grammar](#grammar)), so it is printed with no thousands separator. Its last two lines, after `more:`, name the other views of the same relay, a whole command on each: `bigbrotr stats relay <relay>` and `bigbrotr relay show <relay> -v`. The document is `bigbrotr.relay/1` ([api.md#res-relay](api.md#res-relay), content fixed by [census.md#reading](census.md#reading)) with two more keys, which `GET /v1/relays/{relay}` does not have. `now` is the row that collect writes for the relay, read from PostgreSQL ([flow.md#status](flow.md#status)), `null` for a relay that collect does not read or has not read yet. `collect` has the state of collect, the age of its last tick, what holds a late one and `clock_offset_s`, the same as `status` ([flow.md#late-role](flow.md#late-role)), and `live` and `now` are of that tick; it is `null` for a relay that collect does not read, and while no collect has given a tick. While collect does not run, is late or waits for the disk, the first sentence says so in place of `Nothing to do`, with the command to go on. The rate, the history of the day, the failed attempts, the next one and the last error are lines of `live`; the budgets of the host, the spot checks, what the relay serves, the invalid events, the silences, the read pauses, the cold rows and the ids that wait for a body stand under `-v`. From v0.6 `relay show <relay> --nip11` prints the versions of the NIP-11 document of the relay (`bigbrotr.nip11/1`).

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
| removals | `collection.removals`, by cause; "not asked again yet" when `audited` is 0; `deleted` in its word where the requests are not known ([statistics.md#not-known](statistics.md#not-known)) | v0.5 |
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

The text after the state is the one sentence of the relay ([census.md#sentence](census.md#sentence)). In a run of refused rounds it says since when the relay refuses this installation in place of its health, and the `refused` line below says what that means: "waiting (rate limit)" for a run shorter than 7 days, "refuses this installation" from then on ([census.md#refusals](census.md#refusals)). Under the sentence of a `down` relay stands how many other monitors see it up ([census.md#seen-by](census.md#seen-by)): 0 of them points to the relay, a few of them to the network of this machine.

`--sessions` lists the relay's sessions, newest first, as a `bigbrotr.sessions/1` page (the body of `GET /v1/relays/{relay}/-/sessions`). `--checks` lists its checks, newest first, as a `bigbrotr.checks/1` page (the body of `GET /v1/relays/{relay}/-/checks`), with `--type`, `--since` and `--until`; it is the CLI path of the 30-day health trend of the relay page ([web.md#relay](web.md#relay)). At v0.3 and v0.4 the page holds the `open` and `read` checks; from v0.5 every check. `WINDOW` is in `created_at`. A terminal of 96 columns adds `MISSING` to the sessions, one of 120 columns `ACCESS` and `TOOK`.

`relay add` asks each URL now, one question as collect asks it ([collect.md#names](collect.md#names)). One that answers as a relay does is a relay of the registry from then on. One that gives no answer waits with the addresses that events name, as one that a person named: collect asks it again, ever more rarely, and the line says why and when. With a list in `[collect] relays`, collect does not read the registry for new relays: the line of a relay that is not on the list says `not read: the file names its relays`, also of one that was known already, and the command prints the line to add to the file. Exit 3 when at least one URL was rejected.

```
$ ./bigbrotr relay add 'wss://Relay.Example.org/' wss://nos.lol https://relay.example.com
✓ wss://relay.example.org   it answers: relay 412 · not read: the file names its relays
· wss://nos.lol             already known: relay 17, active
✗ https://relay.example.com rejected: scheme must be ws or wss (R1)
1 added · 1 known · 1 rejected
! collect reads [collect] relays in bigbrotr.toml, a list of 100 URLs. To collect this relay,
  add this line to that list:
    "wss://relay.example.org",
  then: bigbrotr apply
$ echo $?
3
```

`relay normalize` prints the canonical form and the URL rules that applied, each in words with its number (`lower case (R2) · no final slash (R7)`); the example is in [census.md#url-rules](census.md#url-rules).

`relay block` stops collection and census checks of a relay at once; its past rows stay. A URL that is not in the registry gets a `blocked` row, so discovery skips it. Only the user blocks and unblocks; `relay unblock` keeps the id: a relay that was `active` is `active` again, and collect connects to it at its next read of the registry; any other one is `dormant`. The census checks both at once ([census.md#cadence](census.md#cadence), "Unblocked"). The answer says which of the two asks it next (`next` of `bigbrotr.relay.unblock/1`: `collect` or `census`), or why nothing does: `not_listed`, `[collect] relays` is a list without it; `network_off`, `[collect] networks` does not hold its network; `not_running`, the role that would ask it does not run. Until that check every surface says "unblocked, being checked", or of a relay that nothing measures that its health is not measured ([census.md#sentence](census.md#sentence)). `--confirm` takes the host or the canonical URL of the relay, in `relay block` and in `relay alias` alike; `--dry-run` prints the lines above the prompt, reads the engines, changes nothing and exits 0. Those lines say how the relay stands, whether collect has a connection to it, and how many events it gave by the count of the last night. A block that `--confirm` names reads and writes PostgreSQL alone, so a relay can be blocked while ClickHouse does not answer. A URL in a command that a text gives to copy is in quotes when a shell would read one of its characters.

```
$ ./bigbrotr relay block wss://spam.example.net
Block wss://spam.example.net (relay 9114, active, online)?
collect closes its connections within a minute.
Nobody asks it any more, and nothing new is stored from it.
Its 12,881 events stay in the record.
Type the host to confirm: spam.example.net
✓ wss://spam.example.net · relay 9114 · blocked (was active)
  collect closes its connections within a minute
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

On a terminal the question names both relays, their numbers and states, and says that the events of the address count under the target from the next relay map.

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

`relay check` and `relay sync` print what collect does for one relay; examples in [collect.md#class](collect.md#class) and [collect.md#relay-sync](collect.md#relay-sync). `relay check` tests one relay now, and it is the one command that does: it asks one question and the facts of the relay, prints them, then finds the class of a relay that it can reach ([collect.md#class](collect.md#class)). It stores nothing of them: how a relay stands is what collect saw. `relay sync` takes one window: `--month`, or `--since` with `--until`. `relay add` (its validation), `relay check` and `relay sync` open their connections through the same per-relay and per-host connection budget as the roles: they read the host pause and count their connections and requests in the same PostgreSQL columns, so the total holds across the roles and the CLI ([collect.md#limits](collect.md#limits)). `relay check` reaches a relay as collect does: over the proxy for an `.onion` one when `networks` holds `"tor"`, with the kinds of the file, and with the identity key for a relay that asks for a login when `[collect] auth` is `"on"`. `relay add` and `relay check` name the contact of `[identity]` in their requests, so an error in `bigbrotr.toml` ends them with exit 2 before a connection.

<a id="census"></a>
## census

`status census` prints the census loop (the last `open` and `read` checks, the next ones), the registry counts by state and health with their addresses, the relays waiting (rate limit) and those that refuse this installation, the `limited` rounds, the counts per network, the vantage, the last 24 hours of discovery, the write probe, publication with the number of `active` relays that it does not announce, and with `-v` the canary; the file gives the canary pool, so a file with an error ends it with exit 2. The files in the containers of collect and maintain do not say all that is published, so it exits 2 there too. `relay discover` (v0.5) runs one discovery pass of the census over the stored events now, from the `cli` service, and prints what it found and wrote; `--since D` reads the insert days from D on again; `--dry-run --since 24h` writes nothing and prints what each source found, the URLs the rules rejected and the per-event and per-host caps. Both outputs, and the document `bigbrotr.status.census/1`, are fixed in [census.md#reading](census.md#reading) and [census.md#sources](census.md#sources).

<a id="event"></a>
## Places

A place of the product ([web.md](web.md)) has one word. Its page, its data behind `/v1` and its command have that word: `/event/ID`, `/v1/event/ID`, `bigbrotr event ID`. The command is not written for each place: it comes from the same definition as the page (`Served`, `crates/serve/src/place.rs`), and it asks the same question. So a new place has its command at once, and the three cannot say different things.

| In the place | In the terminal |
|---|---|
| a name in the address, `/event/{id}` | an argument: `event ID` |
| a place under it, `/event/{id}/relays` | an option: `event ID --relays` |
| a parameter, `no_answer_for=7d` | an option: `--no-answer-for 7d` |
| a section of the page, `#versions` | an option that prints this part alone: `--versions` |

The first page, `/`, is `bigbrotr overview`, as its data is `/v1/overview`. `compare` takes its two to four relays as words: `compare nos.lol relay.example`. `tag t` is one name, and `tag t ferry` one value of it. Several words after `search` are one question, and need no quotes. `search WORDS` prints the one thing that the words name, as the page goes to it, or else what it found; with `--json` its address is in `opens`.

A parameter never has the name of a section: `pubkeys --rank` is the section, `pubkeys --rank-up-to 1000` the choice.

Each of them takes the options of this table too.

| Option | What it does |
|---|---|
| `--json` | the answer of `/v1`, or with a section its list alone beside `as_of` |
| `--csv`, `--tsv` | the rows of the list: that of the section, or the one that has the word of the command (`relays --csv`) |
| `--all` | no limit: every row of the answer, and with a list page after page; with `--json` each page is a line |
| `--watch` | the same again every 2 s, until Ctrl-C |
| `--signed` | where the place has a signed Nostr event: that event alone, as one line of JSON, for a client or for the check of its signature |

The screen says at its end which parts it did not print, and under a list how much of it stands there. With `--csv` and `--json` a list that goes on says so on stderr, with the cursor for `--after`, so a pipe has the rows alone. The text of strangers is safe on a screen, and the JSON has each hidden character as its escape ([security.md#output](security.md#output)).

`events` takes a whole filter of NIP-01 as its argument too, one JSON object in quotes, in place of the options that say the same (`--id`, `--author`, `--kind`, `--tag`, `--since`, `--until`, `--search`); `--relay`, `--order` and `--by` stand beside it: `events '{"kinds":[1],"#t":["ferry"]}' --relay nos.lol`. An option of a list takes its values with commas; `--tag` is given again for a second one. `events --follow` goes on with what comes from now on, in the order in which it came here, until Ctrl-C: a row each, with `--json` a line of JSON each. It starts at an earlier time with `--arrived-since`, and at the `next` of an answer with `--after`. Test: `places::a_command_is_the_address_of_its_place`.

An id of an event is hex, `note1…`, `nevent1…`, `naddr1…`, `kind:pubkey:d`, or the short form of a table, `c25bcd77…ea93`. `event ID --relays` lists every relay with its state; `--state not_found` those with one state, `--relay URL` one relay, whatever its state.

`relay URL --checks` lists the connections to a relay, each with what it was opened for and what it got. `--type check`, `reading` or `live` lists those of one purpose, `--since` and `--until` those of one time ([api.md#time-values](api.md#time-values)).

**Exit codes**: 0 with the answer, 4 when the record does not have what is named, 2 for a question that the place does not take, 1 when it cannot be answered now. A name in the place of a pubkey, and a word in the place of a kind, are refused with the command that finds the right one: `bigbrotr search fiatjaf`, `bigbrotr kinds`. It does not guess a pubkey from a name. An event whose index of ids is being rebuilt is never "not found": that is 1.

`pubkey KEY --seen-from PUBKEY` gives the place of a pubkey as another one sees it ([api.md#res-rank](api.md#res-rank)). It reads the graph of the ranking for its one answer: some seconds for 50 million follows (estimate).

`relay` has commands of its own beside the place, which change something: [relay](#relay).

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

The answers are documents of [api.md#res-stats](api.md#res-stats). A text is its items, then a line for each fact that changes how they are read: `missing` with its words; `period` when the command named no start, the last 30 days or the last 12 months ([api.md#res-stats](api.md#res-stats), "Which periods an answer holds"), with the command that gives all under it; and `complete`, the last insert day with the relays covered of the last month, by its name when the answer has others (the percent is the share weighted by events), after a line that names the months of low coverage. `-v` adds `meaning`, what is counted and among what, and the coverage of each month, or of each month and kind for `replication`. A ranked answer (one period, the largest number first) has from 100 columns, when it takes no other column its room, a bar beside its first number; the first page of a walk says it for all of them. A page with more after it has bars only when its order is by that number, as that of `cited` and of `events --sort events` is: in any other a later page can have a larger one, so `author-volume` has none there. `cited` names its one insert day, `no-holder-left` that other relays may still have the event, and `relay` that its list of days has the last 30. `selective-absence` prints the other causes of a missing event before its first number, always. `events on` is the distribution of one item, by the number of relays, as `by events` is by the events that an author signed and `delay` by the time to the first live arrival: with more items in the page only `--json` has it. `HALF IN` and `95 % IN` are the ends of the buckets that hold the median and the 95th percentile, `early` for a first arrival before `created_at`; `LATE` counts the first live arrivals of 1 h and more, by class in `late`. <a id="cite"></a>`--cite` prints how to cite the answer, for `stats` and for `query --count`; `-v` and `--json` always have it. The line has one format, owned by [api.md#cut](api.md#cut); it ends with the command that gives the same answer again. On a terminal it stands on its own lines, broken between two words, first where a part ends: the lines joined by a space are the field, and no word of it is cut.

A pipe has the items alone, tab-separated and bare, so a script reads one form; what stands under them on a terminal goes to stderr there, one line for each fact, with `--cite` the citation whole on the last one (`-q` leaves all of it out). `stats relay` and `stats selective-absence` have more than one list: the first column of a pipe names the part. The pair of `stats overlap` stands under its numbers.

`stats` with no question has one line for each: its name and the question in words, the number of the last month, and the change on the month before. The questions whose answer is a list stand under them. `missing` says of a question, or of its number alone, why it is not there ("delay: not recorded"; in the first week the arrival spread names the insert day of its first rows), and `complete` how far the tables are counted. `-v` adds what each question counts.

<a id="first-day"></a>**Before the first counted day** nothing is wrong, and no table or job is named: `stats` and each question say when the first full day is counted, with the hour and how long it is until then ([api.md#first-count](api.md#first-count)), and the command that counts what is stored now (`bigbrotr query '{}' --count --by kind`), and exit 0. A pipe has these lines on stderr. With `--json`, with `--format csv` and with `-q` in a pipe, where no text says it, a question that has no document yet prints the problem and exits 1: a script did not get what it asked for. A question of whole months says the same until the first of the months that it asks for is counted: when that can be at the earliest. When that count failed it is a problem on every way: the text names the table, the reason, since when and the next try ([statistics.md#failed](statistics.md#failed)), and the exit code is 1. When the day has ended and it is not known whether its count failed, the text says that and the exit code is 0. Tests: `stats::the_first_day`, `stats::the_first_month`.

`stats summary` has one line for each headline and period: the last value shown and its day, the first one where it is another, then what moved behind the numbers (`revised`, `coverage`). In a pipe the values are those of the document, and `stats` has one row for each question: the question, the first day of the period, the number, the change, the last insert day, the field, the theme and the sentence; the unit, the first value, its day and the coverage of a headline.

Flags, with the words of the API parameters: `--since` and `--until` (days or months of `created_at`; `--since all` for every period), `--month` (one month: `--month 2026-11` equals `--since 2026-11 --until 2026-11`), `--kinds`, `--relay <url>`, `--period day|week|month` (where the question has periods), `--count-by` (replication), `--as-of <insert day>`, `--limit N` (items per page, default 100, maximum 500, as in the API), `--cursor`. A flag of a question that does not take it exits 2. `--as-of` gives the answer as it was with that insert day as the last one included, exact for the per-period tables, also after a rebuild ([api.md#cut](api.md#cut)); `stats authors`, `stats overlap` and `stats replication --count-by held_at_last_audit|content_groups` keep only their last state, so `--as-of` there exits 2 with the problem `cut-not-kept` ("this question is not kept per insert day: it keeps only its last state"), which names the block of `/guide` that says how the question is counted, as the API's `422 cut-not-kept` ([api.md#errors](api.md#errors)). `stats deletions` and `stats relay` take `--as-of`: their parts from per-period tables are exact, and `targets` and `marked` are those that the job counted at the end of that day. "not kept by day", the label of `missing`, stands for these two on a day with no count of its own, and with an `--as-of` before the current cut for `seen_on_no_other`, `overlap` and (v0.10) `reach`: the `--as-of` of the current cut, the one in their `cite`, gives every part ([api.md#cut](api.md#cut)). The `cite` line starts with the source and says "as of insert day" (`Example Observatory (npub1…) · bigbrotr 0.4.0 · replication 2026-11, kinds 1 · as of insert day 2026-12-09 · …`, [api.md#cut](api.md#cut)); when the months of `stats overlap` or of `stats replication --count-by content_groups` were counted on different days, it says "as of insert days" with the first and the last, and the text prints the day of each month, the `as_of` of its items. `stats` with no question prints the statistics index, `bigbrotr.stats/1`; `stats summary` prints the headline numbers over time (`bigbrotr.stats.summary/1`); `--compare previous|year` adds the value of the other period and the change, printed with both values in the column `CHANGE` (`+4.0 % on 2026-10 (56.0 M)`; below 100 columns a table keeps beside it only the number that it is of), with one line `change` for the months whose coverage is not that of the other period, or for the days, weeks or kinds of a month when the others have the same, and in a pipe as four columns (the change, the other period, its value, `coverage_changed`); it is refused on `overlap` and on every other question with no number for it; and `--format csv` prints the rows of the page as CSV ([api.md#res-stats](api.md#res-stats)).

`stats overlap` takes two read parameters, the start values of [statistics.md#overlap](statistics.md#overlap): `--group-containment` (0.99) and `--group-min-shared` (10,000 events). `--relay-a <relay> --relay-b <relay>` (both or neither) ask for one pair, the `relay_a` and `relay_b` of [api.md#res-stats](api.md#res-stats): the stored item of the pair for each month, or "not among the 1,000 largest" for a month of `not_stored`; a month whose direct count for `--relay` does not fit the budget prints the same. `--largest N` (2 to 1,000) leaves the pairs of the N relays with the most events of each month, and `--sort events` puts the most shared events of one month first; `stats arrival-spread`, `stats deletion-compliance` and `stats selective-absence` take `--sort events` too, for the kinds and numbers of relays with the most events, and for the most told or expected ones. A page holds 12 months at most, whatever `--limit` says, so `--since all` can need `--cursor`. A pair of relays of one month joins one group when both of its containments are at least `--group-containment` and it shares at least `--group-min-shared` events. The groups are the connected components of these pairs; the output prints their number as "distinct content groups". A pair contained only one way prints "the events of A are also on B": a small relay whose users' clients also write to a large relay is contained in it with no copy between the two.

The read parameters of v0.8 and v0.10 are flags with the same words ([api.md#res-stats](api.md#res-stats)): `--min-answers`, `--author-share`, `--relay-share`, `--days`, `--min-checks`, `--network`; `stats spot-checks` also takes `--sort not_served_share|served_share|relay`, the `sort` of the API. The month tables of v0.8, `relay-reach`, `relay-census` and `one-group` keep only their last state: `--as-of` there exits 2, as for `stats overlap`. `stats relay-reach` has a window that ends now, so it takes `--days` (1 to 366) and no `--since`, `--until` or `--month`; those of `stats spot-checks` are the days in which the relays were asked.

The texts of these questions. `stats cited` has under each event its author and the start of its text, or "not in this record", and before them how many of its authors stand in the ranking, where the day was counted with one ("371 ranked"); a pipe has that number after the one of the authors. `stats arrival-spread` has one row for each month, kind and number of relays (`2`, `3-4`, `5-9`, …, `50+`): `HALF IN`, `95 % IN` and `ALL IN` are the ends of the buckets of the median, the 95th percentile and the largest spread, and `spread` the histogram of a page with one row. `stats spot-checks` has two lines under each relay, one for the ids that it announced and one for those that it said not to have, each with its own share; a share of too few answers is "fewer than 20 answers", in a pipe too, never 0. `stats deletion-compliance` has a dash under `STILL SERVED` where no check asked the relay for a target. `stats selective-absence` prints the other explanations of a missing event before its first number (in a pipe on stderr), then for each relay and kind the counts, what the relay states of itself, and the first three authors that stand out, with the number of the others; `--json` and a pipe have each of them. `stats relay-reach` prints "not measured" for a relay with too few checks, `OPEN` and `READ` as medians beside the share and never in it, and from 110 columns the time that nothing judged and the time that the relay refused. `stats relay-census` prints `OF`, the relays of which the fact is known, beside each count, and says that one relay can have several values. `stats one-group` prints `ON ONE RELAY`, which no property changes, and `NOT KNOWN`, the events of the relays of which the property is not known. On a terminal both leave out the column that `--by` makes the same in each row; a pipe has every column, `of_events` last. A month that is not recorded has one row of dashes, and `missing` names it.

`stats zaps` says two things before its first number: that a receipt is a claim of its publisher and proves no payment, and which share of all the receipts that count in the period the 10 largest signers signed, also above the rows of one target (in a pipe on stderr). An amount is in sats on a terminal, to the last millisatoshi (`1,234.567`), and in a pipe the whole number of millisatoshi of the document, whose unit a line on stderr names. The classes that are in no sum follow the median, each with its count, then the sats of `self` and `receiver_signed`: of the months whole a terminal of 80 columns has the first two classes, one of 104 columns each count and one of 150 columns everything; with a target the first class comes at 104 columns, each count at 120 and everything at 180. A pipe has every column, the type and the target too (`—` in a month whole). Of a target a terminal shows the short form of the `npub1…` or of the id, and its whole form from 230 columns on; a pipe and `--json` have 64 hex characters. Under the rows stands once, also after the pages of `--all`, that whom the receipts stored without their tags name and what they state is not known, then each month that has some with their number; such a month with nothing else that was asked has a row of dashes ([api.md#res-stats](api.md#zaps-unknown)).

`--json` prints the document of the resource with the same filter. A table that is being rebuilt answers with its last good state and exits 0; the text prints "rebuilding since T; numbers as of D". One whose last run failed answers with the numbers that it has and exits 0; the text prints the failure and the next try ([statistics.md#failed](statistics.md#failed)) and the document carries `rebuilding` ([api.md#res-stats](api.md#res-stats)). A month in `not_recorded` has no number, and one line names these months with "not recorded" ([api.md#res-stats](api.md#res-stats)). The states of [web.md#states](web.md#states) hold for every command: the same case prints the same label, read from the same source as `/v1/meta` or from the `missing` field of the document. Rows removed by `prune` or `keep` stay counted: statistics count what was observed ([prune](#prune)); a removed import is the exception (`prune --import`). After a rebuild, the answers that read the entity tables (`relay_span`, `author_kind`, `author_relay`: `author`, for example) cover only the months still in the record ([statistics.md#rebuild](statistics.md#rebuild)). Only `stats relay` prints a month for it, "since <month>": the field `since`, the month of the oldest event that `relay_span` has of the relay ([api.md#res-stats](api.md#res-stats)).

From v0.4, `stats events` and `stats author-volume` take `--by kind|nip|family|all`, `--family <list>` and `--sort start|events`; every question with a comparison takes `--compare previous|year`; and every `stats` command that prints items, and `relay list`, take `--format csv`, one page unless `--all` is given, with one line on stderr when more follows ([api.md#res-stats](api.md#res-stats)). `stats summary` takes `--name <list>`, `--since`, `--until`, `--month` and `--as-of` ([api.md#res-stats-summary](api.md#res-stats-summary)).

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

A query over the `bb_reader` limits fails with the ClickHouse error and exit 1. Every error that ClickHouse gives for the statement (a limit, a write that `reader` has no grant for, a syntax error) exits 1 with the problem `sql-failed` (status 422), whose detail is the engine's text. For a person it is one line, the words of the engine with the position (`error: Syntax error: failed at position 16 (x) (line 3, col 2): x y`); its code and the list of what its grammar takes there come with `-v`. ClickHouse copies values into its errors, so on a terminal the detail shows its control characters as visible escapes ([security.md#output](security.md#output)). A timeout adds the hint of [api.md#sql-limits](api.md#sql-limits). `sql` exits 2 with the problem `sql-refused` (status 400) when it cannot run as asked: `ch_reader` breaks the file rules of [security.md#secrets](security.md#secrets) or ClickHouse refuses the login of `reader`, the statement chooses the form of its own answer (a `FORMAT` clause, or one of the settings `default_format`, `format`, `output_format` and `framing_output_format`), the statement has no result set to write to `--out`, the folder of `--out` does not exist, or, without a query, no `clickhouse` program is on `PATH`, as in the image; then the fix is the command that opens the client in the ClickHouse container, with the password of the secret file in its environment: `CLICKHOUSE_PASSWORD="$(cat secrets/ch_reader)" docker compose exec -e CLICKHOUSE_PASSWORD clickhouse clickhouse client --user reader --database bigbrotr`. A write of the file of `--out` that fails for another cause, a full disk first, exits 1 with the problem `sql-out-failed` (status 507) and the fix "free space where the file goes, then run it again"; Ctrl-C while `--out` runs exits 130 and says that nothing was written to the file. In both cases the file that was there stays as it was and no new file is left. The client opens as `reader` on its native port, with the password in its environment, never in an argument. `sql` finds a statement that chooses the form of its answer before it runs it: it asks ClickHouse, as `reader`, for the canonical text of the statement (`formatQueryOrNull`, a query that reads no table), and a statement whose text has the clause or sets one of the four settings is never sent to run. So the parser of ClickHouse finds the choice, in any spelling and for any format, the one that `sql` asks for included; the same words in a literal, a comment, a name or the value of another setting refuse nothing, and a literal may hold bytes that are not UTF-8. The four settings are the ones of ClickHouse 26.8 that change the form of an answer (measured: of its 84 settings with a text value, set to the name of a format and of a framing, no other one changes it): `output_format` and `format` win over a `FORMAT` clause, `default_format` over the form that `sql` asks for, and `framing_output_format` puts the answer in packets. One of them in the `SETTINGS` clause of a subquery, or with the value `DEFAULT`, changes nothing and is refused too. A `SET` of one is accepted and holds for nothing: each `sql` is one request.

`--json` prints a `bigbrotr.sql/1` document: `{"format", "ok", "items", "next": null}`, one item per row, its keys the columns in the order of the query. A value keeps every digit and every byte. A number is the number that ClickHouse writes in JSON, with every digit of a UInt128 or a Decimal(38, 9), at the top and inside an Array, a Map or a Tuple; `nan` and `inf` are `null`, as ClickHouse writes them in JSON. A FixedString, such as a binary id of the raw tables, is the hex of its bytes, as the ids of the `bb` views. Any other string that is not UTF-8 is `\x` and the hex of its bytes (`unhex('00ff')` gives `"\\x00ff"`), and so is a UTF-8 string that starts with `\x` (the text `\xff` gives `"\\x5c786666"`), so each text gives its bytes back. The answer does not name the type of a value of a `Variant` or of a `Dynamic`: in a `Variant` a string is a FixedString when no other type of the variant writes a string (a `Variant(FixedString(32), UInt64)`), and a FixedString in a `Dynamic`, or beside a `String`, a `Date` or another type written as a string, is a string. The JSON is ASCII: every other character is a `\u` escape. `--out x.parquet` or `--out x.csv` writes the rows to a file; the format follows the extension, and CSV text cells are made safe for spreadsheets ([security.md#output](security.md#output)); a number keeps its sign. Every text cell and every column name is in double quotes, and `NULL` is a bare `\N`, as ClickHouse writes CSV; a number and a boolean are bare. So a CSV reader gets each text cell as `sql` wrote it: the empty text and the text `\N` are not `NULL`, and the spaces at the ends of a text stay (ClickHouse and PostgreSQL read an empty bare cell as `NULL`, and ClickHouse cuts the spaces around a bare cell). Parquet is ClickHouse's own output: an `Enum8` reads back as `String` from the file alone, because Parquet keeps the names of an enum and not their numbers. The file is written beside the target and renamed at the end, so a statement that fails leaves no file and the file that was there. With `--out` the text is one line, `wrote 10,000 rows to x.parquet · 1.2 MB`, and `--json` adds `out` (`path`, `rows`, `bytes`) to a document with no items. With `--dry-run` the document has `estimate` and no items.

Agents read through the official ClickHouse MCP server with the `reader` user; the documentation shows the setup. It inherits every limit of `bb_reader`.

<a id="import"></a>
## import

`import <path>` reads signed events, one JSON object on a line as relays send them, into the record. The path is a file (`.jsonl`, plain or packed with Zstandard), a folder with such files in it or below it (`.jsonl`, `.ndjson`), or `-` for standard input. Each event passes the admission of collection: its id is computed again, its signature is verified, and `[collect.kinds]` says whether and how it is kept. An event that the record has already counts once.

An import is a source of its own, and says so: each event gets a copy on the relay `import:<name>`, and every copy that it writes carries its number N ([data.md#import](data.md#import)). `prune --import N` takes one import out again ([prune](#prune)).

```
/srv/bigbrotr $ ./bigbrotr import archive-2024.jsonl.zst
import 2: archive-2024, 1 file, 2.1 GB
each event is checked, its id and its signature; Ctrl-C stops, the same command goes on
 31.2 %  3,083,312 events, 968,190 new, 21,400 a second, 5 min left
 64.0 %  6,324,742 events, 1,986,053 new, 21,800 a second, 2 min left
import 2 is complete: archive-2024, 1 file
new        3,103,208 events
there      6,776,751 events before
not kept   1,018: [collect.kinds] leaves them out, or a person removed them
refused    1,201: the id is not that of the event: something was changed, or its text is missing
           232: the signature is wrong
           the lines are in rejects/2.jsonl
undo       bigbrotr prune --import 2
$ echo $?
3
```

**The relays of a line.** A line can have one more key, `relays`: where its maker saw the event, and when it saw it there first and last.

```json
{"id":"5c83…","pubkey":"a1b2…","created_at":1794787200,"kind":1,"tags":[],"content":"hello","sig":"9f02…","relays":[{"url":"wss://one.example.com","first_seen_ms":1794787202250,"last_seen_ms":1796000000000},"wss://two.example.com"]}
```

Such a copy is kept as the word of the import, with its number, and never as what this installation saw. `last_seen_ms` can be absent. A relay that is a text alone was seen when the import says it. Left out, and counted, are a URL that the URL rules refuse, one whose secret path another installation hid (`/…`), a last time before the first, and a time to come. A relay that is new here enters as `dormant`.

**The name.** One name is one import. It comes from the file or the folder (`Nostr 2024.jsonl.zst` is `nostr-2024`), or from `--name`: 1 to 64 lower-case letters, digits, `.`, `_` and `-`, a letter or a digit first. Files that come later under the same name join the first ones, under the same number. Standard input needs a `--name`.

**A stop and a repeat.** Ctrl-C ends the command after the block that it writes, a second Ctrl-C at once. The same command goes on after the last block that was acknowledged, also after a kill; standard input is read from where it stands. A file that was read to its end is not read again: it is known by its name, its length, and its first and last 64 KiB. `--again` reads all of it once more and writes what is missing. A block is at most 250,000 lines or 64 MiB, and three of them are in memory, whatever the size of the file.

**Beside collection.** An import waits while live collection needs the machine ([flow.md#governor](flow.md#governor)), and for a prune that runs. It does not start when the disk has no room for it above `disk_free_min`; the need is an estimate from the size of the files. From 10 s of waiting for the disk of ClickHouse on, a line says so.

**Refused lines** go to `rejects/<N>.jsonl` in the install folder, each as an object: `file`, `line` (from 1), `reason` (a word of [collect.md#verification](collect.md#verification)) and `raw`, the line as it was read. It is the one place outside the record that holds a byte of an event: no message and no log line repeats one. It ends at 1 GB; the lines after that are counted and not written. A line has at most `max_event_size` + 1 MiB. The command exits 3 when a line was wrong. An event over `max_event_size` is counted and is in the file too, and is no fault of the source: alone it leaves exit 0.

**Which path.** The `cli` service sees the install folder and the folders that the operator gives it. For a path outside them the command exits 2 and says what to do: put the file there, give the folder to the service in `compose.override.yaml`, or send the file by standard input: `./bigbrotr import - --name archive < /mnt/big/archive.jsonl`.

`--json` prints the document `bigbrotr.import/1`: `import_id` (N), `name`, `ok`, `files` and `files_read` (those that this command read), `lines`, `new`, `known`, `not_kept`, `refused` (by reason), `on_relays` (the copies that the lines name), `no_relay` (the relays left out), `copies` (the rows written) and `rejects` (the file, `null` with no refused line). The counts are of the whole import, from its first file on.

<a id="export"></a>
## export

`export` gives the events of a question, all of them when it asks nothing. The question is that of `events`: a filter of NIP-01, or `--id`, `--author`, `--kind`, `--tag`, `--since`, `--until`, `--search`, `--relay`.

**Lines.** Without `--to` the signed events go to standard output, one on a line, as [NIP-01](https://github.com/nostr-protocol/nips/blob/master/01.md) writes an event: what `bigbrotr import`, a relay and other tools of Nostr take. The months come from the first to the last; kinds 0, 3, 5, 62 and 10002 of every time are at the end.

```
$ ./bigbrotr export --kind 1,30023 --tag t=nostr --since 2026-11 | zstd > nostr.jsonl.zst
 41.8 %  1.2 GB, 1,904,332 events, 118 MB a second
4,551,208 events, 2.9 GB
312 events are not in it: their text was not kept, so nobody could check them
it has all that the record held at 1 Dec 2026, 09:12:40 UTC, and can have a part of what came later
```

What a person reads goes to standard error. The program that takes the lines can be as slow as it wants: only when it takes nothing for an hour does the export end. `--with-relays` adds the key `relays` to each line: the relays on which this installation found the event, when first and when last, in the form that [`import`](#import) reads. What an import said of an event is not among them.

**A folder.** `--to DIR` writes the tables of `bb` as Parquet ([data.md#export](data.md#export)), `--table follows,rank` some of them alone, and `--jsonl` the lines in place of the tables.

```
$ ./bigbrotr export --to ./exports/all
  3.1 %  812 MB, 92 MB a second
the export is complete: ./exports/all, 214 files, 61.4 GB
written   214 files, 61.4 GB
signed    checksums.txt, by npub16277…af3ram
up to     1 Dec 2026, 09:14:02 UTC: what came later can be in it in part
again     the same command brings what came since
```

- With a question a folder has the tables that the question chooses rows of: `events` and their `copy_changes`, and with a time or a relay alone also the `readings` and the `relay_checks` of that time and relay. Without one it has every table.
- **Again, and after a stop.** The same command writes the files whose rows changed since, and no other: a stopped export goes on, and the export of each month brings the new month. A file is deleted when the record has nothing more for it, so what was removed from the record goes from the folder at the next run. A folder is of one question and one form; any other folder that is not empty is refused, with exit 2.
- **Up to when.** An export can run while the record is written. It has all that the record held when it began, and its last lines, `whole_to_ms` and the `README.md` name that moment. What comes later can be in it in part: an event and not yet the relay that had it. The next run brings the rest.

**What is not in it.** An event whose text was not kept proves nothing, so it is in no line: the last line counts these, and `events.parquet` has them with their `level`. The secret path of a relay is `/…` in every form ([census.md#url-rules](census.md#url-rules)).

**Its cost.** One month is read at a time, so an export needs the memory of its largest month and not of the record. It runs under the limits of a job and waits while live collection is late ([flow.md#governor](flow.md#governor)). When a month needs more than a statement may have, the command ends with exit 1, and says so and what to ask for in its place; the files that are written stay.

A folder inside the container of the `cli` service, which ends with the command, is refused, and the text has the line that gives the service a folder. A terminal as the place of the lines is refused too. `--json` prints for a folder the document `bigbrotr.export/1`: `to`, `files`, `bytes`, `files_written`, `bytes_written`, `files_removed`, `whole_to_ms`, `events` (of the lines; `null` for tables), `left_out` and `signed_by`.

<a id="doctor"></a>
## doctor

`status` says whether the installation works; `doctor` says whether its data, its schema and its files are sound. It reads engines, schema, configuration and generated files, the owner of every bind folder, record invariants, ClickHouse's detached parts and the daily part snapshot, the read indexes, the disk, the last round of the census and the backup, and changes nothing; only [`--probe`](#doctor-probe) writes, one small file that it removes. Exit 0 with warnings, 3 with a problem; `--strict` also counts warnings. Above its own answer it prints the verdict of `status` with its repair while that is not `ok` ([what judges what](#judges)); the exit code is that of its own checks. A role that is not running is a warning (`These do not run: collect, …`, key `roles_stopped`), never a problem: `doctor` judges the data, the schema and the files, and `status` with the alert `RoleDown` judges the roles. So right after `migrate` on a new installation, with only the engines up, `doctor` exits 0 ([../EXIT.md#release](../EXIT.md#release)). A bind folder not owned by `BIGBROTR_UID` is a problem of its own, `wrong folders`, before the others and beside every other check. A folder of uid 0 is what Docker makes where a disk is away, so its fix asks first `is its disk mounted?`; the `chown` command comes after it ([deploy.md#data-folder](deploy.md#data-folder)). When an engine does not answer too, that folder is the likely cause: `doctor` then ends with this problem and exit 2. A relay map that ClickHouse could not load is a problem, `relay_map`, with the error code, for no count by relay has an answer then; `maintain` tries it again ([data.md#map-load](data.md#map-load)). Setup gaps (no backup target, `notify_url` or `heartbeat_url` off) are printed on a `setup` line, as in `status`; they are neither warnings nor problems ([deploy.md#setup-gaps](deploy.md#setup-gaps)).

The first line is the answer: how many checks passed, or how many found a problem. Each finding follows with its ways forward, then one line for each group of checks, which starts with the mark of the group: `✓` when all of them passed, `!` with a warning, `✗` with a problem; a line of facts with no check (`census`, `data`, `disk`) has none ([the first screen](#first-screen)). On a terminal a count of what is wrong stands there only when it is above 0, and with `-v` always; a group that has only such counts (`detached`) then has no line, and the answer counts its check. `census` says when its newest round of checks ended, or `no round has ended yet`: a fact of the first minutes ([deploy.md#ready](deploy.md#ready)), and no line with no census that runs. `-q` prints the answer and the findings. In a pipe each check is a line of its own, `ok` or `error:`, then the group, the check and its value (test `render::doctor_in_a_pipe`). `doctor` answers in seconds at any size ([its bound](#doctor-bound)). The one exception is its wait for an epoch of collect in flight: seconds beside a healthy collect, at most 300 s (below). The invariants of the record (sightings without event, sessions beyond data, and the others below) are checked by maintain's daily job for each closed insert day, which reads each insert day anyway for the statistics, and stored per day. `doctor` reads the stored results and checks only the open insert days. A closed day that no pass has reached yet is read neither here nor there: `doctor` names the days in `invariants_not_checked`, on the invariants line ("not checked insert day 2027-05-17") and in its answer, which then does not say that the record is whole, with a warning from the second one on, because one waits for minutes after each midnight. With no checked day at all they start at the insert day of the first epoch in `batch`: no row of the record is read for it. `doctor --full` sweeps every partition again, with a progress bar and the time it takes; the field names of `doctor/1` are the same either way.

What stands still or goes wrong while the installation runs is judged by `status`, whose verdict `doctor` prints first: the clock of the host (`ClockOffset`), the memory of the engines (`ClickHouseRestarts`, `PostgresRestarts`), statistics that lag (`DerivedLag`), a role that is down. A statistic that failed is a warning of `doctor` too (`"key": "statistics.failed"`), from its first failure on ([statistics.md#failed](statistics.md#failed)): the record is whole, and a number of it cannot be had. So is a pass that could not read some events for the relays that they name ([census.md#read-left](census.md#read-left)). `key show` prints the keys, and `notify test` proves the way of the alerts.

```
$ ./bigbrotr doctor --json
{ "format": "bigbrotr.doctor/1", "ok": true, "bigbrotr": "0.5.0", "at": "2027-05-18T07:40:12Z",
  "verdict": { "state": "ok", "reason": null, "value": null, "fix": [] },
  "config": { "path": "/etc/bigbrotr/bigbrotr.toml", "hash": "5e1d07c2", "valid": true, "config_applied": true,
              "generated_current": true },
  "census": { "last_round_ms": 1810625700000 },
  "engines": { "clickhouse": { "reachable": true, "version": "26.8.59.11" }, "postgres": { "reachable": true, "version": "18.1" } },
  "schema": { "clickhouse": { "applied": 14, "expected": 14, "hashes_match": true },
              "postgres": { "applied": 9, "expected": 9, "hashes_match": true }, "views": true },
  "data": { "exact": true, "events": 857204118, 
            "sightings": { "count": 8301557004, "count_at_most": null, "relays": 1688, "first_seen_ms": 1810113101000,
                           "last_seen_ms": 1810598289000, "span_s": 485188, "as_of": "2027-05-17",
                           "so_far_ms": null, "missing": {} } },
  "invariants": { "sightings_without_event": 0, "events_without_sighting": 0, "sessions_beyond_data": 0,
                  "relays_missing_in_clickhouse": 0, "identity_sequences_behind_data": 0 },
  "invariants_checked_to": "2027-05-17", "detached_parts": 0,
  "parts": { "snapshot_ms": 1810609200000, "uncovered": 0 },
  "disk": { "free_bytes": 3190000000000, "free_ratio": 0.886, "refuse_bytes": 31000000000,
            "collection_guard_bytes": 41300000000, "history_guard_bytes": 51700000000, "epoch_sync": "once" },
  "backup": { "target": "s3", "last_ok_ms": 1810624200000,
              "verify": { "cycle_done": 41, "cycle_total": 112, "last_failure_ms": null,
                          "last_proven_ms": 1809587400000, "unproven": 0 } },
  "setup": [],
  "findings": [],
  "summary": { "ok": 19, "warn": 0, "fail": 0 } }
```

<a id="doctor-probe"></a>**`--probe`: does this host carry the relays?** After its checks `doctor --probe` measures the disk of the data folder and the processor, and compares them and the memory with what the configured relays need, by the rules of [deploy.md#host-probe](deploy.md#host-probe). It writes one file of 4 KiB in the data folder and removes it. The group `host` has one line for each part and one for each thing that was not measured, and with `-v` also the best half second of the disk, the operations of other programs on it, the speed of one core and the available memory; the document has the key `probe`, absent without the option. Each part that falls short, and a disk that was not measured, is one warning (`probe.disk`, `probe.processor`, `probe.memory`), so the exit code stays 0, and 3 with `--strict`. With no valid configuration file the numbers stand alone. When an engine does not answer, `doctor --probe` measures all the same and its problem has the numbers: a slow disk can be the cause. With `--report` the probe is in the report.

<a id="doctor-bound"></a>**A look takes no engine from the writer.** The open insert days of a busy installation hold 10 M events and more, and a check of all of them slows the inserts of the same minutes. So each read of the record without `--full` runs in the workload of the reads of the operator, with 2 threads, and ends at 4 M rows or 30 s (start values). A read that would pass this bound is not made; `doctor` reads less in its place and says so:

- **The two checks of the open days** (`sightings_without_event`, `events_without_sighting`) read a sample: 16 acknowledged epochs in even steps over the open days, the newest one always in, and 32 events of each, neighbours in `created_at`, in at most 5 s (start values). The document has `invariants_part`, `{"epochs", "epochs_checked", "events_checked"}`, and the text the line `open day    a sample: 512 events checked · from 16 of 4,012 writes`, with the command that checks all, `bigbrotr doctor --full`; its first sentence says that the open days were checked by a sample. The key and the line are absent when every event was checked. A sample waits for no epoch in flight: an acknowledged epoch has all its rows. It finds the loss of a part or of an epoch, not of one row, and not a sighting whose event was never written: the check of the closed day by maintain and `--full` find these.
- **`events` of `data`** is the rows of the active parts, `exact` is `false`, and the text says `about`. `sightings` is no count of `doctor`: it is the [one count](statistics.md#sighting-count) with its relays and its first and last arrival, the same with `--full`.
- **`relays_missing_in_clickhouse`** reads the relays of `sessions` alone: a relay gives a sighting only in a session.
- **`identity_sequences_behind_data`** reads the numbers of the imports from `imports` and `prune_log`, not from every sighting: only a restore that was cut leaves sightings of an import that neither names, and `reconcile` and `--full` read them.

`--full` reads every row, in parts that are ranges of the key of `sightings`, and before each part it waits, for at most 60 s, while the governor of a live collect holds bulk work.

The acceptance test of a run reads its invariants (`tests/acceptance/run.sh`). It counts events, sightings, relays and the span with its own SQL on the record, never through `doctor` ([code.md#acceptance](code.md#acceptance)):

```
bigbrotr doctor --json | jq -e '.format == "bigbrotr.doctor/1"
  and (.invariants | has("sightings_without_event") and has("events_without_sighting"))
  and ([.invariants[]] | add) == 0'
```

When it finds a problem, it exits 3 and the ways forward never delete data.

From v0.3 `doctor` warns when the file is not applied to a running role, or when the generated files are stale ([config.md#reload](config.md#reload)). A warning, never a problem, as for a role that is not running: the record is whole, and what is left is a step of the operator. So `doctor` exits 0, and 3 with `--strict`. The `config` line then starts with `!`. `not applied: <roles>` stands in place of `applied to every role`, and the generated files go to the line under it, so that four roles fit 80 columns: `! config      valid · not applied: collect`, then `generated files stale` or `generated files current`. With stale files alone the line reads `valid · applied to every role · generated files stale`. In the document `config_applied` or `generated_current` is `false`, and `findings` has one warning with the key `config`: its detail has the words of the two `config` lines of `status`, joined by ` · ` (`not applied: collect · generated files stale`), so it names the roles, and its `fix` is the list of `config_fix`, the one way that `status` prints after `fix:`. `doctor/1` has no list of the roles: `bigbrotr.status/1` holds `config_applied` for each ([api.md#res-status](api.md#res-status)). With no role to compare `config_applied` is `null`, and the line says nothing of the roles. Test: `doctor::config_not_applied_is_a_warning`.

`doctor --report` (v0.7) prints one JSON document for a bug report, `bigbrotr.report/1`: the documents of `doctor`, `status`, `status census` and `settings` (the keys `doctor`, `status`, `status_census` and `config_check`), with `versions`: the binary, both engines and both schemas. A command that gives no document has its problem in that place, so an engine that is down hides no other part. The report holds no secret, no URL of an alert or backup target, no relay URL, and no folder, host, user or database of the installation. In every text a relay URL is `relay <number>`, or `relay ?` when the registry does not have it, and any other URL is `(URL)`. Each folder or file that a variable `BIGBROTR_*`, a line of `.env` or a value of the file names, the install folder and the home folder are `(path)`, so a folder below one stays readable (`(path)/clickhouse`); each host, user and database in their URLs, in any form that the engine takes, a file named with no `/`, the domain, the name of the instance, the host and the user of the process, and any other text of the operator in the file are `(name)`. A name that the release gives (`clickhouse`, `bigbrotr`, a login, the path of the file in the container) and a word of the program (`tor`) stay. In `config_check` a value stays when it is a number, a truth value or a word that every file can have (`"discovered"`, `"18 months"`); a list, as the relays, is its length, and any other text of the operator is `(text)`, also for a key that a later version adds; so are the old and the new value of a change. The last line on stderr names the one thing that the command cannot read, the logs: `add the logs: docker compose logs --since 1h --no-color > logs.txt`. The exit code is that of `doctor`, but 3 also when an engine does not answer: the document is whole then too. The issue form for an operator asks for this file.

`doctor` warns `public mode without a proxy` when `[serve] access = "public"` while `COMPOSE_PROFILES` does not hold `proxy` and `[serve] trusted_proxies` is empty: TLS and the client address then rest on nothing in front of serve ([security.md#public-mode](security.md#public-mode), [deploy.md#public](deploy.md#public)). A warning, not a problem: exit 0 unless `--strict` (v0.6).

`./bigbrotr doctor` warns, with the key `compose`, of a Compose plugin before 2.29.4, with the version that it found and the one to have: an older one stops an engine under its roles ([deploy.md#compose-versions](deploy.md#compose-versions)). It refuses nothing. The version comes from the wrapper, because no container sees Compose: a `doctor` that starts in another way does not know it and says nothing of it. Tests: `ops::doctor::tests::an_old_compose_is_named`, `cli::containers_of_their_own` (its case `doctor_names_an_old_compose`).

While a `prune` or `keep` action is `running` in `prune_log` (it stopped in the middle, or it runs now), `doctor` warns `prune in progress: <what> <arg>, step <n> of 3` and does not count `events_without_sighting` and `sightings_without_event` as broken; the next start of maintain finishes the action ([data.md#prune-restart](data.md#prune-restart)).

`events_without_sighting` leaves out the events that a prune left with no sighting, and no other event of their insert days ([data.md#prune-kept](data.md#prune-kept)). `doctor` says how many they are: the last line of `invariants` is `events kept by prune <n> (with no sighting, not counted)`, and the document has `"events_kept_by_prune": <n>` beside `invariants`. It is no fault and no warning, so it changes no exit code. With none, the item and the key are absent (v0.4).

While the `state` of a locator is not `ok`, after a restore or a broken part, or while a whole rebuild runs or has stopped before its end, `doctor` warns `derived` and names each such locator: a search that misses in it answers "index incomplete", never "not found". Maintain rebuilds each one with no command ([code.md#maintain-jobs](code.md#maintain-jobs)), so the first fix is `docker compose up -d --no-recreate maintain`, which starts a maintain that does not run and changes nothing for one that does. The second is `docker compose logs maintain --tail 50`, which has the error of a rebuild that fails each time. A warning, not a problem: the record is whole, and the locator is rebuilt from it.

While an epoch of collect has its rows written and is not acknowledged, `doctor` waits before it counts `events_without_sighting` and `sessions_beyond_data`: until collect acknowledges that epoch, in whichever lane it is, or until no session holds the collect lock ([data.md#write-chain](data.md#write-chain)). Beside a healthy collect the wait is seconds. When the epoch is still in flight after 300 s (start value), `doctor` exits 1 with the problem `epoch-in-flight` (status 503): `epoch <n> of collect is still in flight after 300 s`, and the way forward: run `bigbrotr doctor` again, then `docker compose logs collect --tail 50` if the same epoch stays in flight. It prints no `doctor/1` document then, so no invariant shows 0 for a check that was not done ([Output conventions](#output)). A slow or stuck chain is a state of collect and not a finding about the record, and a run later can succeed ([Exit codes](#exit-codes)).

From v0.2, when the writer of collect has stopped ([data.md#writer-stopped](data.md#writer-stopped): no session holds the collect lock and no insert with a chain id runs) and a row of `epoch_journal` or `live_journal` exists, collect stopped between the `events` and `sightings` steps of that epoch, or a power cut took rows of an epoch of live that no sync had covered. Its bodies are not a fault: `doctor` does not count in `events_without_sighting` a body whose key a journal row holds, and warns `epoch-cut`: `collect stopped in the middle of the write <n>; its next start writes the <k> sightings that are missing`, with `<n>` the number of the epoch, with the fix `docker compose start collect` ([collect.md#start-stop-crash](collect.md#start-stop-crash), step 3.0). A warning, not a problem: exit 0 unless another check fails. A body with no sighting and no journal row still counts. One warning per row that holds a body which the second read still finds with no sighting; `<k>` counts the entries of the row for those bodies, one per id, relay and method, as the start writes them. A row with no such body gives none: its bodies did not land, or a start has just written their sightings. `doctor` takes nothing of a row that cannot be read (its `n` disagrees with its bytes): it prints no document, and its error names the epoch of the row, as the start of collect does.

From v0.4, when an import has an open number ([flow.md#epoch-number](flow.md#epoch-number)) and no session holds its job lock, its process ended in the middle of a block. `doctor` warns `import-cut`, one line for each run: `import:<id> ended in the middle of a write: <k> of its blocks are open, the first since <time>`. Nothing is lost, and nothing is to do for a warning that goes: `maintain` closes such a block at its next ticks, or the import does when it goes on ([data.md#import](data.md#import)). One that stays has a reason, which `maintain` logs at each try: the disk refuses the call, a locator lacks a row, a prune has its pause. Until it is closed the walk `sort=arrived_ms` ends below it, for every writer, so nobody may overlook it. The fix is `docker compose up -d --no-recreate maintain`, then `docker compose logs maintain --tail 50` (test `doctor::an_import_that_left_blocks_open_is_named`).

While the import of a folder has not ended, running or stopped, its events have no sighting: a folder brings its sightings after its last event. `doctor` warns `import-open`, `import:<id> has not ended …`, with the insert day of its start: an event of that day or later is in no count of `events_without_sighting`, and the day job checks these days when the import has ended ([data.md#write-chain](data.md#write-chain)). A stopped one goes on with the same command, or ends with `prune --import` (test `doctor::an_import_of_a_folder_that_did_not_end`).

From v0.3, when an insert day before today is open, the clean-stop mark `collect_stop.clean` is false and no session holds the collect lock or `prune_pause`, collect stopped without a clean stop (a crash, a kill, an OOM kill) and has not started since ([statistics.md#clean-stop](statistics.md#clean-stop)). Every later day then stays open: maintain checks and stores none of them, and from v0.4 no statistics of them are built. `doctor` warns `collect-unclean-stop`: `insert days from <d> are open: collect stopped without a clean stop after its batch of <time> and has not started since; its next start closes them`, with the fix `docker compose start collect`. A warning, not a problem, as for a role that is not running. With no `batch` row of collect there is no batch to name and no such warning: nothing of collect was acknowledged, and the rows of a first epoch that a stop cut have the warning `epoch-cut` (test `doctor::unclean_stop_named`). While a session holds `prune_pause` there is no such warning: a collect that starts in the pause of a prune clears the mark, frees its lock and waits ([collect.md#prune-pause](collect.md#prune-pause), step 4), so the mark says nothing until the pause ends (test `doctor::no_unclean_stop_in_a_prune_pause`).

`doctor` reads "no insert with a chain id runs" in `system.processes`, and only when no session holds the collect lock and its first read found a body with no sighting. A query counts only with the whole chain id, which ends in the token of `chain_token` ([data.md#writer-stopped](data.md#writer-stopped)): a query of another user with an id that starts like a chain id does not make `doctor` wait. The read needs the column `query_id` alone. At v0.2 `doctor` has one ClickHouse user, the one of `BIGBROTR_CLICKHOUSE_URL`: in the collect service that is `collect`, which has this one column, so `docker compose run --rm collect doctor` works while collect is stopped. From v0.3 the `cli` service holds `ch_admin` for this read ([deploy.md#services](deploy.md#services)). A user that cannot read the column gets code 497: `census`, `reader` and `reader_public` never get it, because the ids hold the token. `doctor` then cannot know that the writer has stopped, so it prints no `doctor/1` document and exits 2 with the problem `store-privilege`, which names the missing grant as the engine gives it, and the way forward `bigbrotr migrate`: the migration gives `collect` the column. It never takes the writer as stopped on a read that failed.

At v0.1 `doctor` already reports all five invariants, but `reconcile` arrives at v0.2. So at v0.1 two of them, `relays_missing_in_clickhouse` and `identity_sequences_behind_data`, are reported with no repair command: the fix text says "repair: `bigbrotr reconcile` (v0.2)" and that data collected by v0.1 is throwaway ([ROADMAP.md](../../ROADMAP.md)). The exit code is 3, as for any invariant above 0. At v0.1 and v0.2 `doctor` computes the invariants directly (the record is small); the stored per-day results start at v0.3.

`parts` reads `part_snapshot` ([data.md#postgresql](data.md#postgresql)): each block range that maintain recorded at its last daily snapshot must lie inside an active part of the same partition, unless `prune` or `keep` dropped that partition since; an uncovered range is a problem (exit 3), the sign of a part lost in a move ([deploy.md#move-clickhouse](deploy.md#move-clickhouse)). `setup` has the shape of the `setup` list of `bigbrotr.status/1` ([api.md#res-status](api.md#res-status)); the text has the `setup` line of `status` as its last line, and none when every part is set. `doctor` reads the gaps from its own environment, so it names them also before maintain has run, and counts none as a warning or a problem.


<a id="upgrade"></a>
## upgrade

`bigbrotr upgrade <version>` moves the install folder to a newer release ([which one](deploy.md#which-release)); the whole procedure and the rules behind it are in [deploy.md#upgrade](deploy.md#upgrade). It runs in the running (old) binary, and the steps after it run in the new one. Before v1.0 an installation is for trying the stage: the next stage may need the data dropped and built again, and `migrate` says so and refuses to guess. The upgrade promise starts at v1.0.

```
$ ./bigbrotr upgrade 1.6.0
error: this installation runs 1.4.0 and cannot take 1.6.0
upgrades go one release at a time, so 1.5.0 comes first; nothing was changed
ways forward:
    bigbrotr upgrade 1.5.0
$ echo $?
2
```

**A candidate build.** `upgrade --from <dir>` takes a build that is not a release: `<dir>` holds its `compose.yaml` and `SHA256SUMS`, the same two files that a release attaches. Each push run of hosted CI makes them for its image `dev-<sha>`, with that image pinned by digest (code.md#ci); a test makes them for a local build. `upgrade` checks `compose.yaml` against `SHA256SUMS`, reads the version from the first line of `compose.yaml` (a suffix such as `0.4.0-next` counts as that release), and then does what it does for a release: the check of the release, the `pre-<version>` backup with the version without its suffix (`pre-0.4.0` for `0.4.0-next`), `compose.yaml.<old version>`. It downloads nothing, so no pre-release on GitHub is needed. The output says `candidate build, not a release` on the `release` line. Why a folder and not an image reference: `upgrade` runs in the `cli` container, which has no Docker socket, and the new `compose.yaml` (the engine pins, the services, the secrets) comes with the build, not with its image.

`bigbrotr upgrade` with no argument changes nothing: it reads the release list and prints `this installation runs 1.4.0 · the next release is 1.5.0 (2027-04-28) · newest 1.6.0` and `to upgrade: bigbrotr upgrade 1.5.0`, so the operator need not know the number (the release that it names is the newest one that this installation can take); it is the upgrade check of [product.md#outbound](product.md#outbound), on request only. `--dry-run` with a version does the release check, the fetch and the checksum, prints the backup and the files it would write, and writes nothing. Without a backup target, `upgrade` says that a rollback is then impossible and asks for the version (`--confirm=1.5.0` in a script). A checksum that does not match exits 3 and writes nothing. A `compose.yaml.<old version>` that is there already and is another file than `compose.yaml` is the way back of an earlier upgrade: `upgrade` never writes over it, and refuses (exit 2) before the backup. An install folder that cannot be written is refused before the backup too (exit 2). When the exchange of the files fails after the backup, the old `compose.yaml` stays and the error names the backup that was made. Of two upgrades of one folder at once, the second finds the `compose.yaml` of the first and changes nothing (exit 2). GitHub that does not answer exits 1, and a release that is not there exits 4. The release check asks GitHub for the newest 100 releases and leaves out drafts and pre-releases.

`--json` prints `bigbrotr.upgrade/1`: `from` and `to` (the builds; `to` is `null` when there is no release to take), `released` and `newest` (only with no argument), `candidate`, `source`, `images` (`name`, `version`, `was`, `pinned`), `backup` (`tag`, `target`, and after the run `id`, `bytes_written`, `elapsed_s`; `null` with no target), `dry_run`, `kept` and `wrote` (the two files) and `next` (the commands to run now). With `--dry-run` these last ones say what an upgrade would do.

<a id="migrate"></a>
## migrate

Migrations go forward only and are numbered in both engines. Each binary knows the last migration it expects and the fingerprint of each one. Three files of ClickHouse are not numbered: `migrate` makes a table of `statistics.sql` that changed new ([data.md#statistics-file](data.md#statistics-file)), runs `views.sql` again on a database that has another one ([data.md#views-file](data.md#views-file)), and refuses a ClickHouse that started with another `access.sql` ([data.md#access-file](data.md#access-file)). `statistics` and `views` of the document say so: `current`, `applied`, or with `--dry-run` `pending`; `counted_again` names the tables whose numbers maintain counts again. With `--dry-run` another `access.sql` is no refusal but `access`: `pending`, because an upgrade asks before `docker compose up -d`, which starts ClickHouse with the new one and then runs `migrate`; `null` for a ClickHouse that no `apply` configured. `migrate` announces the migration, takes the schema lock in exclusive mode once the old roles have released it, and applies what is pending ([deploy.md#upgrade](deploy.md#upgrade)). With nothing pending it exits 0 at once, announces nothing and takes no schema lock, so a plain `docker compose up -d` never pauses collect; the step of the PostgreSQL user `reader`, from v0.4 the write of the table `kinds`, and the mark of a database where collect never ran still run ([deploy.md#upgrade](deploy.md#upgrade)). It waits at most 300 s (start value) for the old roles; when they still hold the lock (maintain cancels a long backup or verify step late), it deletes its announcement, exits 1 and names the roles and the statement, and the old roles go on writing; `docker compose up -d` a few minutes later tries again. Online migrations and the schema part of a heavy one run at once; the rewrite of a heavy one waits for `--confirm=<migration>`, which is consent to its disk and time cost, and then runs in the background under the governor while the roles keep running; after a rewrite that failed, the same `--confirm` queues it again. `--dry-run` prints what is pending, its type, rows, disk needed and an estimate, and applies nothing. Its line `config` says what the release of this binary changes in your file: `new keys` are the keys and tables that this release added and the file does not write, `removed keys` the keys of the file that this binary does not read, each with its new form; `removed keys` is complete after any upgrade, `new keys` is about this one release: an upgrade before 1.0.0 can pass over releases ([which one](deploy.md#which-release)), and the notes of each release that it passed over name the keys it added. The error of `settings` for each removed key follows on a line of its own. A file that cannot be read gives `config  not read` and the reason, and the rest of the plan prints. `--json` has the line as `config`: `not_read` (the reason, else `null`), `new_keys` and `removed_keys` (`key`, `message`); without `--dry-run` it is `null`. When a backup target is set, `migrate` refuses without the `pre-<version>` backup, except on a database without record rows or one that `restore` made and nothing was written since ([deploy.md#upgrade](deploy.md#upgrade)); `--no-backup` goes on without it.

```
$ ./bigbrotr status      # an old binary after the new migrate ran
error: schema is newer than this binary: clickhouse 0014, postgres 0009
bigbrotr 0.4.0 knows up to clickhouse 0012 and postgres 0008, and never runs on a schema it does not know.
  go forward: bigbrotr upgrade 0.5.0 has written compose.yaml; run docker compose up -d
  go back:    with the backup pre-0.5.0
$ echo $?
2
```

The text says "nothing to apply" only when nothing was applied and nothing is pending. A pipe or a file gets the same lines, with the words of the symbols and bare counts: the plan is read by a person before an upgrade.

Migration names, numbers and versions in these examples are made up and fix nothing: each file takes the next free number of its engine when its pull request merges ([data.md#migrations](data.md#migrations)), and `--confirm` takes the full name that `--dry-run` prints. A test finds a migration by its name part (`tags_codec`), never by its number.

<a id="short-commands"></a>
## Roles and short commands

The roles take no arguments besides the global options. Each one logs JSON lines on stderr and writes nothing on stdout. A role exits 0 after SIGTERM once its last epoch is acknowledged, 2 when `bigbrotr.toml` or the schema is not valid for it (it does not start), and 1 when an engine stays unreachable at start for 60 s (start value); Compose then restarts it.

| Command | Output | Exit codes |
|---|---|---|
| `completions <shell>` | the completion script for `bash`, `zsh` or `fish` on stdout, for the command name `bigbrotr`. Its help gives the line that installs it for each shell (`bigbrotr completions bash > ~/.local/share/bash-completion/completions/bigbrotr`) | 0; 2 for another shell |
| `health [<role>]` | nothing when ready; one line with the reason on stderr when not. It asks `/readyz` of the role ([deploy.md#ready](deploy.md#ready)), at the port of `BIGBROTR_METRICS_LISTEN` or the one of its role, and needs no secret and no engine. With no role it judges the installation by the rule of the heartbeat: ready while the verdict is `ok` or `warn`, not while it is `fail`, `starting` or `unknown`; it reads what `status` reads. So one line of cron or CI is `bigbrotr health \|\| <tell me>` | 0 ready; 1 not ready or not reachable |
| `reconcile` | whether something was repaired, then one line per step, with or without a repair: relay rows copied between the engines (a relay row rebuilt in PostgreSQL keeps its id and the host id of its copy), relay, host, session, import and rank run sequences moved above the maximum in ClickHouse and PostgreSQL ([collect.md#start-stop-crash](collect.md#start-stop-crash)); never deletes a row. A copy whose URL or host has another id in PostgreSQL is not copied; the line names its id. `--json` prints `bigbrotr.reconcile/1` with `relays` (`to_clickhouse`, `to_postgres`, `conflicts`: those ids) and `sequences` (one `name`, `from`, `to` per sequence moved, as the next value) | 0; 1 engine unreachable; 3 a schema that is not the one of this binary: nothing runs, and the problem is the one `doctor` gives for it, fix `bigbrotr migrate` (with `--json` a `bigbrotr.problem/1`) |
| `scrub [--sample N]` | computes the id and checks the signature of every stored `full` event again (with `--sample N`, of N stored rows, in runs of neighbours at up to 1,000 places that lie evenly over the record from a random start: it reads these places alone, so its cost does not grow with the record; a sample of more than half of the rows is a check of every row; `lean` rows: the signature on the stored id only; `meta` rows have no signature and are skipped, [config.md#levels](config.md#levels)), one progress bar, then the count of the events checked and of the wrong ids and signatures, and the first 100 bad ids; in a pipe the first line is `ok` or `error:` and the three counts. It writes nothing. `--json` prints `bigbrotr.scrub/1` with `checked`, `bad` (the count of bad rows: `bad_id + bad_sig`), `bad_id`, `bad_sig` and `bad_ids` (the first 100). `--sample 0` is a usage error: it would check nothing. | 0 all good; 3 at least one bad row, or a schema that is not the one of this binary as for `reconcile`; 2 `--sample 0`; 1 engine unreachable |
| `schema json [<document>]` · `schema metrics` · `schema docs` · `schema alerts` · `schema openapi` · `schema changes <older> <newer>` | the JSON Schema of a document, named by the document (`schema json stats.authors`, `schema json backups`), and with no argument every document name, one per line; no second spelling; the name, type, unit, labels and help text of every metric, as Markdown; the reference of the `bb.*` views from their comments (the text of `SCHEMA.md`); every key of `bigbrotr.toml` with its type, unit, default, first release and the roles that restart for it; every alert rule with its severity, condition, what it says, its fix and its anchor (with `--json` the two lists are `bigbrotr.config_keys/1` and `bigbrotr.alert_rules/1`); the OpenAPI document, the bytes that `/openapi.json` serves; what the second of two such files has, changed or lost against the first, as Markdown, one table per route and document. The pages of the documentation site for keys, alerts, metrics and the changes of the API are these outputs, so they cannot differ from the binary | 0; 2 for an unknown document name, or a file that is no such document |

<a id="errors"></a>
## Errors under stress

A problem that carries a wait prints it from `retry_after_s`, before the ways forward: `retry in 41 s` (v0.6, [api.md#errors](api.md#errors)).

A command that reads the engines and has no address of them runs in no installation: it exits 2 with `this command needs a running installation` and the command to give there, `./bigbrotr status` in the install folder (test `status::no_engine_address_text`).

The disk reaches a threshold. Live collection stops at the collection guard, and that is the alert `CollectionPaused` and the verdict `fail` ([flow.md#alerts](flow.md#alerts)); `status disk` says what stops at which free space and what to do:

From v0.4 a way forward of `status disk` is `keep = "360GB"` in `[collect]`, which bounds the disk: the oldest whole months go by themselves ([config.md#keep](config.md#keep)); the size is that of the file system minus 2 × the history guard. A month row has the size that `prune --before` frees; the three oldest are named, and the rest is one row.

ClickHouse does not answer. `installation` still works, as PostgreSQL has most of its answer, and says so; `status` too ([flow.md#status](flow.md#status)). Any other read command fails:

```
$ ./bigbrotr event a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18
error: cannot reach ClickHouse at http://clickhouse:8123
connection refused, 3 tries in 6 s.
PostgreSQL answers: bigbrotr installation says how it is.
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
{"format":"bigbrotr.problem/1","type":"/guide#store-unavailable","title":"ClickHouse does not answer","status":503,
 "detail":"connection refused, 3 tries in 6 s.\nPostgreSQL answers: bigbrotr installation says how it is.",
 "engine":"clickhouse","address":"http://clickhouse:8123",
 "fix":["docker compose up -d --no-recreate clickhouse","docker compose ps -a clickhouse","docker compose logs clickhouse --tail 50"]}
```

A command, and a role at its start, asks PostgreSQL first, and ClickHouse with its first statement. It tries the first connection of an engine 3 times, with waits of 2 s and 4 s (start values): that carries the restart of an engine, and a person still looks at the terminal. No second try follows an engine that answers (a refused login, a database that is not there) or one that was silent for 30 s. A command that says how the installation is now (`installation`, `status`, `doctor`, `health`, `login-link`) gives up on an engine after 3 s, whether the engine refuses or is silent; the block of `settings` about the record has one try, and `health <role>` asks no engine. The cause is in words: `connection refused`, `name not found`, `timed out`, `no route to the host`, `the connection was closed`, `the answer is not from ClickHouse`.

An engine that answers and refuses a statement is another problem than "ClickHouse does not answer", and no way forward looks at the container. Its type says what helps:

- **`query-too-broad`, 422, exit 2:** a read of the query core over the rows, the time or the memory of one query. The same read fails again, and a narrower one fits ([api.md#budget](api.md#budget)).
- **`store-refused`, 503, exit 1:** a read of the core over the memory that all the queries of its user or of the server share, and a statement of a command that does not read through the core (`doctor`) over any limit, a full disk, a missing table. The text is the engine's, and the same statement can pass later. An answer of the API has this type with words of its own: the text of the engine can hold bytes of the record.
- **`store-privilege`, 403, exit 2:** a missing grant. The way forward is `bigbrotr apply`, which starts ClickHouse with the rights of this build ([data.md#access-file](data.md#access-file)).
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

Meanwhile collect stops acknowledging. A live pause longer than 10 s ends the live sessions at the instant reading stopped, so coverage never claims the gap; when ClickHouse answers, each relay asks its gap as `req` from that instant minus 120 s, or from the start of an older gap that no recovery answered ([collect.md#live](collect.md#live)). No acknowledged epoch is lost.

The exact texts of TOML syntax errors come from the `toml` crate, and those of usage errors from `clap`; the examples in this file fix the content of each message, not its wording. The speeds, sizes and durations in the import, export, backup and restore examples are examples; the load test (v0.2) and the restore test (v0.3) give the measured values for the documentation.
