<a id="config"></a>
# Configuration: bigbrotr.toml

The person who installs BigBrotr answers two questions in one TOML file: what to collect, and how much of the machine to use. A third, short table says who may read the instance. Everything else is a constant of the program. This file gives every table and key, the exact meaning of the storage levels and of provenance, the filters, how resources become limits, how a change is checked and applied, how space is freed, and complete files for the three presets.

Commands named here are specified in [cli.md](cli.md). The install files around `bigbrotr.toml` (`.env`, `secrets/`, `compose.yaml`) are in [deploy.md](deploy.md). The tables that the levels and provenance shape are in [data.md](data.md).

<a id="rules"></a>
## The rules of the file

- One file, `bigbrotr.toml`, read by every role in read-only mode. Default path `/etc/bigbrotr/bigbrotr.toml`; `-c <file>` or `BIGBROTR_CONFIG` names another.
- Format: TOML 1.0. Sub-tables (`[collect.kinds]`) in place of long inline tables, so each rule can carry a comment. Numeric keys go in quotes (`"7"`), because a bare TOML key cannot be a number.
- The file holds no secrets. Passwords and keys are files named by `BIGBROTR_*_FILE` variables ([deploy.md#secrets](deploy.md#secrets)).
- An unknown key is an error. A renamed key is an error that names the new key. The file has no version key: the error already explains.
- Only `relays` and `memory` are required; `connections` is also required with `relays = "discovered"`. Every other key has a default, and `bigbrotr config check` prints each value used, written or default.
- The program never writes the file. Only `bigbrotr init` creates it, and `init` never overwrites an existing file.
- Run-time state is not configuration. Relays added or blocked by hand live in the registry and change through the CLI (`bigbrotr relay add | block | unblock`), at once, without a restart. No setting is stored in the database, and no panel writes settings.
- A key controls one or two mechanisms. No key changes the meaning of a row that is already written.
- A constant becomes a key only when two real installations need different values. The constants are listed in [Constants](#constants).

Why: a file can be versioned, reviewed and copied; the original Rust plan had 983 lines of TOML and a resolver of 1,379 lines (measured) for one deployment.

Release: v0.1 (the file and `config check`); the format is fixed at v0.3 (first installable release); from v0.5 no key is removed or changes meaning without an error that names the new form.

Decides: C-CFG-1, C-CFG-6, C-CFG-22, R-40

<a id="tables"></a>
## The tables

| Table | Family | Read by | From |
|---|---|---|---|
| `[collect]`, `[collect.kinds]` | what to collect and store | collect; census reads `relays` and `networks` | v0.1 |
| `[census]`, `[census.publish]`, `[census.publish.profile]` | what to measure and publish | census | v0.4 |
| `[resources]` | how much of the machine | every role, `config env` | v0.1 |
| `[serve]` | who may read the instance | serve | v0.3 |

What is not in the file, and where it lives:

| What | Where | Why not in the file |
|---|---|---|
| Engine passwords, NIP-66 monitor key, probe key, AUTH key, serve tokens, backup credentials | files named by `BIGBROTR_*_FILE`, mounted as Docker secrets or mode 0600 files | a secret never goes into a file that people copy, show or back up |
| Engine addresses, listen address, ports, volumes | `compose.yaml`, `compose.override.yaml`, or `/etc/bigbrotr/env` with systemd: `BIGBROTR_CLICKHOUSE_URL`, `BIGBROTR_POSTGRES_URL`, `BIGBROTR_LISTEN`, `BIGBROTR_TOR_PROXY` (default `socks5h://tor:9050`), and `BIGBROTR_IMAGE` (the pinned image, written by `config env`) | facts of the machine, not of the product |
| Backup target | `BIGBROTR_BACKUP_URL` (`file:///…` or `s3://…`) plus a credentials secret | an address with credentials, closer to secrets than to collection choices |
| Relays added, blocked, unblocked | registry in PostgreSQL, through the CLI | state, applied at once, kept across file changes |
| Epoch, per-relay limits, governor thresholds, memory shares, job schedules | code constants ([Constants](#constants)) | each exposed constant is a contract and an untested combination |
| Scheduled exports | a host timer that calls `bigbrotr export` | an export is a command with a filter, not a state |

Release: v0.1

Decides: C-CFG-1, C-DEP-10, R-40

<a id="collect"></a>
## [collect]

| Key | Type | Default | Meaning | Restart | From |
|---|---|---|---|---|---|
| `relays` | array of URLs, or `"discovered"` | required | which relays get an actor ([Which relays](#which-relays)) | collect, census | v0.1 (list), v0.3 (`"discovered"`) |
| `networks` | array of `"clearnet"`, `"tor"` | `["clearnet"]` | which networks are contacted; each overlay network turns on its proxy service | collect, census, the proxy service | v0.1 (`clearnet`), v0.4 (`tor`) |
| `since` | date `"YYYY-MM-DD"`, duration, or `"none"` | `"2020-01-01"` | oldest `created_at` that history asks for ([Time window](#time-window)) | collect | v0.2 |
| `keep` | duration in months or years | absent: keep everything | whole `created_at` months older than this are removed by maintain ([keep](#keep)) | maintain | v0.4 |
| `provenance` | `"all"` or `"off"` | `"all"` | write sightings or not ([Provenance](#provenance)) | collect | v0.3 |
| `default` | level | `"full"` | level of a kind that no rule covers ([Levels](#levels)) | collect | v0.3 |
| `max_event_size` | size, `"1KiB"` to `"512KiB"` | `"512KiB"` (start value) | an event larger than this, as received, is rejected and counted ([Event size](#event-size)) | collect | v0.1 |
| `auth` | `"off"` or `"required"` | `"off"` | `"required"`: answer NIP-42 AUTH challenges with the AUTH key after a relay refuses a read ([AUTH](#auth)) | collect | v0.4 |
| `[collect.kinds]` | table: rule → level | built-in rules only | level per kind, range or NIP-01 class ([Kinds](#kinds)) | collect | v0.3 |

Release: per row

Decides: C-CFG-6, R-13

<a id="levels"></a>
## Storage levels

A level says how much of an event of a kind is stored. Verification always happens first, on the whole event, at admission ([collect.md](collect.md)): the id is computed again and the signature is checked. The level decides only what is written after that. A `lean` or `meta` event was checked exactly as much as a `full` one.

| Level | Stored fields | Not stored |
|---|---|---|
| `full` | `id`, `pubkey`, `created_at`, `kind`, `tags`, `content`, `sig`, plus `content_len` | nothing |
| `lean` | `id`, `pubkey`, `created_at`, `kind`, `tags`, `sig`, plus `content_len` | `content` (stored as `''`) |
| `meta` | `id`, `pubkey`, `created_at`, `kind`, plus `content_len` | `tags` (stored as `[]`), `content`, `sig` (stored as zeros) |
| `skip` | nothing; the event is counted per kind in its session | everything |

`content_len` is the byte length of the received content. It is not signed; it keeps byte statistics exact at every stored level. The levels are ordered: `full` > `lean` > `meta` > `skip`. The order lets the version rule of `events` always keep the richest row ([data.md](data.md)).

Why the signature stays at `lean` and not at `meta`: the id is the sha256 of six fields and the signature signs the id. At `lean` the id, the tags and the signature stay, so if the content comes back later from another source, the id and the signature can be checked without trust. At `meta` the fields that the id covers are gone, so a signature would only prove "key P signed hash E"; `meta` is for counting and dating.

What each level still allows:

| After storage | `full` | `lean` | `meta` | `skip` |
|---|---|---|---|---|
| Verification at admission, on the whole event | yes | yes | yes | no: counted before the check, marked unverified |
| Check the signature again later | yes | yes (on the id) | no | — |
| Prove that the id matches the fields | yes | no | no | — |
| Provenance and NIP-77 sets (need id and `created_at`) | yes | yes | yes | no |
| Queries by tag (`#e`, `#p`, `#t`, `#d`) | yes | yes | no | no |
| Current state of replaceable events | yes | yes (a `lean` kind 0 has no profile fields) | replaceable yes; addressable no (no `d` tag) | no |
| Text search (v0.7) | yes | no | no | no |
| Serve the event back (API, archive relay, JSONL) | yes, a valid signed event | API: partial object, `"level": "lean"`, `content` null; never on the archive relay or in JSONL | API: partial object, `"level": "meta"`, `content`, `tags` and `sig` null | no |
| Export | Parquet and JSONL | Parquet only, with the level column | Parquet only | the manifest names the kind as skipped |
| Counts of events, authors, bytes per kind | exact | exact | exact | copies seen per session, unverified |

Size per event, whole Python corpus in ClickHouse (167.4 M events, content mean 539 B raw; development disk):

| Level | Bytes in `events` | Source |
|---|---|---|
| `full` | 447 B (content 278, tags 66, sig 64, id 32, pubkey 7, time 2) | measured, `9-statistics.md` §1.1 |
| `lean` | about 169 B | estimate: the measured columns without content |
| `meta` | about 42 B | estimate: the measured id, pubkey, time and kind columns |

Content in newer data is larger than in this corpus, so `full` grows with it; `lean` and `meta` do not.

Built-in rules, which the file cannot remove:

- Ephemeral kinds (20000 to 29999) are always `skip`. A rule that gives them another level is an error. Relays do not store them either.
- Kinds 4 (NIP-04 direct message) and 1059 (NIP-59 gift wrap) are `lean` unless a rule in `[collect.kinds]` names them. Their content is ciphertext with no use for analysis; the sender, the recipient tag, the time and the size stay. `config check` prints these two rules as `(built-in)`.

Open: the owner confirms that "nothing" as a level means `meta` and `skip` as written here (R-10).

Release: v0.3 in the file; the level column freezes in the schema at v0.2.

Decides: C-CFG-2, C-CFG-3, C-CFG-4, C-CFG-21, C-PRD-5, C-PRD-16, C-RMP-4, R-10, R-12, R-16

<a id="kinds"></a>
## Kinds, ranges and classes

A rule has a kind, a range or a NIP-01 class on the left and a level on the right. Kinds go from 0 to 65535 (the column is `UInt16`); an event outside that range is rejected at admission.

| Left side | Meaning | Example |
|---|---|---|
| `"7"` | one kind, in quotes, no leading zeros | `"7" = "meta"` |
| `"30000-30099"` | a closed range, both ends included | `"30000-30099" = "lean"` |
| `regular`, `replaceable`, `addressable` | a NIP-01 class | `replaceable = "full"` |
| `default` (in `[collect]`) | every kind that no rule covers | `default = "lean"` |

The class `ephemeral` is not a valid left side: ephemeral kinds are always `skip`. The kinds 45 to 999 and from 40000 up have no NIP-01 class; only numbers and ranges reach them.

Precedence: the most specific rule wins. A single kind beats a range; a narrower range beats a wider one; a range beats a class; a class beats a built-in rule; every rule beats `default`. Two ranges that overlap without one containing the other are an error. So the level of a kind never depends on the order of lines.

No themed groups (`dm`, `social`): a group is a list that the project would change between versions, and an update would then change what an archive keeps without the user touching the file.

What the request filters ask relays for:

- With `default = "skip"` and at most 64 kinds kept in total (start value), the REQ and NEG-OPEN filters list the kept kinds, so relays send nothing else.
- Otherwise the filter asks for all kinds and admission drops the skipped ones. NIP-01 filters have no negation. `config check` says which case applies.
- `skip` inside an open default: relays keep those events and list their ids in NIP-77 sets, so every audit would fetch them again to drop them. Dropped ids stay in the dedupe map for 48 h as skipped; `config check` warns and proposes `meta` (about 42 B per event, estimate), which stops the refetch.

`config check --kind` explains which rule decides a kind:

```
$ bigbrotr config check --kind 1 --kind 4 --kind 7 --kind 30023 --kind 20001 --kind 45000
ok · bigbrotr.toml · hash 3c1f9a02
kind   level  rule                    NIP-01 class
1      full   "1" = "full"            regular
4      lean   (built-in)              regular
7      meta   "7" = "meta"            regular
30023  lean   default = "lean"        addressable
20001  skip   (built-in) ephemeral    ephemeral
45000  lean   default = "lean"        (none)
live filter     {"limit":0}: all kinds; skipped kinds dropped at admission
history filter  all kinds
```

Open: the limit of 64 listed kinds waits for a measurement of the filter length that real relays accept (v0.3, 7-day run).

Release: v0.3

Decides: C-CFG-8, C-CFG-9, R-13

<a id="provenance"></a>
## Provenance

| Value | What collect writes |
|---|---|
| `"all"` (default) | one sighting per relay and event: the relay, the first time the event was seen there (milliseconds), and the method (`live`, `req`, `neg`) |
| `"off"` | no sighting at all, and no relay link of any kind. There is no "first relay only" form. |

What `off` costs and what it loses:

| | `all` | `off` |
|---|---|---|
| Bytes per event for provenance | 52 B: 9.69 sightings × 5.38 B (measured, whole corpus after the alias merge, times in seconds); live times in milliseconds add about 1.25 B per sighting (estimate) | 0 |
| Which relays had an event, presence and absence, replication, overlap, propagation, respect of deletions | yes | "not recorded" for the period |
| Relay statistics (`relay_day`, `exclusive`, `overlap`, …; they read sightings) | yes | not built for the period ([statistics.md](statistics.md)) |
| History and audit with NIP-77 | a local set per relay: only differences travel, about 66 B per id once (estimate) | no set per relay: each full audit round downloads the ids of every relay again (about 3.2 TB per round at 1.4 G events, estimate) |
| `gone` and `back` transitions | yes | no |

Provenance can be turned off after it was on, and on again. Collect records each change with its start time. A question about a period without provenance answers "not recorded", never "zero relays". Turning it on again writes sightings from that moment; for the past, the audit rebuilds presence as `neg` and `req` sightings, but never the arrival times. The tables are separate and split by month, so no row moves.

`config check` with `provenance = "off"` prints a warning (not an error): the refetch cost per audit round and the reads that will show "not recorded".

Why `off` keeps nothing: the first relay alone means nothing.

Release: v0.3

Decides: C-CFG-5, C-PRD-12, R-11, R-15

<a id="which-relays"></a>
## Which relays

| Value of `relays` | Which relays get an actor | What happens to a new relay |
|---|---|---|
| `["wss://…", …]` | only the listed ones, after the canonical form of the URL rules ([census.md](census.md)); a duplicate after normalization is a warning; a listed URL that the registry knows as an alias is replaced by its target relay, with a warning that names both; a listed URL that is new enters the registry as `active` | nothing: the user adds it to the file |
| `"discovered"` | every active relay of the registry in `networks` | census finds it, validates it, and makes it active after a successful probe |

A relay also passes three more filters: its network is in `networks`, its state is `active` (not `blocked`, not `dormant`), and it is not an alias of another relay. An alias is never connected ([census.md](census.md)).

`bigbrotr relay add <url>` creates a candidate in the registry and validates it at once. With `"discovered"` a validated relay is connected without a restart. With a list, the command prints the line to add to the file; the file stays the one source of "what is collected".

When there are more active relays than live sockets (live may use 90% of `connections`), live rotates the least active relays. Each rotation closes a session as `ok` for the window it covered, so coverage stays honest. `bigbrotr status` shows how many relays are out of live.

Census measures the relays that collect has: with a list, the listed relays; with `"discovered"`, the whole registry. Census can run without collect ([product.md#roles](product.md#roles)).

No `top:N` form and no patterns: both would change the collected set without the user knowing.

Release: v0.1 (list), v0.3 (`"discovered"`, from the registry imported from the Python corpus), v0.4 (census grows it)

Decides: C-CFG-10, C-CFG-16, C-CLI-5, C-CEN-2

<a id="time-window"></a>
## Time window

One grammar for durations in `since` and `keep`: a whole number, a space, a unit (`days`, `months`, `years`; the singular is accepted for 1). `since` also takes a date `"YYYY-MM-DD"` (UTC) or `"none"` (live only, no history). `keep` takes only months or years, because it removes whole partitions. Short forms such as `"7d"` are an error that proposes the long form. Durations resolve when the role starts; `config check` prints the resulting date.

`since` limits what history asks for, not what is kept. An event older than `since` that arrives live, or with another event, is kept: an arrival is an observed fact with its own first time. Live has no window: it starts at the EOSE of the subscription.

| Change | What happens | What does not happen |
|---|---|---|
| `since` further back | the planner opens the new windows; relays get them when the governor gives credit | no covered window is asked again |
| `since` further forward | history stops asking for the oldest months | no row is deleted |
| `since` in the future | error | — |
| event with `created_at` before 2020 or after 2040 | kept in one of the two overflow partitions | it does not open new partitions |
| `since` older than `keep` | warning: history would fetch months that maintain then removes | no error: an import or a republished event can still arrive |

Release: v0.2 (`since`), v0.4 (`keep`)

Decides: C-CFG-11, C-CFG-12, C-DEP-15

<a id="event-size"></a>
## Event size limit

`max_event_size` is the one global size limit: the byte length of the event object as received. A larger event is rejected at admission, counted per relay with the reason `too_large`, and leaves no row ([collect.md](collect.md)). The default equals the WebSocket message limit (512 KiB, a constant, [flow.md#path](flow.md#path)), and the value cannot exceed it; a lower value only rejects more. There is no size limit per kind: `lean` already covers "this kind is too large to keep whole".

Release: v0.1

Decides: R-13, R-26

<a id="auth"></a>
## AUTH to relays

`auth = "off"` (default): collect never answers a NIP-42 challenge. A relay that requires AUTH gets sessions with the outcome `refused_auth`, and reads show "auth required" for it.

`auth = "required"`: collect answers a challenge only after a relay refuses a read with `auth-required:` or `restricted:`, with a dedicated AUTH key from the file named by `BIGBROTR_AUTH_KEY_FILE`, and repeats the refused request as a new session with `access = auth` ([collect.md#auth](collect.md#auth)). The key is used for nothing else: it never publishes and is never the monitor key or the probe key. `auth = "required"` without the key file is an error (exit 2).

Release: v0.4

Decides: R-39, C-COL-13

<a id="census"></a>
## [census]

Census reads `[collect] relays` and `networks` to know what to measure; there is no scope key. Every key below has a default, so a file without `[census]` is valid. The mechanisms are in [census.md](census.md) and [nip66.md](nip66.md).

| Key | Type | Default | Meaning | From |
|---|---|---|---|---|
| `cadence` | `"standard"` or `"light"` | `"standard"` | how often each check runs; `light`: open and read every 30 min, NIP-11 every 6 h, the rest every 24 h (start values; the write probe stays at most 1 per hour, [census.md#cadence](census.md#cadence)) | v0.4 |
| `canary` | array of URLs | `[]` | relays that tell whether this machine's network is down; empty: the 3 relays with the most successful rounds in the last 7 days | v0.4 |
| `directories` | array of `{ name, url, path }` | `[]` | external HTTP relay lists as a discovery source; `path` is the JSON path to the URL list in the answer ([census.md#sources](census.md#sources)); off until written | v0.4 |
| `write_probe` | boolean | `false` | the write probe: retained, accepted, stored; at most one write per relay per hour, signed by the probe key | v0.4 |
| `geo_database` | path to a `.mmdb` file | `""` | country check; empty: the check is `skip` | v0.4 |
| `asn_database` | path to a `.mmdb` file | `""` | network (ASN) check; empty: `skip` | v0.4 |
| `geohash_precision` | integer 0 to 9 | `4` | precision of the `g` tag in kind 30166; 0: no `g` tag | v0.4 |

`[census.publish]`:

| Key | Type | Default | Meaning | From |
|---|---|---|---|---|
| `enabled` | boolean | `false` | publish NIP-66 events (10166, 30166) signed with the monitor key | v0.4 |
| `relays` | array of URLs | `[]` | where 10166, 30166 and the monitor's relay list go; required with `enabled = true` | v0.4 |

`[census.publish.profile]` (optional): `name`, `about`. The monitor's kind 0 is published only if the user writes this table; the program never invents a name.

Publishing needs both `enabled = true` and the key file named by `BIGBROTR_MONITOR_KEY_FILE`. One without the other is an error (exit 2). The probe key (for `write_probe`) is a separate key, one per installation, in the file named by `BIGBROTR_PROBE_KEY_FILE`; `bigbrotr init` writes it. The AUTH key never becomes a publishing key.

Restart: census (the geo files are read again when they change on disk).

Release: v0.4

Open: the kind of the probe event and its AUTH behaviour wait for a test on live relays (R-36).

Decides: C-CEN-2, C-CEN-3, C-CEN-8, C-CEN-9, C-CEN-11, C-CEN-12, C-CEN-17, C-CEN-19, C-CEN-20, R-36, R-37

<a id="resources"></a>
## [resources]

The five keys are limits, not targets. When one bites, the program gives up work always in the same order: history, audit, rebuilds, epoch length, live reads. Live is last because it is the only data that cannot be fetched again with the same arrival time. The governor applies the order every 10 s ([flow.md](flow.md)).

| Key | Type | Default | Meaning | Restart | From |
|---|---|---|---|---|---|
| `memory` | size | required | the whole stack, engines included; every memory limit comes from it ([Shares](#shares)) | `config env`, then every service | v0.1 |
| `disk_free_min` | percent (`"10%"` to `"50%"`) or size (`"200GB"`) | `"15%"` | free space on the ClickHouse volume where inserts are refused; history stops at × 5/3, live at × 4/3 (25% and 20% with the default; start values) | collect | v0.1 |
| `bandwidth` | rate | `"5MB/s"` | ceiling of history and audit download; live has no ceiling | collect | v0.2 |
| `transfer_per_month` | size, `"0"` = no limit | `"0"` | traffic of the calendar month (UTC), live included; history is spread over the days left | collect | v0.2 |
| `connections` | integer | 3 × listed relays, at least 100; required with `"discovered"` | sockets open at one time; live first, up to 90%; history and audit at least 10% | collect | v0.1 |

Units are required and exact: `GB` = 10^9 bytes, `GiB` = 2^30, `MB/s`, `TB`, `KiB`, `%`. A bare number is an error, except `connections`. `"0"` means "no limit".

`memory` is written in the file and never detected at start. `init` writes the preset value, at most 75% of the RAM it detects (the container limit, if there is one). `config check` warns when `memory` is above the RAM of the machine, and when it is below the smallest memory that passed a load test (16GB until the small-machine test of v0.3 passes; then that test's value).

`bandwidth` limits only history and audit, so arrival times stay true. History sends no REQ page and no NIP-77 message without a byte permit for the expected reply, so the ceiling holds without dropping data.

`transfer_per_month`: credit of the day = (limit − used − expected live) ÷ days left. Live is counted but never stops. When expected live alone is over the limit, `config check` and `status` say so. A pause does not burn the budget; it is used later in the month.

`disk_free_min`: the thresholds, what each stops and when it resumes are in [flow.md#disk](flow.md#disk); values on common disk sizes are in [deploy.md#disk-thresholds](deploy.md#disk-thresholds).

Release: per row

Decides: C-CFG-13, C-CFG-14, C-CFG-15, C-CFG-16, C-CFG-18, C-DEP-5, C-DEP-14

<a id="shares"></a>
## Shares: how memory becomes limits

1. A fixed amount comes off first for each running helper role: census 1 GiB, maintain 1 GiB, and 256 MiB for the Tor proxy when it runs (start values; each constant becomes p99 × 1.25 of a 24-hour measurement, rounded to 64 MiB).
2. The rest is split by fixed shares: ClickHouse 62%, collect 28%, serve 7%, PostgreSQL 3%.
3. `bigbrotr config env` writes each limit into `.env` (Compose) or into systemd `limits.conf` files, and writes a ClickHouse memory overlay for caches and merge threads.

| `memory` | fixed (census + maintain) | ClickHouse | collect | serve | PostgreSQL |
|---|---|---|---|---|---|
| `"8GB"` | 2.15 GB | 3.63 GB | 1.64 GB | 0.41 GB | 0.18 GB |
| `"16GB"` | 2.15 GB | 8.59 GB | 3.88 GB | 0.97 GB | 0.42 GB |
| `"32GB"` | 2.15 GB | 18.51 GB | 8.36 GB | 2.09 GB | 0.90 GB |

The collect share must hold the sockets, the dedupe map and working memory:

```
collect share   = (memory − fixed) × 0.28
socket reserve  = connections × 0.94 MiB      # 2 × SO_RCVBUF 128 KiB + 128 KiB read + 512 KiB message + 64 KiB
dedupe map      = 2 days × events per day × 64 B
working memory  = 0.5 GB
rule            collect share ≥ socket reserve + dedupe map + working memory
max connections = (collect share − dedupe map − 0.5 GB) ÷ 0.94 MiB
min memory      = (socket reserve + dedupe map + 0.5 GB) ÷ 0.28 + fixed
```

All factors are estimates: 0.94 MiB per socket is a formula, 64 B per map entry and 0.5 GB of work are assumptions; the load tests replace them. The collector measures its memory on the cgroup, never on RSS.

Release: v0.1 (shares), v0.3 (`config env` for Compose and systemd)

Decides: C-CFG-13, C-DEP-6

<a id="serve"></a>
## [serve]

| Key | Type | Default | Meaning | From |
|---|---|---|---|---|
| `access` | `"loopback"`, `"token"`, `"public"` | `"loopback"` | who may read: [access modes](#access-modes) | v0.3 (`loopback`, `token`), v0.4 (`public`) |
| `allowed_origins` | array of origins | `[]` | origins allowed by CORS, for a third-party page that reads `/v1`; empty: no CORS headers | v0.4 |
| `trusted_proxies` | array of addresses or CIDR blocks | `[]` | proxies whose `X-Forwarded-For` serve believes; the per-address rate limit uses the rightmost address of `X-Forwarded-For` that is not a trusted proxy ([api.md#access](api.md#access)) | v0.4 |
| `surfaces` | array of `"web"`, `"api"`, `"relay"`, `"mcp"` | all available surfaces | which read surfaces serve opens | v0.7 |

<a id="access-modes"></a>
### Access modes

| Mode | Token | What is served | Listen address |
|---|---|---|---|
| `loopback` | none | everything serve has, except SQL over HTTP | serve refuses a non-loopback `BIGBROTR_LISTEN`. In Compose the container listens on its private network, and the published port `127.0.0.1:7070` is the boundary. |
| `token` | required on every request; tokens from the file named by `BIGBROTR_TOKENS_FILE` | everything, with the token's quota | any; serve refuses to start without a tokens file |
| `public` | none for the web interface and the read API; a valid token gives `token` access | web interface and `/v1`, read-only, with a budget per request and a rate limit per address. Never public: SQL, the MCP `sql` tool, `/metrics`, `/status`, `/config` | any; TLS from a reverse proxy |

The budgets, quotas and error forms are in [api.md](api.md); the threat model and its tests are in [security.md](security.md). BigBrotr cannot see the host port mapping of Compose: the documented override that publishes the port on another address sets `access` in the same step ([deploy.md#compose-override](deploy.md#compose-override)).

Restart: serve.

Release: v0.3

Decides: C-OUT-2, C-OUT-4, C-PRD-7, R-41, R-53, R-54

<a id="constants"></a>
## Constants

Each value is in the code, the same for everyone. A constant becomes a key only with a row in DECISIONS.md that shows two real installations that need different values. Mechanisms: [flow.md](flow.md), [collect.md](collect.md).

| Constant | Value (start value) | Why fixed |
|---|---|---|
| Write chain epoch | 2 s, or 128 MB of events, or 1 M rows; up to 10 s only with credit 0 and more than 300 parts | durability: at most one epoch in RAM is lost in a crash and fetched again |
| Sockets per relay | 1 live, 2 history | respect for relays |
| Opens per resolved address | 4 per second; history and audit at most 16 sockets per address | many relays share an address |
| Live per relay | 500 events/s, burst 5,000; more than 1% invalid ids or signatures: disconnect, wait from 15 min | a hostile relay does not slow the others |
| Keepalive | a ping every 60 s on each live socket; two missed answers close it | a dead socket must not look like coverage |
| Socket buffer, message limit | `SO_RCVBUF` 128 KiB; message 512 KiB (2 MiB in a NIP-77 session) | they give the reserve of 0.94 MiB per socket |
| Wanted ids without a body | 1 M per relay; above 5 M in total the credit is halved; 3 attempts | a relay that announces ids it does not serve must not stop the others |
| NIP-77 sample proof | 20 random announced ids fetched per session | a relay can announce ids it does not hold |
| Governor | every 10 s; parts > 300, merges > 0.9 or chain > 50% of the epoch: credit halved; parts > 600: credit 0 | thresholds from the load test, not taste |
| Hot months | 4: the two current months and at most two from history | each hot month is one more synced part per epoch |
| Memory shares | ClickHouse 62%, collect 28%, serve 7%, PostgreSQL 3%, after the fixed helper amounts | one key only |
| REQ page | min(500, NIP-11 `max_limit`) | the relay states its own limit |
| Dedupe window | 48 h | bounds the map |
| Reader limits | 16 concurrent reader queries, at most half of the CPU slots, 4 GB and 4 threads per query (start values); written by `migrate` into the profile `bb_reader` ([flow.md](flow.md#reader-limits)) | reads never slow the writer (R-27) |
| Compaction, backups | maintain compacts each partition that received rows; daily backup, hourly PostgreSQL dump, 35 days kept | one rule for everyone ([deploy.md#backup](deploy.md#backup)) |

Release: v0.1

Decides: C-CFG-1

<a id="config-check"></a>
## config check

`bigbrotr config check [FILE]` reads the file, validates it, and translates it into effects. It changes nothing. A role runs the same code at start and never starts with a file that `config check` refuses.

It prints:

- the hash of the file, and the hash each running role logged at start;
- what is collected: relays, networks, history window, `keep`, provenance, the level of every kind group (rules, built-in rules, default);
- what census measures and whether it publishes (v0.4);
- the memory split, the socket reserve and its share, the disk thresholds in bytes, the network limits;
- an estimate of disk per month, marked "estimate";
- warnings and errors;
- for each change against the running file: its effect on rows already written, rows that the new file no longer collects with the `prune` command that would delete them, for a raise from `meta` the derived tables that will be rebuilt with the estimated time of each ([statistics.md#level-raise](statistics.md#level-raise)), and which roles to restart.

Example, a first file:

```
$ bigbrotr config check
✓ bigbrotr.toml · hash 3c1f9a02
collect   20 relays · clearnet · history since 2025-12-10 (12 months) · provenance all
kinds     full 0, 1, 3, 10002 · meta 7 · lean 4, 1059 (built-in) · skip 20000-29999 (built-in) · every other kind lean
census    checks the 20 collected relays · cadence light · publishes NIP-66: no
serve     access loopback
memory    8GB → clickhouse 3.63 GB · collect 1.64 · serve 0.41 · postgres 0.18 · fixed first: census 1.07 · maintain 1.07
sockets   100 connections × 0.94 MiB = 94 MiB of the collect share (6 %)
disk      guard 15 %: history stops at 25 % free, collection at 20 %
network   history at most 2MB/s · transfer_per_month 500GB: history is spread over the month
estimate  about 5 GB a month at 20 relays (estimate, not measured)
backup    ! no target: set BIGBROTR_BACKUP_URL (see bigbrotr backup --help)
```

Example, a change against the running configuration:

```
$ bigbrotr config check
ok · bigbrotr.toml · hash 5be0…91c2 · running: collect 3f9a…07d1 (since 2027-03-02 08:14 UTC)
changes against the running configuration
  [collect.kinds] "30023" lean → full
      new copies of kind 30023 are stored full
      481,220 stored lean rows become full when a copy arrives again (live or audit)
      audit refetch of kind 30023 since 2024-01-01: about 1.2 GB of bodies (estimate)
      derived tables: none to rebuild (lean already has tags)
  [collect.kinds] "30078" meta → lean
      new copies of kind 30078 are stored with tags and signature
      2,104,331 stored meta rows get their tags when a copy arrives again (live or audit)
      rebuild after the audit refetch: current, about 10 min at 1.4 G stored events (estimate: 70.1 s on the corpus × 8.4)
      follows, relay_list and the tags locator need no rebuild
  [collect.kinds] "4" full → lean
      new copies of kind 4 are stored without content
      12,804,117 stored full rows stay full; the file never deletes. To free about 9.8 GB:
        bigbrotr prune --kind 4 --to lean
  [collect.kinds] "7" (new) skip
      kind 7 is counted and dropped; sessions name it in their filter
      past absence of kind 7 stays unknown, never zero
apply   restart collect: docker compose restart collect
        live sockets close for a few seconds; the gap is fetched again as req
```

`--json` prints one `bigbrotr.config.check/1` document ([cli.md#json-contract](cli.md#json-contract)). `--strict` treats warnings as errors (exit 3). `--kind N` explains the level of kind N ([Kinds](#kinds)). `-q` prints only warnings and errors.

Release: v0.1; effects of changes and the `prune` hint at v0.4

Decides: C-CFG-7, C-CFG-20, R-14

<a id="reload"></a>
## How a change is applied

A file change applies when the role that reads it restarts. There is one code path: quotas and reserves are computed at start. A restart closes live sockets for a few seconds; open sessions end `interrupted`, and the gap is fetched again as `req` from the watermark minus 120 s. No acknowledged data is lost: the write chain is at least once, and cursors move only after the data is written. Registry state from the CLI applies at once.

| Key | Effect | Restart |
|---|---|---|
| `relays` | new relays: actor and history from `since`; removed relays: sockets closed, rows stay | collect, census |
| `networks` | turns a network on or off | collect, census, and `config env` + `docker compose up -d` for the proxy service |
| `since` | further back: new windows; further forward: history stops asking for old months | collect |
| `keep` | shorter: maintain removes the months that fell out, at most one per round, announced 24 h before; longer or removed: removal stops, nothing comes back | maintain |
| `provenance` | from now on; rows already written stay | collect |
| `default`, `[collect.kinds]` | new levels and filters for new copies | collect |
| `max_event_size`, `auth` | from now on | collect |
| `memory` | new limits for every service | `config env`, then `docker compose up -d` |
| `connections` | new socket reserve | collect |
| `disk_free_min`, `bandwidth`, `transfer_per_month` | new governor thresholds | collect |
| `[census]` | cadence, publishing, databases | census |
| `[serve]` | access, origins, proxies, surfaces | serve |

Every role logs the hash of the file at start. `status` compares it with the file on disk and flags a file that changed and was not applied:

```
bigbrotr 0.4.0 · config 5be0…91c2 (file changed: 7a1d…e04b, not applied)
! bigbrotr.toml differs from the running configuration. Review: bigbrotr config check
```

Release: v0.1

There is no hot reload. It is a reserved mechanism with a trigger: a load test shows that a collect restart on 6,000 sockets takes more than one minute, or coverage shows gaps from restarts.

Decides: C-CFG-17

<a id="change-level"></a>
## Changing a level

- Raising a level (`lean` → `full`): new copies are stored at the new level. A stored row becomes richer when a copy arrives again, live or by audit, and keeps its first insert day. `config check` estimates the audit refetch.
- Raising a level from `meta`: as above, and the derived tables that read tags of that kind from new events (`current` for kinds 30000–39999, `deletion` for kind 5) are marked for a rebuild that `maintain` runs once the refetch has ended ([statistics.md#level-raise](statistics.md#level-raise)). `config check` prints each table and its estimated rebuild time.
- Lowering a level (`full` → `lean`): new copies are stored at the new level. Rows already written stay as they are. `config check` prints the space they hold and the `prune` command that frees it.
- `skip` for a kind that was stored: rows stay; sessions from now on name the kind in their filter, so its absence stays "unknown", never "zero".
- `skip` → a stored level: past sessions had the kind in their filter, so past absence stays unknown until the audit (v0.4) covers it again.

Release: v0.3

Decides: C-CFG-7

<a id="prune-keep"></a>
## Freeing space: prune and keep

The file never deletes. To declare is reversible; to destroy is explicit. A typing error in the file never deletes data. There is one automatic form, `keep`, and it is off by default.

<a id="prune"></a>
### prune

`bigbrotr prune` deletes. It shows what it would delete, then asks for confirmation (the object name on a terminal, `--confirm=<name>` in a script). Grammar and output: [cli.md#prune](cli.md#prune).

| Form | Deletes | How space returns |
|---|---|---|
| `--before YYYY-MM` | events, sightings and transitions of whole `created_at` months before that month | at once (whole partitions) |
| `--provenance --before YYYY-MM` | sightings of whole months before that month; events stay | at once (whole partitions) |
| `--kind N [--to lean\|meta] [--before YYYY-MM]` | the stored rows of kind N, or only their content (`--to lean`) or their content, tags and signature (`--to meta`) | rows are marked at once; space returns as maintain rewrites the partitions, when the governor gives credit |
| `--author <pubkey>` | every stored event of one author, with its sightings | marked at once; space returns in the background |
| `--id <id>` | one event and its sightings | marked at once; space returns in the background |

`prune` stops (exit 2) when the file still collects what it would delete:

- `--kind N` while the file stores kind N at a level richer than the target (change `[collect.kinds]` first);
- `--before M` while `since` asks history for months before M (move `since` forward first);
- `--provenance --before M` while `provenance = "all"` and `since` asks for months before M.

The file has no author or id filter, so events removed with `--author` or `--id` can arrive again from relays; `prune` says so before it asks.

Each prune of a period leaves a `removed` marker ([data.md](data.md)). A question about that period and that data answers "removed", never "absent" or "zero". Sessions and census checks are never pruned, so past coverage stays readable.

<a id="keep"></a>
### keep

`keep = "18 months"` is the one automatic form. Once a day maintain removes whole `created_at` months older than `keep` from events, sightings and transitions, with the same marker. Protections:

- `config check` prints the first kept month and the date of the next removal;
- maintain removes at most one month per round, and `status` announces it 24 h before;
- a value below 3 months is an error (exit 2);
- the two overflow partitions, sessions and census checks are never touched.

Making `keep` longer or removing it stops the removal; removed months do not come back.

Release: v0.4

Decides: C-CFG-7, C-CFG-12, C-DEP-15, R-14

<a id="errors"></a>
## Errors and warnings

An error stops: `config check` exits 2 and a role does not start. A warning flags a valid but costly combination: it does not block, `status` repeats it while it applies, and `config check --strict` turns it into exit 3.

| Errors (exit 2) | Warnings |
|---|---|
| unknown or renamed key; wrong type; missing unit; unknown unit | `provenance = "off"` (refetch cost, reads that show "not recorded") |
| `relays` missing; credentials in a relay URL; a URL that the URL rules refuse | `skip` inside an open default for a kind that relays keep (audit refetch); proposes `meta` |
| `since` in the future; short duration form; `keep` below 3 months | `since` older than `keep` |
| unknown level (`"header"` names `"lean"`); a rule for ephemeral kinds; kind out of 0 to 65535; partly overlapping ranges | `memory` below the smallest tested memory; `memory` above the RAM of the machine |
| `connections` missing with `"discovered"`; collect share too small for `connections` | expected live traffic above `transfer_per_month` |
| `[census.publish] enabled = true` without `BIGBROTR_MONITOR_KEY_FILE`, or the key file without `enabled`; `enabled` without `relays` | a duplicate relay after normalization |
| `write_probe = true` without `BIGBROTR_PROBE_KEY_FILE`; `auth = "required"` without `BIGBROTR_AUTH_KEY_FILE` | fixed helper memory above a third of `memory` |
| `access = "token"` without a tokens file; `access = "loopback"` with a non-loopback `BIGBROTR_LISTEN` | |
| a network or a key of a later release | |

The check runs in two phases. Phase one: syntax, keys, types, units. Phase two, only if phase one is clean: checks across keys. All errors of a phase come out together. Each message says where (file, line, column), which key and value, which rule, and one fix.

```
$ bigbrotr config check
error: bigbrotr.toml:4:1: unknown key `relay` in [collect]; did you mean `relays`?
error: bigbrotr.toml:7:3: relays[3] = "wss://user:pw@relay.example.com": credentials in a relay URL are refused; remove "user:pw@"
error: bigbrotr.toml:10:9: since = "2027-03-01" is in the future (today is 2026-12-10); write a past date or a duration such as "12 months"
error: bigbrotr.toml:15:7: kinds."7" = "header": unknown level "header"; levels are "full", "lean", "meta", "skip" ("header" is now called "lean")
error: bigbrotr.toml:16:1: kinds."1000-2000" overlaps kinds."1500-2500" (line 17) and neither contains the other; split them, for example "1000-1499" and "1500-2500"
error: bigbrotr.toml:22:10: memory = "32G": unknown unit "G"; write "32GB" or "29GiB"
error: bigbrotr.toml:25:13: bandwidth = 60: a bare number has no unit; write "60MB/s"
warning: bigbrotr.toml:14:1: kinds."30078" = "skip" with default = "full": relays keep kind 30078, so every audit downloads those bodies again to drop them; consider "meta" (about 42 B per event)
7 errors, 1 warning in bigbrotr.toml. Checks across keys did not run. Nothing was started.
$ echo $?
2
```

```
$ bigbrotr config check
error: connections = 6000 needs 5.90 GB of socket reserve, plus 1.28 GB of dedupe map (10 M events a day) and 0.50 GB of working memory; the collect share at memory = "16GB" is 3.88 GB. Use connections <= 2134, or memory >= "30GB"
warning: provenance = "off": no per-relay NIP-77 sets; each full audit round downloads the ids of every relay again (about 3.2 TB per round at 1.4 G events, estimate); relay presence, overlap and propagation will show "not recorded"
1 error, 1 warning. Nothing was started.
$ bigbrotr config check --json | jq '.errors[0]'
{ "key": "resources.connections", "value": 6000, "rule": "collect-share",
  "needs_bytes": 7678000000, "has_bytes": 3879000000,
  "fix": ["connections <= 2134", "memory >= \"30GB\""] }
```

At start, a role with an invalid file logs the same messages as JSON lines on stderr and exits 2:

```
collect-1 | {"level":"ERROR","msg":"configuration invalid","errors":1,"file":"/etc/bigbrotr/bigbrotr.toml"}
collect-1 | {"level":"ERROR","msg":"connections = 6000 needs 5.91 GB …; use connections <= 2290 or memory >= \"30GB\""}
collect-1 | {"level":"INFO","msg":"not started; run: bigbrotr config check"}
collect-1 exited with code 2
```

The exact text of TOML syntax errors comes from the `toml` crate.

Release: v0.1

Decides: C-CFG-18, C-CFG-19, C-CFG-20

<a id="presets"></a>
## Presets

A preset is the commented starting file that `bigbrotr init` writes, named by machine size: `small`, `medium`, `large`. `small` and `large` are tested configurations, each with its own load test (large at v0.2, small at v0.3); `medium` sits between them and has no load test of its own. The goal is stated with the `init` questions or by editing `[collect]`. The seed list is the ranked list of reachable relays shipped with each release (`config/seeds.txt`, about 1,800 relays, estimate).

| | `small` | `medium` | `large` |
|---|---|---|---|
| Machine | 4 cores, 16 GB, 250 GB SSD | 8 cores, 32 GB, 2 TB NVMe | 16+ cores, 64 GB, 8 TB NVMe |
| `relays` | the first 20 of the seed list | the first 300 of the seed list | `"discovered"` |
| `since` | `"12 months"` | `"2020-01-01"` | `"2020-01-01"` |
| `keep` | written as a comment (`# keep = "18 months"`) | absent | absent |
| `default` | `"lean"`; `full` for 0, 1, 3, 10002; `meta` for 7 | `"full"` | `"full"` |
| `memory` | `"8GB"` | `"16GB"` | `"32GB"` |
| `connections` | 100 | 900 | 6000 |
| `bandwidth` · `transfer_per_month` | `"2MB/s"` · `"500GB"` | `"20MB/s"` · `"0"` | `"60MB/s"` · `"0"` |
| `[census] cadence` | `"light"` | `"standard"` | `"standard"` |
| Compose profiles | census, serve | census, serve | census, serve, tor |

`memory` is always at most 75% of the detected RAM; on an 8 GB machine `small` writes `"6GB"`. Kinds 4 and 1059 are `lean` in every preset (built-in), and ephemeral kinds are `skip`. Before v0.4 a preset writes no `[census]` table, no `"tor"` and no census profile, because those arrive at v0.4. The files below are the v0.4 form.

The smallest valid file, by hand:

```toml
[collect]
relays = ["wss://relay.damus.io", "wss://nos.lol"]

[resources]
memory = "8GB"
```

<a id="preset-small"></a>
### small

```toml
# bigbrotr.toml · written by bigbrotr init 0.4.0 on 2027-05-12 · preset small
# this machine: 4 cores · 16.0 GB RAM · 233 GB free (SSD)
# Two questions only: what to collect, and how much of this machine to use.
# Every key: docs/spec/config.md · an unknown key is an error · check a change: bigbrotr config check

[collect]
relays = [                       # a list of URLs, or "discovered"
  "wss://relay.damus.io",
  "wss://nos.lol",
  "wss://relay.primal.net",
  "wss://relay.snort.social",
  "wss://purplepag.es",
  # … 15 more: the first 20 relays of the seed list of this release
]
networks = ["clearnet"]          # add "tor" to reach .onion relays
since = "12 months"              # oldest created_at that history asks for: a date, a duration, or "none"
# keep = "18 months"             # remove whole months older than this; off unless you remove the "#"
provenance = "all"               # "all": one sighting per relay and event · "off": no sightings at all
default = "lean"                 # a kind not listed: "full", "lean" (no content), "meta" (id, author, kind, time) or "skip"

[collect.kinds]                  # kinds 4 and 1059 are lean and 20000-29999 skip unless listed (built-in)
"0" = "full"                     # profiles
"1" = "full"                     # notes
"3" = "full"                     # follow lists
"10002" = "full"                 # relay lists
"7" = "meta"                     # reactions: who, when, which kind

[census]
cadence = "light"                # fewer checks, for small machines

[census.publish]
enabled = false                  # NIP-66 needs this and BIGBROTR_MONITOR_KEY_FILE

[resources]
memory = "8GB"                   # the whole installation; bigbrotr config check shows the split
disk_free_min = "15%"            # inserts stop here; collection at 20 %, history at 25 %
bandwidth = "2MB/s"              # history download ceiling; live is never limited
transfer_per_month = "500GB"     # "0" = no limit; else history is spread over the month
connections = 100                # sockets at one time: live first, history and audit at least 10 %

[serve]
access = "loopback"              # "token" or "public" to open it: docs/spec/deploy.md
```

<a id="preset-medium"></a>
### medium

```toml
# bigbrotr.toml · written by bigbrotr init 0.4.0 on 2027-05-12 · preset medium
# this machine: 8 cores · 32.0 GB RAM · 1.86 TB free (NVMe)

[collect]
relays = [
  "wss://relay.damus.io",
  "wss://nos.lol",
  # … 298 more: the first 300 relays of the seed list of this release
]
networks = ["clearnet"]
since = "2020-01-01"
provenance = "all"
default = "full"                 # every kind whole: events can be served back as they were

[census]
cadence = "standard"

[census.publish]
enabled = false

[resources]
memory = "16GB"                  # computed minimum for 900 sockets at 3 M events a day: 8.5 GB (estimate)
disk_free_min = "15%"
bandwidth = "20MB/s"
transfer_per_month = "0"
connections = 900                # 300 relays × (1 live + 2 history)

[serve]
access = "loopback"
```

<a id="preset-large"></a>
### large

```toml
# bigbrotr.toml · written by bigbrotr init 0.4.0 on 2027-05-12 · preset large
# this machine: 16 cores · 64.0 GB RAM · 7.6 TB free (NVMe)

[collect]
relays = "discovered"            # every active relay of the registry; census adds new ones
networks = ["clearnet", "tor"]
since = "2020-01-01"
provenance = "all"
default = "full"

[census]
cadence = "standard"
# geo_database = "/var/lib/bigbrotr/geo/country.mmdb"   # your own MaxMind file; unset = no geo check
# asn_database = "/var/lib/bigbrotr/geo/asn.mmdb"       # unset = no net check

[census.publish]
enabled = false                  # true also needs BIGBROTR_MONITOR_KEY_FILE and the relays below
# relays = ["wss://relay.damus.io", "wss://nos.lol"]

[resources]
memory = "32GB"                  # computed minimum for 6000 sockets at 10 M events a day: 29.6 GB (estimate)
disk_free_min = "15%"
bandwidth = "60MB/s"
transfer_per_month = "0"
connections = 6000               # live first; history and audit get at least 10 %

[serve]
access = "loopback"
```

Release: v0.3 (`small` and `large`, each after its load test; `medium` at v0.3 without its own test)

Decides: C-PRD-3, C-PRD-4, C-CLI-4, C-DEP-4, C-DEP-13, R-16
