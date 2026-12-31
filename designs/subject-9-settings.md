# Subject 9, first part: the settings, `init` and `config check`

It belongs to `subject-9.md`, which has the promises, items, faults and order. The skeleton made `core/keys.rs` and `bigbrotr/env.rs` with the first keys; here is the whole.

## 1. The settings: one row for a key

A key exists for a purpose, a taste, or a machine that the program cannot see. Everything else is found by the program. This is the whole list. `core::keys` holds it, with limits and one sentence.

| Key | Takes | Default | Read by |
|---|---|---|---|
| `collect.relays` | `"discovered"` or addresses | `"discovered"` | collect, census, maintain, serve |
| `collect.networks` | `"clearnet"`, `"tor"` | clearnet | collect, census |
| `collect.since` | `"all"`, date, duration, `"none"` | `"all"` | collect |
| `collect.keep` | `"off"`, months or years, size | `"off"` | collect, maintain |
| `collect.default` | `skip`, `lean`, `full` | `full` | collect, maintain, serve |
| `collect.kinds` | table: kind, range or group → level | encrypted kinds `lean` | the same |
| `collect.content_max` | `"none"`, 1 to 512 KiB | `"none"` | collect, maintain |
| `collect.auth` | on, off | off | collect |
| `identity.name`, `.contact`, `.licence` | one line of text each; contact is an address | none | all |
| `resources.memory` | size, at least 3 GB | written by `init` | `config env`, all |
| `resources.cores` | number or `"auto"` | auto | `config env` |
| `resources.connections` | highest number or `"auto"` | auto | collect |
| `resources.new_connections_per_second` | 1 to 1,000 | 20 | collect, census |
| `resources.bandwidth` | rate, `"0"` = no limit | 5 MB/s | collect |
| `resources.transfer_per_month` | size, `"0"` = no limit | `"0"` | collect |
| `resources.own_hosts` | host names | none | collect, census |
| `resources.quiet_hour` | time of day | 03:00 of the host | maintain |
| `resources.backups` | 33 to 3,650 days | 35 days | maintain |
| `census.geo_database`, `.asn_database` | path | none | census, serve |
| `rank.seeds` | public keys | none | maintain, serve |
| `search.enabled` | `"auto"`, on, off | auto: on from 5 GB (start value, T9) | maintain, serve |
| `serve.access` | `private`, `public` | private | serve |
| `serve.trusted_proxies` | address blocks | none | serve |
| `serve.url` | address of this relay | none | serve, collect |

An old key that is gone is an error that says "found by the program now; delete the line" (a list of 20 names, dropped at 1.0.0).
Secrets are files in `secrets/`, owner and mode 0600 checked by one reader: engine passwords, identity key, tokens, `notify_url`, `heartbeat_url`, backup credentials. Address of the backup, data folder, ports and domain stand in `.env`, because they belong to the machine.

**One reader.** TOML → rows → `Config`. A row names its type; each type has one parser with one sentence for a mistake. `bigbrotr.toml:14 collect.keep: write "off", months or years ("18 months"), or a size ("400GB")`. The nearest key is suggested. No value is printed back, so no secret can be.

## 2. From the file to the roles

`config env` checks the whole file and writes everything new, or nothing:

| Written | What |
|---|---|
| `deploy/applied/bigbrotr.toml` | the bytes of the checked file. The folder is mounted read-only in every role. No role reads another file |
| `deploy/compose.yaml` | limits of memory and processor, and for each service one label: the hash of the keys that it reads (last column above) |
| `deploy/clickhouse/`, `deploy/postgres/` | users, limits, sizes |
| block in `.env` | what Compose needs; the lines of the person stay |
| `deploy/caddy/` | with the profile `proxy` |

`docker compose up -d` then starts again only services whose label or limit changed. So a page setting does not make 1,800 relays connect again. It compares whole texts and writes only what differs; under a lock on the folder; a new file by rename.
A change is always the same line: `./bigbrotr config check && ./bigbrotr config env && docker compose up -d`.

## 3. Memory

| Service | Limit | From |
|---|---|---|
| PostgreSQL | 256 MiB | 185 MiB with all its work at once (config.md); killed at 110 MiB (#2774) |
| serve | 200 MB | it grew by 135 MB in its hardest test |
| census | 64 MiB, and twice the size of the address databases | 40 MiB at 1,000 relays |
| maintain | 64 MiB, and `memory`/16 with `rank.seeds` | 12 MiB, 64 with the ranking of a small graph |
| collect | 786 MB + its places (subject 3: 160 KiB a live connection) for the relays of the list, at most what leaves ClickHouse 1.34 GB | |
| ClickHouse | the rest | |

No weights and no keys by hand. Who wants another split writes it into `compose.override.yaml`. Trial T15 of subject 3 (3 and 4 GB, 1,812 relays) corrects these numbers. Fallback: a service that was killed gets its highest use plus a quarter, from the rest of ClickHouse.

## 4. `init`

```
Which relays?         [all that it finds] · the best N · your own addresses
What to store?        [whole events] · without long texts
How far back?         [all] · 180 days · a date · only from now on
How much memory?      [5 GB]
```

Then one summary: relays; GB once and a month, as a range; days until the disk is full; memory asked and free; writes of the disk; "open to others: nothing"; and "A level holds for what comes from now on. A higher level later does not bring back what came before." Then the files and two commands: start, status.

- Flags: `--relays`, `--store`, `--since`, `--memory`, `--data`, `--yes`. A script needs only the exit code.
- A named relay on Tor adds `"tor"` to `networks`, and the summary says it (#3023).
- **Forecast:** the head of the seed list has a table: level × (bytes a day, bytes of all history), and each line its share of the events. Multiply, print a range of ±30 %. No model.
- **Disk:** 200 synced writes in the data folder, at most 2 s. Under 200 a second: "live will be late when a job runs; use an SSD".
- **Memory:** below 3 GB free it ends, unless `--memory` was typed; then it warns, since the file may be for another machine.
- **File:** a head of three lines (version, date, the command that gives the same file), the lines that the answers set, and one fixed block with ten keys as comments. The same block for everybody.
- It never writes over a file. What a broken run made goes away.
- **Root:** it says "run it as the owner of the folder" and how to make a user, and ends. The same for every command that writes.
- `install.sh` stays: it looks at Docker, Compose and the folder, then runs `init`.

## 5. `config check`

Errors, then warnings, then what changes against the applied copy. It reads the engines once, over one connection with 2 s; when they do not answer, the lines that need them say "not known until it runs" (it took 72 s, #3023).

```
changes     collect.keep  off → 18 months      removes 14 months, 210 GB, from 3 January on
            serve.access  private → public
starts      collect, maintain, serve
open        pages, API and relay to everybody; private messages only to who proves the key
memory      5 GB of 16 · disk 1.2 TB free, full in about 9 months · traffic 160 GB a month
warning     the backup lies on the disk of the data: a dead disk takes both
```

Exit 0, 2 with an error, 3 with a warning and `--strict`.
